//! Window previews: hover an open app on the dock and a card pops up above it with a live
//! picture of each of its windows. Click a picture to switch to that window, or its × to close it.
//!
//! The pictures are DWM thumbnails: Windows itself draws the live window image into our popup
//! (the same thing the taskbar does), so it costs us nothing per frame.

use crate::gfx::{CardTile, Gfx, v2, v3};
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

struct Tile {
    hwnd: HWND,
    title: String,
    /// The whole tile (title row + picture), in popup pixels: [left, top, right, bottom].
    rect: [f32; 4],
    /// The × button.
    close: [f32; 4],
    thumb: Option<isize>,
}

pub struct Preview {
    pub hwnd: HWND,
    gfx: Gfx,
    card: SpriteVisual,
    surface: CompositionDrawingSurface,
    icons: ContainerVisual,
    tiles: Vec<Tile>,
    scale: f32,
    size: (f32, f32),
    /// Which dock item the popup belongs to (None = hidden).
    pub key: Option<String>,
    /// The windows it shows, to notice when they change.
    pub windows: Vec<HWND>,
    hover: Option<usize>,
    hover_close: bool,
    tracking: bool,
}

impl Preview {
    pub fn new(dock_gfx: &Gfx) -> Option<Preview> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                w!("HarborDockPreview"),
                w!("Harbor Dock preview"),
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
            let no_round = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &no_round as *const _ as *const _, 4);
            let gfx = Gfx::new(&dock_gfx.engine(), hwnd).ok()?;
            let c = &gfx.compositor;
            let surface = gfx.new_surface(10.0, 10.0).ok()?;
            let card = c.CreateSpriteVisual().ok()?;
            let brush = c.CreateSurfaceBrushWithSurface(&surface).ok()?;
            let _ = card.SetBrush(&brush);
            let icons = c.CreateContainerVisual().ok()?;
            let kids = gfx.root.Children().ok()?;
            kids.InsertAtTop(&card).ok()?;
            kids.InsertAtTop(&icons).ok()?;
            Some(Preview {
                hwnd,
                gfx,
                card,
                surface,
                icons,
                tiles: Vec::new(),
                scale: 1.0,
                size: (0.0, 0.0),
                key: None,
                windows: Vec::new(),
                hover: None,
                hover_close: false,
                tracking: false,
            })
        }
    }

    pub fn visible(&self) -> bool {
        self.key.is_some()
    }

    /// Shows the popup for one app's windows, centred above `anchor_x` with its bottom at
    /// `bottom` (screen pixels), kept inside `screen`. `icon` is used for minimized windows,
    /// which have no live picture.
    pub fn show(&mut self, key: &str, windows: &[HWND], icon: Option<CompositionBrush>, anchor_x: f32, bottom: f32, screen: RECT, scale: f32) {
        self.clear_thumbs();
        let s = scale;
        self.scale = s;
        let n = windows.len().max(1) as f32;
        // Sizes at 100% scaling; shrunk if the card wouldn't fit across the screen.
        let (pad, gap, title_h, inner) = (8.0 * s, 6.0 * s, 26.0 * s, 8.0 * s);
        let mut box_w = 210.0 * s;
        let room = (screen.right - screen.left) as f32 - 24.0 * s;
        let needed = |bw: f32| n * (bw + inner * 2.0) + (n - 1.0) * gap + pad * 2.0;
        if needed(box_w) > room {
            box_w = ((room - pad * 2.0 - (n - 1.0) * gap) / n - inner * 2.0).max(60.0 * s);
        }
        let box_h = (box_w * 0.62).round();
        let tile_w = box_w + inner * 2.0;
        let tile_h = title_h + box_h + inner;
        let w = needed(box_w).min(room.max(tile_w + pad * 2.0)).ceil();
        let h = (tile_h + pad * 2.0).ceil();

        let _ = self.icons.Children().map(|k| k.RemoveAll());
        let c = self.gfx.compositor.clone();
        for (i, &hwnd) in windows.iter().enumerate() {
            let left = pad + i as f32 * (tile_w + gap);
            let rect = [left, pad, left + tile_w, pad + tile_h];
            let cs = 18.0 * s;
            let close = [rect[2] - inner - cs, pad + (title_h - cs) / 2.0, rect[2] - inner, pad + (title_h + cs) / 2.0];
            let picture = [left + inner, pad + title_h, left + inner + box_w, pad + title_h + box_h];
            let minimized = unsafe { IsIconic(hwnd).as_bool() };
            let mut thumb = None;
            if !minimized {
                if let Ok(id) = unsafe { DwmRegisterThumbnail(self.hwnd, hwnd) } {
                    let src = unsafe { DwmQueryThumbnailSourceSize(id) }.unwrap_or(SIZE { cx: 16, cy: 10 });
                    let (sw, sh) = (src.cx.max(1) as f32, src.cy.max(1) as f32);
                    let k = (box_w / sw).min(box_h / sh).min(1.0);
                    let (dw, dh) = (sw * k, sh * k);
                    let x = picture[0] + (box_w - dw) / 2.0;
                    let y = picture[1] + (box_h - dh) / 2.0;
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                        rcDestination: RECT { left: x.round() as i32, top: y.round() as i32, right: (x + dw).round() as i32, bottom: (y + dh).round() as i32 },
                        opacity: 255,
                        fVisible: TRUE,
                        fSourceClientAreaOnly: FALSE,
                        ..Default::default()
                    };
                    let _ = unsafe { DwmUpdateThumbnailProperties(id, &props) };
                    thumb = Some(id);
                }
            }
            if thumb.is_none() {
                // Minimized: show the app's icon instead of a picture.
                if let (Some(brush), Ok(sprite)) = (icon.as_ref(), c.CreateSpriteVisual()) {
                    let sz = (box_h * 0.5).min(64.0 * s);
                    let _ = sprite.SetBrush(brush);
                    let _ = sprite.SetSize(v2(sz, sz));
                    let _ = sprite.SetOffset(v3(picture[0] + (box_w - sz) / 2.0, picture[1] + (box_h - sz) / 2.0, 0.0));
                    let _ = sprite.SetOpacity(0.85);
                    let _ = self.icons.Children().map(|k| k.InsertAtTop(&sprite));
                }
            }
            self.tiles.push(Tile { hwnd, title: window_title(hwnd), rect, close, thumb });
        }

        self.size = (w, h);
        self.hover = None;
        self.hover_close = false;
        self.key = Some(key.to_string());
        self.windows = windows.to_vec();
        let _ = self.card.SetSize(v2(w, h));
        self.redraw();
        let x = (anchor_x - w / 2.0).clamp(screen.left as f32 + 8.0 * s, (screen.right as f32 - w - 8.0 * s).max(screen.left as f32));
        let y = bottom - h;
        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, x.round() as i32, y.round() as i32, w as i32, h as i32, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }

    pub fn hide(&mut self) {
        if self.key.take().is_none() {
            return;
        }
        self.clear_thumbs();
        self.windows.clear();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn clear_thumbs(&mut self) {
        for t in self.tiles.drain(..) {
            if let Some(id) = t.thumb {
                let _ = unsafe { DwmUnregisterThumbnail(id) };
            }
        }
    }

    fn redraw(&self) {
        let tiles: Vec<CardTile> = self.tiles.iter().map(|t| CardTile { rect: t.rect, close: t.close, title: t.title.clone() }).collect();
        let _ = self.gfx.draw_preview_card(&self.surface, self.size.0, self.size.1, self.scale, &tiles, self.hover, self.hover_close);
    }

    /// Mouse moved inside the popup (popup pixels).
    pub fn on_mouse_move(&mut self, x: f32, y: f32) {
        if !self.tracking {
            self.tracking = true;
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        let inside = |r: &[f32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        let hover = self.tiles.iter().position(|t| inside(&t.rect));
        let close = hover.is_some_and(|i| inside(&self.tiles[i].close));
        if hover != self.hover || close != self.hover_close {
            self.hover = hover;
            self.hover_close = close;
            self.redraw();
        }
    }

    pub fn on_mouse_leave(&mut self) {
        self.tracking = false;
        if self.hover.is_some() {
            self.hover = None;
            self.hover_close = false;
            self.redraw();
        }
    }

    /// What a click at (x, y) means.
    pub fn click(&self, x: f32, y: f32) -> PreviewClick {
        let inside = |r: &[f32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        match self.tiles.iter().find(|t| inside(&t.rect)) {
            Some(t) if inside(&t.close) => PreviewClick::Close(t.hwnd),
            Some(t) => PreviewClick::Open(t.hwnd),
            None => PreviewClick::Nothing,
        }
    }

    /// Is the mouse pointer over the popup right now?
    pub fn under_mouse(&self) -> bool {
        if !self.visible() {
            return false;
        }
        unsafe {
            let mut p = POINT::default();
            let mut r = RECT::default();
            GetCursorPos(&mut p).is_ok() && GetWindowRect(self.hwnd, &mut r).is_ok() && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.clear_thumbs();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

pub enum PreviewClick {
    Open(HWND),
    Close(HWND),
    Nothing,
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}
