//! The dock's own right-click menus: a glass panel that rises out of the dock, in the same
//! style as the calendar and Quick Settings, instead of Windows' plain menu.
//!
//! `run` shows the menu and waits (like Windows' TrackPopupMenu) until you pick something or
//! dismiss it, then returns the id of what you picked.

use crate::gfx::{Engine, Gfx, IconAppearance, v2};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use windows::Foundation::Numerics::Matrix3x2;
use windows::Graphics::SizeInt32;
use windows::UI::Color;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, ScreenToClient};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

// Layout, in DIPs.
const PAD: f32 = 5.0;
const ROW_H: f32 = 34.0;
const SEP_H: f32 = 9.0;
const HEAD_H: f32 = 38.0;
const LABEL_H: f32 = 26.0;
const INSET: f32 = 5.0;
const GLYPH_W: f32 = 36.0;
const TRAIL_W: f32 = 56.0;
const INDENT: f32 = 16.0;
const FONT: f32 = 13.0;
const RADIUS: f32 = 8.0;
const MIN_W: f32 = 220.0;
const MAX_W: f32 = 420.0;

const TIMER_HIDE: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Posted once per screen frame while something in the menu moves (see `crate::frames`).
const WM_APP_FRAME: u32 = WM_APP + 1;
/// A group's items coming in as it unfolds: how long each takes, and how much later each starts.
fn unfold_ms() -> f32 {
    crate::motion::msf(220.0, crate::motion::Kind::Popup)
}
fn unfold_stagger_ms() -> f32 {
    crate::motion::msf(22.0, crate::motion::Kind::Popup)
}

/// Something the menu tells its caller while it's open.
pub enum Event {
    /// One of the owner's timers went off (the owner is busy showing the menu).
    Timer(usize),
    /// A switch or a tick was clicked.
    Toggled(usize),
    /// The screen behind the owner changed (its liquid glass has a new frame to draw).
    Glass,
}

/// The caller's answer to an `Event`.
pub enum Reply {
    /// Not taken: a timer goes its usual way; a toggle closes the menu and is returned as picked.
    Pass,
    /// A timer was taken care of.
    Handled,
    /// The toggle was applied: the menu stays open, showing these entries (with the new state).
    Keep(Vec<Entry>),
}

/// Where the menu shows.
#[derive(Clone, Copy)]
pub enum Place {
    /// Rising out of the dock: centred over `centre_x`, its bottom at `bottom` (screen pixels).
    Above { centre_x: i32, bottom: i32 },
    /// Next to a control (screen pixels), at least `min_w` DIPs wide.
    Dropdown { anchor: RECT, min_w: f32 },
}

/// What to put after an item's text.
#[derive(Clone, Copy, PartialEq)]
pub enum Mark {
    None,
    /// An on/off switch.
    Switch(bool),
    /// One choice out of several: a tick when chosen.
    Tick(bool),
}

#[derive(Clone)]
pub enum Entry {
    Item { id: usize, text: String, glyph: Option<char>, mark: Mark, enabled: bool, indent: bool },
    /// A group that unfolds in place when clicked.
    Group { text: String, glyph: Option<char>, entries: Vec<Entry> },
    /// A title at the top, such as the app's name.
    Header(String),
    FolderTitle(String),
    /// A small title over a few items, such as "Recent".
    Label(String),
    Separator,
    /// A one-line text box: click it and type; Enter offers the text to the caller (as a
    /// toggle of `id`, the text from [`take_typed`]), which may keep the menu open.
    Field { id: usize, text: String, hint: String, glyph: Option<char> },
    /// A taller item with a picture (and a small logo on its corner), a name, a line under it
    /// and, if `frac` is given, a progress bar: one download in the downloads list.
    Rich { id: usize, pic: Option<Pic>, badge: Option<Pic>, title: String, detail: String, frac: Option<f32> },
    /// A read-only usage window with a determinate progress bar.
    Meter { title: String, detail: String, fraction: f32 },
    /// A launch tile in a dock folder. Dragging it out reports a separate action.
    Tile { id: usize, drag_id: usize, name: String, path: String, appearance: IconAppearance, drop_area: RECT },
}

/// A picture for a `Rich` item, as premultiplied BGRA pixels.
pub type Pic = std::sync::Arc<(Vec<u8>, u32, u32)>;

/// How tall a `Rich` item is (DIPs).
const RICH_H: f32 = 52.0;
const TILE_H: f32 = 72.0;
const TILE_COLS: usize = 3;

#[derive(Default)]
struct FolderIcons {
    context: Option<ID2D1DeviceContext>,
    bitmaps: HashMap<usize, Option<ID2D1Bitmap1>>,
}

/// Draws `px` fitted in the square at (l, t), `side` across, with rounded corners (pixels).
fn picture(ctx: &ID2D1DeviceContext, px: &Pic, l: f32, t: f32, side: f32, radius: f32) -> Result<()> {
    use std::mem::ManuallyDrop;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    let (pixels, iw, ih) = &**px;
    if *iw == 0 || *ih == 0 || pixels.len() < (iw * ih * 4) as usize {
        return Ok(());
    }
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: ManuallyDrop::new(None),
    };
    unsafe {
        let bmp = ctx.CreateBitmap(D2D_SIZE_U { width: *iw, height: *ih }, Some(pixels.as_ptr() as *const _), iw * 4, &props)?;
        let k = side / (*iw).max(*ih) as f32;
        let (w, h) = (*iw as f32 * k, *ih as f32 * k);
        let (l, t) = (l + (side - w) / 2.0, t + (side - h) / 2.0);
        // The brush is placed in the same space as the shape (the row's transform applies to both).
        let b = ctx.CreateBitmapBrush(&bmp, None, None)?;
        b.SetInterpolationMode(D2D1_BITMAP_INTERPOLATION_MODE_LINEAR);
        b.SetTransform(&(Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: 0.0, M32: 0.0 } * Matrix3x2::translation(l, t)));
        let rect = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: l, top: t, right: l + w, bottom: t + h }, radiusX: radius, radiusY: radius };
        ctx.FillRoundedRectangle(&rect, &b);
    }
    Ok(())
}

impl Entry {
    pub fn item(id: usize, text: &str, glyph: Option<char>) -> Entry {
        Entry::Item { id, text: text.to_string(), glyph, mark: Mark::None, enabled: true, indent: false }
    }
    pub fn switch(id: usize, text: &str, on: bool) -> Entry {
        Entry::Item { id, text: text.to_string(), glyph: None, mark: Mark::Switch(on), enabled: true, indent: false }
    }
    pub fn tick(id: usize, text: &str, on: bool) -> Entry {
        Entry::Item { id, text: text.to_string(), glyph: None, mark: Mark::Tick(on), enabled: true, indent: false }
    }
    pub fn field(id: usize, text: &str, hint: &str, glyph: Option<char>) -> Entry {
        Entry::Field { id, text: text.to_string(), hint: hint.to_string(), glyph }
    }
    pub fn group(text: &str, glyph: Option<char>, entries: Vec<Entry>) -> Entry {
        Entry::Group { text: text.to_string(), glyph, entries }
    }
    /// Greyed out and not clickable unless `on`.
    pub fn enabled(mut self, on: bool) -> Entry {
        if let Entry::Item { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }
    /// Shown a step in, under the item it belongs to.
    pub fn indented(mut self) -> Entry {
        if let Entry::Item { indent, .. } = &mut self {
            *indent = true;
        }
        self
    }
}

/// One line of the menu as shown: an entry, how deep, and where (DIPs from the top).
#[derive(Clone, Copy)]
struct Row {
    /// Index into the top-level entries, and into a group's entries when inside one.
    at: (usize, Option<usize>),
    top: f32,
    h: f32,
    column: Option<usize>,
}

impl Row {
    fn bounds(self, width: f32) -> (f32, f32) {
        if let Some(col) = self.column {
            let cell = (width - 2.0 * INSET) / TILE_COLS as f32;
            let x = INSET + col as f32 * cell;
            (x + 2.0, x + cell - 2.0)
        } else {
            (INSET, width - INSET)
        }
    }
}

/// Where a row is drawn this frame (DIPs from the top of the content): a group's items slide
/// out from under it as it unfolds, so they're cut to the room opened so far, and fade in.
#[derive(Clone, Copy)]
struct Placed {
    top: f32,
    clip: (f32, f32),
    alpha: f32,
}

/// A group unfolding or folding: quick at first, settling gently.
fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// When an unfolding that's `e` of the way (eased) would have started, so one turned round
/// half-way carries on from where it is.
fn started_at(e: f32) -> std::time::Instant {
    let t = 1.0 - (1.0 - e.clamp(0.0, 1.0)).cbrt();
    let now = std::time::Instant::now();
    now.checked_sub(std::time::Duration::from_secs_f32(t * unfold_ms() / 1000.0)).unwrap_or(now)
}

/// Where each row is drawn, and how tall the content is: rows of a group that is unfolding or
/// folding (`reveal`: 0 folded .. 1 open, `fade`: how visible a row is) take only the room
/// opened so far, and the rows after them move along.
fn place_rows(rows: &[Row], reveal: impl Fn(usize) -> f32, fade: impl Fn((usize, Option<usize>), f32) -> f32) -> (Vec<Placed>, f32) {
    let mut out = Vec::with_capacity(rows.len());
    let mut y = PAD;
    let mut i = 0;
    while i < rows.len() {
        let row = rows[i];
        if row.at.1.is_none() {
            let n = if row.column.is_some() {
                1 + rows[i + 1..].iter().take_while(|r| r.column.is_some_and(|col| col != 0)).count()
            } else {
                1
            };
            out.extend(std::iter::repeat_n(Placed { top: y, clip: (f32::MIN, f32::MAX), alpha: 1.0 }, n));
            y += row.h;
            i += n;
            continue;
        }
        let g = row.at.0;
        let n = rows[i..].iter().take_while(|r| r.at.0 == g && r.at.1.is_some()).count();
        let full: f32 = rows[i..i + n].iter().map(|r| r.h).sum();
        let r = reveal(g).clamp(0.0, 1.0);
        let shown = full * r;
        for k in &rows[i..i + n] {
            out.push(Placed { top: y - (full - shown) + (k.top - row.top), clip: (y, y + shown), alpha: fade(k.at, r) });
        }
        y += shown;
        i += n;
    }
    (out, y + PAD)
}

fn scroll_to_row(offset: f32, row: &Row, viewport: f32, content: f32) -> f32 {
    let max_scroll = (content - viewport).max(0.0);
    if row.top < offset + PAD {
        (row.top - PAD).max(0.0)
    } else {
        offset.max(row.top + row.h + PAD - viewport).min(max_scroll)
    }
}

fn dropdown_vertical(anchor: RECT, top: i32, bottom: i32, gap: i32, desired: i32) -> Option<(i32, i32, bool)> {
    let below = (anchor.bottom + gap).max(top);
    let above = (anchor.top - gap).min(bottom);
    let room_below = (bottom - below).max(0);
    let room_above = (above - top).max(0);
    if room_below >= desired || room_below >= room_above {
        (room_below > 0).then_some((below, desired.min(room_below), true))
    } else {
        let height = desired.min(room_above);
        Some((above - height, height, false))
    }
}

struct TileDrag {
    id: usize,
    start: POINT,
    drop_area: RECT,
    active: bool,
    ghost: Option<TileGhost>,
}

impl TileDrag {
    fn moved(&self, at: POINT, scale: f32) -> bool {
        self.active || ((at.x - self.start.x) as f32).hypot((at.y - self.start.y) as f32) >= 6.0 * scale
    }

    fn accepts_drop(&self, at: POINT) -> bool {
        let area = self.drop_area;
        (area.left..area.right).contains(&at.x) && (area.top..area.bottom).contains(&at.y)
    }
}

struct TileGhost {
    hwnd: HWND,
    gfx: Gfx,
    side: i32,
}

impl TileGhost {
    fn new(menu: &Menu, path: &str, appearance: IconAppearance) -> Result<Self> {
        let px = (40.0 * menu.s).round();
        let surface = match crate::apps::load_icon_now(path, (2.0 * px) as i32) {
            Some(pic) => appearance.surface(&menu.gfx, &pic, px)?,
            None => menu.gfx.placeholder_surface(px)?,
        };
        let side = surface.Size()?.Width.ceil() as i32;
        unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_NOREDIRECTIONBITMAP,
                w!("STATIC"), PCWSTR::null(), WS_POPUP, 0, 0, side, side,
                menu.hwnd, None, None, None,
            )?;
            let gfx = match Gfx::new(&menu.gfx.engine(), hwnd) {
                Ok(gfx) => gfx,
                Err(error) => {
                    let _ = DestroyWindow(hwnd);
                    return Err(error);
                }
            };
            let ghost = Self { hwnd, gfx, side };
            let c = &ghost.gfx.compositor;
            let sprite = c.CreateSpriteVisual()?;
            sprite.SetSize(v2(side as f32, side as f32))?;
            sprite.SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
            ghost.gfx.root.Children()?.InsertAtTop(&sprite)?;
            Ok(ghost)
        }
    }

    fn follow(&self, at: POINT) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, at.x - self.side / 2, at.y - self.side / 2,
                0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }
}

impl Drop for TileGhost {
    fn drop(&mut self) {
        unsafe { let _ = DestroyWindow(self.hwnd); }
    }
}

struct Menu {
    hwnd: HWND,
    gfx: Gfx,
    panel: ContainerVisual,
    surface: CompositionDrawingSurface,
    /// Its smooth rounded corners and outline.
    round: crate::gfx::Rounded,
    /// The panel's contents, and their picture.
    content: SpriteVisual,
    brush: CompositionSurfaceBrush,
    /// Where the window and panel are, and the panel growing out of what was clicked.
    stage: crate::morph::Stage,
    /// What was clicked, on screen: the menu grows out of it.
    from: RECT,
    dwrite: IDWriteFactory,
    entries: Vec<Entry>,
    /// The group unfolded, if any (top-level index).
    unfolded: Option<usize>,
    rows: Vec<Row>,
    hover: Option<usize>,
    /// The row held down.
    pressed: Option<usize>,
    tile_drag: Option<TileDrag>,
    folder_icons: RefCell<FolderIcons>,
    /// Until then a press on a row is ignored: a question asked just after a click mustn't be
    /// answered by that click's second half (a double-click).
    deaf_until: Option<std::time::Instant>,
    tracking: bool,
    /// Where it sits.
    place: Place,
    s: f32,
    w: f32,
    /// The panel's height this frame (it grows and shrinks as groups unfold and fold).
    h: f32,
    /// The window's height: room for the panel with its tallest group open, so the window
    /// never has to change size (and jump) while a group unfolds. The panel sits at its
    /// bottom (rising out of the dock) or top (dropping down from a box).
    room: f32,
    /// The content's height once the groups have finished moving.
    content_h: f32,
    scroll: f32,
    /// The room the panel has (its tallest, with any group open) as last set (screen pixels:
    /// left, top, width, height). The window also holds what was clicked, so it is bigger.
    win: (i32, i32, i32, i32),
    /// The panel's top and height as last set (pixels in the room).
    shown_px: (i32, i32),
    /// The part of the room that takes the mouse once open (width, top, bottom in pixels): the panel.
    region: (i32, i32, i32),
    drops_down: bool,
    open: bool,
    /// Animations: hover highlights fading (row, how lit), switch knobs sliding (item id,
    /// 0 = off .. 1 = on), ticks fading in or out (item id, how visible), and when the group
    /// unfolded last started unfolding.
    glows: Vec<((usize, Option<usize>), f32)>,
    knobs: Vec<(usize, f32)>,
    ticks: Vec<(usize, f32)>,
    unfolding: Option<std::time::Instant>,
    /// Groups folding away (top-level index, when each started, how long it had been
    /// unfolding by then: its items that never came in stay hidden).
    folding: Vec<(usize, std::time::Instant, f32)>,
    frames: crate::frames::FrameClock,
    last_frame: Option<std::time::Instant>,
    /// The text box being typed in: its id and its text so far.
    editing: Option<(usize, crate::textedit::TextEdit)>,
    /// The key that opened a text box (Space, Enter, an arrow), until it's let go: the spaces
    /// and Enters it types meanwhile (held down, it repeats) are dropped, not typed.
    opener: Option<u16>,
}

thread_local! {
    static WIN: RefCell<Option<Menu>> = const { RefCell::new(None) };
    static HOOK: Cell<isize> = const { Cell::new(0) };
    /// Set when the menu is done: Some(picked id) or Some(None) for dismissed.
    static DONE: Cell<Option<Option<usize>>> = const { Cell::new(None) };
    /// Set when a switch or tick is clicked, for `run_with` to offer its caller.
    static TOGGLED: Cell<Option<usize>> = const { Cell::new(None) };
    /// `run_with` is waiting (a menu is up).
    static RUNNING: Cell<bool> = const { Cell::new(false) };
    /// What the next menu grows out of (screen pixels), if its caller knows better than `run`.
    static ORIGIN: Cell<Option<RECT>> = const { Cell::new(None) };
    static TILE_DROP: Cell<Option<POINT>> = const { Cell::new(None) };
    /// The next menu asks something that matters: see [`careful`].
    static CAREFUL: Cell<bool> = const { Cell::new(false) };
    /// What was typed in a text box when Enter was pressed, for its caller.
    static TYPED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The text typed in the text box whose id was just offered as a toggle (once).
pub fn take_typed() -> Option<String> {
    TYPED.with(|t| t.borrow_mut().take())
}

pub fn take_tile_drop() -> Option<POINT> {
    TILE_DROP.with(|drop| drop.take())
}

/// The next menu grows out of `r` (screen pixels): the icon or button clicked. Without it, a
/// menu above the dock grows out of an icon-sized spot on the dock below it, and one dropping
/// down from a box out of the box.
pub fn grow_from(r: RECT) {
    ORIGIN.with(|o| o.set(Some(r)));
}

/// The next menu asks something that matters (shut down?): it only takes a press made once it's
/// fully open and a double-click's time has passed, so a quick second click can't answer it.
pub fn careful() {
    CAREFUL.with(|c| c.set(true));
}

/// An icon-sized spot on the dock below a menu above it, or the box a menu drops down from.
fn default_origin(place: Place, s: f32) -> RECT {
    match place {
        Place::Above { centre_x, bottom } => {
            let half = (22.0 * s) as i32;
            let top = bottom + (18.0 * s) as i32;
            RECT { left: centre_x - half, top, right: centre_x + half, bottom: top + 2 * half }
        }
        Place::Dropdown { anchor, .. } => anchor,
    }
}

/// Where and when a press outside last closed the menu.
static LAST_OUTSIDE: std::sync::Mutex<Option<(i32, i32, std::time::Instant)>> = std::sync::Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Menu) -> R) -> Option<R> {
    WIN.with(|w| {
        let mut b = w.try_borrow_mut().ok()?;
        b.as_mut().map(f)
    })
}

/// A glass menu is showing (one of the dock's, or a tray app's shown as glass).
pub fn is_open() -> bool {
    WIN.with(|w| w.try_borrow().map(|m| m.as_ref().is_some_and(|m| m.open)).unwrap_or(true))
}

/// Shows the menu centred above `centre_x` with its bottom just above `dock_top` (screen
/// pixels), and waits until something is picked (its id) or the menu is dismissed (None).
/// `owner` is the dock's window (for its DPI).
pub fn run(engine: &Rc<Engine>, owner: HWND, entries: Vec<Entry>, centre_x: i32, dock_top: i32) -> Option<usize> {
    let s = unsafe { GetDpiForWindow(owner) }.max(96) as f32 / 96.0;
    run_with(engine, owner, entries, Place::Above { centre_x, bottom: dock_top - (10.0 * s) as i32 }, &mut |_| Reply::Pass)
}

/// Shows a menu beside a box, leaving the box available to dismiss it.
pub fn drop_down(engine: &Rc<Engine>, owner: HWND, entries: Vec<Entry>, anchor: RECT, min_w: f32) -> Option<usize> {
    run_with(engine, owner, entries, Place::Dropdown { anchor, min_w }, &mut |_| Reply::Pass)
}

/// Where the press that just closed the menu was (screen pixels), if one did.
pub fn last_press_outside() -> Option<POINT> {
    let last = LAST_OUTSIDE.lock().ok()?;
    last.filter(|(_, _, at)| at.elapsed().as_millis() < 500).map(|(x, y, _)| POINT { x, y })
}

/// The menu was just closed by a press inside `r` (screen pixels): the press that closed it
/// shouldn't open it again (clicking a dropdown's box while its menu shows closes it).
pub fn just_closed_by_press_in(r: RECT) -> bool {
    let Ok(mut last) = LAST_OUTSIDE.lock() else { return false };
    let matched = last.is_some_and(|(x, y, at)| {
        at.elapsed().as_millis() < 500 && x >= r.left && x < r.right && y >= r.top && y < r.bottom
    });
    if matched {
        last.take();
    }
    matched
}

/// Shows the menu at `place` and waits until something is picked or it's dismissed. Meanwhile
/// `on_event` hears of the owner's timers (the owner is busy showing the menu and can't take
/// them the usual way, and its clock would stop) and of switches and ticks clicked, which it
/// can apply while the menu stays open.
pub fn run_with(engine: &Rc<Engine>, owner: HWND, entries: Vec<Entry>, place: Place, on_event: &mut dyn FnMut(Event) -> Reply) -> Option<usize> {
    // Asked again while one is up (a right-click on the dock with its menu showing gets here
    // before the press closes the menu): the press closes it and opens nothing, like Windows.
    if RUNNING.with(|r| r.get()) {
        finish(None);
        return None;
    }
    if WIN.with(|w| w.borrow().is_none()) {
        let m = create(engine)?;
        WIN.with(|w| *w.borrow_mut() = Some(m));
    }
    DONE.with(|d| d.set(None));
    TOGGLED.with(|t| t.set(None));
    let s = unsafe { GetDpiForWindow(owner) }.max(96) as f32 / 96.0;
    let from = ORIGIN.with(|o| o.take()).unwrap_or_else(|| default_origin(place, s));
    let careful = CAREFUL.with(|c| c.replace(false));
    let hwnd = with(|m| {
        m.s = s;
        m.from = from;
        m.entries = entries;
        m.unfolded = None;
        m.hover = None;
        m.pressed = None;
        m.tile_drag = None;
        TILE_DROP.with(|drop| drop.set(None));
        m.deaf_until = careful.then(|| {
            let wait = (unsafe { GetDoubleClickTime() }).max(crate::morph::open_ms() + crate::morph::START_AFTER_MS);
            std::time::Instant::now() + std::time::Duration::from_millis(wait as u64)
        });
        m.scroll = 0.0;
        m.place = place;
        m.glows.clear();
        m.knobs.clear();
        m.ticks.clear();
        m.unfolding = None;
        m.folding.clear();
        m.editing = None;
        m.opener = None;
        m.shown_px = (-1, -1);
        m.region = (-1, -1, -1);
        if !m.layout() {
            return None;
        }
        m.open = true;
        m.draw();
        unsafe {
            let _ = KillTimer(m.hwnd, TIMER_HIDE);
        }
        m.stage.grow(m.hwnd, &m.gfx.compositor, &m.glass(), true);
        Some(m.hwnd)
    }).flatten()?;
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    hook(true);
    RUNNING.with(|r| r.set(true));
    // Wait here, handling messages, until the menu is done.
    let mut msg = MSG::default();
    let picked = loop {
        if let Some(done) = DONE.with(|d| d.take()) {
            break done;
        }
        if let Some(id) = TOGGLED.with(|t| t.take()) {
            match on_event(Event::Toggled(id)) {
                Reply::Keep(entries) => {
                    with(|m| m.replace(entries));
                }
                _ => finish(Some(id)),
            }
            continue;
        }
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            // Quitting: let the main loop see it too.
            unsafe { PostQuitMessage(msg.wParam.0 as i32) };
            finish(None);
            break None;
        }
        if msg.message == WM_TIMER && msg.hwnd == owner {
            match on_event(Event::Timer(msg.wParam.0)) {
                Reply::Handled => continue,
                // The owner has newer entries (a list kept up to date): show them in place.
                Reply::Keep(entries) => {
                    with(|m| m.replace(entries));
                    continue;
                }
                Reply::Pass => {}
            }
        }
        // The owner's glass keeps up with the screen while its menu is open.
        if msg.message == crate::liquid::WM_APP_LIQUID && msg.hwnd == owner {
            crate::liquid::on_message(owner);
            if matches!(on_event(Event::Glass), Reply::Handled) {
                continue;
            }
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    };
    RUNNING.with(|r| r.set(false));
    with(|m| {
        m.frames.stop();
        m.last_frame = None;
        m.tile_drag = None;
        // The close animation uses the already-painted menu surface.
        m.entries.clear();
        m.rows.clear();
        *m.folder_icons.get_mut() = FolderIcons::default();
    });
    picked
}

/// Ends the menu: it sinks back into the dock, and `run` returns `picked`.
fn finish(picked: Option<usize>) {
    let h = with(|m| {
        if !m.open {
            return None;
        }
        m.open = false;
        m.stage.grow(m.hwnd, &m.gfx.compositor, &m.glass(), false);
        Some(m.hwnd)
    })
    .flatten();
    if let Some(h) = h {
        unsafe {
            if GetCapture() == h {
                let _ = ReleaseCapture();
            }
            SetTimer(h, TIMER_HIDE, crate::morph::close_ms() + 10, None);
        }
    }
    hook(false);
    if DONE.with(|d| d.get()).is_none() {
        DONE.with(|d| d.set(Some(picked)));
    }
}

fn create(engine: &Rc<Engine>) -> Option<Menu> {
    unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: HINSTANCE(instance.0),
            lpszClassName: w!("HarborDockMenu"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOREDIRECTIONBITMAP,
            w!("HarborDockMenu"),
            w!("Menu"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            HINSTANCE(instance.0),
            None,
        )
        .ok()?;
        let on = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as *const _, 4);
        let no_round = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as *const _, 4);
        let gfx = Gfx::new(engine, hwnd).ok()?;
        let c = gfx.compositor.clone();
        let panel = c.CreateContainerVisual().ok()?;
        let (dark, _) = crate::settings::theme();
        if let Ok(backdrop) = c.CreateHostBackdropBrush() {
            let blur = c.CreateSpriteVisual().ok()?;
            let _ = blur.SetBrush(&backdrop);
            let _ = blur.SetRelativeSizeAdjustment(v2(1.0, 1.0));
            panel.Children().ok()?.InsertAtTop(&blur).ok()?;
        }
        let tint = crate::gfx::panel_tint(dark);
        let fill = c.CreateSpriteVisual().ok()?;
        let _ = fill.SetBrush(&c.CreateColorBrushWithColor(tint).ok()?);
        let _ = fill.SetRelativeSizeAdjustment(v2(1.0, 1.0));
        panel.Children().ok()?.InsertAtTop(&fill).ok()?;
        let surface = gfx.new_surface(1.0, 1.0).ok()?;
        let brush = c.CreateSurfaceBrushWithSurface(&surface).ok()?;
        let _ = brush.SetStretch(CompositionStretch::None);
        let _ = brush.SetHorizontalAlignmentRatio(0.0);
        let _ = brush.SetVerticalAlignmentRatio(0.0);
        let sprite = c.CreateSpriteVisual().ok()?;
        let _ = sprite.SetBrush(&brush);
        let _ = sprite.SetRelativeSizeAdjustment(v2(1.0, 1.0));
        panel.Children().ok()?.InsertAtTop(&sprite).ok()?;
        gfx.root.Children().ok()?.InsertAtTop(&panel).ok()?;
        let stage = crate::morph::Stage::new(&c).ok()?;
        let dwrite = gfx.dwrite();
        Some(Menu {
            hwnd,
            gfx,
            round: crate::gfx::Rounded::new(&panel),
            panel,
            surface,
            content: sprite,
            brush,
            stage,
            from: RECT::default(),
            dwrite,
            entries: Vec::new(),
            unfolded: None,
            rows: Vec::new(),
            hover: None,
            pressed: None,
            tile_drag: None,
            folder_icons: RefCell::new(FolderIcons::default()),
            deaf_until: None,
            tracking: false,
            place: Place::Above { centre_x: 0, bottom: 0 },
            s: 1.0,
            w: 0.0,
            h: 0.0,
            room: 0.0,
            content_h: 0.0,
            scroll: 0.0,
            win: (0, 0, 0, 0),
            shown_px: (-1, -1),
            region: (-1, -1, -1),
            drops_down: false,
            open: false,
            glows: Vec::new(),
            knobs: Vec::new(),
            ticks: Vec::new(),
            unfolding: None,
            folding: Vec::new(),
            frames: crate::frames::FrameClock::new(),
            last_frame: None,
            editing: None,
            opener: None,
        })
    }
}

impl Menu {
    fn entry(&self, at: (usize, Option<usize>)) -> Option<&Entry> {
        let top = self.entries.get(at.0)?;
        match (top, at.1) {
            (_, None) => Some(top),
            (Entry::Group { entries, .. }, Some(j)) => entries.get(j),
            _ => None,
        }
    }

    fn text_width(&self, txt: &str, weight: DWRITE_FONT_WEIGHT) -> f32 {
        let run = || -> Result<f32> {
            let fmt = unsafe { self.dwrite.CreateTextFormat(w!("Segoe UI Variable Text"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, FONT, w!("en-us"))? };
            let wide: Vec<u16> = txt.encode_utf16().collect();
            let layout = unsafe { self.dwrite.CreateTextLayout(&wide, &fmt, 10_000.0, 100.0)? };
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe { layout.GetMetrics(&mut m)? };
            Ok(m.widthIncludingTrailingWhitespace)
        };
        run().unwrap_or(txt.chars().count() as f32 * 7.0)
    }

    /// Room before an item's text: its glyph's column, or (dropping down from a box, whose
    /// choices have no glyphs) a small inset that lines the text up with the box's own.
    fn lead(&self) -> f32 {
        if matches!(self.place, Place::Dropdown { .. }) { 8.0 } else { GLYPH_W }
    }

    /// Works out the rows, the size, and puts the window in place.
    fn layout(&mut self) -> bool {
        let (entries, open) = (&self.entries, self.unfolded);
        self.folding.retain(|&(f, _, _)| matches!(entries.get(f), Some(Entry::Group { .. })) && open != Some(f));
        let mut rows = Vec::new();
        let mut y = PAD;
        let mut widest: f32 = 0.0;
        // The content's height when settled (only the open group's items count), and the
        // tallest any group's items make it.
        let mut settled = PAD * 2.0;
        let mut tallest_group: f32 = 0.0;
        let mut tile_index = 0;
        for (i, e) in self.entries.iter().enumerate() {
            if matches!(e, Entry::Tile { .. }) {
                let col = tile_index % TILE_COLS;
                if col == 0 {
                    y += TILE_H;
                    settled += TILE_H;
                }
                rows.push(Row { at: (i, None), top: y - TILE_H, h: TILE_H, column: Some(col) });
                tile_index += 1;
                widest = widest.max(235.0);
                continue;
            }
            tile_index = 0;
            let h = match e {
                Entry::Separator => SEP_H,
                Entry::Header(_) | Entry::FolderTitle(_) => HEAD_H,
                Entry::Label(_) => LABEL_H,
                Entry::Rich { .. } | Entry::Meter { .. } => RICH_H,
                _ => ROW_H,
            };
            rows.push(Row { at: (i, None), top: y, h, column: None });
            y += h;
            settled += h;
            match e {
                Entry::Item { text, indent, .. } => widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_NORMAL) + if *indent { INDENT } else { 0.0 }),
                Entry::Header(text) | Entry::FolderTitle(text) => widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_SEMI_BOLD) - GLYPH_W + 12.0),
                Entry::Group { text, entries, .. } => {
                    widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_NORMAL));
                    for sub in entries {
                        if let Entry::Item { text, .. } = sub {
                            widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_NORMAL) + INDENT);
                        }
                    }
                    let sub_h = |sub: &Entry| if matches!(sub, Entry::Separator) { SEP_H } else { ROW_H };
                    let all: f32 = entries.iter().map(sub_h).sum();
                    tallest_group = tallest_group.max(all);
                    if self.unfolded == Some(i) {
                        settled += all;
                    }
                    // A folding group's items stay until they've slid away.
                    if self.unfolded == Some(i) || self.is_folding(i) {
                        for (j, sub) in entries.iter().enumerate() {
                            let h = sub_h(sub);
                            rows.push(Row { at: (i, Some(j)), top: y, h, column: None });
                            y += h;
                        }
                    }
                }
                Entry::Label(text) => widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_SEMI_BOLD) - GLYPH_W + 12.0),
                Entry::Separator => {}
                // Room for the picture beside the text, and for a bar.
                Entry::Rich { title, detail, .. } => widest = widest.max(self.text_width(title, DWRITE_FONT_WEIGHT_SEMI_BOLD).max(self.text_width(detail, DWRITE_FONT_WEIGHT_NORMAL)).max(200.0) + 6.0),
                Entry::Meter { title, detail, .. } => widest = widest.max(self.text_width(title, DWRITE_FONT_WEIGHT_SEMI_BOLD).max(self.text_width(detail, DWRITE_FONT_WEIGHT_NORMAL)).max(174.0)),
                // Room for a city or a few stock symbols.
                Entry::Field { text, hint, .. } => widest = widest.max(self.text_width(text, DWRITE_FONT_WEIGHT_NORMAL).max(self.text_width(hint, DWRITE_FONT_WEIGHT_NORMAL)).max(150.0)),
                Entry::Tile { .. } => unreachable!("tiles were laid out above"),
            }
        }
        self.rows = rows;
        let min_w = match self.place {
            Place::Above { .. } => MIN_W,
            Place::Dropdown { min_w, .. } => min_w.max(120.0),
        };
        let w = (INSET * 2.0 + self.lead() + widest + TRAIL_W).max(min_w).min(MAX_W.max(min_w));
        self.content_h = settled;
        // The window has room for the tallest group open (the open one's items already count).
        let open_h = self.unfolded.and_then(|i| match self.entries.get(i) {
            Some(Entry::Group { entries, .. }) => Some(entries.iter().map(|e| if matches!(e, Entry::Separator) { SEP_H } else { ROW_H }).sum::<f32>()),
            _ => None,
        });
        let room_h = settled - open_h.unwrap_or(0.0) + tallest_group;
        unsafe {
            let s = self.s;
            let anchor = match self.place {
                Place::Above { centre_x, bottom } => POINT { x: centre_x, y: bottom },
                Place::Dropdown { anchor, .. } => POINT { x: anchor.left + (anchor.right - anchor.left) / 2, y: anchor.top + (anchor.bottom - anchor.top) / 2 },
            };
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
                return false;
            }
            let margin = (8.0 * s) as i32;
            let screen = if matches!(self.place, Place::Above { .. }) { mi.rcMonitor } else { mi.rcWork };
            let top_edge = screen.top + margin;
            let bottom_edge = (screen.bottom - margin).max(top_edge + 1);
            let right_edge = (screen.right - margin).max(screen.left + margin + 1);
            let pw = crate::gfx::fit((w * s).round() as i32, 1, right_edge - screen.left - margin);
            let desired = ((room_h * s).round() as i32).max(1);
            let (x, y, ph, drops_down) = match self.place {
                Place::Above { centre_x, bottom } => {
                    let bottom = crate::gfx::fit(bottom, top_edge + 1, bottom_edge);
                    let height = desired.min(bottom - top_edge);
                    (centre_x - pw / 2, bottom - height, height, false)
                }
                Place::Dropdown { anchor, .. } => {
                    let Some((y, height, below)) = dropdown_vertical(anchor, top_edge, bottom_edge, (4.0 * s).round() as i32, desired) else {
                        return false;
                    };
                    (anchor.left, y, height, below)
                }
            };
            let x = crate::gfx::fit(x, screen.left + margin, right_edge - pw);
            self.drops_down = drops_down;
            self.w = pw as f32 / s;
            self.room = ph as f32 / s;
            let room = RECT { left: x, top: y, right: x + pw, bottom: y + ph };
            let moved = self.stage.place(self.hwnd, self.from, 0.0, room, room, s);
            if (self.win.2, self.win.3) != (pw, ph) {
                let _ = self.surface.Resize(SizeInt32 { Width: pw, Height: ph });
            }
            if self.win != (x, y, pw, ph) || moved {
                self.win = (x, y, pw, ph);
                self.shown_px = (-1, -1);
            }
            // Placing the window may have reset what takes the mouse: set it again.
            self.region = (-1, -1, -1);
            let (dark, _) = crate::settings::theme();
            let edge = if dark { Color { A: 40, R: 255, G: 255, B: 255 } } else { Color { A: 30, R: 0, G: 0, B: 0 } };
            let _ = self.round.fit(&self.gfx, &self.panel, RADIUS * s, self.s.max(1.0).round(), edge);
        }
        self.fit_height();
        true
    }

    /// How open group `g` is: 0 folded .. 1 open, eased.
    fn reveal(&self, g: usize) -> f32 {
        let t = |t0: std::time::Instant| t0.elapsed().as_secs_f32() * 1000.0 / unfold_ms();
        if self.unfolded == Some(g) {
            self.unfolding.map_or(1.0, |t0| ease_out(t(t0)))
        } else {
            self.folding.iter().find(|f| f.0 == g).map_or(0.0, |&(_, t0, _)| 1.0 - ease_out(t(t0)))
        }
    }

    /// How visible a group's item `j` is when the group has been unfolding for `ms` (each comes
    /// in a little after the one above).
    fn stagger(ms: f32, j: usize) -> f32 {
        ease_out((ms - j as f32 * unfold_stagger_ms()) / unfold_ms())
    }

    /// How visible a row of a group folding away is: it fades as the group closes, from however
    /// far it had faded in (one that never showed stays hidden).
    fn fold_fade(&self, at: (usize, Option<usize>), r: f32) -> f32 {
        let opened = self.folding.iter().find(|f| f.0 == at.0).map_or(f32::INFINITY, |f| f.2);
        r * at.1.map_or(1.0, |j| Self::stagger(opened, j))
    }

    /// Row `i` can be picked: its item mostly showing (a group's items only once they've come in,
    /// so a quick second click or Enter can't choose one still hidden).
    fn visible(&self, i: usize, placed: &[Placed]) -> bool {
        let (Some(p), Some(r)) = (placed.get(i), self.rows.get(i)) else { return false };
        let shown = (p.top + r.h).min(p.clip.1) - p.top.max(p.clip.0);
        p.alpha >= 0.6 && shown >= r.h * 0.5
    }

    /// Group `g` is folding away.
    fn is_folding(&self, g: usize) -> bool {
        self.folding.iter().any(|f| f.0 == g)
    }

    /// Group `g` starts folding away from how open it is now.
    fn fold(&mut self, g: usize) {
        let now = self.reveal(g);
        // How far its items had come in.
        let opened = match (self.unfolded == Some(g), self.unfolding) {
            (true, Some(t0)) => t0.elapsed().as_secs_f32() * 1000.0,
            (true, None) => f32::INFINITY,
            _ => self.folding.iter().find(|f| f.0 == g).map_or(f32::INFINITY, |f| f.2),
        };
        self.folding.retain(|f| f.0 != g);
        if now > 0.0 {
            self.folding.push((g, started_at(1.0 - now), opened));
        }
    }

    /// Where each row is drawn this frame, and the content's height (`settled`: once the
    /// groups have finished moving).
    fn placed(&self, settled: bool) -> (Vec<Placed>, f32) {
        if settled {
            let open = self.unfolded;
            return place_rows(&self.rows, |g| if Some(g) == open { 1.0 } else { 0.0 }, |_, _| 1.0);
        }
        place_rows(
            &self.rows,
            |g| self.reveal(g),
            |at, r| if self.unfolded == Some(at.0) { self.unfold(at) } else { self.fold_fade(at, r) },
        )
    }

    /// The panel's height follows the groups unfolding and folding.
    fn fit_height(&mut self) {
        let (_, content) = self.placed(false);
        self.h = content.min(self.room).max(1.0);
        self.scroll = self.scroll.clamp(0.0, (content - self.h).max(0.0));
        self.place_panel();
    }

    /// The panel's top in the window (DIPs).
    fn panel_top(&self) -> f32 {
        self.shown_px.0.max(0) as f32 / self.s
    }

    /// Puts the panel at its height: its bottom on the window's bottom (rising out of the dock)
    /// or its top on the window's top (dropping down from a box). Only the panel takes the mouse.
    fn place_panel(&mut self) {
        let (pw, ph) = (self.win.2, self.win.3);
        let h = ((self.h * self.s).round() as i32).clamp(1, ph.max(1));
        let top = if self.drops_down { 0 } else { ph - h };
        if self.shown_px != (top, h) {
            self.shown_px = (top, h);
            let (x, y) = (self.win.0, self.win.1);
            self.stage.set_panel(RECT { left: x, top: y + top, right: x + pw, bottom: y + top + h });
            // Moving it ends the grow it may still be in (only a group clicked straight away).
            if self.open {
                self.stage.rest(&self.glass());
            }
        }
        // While a group moves the region only grows (a frame early is fine: that part is
        // see-through), so the panel is never cut short.
        let moving = self.unfolding.is_some() || !self.folding.is_empty();
        let want = if moving && self.region.0 == pw && self.region.1 >= 0 {
            (pw, self.region.1.min(top), self.region.2.max(top + h))
        } else {
            (pw, top, top + h)
        };
        if want != self.region {
            self.region = want;
            // While it grows the whole window shows (the glass is on its way).
            if self.stage.settled() {
                self.clip_to_region();
            }
        }
    }

    /// Only the panel (`region`) is left in the window.
    fn clip_to_region(&self) {
        let (x, y) = (self.win.0, self.win.1);
        let r = self.region;
        if r.1 >= 0 {
            self.stage.clip_to(self.hwnd, RECT { left: x, top: y + r.1, right: x + r.0, bottom: y + r.2 });
        }
    }

    /// The layers that move as it opens and closes.
    fn glass(&self) -> crate::morph::Glass<'_> {
        crate::morph::Glass { panel: &self.panel, content: &self.content, brush: &self.brush, round: &self.round }
    }

    /// A mouse message's position, in the room's pixels.
    fn xy(&self, lp: LPARAM) -> (f32, f32) {
        let f = self.stage.frame();
        let (ox, oy) = ((self.win.0 - f.left) as f32, (self.win.1 - f.top) as f32);
        ((lp.0 & 0xFFFF) as i16 as f32 - ox, ((lp.0 >> 16) & 0xFFFF) as i16 as f32 - oy)
    }

    /// Can this row be hovered and clicked?
    fn active(&self, row: usize) -> bool {
        // Not the items of a group folding away.
        if self.rows.get(row).is_some_and(|r| r.at.1.is_some() && self.is_folding(r.at.0)) {
            return false;
        }
        self.rows.get(row).and_then(|r| self.entry(r.at)).is_some_and(|e| match e {
            Entry::Item { enabled, .. } => *enabled,
            Entry::Group { .. } => true,
            Entry::Field { .. } => true,
            Entry::Rich { .. } | Entry::Tile { .. } => true,
            _ => false,
        })
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let (x, y) = (x / self.s, y / self.s - self.panel_top());
        if x < INSET || x >= self.w - INSET || !(0.0..self.h).contains(&y) {
            return None;
        }
        let y = y + self.scroll;
        let (placed, _) = self.placed(false);
        placed
            .iter()
            .zip(&self.rows)
            .position(|(p, r)| {
                let (left, right) = r.bounds(self.w);
                x >= left && x < right && y >= p.top && y < p.top + r.h && y >= p.clip.0 && y < p.clip.1
            })
            .filter(|&i| self.active(i) && self.visible(i, &placed))
    }

    /// Scrolls (if the menu is taller than the screen) so row `i` shows, once the groups have
    /// finished moving.
    fn scroll_to(&mut self, i: usize) {
        let (placed, content) = self.placed(true);
        if let (Some(p), Some(r)) = (placed.get(i), self.rows.get(i)) {
            let row = Row { top: p.top, ..*r };
            self.scroll = scroll_to_row(self.scroll, &row, content.min(self.room), content);
        }
    }

    fn scroll_wheel(&mut self, delta: i16, x: f32, y: f32) {
        let max_scroll = (self.placed(false).1 - self.h).max(0.0);
        let scroll = (self.scroll - delta as f32 / 120.0 * ROW_H * 3.0).clamp(0.0, max_scroll);
        if scroll != self.scroll {
            self.scroll = scroll;
            self.pressed = None;
            self.on_move(x, y);
            self.draw();
        }
    }

    fn draw(&self) {
        if self.open { let _ = self.paint(); }
    }

    fn paint(&self) -> Result<()> {
        let s = self.s;
        let (dark, accent) = crate::settings::theme();
        let ink = if dark { (1.0, 1.0, 1.0) } else { (0.0, 0.0, 0.0) };
        unsafe {
            let interop: ICompositionDrawingSurfaceInterop = self.surface.cast()?;
            let mut off = POINT::default();
            let (ctx, drawing) = crate::gfx::begin_draw(&interop, &mut off)?;
            ctx.SetDpi(96.0, 96.0);
            ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32));
            ctx.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            let viewport = D2D_RECT_F { left: 0.0, top: 0.0, right: self.w * s, bottom: self.h * s };
            ctx.PushAxisAlignedClip(&viewport, D2D1_ANTIALIAS_MODE_ALIASED);
            let mut visible_tiles = Vec::new();
            let result = (|| -> Result<()> {
                // How visible the row being drawn is (rows fade in as their group unfolds).
                let fade = Cell::new(1.0f32);
                let brush = |a: f32| ctx.CreateSolidColorBrush(&D2D1_COLOR_F { r: ink.0, g: ink.1, b: ink.2, a: a * fade.get() }, None);
                let tinted = |c: D2D1_COLOR_F, a: f32| ctx.CreateSolidColorBrush(&D2D1_COLOR_F { a: c.a * a * fade.get(), ..c }, None);
                let text = |txt: &str, r: D2D_RECT_F, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT, b: &ID2D1Brush, font: PCWSTR| -> Result<()> {
                    let fmt = self.dwrite.CreateTextFormat(font, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size * s, w!("en-us"))?;
                    fmt.SetTextAlignment(align)?;
                    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                    let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                    let _ = fmt.SetTrimming(&trim, None);
                    let wide: Vec<u16> = txt.encode_utf16().collect();
                    ctx.DrawText(&wide, &fmt, &r, b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    Ok(())
                };
                let ui = w!("Segoe UI Variable Text");
                let icons = w!("Segoe Fluent Icons");
                let on_accent_c = if dark { D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 } } else { D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 } };
                let w = self.w;
                let origin = Matrix3x2::translation(off.x as f32, off.y as f32);
                let (placed, _) = self.placed(false);
                for (i, (row, p)) in self.rows.iter().zip(&placed).enumerate() {
                    let Some(e) = self.entry(row.at) else { continue };
                    let offset = p.top - row.top - self.scroll;
                    let (clip_top, clip_bottom) = ((p.clip.0 - self.scroll).max(0.0), (p.clip.1 - self.scroll).min(self.h));
                    if p.alpha <= 0.0 || clip_bottom <= clip_top || row.top + offset + row.h <= 0.0 || row.top + offset >= self.h {
                        continue;
                    }
                    fade.set(p.alpha);
                    // A group's items only show in the room opened for them so far.
                    let nested = row.at.1.is_some();
                    if nested {
                        ctx.SetTransform(&origin);
                        ctx.PushAxisAlignedClip(&D2D_RECT_F { left: 0.0, top: clip_top * s, right: w * s, bottom: clip_bottom * s }, D2D1_ANTIALIAS_MODE_ALIASED);
                    }
                    let drawn = (|| -> Result<()> {
                    ctx.SetTransform(&Matrix3x2::translation(off.x as f32, off.y as f32 + offset * s));
                    let rect = |l: f32, r: f32| D2D_RECT_F { left: l * s, top: row.top * s, right: r * s, bottom: (row.top + row.h) * s };
                    let nested = row.at.1.is_some();
                    let lit = self.glow(row.at);
                    if lit > 0.0 {
                        // The highlight fades in and out, and darkens while held down.
                        let held = self.pressed == Some(i) && self.hover == Some(i);
                        let base = if dark { 0.08 } else { 0.06 } * if held { 1.8 } else { 1.0 };
                        let (left, right) = row.bounds(w);
                        let bounds = rect(left, right);
                        let bounds = if row.column.is_some() {
                            D2D_RECT_F { top: bounds.top + 2.0 * s, bottom: bounds.bottom - 2.0 * s, ..bounds }
                        } else {
                            bounds
                        };
                        let hl = D2D1_ROUNDED_RECT { rect: bounds, radiusX: 4.0 * s, radiusY: 4.0 * s };
                        ctx.FillRoundedRectangle(&hl, &brush(base * lit)?);
                    }
                    match e {
                        Entry::Separator => {
                            let y = (row.top + row.h / 2.0) * s;
                            ctx.FillRectangle(&D2D_RECT_F { left: 0.0, top: y.floor(), right: w * s, bottom: y.floor() + 1.0 }, &brush(if dark { 0.09 } else { 0.08 })?);
                        }
                        Entry::Header(t) | Entry::FolderTitle(t) => {
                            let align = if matches!(e, Entry::FolderTitle(_)) { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING };
                            text(t, rect(INSET + 12.0, w - INSET - 12.0), 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, align, &brush(0.95)?.cast()?, ui)?;
                        }
                        Entry::Label(t) => {
                            text(t, D2D_RECT_F { top: (row.top + 4.0) * s, ..rect(INSET + 12.0, w - INSET - 12.0) }, 12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.6)?.cast()?, ui)?;
                        }
                        Entry::Item { text: t, glyph, mark, enabled, indent, .. } => {
                            let alpha = if *enabled { 0.92 } else { 0.38 };
                            let shift = if *indent || nested { INDENT } else { 0.0 };
                            if let Some(g) = glyph {
                                text(&g.to_string(), rect(INSET + shift, INSET + shift + GLYPH_W), 14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(alpha * 0.9)?.cast()?, icons)?;
                            }
                            text(t, rect(INSET + shift + self.lead(), w - INSET - TRAIL_W + 8.0), FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(alpha)?.cast()?, ui)?;
                            match mark {
                                Mark::Switch(on) => {
                                    // A small toggle switch, like Windows Settings. Its knob
                                    // slides across and the track fills in as it flips.
                                    let id = match e {
                                        Entry::Item { id, .. } => *id,
                                        _ => 0,
                                    };
                                    let t = self.knobs.iter().find(|k| k.0 == id).map(|k| k.1).unwrap_or(if *on { 1.0 } else { 0.0 });
                                    let held = self.pressed == Some(i) && self.hover == Some(i);
                                    let (sw, sh) = (36.0 * s, 18.0 * s);
                                    let cx = (w - INSET - 12.0) * s - sw;
                                    let cy = (row.top + row.h / 2.0) * s - sh / 2.0;
                                    let pill = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: cx, top: cy, right: cx + sw, bottom: cy + sh }, radiusX: sh / 2.0, radiusY: sh / 2.0 };
                                    let knob_r = (5.0 + t + if lit > 0.0 { 0.6 * lit } else { 0.0 }) * s;
                                    // While held down the knob stretches a little towards where it's going.
                                    let stretch = if held { 3.0 * s } else { 0.0 };
                                    let (from_x, to_x) = (cx + sh / 2.0, cx + sw - sh / 2.0);
                                    let knob_x = from_x + (to_x - from_x) * t;
                                    let knob = D2D1_ROUNDED_RECT {
                                        rect: D2D_RECT_F { left: knob_x - knob_r - if t > 0.5 { stretch } else { 0.0 }, top: cy + sh / 2.0 - knob_r, right: knob_x + knob_r + if t > 0.5 { 0.0 } else { stretch }, bottom: cy + sh / 2.0 + knob_r },
                                        radiusX: knob_r,
                                        radiusY: knob_r,
                                    };
                                    if *enabled {
                                        if t < 1.0 {
                                            ctx.DrawRoundedRectangle(&pill, &brush(alpha * 0.7 * (1.0 - t))?, 1.0 * s, None);
                                            ctx.FillRoundedRectangle(&knob, &brush(alpha * 0.8 * (1.0 - t))?);
                                        }
                                        if t > 0.0 {
                                            ctx.FillRoundedRectangle(&pill, &tinted(accent, t)?);
                                            ctx.FillRoundedRectangle(&knob, &tinted(on_accent_c, t)?);
                                        }
                                    } else if *on {
                                        ctx.FillRoundedRectangle(&pill, &brush(0.25)?);
                                        ctx.FillRoundedRectangle(&knob, &brush(0.5)?);
                                    } else {
                                        ctx.DrawRoundedRectangle(&pill, &brush(alpha * 0.7)?, 1.0 * s, None);
                                        ctx.FillRoundedRectangle(&knob, &brush(alpha * 0.8)?);
                                    }
                                }
                                Mark::Tick(on) => {
                                    let id = match e {
                                        Entry::Item { id, .. } => *id,
                                        _ => 0,
                                    };
                                    let t = self.ticks.iter().find(|k| k.0 == id).map(|k| k.1).unwrap_or(if *on { 1.0 } else { 0.0 });
                                    if t > 0.0 {
                                        // Fades in while dropping into place.
                                        let r = rect(w - INSET - 40.0, w - INSET - 8.0);
                                        let lift = (1.0 - t) * 4.0 * s;
                                        text("\u{E73E}", D2D_RECT_F { top: r.top - lift, bottom: r.bottom - lift, ..r }, 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &tinted(accent, t)?.cast()?, icons)?;
                                    }
                                }
                                _ => {}
                            }
                        }
                        Entry::Rich { pic, badge, title, detail, frac, .. } => {
                            // The picture, a logo on its corner over a soft shadow, then the
                            // name, a line under it and the bar.
                            let side = 34.0;
                            let (pl, pt) = (INSET + 8.0, row.top + (row.h - side) / 2.0);
                            match pic {
                                Some(px) => picture(&ctx, px, pl * s, pt * s, side * s, 7.0 * s)?,
                                None => text("\u{E896}", D2D_RECT_F { left: pl * s, top: pt * s, right: (pl + side) * s, bottom: (pt + side) * s }, 18.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.85)?.cast()?, icons)?,
                            }
                            if let Some(b) = badge {
                                let bs = (side * 0.5).round();
                                let (bl, bt) = (pl + side - bs + 4.0, pt + side - bs + 4.0);
                                picture(&ctx, b, bl * s, bt * s, bs * s, bs * 0.3 * s)?;
                            }
                            let (tl, tr) = (pl + side + 12.0, w - INSET - 12.0);
                            let at = |t: f32, b: f32| D2D_RECT_F { left: tl * s, top: (row.top + t) * s, right: tr * s, bottom: (row.top + b) * s };
                            text(title, at(6.0, 24.0), FONT, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.95)?.cast()?, ui)?;
                            text(detail, at(23.0, 39.0), 11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.62)?.cast()?, ui)?;
                            if let Some(f) = frac {
                                let (by, bh) = ((row.top + 42.0) * s, (3.0 * s).round().max(2.0));
                                let track = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: tl * s, top: by, right: tr * s, bottom: by + bh }, radiusX: bh / 2.0, radiusY: bh / 2.0 };
                                ctx.FillRoundedRectangle(&track, &brush(0.18)?);
                                let fw = ((tr - tl) * s * f.clamp(0.0, 1.0)).max(if *f > 0.0 { bh } else { 0.0 });
                                if fw > 0.0 {
                                    let fill = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { right: tl * s + fw, ..track.rect }, ..track };
                                    ctx.FillRoundedRectangle(&fill, &tinted(accent, 1.0)?);
                                }
                            }
                        }
                        Entry::Meter { title, detail, fraction } => {
                            let track = |top: f32, bottom: f32| D2D_RECT_F {
                                top: (row.top + top) * s,
                                bottom: (row.top + bottom) * s,
                                ..rect(INSET + 12.0, w - INSET - 12.0)
                            };
                            text(title, track(2.0, 22.0), FONT, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.96)?.cast()?, ui)?;
                            text(detail, track(22.0, 40.0), 11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.72)?.cast()?, ui)?;
                            let bg = track(43.0, 46.0);
                            let radius = (bg.bottom - bg.top) / 2.0;
                            ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: bg, radiusX: radius, radiusY: radius }, &brush(0.19)?);
                            if *fraction > 0.0 {
                                let right = bg.left + (bg.right - bg.left) * fraction.min(1.0);
                                let radius = radius.min((right - bg.left) / 2.0);
                                ctx.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: D2D_RECT_F { right, ..bg }, radiusX: radius, radiusY: radius }, &tinted(accent, 1.0)?);
                            }
                        }
                        Entry::Tile { id, name, path, drag_id, appearance, .. } => {
                            let (left, right) = row.bounds(w);
                            let (mid, top) = ((left + right) / 2.0, row.top);
                            visible_tiles.push(*id);
                            if self.tile_drag.as_ref().is_some_and(|drag| drag.id == *drag_id && drag.ghost.is_some()) {
                                // The dragged picture is now in the pointer's overlay window.
                            } else if let Some(bitmap) = self.folder_icon(*id, path, *appearance) {
                                let half = bitmap.GetSize().width / 2.0;
                                let (x, y) = (mid * s, (top + 25.0) * s);
                                let bounds = D2D_RECT_F { left: x - half, top: y - half, right: x + half, bottom: y + half };
                                ctx.DrawBitmap(&bitmap, Some(&bounds), p.alpha, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
                            } else {
                                let icon = D2D_RECT_F { top: (top + 10.0) * s, bottom: (top + 40.0) * s, ..rect(left, right) };
                                text("\u{E8B7}", icon, 22.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.88)?.cast()?, icons)?;
                            }
                            let title = D2D_RECT_F { top: (top + 45.0) * s, bottom: (top + 65.0) * s, ..rect(left + 4.0, right - 4.0) };
                            text(name, title, 12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.95)?.cast()?, ui)?;
                        }
                        Entry::Group { text: t, glyph, .. } => {
                            if let Some(g) = glyph {
                                text(&g.to_string(), rect(INSET, INSET + GLYPH_W), 14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.85)?.cast()?, icons)?;
                            }
                            text(t, rect(INSET + GLYPH_W, w - INSET - 40.0), FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.92)?.cast()?, ui)?;
                            // The chevron turns over as the group unfolds.
                            let turn = self.reveal(row.at.0);
                            let r = rect(w - INSET - 40.0, w - INSET - 8.0);
                            let centre = D2D_POINT_2F { x: (r.left + r.right) / 2.0, y: (r.top + r.bottom) / 2.0 };
                            ctx.SetTransform(&(Matrix3x2::rotation(180.0 * turn, centre.x, centre.y) * Matrix3x2::translation(off.x as f32, off.y as f32 + offset * s)));
                            text("\u{E70D}", r, 10.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.7)?.cast()?, icons)?;
                        }
                        Entry::Field { id, text: t, hint, glyph } => {
                            let shift = if nested { INDENT } else { 0.0 };
                            if let Some(g) = glyph {
                                text(&g.to_string(), rect(INSET + shift, INSET + shift + GLYPH_W), 14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, &brush(0.83)?.cast()?, icons)?;
                            }
                            // The box, like Settings' text boxes: a line under it in the accent
                            // colour while typing.
                            let typing = self.editing.as_ref().filter(|e| e.0 == *id).map(|e| &e.1);
                            let (bl, br) = (INSET + shift + self.lead(), w - INSET - 8.0);
                            let (bt, bb) = (row.top + 4.0, row.top + row.h - 4.0);
                            let boxr = D2D_RECT_F { left: bl * s, top: bt * s, right: br * s, bottom: bb * s };
                            let rr = D2D1_ROUNDED_RECT { rect: boxr, radiusX: 4.0 * s, radiusY: 4.0 * s };
                            ctx.FillRoundedRectangle(&rr, &brush(if typing.is_some() { 0.10 } else { 0.06 })?);
                            ctx.DrawRoundedRectangle(&rr, &brush(0.14)?, 1.0 * s, None);
                            if typing.is_some() {
                                let line = D2D_RECT_F { left: boxr.left + 2.0 * s, top: boxr.bottom - 2.0 * s, right: boxr.right - 2.0 * s, bottom: boxr.bottom };
                                ctx.FillRectangle(&line, &tinted(accent, 1.0)?);
                            }
                            let pad = 8.0;
                            let inner = D2D_RECT_F { left: (bl + pad) * s, top: bt * s, right: (br - pad) * s, bottom: bb * s };
                            ctx.PushAxisAlignedClip(&inner, D2D1_ANTIALIAS_MODE_ALIASED);
                            let shown = (|| -> Result<()> {
                                match typing {
                                    Some(te) => {
                                        let all = te.text();
                                        let at = |n: usize| self.text_width(&te.before(n), DWRITE_FONT_WEIGHT_NORMAL);
                                        // Slid along so the caret stays in the box.
                                        let room = br - bl - pad * 2.0 - 2.0;
                                        let scroll = (at(te.caret()) - room).max(0.0);
                                        let x0 = bl + pad - scroll;
                                        let (a, b) = te.selection();
                                        if a != b {
                                            let sel = D2D_RECT_F { left: (x0 + at(a)) * s, top: (bt + 5.0) * s, right: (x0 + at(b)) * s, bottom: (bb - 5.0) * s };
                                            ctx.FillRectangle(&sel, &tinted(accent, 0.45)?);
                                        }
                                        text(&all, D2D_RECT_F { left: x0 * s, right: (x0 + 10_000.0) * s, ..inner }, FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.95)?.cast()?, ui)?;
                                        let cx = ((x0 + at(te.caret())) * s).round();
                                        ctx.FillRectangle(&D2D_RECT_F { left: cx, top: (bt + 6.0) * s, right: cx + s.round().max(1.0), bottom: (bb - 6.0) * s }, &brush(0.95)?);
                                    }
                                    None if t.is_empty() => text(hint, inner, FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.45)?.cast()?, ui)?,
                                    None => text(t, inner, FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, &brush(0.92)?.cast()?, ui)?,
                                }
                                Ok(())
                            })();
                            ctx.PopAxisAlignedClip();
                            shown?;
                        }
                    }
                    Ok(())
                    })();
                    if nested {
                        ctx.SetTransform(&origin);
                        ctx.PopAxisAlignedClip();
                    }
                    drawn?;
                }
                Ok(())
            })();
            if let Ok(mut cache) = self.folder_icons.try_borrow_mut() {
                cache.bitmaps.retain(|id, _| visible_tiles.contains(id));
            }
            ctx.PopAxisAlignedClip();
            drawing.end()?;
            result
        }
    }

    fn folder_icon(&self, id: usize, path: &str, appearance: IconAppearance) -> Option<ID2D1Bitmap1> {
        let mut cache = self.folder_icons.borrow_mut();
        if let Some(bitmap) = cache.bitmaps.get(&id) {
            return bitmap.clone();
        }
        if cache.context.is_none() {
            cache.context = self.gfx.new_icon_context().ok();
        }
        let px = 30.0 * self.s;
        let bitmap = cache.context.as_ref().and_then(|ctx| {
            let image = crate::apps::load_icon_now(path, (2.0 * px).round() as i32)?;
            appearance.bitmap(ctx, &image, px).ok()
        });
        cache.bitmaps.insert(id, bitmap.clone());
        bitmap
    }

    fn on_move(&mut self, x: f32, y: f32) {
        if !self.tracking {
            self.tracking = true;
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            if self.pressed.is_some() && self.pressed != h {
                self.pressed = None;
            }
            self.start_anim();
        }
    }

    fn move_tile(&mut self, at: POINT) {
        let Some(mut drag) = self.tile_drag.take() else { return };
        let started = !drag.active && drag.moved(at, self.s);
        if started {
            drag.active = true;
            self.pressed = None;
            self.hover = None;
            if let Some(Entry::Tile { path, appearance, .. }) = self.entries.iter().find(|entry| {
                matches!(entry, Entry::Tile { drag_id, .. } if *drag_id == drag.id)
            }) {
                drag.ghost = TileGhost::new(self, path, *appearance).ok();
            }
        }
        if let Some(ghost) = &drag.ghost { ghost.follow(at); }
        self.tile_drag = Some(drag);
        if started { self.draw(); }
    }

    /// Clicks (or Enter on) a row: an item's id and whether it's a switch or tick, or a group
    /// unfolds / folds.
    fn press(&mut self, row: usize) -> Option<(usize, bool)> {
        let at = self.rows.get(row)?.at;
        // Anything else clicked: the text box being typed in is left as it was.
        if !matches!(self.entry(at), Some(Entry::Field { .. })) {
            self.editing = None;
        }
        match self.entry(at)? {
            Entry::Field { id, text, .. } => {
                // Clicked: type in it, all of it selected (so typing replaces it).
                if self.editing.as_ref().is_none_or(|e| e.0 != *id) {
                    let mut t = crate::textedit::TextEdit::new(text);
                    t.select_all();
                    self.editing = Some((*id, t));
                    self.draw();
                }
                None
            }
            Entry::Item { id, enabled: true, mark, .. } => Some((*id, *mark != Mark::None)),
            Entry::Rich { id, .. } | Entry::Tile { id, .. } => Some((*id, false)),
            Entry::Group { .. } => {
                // Each carries on from where it is, if clicked again while still moving.
                let g = at.0;
                let now = self.reveal(g);
                if self.unfolded == Some(g) {
                    self.fold(g);
                    self.unfolded = None;
                    self.unfolding = None;
                } else {
                    if let Some(open) = self.unfolded {
                        self.fold(open);
                    }
                    self.folding.retain(|f| f.0 != g);
                    self.unfolded = Some(g);
                    self.unfolding = Some(started_at(now));
                }
                self.layout();
                self.hover = self.rows.iter().position(|r| r.at == at);
                if let Some(i) = self.hover {
                    self.scroll_to(i);
                }
                self.draw();
                self.start_anim();
                None
            }
            _ => None,
        }
    }

    /// A typed character (WM_CHAR) while a text box has the caret. False if none has it.
    fn on_char(&mut self, c: u32) -> bool {
        let hwnd = self.hwnd;
        if self.opener.is_some() && self.editing.is_some() && (c == 0x20 || c == 0x0D) {
            return true;
        }
        let Some((id, t)) = self.editing.as_mut() else { return false };
        match c {
            0x08 => t.backspace(),
            0x0D => {
                // Enter: offered to the caller, who saves it and shows the menu again.
                let (id, text) = (*id, t.text().trim().to_string());
                self.editing = None;
                TYPED.with(|x| *x.borrow_mut() = Some(text));
                TOGGLED.with(|x| x.set(Some(id)));
            }
            // Esc: left as it was (the menu stays; Esc again closes it).
            0x1B => self.editing = None,
            0x01 => t.select_all(),
            0x03 => {
                let s = t.selected();
                if !s.is_empty() {
                    crate::textedit::set_clipboard(hwnd, &s);
                }
            }
            0x18 => {
                let s = t.selected();
                if !s.is_empty() && crate::textedit::set_clipboard(hwnd, &s) {
                    t.cut();
                }
            }
            0x16 => {
                if let Some(s) = crate::textedit::clipboard_text() {
                    t.insert(&s);
                }
            }
            c if c >= 0x20 => {
                if let Some(ch) = char::from_u32(c) {
                    t.insert(&ch.to_string());
                }
            }
            _ => {}
        }
        self.draw();
        true
    }

    /// A key (WM_KEYDOWN) while a text box has the caret: arrows, Home, End, Delete. True if
    /// the text box took it (the keys that type go on to WM_CHAR, so they're taken too).
    fn on_key(&mut self, vk: VIRTUAL_KEY) -> bool {
        let extend = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let Some((_, t)) = self.editing.as_mut() else { return false };
        match vk {
            VK_LEFT => t.left(extend),
            VK_RIGHT => t.right(extend),
            VK_HOME => t.home(extend),
            VK_END => t.end(extend),
            VK_DELETE => t.delete(),
            // Up and down leave the box.
            VK_UP | VK_DOWN => {
                self.editing = None;
                self.draw();
                return false;
            }
            _ => return true,
        }
        self.draw();
        true
    }

    /// Every switch and tick, by item id.
    fn marks(&self) -> Vec<(usize, Mark)> {
        let mut out = Vec::new();
        let mut add = |e: &Entry| {
            if let Entry::Item { id, mark, .. } = e {
                if *mark != Mark::None {
                    out.push((*id, *mark));
                }
            }
        };
        for e in &self.entries {
            add(e);
            if let Entry::Group { entries, .. } = e {
                entries.iter().for_each(&mut add);
            }
        }
        out
    }

    /// Shows new entries in place (after a switch or tick was applied): what changed slides or
    /// fades to its new state, and the group unfolded and the row under the mouse stay.
    fn replace(&mut self, entries: Vec<Entry>) {
        let old = self.marks();
        let at = self.hover.and_then(|h| self.rows.get(h)).map(|r| r.at);
        self.entries = entries;
        for (id, mark) in self.marks() {
            match (old.iter().find(|o| o.0 == id).map(|o| o.1), mark) {
                (Some(Mark::Switch(a)), Mark::Switch(b)) if a != b => {
                    if !self.knobs.iter().any(|k| k.0 == id) {
                        self.knobs.push((id, if a { 1.0 } else { 0.0 }));
                    }
                }
                (Some(Mark::Tick(a)), Mark::Tick(b)) if a != b => {
                    if !self.ticks.iter().any(|k| k.0 == id) {
                        self.ticks.push((id, if a { 1.0 } else { 0.0 }));
                    }
                }
                _ => {}
            }
        }
        if self.unfolded.is_some_and(|i| !matches!(self.entries.get(i), Some(Entry::Group { .. }))) {
            self.unfolded = None;
        }
        self.layout();
        self.hover = at.and_then(|at| self.rows.iter().position(|r| r.at == at)).filter(|&i| self.active(i));
        self.pressed = None;
        self.draw();
        self.start_anim();
    }

    fn start_anim(&mut self) {
        if !self.open { return; }
        if self.last_frame.is_none() {
            self.last_frame = Some(std::time::Instant::now());
        }
        self.frames.start(self.hwnd, WM_APP_FRAME);
    }

    /// One screen frame of the menu's animations.
    fn tick(&mut self) {
        let now = std::time::Instant::now();
        let dt = self.last_frame.map(|t| (now - t).as_secs_f32()).unwrap_or(1.0 / 60.0).clamp(0.001, 0.05);
        self.last_frame = Some(now);
        let mut busy = false;
        let mut ease = |v: &mut f32, target: f32, rate: f32| {
            *v += (target - *v) * (1.0 - (-dt * rate).exp());
            if (target - *v).abs() < 0.01 {
                *v = target;
            } else {
                busy = true;
            }
        };
        let lit = self.hover.and_then(|h| self.rows.get(h)).map(|r| r.at);
        if let Some(at) = lit {
            if !self.glows.iter().any(|g| g.0 == at) {
                self.glows.push((at, 0.0));
            }
        }
        for g in &mut self.glows {
            let target = if Some(g.0) == lit { 1.0 } else { 0.0 };
            // Lights up quickly, fades out a little slower.
            let rate = if target > g.1 { 30.0 } else { 14.0 };
            ease(&mut g.1, target, rate);
        }
        self.glows.retain(|g| g.1 > 0.0 || Some(g.0) == lit);
        let marks = self.marks();
        let state = |id: usize| marks.iter().find(|m| m.0 == id).map(|m| matches!(m.1, Mark::Switch(true) | Mark::Tick(true)));
        for k in &mut self.knobs {
            let target = if state(k.0).unwrap_or(false) { 1.0 } else { 0.0 };
            ease(&mut k.1, target, 16.0);
        }
        for t in &mut self.ticks {
            let target = if state(t.0).unwrap_or(false) { 1.0 } else { 0.0 };
            ease(&mut t.1, target, 18.0);
        }
        self.knobs.retain(|k| state(k.0).is_some_and(|on| k.1 != if on { 1.0 } else { 0.0 }));
        self.ticks.retain(|t| state(t.0).is_some_and(|on| t.1 != if on { 1.0 } else { 0.0 }));
        if let Some(t0) = self.unfolding {
            let n = self.unfolded.and_then(|i| match self.entries.get(i) {
                Some(Entry::Group { entries, .. }) => Some(entries.len()),
                _ => None,
            });
            let total = unfold_ms() + unfold_stagger_ms() * n.unwrap_or(0) as f32;
            if n.is_some() && now.saturating_duration_since(t0).as_secs_f32() * 1000.0 < total {
                busy = true;
            } else {
                self.unfolding = None;
            }
        }
        if !self.folding.is_empty() {
            let before = self.folding.len();
            self.folding.retain(|&(_, t0, _)| now.saturating_duration_since(t0).as_secs_f32() * 1000.0 < unfold_ms());
            busy |= !self.folding.is_empty();
            if self.folding.len() != before {
                // Folded away: its items go.
                let at = self.hover.and_then(|h| self.rows.get(h)).map(|r| r.at);
                let held = self.pressed.and_then(|h| self.rows.get(h)).map(|r| r.at);
                self.layout();
                self.hover = at.and_then(|at| self.rows.iter().position(|r| r.at == at));
                self.pressed = held.and_then(|at| self.rows.iter().position(|r| r.at == at));
            }
        }
        self.fit_height();
        self.draw();
        if !busy {
            self.frames.stop();
            self.last_frame = None;
        }
    }

    /// How lit a row's highlight is (0..1).
    fn glow(&self, at: (usize, Option<usize>)) -> f32 {
        self.glows.iter().find(|g| g.0 == at).map(|g| g.1).unwrap_or(0.0)
    }

    /// How visible a nested row is as its group unfolds (each a little after the one above).
    fn unfold(&self, at: (usize, Option<usize>)) -> f32 {
        let (Some(t0), Some(j)) = (self.unfolding, at.1) else { return 1.0 };
        Self::stagger(t0.elapsed().as_secs_f32() * 1000.0, j)
    }

    /// Up/down arrows move the highlight between rows that can be clicked.
    fn step(&mut self, by: isize) {
        let n = self.rows.len() as isize;
        if n == 0 {
            return;
        }
        let mut i = self.hover.map(|h| h as isize).unwrap_or(if by > 0 { -1 } else { n });
        let (placed, _) = self.placed(false);
        for _ in 0..n {
            i = (i + by).rem_euclid(n);
            let (row_i, at) = (i as usize, self.rows[i as usize].at);
            if self.active(row_i) && !self.visible(row_i, &placed) && at.1.is_some() && self.unfolded == Some(at.0) {
                // The open group's items haven't come in yet: stay put rather than skip past them.
                return;
            }
            if self.active(row_i) && self.visible(row_i, &placed) {
                self.hover = Some(i as usize);
                self.scroll_to(i as usize);
                self.start_anim();
                return;
            }
        }
    }

    /// Keeps arrows aligned with the grid. Up and down can also leave the grid for menu actions.
    fn step_tile(&mut self, key: VIRTUAL_KEY) -> bool {
        let Some(row) = self.hover.and_then(|hover| self.rows.get(hover)).copied() else { return false };
        let Some(col) = row.column else { return false };
        let (top, col) = match key {
            VK_LEFT if col > 0 => (row.top, col - 1),
            VK_RIGHT if col + 1 < TILE_COLS => (row.top, col + 1),
            VK_UP => (row.top - TILE_H, col),
            VK_DOWN => (row.top + TILE_H, col),
            VK_LEFT | VK_RIGHT => return true,
            _ => return false,
        };
        let aligned = self.rows.iter().position(|r| r.top == top && r.column == Some(col));
        let target = match key {
            VK_UP | VK_DOWN => aligned.or_else(|| {
                // A short last row still has a sensible vertical target at its far edge.
                self.rows.iter().rposition(|r| r.top == top && r.column.is_some()).or_else(|| {
                    let down = key == VK_DOWN;
                    let direction = |&(i, r): &(usize, &Row)| r.column.is_none()
                        && (if down { r.top > row.top } else { r.top < row.top })
                        && self.active(i);
                    if down {
                        self.rows.iter().enumerate().find(direction).map(|(i, _)| i)
                    } else {
                        self.rows.iter().enumerate().rfind(direction).map(|(i, _)| i)
                    }
                })
            }),
            _ => aligned,
        };
        if let Some(target) = target {
            self.hover = Some(target);
            self.scroll_to(target);
            self.start_anim();
        }
        true
    }
}

/// An item was clicked: a switch or tick is offered to the caller (who may keep the menu open),
/// anything else ends the menu.
fn picked_row(p: Option<(usize, bool)>) {
    match p {
        Some((id, true)) => TOGGLED.with(|t| t.set(Some(id))),
        Some((id, false)) => finish(Some(id)),
        None => {}
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                with(|m| {
                    let mut at = POINT::default();
                    if m.tile_drag.is_some() && GetCursorPos(&mut at).is_ok() {
                        m.move_tile(at);
                        if m.tile_drag.as_ref().is_some_and(|drag| drag.active) { return; }
                    }
                    let (x, y) = m.xy(lp);
                    m.on_move(x, y)
                });
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let mut pt = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = ScreenToClient(hwnd, &mut pt);
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
                with(|m| {
                    let (x, y) = m.xy(LPARAM((((pt.y as u16 as u32) << 16) | pt.x as u16 as u32) as isize));
                    m.scroll_wheel(delta, x, y)
                });
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with(|m| {
                    m.tracking = false;
                    m.hover = None;
                    m.pressed = None;
                    m.start_anim();
                });
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let capture = with(|m| {
                    let (x, y) = m.xy(lp);
                    m.pressed = if m.deaf_until.is_some_and(|t| std::time::Instant::now() < t) { None } else { m.hit(x, y) };
                    m.tile_drag = if msg == WM_LBUTTONDOWN {
                        m.pressed.and_then(|i| match m.entry(m.rows[i].at) {
                            Some(Entry::Tile { drag_id, drop_area, .. }) => {
                                let mut start = POINT::default();
                                GetCursorPos(&mut start).ok()?;
                                Some(TileDrag { id: *drag_id, start, drop_area: *drop_area, active: false, ghost: None })
                            }
                            _ => None,
                        })
                    } else {
                        None
                    };
                    m.draw();
                    m.tile_drag.is_some()
                }).unwrap_or(false);
                if capture {
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let picked = with(|m| {
                    let (x, y) = m.xy(lp);
                    let drag = m.tile_drag.take();
                    if let Some(drag) = drag.filter(|_| msg == WM_LBUTTONUP) {
                        let mut at = POINT::default();
                        let cursor = GetCursorPos(&mut at).is_ok();
                        if drag.active || (cursor && drag.moved(at, m.s)) {
                            m.pressed = None;
                            if cursor && drag.accepts_drop(at) {
                                TILE_DROP.with(|drop| drop.set(Some(at)));
                                return Some((drag.id, false));
                            }
                            m.draw();
                            return None;
                        }
                    }
                    // Only a row pressed and let go on (rows move while a group unfolds).
                    let down = m.pressed.take();
                    let p = m.hit(x, y).filter(|&r| Some(r) == down).and_then(|r| m.press(r));
                    m.draw();
                    p
                });
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
                picked_row(picked.flatten());
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                with(|m| {
                    let dragged = m.tile_drag.take().is_some();
                    m.pressed = None;
                    if dragged && m.open { m.draw(); }
                });
                LRESULT(0)
            }
            WM_APP_FRAME => {
                with(|m| {
                    if m.frames.arrived(hwnd, WM_APP_FRAME, wp.0) {
                        m.tick();
                    }
                });
                LRESULT(0)
            }
            WM_TIMER if wp.0 == crate::morph::TIMER_START => {
                with(|m| m.stage.start(hwnd, &m.gfx.compositor, &m.glass()));
                LRESULT(0)
            }
            WM_TIMER if wp.0 == crate::morph::TIMER_SETTLE => {
                let _ = KillTimer(hwnd, crate::morph::TIMER_SETTLE);
                with(|m| m.clip_to_region());
                LRESULT(0)
            }
            WM_NCHITTEST => match with(|m| m.stage.hit_test(lp)) {
                Some(Some(r)) => r,
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            },
            WM_TIMER if wp.0 == TIMER_HIDE => {
                let _ = KillTimer(hwnd, TIMER_HIDE);
                if !with(|m| m.open).unwrap_or(false) {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    finish(None);
                }
                LRESULT(0)
            }
            WM_KEYUP => {
                with(|m| {
                    if m.opener == Some(wp.0 as u16) {
                        m.opener = None;
                    }
                });
                LRESULT(0)
            }
            WM_CHAR if with(|m| m.on_char(wp.0 as u32)).unwrap_or(false) => LRESULT(0),
            WM_KEYDOWN if with(|m| m.on_key(VIRTUAL_KEY(wp.0 as u16))).unwrap_or(false) => LRESULT(0),
            WM_KEYDOWN => {
                match VIRTUAL_KEY(wp.0 as u16) {
                    VK_ESCAPE => finish(None),
                    key @ (VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT) if with(|m| m.step_tile(key)).unwrap_or(false) => {}
                    VK_TAB if with(|m| m.rows.iter().any(|r| r.column.is_some())).unwrap_or(false) => {
                        let by = if GetKeyState(VK_SHIFT.0 as i32) < 0 { -1 } else { 1 };
                        with(|m| m.step(by));
                    }
                    VK_UP => {
                        with(|m| m.step(-1));
                    }
                    VK_DOWN => {
                        with(|m| m.step(1));
                    }
                    // A careful menu is only answered by a fresh Enter or Space, once it's fully
                    // open: not a key held down from before (repeating), and not the arrows.
                    VK_RIGHT | VK_LEFT if with(|m| m.deaf_until.is_some()).unwrap_or(false) => {}
                    VK_RETURN | VK_SPACE
                        if with(|m| m.deaf_until.is_some_and(|t| lp.0 & (1 << 30) != 0 || std::time::Instant::now() < t)).unwrap_or(false) => {}
                    // Enter or Space held down picks once, not again on the menu it leaves behind
                    // (say, after a text box saved and the mouse rests on Remove).
                    VK_RETURN | VK_SPACE if lp.0 & (1 << 30) != 0 => {}
                    VK_RETURN | VK_SPACE | VK_RIGHT | VK_LEFT => {
                        picked_row(
                            with(|m| {
                                let was = m.editing.is_some();
                                let p = m.hover.filter(|&r| m.visible(r, &m.placed(false).0)).and_then(|r| m.press(r));
                                // A text box opened from the keyboard: this key's character isn't typed.
                                if !was && m.editing.is_some() {
                                    m.opener = Some(wp.0 as u16);
                                }
                                p
                            })
                            .flatten(),
                        );
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                finish(None);
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_ACTIVATE as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn hook(on: bool) {
    unsafe {
        let old = HOOK.with(|h| h.get());
        if on && old == 0 {
            let module = GetModuleHandleW(None).unwrap_or_default();
            if let Ok(h) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), HINSTANCE(module.0), 0) {
                HOOK.with(|c| c.set(h.0 as isize));
            }
        } else if !on && old != 0 {
            let _ = UnhookWindowsHookEx(HHOOK(old as *mut _));
            HOOK.with(|c| c.set(0));
        }
    }
}

/// A press anywhere outside the menu dismisses it.
unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
            let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
            let mine = WIN.with(|w| w.try_borrow().ok().and_then(|w| w.as_ref().map(|m| (m.win, m.region))));
            if let Some((win, region)) = mine {
                let mut r = RECT { left: win.0, top: win.1, right: win.0 + win.2, bottom: win.1 + win.3 };
                // Only the panel is the menu: the rest of its window is see-through.
                if region.1 >= 0 {
                    (r.top, r.bottom) = (r.top + region.1, r.top + region.2);
                }
                let inside = pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom;
                let showing = WIN.with(|w| w.try_borrow().map(|w| w.as_ref().is_some_and(|m| m.open)).unwrap_or(true));
                if !inside && showing {
                    if let Ok(mut g) = LAST_OUTSIDE.lock() {
                        *g = Some((pt.x, pt.y, std::time::Instant::now()));
                    }
                    SetTimer(None, 0, 1, Some(dismiss_soon));
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

unsafe extern "system" fn dismiss_soon(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    finish(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropdown_flips_above_its_trigger_when_the_lower_space_is_too_short() {
        let anchor = RECT { top: 868, bottom: 900, ..RECT::default() };
        let (y, h, below) = dropdown_vertical(anchor, 8, 1032, 4, 316).unwrap();
        assert!(!below);
        assert_eq!((y + h, h), (864, 316));
    }

    #[test]
    fn oversized_dropdown_scrolls_on_the_side_with_more_room() {
        let anchor = RECT { top: 60, bottom: 92, ..RECT::default() };
        let (y, h, below) = dropdown_vertical(anchor, 8, 230, 4, 316).unwrap();
        assert!(below);
        assert_eq!((y, h), (96, 134));
    }

    #[test]
    #[ignore = "requires a Windows desktop compositor"]
    fn hidden_dropdown_leaves_its_anchor_clickable() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let engine = Engine::new().unwrap();
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        assert!(unsafe { GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool());
        let anchor = RECT {
            left: mi.rcWork.left + 100,
            top: mi.rcWork.bottom - 122,
            right: mi.rcWork.left + 340,
            bottom: mi.rcWork.bottom - 90,
        };
        let mut menu = create(&engine).unwrap();
        menu.place = Place::Dropdown { anchor, min_w: 240.0 };
        menu.entries = (1..=9).map(|id| Entry::tick(id, "Option", false)).collect();
        let layout = menu.layout();
        let actual = RECT { left: menu.win.0, top: menu.win.1, right: menu.win.0 + menu.win.2, bottom: menu.win.1 + menu.win.3 };
        let _ = unsafe { DestroyWindow(menu.hwnd) };
        assert!(layout);
        assert!(actual.bottom <= anchor.top);
        assert!(actual.top >= mi.rcWork.top);
    }

    #[test]
    fn a_half_open_group_makes_half_its_room_and_the_rows_after_follow() {
        // A group (row 0) with two items, then one more row.
        let rows = [
            Row { at: (0, None), top: PAD, h: ROW_H, column: None },
            Row { at: (0, Some(0)), top: PAD + ROW_H, h: ROW_H, column: None },
            Row { at: (0, Some(1)), top: PAD + ROW_H * 2.0, h: ROW_H, column: None },
            Row { at: (1, None), top: PAD + ROW_H * 3.0, h: ROW_H, column: None },
        ];
        let (open, h_open) = place_rows(&rows, |_| 1.0, |_, r| r);
        assert_eq!(h_open, PAD * 2.0 + ROW_H * 4.0);
        assert_eq!(open[3].top, rows[3].top);
        let (half, h_half) = place_rows(&rows, |_| 0.5, |_, r| r);
        assert_eq!(h_half, PAD * 2.0 + ROW_H * 3.0);
        assert_eq!(half[3].top, PAD + ROW_H * 2.0);
        // The items slide out from under the group, cut to the room made so far.
        assert_eq!(half[1].clip, (PAD + ROW_H, PAD + ROW_H * 2.0));
        assert_eq!(half[2].top + ROW_H, PAD + ROW_H * 2.0);
        let (_, h_shut) = place_rows(&rows, |_| 0.0, |_, r| r);
        assert_eq!(h_shut, PAD * 2.0 + ROW_H * 2.0);
    }

    #[test]
    fn folder_drag_stays_active_after_crossing_the_scaled_threshold_and_only_drops_on_the_dock() {
        let start = POINT { x: -50, y: 80 };
        let mut drag = TileDrag {
            id: 1, start, active: false, ghost: None,
            drop_area: RECT { left: -100, top: 130, right: 0, bottom: 180 },
        };
        assert!(!drag.moved(POINT { x: -42, y: 80 }, 1.5));
        assert!(drag.moved(POINT { x: -41, y: 80 }, 1.5));
        drag.active = true;
        assert!(drag.moved(start, 1.5));
        assert!(!drag.accepts_drop(start));
        assert!(drag.accepts_drop(POINT { x: -99, y: 135 }));
        assert!(!drag.accepts_drop(POINT { x: 0, y: 135 }));
    }

    #[test]
    fn folder_tiles_share_horizontal_rows_without_overlapping_actions() {
        let tile = |n| Row {
            at: (n + 1, None),
            top: PAD + HEAD_H + (n / TILE_COLS) as f32 * TILE_H,
            h: TILE_H,
            column: Some(n % TILE_COLS),
        };
        let header = Row { at: (0, None), top: PAD, h: HEAD_H, column: None };
        let action = Row { at: (5, None), top: PAD + HEAD_H + 2.0 * TILE_H, h: ROW_H, column: None };
        let rows = [header, tile(0), tile(1), tile(2), tile(3), action];
        let (placed, h) = place_rows(&rows, |_| 0.0, |_, _| 1.0);
        assert_eq!(placed[1].top, placed[2].top);
        assert_eq!(placed[2].top, placed[3].top);
        assert_eq!(placed[4].top, placed[1].top + TILE_H);
        assert_eq!(placed[5].top, action.top);
        assert_eq!(h, PAD * 2.0 + HEAD_H + 2.0 * TILE_H + ROW_H);
        assert!(rows[1].bounds(290.0).1 < rows[2].bounds(290.0).0);
    }

    #[test]
    #[ignore = "requires a Windows desktop compositor"]
    fn folder_grid_hit_testing_and_keyboard_select_the_same_tile() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let engine = Engine::new().unwrap();
        let mut monitor = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        assert!(unsafe { GetMonitorInfoW(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTONEAREST), &mut monitor) }.as_bool());
        let mut menu = create(&engine).unwrap();
        menu.place = Place::Above { centre_x: monitor.rcWork.left + 350, bottom: monitor.rcWork.bottom - 50 };
        let appearance = IconAppearance::from_config(&crate::config::Config::default());
        let explorer = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("explorer.exe");
        menu.entries = (0..5).map(|id| Entry::Tile {
            id, drag_id: id + 10, name: format!("App {id}"), path: explorer.to_string_lossy().into_owned(), appearance, drop_area: RECT::default(),
        }).collect();
        menu.entries.push(Entry::Meter { title: "5-hour window · 34% used".into(), detail: "Resets in 2h".into(), fraction: 0.34 });
        let layout = menu.layout();
        assert!(layout);
        menu.paint().unwrap();
        let bitmap = menu.folder_icons.borrow().bitmaps[&0].clone().expect("cached rendered icon");
        menu.paint().unwrap();
        assert_eq!(menu.folder_icons.borrow().bitmaps[&0].as_ref(), Some(&bitmap));
        let row = menu.rows[4];
        let (left, right) = row.bounds(menu.w);
        let point = ((left + right) * menu.s / 2.0, (row.top + row.h / 2.0 + menu.panel_top()) * menu.s);
        assert_eq!(menu.hit(point.0, point.1), Some(4));
        menu.hover = Some(0);
        assert!(menu.step_tile(VK_RIGHT));
        assert!(menu.step_tile(VK_DOWN));
        assert_eq!(menu.hover, Some(4));
        assert_eq!(menu.press(4), Some((4, false)));
        let _ = unsafe { DestroyWindow(menu.hwnd) };
    }

    #[test]
    fn dismissal_press_is_consumed_only_once() {
        let r = RECT { left: 0, top: 0, right: 100, bottom: 100 };
        *LAST_OUTSIDE.lock().unwrap() = Some((50, 50, std::time::Instant::now()));
        assert!(just_closed_by_press_in(r));
        assert!(!just_closed_by_press_in(r));
    }

    #[test]
    fn viewport_scrolls_to_reveal_a_row_below_the_fold() {
        let last = Row { at: (0, None), top: 533.0, h: ROW_H, column: None };
        let viewport = 510.0;
        let content = 751.0;
        let offset = scroll_to_row(0.0, &last, viewport, content);
        assert!(last.top + last.h <= offset + viewport - PAD);
        assert_eq!(scroll_to_row(offset, &last, viewport, content), offset);
        let first = Row { at: (0, None), top: PAD, h: ROW_H, column: None };
        assert_eq!(scroll_to_row(offset, &first, viewport, content), 0.0);
    }
}

/// Puts any menu still on screen (fading out) back above other pop-ups: a panel brought to
/// the front as its menu closes would otherwise cover the menu's last frames.
pub fn raise_all() {
    unsafe {
        let mut after = HWND::default();
        while let Ok(h) = FindWindowExW(None, after, w!("HarborDockMenu"), PCWSTR::null()) {
            if h.is_invalid() {
                break;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(h).as_bool() {
                let _ = SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            after = h;
        }
    }
}
