# Panels that grow out of what you clicked, and a power button

## Why

Not Another Dock's pop-ups (calendar, Quick Settings, hidden icons, tray app menus, the dock's own
right-click menu) slide up from behind an invisible edge just above the dock. They seem to come
from nowhere. The owner wants each one to visibly come out of the thing that was clicked and go
back into it.

The Windows taskbar is usually hidden while the dock runs, so Shut down, Restart and Sleep are
hard to reach. The owner wants them in the dock.

## Goals

- Every pop-up starts as the shape you clicked and grows into the panel; closing shrinks it back.
- No pop-up ever appears from, or disappears into, an invisible line.
- Power actions are one click away from the dock.

## Non-goals

- No change to what the panels contain or how they look when open.
- No new settings for choosing animations.

## Anti-goals

- Choppy or jumping motion (the menu fix just done was about exactly that).
- A pop-up that blocks clicks on the screen around it while it grows or shrinks.
- A shutdown by accident.

## Approaches considered

1. **Liquid morph (chosen).** The panel's glass starts at the clicked shape's exact rectangle
   and rounded corners, and its outline stretches to the full panel; the contents fade in a
   moment later. On close it shrinks back into the shape. Reads as one piece of glass.
2. Grow from the clock: the finished panel scales up from a point near what was clicked, with a
   soft bounce. Simpler, but the panel still appears as a separate object.
3. Keep the slide but start it lower, from inside the dock. Still a slide from behind something.

The owner tried all five in a live demo and picked the morph.

## Design

### Where each pop-up grows from

| Pop-up | Grows from |
|---|---|
| Calendar | the clock-and-tray island |
| Quick Settings | the clock-and-tray island |
| Hidden icons | the ^ button |
| A tray app's glass menu | the tray icon that was right-clicked |
| The dock's right-click menu, and Not Another Dock's own tray menu | the dock (or the icon) where you clicked |
| Settings drop-downs (glass menus dropping from a box) | the box |

### How it moves

- Open: about 350 ms. The outline (glass, tint, rim light) goes from the starting rectangle to the
  panel's, on a curve that settles with a slight give, never a hard stop. The contents fade in
  starting about a third of the way in, so text never shows squashed.
- Close: about 220 ms, the reverse: contents fade first, then the outline shrinks into the shape.
- Clicking again while it moves turns it round from where it is (no jump).
- The pop-up window is made big enough to cover both the starting shape and the panel, and stays
  that size while it moves (the window resizing in one step was what made the menu choppy). Only
  the glass part takes the mouse.

### Power button

- A power icon in Quick Settings' bottom row, where Windows 11 has its own.
- Clicking it opens a glass menu (growing out of the button) with Lock, Sleep, Sign out,
  Restart and Shut down.
- Restart, Shut down and Sign out ask once more in the same glass style ("Shut down your PC?":
  Shut down / Cancel). Lock and Sleep happen straight away.
- These use Windows' normal, polite requests: apps with unsaved work can still stop a shutdown
  and Windows shows its usual screen for that. Nothing is forced.

## The owner's decisions

- The morph style, for all pop-ups (from the demo).
- The panels must come from what was clicked, not an invisible line.

## Calls made by Claude (to check)

- Calendar and Quick Settings grow from the whole island, not just the clock or icon area, because
  the island is the shape you can see.
- Power lives in Quick Settings only, not also in the dock's right-click menu.
- Confirmation for Restart, Shut down and Sign out; none for Lock and Sleep. No Hibernate.
- Timings above are starting points, tuned on the real dock.

## Left to the builder

- How the shared morph is split between the panels (one shared helper is expected).
- Exact easing curves, within "settles with a slight give".
