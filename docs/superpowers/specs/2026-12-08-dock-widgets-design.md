# Dock widgets: weather, resources, stocks, notifications — movable and resizable

Date: 2026-12-08. Status: draft, waiting for the owner's approval.

## Why

The owner wants glanceable information on the dock bar itself, next to the now-playing
widget, and wants to arrange it their way: drag widgets into the order they like and make
each one as wide or narrow as they like. Today the only widget is now-playing, with a fixed
layout.

## Goals

- Four new widgets on the dock bar: **Weather**, **Resources**, **Stocks**, **Notifications**.
- Every widget, including the existing **Now playing**, can be:
  - **moved** by dragging it along the dock bar (press, hold, drag, drop — like dragging an
    app icon);
  - **resized** by dragging its edge; it shows more as it gets wider.
- Every widget can be turned on/off and tuned on the **Widgets** page in Settings, with a
  width slider there too (rule: every feature's options live in Settings).
- Widgets look like the music widget: same height as the dock, same glass, same hover pill,
  same label-on-hover behaviour.

## Non-goals

- No widgets floating off the dock or on the desktop.
- No new data accounts or API keys for the user to set up.
- Not the Settings window redesign — that's a separate project done after this one.
- No user-made / third-party widgets.

## Anti-goals (would make it a failure even if it works)

- A dock that becomes cluttered or very wide by default: new widgets start **off**; the user
  turns on the ones they want.
- Widgets that make the dock stutter: no per-frame CPU work; data is fetched off the dock's
  thread; drawing happens only when what's shown changes.
- Dragging a widget must never be confused with clicking it (a click still does the click
  action; a drag needs the same 6-pixel movement threshold app icons use).
- Network widgets (weather, stocks) must fail quietly: show the last known value greyed with
  a "couldn't update" label, never an error box.

## Where widgets sit

Today: `[ now playing ] [ apps ] [ tray · clock ]` — now playing is its own glass island on
the left of the apps (`layout.music_left`), the status area its own island on the right.

New: two widget strips, one each side of the apps:

```
[ left strip: widgets… ] [ apps ] [ right strip: widgets… ] [ tray · clock ]
```

- Each widget is its own glass island, with the same gap between islands as today.
- The left strip starts as today's position of now playing; the right strip sits just before
  the tray island. Both are empty-able.
- Dragging a widget can drop it anywhere in either strip (owner said "let me drag them as I
  want"). *Builder/owner call: two strips is the proposal; one strip only is the fallback if
  it's much harder.*
- Default order when a widget is first turned on: appended to the end of the left strip.

## Moving

- Press on a widget and move 6+ pixels (scaled): the widget lifts (slightly larger, like a
  dragged app icon) and follows the mouse; the other widgets slide apart to show where it
  will land (same glide animation as app reordering).
- Drop: it settles in the gap. Order is saved in config immediately.
- Esc or dropping outside the dock cancels and it glides back.
- A widget cannot be dragged into the apps area or onto the tray island; dragging off the
  dock does **not** remove it (turning off is done in Settings or by right-click → "Remove
  widget").
- Right-click on any widget: small glass menu with "Widget settings…" (opens Settings on the
  Widgets page) and "Remove widget".

## Resizing

- Hovering within ~6 px of a widget's **outer edge** (the edge away from the apps) shows a
  left-right resize cursor; dragging it changes the width live, the dock re-lays out as it
  goes.
- Each widget has a minimum and maximum width (in the dock's scale): roughly 1 to 4 icon
  widths, per widget below. Width is saved in config (in "dock pixels at 100%", so it scales
  with display DPI).
- The widget redraws for its new width; what it shows depends on width (below). Content
  changes at width thresholds rather than squashing text.
- Settings has the same width as a slider per widget, plus "Reset size".
- **Auto width until the user sizes it** *(decided by Claude, owner can change)*: a widget
  starts in "auto" width, which fits its content like Now playing does today (the island
  glides wider/narrower as songs change). Once the user drags its edge or moves the slider,
  that width is fixed and saved; short content then leaves glass to spare. "Reset size" goes
  back to auto. So milestone 1 (Now playing on the slot) keeps today's behaviour exactly.

## When things don't fit *(decided by Claude, owner can change)*

- The apps stay centred on the screen, as today; strips grow outwards from them.
- When the whole row (left strip, apps, right strip, tray) would run off the screen, first
  the whole row shifts to stay on screen (today's overhang rule, extended to both strips);
  if it still doesn't fit, widgets are drawn narrower, down to their minimum widths, largest
  first (without changing their saved widths); if it still doesn't fit, the last widgets in
  each strip are hidden until there's room.
- A live resize stops growing when the row reaches the screen edge.

## Several displays *(decided by Claude, owner can change)*

- Widget order, strips and widths are the same on every dock (one `widget_order` and one
  width per widget in config). Moving or resizing on one dock re-lays out the others
  straight away (the config-changed path every dock already listens to).

## The shared widget slot (approach A, chosen by the owner)

Turn today's now-playing island code (`MusicArea`, `make_music`, `redraw_music`,
`music_zone`, `music_press/release`, `update_music_hover`, the `QL/QM/QW` property-set
values) into a general slot that any widget plugs into. The slot owns:

- the glass island and its sprite, position and width (compositor property-set values per
  slot, so magnification shifts it like today's `MUSIC_LEFT` expression);
- hover pill, pressed look, label-on-hover, label wait;
- drag-to-move, drag-edge-to-resize, right-click menu;
- redraw only when the widget's "what's shown" key changes.

A widget only provides:

- `key()` — text that changes when what it shows changes;
- `draw(width, look) -> zones` — draws itself for a given width and returns clickable zones;
- `click(zone)` / `tip(zone)` — what a click does and the hover label;
- `min/max width`, default width;
- `wanted()` — whether it's showing now (e.g. now playing hides when nothing plays).

Now playing becomes the first widget on this slot with no visible change in behaviour
(seek bar, buttons, art, cover refresh all keep working). That's the first milestone and is
checked before the new widgets are built.

Data for every widget is gathered off the dock's thread and handed over with a posted
message (like `WM_APP_MEDIA` today); the dock then redraws only widgets whose key changed.

## The widgets

### Weather
- Shows: condition icon + temperature. Wider: + condition word ("Cloudy"); widest: + city
  and today's high/low.
- Hover label: "Cloudy · 24° · H 27° L 18° · Dubai".
- Click: opens the Windows Weather app (MSN Weather) if installed, else the forecast page
  for the city in the browser.
- Data: **Open-Meteo** (free, no key): geocoding API to turn the city name into a location,
  forecast API for current temperature, weather code, daily high/low. Refresh every 15 min
  and on wake/network back.
- Settings: city (text box), °C / °F, on/off, width.
- No location permission prompts: the city is typed in once. If no city is set, the widget
  shows "Set city" and clicking it opens Settings.

### Resources
- Shows: CPU % and memory % with small bars. Wider: + GPU % ; widest: + network down/up
  speed.
- Hover label: "CPU 12% · Memory 48% (7.7 of 16 GB) · GPU 9%".
- Click: opens Task Manager.
- Data: CPU from `GetSystemTimes`, memory from `GlobalMemoryStatusEx`, GPU from the Windows
  performance counters for GPU engines, network from `GetIfTable2`. Every 1 s, but only
  while the dock is visible (paused while auto-hidden).
- Settings: which items to show (CPU, memory, GPU, network toggles), on/off, width.

### Stocks
- Shows: symbol + price + today's change % (green up / red down). Several symbols: rotates
  every 5 s at narrow widths; wide enough → shows two or three side by side.
- Hover label: full name, price, change, "as of 15:32".
- Click: opens the symbol's page in the browser.
- Data: Yahoo Finance's public chart endpoint (unofficial, no key). Refresh every 60 s while
  the market is open, every 15 min otherwise. Owner accepts it may break someday; failing
  shows the last price greyed.
- Settings: symbols (text box, comma separated, e.g. `AAPL, MSFT, ^GSPC`), on/off, width.

### Notifications
- Shows: bell + count of notifications in Windows' notification centre. Wider: + the newest
  notification's app icon; widest: + its title text, one line.
- Hover label: newest notification's app and title.
- Click: opens Windows' notification centre (Win+N).
- Data: `UserNotificationListener` (checked on this PC: access status "Allowed" for an
  unpackaged program). Updates on its change event; falls back to polling every 5 s if the
  event isn't available. If access is denied, shows the bell with no count and the hover
  label says how to allow it.
- Settings: on/off, width, "Show newest notification text" (privacy toggle, default off).

### Now playing (existing)
- Gains the playing app's logo (asked for by the owner after approval): a small badge on
  the cover's corner (next to the title when the cover is off), with an "App logo" switch in
  Settings.
- Otherwise unchanged behaviour; gains move + resize. Narrow: art + buttons only; wider: + title; full:
  + artist and bar (today's layout). Existing Now playing settings stay.

## Settings

- Widgets page sections: one per widget (Now playing, Weather, Resources, Stocks,
  Notifications), each with its on/off, width slider and its options, then Tips.
- Needs a new **text box** row type (Settings has toggles, sliders, choices, buttons, notes
  today) for the weather city and stock symbols.
- Config: new keys per widget (on/off, width, options) and one `widget_order` list naming
  widgets with their strip, e.g. `["left:music", "left:weather", "right:resources"]`.
  Missing/unknown entries are ignored; newly enabled widgets get appended.

## Constraints

- Rust, `windows` crate 0.58, Windows.UI.Composition, Direct2D drawing — same as the rest
  of the dock. No new crates unless unavoidable.
- HTTP via WinHTTP, as `update.rs` already does.
- The dock's `with_dock` borrow rule: data arriving during a nested message pump must retry
  (the TIMER_* retry pattern), not be dropped.
- Works on several displays (each dock has its own slot visuals; settings and data are shared).
- Light/dark glass and every background (incl. Liquid, Acrylic, Mica, Steady blur).

## Left to the builder

- Exact pixel sizes, minimum/maximum widths and the width thresholds for each content level.
- Icon drawing for weather conditions (Segoe Fluent Icons glyphs or simple drawn shapes).
- How the text box is implemented in the Settings window.
- Exact refresh timing details and caching.
- Splitting into commits/milestones (slot + now playing first is required).

## Added later (owner's requests, 2026-12-09)

### BatteryHub
- Shows each wireless device BatteryHub tracks: a small device icon (keyboard / mouse /
  headset, guessed from its name) and its battery %, with a lightning bolt while charging.
  Low (20% or under) shows red. Hover label: each device's name and %.
- Data: BatteryHub's own history file (`%LOCALAPPDATA%\WirelessBattery\battery_history.tsv`:
  time, device id as UTF-32 hex, %, charging) — the latest line per device, only devices seen
  in the last 3 hours; names from its `DeviceAliases` and hidden devices from `HiddenDevices`
  (`HKCU\Software\WirelessBattery`). Read every 30 s. Click opens BatteryHub.
- If BatteryHub isn't installed or has no devices: "No devices".
- Settings: on/off, width.

### Steam downloads
- Only on the dock while Steam is downloading or updating a game: the game's name, % and a
  progress bar (several at once: the one furthest along, "+2" after it). Goes away when done.
- Data: Steam's library manifests (`steamapps\appmanifest_*.acf` in every library from
  `libraryfolders.vdf`): `BytesDownloaded` / `BytesToDownload` while the update flag is set.
  Read every 3 s while Steam runs. Click opens Steam's Downloads page (`steam://open/downloads`).
- Settings: on/off, width.
