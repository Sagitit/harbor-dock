# Settings redesign — cards that open (design)

Approved direction (proposal 1A, 2026-12-09): Windows 11 Settings style. Short pages of
cards; a card opens its own sub-page; coloured icons in the left menu; a search box.
This document is the map of where every option goes, for the owner to approve before
building.

## Why

Today Appearance and Widgets are long single scrolls with everything at the same level:
"everything in one scroll is too much, I get distracted". The goal is that any page fits
on one screen without scrolling, and you always know where you are.

## How it works

- **Left menu:** each page gets a small coloured rounded square behind its icon (like
  Windows 11 Settings). A **search box** sits above the menu.
- **A page** shows cards. A card = icon, name, a one-line summary of its current values
  (e.g. "52 px · Squircle · Liquid glass") and a `›`. Cards whose feature can be switched
  on or off (widgets, OLED care, auto-hide) also carry the switch on the card itself.
- **Clicking a card** slides its sub-page in from the right. The title becomes a
  breadcrumb ("Widgets › Weather") with a back arrow; Esc or Back slides it out.
- **Small pages stay flat:** a page with 6 rows or fewer has no cards (Clock & tray,
  Quick Settings, About).
- **Search:** typing lists matching options (title, and where it lives, e.g.
  "Corner roundness — Look › Shape & spacing"). Clicking one opens that place and briefly
  highlights the row.
- Right-click on a widget → "More settings…" opens straight onto that widget's sub-page.

## The map

**Look** (was Appearance)
- *Icons* — icon size, magnification, magnification spread, icon style, icon theme, glyph
  colour, icon shape, tile colour, show app names
- *Running app mark* — mark style, mark colour
- *Background* — dock background, steady blur, background opacity; liquid glass's five
  sliders when liquid glass is chosen
- *Shape & spacing* — outline, corner roundness, dock thickness, space between icons, gap
  below the dock

**Behaviour**
- *Hiding* (switch: auto-hide) — only when a window is in the way, hide delay, hide during
  full-screen apps
- *Apps & previews* — show open apps that aren't pinned, window previews, preview title
  size, bold preview titles
- *Starting* (switch: start with Windows) — how it starts, the note about the ways to start
- *Displays* — show the dock on, each dock shows only its display's apps
- *OLED care* (switch) — today's behaviour; the new OLED options (proposal 4) land here

**Animations**
- *Effects* — magic-lamp minimize, bounce when opening, reduce motion
- *Speed* — overall, dock icons, pop-ups, magic lamp, window previews

**Clock & tray** — flat, as today (4 rows + tip)

**Quick Settings** — flat, as today

**Widgets** — one card per widget, each with its on/off switch on the card:
Now playing, Weather, Resources, Stocks, BatteryHub, Steam downloads. Sub-page = that
widget's options + its width. The tip about moving/sizing stays at the bottom of the page.

**About** — flat, as today

## Not changing

Every option keeps its name in config.json, its wording and its control (switch, slider,
dropdown, text box). The window size, the glass look, the fonts and the page-enter
animation stay. Only where things live and how you reach them change.

## Left to the builder

Exact summary text per card, the card icons' colours (one colour per page, Windows-like),
search ranking (title matches before description matches).
