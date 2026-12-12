//! Stocks: price and today's change for the symbols set in Settings, from Yahoo Finance's
//! public chart data (no key; it may stop working one day). Fetched on a thread of its own:
//! every minute while a market is open, every 15 otherwise; when it can't update, the last
//! prices stay, greyed. Narrower than its quotes, it shows them one at a time, every 5 s.

use super::paint::{Face, measure, paint};
use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::UI::Composition::CompositionDrawingSurface;
use windows::core::*;

/// The symbols in the setting: split on commas and spaces, upper-case, no repeats, at most 10.
pub fn symbols(setting: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in setting.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let s = s.trim().to_uppercase();
        if !s.is_empty() && !out.contains(&s) && out.len() < 10 {
            out.push(s);
        }
    }
    out
}

/// One symbol's latest price.
#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub symbol: String,
    pub name: String,
    pub price: f64,
    pub change_pct: f64,
    pub market_open: bool,
    /// When the price is from (seconds since 1970).
    pub time: i64,
}

fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn parse_quote(json: &[u8]) -> Option<Quote> {
    parse_quote_at(json, now_secs())
}

/// A quote from the chart data, the market open or not at `now` (seconds since 1970).
pub fn parse_quote_at(json: &[u8], now: i64) -> Option<Quote> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let meta = v.get("chart")?.get("result")?.get(0)?.get("meta")?;
    let price = meta.get("regularMarketPrice")?.as_f64()?;
    let prev = meta.get("chartPreviousClose").or_else(|| meta.get("previousClose"))?.as_f64()?;
    let symbol = meta.get("symbol")?.as_str()?.to_string();
    let name = meta.get("longName").or_else(|| meta.get("shortName")).and_then(|n| n.as_str()).unwrap_or(&symbol).to_string();
    let regular = meta.get("currentTradingPeriod").and_then(|p| p.get("regular"));
    let at = |k: &str| regular.and_then(|r| r.get(k)).and_then(|t| t.as_i64());
    let market_open = matches!((at("start"), at("end")), (Some(a), Some(b)) if now >= a && now < b);
    let change_pct = if prev != 0.0 { (price - prev) / prev * 100.0 } else { 0.0 };
    let time = meta.get("regularMarketTime").and_then(|t| t.as_i64()).unwrap_or(now);
    Some(Quote { symbol, name, price, change_pct, market_open, time })
}

/// A price, short: 2 decimals, none past 10,000 (with a thousands comma), 4 under 1.
pub fn price(p: f64) -> String {
    if p >= 10_000.0 {
        let whole = format!("{:.0}", p);
        let mut out = String::new();
        for (k, ch) in whole.chars().enumerate() {
            if k > 0 && (whole.len() - k) % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        out
    } else if p < 1.0 {
        format!("{p:.4}")
    } else {
        format!("{p:.2}")
    }
}

fn change(pct: f64) -> String {
    format!("{}{:.2}%", if pct >= 0.0 { "+" } else { "\u{2212}" }, pct.abs())
}

/// "15:32", local time.
fn clock(secs: i64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (secs as u64 + 11_644_473_600) * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
    }
    format!("{:02}:{:02}", local.wHour, local.wMinute)
}

#[derive(Default)]
struct State {
    want: Vec<String>,
    quotes: Vec<Quote>,
    fetched: Option<Instant>,
    /// The symbols last fetched (a missing one is retried on the normal schedule, not at once).
    asked: Vec<String>,
    failed: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static WANTED: AtomicUsize = AtomicUsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
static NUDGE: AtomicBool = AtomicBool::new(false);
/// Shows one quote at a time: which one, and whether it should move on every 5 s.
static TURN: AtomicUsize = AtomicUsize::new(0);
static ROTATE: AtomicBool = AtomicBool::new(false);
/// The mouse wheel just moved them on: the next turn waits a little longer.
static SCROLLED: AtomicBool = AtomicBool::new(false);

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let mut g = STATE.lock().ok()?;
    Some(f(g.get_or_insert_with(State::default)))
}

fn start() {
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        let mut last_turn = Instant::now();
        loop {
            if WANTED.load(Ordering::Relaxed) == 0 {
                STARTED.store(false, Ordering::Relaxed);
                return;
            }
            let job = with_state(|st| {
                let changed = st.want != st.asked;
                let open = st.quotes.iter().any(|q| q.market_open);
                let every = if st.failed { Duration::from_secs(120) } else if open { Duration::from_secs(60) } else { Duration::from_secs(15 * 60) };
                let due = st.fetched.is_none_or(|t| t.elapsed() >= every);
                (changed || due).then(|| st.want.clone())
            })
            .flatten();
            if let Some(want) = job.filter(|w| !w.is_empty()) {
                if super::dock_shown() {
                    fetch(&want);
                    crate::media::poke();
                }
            }
            if SCROLLED.swap(false, Ordering::Relaxed) {
                last_turn = Instant::now() + Duration::from_secs(5);
            }
            // Not while a widget is being resized (the quote would change under the mouse).
            if super::resized_within(Duration::from_secs(2)) {
                last_turn = Instant::now();
            }
            if ROTATE.load(Ordering::Relaxed) && last_turn.elapsed() >= Duration::from_secs(5) && super::dock_shown() {
                last_turn = Instant::now();
                TURN.fetch_add(1, Ordering::Relaxed);
                crate::media::poke();
            }
            for _ in 0..5 {
                if NUDGE.swap(false, Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    });
}

fn fetch(want: &[String]) {
    use crate::diagnostics::{self, Operation, Outcome};
    let activity = diagnostics::begin_activity(Operation::Stocks);
    let mut got = Vec::new();
    let mut failed = false;
    for sym in want {
        let url = format!("https://query1.finance.yahoo.com/v8/finance/chart/{}?range=1d&interval=1d", sym.replace('^', "%5E"));
        match crate::net::get(&url, 512 * 1024, "application/json").ok().and_then(|b| parse_quote(&b)) {
            Some(q) => got.push(Quote { symbol: sym.clone(), ..q }),
            None => failed = true,
        }
    }
    diagnostics::finish_activity(activity, Outcome::result(!failed));
    with_state(|st| {
        st.fetched = Some(Instant::now());
        st.asked = want.to_vec();
        st.failed = failed;
        // Keep the last price of any that didn't come (greyed), in the order asked for.
        let old = std::mem::take(&mut st.quotes);
        st.quotes = want.iter().filter_map(|s| got.iter().chain(old.iter()).find(|q| &q.symbol == s).cloned()).collect();
    });
}

pub struct StocksWidget {
    quotes: Vec<Quote>,
    stale: bool,
    want: usize,
    /// The quotes on show, and where each is (for clicks and labels).
    shown: Vec<usize>,
    turn: usize,
    /// Its quotes gliding to their places as it's made wider or narrower, and the first it last drew.
    flow: super::flow::Flow,
    drawn_first: usize,
}

impl Default for StocksWidget {
    fn default() -> Self {
        WANTED.fetch_add(1, Ordering::Relaxed);
        StocksWidget { quotes: Vec::new(), stale: false, want: 0, shown: Vec::new(), turn: 0, flow: Default::default(), drawn_first: 0 }
    }
}

impl Drop for StocksWidget {
    fn drop(&mut self) {
        if WANTED.fetch_sub(1, Ordering::Relaxed) == 1 {
            ROTATE.store(false, Ordering::Relaxed);
        }
    }
}

/// Where one quote on show goes: `x` its left edge, `zone` the part that takes its clicks, `pill`
/// the edges given to the hover pill (as much room each side of the quote).
pub(crate) struct Place {
    pub x: f32,
    pub zone: [f32; 2],
    pub pill: [f32; 2],
}

/// The quotes on show (`widths`, in order), centred as a row in glass `w` wide.
pub(crate) fn places(widths: &[f32], w: f32, pad: f32, gap: f32) -> Vec<Place> {
    let used = 2.0 * pad + widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    let mut x = ((w - used) / 2.0 + pad).round();
    let n = widths.len();
    let mut v = Vec::with_capacity(n);
    for (k, &cw) in widths.iter().enumerate() {
        let zone = [if k == 0 { 0.0 } else { x - gap / 2.0 }, if k + 1 == n { w } else { x + cw + gap / 2.0 }];
        // A quote on its own has the whole glass, so its highlight fills it.
        let pill = if n == 1 { [0.0, w] } else { [x - pad, x + cw + pad] };
        v.push(Place { x, zone, pill });
        x += cw + gap;
    }
    v
}

/// Where a line `line` wide starts, to sit in the middle of a quote at `x`, `card` wide.
fn centred(x: f32, card: f32, line: f32) -> f32 {
    x + (card - line) / 2.0
}

impl Widget for StocksWidget {
    fn id(&self) -> WidgetId {
        WidgetId::Stocks
    }

    fn update(&mut self, cfg: &Config) -> bool {
        start();
        let want = symbols(&cfg.stocks_symbols);
        self.want = want.len();
        let got = with_state(|st| {
            if st.want != want {
                st.want = want.clone();
                NUDGE.store(true, Ordering::Relaxed);
            }
            (st.quotes.iter().filter(|q| want.contains(&q.symbol)).cloned().collect::<Vec<_>>(), st.failed)
        });
        if let Some((quotes, stale)) = got {
            self.quotes = quotes;
            self.stale = stale;
        }
        self.turn = TURN.load(Ordering::Relaxed);
        true
    }

    fn key(&self, _ctx: &Ctx) -> String {
        let q: Vec<String> = self.quotes.iter().map(|q| format!("{}{}{:.3}", q.symbol, price(q.price), q.change_pct)).collect();
        format!("{}|{}|{}|{}", q.join(","), self.stale, self.want, if ROTATE.load(Ordering::Relaxed) { self.turn } else { 0 })
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let s = ctx.s;
        let (pad, gap, size) = (14.0 * s, 18.0 * s, 13.0 * s);
        let message = if self.want == 0 {
            Some("Add symbols")
        } else if self.quotes.is_empty() {
            Some(if self.stale { "Can't update" } else { "Loading\u{2026}" })
        } else {
            None
        };
        if let Some(m) = message {
            ROTATE.store(false, Ordering::Relaxed);
            // No quotes drawn: none can still be moving (or it would redraw every frame).
            self.flow.reset();
            let w = (2.0 * pad + measure(ctx, m, Face::Text, size)).ceil();
            let (hover, pressed) = (ctx.hover == Some(0), ctx.pressed == Some(0));
            paint(ctx, surface, w, |p| {
                if hover {
                    p.hover(0.0, w, pressed)?;
                }
                p.text(m, pad, (p.h / 2.0).round(), w, Face::Text, size, p.ink(), 0.8)?;
                Ok(())
            })?;
            self.shown.clear();
            return Ok(Drawn { w, zones: vec![[0.0, w]], min: w, max: (520.0 * s).max(w), form: 0, page: 0 });
        }
        // Each quote: the symbol and price over the change.
        let card = |q: &Quote| {
            let top = measure(ctx, &q.symbol, Face::Bold, size) + 8.0 * s + measure(ctx, &price(q.price), Face::Text, size);
            top.max(measure(ctx, &change(q.change_pct), Face::Text, 11.5 * s)).ceil()
        };
        let widths: Vec<f32> = self.quotes.iter().map(card).collect();
        let widest = widths.iter().cloned().fold(0.0, f32::max);
        let min = (2.0 * pad + widest).ceil();
        let max = (520.0 * s).max(min);
        // Room for two side by side, whichever two are on show.
        let mut sorted = widths.clone();
        sorted.sort_by(|a, b| b.total_cmp(a));
        let natural: f32 = 2.0 * pad + sorted.iter().take(2).sum::<f32>() + if widths.len() > 1 { gap } else { 0.0 };
        let w = ctx.width.unwrap_or(natural).clamp(min, max).round();
        // As many side by side as fit; if that's not all of them, as many as fit from the one
        // whose turn it is (they take turns every 5 s, and the mouse wheel moves them on).
        let n = self.quotes.len();
        let all = super::pages::shown(&widths, 0, w - 2.0 * pad, gap).len() == n;
        let rotate = !all;
        // Just made too narrow for them all: start from the first.
        if rotate && !ROTATE.swap(true, Ordering::Relaxed) {
            TURN.store(0, Ordering::Relaxed);
            self.turn = 0;
        }
        ROTATE.store(rotate, Ordering::Relaxed);
        let first = if rotate { self.turn % n } else { 0 };
        self.shown = super::pages::shown(&widths, first, w - 2.0 * pad, gap);
        let fit = self.shown.len();
        let shown_w: Vec<f32> = self.shown.iter().map(|&k| widths[k]).collect();
        let spots = places(&shown_w, w, pad, gap);
        let zones: Vec<[f32; 2]> = spots.iter().map(|q| q.zone).collect();
        // Moved on to other quotes (scrolled, or their turn): they slide in whole, so the parts
        // don't also move. Otherwise (made wider or narrower) each quote glides to its place.
        if first != self.drawn_first {
            self.flow.jump();
            self.drawn_first = first;
        }
        let target: Vec<(u32, f32, f32)> = self.shown.iter().zip(&spots).map(|(&k, q)| (k as u32, q.x - w / 2.0, 0.0)).collect();
        let parts = self.flow.at(&target, std::time::Instant::now(), ctx.animate(), s);
        let alpha = if self.stale { 0.5 } else { 0.96 };
        let (hover, pressed) = (ctx.hover, ctx.pressed);
        let quotes = &self.quotes;
        paint(ctx, surface, w, |p| {
            if let Some(q) = hover.and_then(|h| spots.get(h)) {
                p.hover(q.pill[0], q.pill[1], pressed == hover)?;
            }
            let mid = (p.h / 2.0).round();
            for part in &parts {
                let k = part.id as usize;
                let (Some(q), Some(&cw)) = (quotes.get(k), widths.get(k)) else { continue };
                let (x, a) = (part.x + w / 2.0, alpha * part.a);
                // Each line in the middle of its quote.
                let top = measure(ctx, &q.symbol, Face::Bold, size) + 8.0 * s + measure(ctx, &price(q.price), Face::Text, size);
                let tx = x + centred(0.0, cw, top).round();
                let sw = p.text(&q.symbol, tx, mid - 8.0 * s, x + cw, Face::Bold, size, p.ink(), a)?;
                p.text(&price(q.price), tx + sw + 8.0 * s, mid - 8.0 * s, x + cw + 2.0 * s, Face::Text, size, p.ink(), a * 0.85)?;
                let colour = if q.change_pct >= 0.0 { (0.33, 0.85, 0.47) } else { (1.0, 0.42, 0.4) };
                let colour = if self.stale { p.ink() } else { colour };
                let ch = change(q.change_pct);
                let cx = x + centred(0.0, cw, measure(ctx, &ch, Face::Text, 11.5 * s)).round();
                p.text(&ch, cx, mid + 9.0 * s, x + cw + 2.0 * s, Face::Text, 11.5 * s, colour, a)?;
            }
            Ok(())
        })?;
        Ok(Drawn { w, zones, min, max, form: fit as u8, page: first as u32 })
    }

    fn moving(&self) -> bool {
        self.flow.moving(std::time::Instant::now())
    }

    fn scroll(&mut self, steps: i32) -> bool {
        let n = self.quotes.len();
        if !ROTATE.load(Ordering::Relaxed) || n < 2 {
            return false;
        }
        let t = super::pages::scrolled(self.turn % n, n, steps);
        TURN.store(t, Ordering::Relaxed);
        self.turn = t;
        SCROLLED.store(true, Ordering::Relaxed);
        true
    }

    fn click(&mut self, zone: usize) {
        match self.shown.get(zone).and_then(|&k| self.quotes.get(k)) {
            Some(q) => crate::apps::launch(&format!("https://finance.yahoo.com/quote/{}", q.symbol.replace('^', "%5E")), ""),
            None => {}
        }
    }

    fn tip(&self, zone: usize) -> String {
        let Some(q) = self.shown.get(zone).and_then(|&k| self.quotes.get(k)) else {
            return if self.want == 0 { "Stocks: add symbols in Settings".into() } else { "Stocks".into() };
        };
        let mut t = format!("{} \u{B7} {} \u{B7} {} \u{B7} as of {}", q.name, price(q.price), change(q.change_pct), clock(q.time));
        if self.stale {
            t.push_str(" \u{B7} couldn't update");
        }
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AAPL: &[u8] = br#"{"chart":{"result":[{"meta":{"currency":"USD","symbol":"AAPL","regularMarketPrice":110.0,"chartPreviousClose":100.0,"longName":"Apple Inc.","shortName":"Apple Inc.","regularMarketTime":1765300000,"currentTradingPeriod":{"pre":{"start":1765270800,"end":1765290600},"regular":{"start":1765290600,"end":1765314000}}},"timestamp":[1765300000],"indicators":{"quote":[{}]}}],"error":null}}"#;

    #[test]
    fn each_hover_pill_has_equal_room_both_sides_and_stays_off_its_neighbour() {
        // Two quotes in glass sized to fit them, and the same glass made wider.
        let (pad, gap) = (16.0, 20.6);
        for w in [229.0, 300.0] {
            let p = places(&[86.0, 90.0], w, pad, gap);
            for (k, q) in p.iter().enumerate() {
                let (left, right) = (q.x - q.pill[0], q.pill[1] - (q.x + [86.0, 90.0][k]));
                assert!((left - right).abs() < 0.01, "quote {k}: {left} left, {right} right");
                assert!(q.pill[0] >= 0.0 && q.pill[1] <= w);
            }
            assert!(p[0].pill[1] < p[1].x, "the first pill runs into the second quote");
            assert!(p[1].pill[0] > p[0].x + 86.0, "the second pill runs into the first quote");
        }
    }

    #[test]
    fn a_quote_on_its_own_lights_up_the_whole_widget() {
        // One quote at a time (too narrow for two), in glass wider than the quote.
        let p = places(&[86.0], 168.8, 16.0, 20.6);
        assert_eq!(p[0].pill, [0.0, 168.8]);
    }

    #[test]
    fn both_lines_sit_in_the_middle_of_their_quote() {
        assert_eq!(centred(100.0, 90.0, 60.0), 115.0);
        assert_eq!(centred(100.0, 90.0, 90.0), 100.0);
    }

    #[test]
    fn symbols_cleans_input() {
        assert_eq!(symbols(" aapl,msft  aapl ,^gspc"), vec!["AAPL", "MSFT", "^GSPC"]);
        assert_eq!(symbols(""), Vec::<String>::new());
        assert_eq!(symbols("a b c d e f g h i j k l").len(), 10);
    }

    #[test]
    fn parse_quote_change_pct() {
        let q = parse_quote_at(AAPL, 1765300000).unwrap();
        assert_eq!(q.symbol, "AAPL");
        assert_eq!(q.name, "Apple Inc.");
        assert_eq!(q.price, 110.0);
        assert!((q.change_pct - 10.0).abs() < 1e-9);
        assert!(q.market_open);
        assert!(!parse_quote_at(AAPL, 1765320000).unwrap().market_open);
    }

    #[test]
    fn parse_rejects_garbage() {
        assert!(parse_quote(b"<html>").is_none());
        assert!(parse_quote(br#"{"chart":{"result":null,"error":{"code":"Not Found"}}}"#).is_none());
    }

    #[test]
    fn prices_read_short() {
        assert_eq!(price(189.234), "189.23");
        assert_eq!(price(23_456.7), "23,457");
        assert_eq!(price(0.51234), "0.5123");
    }
}
