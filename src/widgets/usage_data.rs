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
