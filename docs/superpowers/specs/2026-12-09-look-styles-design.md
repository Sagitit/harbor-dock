# Look styles: Apple, Apple glass, Liquid Glass, Windows, Custom

Date: 2026-12-09. Status: draft for the owner's approval.
Mock-up: `docs/superpowers/specs/2026-12-09-look-styles-mockup.html` (open in a browser; buttons
switch the styles; "Reduce transparency" and Dark/Light wallpapers too).

## Why

Harbor Dock's look today is its own mix of macOS and Windows 11. The owner wants one switch that
makes *everything* Harbor Dock draws look truly like one platform, and liked four looks enough to
want all of them. Success: picking a style changes the dock, its widgets, every pop-up, every menu
and the Settings window together, and each looks like it belongs on that platform.

## The styles

One setting, **Style**, in Settings → Look, with five choices. Names as the owner will see them:

| Style | What it is (mock-up letter) |
|---|---|
| **Apple** | Apple's widget style, like the Lumabar-style picture the owner showed: each piece is its own near-black card (#161618, 1 px edge at 7 % white, 18–20 px corners), big bold numbers, small grey labels (#98989F), a coloured 40 px app tile on the left of a widget, thin green bars (#30D158) and rings. Pop-ups are **bento grids** (tiles of different sizes fitted together, like macOS Control Center). Menus compact (≈24 px rows) with a blue (#0A84FF) highlight. Switches green. Sliders chunky white with their icon inside. Today in the calendar: red circle. (B) |
| **Apple glass** | The same cards and layouts in dark frosted glass (dark tint ≈ 58 % over a strong blur, 13 % white edge). (C) |
| **Liquid Glass** | Apple's Liquid Glass: the "regular" kind (frosted enough to read on any wallpaper, light dark tint ≈ 22 %), bent like a lens near its edges, a bright rim stronger on the top-left, a soft shine across the top, text with a faint shadow. Same layouts as Apple. Uses Harbor Dock's existing liquid glass capture. (E) |
| **Windows** | Proper Windows 11: dark acrylic, 8 px corners with a lighter top edge, one-colour Segoe Fluent icons, semibold numbers, the Windows accent colour for "on" tiles, bars, rings and sliders; app icons without tiles; a short line under open apps (longer, in accent colour, for the one in front); a soft square on hover; Quick Settings tiles with the name under them; notifications in their own panel above the calendar; roomy menu rows (≈32 px) with icons. (D) |
| **Custom** | Not a look of its own: just "my own settings". Shown whenever the look settings don't match one of the four styles exactly. Today's look is one such set of settings. (A) |

No shortcut hints in menus, as today (the mock-up shows some only as an example; *my call*: adding real shortcuts would be a behaviour change).

## What a style covers

Everything Harbor Dock draws: the dock (apps, widgets, clock/status area, separator, running
marks, name label), the right-click menus, the hidden-icons pop-up, Quick Settings, the calendar
(and its notifications), window previews, and the Settings window.

## How the switch behaves (decided)

- **Picking a style sets the look settings** it controls (background/glass, border, corner
  radius, icon style and shape, indicator style and colour, and the new style-only looks of
  pop-ups and menus). Settings that aren't about looks (auto-hide, widgets on/off, clock seconds…)
  are never touched.
- **Changing any look setting by hand moves the switch to Custom** (owner's decision), and
  everything else on screen stays exactly as it was. For that to work, **every part of a style is a
  real setting**, including the ones that are new: pop-up layout (Apple bento / Windows / Classic),
  menu look (compact / roomy), dock pieces (separate cards / one bar), slider and switch look, and so
  on. A style is only a set of values for those settings. Each new setting gets a control in the
  Settings window, in the Look page, under the Style picker. Custom is never a look of its own.
- **Picking Custom in the switch** changes nothing on screen; it just means "I'll set things myself".
  Earlier hand-made settings are not restored automatically (*my call*; simpler and predictable).
- **Light and dark:** every style follows Windows' light/dark setting, as the dock does today.
  Light versions: Apple → white cards (#FFFFFF, 6 % black edge, dark text); Apple glass → light
  frosted cards; Liquid Glass → the same glass with a light tint and dark text; Windows → light
  acrylic (#F3F3F3 family) as Windows 11 does.
- **Reduce transparency:** when Windows "Transparency effects" is off, every glass style turns
  frosty and nearly solid (≈ 93 % tint, no blur, no lens), keeping its shapes and colours. It
  never switches style.
- **Reduce motion** (existing setting) applies unchanged in every style.

## Calls made after the builder check (owner to check)

- **Content stays the same in every style.** Where the mock-up shows different content (one battery device instead of two, no H/L in weather, a title row and "›" in Apple menus), that was a mock-up shortcut. Each widget and menu shows the same things in every style; only its look changes.
- **Liquid Glass pop-ups get the real lens and rim.** They already do today when the dock is in liquid glass (`gfx::Rounded` swaps the blur for the liquid lens), so this is reuse, not new capture work.
- **Settings window keeps its new card layout** (the Settings redesign, already built in b28d923). Styles change only its colours, materials and corners, not its menu or pages. The mock-up's Settings menu is out of date.
- **Accent colour:** Windows style reads the Windows accent and follows changes live (as `settings::theme()` already does). Apple styles use Apple's fixed colours (blue #0A84FF highlight, green #30D158 switches/bars).

## Built in stages

Each stage ships on its own, is tested on the owner's dock (filmed), reviewed by Codex, and pushed
only with the owner's OK. Every stage leaves today's settings looking exactly as today.

1. **Shared look + the dock.** Gather the look into one shared place (see "How", below). The
   Style setting and switch in Settings. The dock, widgets, clock/status area, name label and
   running marks in all five styles.
2. **Menus.** Right-click menus and the tray icons' menus.
3. **Quick Settings and the calendar.** Bento grids for the three Apple styles; Windows 11
   layout for Windows.
4. **Hidden icons, window previews, the Settings window.**

## How (what the code has today, and the decided direction)

Today (mapped 2026-12-09):
- The dock has one look struct, `config::Glass` (config.rs, built by `Config::glass()`), used for
  all its glass islands via `Dock::glass_r` (dock.rs). Liquid glass, mica, acrylic and Windows
  blur paths already exist there.
- Pop-ups (calendar.rs, quick.rs, overflow.rs, menu.rs) and preview.rs each build their panel
  the same way (backdrop blur + `gfx::panel_tint` + content) but each has its own `RADIUS = 8.0`,
  hard-coded edge colour, hover alphas, font names and sizes in its own `paint()`.
- Widgets draw through widgets/paint.rs with a `Face` font enum and `Ctx.light`.
- The Settings window is custom-drawn with its own palette (`settings::Pal`).
- Light/dark is read two ways: `settings::theme()` (UISettings) and `tiles::dark_mode()`
  (registry). These should become one.

Decided direction:
- **One shared look description** (a `Look`/theme value) derived from the Style plus light/dark
  plus reduce-transparency, holding everything the drawings need: surface kind (solid / frosted /
  liquid / acrylic), tints, edge, corner radii (outer and inner, inner = outer − gap so nested
  corners run parallel), hover and pressed fills, accent, "on" colour, switch colours, slider
  style, font faces and a type scale (smallest label 12 px), row heights, icon treatment.
  Every drawing (dock, widgets, pop-ups, menus, previews, Settings) reads from it instead of its
  own numbers. The Look is always built from the config fields, so today's settings render exactly as now.
- **Layouts are settings too**, not tied to a style: pop-up layout Apple (bento) / Windows 11 /
  Classic (today's), menu look compact / roomy, dock pieces cards / one bar. Styles just pick them.
- **Glass follows the liquid-glass skill's rules:** the "regular" (frosted) kind on panels and
  menus; one glass surface per pop-up with lighter tiles inside it (no glass on glass); no
  partial opacity on glass; the lens and rim from the existing liquid code.
- **Live switching:** a style change goes through the existing config reload path
  (`watch_config` → `Dock::reload_config` → `rebuild`); open pop-ups re-read the Look on next
  layout/paint.
- **Every option in the Settings window**, as with all Harbor Dock features.

## Goals

- All five styles look true to their platform across every part listed above.
- Switching is instant and live; no restart.
- Someone who never touches Style sees exactly today's look (their settings show as Custom).

## Non-goals

- No Apple or Microsoft logos, artwork or fonts that aren't on Windows (Segoe UI Variable and
  Segoe Fluent Icons stand in for SF Pro / SF Symbols).
- No change to behaviour (what clicking does, what's shown), only looks and layouts.
- No new animation work in this project. (Separately parked: switching click-opened pop-ups to
  no-overshoot springs and glass that "materializes" instead of fading, per the apple-motion-feel
  and liquid-glass-motion skills.)

## Anti-goals (would make it a failure even if it works)

- Today's look changing for someone who never touches Style, or the owner losing their own settings.
- A style that's only half applied (e.g. Apple dock with Windows menus) once all stages are done.
- Text that's hard to read on glass over a busy or bright wallpaper (hold 4.5:1).
- Flicker or a visible rebuild flash when switching style.

## Approaches considered

1. **Dock only** — a preset that just sets the dock's existing settings. Quick, but pop-ups and
   menus would stay Windows-style; the owner wanted the whole thing. Not chosen.
2. **Dock plus pop-ups, in stages, with mock-ups first** — chosen by the owner. Each stage is
   usable on its own.
3. **Also change behaviour** (Control Center behaviours, Mac menu behaviour) — bigger and riskier;
   not asked for. Not chosen.

## Left to the builder

- Exact names and shape of the shared Look type, where it lives, and how config stores the style
  (e.g. `style: "apple" | "apple-glass" | "liquid" | "windows" | "custom"`).
- Exact pixel values not listed here, matched to the mock-up.
- How to decide the switch shows Custom: compare the look settings with each style's values (*my call*:
  compare, so going back to a style's exact values by hand shows that style again).
- Order of work inside a stage.
