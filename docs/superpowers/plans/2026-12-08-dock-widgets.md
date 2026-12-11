# Dock Widgets Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Movable, resizable widgets on the dock bar (Now playing, Weather, Resources, Stocks,
Notifications), each on a shared widget slot, plus the playing app's logo in Now playing.

**Architecture:** A new `src/widgets/` module holds a `Widget` trait (what a widget shows and
does) and a `WidgetSlot` (the glass island, hover, drag-to-move, drag-edge-to-resize, menu)
that `dock.rs` owns one of per enabled widget, laid out in two strips beside the apps. Data
is gathered on background threads and posted to the controller window, like `media.rs` does
with `WM_APP_MEDIA`.

**Tech Stack:** Rust 2024, `windows` 0.58 (Composition, Direct2D, WinHTTP, WinRT),
`serde_json`. Tests: `cargo test --release` (pure functions only; visuals checked by hand).

**Spec:** `docs/superpowers/specs/2026-12-08-dock-widgets-design.md`

## Global Constraints

- New widgets default **off**; Now playing keeps its current default (on).
- No new crates. HTTP through WinHTTP (move `update.rs`'s `http_get` into `src/net.rs`).
- No per-frame CPU work; data off the dock's thread; redraw only when a widget's `key()` changes.
- Drag threshold 6 px × scale (same as app icons). Resize grip ±6 px × scale at the outer edge.
- Widths saved in config in 100%-scale pixels; `None` = auto (fits content).
- Network widgets fail quietly: last value greyed, hover label "Couldn't update".
- Messages arriving while the dock is borrowed retry via a timer (TIMER_* pattern), never dropped.
- Settings: every option on the Widgets page; the doc block in `config.rs` (`HOW-TO-CUSTOMIZE`) lists new keys.
- Commit and push after each task (owner's workflow).

## Review Focus

1. **Song changes while a widget is being dragged or resized** → drag continues; the slot redraws at the dragged position; no snap back. (Test: Task 3 `slot_redraw_keeps_drag_offset`.)
2. **Config edited by hand with unknown/duplicate widget names in `widget_order`** → ignored/deduplicated, no crash. (Task 1 `order_skips_unknown_and_duplicates`.)
3. **Row wider than the screen** (many apps, 5 wide widgets) → shift, then shrink to minimums, then hide last; never off screen. (Task 2 `fit_*` tests.)
4. **No internet / API returns junk** → weather and stocks keep last value, greyed. (Task 7 `parse_rejects_garbage`, Task 8 `parse_rejects_garbage`.)
5. **Display at 100%, 125%, 150%** → widths scale; saved width unchanged by DPI. (Task 2 `widths_scale_with_dpi`.)

---

### Task 1: Widget settings in config

**Files:**
- Create: `src/widgets/mod.rs` (types only in this task)
- Modify: `src/main.rs` (`mod widgets;`), `src/config.rs` (fields, defaults, doc block)

**Interfaces:**
- Produces:
  - `pub enum WidgetId { Music, Weather, Resources, Stocks, Notices }` with `pub fn key(self) -> &'static str` ("music", "weather", "resources", "stocks", "notifications") and `pub fn from_key(&str) -> Option<WidgetId>`, `pub const ALL: [WidgetId; 5]`.
  - `pub enum Strip { Left, Right }`.
  - `Config` fields: `widget_order: Vec<String>` (default `["left:music"]`), `widget_widths: HashMap<String, f32>` (absent = auto), `weather: bool` (false), `weather_city: String` (""), `weather_fahrenheit: bool` (false), `resources: bool` (false), `resources_cpu/memory/gpu/network: bool` (true, true, false, false), `stocks: bool` (false), `stocks_symbols: String` ("AAPL, MSFT"), `notices: bool` (false), `notices_text: bool` (false), `now_playing_app_icon: bool` (true).
  - `pub fn order(cfg: &Config) -> Vec<(Strip, WidgetId)>` in `widgets/mod.rs`: parses `widget_order`, skips unknown/duplicates, drops disabled widgets, appends enabled widgets missing from the list to the end of `Left`.
  - `pub fn enabled(cfg: &Config, id: WidgetId) -> bool`.

- [ ] **Step 1: Write the failing tests** in `src/widgets/mod.rs`:

```rust
#[test] fn order_default_is_music_left() { assert_eq!(order(&Config::default()), vec![(Strip::Left, WidgetId::Music)]); }
#[test] fn order_skips_unknown_and_duplicates() {
    let mut c = Config::default(); c.weather = true;
    c.widget_order = vec!["left:music".into(), "right:bogus".into(), "right:weather".into(), "left:weather".into()];
    assert_eq!(order(&c), vec![(Strip::Left, WidgetId::Music), (Strip::Right, WidgetId::Weather)]);
}
#[test] fn order_appends_newly_enabled_left() {
    let mut c = Config::default(); c.stocks = true;
    assert_eq!(order(&c), vec![(Strip::Left, WidgetId::Music), (Strip::Left, WidgetId::Stocks)]);
}
#[test] fn order_drops_disabled() { let mut c = Config::default(); c.now_playing = false; assert!(order(&c).is_empty()); }
```

- [ ] **Step 2:** `cargo test --release widgets::` → FAIL (not defined).
- [ ] **Step 3:** Implement the types, fields (with `#[serde(default)]` already on `Config`), `order`, `enabled`; add the keys to the `HOW-TO-CUSTOMIZE` text in `config.rs`.
- [ ] **Step 4:** `cargo test --release widgets::` → PASS; `cargo build --release` no warnings.
- [ ] **Step 5:** Commit "Widgets: settings and order".

### Task 2: Strip layout math

**Files:**
- Modify: `src/widgets/mod.rs`

**Interfaces:**
- Produces:
  - `pub struct StripItem { pub id: WidgetId, pub want: f32, pub min: f32 }` (screen px).
  - `pub struct Placed { pub id: WidgetId, pub x: f32, pub w: f32 }` (x relative to the strip's apps-side edge, growing outward).
  - `pub fn fit(left: &[StripItem], right: &[StripItem], apps_w: f32, tray_w: f32, gap: f32, screen_w: f32) -> (Vec<Placed>, Vec<Placed>, f32)` → placed left, placed right, and the apps' centre shift (px, negative = left). Rule (spec "When things don't fit"): centre apps; shift the row to stay on screen; then shrink widest widgets toward `min`; then drop widgets from the outer end of the longer strip.
  - `pub fn px(saved: f32, s: f32) -> f32` = `(saved * s).round()`.

- [ ] **Step 1: Write failing tests:** `fit_everything_fits_centred` (shift 0, widths unchanged), `fit_shifts_before_shrinking` (left strip wide, screen has room on the right: shift > 0, widths unchanged), `fit_shrinks_to_min` (no room to shift: every width ≥ min, total within screen), `fit_hides_outer_last` (even mins don't fit: last item of the longer strip missing), `widths_scale_with_dpi` (`px(100.0, 1.25) == 125.0`).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3:** implement `fit` and `px`.
- [ ] **Step 4:** run → PASS.
- [ ] **Step 5:** Commit "Widgets: strip layout".

### Task 3: The shared slot, with Now playing on it (milestone 1)

**Files:**
- Create: `src/widgets/slot.rs`, `src/widgets/music.rs`
- Modify: `src/dock.rs` (replace `MusicArea`, `make_music`, `redraw_music`, `music_zone`, `music_press/release`, `update_music_hover`, `music_progress`, `music_tip`, the seek functions and `layout.music_left/outer_left/status_left` math with slots), `src/gfx.rs` (`draw_music` takes a `width: Option<f32>`)

**Interfaces:**
- Consumes: `order`, `fit`, `px` (Tasks 1–2).
- Produces:
  - `pub trait Widget { fn id(&self) -> WidgetId; fn wanted(&self, cfg: &Config) -> bool; fn key(&self) -> String; fn draw(&self, gfx: &Gfx, surface: &CompositionDrawingSurface, width: Option<f32>, h: f32, s: f32, hover: Option<usize>, pressed: Option<usize>, light: bool) -> Result<Drawn>; fn click(&mut self, zone: usize); fn tip(&self, zone: usize) -> String; fn min_w(&self, s: f32) -> f32; fn max_w(&self, s: f32) -> f32; fn on_press(&mut self, x: f32, y: f32) -> bool { false } fn on_drag(&mut self, x: f32) {} fn on_release(&mut self, x: f32) {} }`
  - `pub struct Drawn { pub w: f32, pub zones: Vec<[f32; 2]> }`.
  - `pub struct WidgetSlot` with `new(c, g, root, id, index) -> Result<Self>`, `redraw(&mut self, gfx, widget, h, s, light)`, `set_place(&mut self, x: f32, w: f32, animate: bool)`, `zone_at(&self, x: f32, y: f32) -> Option<usize>`, `remove(&self, root)`. Property-set names per slot: `W{index}L`, `W{index}M`, `W{index}W` (replacing `QL/QM/QW`).
  - `Dock` fields: `widgets: Vec<(Box<dyn Widget>, WidgetSlot)>`; `pub fn widgets_changed(&mut self)` (replaces `media_changed`, called on `WM_APP_MEDIA` and the new `WM_APP_WIDGETS`).
  - `MusicWidget` holds the seek fill (`bar_box`, `fill`) and keeps `music_progress` behaviour inside its slot.

- [ ] **Step 1: Write failing test** `slot_redraw_keeps_drag_offset` in `slot.rs`: a `WidgetSlot` state struct (`SlotState { drag_dx: Option<f32>, w: f32 }`, pure). After `state.redrawn(new_w)` while `drag_dx == Some(30.0)`, `drag_dx` is still `Some(30.0)`.
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3:** Implement the trait, slot, `MusicWidget` (move code from dock.rs; behaviour identical: art, buttons, seek bar with `can_seek` lock, cover refresh, hover pill, labels `status:music{z}:{tip}`), and dock layout using `fit`.
- [ ] **Step 4:** run tests → PASS; `cargo build --release` no warnings.
- [ ] **Step 5: Manual check** (install per memory `dock-testing`; Liquid test mode `HARBOR_LIQUID_TEST=1` or switch background to Mica so the dock shows in screenshots): Now playing looks and behaves as before. Check buttons, hover, the label, and seeking in Spotify. Confirm the island width follows the song title, the tray and clock island stays in place, and magnification shifts the Now playing island.
- [ ] **Step 6:** Commit "Widgets: shared slot; Now playing on it".

### Task 4: Move, resize, right-click menu

**Files:**
- Modify: `src/widgets/slot.rs`, `src/dock.rs` (mouse handlers), `src/config.rs` (save helpers)

**Interfaces:**
- Produces: `fn drop_target(strips: &[Placed], strips_r: &[Placed], x: f32) -> (Strip, usize)` (pure; index to insert at), `fn resize_width(start_w: f32, dx: f32, outer_is_left: bool, min: f32, max: f32) -> f32` (pure), `Config::save_widget_order(&[(Strip, WidgetId)])`, `Config::save_widget_width(WidgetId, Option<f32>)`.

- [ ] **Step 1: Failing tests:** `drop_target_between_two`, `drop_target_into_empty_right_strip`, `resize_clamps_to_min_and_max`, `resize_left_strip_grows_leftward` (outer edge on the left: dragging left by 20 grows by 20).
- [ ] **Step 2:** run → FAIL.
- [ ] **Step 3:** Implement: press + 6 px → lift (scale 1.04, follows mouse), siblings glide apart, drop saves order; Esc / drop outside cancels; grip cursor `IDC_SIZEWE` within ±6 px of outer edge; live width while dragging, saved on release, clamped at screen edge via `fit`; right-click → glass menu (`crate::menu`) with "Widget settings…" (opens Settings on page Widgets) and "Remove widget" (sets its on/off false). A click without movement still runs `click(zone)`.
- [ ] **Step 4:** tests PASS; manual: move music to the right strip and back; resize it; second display updates.
- [ ] **Step 5:** Commit "Widgets: move, resize, menu".

### Task 5: Settings text box and Widgets page

**Files:**
- Modify: `src/settings.rs`

**Interfaces:**
- Produces: `Kind::Text { placeholder: &'static str }`; `get_text(&self, key) -> String` / `set_text(&mut self, key, &str)` for `weather_city`, `stocks_symbols`; width rows use `Kind::Slider` keyed `width:<widget key>` with a "Reset size" `Kind::Button("Auto")`.
- [ ] **Step 1:** Implement the text box (click to focus, caret, typing, backspace/delete, arrows, Ctrl+A/C/V, Enter/blur saves; IME not required). Implementer's choice: a native `EDIT` child window styled to match, or drawn with the existing D2D text code.
- [ ] **Step 2:** Widgets page sections in this order: Now playing (existing rows + "App logo" toggle + width), Weather (on, city, °F, width), Resources (on, CPU, memory, GPU, network, width), Stocks (on, symbols, width), Notifications (on, show newest text, width), Tips. Sub-rows disabled while their widget is off. `reset_page` case 6 covers all.
- [ ] **Step 3:** Manual: type a city, close/reopen Settings, value kept; config.json shows it.
- [ ] **Step 4:** Commit "Settings: text box; widget options".

### Task 6: Resources widget

**Files:**
- Create: `src/widgets/resources.rs`

**Interfaces:**
- Produces: `pub fn cpu_percent(prev: (u64, u64, u64), now: (u64, u64, u64)) -> f32` (idle, kernel, user ticks; kernel includes idle), `pub struct Usage { cpu: f32, mem: f32, mem_used_gb: f32, mem_total_gb: f32, gpu: Option<f32>, down_bps: f64, up_bps: f64 }`, `ResourcesWidget`.
- [ ] **Step 1: Failing tests:** `cpu_percent_half_busy` (`cpu_percent((0,0,0),(50,100,0)) == 50.0`), `cpu_percent_no_time_is_zero`.
- [ ] **Step 2:** FAIL → implement sampler thread (1 s, paused while dock auto-hidden via a shared `AtomicBool`), GPU via PDH `\GPU Engine(*)\Utilization Percentage` summed per engine type 3D max, network via `GetIfTable2` deltas. Content by width: narrow CPU+mem numbers; medium + bars; wide + GPU/network if enabled. Click → `taskmgr.exe` via `apps::system_program`.
- [ ] **Step 3:** PASS; manual check.
- [ ] **Step 4:** Commit "Widgets: resources".

### Task 7: Weather widget

**Files:**
- Create: `src/net.rs` (moved `http_get` as `pub fn get(url: &str, max: usize) -> Result<Vec<u8>, String>`, agent "HarborDock"), `src/widgets/weather.rs`
- Modify: `src/update.rs` (use `crate::net::get`)

**Interfaces:**
- Produces: `pub fn parse_place(json: &[u8]) -> Option<(f64, f64, String)>`, `pub fn parse_now(json: &[u8]) -> Option<Weather>` (`Weather { temp: f32, code: u32, high: f32, low: f32 }`), `pub fn describe(code: u32) -> (&'static str, char)` (WMO code → word + Segoe Fluent glyph).
- URLs: `https://geocoding-api.open-meteo.com/v1/search?name={city}&count=1` and `https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,weather_code&daily=temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=1` (+ `&temperature_unit=fahrenheit`).
- [ ] **Step 1: Failing tests** with saved sample JSON strings: `parse_place_dubai`, `parse_now_reads_temp_code_high_low`, `parse_rejects_garbage` (`parse_now(b"<html>")` is `None`), `describe_codes` (0 → "Clear", 61 → "Rain", 95 → "Thunderstorm").
- [ ] **Step 2:** FAIL → implement; refresh every 15 min and when the city/unit changes; last value kept and greyed on failure; "Set city" when empty (click opens Settings Widgets page); click otherwise → `ms-weather:` or the forecast web page.
- [ ] **Step 3:** PASS; manual: set "Dubai", see temperature.
- [ ] **Step 4:** Commit "Widgets: weather".

### Task 8: Stocks widget

**Files:**
- Create: `src/widgets/stocks.rs`

**Interfaces:**
- Produces: `pub fn symbols(setting: &str) -> Vec<String>` (split on commas/spaces, upper-case, dedupe, max 10), `pub fn parse_quote(json: &[u8]) -> Option<Quote>` (`Quote { symbol, name, price: f64, change_pct: f64, market_open: bool }` from `chart.result[0].meta`: `regularMarketPrice`, `chartPreviousClose`, `longName|shortName`, `currentTradingPeriod`).
- URL: `https://query1.finance.yahoo.com/v8/finance/chart/{symbol}?range=1d&interval=1d`.
- [ ] **Step 1: Failing tests:** `symbols_cleans_input` (`" aapl,msft  aapl ,^gspc"` → `["AAPL","MSFT","^GSPC"]`), `parse_quote_change_pct` (price 110, prev 100 → 10.0), `parse_rejects_garbage`.
- [ ] **Step 2:** FAIL → implement; refresh 60 s while any market open else 15 min; rotate every 5 s when narrower than two quotes; green/red change; click → `https://finance.yahoo.com/quote/{symbol}`.
- [ ] **Step 3:** PASS; manual.
- [ ] **Step 4:** Commit "Widgets: stocks".

### Task 9: Notifications widget

**Files:**
- Create: `src/widgets/notices.rs`

**Interfaces:**
- Produces: `NoticesWidget`, `pub fn count_label(n: usize) -> String` ("", "1"…"99", "99+").
- [ ] **Step 1: Failing test:** `count_label_caps` (0 → "", 5 → "5", 150 → "99+").
- [ ] **Step 2:** FAIL → implement with `UserNotificationListener::Current()`: `RequestAccessAsync` once, `GetNotificationsAsync(NotificationKinds::Toast)` on `NotificationChanged` (fallback poll 5 s); newest app icon via `AppInfo().DisplayInfo().GetLogo`; title text only if `notices_text`. Click → open notification centre (`SendInput` Win+N). Access denied → bell without count, tip "Allow in Windows Settings → Privacy → Notifications".
- [ ] **Step 3:** PASS; manual: send a test toast, count goes up.
- [ ] **Step 4:** Commit "Widgets: notifications".

### Task 10: Playing app's logo in Now playing

**Files:**
- Modify: `src/media.rs` (`Now.app_icon: Option<Art>`), `src/widgets/music.rs`, `src/gfx.rs` (`MusicLook.app_icon`)

**Interfaces:**
- Produces: `fn app_icon(app: &str, px: i32) -> Option<Art>` in `media.rs`: `.exe` names → find the running process's path (`apps` window scan) → `apps::load_icon(path, px)`; Store app IDs → `shell:AppsFolder\{id}` via `apps::load_icon`. Cached per app.
- [ ] **Step 1:** Draw it as a small badge (≈ 40% of the cover size) on the cover's bottom-right corner with a soft shadow; when the cover is off, next to the title instead. Respects `now_playing_app_icon`.
- [ ] **Step 2:** Manual: Spotify and BitChord show their logos; Zen shows its logo.
- [ ] **Step 3:** Commit "Now playing: app logo".

### Task 11: Wrap-up

- [ ] Update `README.md` features list and `docs/superpowers/specs/...` status to "built".
- [ ] Full manual pass on both displays, light and dark, Mica/Acrylic/Liquid/Dark glass.
- [ ] Commit and push.

### Task 12: BatteryHub widget

**Files:**
- Create: `src/widgets/battery.rs`; Modify: `src/widgets/mod.rs` (WidgetId::Battery "battery"), `src/config.rs` (`battery_hub: bool`), `src/settings.rs` (rows)

- [ ] **Step 1: Failing tests:** `decode_id_reads_utf32_hex` ("0000007300000065..." → "semico:1A2C"), `latest_per_device` (last line per device wins, devices older than 3 h left out), `icon_from_name` (keyboard/headset/mouse guess).
- [ ] **Step 2:** FAIL → implement; read every 30 s; draw icon + % per device (bolt when charging, red at ≤20%); tip with names; click opens BatteryHub.exe.
- [ ] **Step 3:** PASS; manual: shows the keyboard and the Redragon device.
- [ ] **Step 4:** Commit "Widgets: BatteryHub".

### Task 13: Steam downloads widget

**Files:**
- Create: `src/widgets/steam.rs`; Modify: `src/widgets/mod.rs` (WidgetId::Steam "steam"), `src/config.rs` (`steam_downloads: bool`), `src/settings.rs` (rows)

- [ ] **Step 1: Failing tests:** `parse_manifest_progress` (name, BytesDownloaded, BytesToDownload from an .acf), `library_paths_from_vdf`, `idle_manifest_is_not_downloading`.
- [ ] **Step 2:** FAIL → implement; Steam path from `HKCU\Software\Valve\Steam\SteamPath`; read every 3 s while steam.exe runs; widget hidden (update → false) when nothing downloads; click → `steam://open/downloads`.
- [ ] **Step 3:** PASS; manual if a download is running.
- [ ] **Step 4:** Commit "Widgets: Steam downloads".
