# Look styles, stage 3 (Quick Settings and calendar) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task.

**Goal:** Quick Settings and the calendar match the approved concept (`docs/superpowers/specs/2026-12-09-look-styles-mockup.html`, functions `quick()` and `calendar()`): bento cards floating apart for the Apple styles, notifications in their own panel above the calendar for Windows.

**History:** a first pass only recoloured today's pop-ups (one panel, same layout). The owner rejected it: "it looks nothing like the concept". This plan replaces it. The `popup_look` setting, its Settings row and style values from that pass stay.

**Architecture:**
- **Floating cards:** `gfx::Rounded` gains a list of card rectangles. When set, its mask is one surface with those rounded rectangles (not the stretched nine-grid), anchored top-left and moving with the content picture during the open animation, so the glass shows only under the cards and the gaps show the desktop. Same for the outline.
- **Layouts as pure functions** (testable): `quick::bento(...)` and `calendar::geometry(...)` return every card and hit rectangle; paint and clicks both read them.
- **Up next:** new `src/events.rs` reads the next appointment from the Windows calendar (WinRT `AppointmentManager.RequestStoreAsync(AllCalendarsReadOnly)`, checked to work for an ordinary desktop app) on a background thread.

**Spec:** `docs/superpowers/specs/2026-12-09-look-styles-design.md` and the mockup it links.

## Global Constraints

- "classic" (Custom with today's settings) renders exactly as today.
- Apple (all three Apple styles, `popup_look = "apple"`): cards 18 px corners, 10 px gaps, 1 px edge; solid Apple's card colour is the dock card colour (#161618 dark / white light), the glass styles' cards are glass. Round 32 px icons (white 14 % off, blue #0064D2 on). Small grey text #98989F. Today red (#D70015) circle.
- Windows (`popup_look = "classic"` with `background_color = "acrylic"`): no change except the calendar's notifications sit in their own panel 12 px above the calendar.
- Every option stays in Settings (no new options here).
- Editing Quick Settings (choosing tiles) keeps working: in Apple, editing shows today's grid on one card (Ruling: the concept shows no editing).

## Concept → Harbor Dock mapping (Rulings)

- Quick Settings, Apple, width 330:
  - Left tall card (two rows): the connection buttons you have (Wi-Fi/Ethernet, Bluetooth) as rows: round icon, name, status ("Home 5G", "On").
  - Right column: your next button as a row card (icon, name, status); the two after it as a card with two round buttons and their names under them.
  - Further buttons: two-button cards, two per row.
  - Each slider: a full-width card with its title ("Display", "Sound", "Microphone") and a thick white bar with its icon inside; the device arrow at the title's right.
  - Now Playing: a full-width card (art, title, artist, back / play-pause / next) when something is playing.
  - Battery, edit, Settings and power: a slim full-width card at the bottom (not in the concept, but needed).
- Calendar, Apple, width 300:
  - Month card: "December" big, year in grey, arrows, the grid.
  - Day card (weekday in red, the day big) and "Up next" card (next event: title, time · how soon; "Nothing coming up" when none).
  - Notifications card at the bottom (title, count, the notifications, Clear all).
  - Today's footer buttons: the notifications glyph moves into the Notifications card's header; date & time settings is reached by clicking the day card.

## Review Focus

1. Old configs render and click exactly as today (classic).
2. Every Apple card's hit area matches what is drawn, including the device arrow and media buttons.
3. The open/close animation with the card mask: cards revealed, never stretched; liquid lens and rim follow the cards.
4. Notifications arriving or being dismissed while open: card heights and the mask update.
5. No calendar access / no events: "Up next" says so; no hang on the UI thread.

---

### Task 1: Up next (`src/events.rs`)
- `pub struct Event { title, start (unix secs), all_day }`, `pub fn upcoming() -> Option<Event>` (worker thread, cached, refreshed at most every minute), `pub fn when(ev, now) -> String` ("4:05 PM · in 23 min", "Tomorrow 9:00 AM", "All day").
- Cargo feature `ApplicationModel_Appointments`.
- [ ] Tests first: `when` wording for in-minutes, in-hours, tomorrow, all-day.

### Task 2: Card mask
`src/gfx.rs` `Rounded`: `set_cards(cards)`; `fit` uses a cards mask and stroked outline when non-empty; mask brush offset follows the content brush's offset (expression). `morph` unchanged.
- [ ] Test first: the look key changes when cards change (so `fit` redraws); empty = today's key.

### Task 3: Quick Settings bento
`quick::bento(...) -> Bento` (width, height, cards, tile rects and forms, slider cards, media card, foot card); `rect(hit)` reads it in Apple outside editing; paint per form; new hits for the media buttons.
- [ ] Tests first: connection buttons in the tall card; next button row card; pairs; slider cards full width; no overlaps; every hit inside a card.

### Task 4: Calendar layouts
`calendar::geometry(...) -> Geo` with the month, day, up-next, notifications and (Windows) split panels; `button`, `cell`, `card_rect` read it; notifications at the bottom in Apple.
- [ ] Tests first: classic geometry equals today's numbers; Apple order month → day/up next → notifications; Windows split has a 12 px gap.

### Task 5: Film next to the concept, review
- [ ] Film both pop-ups in Custom, Apple, Liquid Glass and Windows; put them next to the concept's.
- [ ] Codex read-only review; fix real findings test-first; owner's OK before commit and push.
