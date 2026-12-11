<div align="center">

<img src="assets/icon-256.png" width="112" alt="Not Another Dock icon">

# Not Another Dock

Previously published as Harbor Dock.

**A fast, glassy dock for Windows 11, with widgets, live previews and a magic-lamp minimize.**

A single 2.5 MB program written in Rust, drawn on the same GPU animation engine as Windows itself.

[![Windows 11](https://img.shields.io/badge/Windows-11-0078D4?style=for-the-badge&logo=windows11&logoColor=white)](#getting-started)
[![Rust](https://img.shields.io/badge/Rust-2024-CE422B?style=for-the-badge&logo=rust&logoColor=white)](#building-from-source)
[![Version](https://img.shields.io/github/v/release/Sagitit/not-another-dock?style=for-the-badge&label=version&color=8A63D2)](https://github.com/Sagitit/not-another-dock/releases/latest)
[![Download](https://img.shields.io/badge/Download-NotAnotherDock.exe-2ea44f?style=for-the-badge&logo=github&logoColor=white)](https://github.com/Sagitit/not-another-dock/releases/latest)

<br>

<img src="docs/dock.png" alt="Not Another Dock at the bottom of the screen: battery, stocks, resources and weather widgets, the apps and a Recycle Bin, then the clock and tray on a glass island" width="960">

<sub><b>Widgets</b> · <b>apps</b> · <b>Recycle Bin</b> · <b>clock and tray</b>, each on its own piece of glass</sub>

</div>

<br>

> [!TIP]
> **New in 1.2:** drag anything onto the dock to pin it, an optional Recycle Bin, widgets that scroll when you make them small, and smooth, springy widget resizing. [See what changed](https://github.com/Sagitit/not-another-dock/releases/tag/v1.2.0).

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

### 🧩 Widgets on the dock
Now playing (with the app's logo), weather, PC resources, stocks, notifications, your wireless devices' batteries (from BatteryHub), Steam downloads, and [Codex and Claude Code usage](#usage-widgets), on glass beside the apps. Drag them to either side, and drag their edge to resize them: what's inside glides into place, and a widget made too small to show everything scrolls with the mouse wheel.

### 🎨 Six icon styles
Flat, Liquid glass, Clay, Monochrome, Material You or Freeform, in light or dark, tinted with your accent colour or each app's own.

</td>
<td width="50%" valign="top">

### 📌 Drag to pin, and a Recycle Bin
Drop a file, shortcut or app from Explorer, the desktop or Start onto the dock to keep it there. Turn on the Recycle Bin to get one at the end of the dock: drop files on it, or right-click it to empty it.

### ⚡ Quick Settings
Wi-Fi, Bluetooth, volume, microphone, brightness for each screen, HDR, dark mode, night light, casting and more, one click from the dock. Pick your speakers or mic right there, and drag the tiles into your own order.

### ✨ Glass everywhere
Menus, tray menus (even Discord's), previews and panels are frosted glass that rises from the dock. Animations run at your screen's full refresh rate: 240 Hz on a 240 Hz monitor.

### 🖥️ Built for real setups
Auto-hide that only gets out of the way when a window needs the room, a dock on every screen, and OLED care.

### 🎛️ Settings for everything
A settings window like Windows 11's own: the speed of every animation, Reduce motion, which sliders Quick Settings shows, and much more. Changes apply instantly.

</td>
</tr>
</table>

## See it in action

<div align="center">

<img src="docs/widgets.png" alt="Four widgets on glass: BatteryHub with a mouse at 40% and a keyboard at 73%, stocks for AAPL and MSFT, CPU and memory use with bars, and the weather" width="845">
<br><sub>Widgets: BatteryHub, stocks, resources and weather. Drag an edge to resize: the contents glide, and past the smallest or largest size the glass stretches like a rubber band</sub>

<br>

<a href="docs/dock.mp4"><img src="docs/dock.gif" alt="The mouse gliding along the dock, icons growing under it" width="720"></a>
<br><sub>Icons grow under the mouse (<a href="docs/dock.mp4">MP4</a>)</sub>

<br>

<a href="docs/quick-settings.mp4"><img src="docs/quick-settings.gif" alt="Quick Settings opening from the dock, then tiles being dragged into a new order" width="380"></a>
&nbsp;&nbsp;
<img src="docs/quick-settings.png" alt="Quick Settings with tiles, a brightness slider for each screen, volume and microphone" width="330">
<br><sub>Quick Settings: open it, then drag tiles around in edit mode (<a href="docs/quick-settings.mp4">MP4</a>)</sub>

<br>

<img src="docs/icon-styles.png" alt="The same dock in six icon styles: Flat, Liquid glass, Clay, Monochrome, Material You and Freeform" width="860">
<br><sub>The six icon styles</sub>

<br>

<img src="docs/menu.png" alt="A glass right-click menu rising from the dock" width="420">
&nbsp;
<img src="docs/settings.png" alt="The Animations page of the settings window, with speed sliders" width="420">
<br><sub>Glass menus, and the settings window</sub>

</div>

## Getting started

1. Download **NotAnotherDock.exe** from the [latest release](https://github.com/Sagitit/not-another-dock/releases/latest).
2. Double-click it and choose **Install**. It goes in your own apps folder (no admin needed) and starts. Choose **Just run it** to run it without installing.
3. Right-click the dock and choose **Start with Windows** to keep it. In **Settings > Behaviour > How it starts** pick **Normal** (with your other startup apps), **Early** (before them, without their wait) or **Service** (a small Windows service starts the dock the moment you sign in, before anything else). Service asks for your OK in a Windows prompt.

Installed standalone builds can check for new versions in **Settings > About**. Automatic installation requires a release signed by the publisher selected when the dock was built. With the current unsigned builds, download a new installer from the official release page and choose **Update**. Store builds get updates through Microsoft Store. To uninstall, open **Settings > Apps > Installed apps**, find Not Another Dock and choose **Uninstall**.

> [!NOTE]
> Windows may warn about unsigned standalone installers. If Defender reports a threat, leave the flagged file quarantined while it is investigated.

> [!TIP]
> Set the Windows taskbar to auto-hide, or right-click the dock and choose **Hide Windows taskbar**, so only the dock shows.

## Using it

| Do this | And this happens |
|---|---|
| **Click** an app | Opens it, brings it to the front, or minimizes it. With several windows, each click shows the next one. |
| **Middle-click** an app | Opens a new window. |
| **Right-click** an app | Its jump list (for example Steam's recent games), plus New window, Keep in dock / Unpin and Close. |
| **Drag** an icon | Drop between icons to reorder them. Drop a pin onto the centre of another pin to group them. Drag an open app left of the divider to keep it, or drag a pinned icon up and off to remove it. |
| **Drop** a file, shortcut or app on the dock | Pins it where you let go. Dropped on the Recycle Bin, it's recycled. |
| **Right-click** the dock | Settings, Auto-hide, Start with Windows, Show dock on, Quit. |
| **Click** the time | The calendar with your notifications. A small dot after the time means you have some. |
| **Click** network or volume | Quick Settings. Scroll on them to change the volume. |
| **Click** the **^** button | Hidden tray icons. Drag one onto the dock to keep it next to the clock. |
| **Right-click** a tray icon | The app's own menu, as glass. |
| **Drag** a widget | Moves it to either side of the apps. Drag its outer edge to resize it; right-click it for its options. |
| **Scroll** on a small widget | Shows its other items, sliding up or down. |

<details>
<summary><b>Everything it can do</b></summary>

<br>

**Window previews.** Rest the mouse on an open app and a live picture of each of its windows pops up above it. A minimized window uses its last available picture. Click a picture to switch to that window, or its × to close it. Turn off with "Show window previews" in the right-click menu.

**Magic-lamp minimize.** A minimizing window bends into a funnel and pours into its dock icon; click the icon and it pours back out. While it's on, Windows' own animations stay on for maximizing, opening and closing windows; Windows' minimize animation is only switched off for a moment around each minimize the dock sees coming (a dock icon click, a minimize button, Win+D, Win+M or Win+Down), so the two never play on top of each other. Turn off with "Magic-lamp minimize effect" to use Windows' own minimize animation.

**Clock and tray.** The apps stay centred on screen; the clock and tray sit beside them on a glass island of their own. It shows the tray icons you chose to show in Windows' taskbar settings. The rest wait behind the ^ button, in a small popup like Windows' (click, right-click and tooltips go to the app). Drag an icon out of the popup onto the dock to keep it next to the clock, or drag one off the island to hide it again; Windows' taskbar settings follow. Right-click a tray icon and its app's menu opens as a glass menu. This works for apps that use Windows' standard menus and for apps such as Discord that draw their own; Steam's can't be read, so it keeps its own look.

**Quick Settings.** The network, volume and battery icons open the dock's own Quick Settings: buttons for Wi-Fi, Bluetooth, mute, HDR, dark mode, night light, screen snip, project, cast, accessibility and live captions (the pencil picks which ones show; right-click one for its settings page), sliders for brightness (one per screen, when the monitor allows it), volume and the microphone, and the battery. The arrow next to the volume or microphone slider picks which speakers or microphone to use. Click the pencil to add or take away tiles, and drag a tile to move it. Settings › Quick Settings picks which sliders show. Right-click the icons for settings.

**Calendar and notifications.** The time and date open the dock's own calendar, which rises out of the dock with your notifications on top. Click a notification to open its app. Dismiss it with the × that appears on hover or by swiping it to the right, or use Clear all. The arrows, the mouse wheel or the arrow keys change the month, and the bell opens Windows' notification centre. Right-click the time for date/time settings, Task Manager and Show desktop. Panels close when you click their icon again or click elsewhere. Turn the whole island off with "Show clock and tray".

**Widgets** (Settings › Widgets). Now playing shows the song, its cover with the playing app's logo, and the play buttons. **Weather** shows the temperature and sky for your city (from Open-Meteo, no account needed). **Resources** shows CPU, memory, graphics and network use; click it for Task Manager. **Stocks** shows prices and today's change for the symbols you choose (from Yahoo Finance), taking turns when they don't all fit. **Notifications** shows how many are waiting and the newest app's logo. **BatteryHub** shows the battery of each wireless keyboard, mouse or headset the BatteryHub app tracks. **Steam downloads** appears only while Steam downloads or updates a game, with its progress. Drag a widget to move it to either side of the apps, drag its outer edge to resize it, and right-click it to remove it or open its settings. While you resize, the glass follows the mouse and what's inside glides to its new place: items that now fit fade in, and items that no longer fit fade out. Past its smallest or largest size the glass stretches a little, like a rubber band, and springs back when you let go. A widget too small to show everything shows as many items as fit; scroll on it to see the others (stocks also take turns by themselves). BatteryHub can include devices you hid from the taskbar in BatteryHub.

**Drag to pin** (Settings › Dock › Apps & previews, on by default). Drag a file, folder, shortcut or app from Explorer, the desktop or Start onto the dock. The icons make room, and it's pinned where you let go.

**Dock folders.** Hold one pin over the centre of another to preview their folder, then release to group them. Drag onto an existing folder to add another pin. The translucent folder shows up to four app icons until you click it to open the full grid. Edit the name in the flyout and press Enter. Drag a tile back onto the dock or use **Move to dock** to move it with the keyboard. The pin animates into place, and a folder with one remaining app becomes a regular pin. Choose **Ungroup folder** to bring all its pins back.

**Pill spacing.** Open **Settings → Look → Shape & spacing → Space between pills** to adjust the gaps around the apps, widgets, and clock and tray. Set it to **0** for one continuous dock with faint dividers between sections.

**Recycle Bin** (Settings › Dock › Apps & previews, off by default). Adds the Recycle Bin at the end of the dock. Its icon shows whether it's empty or full. Click it to open it, drop files on it to recycle them, or right-click it to empty it (Windows asks first).

**Auto-hide.** The dock slides off-screen once the mouse leaves it. Push the mouse to the bottom edge of the screen, under the dock, to bring it back. With **smart hide** (on by default) it only hides when a window is in its way, such as a maximized app. Turn that off with "Only hide when a window is in the way" to always hide.

**OLED care** (Settings › Behaviour › Screen, off by default). The dock drifts a few pixels every couple of minutes and dims after two minutes without mouse or keyboard input, so nothing stays lit in one place.

**Icon styles.** Every app icon sits on the same rounded-square tile by default, so the dock looks tidy. Settings › Appearance picks the style (Flat, Liquid glass, Clay, Monochrome, Material You or Freeform), the shape (Rounded square, Circle or Original), light or dark icons, and for Monochrome and Material You a plain, accent or per-app colour.

**Animations.** Settings › Animations sets the speed of everything at once, or of each part on its own: dock icons, pop-ups, the magic lamp and more. **Reduce motion** swaps big moves for short fades.

**Hide Windows taskbar.** Right-click › **Hide Windows taskbar** to hide it while the dock runs. It comes back when you untick it or quit the dock.

**Several screens.** Right-click › **Show dock on** › Main display, All displays, or one specific display (numbered left to right). With a dock on every display, tick **Each dock shows only apps on its display**. Each dock then lists just the windows on its screen, and pinned apps always show. Docks appear and disappear by themselves as screens are plugged in or removed.

</details>

## Customizing

Right-click the dock and choose **Settings…**. The settings window follows Windows 11's own Settings app: Mica, light and dark themes, your accent colour. It has pages for appearance, behaviour, the clock and tray, animations, displays and Quick Settings, and every change applies instantly.

Everything is also in a plain settings file, `%APPDATA%\HarborDock\config.json` (About › Settings file). See `HOW-TO-CUSTOMIZE.txt` in the same folder for an explanation of each setting.

## Light on your PC

| | |
|---|---|
| 📦 **Size** | ~2.5 MB, a single .exe that installs itself |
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

## Usage widgets

Turn on **Codex Usage** or **Claude Usage** in **Settings → Widgets**. Select **Open guide** in the widget's settings for local setup instructions. A wide widget shows the 5-hour percentage above the weekly percentage. Drag its outer edge to change its width, and scroll over a compact widget to switch windows. Click the widget for reset countdowns and the age of the last reading. An em dash means that window has no current reading. The widget uses the provider's desktop app icon when Windows can find it.

**Codex Usage.** Install a current Codex CLI and sign in to it with ChatGPT. The dock finds `codex.exe` through your Windows `PATH` or a standard global npm installation. Restart the dock after installing the CLI or changing `PATH`. While the dock is visible, Not Another Dock runs the Codex app server over local stdio to request quota information about every five minutes. [Codex App Server rate limits](https://learn.chatgpt.com/docs/app-server#6-rate-limits-chatgpt)

**Claude Usage.** **Open guide** also saves the [PowerShell status line helper](docs/claude-usage-statusline.ps1) under `%USERPROFILE%\.not-another-dock\usage` and provides the correct path to use in an example `statusLine` entry. If you already have a status line, keep your existing command. A PowerShell status line can call the helper in the same script with `-StatusLineJson $json -SnapshotOnly` after reading Claude Code's stdin into `$json`.

```json
{
  "statusLine": {
    "type": "command",
    "command": "powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy RemoteSigned -File \"C:\\Users\\you\\.not-another-dock\\usage\\claude-usage-statusline.ps1\""
  }
}
```

If you used the earlier example, replace its `statusLine.command` with the updated command. `RemoteSigned` applies to the PowerShell process started by the status line command. If your organization uses Group Policy to block the helper, ask your administrator about a permitted status line helper.

Claude Code provides subscription rate limits after the first response in an eligible session. The helper saves only the 5-hour and 7-day percentages, reset timestamps, and observation time in `%LOCALAPPDATA%\HarborDock\claude-usage.json`. The dock displays the last saved reading and its age. To stop saving readings, remove the helper from your status line. You can also delete the snapshot file. [Claude Code status line data](https://code.claude.com/docs/en/statusline#available-data)

## Support diagnostics

Use **Settings → About → Diagnostics** to start an opt-in recording, then reproduce the problem. The report keeps recent app events, relative timing, the Not Another Dock version, the Windows build, and numeric error codes. This helps diagnose problems with app launches, Quick Settings, audio, display controls, rendering, settings, widgets, and updates. It excludes usernames, window titles, paths, clipboard contents, network names, and widget inputs.

Use **Copy support log** to inspect the report. **Discard recording** clears an active session, and you can leave recording off entirely. In a build that offers automatic delivery, **Stop** sends a nonempty report through Cloudflare to Not Another Dock’s private GitHub support inbox. The Store build saves reports in memory for manual copying. See the [privacy policy](PRIVACY.md) for the full list of fields and controls.

## Code signing policy

The standalone releases are currently unsigned. [Sagitit](https://github.com/Sagitit) maintains the repository, reviews changes, and approves releases. The [Windows build](https://github.com/Sagitit/not-another-dock/actions/workflows/windows-build.yml) produces installer artifacts from this repository for signing.

To enable automatic installation in a signed standalone build, set `DOCK_UPDATE_SIGNER_SHA256` at compile time to the 64-character SHA-256 fingerprint of the expected signing certificate. In GitHub Actions, set it as a repository variable of the same name. The updater checks the file digest, embedded version, Windows Authenticode trust, and exact signer before it stages the installer and again before it runs it. If the signing certificate changes, distribute a new build with the replacement fingerprint through a trusted channel.

See the [privacy policy](PRIVACY.md) for the app's network requests and optional support diagnostics.

## Known limits

- The dock sits on the bottom edge only.
- Jump lists show the items apps add themselves; Windows' own recent-files lists aren't read yet.
- Steam's tray menu keeps its own look (Steam turns off the accessibility interface needed to read it).

## Credits

Built with the help of AI ([Claude Code](https://claude.com/claude-code), reviewed by [Codex](https://github.com/openai/codex)). Found a bug? [Open an issue](https://github.com/Sagitit/not-another-dock/issues).

<div align="center">
<br>
<sub>Made for Windows 11 · Rust + Windows Composition</sub>
</div>
