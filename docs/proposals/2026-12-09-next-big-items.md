# Next big items — proposals to pick from

Written overnight on 2026-12-09 for the owner to choose from. Nothing here is built yet.
Each item has a recommendation (★) and the main alternative.

---

## 1. Settings: easier to find things

**Today:** Settings already has 8 pages on the left (Appearance, Behaviour, Clock & tray,
Animations, Displays, Quick Settings, Widgets, About). The problem is inside the pages:
Appearance and Widgets are long single scrolls with everything at the same level.

★ **A. Windows 11 Settings style ("cards that open").** Each page shows a short list of
cards — icon, name, one-line summary of the current value, and a `›`. Clicking a card opens
its own sub-page with a back arrow and a breadcrumb ("Widgets › Weather"). Coloured icon
squares on the left menu, like Windows 11 Settings. A search box at the top that finds any
option and jumps to it.
- Good: short pages, nothing to scroll past, the look Windows users already know.
- Cost: the biggest change of the three; every option needs a home.

**B. Collapsible sections.** Same pages, but each group (e.g. "Icons", "Background",
"Weather") is a header you click to open/close, closed by default.
- Good: smaller change. Bad: still one scroll once you open a few.

---

## 2. Design presets (Apple-style / Windows-style / Custom)

What you described: not Apple's logos, but Apple's **design approach** — how macOS widgets,
panels and icons look and behave everywhere, like the macOS-style widgets on the site you
showed. One switch that makes the whole dock consistent.

★ **A. Three "looks" on top of the existing options.**
- **Glass (macOS-like):** liquid-glass background, rounded-square icons with soft depth,
  widgets as rounded tiles with big bold numbers and small grey labels (the macOS widget
  style), SF-like spacing, labels as floating text, springy animations, panels (clock,
  Quick Settings, menus) in the same glass.
- **Fluent (Windows 11):** Mica background, WinUI3 shapes and corner sizes, Segoe Fluent
  icons, the Windows accent colour, the calmer Windows motion.
- **Custom:** everything you have now, untouched.
Picking Glass or Fluent sets ~20 options at once; changing any one afterwards switches the
label to "Custom" (your changes kept).
- Our own drawings in that style, never Apple's actual icons, logos or name, so the
  public repo stays safe.

**B. Themes as files** (a JSON of all looks that people can share). More flexible, more
work, and harder to keep consistent. Could come after A.

---

## 3. Animations retune (and 60 Hz)

**Today:** speeds are set in four places (general, pop-ups, minimise, previews); most
motion uses fixed-length eases.

★ **A. One motion system.** Three named curves used everywhere — *quick* (hovers, ~120 ms),
*standard* (panels, ~220 ms, ease-out), *spring* (dock magnify, bounce, widget drag) — and
every animation uses one of them. Widget move/resize gets a spring follow; panels open with
a small scale + fade from where they were clicked.
- 60 Hz: animations run on the Windows compositor, which keeps them smooth at any refresh
  rate; the risk at 60 Hz is very short animations (<100 ms) looking like jumps. I'd test
  each one with the monitor forced to 60 Hz and record a slow-motion capture.

**B. Only fix what looks off** (a list, one by one). Smaller, but stays inconsistent.

---

## 4. OLED protection — is it enough?

**Today:** when on, the dock drifts by a few pixels every 2 minutes and dims to 30% after
2 minutes of no mouse/keyboard. Nothing is adjustable.

★ **Add, in Settings › Displays:**
- *Dim after* (1 / 2 / 5 / 10 min, never) and *dim to* (10–60%).
- *Hide completely when idle* (slides away after X minutes; comes back on mouse move).
- *Pixel shift amount* (small / medium).
- *Dim the clock's seconds* — the seconds digits are the most-changing static pixels.
- *Darker bright parts* — caps the brightest white (labels, indicators) a little.
These are cheap to add; the current behaviour stays the default.

---

## 5. Docs, startup guide, website content

★ Update the README and the first-run guide for widgets, design presets and the new
Settings once they land; add a `docs/site/` folder with plain-markdown pages
(features, screenshots, FAQ, changelog) that Codex can turn into the website. Best done
**after** items 1–3, so the screenshots don't go stale twice.
