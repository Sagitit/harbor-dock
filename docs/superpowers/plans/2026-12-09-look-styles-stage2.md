# Look styles, stage 2 (menus) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** Right-click menus, tray icon menus (and the drop-down lists that use the same menu) follow the Style: Apple styles get compact macOS-like menus; Windows and Custom keep today's Windows 11 menus.

**Architecture:** One new look setting, `menu_look` ("roomy" = today, "compact" = Apple). `look::menu_look(...)` turns it into a `MenuLook` of sizes and colours; `src/menu.rs` reads it when a menu opens and uses it instead of its constants. All menus go through `menu.rs` (dock, tray via traymenu.rs, Quick Settings, Settings drop-downs).

**Spec:** `docs/superpowers/specs/2026-12-09-look-styles-design.md`.

## Global Constraints

- "roomy" renders exactly as today (all sizes and colours unchanged).
- Apple compact: rows ≈24 px (13 px text), highlight filled Apple blue #0A84FF with white text, 6 px highlight corners, 10 px panel corners, switches green #30D158 when on, ticks white-on-blue on the highlighted row else blue.
- Apple, Apple glass and Liquid Glass set "compact"; Windows sets "roomy". Changing it by hand shows Custom.
- Every option has a Settings control; no shortcut hints; same content in every look.

## Review Focus

1. An old config (no `menu_look`) opens menus exactly as today.
2. Compact menus with groups (fold/unfold), fields (typing) and rich rows (Steam downloads) still fit and hit-test correctly.
3. Switching style while a menu is open doesn't crash; the next menu shows the new look.
4. Light mode Apple menus: dark text, blue highlight with white text.

---

### Task 1: `menu_look` setting, style values, Settings row

**Files:** `src/config.rs`, `src/look.rs`, `src/settings.rs`

- Config `menu_look: String`, default `"roomy"`, help-text line.
- `look::Values` gains `menu_look` ("compact" for the three Apple styles, "roomy" for Windows); `apply_style` sets it, `current_style` compares it.
- Settings: row `menu_look` ("Menus": Roomy (Windows) / Compact (Apple)) in the Look page's "Widgets and clock" section, renamed "Widgets, clock and menus"; added to `get_choice`, `set_choice`, Look reset, and the tests' `ALL_KEYS`.

- [ ] Tests first: `an_old_config_without_menu_look_loads_as_roomy`; existing `each_style_matches_itself_after_apply` covers the new field; `one_menu_change_shows_custom` (apply apple, set roomy → custom).
- [ ] Run, see them fail; implement; `cargo test` all pass.

### Task 2: `MenuLook` values

**Files:** `src/look.rs`

```rust
pub struct MenuLook {
    pub row_h: f32, pub font: f32, pub inset: f32, pub radius: f32, pub hl_radius: f32,
    /// Some: the highlight is filled with this colour and its text turns white (Apple).
    pub hl_fill: Option<(f32, f32, f32)>,
    /// Switch track when on, and the tick: None = the Windows accent (today).
    pub on: Option<(f32, f32, f32)>,
    pub tick: Option<(f32, f32, f32)>,
}
pub fn menu_look(cfg: &Config) -> MenuLook
```

Roomy = today's constants (ROW_H 34, FONT 13, INSET 5, RADIUS 8, highlight radius 4, all None). Compact = row 24, font 13, inset 5, radius 10, hl radius 6, hl_fill #0A84FF, on #30D158, tick #0A84FF.

- [ ] Tests first: `roomy_menus_are_todays` (every field), `compact_menus_are_apple_blue_and_green`. Fail, implement, pass.

### Task 3: Menus drawn with the look

**Files:** `src/menu.rs`

- `Menu` stores `look: MenuLook`, read (`Config::load().0`) when a menu opens (`run_with`/`drop_down` setup, before `layout`).
- Replace `ROW_H`, `FONT`, `INSET`, `RADIUS` uses with `self.look.*`; the highlight uses `hl_radius`, and when `hl_fill` is Some, fills with it (held: darker) and draws that row's text, glyph and tick in white; switches use `on` when Some; ticks use `tick` when Some. Header/label/separator sizes scale with `row_h / 34` only where they would otherwise not fit (compact keeps today's header and label heights).
- [ ] Test first: `compact_rows_are_shorter` on the pure row-height function used by `layout` (extract `fn row_height(e: &Entry, look: &MenuLook) -> f32` from `layout`; roomy returns today's heights for each entry kind).
- [ ] `cargo test` all pass; release build; film a dock right-click menu in Custom, Apple, Liquid Glass and Windows (config backed up first, test mode, then normal mode, config hash checked).

### Task 4: Review and hand over

- [ ] Codex read-only review of the diff; fix real findings test-first.
- [ ] Show the owner the pictures; push only on their OK.
