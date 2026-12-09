# Look styles, stage 1 (shared look + the dock) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Style switch in Settings → Look (Apple, Apple glass, Liquid Glass, Windows, Custom) that restyles the dock, its widgets, the clock/status area, the name label and the running marks.

**Architecture:** A style is only a set of values for look settings (`src/look.rs`). Picking one writes those values into `Config`; the switch shows whichever style the settings match, else Custom. One new setting, `widget_look` ("classic" | "apple" | "windows"), carries the text/card look of widgets and the status area. Two new background words, `card` and `card-glass`, give the Apple cards their light/dark versions. Windows "Transparency effects off" frosts every glass. Pop-ups and menus are later stages.

**Tech Stack:** Rust 2024, windows-rs (Composition, Direct2D, DirectWrite), `cargo test`.

**Spec:** `docs/superpowers/specs/2026-12-09-look-styles-design.md` (mock-up next to it).

## Global Constraints

- Someone who never touches Style sees exactly today's look; their settings show as Custom.
- Changing any look setting by hand shows Custom; nothing else on screen changes.
- Every option has a control in the Settings window.
- Every style follows Windows' light/dark setting.
- Transparency effects off: glass turns frosty and nearly solid (≈93 % tint, no blur, no lens), shapes and colours kept; it never switches style.
- Smallest label text 12 px (at 100 % scale) in the apple and windows widget looks.
- No shortcut hints, no content changes: each widget shows the same things in every look.
- Apple colours: card #161618 (light: #FFFFFF), edge 7 % white (light: 6 % black), label grey #98989F (light: #6E6E73), green #30D158, blue #0A84FF. Windows: accent from `settings::theme().1`, follows changes live.
- Repo is public: commit as 182165808+Sagitit@users.noreply.github.com; end messages with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`; push only after the owner's OK.

## Review Focus

1. A config from before this change (no `widget_look`, no `style`) loads, looks exactly as before, and the switch shows Custom.
2. Picking a style, then changing one look setting by hand: switch shows Custom, nothing else changes; setting it back shows the style again.
3. Switching Windows dark ↔ light while on Apple: cards go white with dark text, live, without restarting.
4. Transparency effects off while on Liquid Glass: frosted, readable, no lens capture running; turning it back on restores the lens.
5. Switching style while a widget is held, hovered or resizing doesn't flash or leave the old look on one island.

---

### Task 1: Style table, apply and match

**Files:**
- Create: `src/look.rs` (add `mod look;` in `src/main.rs`)
- Modify: `src/config.rs` (new field `widget_look: String`, default `"classic"`, serde default so old files load)

**Interfaces:**
- Produces: `pub const STYLES: [(&str, &str); 4]` = `[("apple","Apple"),("apple-glass","Apple glass"),("liquid","Liquid Glass"),("windows","Windows")]`; `pub fn apply_style(cfg: &mut Config, id: &str)`; `pub fn current_style(cfg: &Config) -> &'static str` (an id from STYLES or `"custom"`).

The look fields a style owns, and their values:

| field | apple | apple-glass | liquid | windows |
|---|---|---|---|---|
| background_color | `card` | `card-glass` | `liquid` | `acrylic` |
| background_blur | false | true | true | true |
| border_color | `#FFFFFF12` | `#FFFFFF21` | `#FFFFFF2E` | `#FFFFFF14` |
| corner_radius | 20 | 20 | 22 | 8 |
| icon_style | `flat` | `flat` | `flat` | `freeform` |
| icon_shape | `squircle` | `squircle` | `squircle` | (unchanged by `select_icon_style("freeform")`) |
| icon_background | `auto` | `auto` | `auto` | `auto` |
| indicator_style | `dot` | `dot` | `dot` | `line` |
| indicator_color | `#FFFFFFE0` | `#FFFFFFE0` | `#FFFFFFE0` | `accent` |
| widget_look | `apple` | `apple` | `apple` | `windows` |

`apply_style` sets icon style through `cfg.select_icon_style`. `current_style` compares the fields above case-insensitively (colours by full `#RRGGBBAA`, numbers within 0.5); for windows it ignores `icon_shape`.

- [ ] **Step 1: Write the failing tests** in `src/look.rs`:

```rust
#[test] fn todays_defaults_show_custom() { assert_eq!(current_style(&Config::default()), "custom"); }
#[test] fn each_style_matches_itself_after_apply() {
    for (id, _) in STYLES { let mut c = Config::default(); apply_style(&mut c, id); assert_eq!(current_style(&c), id); }
}
#[test] fn one_hand_change_shows_custom_and_undoing_it_shows_the_style() {
    let mut c = Config::default(); apply_style(&mut c, "apple");
    c.corner_radius = 12.0; assert_eq!(current_style(&c), "custom");
    c.corner_radius = 20.0; assert_eq!(current_style(&c), "apple");
}
#[test] fn applying_a_style_leaves_behaviour_settings_alone() {
    let mut c = Config { auto_hide: true, clock_seconds: true, icon_size: 61.0, ..Config::default() };
    apply_style(&mut c, "windows");
    assert!(c.auto_hide && c.clock_seconds); assert_eq!(c.icon_size, 61.0);
}
#[test] fn an_old_config_without_widget_look_loads_as_classic() {
    let c: Config = serde_json::from_str("{}").unwrap(); assert_eq!(c.widget_look, "classic");
}
```

- [ ] **Step 2: Run** `cargo test look::` — Expected: FAIL (module/functions missing).
- [ ] **Step 3: Implement** `look.rs` and the `widget_look` field per the table.
- [ ] **Step 4: Run** `cargo test look::` — Expected: 5 passed. Then `cargo test` — Expected: all pass.
- [ ] **Step 5: Commit** `git add src/look.rs src/main.rs src/config.rs && git commit -m "Look styles: style table, apply and match"`

### Task 2: Card backgrounds, accent marks, transparency off, one dark source

**Files:**
- Modify: `src/config.rs` (`Config::glass`), `src/look.rs`, `src/tiles.rs`, `src/settings.rs` (`theme()`), `src/dock.rs` (indicator colour ~:612)

**Interfaces:**
- Consumes: Task 1.
- Produces: `pub fn look::dark() -> bool` (the one dark-mode source: `tiles::dark_mode()`; `settings::theme()` takes its bool from it, keeping its accent and the `icon_theme` override as today); `pub fn look::transparency() -> bool` (HKCU `...\Themes\Personalize\EnableTransparency`, missing = on); `pub fn look::frost(g: Glass) -> Glass` (tint alpha → 237, `blur=false`, `liquid=false`, `grain=false`, `mica=false`, keeps `light` and border); `Config::glass()` handles `card` → dark (22,22,24,255) / light (255,255,255,255), border dark `#FFFFFF12` / light `#0000000F`; `card-glass` → dark (28,28,30,148) / light (246,246,248,170) with blur; then applies `frost` when `!look::transparency()`. `indicator_color == "accent"` draws in `settings::theme().1`.

- [ ] **Step 1: Write the failing tests** (pure functions; dark passed in): add `Config::glass_with(&self, dark: bool, transparency: bool) -> Glass` and have `glass()` call it with `look::dark()`, `look::transparency()`.

```rust
#[test] fn card_is_solid_black_in_dark_and_white_in_light() {
    let c = Config { background_color: "card".into(), ..Config::default() };
    assert_eq!(c.glass_with(true, true).tint, (22,22,24,255));
    let l = c.glass_with(false, true); assert_eq!(l.tint, (255,255,255,255)); assert!(l.light);
}
#[test] fn transparency_off_frosts_liquid_glass_without_the_lens() {
    let c = Config { background_color: "liquid".into(), ..Config::default() };
    let g = c.glass_with(true, false); assert!(!g.liquid && !g.blur); assert_eq!(g.tint.3, 237);
}
#[test] fn transparency_off_keeps_a_light_glass_light() {
    let c = Config { background_color: "card-glass".into(), ..Config::default() };
    assert!(c.glass_with(false, false).light);
}
#[test] fn todays_backgrounds_are_unchanged_with_transparency_on() {
    for bg in ["system","liquid","acrylic","mica","#1C1C1E66"] {
        let c = Config { background_color: bg.into(), ..Config::default() };
        let (a, b) = (c.glass_with(true, true), c.glass_with(true, true));
        assert_eq!((a.tint, a.blur, a.liquid), (b.tint, b.blur, b.liquid));
    }
}
```

(The last test pins today's behaviour: before implementing, record today's `glass()` results for those five in dark mode and assert those literal values instead of comparing two calls.)

- [ ] **Step 2: Run** `cargo test config::` — Expected: FAIL (`glass_with` missing).
- [ ] **Step 3: Implement** as in Interfaces. Settings' `BACKGROUNDS` gains `("card","Apple card","card",false)` and `("card-glass","Apple glass card","card-glass",true)`; `MARK_COLORS` gains `("accent","Windows accent","accent")`. `liquid::` capture must not start when `frost` turned liquid off (it keys on `glass().liquid`, so check `build_scene`).
- [ ] **Step 4: Run** `cargo test` — Expected: all pass.
- [ ] **Step 5: Live re-read:** a change to `EnableTransparency` arrives as WM_SETTINGCHANGE ("ImmersiveColorSet"), which already sets TIMER_REBUILD (main.rs ~:601). Confirm by toggling Transparency effects in Windows Settings with the dock running on Liquid Glass; Expected: dock frosts within a second and returns on toggle back.
- [ ] **Step 6: Commit** `"Look styles: Apple card backgrounds, accent marks, transparency off frosts the glass"`

### Task 3: Widget look values

**Files:**
- Modify: `src/look.rs`, `src/widgets/mod.rs` (`Ctx` gains `look: &'a WidgetLook`), `src/dock.rs` (builds it where `Ctx` is made, ~:2825)

**Interfaces:**
- Produces:

```rust
pub enum Family { Classic, Apple, Windows }
pub struct WidgetLook {
    pub family: Family,
    pub ink: (f32,f32,f32),      // main text
    pub sub: (f32,f32,f32),      // small labels
    pub good: (f32,f32,f32),     // bars, rings: Apple green #30D158, Windows accent, Classic = today's
    pub big: f32,                // number size, px at 100 %
    pub big_weight: u32,         // 700 Apple, 600 Windows, today's for Classic
    pub small: f32,              // label size, ≥ 12 for Apple/Windows
    pub app_tile: bool,          // Apple: 40 px coloured tile with the widget's glyph at the left
}
pub fn widget_look(cfg: &Config, light: bool, accent: (f32,f32,f32)) -> WidgetLook
```

- [ ] **Step 1: Failing tests:** `classic_matches_todays_values` (ink white/black by `light`, `app_tile` false, sizes equal to today's literals read from paint.rs/weather.rs before the change); `apple_labels_are_grey_and_at_least_12px` (sub == #98989F dark, #6E6E73 light, small ≥ 12, `app_tile`); `windows_bars_use_the_accent`.
- [ ] **Step 2: Run** `cargo test look::` — Expected: FAIL.
- [ ] **Step 3: Implement** and thread `look` into `Ctx`.
- [ ] **Step 4: Run** `cargo test` — Expected: all pass (widget tests in widgets/*.rs build their `Ctx` with `widget_look(&Config::default(), false, …)`).
- [ ] **Step 5: Commit** `"Look styles: widget look values"`

### Task 4: Widgets drawn in each look

**Files:**
- Modify: `src/widgets/paint.rs` (helpers), `src/widgets/{weather,battery,resources,stocks,steam,files}.rs`, `src/gfx.rs` `draw_music` (~:998)

**Interfaces:**
- Consumes: `Ctx.look` from Task 3.
- Produces in paint.rs: `fn app_tile(ctx, dc, x, y, glyph: char, colour) -> f32` (draws the 40·s tile, returns the x where text starts); `fn big_text(...)` / `fn small_text(...)` using `look.big/small/ink/sub`; `fn bar(...)` uses `look.good`.

Per family (match the mock-up's dock row):
- **Classic:** draws exactly as today (no code path change other than reading the same values from `look`).
- **Apple:** coloured app tile at left (weather blue, battery green, resources teal ring, stocks green/red by change, steam dark blue, music = album art as the tile), big bold number, grey label under it, thin green bars and rings.
- **Windows:** no app tile; Segoe Fluent glyph in `ink`; semibold number; accent bars/rings; label in `sub`.

- [ ] **Step 1: Failing test** in widgets/mod.rs: `classic_widget_widths_are_unchanged` — draw each widget offscreen with the Classic look and assert its `Drawn.w` equals today's (record today's widths first, as literals). And `apple_widgets_leave_room_for_the_tile`: Apple `Drawn.w` ≥ Classic + 40·s.
- [ ] **Step 2: Run** `cargo test widgets::` — Expected: second test FAILS.
- [ ] **Step 3: Implement** helpers, then each widget.
- [ ] **Step 4: Run** `cargo test` — Expected: all pass.
- [ ] **Step 5: Visual check:** with config backed up (dock stopped), for each of the five styles set it, start the dock in test mode, run `dockshot.ps1`, compare against the mock-up's dock row; restart in normal mode; restore config and compare hashes.
- [ ] **Step 6: Commit** `"Look styles: widgets in Apple and Windows looks"`

### Task 5: Clock/status area, name label, running marks

**Files:**
- Modify: `src/gfx.rs` `draw_status` (~:1213), `draw_label` (~:823), `StatusLook` (set at dock.rs ~:3961), dock.rs indicator drawing (~:548-615)

- **Clock, Apple:** time 15 px bold `ink`, date 12 px `sub` under it. **Windows:** time and date both 12 px regular, right-aligned, as the Windows taskbar. **Classic:** today.
- **Name label, Windows:** small rectangle, 4 px corners, acrylic-grey (dark #2C2C2C / light #F9F9F9) with 1 px edge, 12 px text. **Apple / Classic:** today's dark pill (light mode: white pill, dark text). Liquid Glass keeps today's glass drop.
- **Running marks, Windows:** `line` mark, 3·s high, 16·s wide, in the accent. (Spec's "longer for the app in front" needs foreground tracking the dock doesn't have; *Ruling: left out of stage 1*.)

- [ ] **Step 1: Failing tests:** `StatusLook` built for Classic equals today's (compare fields); `apple_clock_date_is_grey_and_12px`.
- [ ] **Step 2: Run** `cargo test` — Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test` — Expected: all pass. Visual check as Task 4 Step 5.
- [ ] **Step 5: Commit** `"Look styles: clock, name label and running marks per look"`

### Task 6: Style switch in Settings

**Files:**
- Modify: `src/settings.rs` (Look page, page 0; `get_choice`, `set_choice` ~:1388, search entries)

- New **Style** card at the top of the Look page: row `style`, `Choice` of the four STYLES plus "Custom" (always listed). `get_choice("style")` = `look::current_style(&cfg)`. Choosing a style calls `look::apply_style`; choosing Custom changes nothing. Card summary shows the style's name.
- New row `widget_look` ("Widget look": Classic / Apple / Windows) in the Look page's existing card for the dock background and outline.
- Light/dark and Transparency: no new rows (they follow Windows).

- [ ] **Step 1: Failing test** (settings.rs tests): `choosing_custom_changes_nothing` and `the_style_row_reads_custom_for_todays_defaults`, through the same `get_choice`/`set_choice` the UI uses (construct the settings state the way existing settings tests do).
- [ ] **Step 2: Run** `cargo test settings::` — Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo test` — Expected: all pass.
- [ ] **Step 5: Hand check:** open Settings, pick each style, watch the dock change live; change corner roundness by hand → switch reads Custom; set it back → style name returns.
- [ ] **Step 6: Commit** `"Look styles: Style switch in Settings"`

### Task 7: Film, review, hand over

- [ ] Back up config (dock stopped). Film the dock in each of the five styles, dark and light, and with Transparency effects off on Liquid Glass (test mode, then restart in normal mode). Restore config; compare hashes.
- [ ] Codex read-only review of the stage's diff (background run, as in memory `codex-reviews`); fix real findings with a failing test first.
- [ ] Show the owner the clips; push only on their OK.
