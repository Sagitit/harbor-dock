# Implementation plan for the Settings redesign

**Goal:** Pages of cards that open sub-pages, coloured icons in the left menu, and search, per
`docs/superpowers/specs/2026-12-09-settings-redesign-design.md` (approved 2026-12-09).

**Architecture:** all in `src/settings.rs` (custom Direct2D window). Rows stay the unit of
content. A page body is either flat sections or a list of `Card`s (icon, title, summary,
optional on/off key, its own sections). A card shows as a row of a new `Kind::Open` that the
existing layout/paint draw; `Settings.sub` holds the open card. Search reuses the text-box
editing (`editing` key `"search"`) and shows results as `Kind::Jump` rows.

## Tasks

1. **Pages and cards.** `PAGES` becomes 7: Look, Behaviour, Animations, Clock & tray, Quick
   Settings, Widgets, About (Displays moves into Behaviour). `page_body_of(p) -> Body`
   (`Flat(Vec<Section>)` or `Cards(Vec<Card>, tail)`); `page_sections()` picks the list or the
   open card's sections. `reset_page` renumbered (Behaviour also resets the display options).
   `WIDGETS_PAGE = 5`. Unit test: every row key appears exactly once across all pages and
   cards (none lost in the move). Compare against the list of keys before the change.
2. **Card row.** `Kind::Open { card, switch }`: whole card clickable (`Hit::Open`), its switch
   (if any) a `Hit::Row` toggle, a `›` at the right. Sub-page: breadcrumb title
   ("Widgets › Weather", parent dimmed) and a back arrow (`Hit::Back`); Back, Esc, mouse back
   button and clicking a page in the menu close it. Page-enter animation on open and back.
3. **Coloured menu icons.** A rounded square in the page's colour behind each menu icon,
   glyph in white.
4. **Search.** A box at the top of the menu (`Hit::Search`); while it has text the content
   shows matching rows ("Title" / "Page › Card"), title matches first. Enter or a click jumps:
   page, card, scroll to the row, and a short accent glow on it. Esc clears. Unit test for
   the matcher (title before description, case-insensitive, notes excluded).
5. **From the dock.** `settings::open_widget(engine, WidgetId)` opens Widgets on that widget's
   card; the widget menu's "More settings…" uses it.
6. **Check:** build clean, tests, live screenshots of every page, a card, a sub-page, search,
   and the widget menu link; Codex review; commit; push.
