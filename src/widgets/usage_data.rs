use serde_json::Value;

const MAX_AGE_WITHOUT_RESET: u64 = 15 * 60;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct UsageWindow {
    pub minutes: Option<u64>,
    pub used: f64,
    pub resets_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Snapshot {
    pub observed_at: u64,
    pub windows: Vec<UsageWindow>,
}

pub(super) fn codex_snapshot(result: &Value, observed_at: u64) -> Option<Snapshot> {
    let bucket = result["rateLimitsByLimitId"]["codex"].as_object().or_else(|| {
        let legacy = result["rateLimits"].as_object()?;
        legacy.get("limitId").and_then(Value::as_str).is_none_or(|id| id == "codex").then_some(legacy)
    })?;
    let windows = ["primary", "secondary"].into_iter().filter_map(|name| {
        let window = bucket.get(name)?;
        usage_window(&window["usedPercent"], &window["resetsAt"], window["windowDurationMins"].as_u64())
    });
    snapshot(observed_at, windows)
}

pub(super) fn claude_snapshot(json: &[u8], now: u64) -> Option<Snapshot> {
    let reading: Value = serde_json::from_slice(json).ok()?;
    let observed_at = reading["observed_at"].as_u64().filter(|&time| time > 0 && time <= now)?;
    let limits = &reading["rate_limits"];
    let windows = [("five_hour", 300), ("seven_day", 10_080)].into_iter().filter_map(|(name, minutes)| {
        let window = &limits[name];
        usage_window(&window["used_percentage"], &window["resets_at"], Some(minutes))
    });
    snapshot(observed_at, windows)
}

/// The Claude desktop app's own record of plan usage (its plan-usage-history.json): the newest
/// sample. It has the 5-hour and 7-day percentages but no reset times. Nothing secret is in it.
pub(super) fn claude_desktop_snapshot(json: &[u8], now: u64) -> Option<Snapshot> {
    let history: Value = serde_json::from_slice(json).ok()?;
    if history["version"].as_u64() != Some(2) {
        return None;
    }
    let latest = history["samples"].as_array()?.iter().filter(|sample| sample["t"].as_u64().is_some()).max_by_key(|sample| sample["t"].as_u64())?;
    // Milliseconds.
    let observed_at = latest["t"].as_u64().map(|t| t / 1000).filter(|&time| time > 0 && time <= now)?;
    let usage = &latest["u"];
    let windows = [("fh", 300), ("sd", 10_080)].into_iter().filter_map(|(key, minutes)| usage_window(&usage[key], &Value::Null, Some(minutes)));
    snapshot(observed_at, windows)
}

/// The newer of two readings (`first` if they're as old). A window with no reset time borrows
/// the other reading's while that time is still ahead: the window hasn't reset since.
pub(super) fn newest(first: Option<Snapshot>, second: Option<Snapshot>, now: u64) -> Option<Snapshot> {
    let (mut pick, other) = match (first, second) {
        (Some(a), Some(b)) if b.observed_at > a.observed_at => (b, Some(a)),
        (Some(a), b) => (a, b),
        (None, b) => (b?, None),
    };
    if let Some(other) = other {
        for window in pick.windows.iter_mut().filter(|w| w.resets_at.is_none()) {
            window.resets_at = other.windows.iter().find(|o| o.minutes == window.minutes).and_then(|o| o.resets_at).filter(|&reset| reset > now);
        }
    }
    Some(pick)
}

fn usage_window(used: &Value, reset: &Value, minutes: Option<u64>) -> Option<UsageWindow> {
    Some(UsageWindow {
        minutes: minutes.filter(|&duration| duration > 0),
        used: used.as_f64().filter(|time| (0.0..=100.0).contains(time))?,
        resets_at: reset.as_u64().filter(|&time| time > 0),
    })
}

fn snapshot(observed_at: u64, windows: impl Iterator<Item = UsageWindow>) -> Option<Snapshot> {
    let windows: Vec<_> = windows.collect();
    (!windows.is_empty()).then_some(Snapshot { observed_at, windows })
}

impl Snapshot {
    pub fn expires_at(&self, window: &UsageWindow) -> u64 {
        window.resets_at.unwrap_or(self.observed_at.saturating_add(MAX_AGE_WITHOUT_RESET))
    }

    pub fn active(&self, now: u64) -> impl Iterator<Item = &UsageWindow> {
        self.windows.iter().filter(move |window| now < self.expires_at(window))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selects_the_codex_bucket_and_keeps_both_windows() {
        let payload = json!({
            "rateLimits": {"limitId": "codex", "primary": {"usedPercent": 5}},
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": 2_000},
                    "secondary": {"usedPercent": 43, "windowDurationMins": 10_080, "resetsAt": 3_000}
                },
                "codex_other": {"limitId": "codex_other", "primary": {"usedPercent": 100}}
            }
        });
        assert_eq!(codex_snapshot(&payload, 1_000), Some(Snapshot {
            observed_at: 1_000,
            windows: vec![
                UsageWindow { minutes: Some(300), used: 0.0, resets_at: Some(2_000) },
                UsageWindow { minutes: Some(10_080), used: 43.0, resets_at: Some(3_000) },
            ],
        }));
    }

    #[test]
    fn supports_a_codex_response_with_one_legacy_window() {
        let payload = json!({"rateLimits": {"primary": null, "secondary": {"usedPercent": 100, "resetsAt": null}}});
        assert_eq!(codex_snapshot(&payload, 1_000), Some(Snapshot {
            observed_at: 1_000,
            windows: vec![UsageWindow { minutes: None, used: 100.0, resets_at: None }],
        }));
    }

    #[test]
    fn keeps_only_claude_subscription_windows_and_observation_time() {
        let payload = br#"{
            "observed_at":1000,
            "rate_limits":{
                "five_hour":{"used_percentage":23.5,"resets_at":2000},
                "seven_day":{"used_percentage":41.2,"resets_at":3000},
                "spend_limit":{"used_percentage":99,"resets_at":3000}
            },
            "session_id":"ignore this"
        }"#;
        assert_eq!(claude_snapshot(payload, 1_100), Some(Snapshot {
            observed_at: 1_000,
            windows: vec![
                UsageWindow { minutes: Some(300), used: 23.5, resets_at: Some(2_000) },
                UsageWindow { minutes: Some(10_080), used: 41.2, resets_at: Some(3_000) },
            ],
        }));
    }

    #[test]
    fn reads_the_newest_claude_desktop_sample() {
        let history = br#"{"version":2,"samples":[
            {"t":1000000,"org":"o","u":{"fh":50,"sd":7}},
            {"t":1200000,"org":"o","u":{"fh":10,"sd":0}},
            {"t":1100000,"org":"o","u":{"fh":80,"sd":9}}
        ]}"#;
        assert_eq!(claude_desktop_snapshot(history, 1_300), Some(Snapshot {
            observed_at: 1_200,
            windows: vec![
                UsageWindow { minutes: Some(300), used: 10.0, resets_at: None },
                UsageWindow { minutes: Some(10_080), used: 0.0, resets_at: None },
            ],
        }));
        // A newer format, a sample from the future, or nothing usable: no reading.
        assert_eq!(claude_desktop_snapshot(br#"{"version":3,"samples":[{"t":1000000,"u":{"fh":1}}]}"#, 1_300), None);
        assert_eq!(claude_desktop_snapshot(br#"{"version":2,"samples":[{"t":9000000,"u":{"fh":1}}]}"#, 1_300), None);
        assert_eq!(claude_desktop_snapshot(br#"{"version":2,"samples":[{"t":1000000,"u":{"fh":101}}]}"#, 1_300), None);
    }

    #[test]
    fn the_newer_reading_wins_and_borrows_reset_times_still_ahead() {
        let status_line = Snapshot {
            observed_at: 1_000,
            windows: vec![
                UsageWindow { minutes: Some(300), used: 5.0, resets_at: Some(1_500) },
                UsageWindow { minutes: Some(10_080), used: 2.0, resets_at: Some(9_000) },
            ],
        };
        let desktop = Snapshot {
            observed_at: 1_600,
            windows: vec![
                UsageWindow { minutes: Some(300), used: 12.0, resets_at: None },
                UsageWindow { minutes: Some(10_080), used: 3.0, resets_at: None },
            ],
        };
        // The 5-hour window reset at 1 500, so its old reset time isn't carried over.
        assert_eq!(newest(Some(status_line.clone()), Some(desktop.clone()), 1_700), Some(Snapshot {
            observed_at: 1_600,
            windows: vec![
                UsageWindow { minutes: Some(300), used: 12.0, resets_at: None },
                UsageWindow { minutes: Some(10_080), used: 3.0, resets_at: Some(9_000) },
            ],
        }));
        // An older desktop reading changes nothing.
        let old = Snapshot { observed_at: 900, ..desktop.clone() };
        assert_eq!(newest(Some(status_line.clone()), Some(old), 1_100), Some(status_line.clone()));
        assert_eq!(newest(None, Some(desktop.clone()), 1_700), Some(desktop));
        assert_eq!(newest(None, None, 1_700), None);
    }

    #[test]
    fn missing_and_invalid_usage_are_never_reported_as_zero() {
        let invalid = br#"{"observed_at":1000,"rate_limits":{"five_hour":{"used_percentage":101},"seven_day":{"used_percentage":null}}}"#;
        assert_eq!(claude_snapshot(invalid, 1_100), None);
        assert_eq!(claude_snapshot(br#"{"rate_limits":{"five_hour":{"used_percentage":0}}}"#, 1_100), None);
        assert_eq!(codex_snapshot(&json!({"rateLimits":{"primary":{"usedPercent":-1}}}), 1_100), None);
    }

    #[test]
    fn an_expired_window_is_never_displayed_as_current() {
        let snapshot = Snapshot {
            observed_at: 1_000,
            windows: vec![UsageWindow { minutes: Some(300), used: 99.0, resets_at: Some(2_000) }],
        };
        assert_eq!(snapshot.active(1_999).count(), 1);
        assert_eq!(snapshot.active(2_000).count(), 0);
    }

    #[test]
    fn a_reading_without_reset_expires_without_inventing_a_reset_time() {
        let payload = br#"{"observed_at":1000,"rate_limits":{"five_hour":{"used_percentage":42}}}"#;
        let snapshot = claude_snapshot(payload, 1000).unwrap();
        assert_eq!(snapshot.active(1899).next().unwrap().resets_at, None);
        assert_eq!(snapshot.active(1900).count(), 0);
    }
}
