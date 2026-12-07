<div align="center">

<img src="assets/icon-256.png" width="112" alt="Harbor Dock icon">

# Harbor Dock

**A fast, glassy, macOS-style dock for Windows 11.**

A single 1.6 MB program written in Rust, drawn on the same GPU animation engine as Windows itself.

[![Windows 11](https://img.shields.io/badge/Windows-11-0078D4?style=for-the-badge&logo=windows11&logoColor=white)](#getting-started)
[![Rust](https://img.shields.io/badge/Rust-2024-CE422B?style=for-the-badge&logo=rust&logoColor=white)](#building-from-source)
[![Version](https://img.shields.io/github/v/release/Sagitit/harbor-dock?style=for-the-badge&label=version&color=8A63D2)](https://github.com/Sagitit/harbor-dock/releases/latest)
[![Download](https://img.shields.io/badge/Download-HarborDock.exe-2ea44f?style=for-the-badge&logo=github&logoColor=white)](https://github.com/Sagitit/harbor-dock/releases/latest/download/HarborDock.exe)
[![Vibe-coded](https://img.shields.io/badge/Vibe--coded-with_AI-D97757?style=for-the-badge&logo=claude&logoColor=white)](#how-this-was-made)

<br>

<img src="docs/dock.png" alt="Harbor Dock at the bottom of the screen, with apps on the left and the clock and tray on a glass island beside them" width="860">

</div>

<br>

## Highlights

<table>
<tr>
<td width="50%" valign="top">

### 🪟 Live window previews
Rest the mouse on an open app to see a live picture of each of its windows. Click one to switch to it, or its × to close it.

### 🧞 Magic-lamp minimize
A minimizing window bends into a funnel and pours into its dock icon, then pours back out when you click it.

### 🕒 Clock, tray and calendar
The clock and tray icons sit on their own glass island. The calendar rises out of the dock with your notifications on top: swipe one away or clear them all.

</td>
<td width="50%" valign="top">

### ⚡ Quick Settings
Wi-Fi, Bluetooth, volume, brightness, HDR, dark mode, night light, casting and more, one click from the dock.

### ✨ Glass everywhere
Menus, tray menus (even Discord's), previews and panels are frosted glass that rises from the dock. Animations run at your screen's full refresh rate: 240 Hz on a 240 Hz monitor.

### 🖥️ Built for real setups
Auto-hide that only gets out of the way when a window needs the room, a dock on every screen, and OLED care.

</td>
</tr>
</table>

<div align="center">
<img src="docs/menu.png" alt="A glass right-click menu rising from the dock" width="420">
&nbsp;
<img src="docs/settings.png" alt="The Harbor Dock settings window, styled like Windows 11 Settings" width="420">
</div>

## Getting started

1. Download **HarborDock.exe** from the [latest release](https://github.com/Sagitit/harbor-dock/releases/latest). There is nothing to install.
2. Double-click it. The dock appears at the bottom of your main screen.
3. Right-click the dock and choose **Start with Windows** to keep it.

> [!NOTE]
> The first time, Windows SmartScreen may say it "protected your PC", because the program isn't signed. Click **More info**, then **Run anyway**.

> [!TIP]
> Set the Windows taskbar to auto-hide, or right-click the dock and choose **Hide Windows taskbar**, so only the dock shows.

## Using it

| Do this | And this happens |
|---|---|
| **Click** an app | Opens it, brings it to the front, or minimizes it. With several windows, each click shows the next one. |
| **Middle-click** an app | Opens a new window. |
| **Right-click** an app | Its jump list (for example Steam's recent games), plus New window, Keep in dock / Unpin and Close. |
| **Drag** an icon | Reorders it. Drag an open app left of the divider to keep it, or drag a pinned icon up and off to remove it. |
| **Right-click** the dock | Settings, Auto-hide, Start with Windows, Show dock on, Quit. |
| **Click** the time | The calendar with your notifications. A small dot after the time means you have some. |
| **Click** network or volume | Quick Settings. Scroll on them to change the volume. |
| **Click** the **^** button | Hidden tray icons. Drag one onto the dock to keep it next to the clock. |
| **Right-click** a tray icon | The app's own menu, as glass. |

<details>
<summary><b>Everything it can do</b></summary>

<br>

**Window previews.** Rest the mouse on an open app and a live picture of each of its windows pops up above it. A minimized window uses its last available picture. Click a picture to switch to that window, or its × to close it. Turn off with "Show window previews" in the right-click menu.

**Magic-lamp minimize.** A minimizing window bends into a funnel and pours into its dock icon; click the icon and it pours back out. While it's on, Windows' own animations stay on for maximizing, opening and closing windows; Windows' minimize animation is only switched off for a moment around each minimize the dock sees coming (a dock icon click, a minimize button, Win+D, Win+M or Win+Down), so the two never play on top of each other. Turn off with "Magic-lamp minimize effect" to use Windows' own minimize animation.

**Clock and tray.** The apps stay centred on screen; the clock and tray sit beside them on a glass island of their own. It shows the tray icons you chose to show in Windows' taskbar settings. The rest wait behind the ^ button, in a small popup like Windows' (click, right-click and tooltips go to the app). Drag an icon out of the popup onto the dock to keep it next to the clock, or drag one off the island to hide it again; Windows' taskbar settings follow. Right-click a tray icon and its app's menu opens as a glass menu. This works for apps that use Windows' standard menus and for apps such as Discord that draw their own; Steam's can't be read, so it keeps its own look.

**Quick Settings.** The network, volume and battery icons open the dock's own Quick Settings: buttons for Wi-Fi, Bluetooth, mute, HDR, dark mode, night light, screen snip, project, cast, accessibility and live captions (the pencil picks which ones show; right-click one for its settings page), sliders for brightness (when the monitor allows it) and volume, and the battery. Right-click the icons for settings.

**Calendar and notifications.** The time and date open the dock's own calendar, which rises out of the dock with your notifications on top. Click a notification to open its app. Dismiss it with the × that appears on hover or by swiping it to the right, or use Clear all. The arrows, the mouse wheel or the arrow keys change the month, and the bell opens Windows' notification centre. Right-click the time for date/time settings, Task Manager and Show desktop. Panels close when you click their icon again or click elsewhere. Turn the whole island off with "Show clock and tray".

**Auto-hide.** The dock slides off-screen once the mouse leaves it. Push the mouse to the bottom edge of the screen, under the dock, to bring it back. With **smart hide** (on by default) it only hides when a window is in its way, such as a maximized app. Turn that off with "Only hide when a window is in the way" to always hide.

**OLED care** (Settings › Behaviour › Screen, off by default). The dock drifts a few pixels every couple of minutes and dims after two minutes without mouse or keyboard input, so nothing stays lit in one place.

**Icon shape.** Every app icon sits on the same rounded-square tile by default, so the dock looks tidy. Right-click › **Icon shape** to pick Rounded square, Circle or Original.

**Hide Windows taskbar.** Right-click › **Hide Windows taskbar** to hide it while the dock runs. It comes back when you untick it or quit the dock.

**Several screens.** Right-click › **Show dock on** › Main display, All displays, or one specific display (numbered left to right). With a dock on every display, tick **Each dock shows only apps on its display**. Each dock then lists just the windows on its screen, and pinned apps always show. Docks appear and disappear by themselves as screens are plugged in or removed.

</details>

## Customizing

Right-click the dock and choose **Settings…** (or run `HarborDock.exe --settings`). The settings window follows Windows 11's own Settings app: Mica, light and dark themes, your accent colour. It has pages for appearance, behaviour, the clock and tray, animations and displays, and every change applies instantly.

Everything is also in a plain settings file, `%APPDATA%\HarborDock\config.json` (About › Settings file). See `HOW-TO-CUSTOMIZE.txt` in the same folder for an explanation of each setting.

## Light on your PC

| | |
|---|---|
| 📦 **Size** | ~1.6 MB, a single .exe with nothing to install |
| 🧠 **Memory** | ~50 MB, including the live glass and previews |
| 💤 **Idle CPU** | ~0%. It only wakes up when windows open or close, or you use it. |

## Building from source

You need [Rust](https://rustup.rs) (GNU toolchain). From this folder:

```powershell
cargo build --release
```

The program is written to `target\release\harbor-dock.exe`. If the build fails with long-path errors, pick a short build folder first:

```powershell
$env:CARGO_TARGET_DIR = "C:\hd-build"
cargo build --release
```

## Known limits

- The dock sits on the bottom edge only.
- Jump lists show the items apps add themselves; Windows' own recent-files lists aren't read yet.
- Steam's tray menu keeps its own look (Steam turns off the accessibility interface needed to read it).

## How this was made

Harbor Dock is **vibe-coded**. I don't know how to code: every line was written by AI ([Claude Code](https://claude.com/claude-code)) from my descriptions of what I wanted, and each change was checked by a second AI ([Codex](https://github.com/openai/codex)) acting as code reviewer. My part was the idea, the taste, and a lot of testing on my own PC.

It's my daily dock, and it has been through many rounds of review for crashes, speed and disk use. Still, a human programmer has never read it, so treat it as a hobby project: if something breaks, [open an issue](https://github.com/Sagitit/harbor-dock/issues) and describe what you saw.

<div align="center">
<br>
<sub>Made for Windows 11 · Rust + Windows Composition · built with AI</sub>
</div>
