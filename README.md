# Harbor Dock (prototype)

A lightweight, macOS/GNOME-style dock for Windows 11, written in Rust on the Windows Composition
engine (the same GPU animation layer WinUI is built on).

## Using it

- **Run:** double-click `dist\HarborDock.exe`. The dock appears at the bottom of your main screen.
- **Click** an app: opens it, brings it to the front, or minimizes it if it's already in front.
  If it has several windows, clicking again cycles through them.
- **Window previews:** rest the mouse on an open app and a live picture of each of its windows
  pops up above it. Click a picture to switch to that window, or its Ã— to close it. Turn off in
  the right-click menu ("Show window previews").
- **Magic-lamp minimize:** a minimizing window bends into a funnel and pours into its dock icon;
  click the icon and it pours back out. Turn off in the right-click menu ("Magic-lamp minimize
  effect") to get Windows' own shrink into the icon. While it's on, Windows' own
  minimize/maximize animation is switched off (only until the dock quits), so the two never
  play on top of each other and maximizing is instant.
- **Clock and tray:** the apps stay centred on screen; the clock and tray sit beside them on a
  glass island of their own. It shows the tray icons you chose to show in Windows' taskbar
  settings; the rest wait behind the ^ button, in a small popup like Windows' (click, right-click
  and tooltips go to the app). Drag an icon out of the popup onto the dock to keep it next to
  the clock, or drag one off the island to hide it again (Windows' taskbar settings follow).
  Right-click a tray icon and its app's menu opens as a glass menu too, for apps that use
  Windows' standard menus (apps that draw their own menus show them as usual).
  The network, volume and battery icons open the dock's own Quick Settings: buttons for Wi-Fi,
  Bluetooth, mute, HDR, dark mode, night light, screen snip, project, cast, accessibility and live
  captions (the pencil picks which ones show; right-click one for its settings page), brightness
  (when the monitor allows it) and volume sliders, and the battery. Scroll on the icons to change the volume;
  right-click them for settings. The time and date open the
  dock's own calendar, which rises out of the dock with your notifications on top: click one to
  open its app, the x that appears on hover (or swipe it to the right) to dismiss it, or Clear all (arrows, the mouse wheel
  or arrow keys change the month; its bell button opens Windows' notification centre). A small
  dot after the time means you have notifications. Right-click the time for date/time
  settings, Task Manager, Show desktop. Panels close when you click their icon again or click
  elsewhere.
  Turn off with "Show clock and tray" in the right-click menu.
- **Middle-click:** opens a new window of that app.
- **Drag** an icon left or right to reorder. Drag an open app (right of the divider) into the
  pinned section to keep it in the dock. Drag a pinned icon up and off the dock (it fades)
  and let go to remove it.
- **Right-click** an app: its own jump list (for example Steam's recent games, Store, Library and Friends), then New window, Keep in dock / Unpin, Close window(s). The dock's menus are glass panels that rise out of the dock, with switches for on/off settings; groups such as Icon shape unfold in place.
- **Right-click** an empty part of the dock: Customize, Customization guide, Auto-hide dock,
  Start with Windows, Show dock on, Quit.
- **Auto-hide:** when on, the dock slides off-screen once the mouse leaves it. Push the mouse to
  the bottom edge of the screen, under where the dock sits, to bring it back. Works best with
  the Windows taskbar also set to auto-hide.
- **Smart hide** (on by default with auto-hide): the dock only hides when a window is in its way,
  such as a maximized app. When nothing covers it, it stays visible. Turn it off in the
  right-click menu ("Only hide when a window is in the way") to always hide.
- **OLED care** (Settings > Behaviour > Screen, off by default): for OLED screens. The dock drifts
  a few pixels every couple of minutes and dims after two minutes without the mouse or keyboard,
  so nothing stays lit in one place.
- **Icon shape:** every app icon sits on the same rounded-square tile by default, so the dock
  looks tidy. Right-click â†’ **Icon shape** to pick Rounded square, Circle, or Original.
- **Hide Windows taskbar:** right-click â†’ **Hide Windows taskbar** to hide it while the dock runs.
  It comes back when you untick it or quit the dock.
- **Several screens:** right-click the dock â†’ **Show dock on** â†’ Main display, All displays, or
  one specific display (numbered left to right). With a dock on every display, tick
  **Each dock shows only apps on its display** so each dock lists just the windows on that screen
  (pinned apps always show). Docks appear and disappear by themselves as screens are plugged in
  or removed.

## Customizing

Right-click the dock and choose **Settingsâ€¦** (or run `HarborDock.exe --settings`). The settings
window follows Windows 11's own Settings app (Mica, light/dark theme, your accent colour), with pages
for appearance, hiding, the clock and tray, animations and displays. Every change applies instantly.

Everything is also in a plain settings file you can edit (About â†’ Settings file), and the
**Customization guide** explains every setting in it.

Settings are stored in `%APPDATA%\HarborDock\config.json`.

## Measured on this PC

| | |
|---|---|
| Program size | ~540 KB, a single .exe with nothing to install |
| Memory | ~14 MB private |
| CPU when idle | ~0% (only wakes up when windows open or close) |

## Rebuilding from source

Needs Rust (rustup, GNU toolchain). From this folder:

```
cargo build --release
```

The new .exe is written to `C:\Users\<you>\.harbor-dock-build\release\harbor-dock.exe`.

## Known limits (prototype)

- Bottom edge only.
- Jump lists show the items apps add themselves; Windows' own recent-files lists aren't read yet.
