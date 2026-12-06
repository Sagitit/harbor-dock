# Liquid Glass Icons Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Two Apple-style Liquid Glass icon styles, "Liquid glass (clear)" and "Liquid glass (colour)", that rebuild the icon art itself.

**Architecture:** `IconStyle` (src/gfx.rs) gains `GlassColor`. `restyle_pixels` (src/gfx.rs) rebuilds the icon's pixels per style from its glyph mask (blurred height maps lit from the top left); `tiled_icon` draws tile, rebuilt icon and tile edges. Settings and the dock menu list styles from `IconStyle::ALL`, so they pick up the new one by themselves.

**Tech Stack:** Rust, windows-rs (Direct2D, Windows.UI.Composition).

**Spec:** docs/superpowers/specs/2026-12-06-liquid-glass-icons-design.md

## Global Constraints

- Setting value "glass" stays the clear look; new value "glass-color" is the coloured look.
- Names shown: "Liquid glass (clear)" and "Liquid glass (colour)".
- Both follow Windows light/dark mode (`crate::settings::theme().0`).
- The icon art itself is rebuilt; no shrunken icon with a filter over it.
- No real refraction of what's behind; no light that moves with the mouse.

## Review Focus

- Full-square icons (Steam, Discord as squares): glass must keep only the logo, not a white square.
- Black-and-white logos (ChatGPT, Ollama) in clear mode: must read as white glass, not invisible on a clear tile.
- Light mode: clear glass logo must still stand out from a light dock.
- Very small icon sizes (32 px): edges and shadows must not smear the logo.
- Existing configs with "glass" keep working.

---

### Task 1: Style values and pixel rebuild

**Files:**
- Modify: `src/gfx.rs` (IconStyle, `restyle_pixels`, new tests module at the end)
- Modify: `src/config.rs` (help text for icon_style)

**Interfaces:**
- Produces: `IconStyle::GlassColor`; `IconStyle::from_setting("glass-color" | "glass colour" | "glass color") == GlassColor`; `restyle_pixels(px, w, h, info, style, surface, dark) -> Vec<u8>` handles `Glass` and `GlassColor`.

- [ ] **Step 1: Write failing tests** in `src/gfx.rs` `#[cfg(test)] mod tests`:
  - `from_setting_glass`: `from_setting("glass") == Glass`, `from_setting("glass-color") == GlassColor`, and `ALL` contains `(Glass, "glass", "Liquid glass (clear)")` and `(GlassColor, "glass-color", "Liquid glass (colour)")`.
  - `clear_glass_logo_reads_white`: a 32×32 transparent icon with a black 16×16 square in the middle; `analyze` then `restyle_pixels(.., Glass, .., dark=true)`; the centre pixel, unpremultiplied, has luminance > 0.8 and alpha > 0.5.
  - `clear_glass_casts_shadow`: in the same output, a pixel just below-right of the square (outside the logo) has alpha > 0 and luminance < 0.3.
  - `colour_glass_keeps_colour`: a 32×32 icon with a pure red (255,0,0) 16×16 square; `restyle_pixels(.., GlassColor, ..)`; the centre pixel's red channel > 2 × its green channel.
- [ ] **Step 2: Run** `cargo test --release` → expect compile failure (no `GlassColor`).
- [ ] **Step 3: Implement.** Add `GlassColor` to `IconStyle` and `ALL` (8 entries, after Glass), rename Glass's label to "Liquid glass (clear)", add the aliases. In `restyle_pixels`:
  - Two height maps: `crisp` (blur radius ≈ 1.2% of the logo's size) for edge highlights, `soft` (≈ 3%) for the body's gentle curvature, plus a shadow mask (blur ≈ 4%, shifted down by ≈ 3%).
  - Glass: body = white mixed 15% with the logo's colour, alpha 0.82 × mask (dark) / 0.9 (light); bright edge = white where `crisp` faces the light (strong, thin); a faint lighter rim all round the logo's edge; no black on the body; shadow (black, alpha ≈ 0.35 × shadow mask) outside the logo, under it.
  - GlassColor: keeps the logo's colours; same crisp bright edge (white, a bit softer); the same shadow outside the logo; for full-square icons the background stays (as in Skeuo) and is shaded by the shadow.
- [ ] **Step 4: Run** `cargo test --release` → all 4 pass.
- [ ] **Step 5: Commit** "Liquid glass styles: clear and colour pixel rebuild".

### Task 2: Draw the tiles and check on the dock

**Files:**
- Modify: `src/gfx.rs` (`tiled_icon`)

**Interfaces:**
- Consumes: `IconStyle::GlassColor`, `restyle_pixels` from Task 1.

- [ ] **Step 1: Tile for GlassColor:** colour from the icon (as Flat, badge colours included); under the icon a soft light from the top (white 0.22 → 0 by 45% height); after the icon a crisp bright inner rim along the top (gradient white 0.8 at top → 0 at 40% height, stroke ≈ 1.5 px) and a faint dark rim at the bottom.
- [ ] **Step 2: Placement:** Glass keeps only the logo of full-square icons (`centred(ts * 0.9)`); GlassColor draws full-square icons filling the tile (`fill_with_icon`), loose icons centred.
- [ ] **Step 3: Build and relaunch** (`relaunch.ps1`); with auto-hide off and a 1-px mouse nudge before each capture (OLED care dims when idle), capture the dock in "glass" and "glass-color", zoom 3×. Pass: clear logos read white with bright top edges and a shadow; colour icons keep their colours with shiny top edges and a floating logo. Restore the user's config afterwards.
- [ ] **Step 4: Commit and push** "Liquid glass (clear) and (colour) icon styles".
