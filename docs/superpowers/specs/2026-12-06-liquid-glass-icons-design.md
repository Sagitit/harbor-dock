# Liquid glass icon styles (Apple's look)

## Why
The "Liquid glass" icon style looks like grey metal, not glass. The user wants it to
look like Apple's Liquid Glass icons on iPhone and Mac (iOS 26 / macOS Tahoe).

## Goals
- Two styles in the Icon style menu (Settings and right-click menu):
  - **Liquid glass (clear)**: see-through glass tile; the logo becomes frosted white
    glass with bright edges, floating over the tile with a soft shadow.
  - **Liquid glass (colour)**: each app keeps its colours; tile and logo get shiny glass
    edges lit from the top; the logo floats a layer above with a soft shadow.
- Both follow Windows light and dark mode.
- The icon art itself is rebuilt (the logo's own shapes get the glass edges and shadow),
  not a filter laid over a shrunken icon.

## Non-goals
- Real bending of what's behind each icon (heavy, and it wouldn't show in screenshots).
- Light that moves with the mouse.

## Approaches
1. Clear only. 2. Colour only. 3. Both as separate choices. **Picked: 3** (user), so they
can switch between them.

## How (builder's calls)
- Settings value "glass" stays the clear look (existing configs keep working); new value
  "glass-color" for the coloured look.
- Clear: logo body mostly opaque white with a hint of the app's colour (reads white, not
  grey); no dark shading on the body; a crisp bright edge on the sides facing up/left
  (thin, from a lightly blurred copy of the logo); a soft drop shadow under the logo; the
  tile keeps its clear glass, top sheen, bright rim.
- Colour: tile in the app's own colour (as Flat), with a soft light across the top and a
  crisp bright inner rim along the top edge; the logo keeps its colours, gets the same
  crisp top edge highlight and a soft drop shadow, so it floats.
- Check both looks on the dock (dark mode) by screenshot before committing.
