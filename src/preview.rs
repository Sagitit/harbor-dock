//! Window previews: hover an open app on the dock and a card pops up above it with a live
//! picture of each of its windows. Click a picture to switch to that window, or its × to close it.
//!
//! Look and motion follow WinUI 3 flyouts: an acrylic (frosted, blurred) panel with a hairline
//! border and 8 px corners that scales up and fades in. Moving to another app makes the panel
//! glide and resize to its new spot while the contents cross-fade.
//!
//! The pictures are DWM thumbnails: Windows itself draws the live window image into our popup
//! (the same thing the taskbar does). They can't ride on our animations, so they fade in once
//! the panel has settled.

use crate::gfx::{CardTile, Gfx, ms, v2, v3};
use std::time::Instant;
use windows::UI::Composition::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Popup timers.
const TIMER_FADE: usize = 1;
const TIMER_HIDE: usize = 2;
const TIMER_REGION: usize = 3;
/// Shown see-through a frame ago: it starts growing (see `Stage::start` in morph.rs for why).
const TIMER_POP: usize = 4;

/// Motion (ms), close to WinUI's: flyouts open in ~250 ms with a strong ease-out.
fn open_ms() -> u32 {
    crate::motion::ms(pop_spring().1.round() as u32, crate::motion::Kind::Preview)
}
fn close_ms() -> u32 {
    crate::motion::ms(170, crate::motion::Kind::Preview)
}

/// The spring a preview opens on (worked out once): a little give, then still.
fn pop_spring() -> &'static (Vec<(f32, f32)>, f32) {
    static S: std::sync::OnceLock<(Vec<(f32, f32)>, f32)> = std::sync::OnceLock::new();
    S.get_or_init(|| crate::morph::spring(0.78, 340.0))
}
fn glide_ms() -> u32 {
    crate::motion::ms(260, crate::motion::Kind::Preview)
}
fn fade_ms() -> u32 {
    crate::motion::ms(140, crate::motion::Kind::Preview)
}

struct Tile {
    hwnd: HWND,
    title: String,
    /// The whole tile (title row + picture), in panel pixels: [left, top, right, bottom].
    rect: [f32; 4],
    /// The × button.
    close: [f32; 4],
    /// Where the live picture goes, in panel pixels.
    picture: [f32; 4],
    thumb: Option<isize>,
}

/// One set of contents (titles, highlight, icons). Two of them take turns so that switching
/// apps can cross-fade.
struct Layer {
    root: ContainerVisual,
    text: SpriteVisual,
    surface: CompositionDrawingSurface,
}

pub struct Preview {
    pub hwnd: HWND,
    gfx: Gfx,
    panel: ContainerVisual,
    layers: [Layer; 2],
    current: usize,
    tiles: Vec<Tile>,
    scale: f32,
    /// Panel position (x within the popup) and size.
    panel_x: f32,
    panel_size: (f32, f32),
    /// The popup window spans the display's width; only the panel takes the mouse.
    win_x: i32,
    win_w: i32,
    /// Which dock item the popup belongs to (None = hidden or closing).
    pub key: Option<String>,
    /// The windows it shows, to notice when they change.
    pub windows: Vec<HWND>,
    hover: Option<usize>,
    hover_close: bool,
    tracking: bool,
    /// Pictures fade in from this moment (after a delay while the panel moves).
    fade_from: Option<Instant>,
    fade_delay_ms: u32,
    ease: CubicBezierEasingFunction,
    glide: ImplicitAnimationCollection,
    /// Still growing until then: clicks wait (what's drawn isn't where it will be).
    growing_until: Option<Instant>,
    /// Still shrinking away until then: opened again before, it turns round from there.
    closing_until: Option<Instant>,
}

impl Preview {
    pub fn new(dock_gfx: &Gfx) -> Option<Preview> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                w!("HarborDockPreview"),
                w!("Not Another Dock preview"),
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
            let gfx = Gfx::new(&dock_gfx.engine(), hwnd).ok()?;
            let c = gfx.compositor.clone();
            let build = || -> Result<(ContainerVisual, [Layer; 2], CubicBezierEasingFunction, ImplicitAnimationCollection)> {
                // WinUI's "decelerate" curve: quick start, long soft landing.
                let ease = c.CreateCubicBezierEasingFunction(v2(0.1, 0.9), v2(0.2, 1.0))?;
                let glide = c.CreateImplicitAnimationCollection()?;
                let fin = HSTRING::from("this.FinalValue");
                let off = c.CreateVector3KeyFrameAnimation()?;
                off.InsertExpressionKeyFrameWithEasingFunction(1.0, &fin, &ease)?;
                off.SetDuration(ms(glide_ms()))?;
                off.SetTarget(&HSTRING::from("Offset"))?;
                glide.Insert(&HSTRING::from("Offset"), &off)?;
                let size = c.CreateVector2KeyFrameAnimation()?;
                size.InsertExpressionKeyFrameWithEasingFunction(1.0, &fin, &ease)?;
                size.SetDuration(ms(glide_ms()))?;
                size.SetTarget(&HSTRING::from("Size"))?;
                glide.Insert(&HSTRING::from("Size"), &size)?;

                // The panel: acrylic = blurred backdrop + tint, rounded, with a hairline border.
                let panel = c.CreateContainerVisual()?;
                panel.SetOpacity(0.0)?;
                let r = 8.0 * dock_gfx_scale();
                if let Ok(backdrop) = c.CreateHostBackdropBrush() {
                    let blur = c.CreateSpriteVisual()?;
                    blur.SetBrush(&backdrop)?;
                    blur.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
                    panel.Children()?.InsertAtTop(&blur)?;
                }
                // Dark acrylic tint, like WinUI's flyout background in dark mode.
                let tint = c.CreateSpriteVisual()?;
                tint.SetBrush(&c.CreateColorBrushWithColor(crate::gfx::panel_tint(true))?)?;
                tint.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
                panel.Children()?.InsertAtTop(&tint)?;
                let mut layers = Vec::new();
                for _ in 0..2 {
                    let root = c.CreateContainerVisual()?;
                    root.SetRelativeSizeAdjustment(v2(1.0, 1.0))?;
                    root.SetOpacity(0.0)?;
                    let surface = gfx.new_surface(10.0, 10.0)?;
                    let text = c.CreateSpriteVisual()?;
                    text.SetBrush(&c.CreateSurfaceBrushWithSurface(&surface)?)?;
                    root.Children()?.InsertAtTop(&text)?;
                    panel.Children()?.InsertAtTop(&root)?;
                    layers.push(Layer { root, text, surface });
                }
                // Smooth rounded corners and a hairline border on top of everything.
                crate::gfx::Rounded::new(&panel).fit(&gfx, &panel, r, 1.0, windows::UI::Color { A: 0x2A, R: 255, G: 255, B: 255 })?;
                gfx.root.Children()?.InsertAtTop(&panel)?;
                let mut it = layers.into_iter();
                Ok((panel, [it.next().unwrap(), it.next().unwrap()], ease, glide))
            };
            let (panel, layers, ease, glide) = build().ok()?;
            Some(Preview {
                hwnd,
                gfx,
                panel,
                layers,
                current: 0,
                tiles: Vec::new(),
                scale: 1.0,
                panel_x: 0.0,
                panel_size: (0.0, 0.0),
                win_x: 0,
                win_w: 0,
                key: None,
                windows: Vec::new(),
                hover: None,
                hover_close: false,
                tracking: false,
                fade_from: None,
                fade_delay_ms: 0,
                ease,
                glide,
                growing_until: None,
                closing_until: None,
            })
        }
    }

    pub fn visible(&self) -> bool {
        self.key.is_some()
    }

    /// Shows the popup for one app's windows, centred above `anchor_x` with its bottom at
    /// `bottom` (screen pixels), kept inside `screen`. If it's already open for another app,
    /// it glides over. `icon` stands in for minimized windows, which have no live picture.
    pub fn show(&mut self, key: &str, windows: &[HWND], icon: Option<CompositionBrush>, anchor_x: f32, bottom: f32, screen: RECT, scale: f32) {
        let was_open = self.visible();
        self.clear_thumbs();
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_HIDE);
        }
        let s = scale;
        self.scale = s;
        let n = windows.len().max(1) as f32;
        // Sizes at 100% scaling. Every picture is the same height and as wide as its window's
        // shape needs (a tall window gets a narrow tile, a wide one a wide tile); all of it
        // shrinks together if the panel wouldn't fit across the screen.
        let (pad, gap, title_h, inner) = (8.0 * s, 4.0 * s, 32.0 * s, 8.0 * s);
        let aspects: Vec<f32> = windows
            .iter()
            .map(|&hwnd| {
                let snapshot_size = if unsafe { IsIconic(hwnd).as_bool() } { crate::snapshot::preview_dimensions(hwnd) } else { None };
                let (w, h) = match snapshot_size {
                    Some((w, h)) => (w as f32, h as f32),
                    None => {
                        let mut r = RECT::default();
                        let live = !unsafe { IsIconic(hwnd).as_bool() } && unsafe { GetWindowRect(hwnd, &mut r) }.is_ok();
                        if live { ((r.right - r.left) as f32, (r.bottom - r.top) as f32) } else { (16.0, 10.0) }
                    }
                };
                // Very tall or very wide windows stay readable.
                (w / h.max(1.0)).clamp(0.5, 2.4)
            })
            .collect();
        let room = (screen.right - screen.left) as f32 - 24.0 * s;
        // Narrowest a tile gets, so its title and × button fit.
        let min_box = 120.0 * s;
        // Pictures are taller for tall windows, so a narrow window still fills its tile's width
        // instead of sitting small in the middle of it.
        let narrowest = aspects.iter().copied().fold(f32::MAX, f32::min);
        let mut box_h = (150.0 * s).max((min_box / narrowest).min(260.0 * s));
        let widths = |bh: f32| -> Vec<f32> { aspects.iter().map(|a| (bh * a).max(min_box)).collect() };
        let needed = |ws: &[f32]| ws.iter().map(|bw| bw + inner * 2.0).sum::<f32>() + (n - 1.0) * gap + pad * 2.0;
        let mut box_ws = widths(box_h);
        let full = needed(&box_ws);
        if full > room {
            box_h = (box_h * room / full).max(60.0 * s);
            box_ws = widths(box_h).into_iter().map(|bw| bw * (room / full).max(0.4)).collect();
        }
        let box_ws: Vec<f32> = box_ws.into_iter().map(|bw| bw.round()).collect();
        let box_h = box_h.round();
        let tile_h = title_h + box_h + inner;
        let w = needed(&box_ws).min(room.max(box_ws.first().copied().unwrap_or(min_box) + inner * 2.0 + pad * 2.0)).ceil();
        let h = (tile_h + pad * 2.0).ceil();

        // The popup spans the display's width so the panel can glide along it.
        let (win_x, win_w) = (screen.left, screen.right - screen.left);
        let win_y = (bottom - h).round() as i32;
        let x = crate::gfx::fit(anchor_x - w / 2.0, screen.left as f32 + 8.0 * s, screen.right as f32 - w - 8.0 * s) - win_x as f32;
        let x = x.round();

        let c = self.gfx.compositor.clone();
        let old = self.current;
        let new = if was_open { 1 - old } else { old };
        let layer = &self.layers[new];
        let _ = layer.root.Children().map(|k| {
            let _ = k.RemoveAll();
            let _ = k.InsertAtTop(&layer.text);
        });
        let _ = layer.text.SetSize(v2(w, h));
        let mut left = pad;
        for (i, &hwnd) in windows.iter().enumerate() {
            let box_w = box_ws[i];
            let tile_w = box_w + inner * 2.0;
            let rect = [left, pad, left + tile_w, pad + tile_h];
            let cs = 28.0 * s;
            // The × sits centred in the title band (above the picture), like the title.
            let close = [rect[2] - 4.0 * s - cs, pad + (title_h - cs) / 2.0, rect[2] - 4.0 * s, pad + (title_h + cs) / 2.0];
            let picture = [left + inner, pad + title_h, left + inner + box_w, pad + title_h + box_h];
            let snap = if unsafe { IsIconic(hwnd).as_bool() } { crate::snapshot::get_preview(hwnd) } else { None };
            if let Some(snap) = snap {
                // Minimized: Windows has no live picture, so show how it looked last.
                if let (Ok(surface), Ok(sprite)) = (self.gfx.image_surface(&snap.pixels, snap.w, snap.h), c.CreateSpriteVisual()) {
                    let (sw, sh) = (snap.w as f32, snap.h as f32);
                    let k = (box_w / sw).min(box_h / sh);
                    let (dw, dh) = ((sw * k).round(), (sh * k).round());
                    if let Ok(brush) = c.CreateSurfaceBrushWithSurface(&surface) {
                        let _ = brush.SetStretch(CompositionStretch::Fill);
                        let _ = sprite.SetBrush(&brush);
                    }
                    let _ = sprite.SetSize(v2(dw, dh));
                    let _ = sprite.SetOffset(v3((picture[0] + (box_w - dw) / 2.0).round(), (picture[1] + (box_h - dh) / 2.0).round(), 0.0));
                    let _ = layer.root.Children().map(|k| k.InsertAtTop(&sprite));
                }
            } else if unsafe { IsIconic(hwnd).as_bool() } {
                // Minimized and never seen: show the app's icon instead of a picture.
                if let (Some(brush), Ok(sprite)) = (icon.as_ref(), c.CreateSpriteVisual()) {
                    let sz = (box_h * 0.45).min(64.0 * s);
                    let _ = sprite.SetBrush(brush);
                    let _ = sprite.SetSize(v2(sz, sz));
                    let _ = sprite.SetOffset(v3(picture[0] + (box_w - sz) / 2.0, picture[1] + (box_h - sz) / 2.0, 0.0));
                    let _ = layer.root.Children().map(|k| k.InsertAtTop(&sprite));
                }
            }
            self.tiles.push(Tile { hwnd, title: window_title(hwnd), rect, close, picture, thumb: None });
            left += tile_w + gap;
        }

        self.hover = None;
        self.hover_close = false;
        self.key = Some(key.to_string());
        self.windows = windows.to_vec();
        let old_x = self.panel_x;
        let old_w = self.panel_size.0;
        self.panel_x = x;
        self.panel_size = (w, h);
        self.current = new;
        self.redraw();

        unsafe {
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, win_x, win_y, win_w, h as i32, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            crate::liquid::refresh();
        }
        self.win_x = win_x;
        self.win_w = win_w;

        if was_open {
            // Glide from the old spot to the new one; the contents cross-fade. (At today's
            // speed: it may have been changed in Settings since the glide was made.)
            for key in ["Offset", "Size"] {
                if let Ok(a) = self.glide.Lookup(&HSTRING::from(key)).and_then(|a| a.cast::<KeyFrameAnimation>()) {
                    let _ = a.SetDuration(ms(glide_ms()));
                }
            }
            let _ = self.panel.SetImplicitAnimations(&self.glide);
            let _ = self.panel.SetOffset(v3(x, 0.0, 0.0));
            let _ = self.panel.SetSize(v2(w, h));
            self.fade(&self.layers[old].root.clone(), 1.0, 0.0, fade_ms() / 2, 0);
            self.fade(&self.layers[new].root.clone(), 0.0, 1.0, fade_ms(), glide_ms() / 3);
            // Mouse area: both spots while moving, then just the new one.
            let l = old_x.min(x);
            let r = (old_x + old_w).max(x + w);
            self.set_region(l, r);
            unsafe {
                SetTimer(self.hwnd, TIMER_REGION, glide_ms() + 20, None);
            }
            self.start_pictures(glide_ms() * 2 / 3);
        } else {
            // Open: appear in place, growing from just below the icon and fading in.
            let _ = self.panel.SetImplicitAnimations(None::<&ImplicitAnimationCollection>);
            let _ = self.panel.SetOffset(v3(x, 0.0, 0.0));
            let _ = self.panel.SetSize(v2(w, h));
            let _ = self.panel.SetCenterPoint(v3(w / 2.0, h, 0.0));
            let _ = self.layers[1 - new].root.SetOpacity(0.0);
            let _ = self.layers[new].root.SetOpacity(1.0);
            // (Still going away: it turns round from where it is. Reduce motion: no growing.)
            let closing = self.closing_until.is_some_and(|t| Instant::now() < t);
            if !closing {
                let k = if crate::motion::reduced() { 1.0 } else { 0.35 };
                let _ = self.panel.SetScale(v3(k, k, 1.0));
                let _ = self.panel.SetOpacity(0.0);
            }
            self.closing_until = None;
            self.growing_until = Some(Instant::now() + std::time::Duration::from_millis(25 + open_ms() as u64 * 3 / 5));
            if closing {
                self.pop(true);
            } else {
                // From nothing: a frame see-through first, or after a quiet spell it would just appear.
                unsafe {
                    SetTimer(self.hwnd, TIMER_POP, 25, None);
                }
            }
            // (A little wider while it springs: it gives a touch past its size.)
            let give = (w * 0.03).ceil();
            self.set_region(x - give, x + w + give);
            unsafe {
                SetTimer(self.hwnd, TIMER_REGION, open_ms() + 20, None);
            }
            // The live pictures once it has nearly finished growing (they don't shrink with it).
            self.start_pictures(open_ms() * 3 / 5);
        }
    }

    /// Closes the popup with a quick fade.
    pub fn hide(&mut self) {
        if self.key.take().is_none() {
            return;
        }
        self.clear_thumbs();
        self.windows.clear();
        self.hover = None;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_POP);
        }
        self.growing_until = None;
        self.closing_until = Some(Instant::now() + std::time::Duration::from_millis(close_ms() as u64));
        self.pop(false);
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_REGION);
            SetTimer(self.hwnd, TIMER_HIDE, close_ms() + 10, None);
        }
    }

    /// Popup timers (sent to the popup window).
    pub fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_FADE => self.step_pictures(),
            TIMER_POP => {
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER_POP);
                }
                if self.key.is_some() {
                    // Clicks wait until it has grown most of the way, counted from now it starts.
                    self.growing_until = Some(Instant::now() + std::time::Duration::from_millis(open_ms() as u64 * 3 / 5));
                    self.pop(true);
                }
            }
            TIMER_HIDE => unsafe {
                let _ = KillTimer(self.hwnd, TIMER_HIDE);
                if self.key.is_none() {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                    // Let go of the minimized windows' pictures until it opens again.
                    self.clear_layer(0);
                    self.clear_layer(1);
                }
            },
            TIMER_REGION => {
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER_REGION);
                }
                if self.visible() {
                    self.set_region(self.panel_x, self.panel_x + self.panel_size.0);
                    // The layer that faded out is done: let go of its pictures.
                    self.clear_layer(1 - self.current);
                }
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ live pictures

    /// Registers the live pictures (invisible) and fades them in after `delay_ms`.
    fn start_pictures(&mut self, delay_ms: u32) {
        for t in &mut self.tiles {
            if unsafe { IsIconic(t.hwnd).as_bool() } {
                continue;
            }
            if let Ok(id) = unsafe { DwmRegisterThumbnail(self.hwnd, t.hwnd) } {
                t.thumb = Some(id);
            }
        }
        self.fade_from = Some(Instant::now());
        self.fade_delay_ms = delay_ms;
        self.place_pictures(0);
        unsafe {
            SetTimer(self.hwnd, TIMER_FADE, 15, None);
        }
    }

    fn step_pictures(&mut self) {
        let Some(t0) = self.fade_from else {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_FADE);
            }
            return;
        };
        let t = t0.elapsed().as_millis() as f32 - self.fade_delay_ms as f32;
        let k = (t / fade_ms() as f32).clamp(0.0, 1.0);
        // Ease out.
        let k = 1.0 - (1.0 - k).powi(3);
        self.place_pictures((k * 255.0).round() as u8);
        if k >= 1.0 {
            self.fade_from = None;
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_FADE);
            }
        }
    }

    fn place_pictures(&self, opacity: u8) {
        let (px, s) = (self.panel_x, self.scale);
        for t in &self.tiles {
            let Some(id) = t.thumb else { continue };
            let [l, top, r, b] = t.picture;
            let (bw, bh) = (r - l, b - top);
            let src = unsafe { DwmQueryThumbnailSourceSize(id) }.unwrap_or(SIZE { cx: 16, cy: 10 });
            // Just the window as you see it: without the invisible resize borders around it.
            let visible = visible_part(t.hwnd, src);
            let (sw, sh) = ((visible.right - visible.left).max(1) as f32, (visible.bottom - visible.top).max(1) as f32);
            let k = (bw / sw).min(bh / sh).min(1.0);
            let (dw, dh) = (sw * k, sh * k);
            let x = px + l + (bw - dw) / 2.0;
            // Slide up a few pixels as it fades in.
            let rise = (1.0 - opacity as f32 / 255.0) * 6.0 * s;
            let y = top + (bh - dh) / 2.0 + rise;
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE| DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: RECT { left: x.round() as i32, top: y.round() as i32, right: (x + dw).round() as i32, bottom: (y + dh).round() as i32 },
                rcSource: visible,
                opacity,
                fVisible: if opacity > 0 { TRUE } else { FALSE },
                fSourceClientAreaOnly: FALSE,
                ..Default::default()
            };
            let _ = unsafe { DwmUpdateThumbnailProperties(id, &props) };
        }
    }

    /// Empties a layer (but for its text) so the pictures it held are freed.
    fn clear_layer(&self, i: usize) {
        let layer = &self.layers[i];
        let _ = layer.root.Children().map(|k| {
            let _ = k.RemoveAll();
            let _ = k.InsertAtTop(&layer.text);
        });
    }

    fn clear_thumbs(&mut self) {
        self.fade_from = None;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_FADE);
        }
        for t in self.tiles.drain(..) {
            if let Some(id) = t.thumb {
                let _ = unsafe { DwmUnregisterThumbnail(id) };
            }
        }
    }

    // ------------------------------------------------------------ drawing & motion

    fn redraw(&self) {
        let tiles: Vec<CardTile> = self.tiles.iter().map(|t| CardTile { rect: t.rect, close: t.close, title: t.title.clone() }).collect();
        let layer = &self.layers[self.current];
        let _ = self.gfx.draw_preview_card(&layer.surface, self.panel_size.0, self.panel_size.1, self.scale, &tiles, self.hover, self.hover_close);
    }

    fn fade(&self, v: &ContainerVisual, from: f32, to: f32, duration: u32, delay: u32) {
        let c = &self.gfx.compositor;
        let run = || -> Result<()> {
            let a = c.CreateScalarKeyFrameAnimation()?;
            a.InsertKeyFrame(0.0, from)?;
            a.InsertKeyFrameWithEasingFunction(1.0, to, &self.ease)?;
            a.SetDuration(ms(duration.max(1)))?;
            if delay > 0 {
                a.SetDelayTime(ms(delay))?;
                a.SetDelayBehavior(AnimationDelayBehavior::SetInitialValueBeforeDelay)?;
            }
            v.StartAnimation(&HSTRING::from("Opacity"), &a)?;
            Ok(())
        };
        if run().is_err() {
            let _ = v.SetOpacity(to);
        }
    }

    /// Springs out of the icon (from small, just above it), or shrinks back towards it as it
    /// fades, from wherever it is now.
    fn pop(&self, open: bool) {
        let c = &self.gfx.compositor;
        let run = || -> Result<()> {
            let (frames, total) = pop_spring();
            let a = c.CreateVector3KeyFrameAnimation()?;
            let fade = c.CreateScalarKeyFrameAnimation()?;
            // Reduce motion: it only fades, where it is.
            let still = crate::motion::reduced();
            if open && still {
                a.InsertKeyFrame(1.0, v3(1.0, 1.0, 1.0))?;
                a.SetDuration(ms(1))?;
                fade.InsertKeyFrame(1.0, 1.0)?;
                fade.SetDuration(ms(crate::motion::ms(160, crate::motion::Kind::Preview)))?;
            } else if open {
                let linear = c.CreateLinearEasingFunction()?;
                for &(t, k) in frames.iter().skip(1) {
                    // Gives a little past full width, but not upwards: the window ends there.
                    let e = format!("this.StartingValue + (Vector3(1, 1, 1) - this.StartingValue) * {k:.5}");
                    let e = if k > 1.0 { format!("Vector3(({e}).X, 1, 1)") } else { e };
                    a.InsertExpressionKeyFrameWithEasingFunction(t, &HSTRING::from(e), &linear)?;
                }
                a.SetDuration(ms(crate::motion::ms(total.round() as u32, crate::motion::Kind::Preview)))?;
                fade.InsertKeyFrame(1.0, 1.0)?;
                fade.SetDuration(ms(crate::motion::ms(80, crate::motion::Kind::Preview)))?;
            } else {
                let ease = c.CreateCubicBezierEasingFunction(v2(0.4, 0.0), v2(0.9, 0.5))?;
                let k = if still { 1.0 } else { 0.4 };
                a.InsertKeyFrameWithEasingFunction(1.0, v3(k, k, 1.0), &ease)?;
                a.SetDuration(ms(close_ms()))?;
                fade.InsertKeyFrame(1.0, 0.0)?;
                fade.SetDuration(ms(close_ms()))?;
            }
            self.panel.StartAnimation(&HSTRING::from("Scale"), &a)?;
            self.panel.StartAnimation(&HSTRING::from("Opacity"), &fade)?;
            Ok(())
        };
        if run().is_err() {
            let k = if open { 1.0 } else { 0.4 };
            let _ = self.panel.SetScale(v3(k, k, 1.0));
            let _ = self.panel.SetOpacity(if open { 1.0 } else { 0.0 });
        }
    }

    /// Only the panel (from `left` to `right`, popup pixels) takes the mouse.
    fn set_region(&self, left: f32, right: f32) {
        unsafe {
            let rgn = CreateRectRgn(left.floor() as i32, 0, right.ceil() as i32, self.panel_size.1.ceil() as i32);
            SetWindowRgn(self.hwnd, rgn, true);
        }
    }

    // ------------------------------------------------------------ mouse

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
        let x = x - self.panel_x;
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
        if self.growing_until.is_some_and(|t| Instant::now() < t) {
            return PreviewClick::Nothing;
        }
        let x = x - self.panel_x;
        let inside = |r: &[f32; 4]| x >= r[0] && x < r[2] && y >= r[1] && y < r[3];
        match self.tiles.iter().find(|t| inside(&t.rect)) {
            Some(t) if inside(&t.close) => PreviewClick::Close(t.hwnd),
            Some(t) => PreviewClick::Open(t.hwnd),
            None => PreviewClick::Nothing,
        }
    }

    /// Is the mouse pointer over the panel right now?
    pub fn under_mouse(&self) -> bool {
        if !self.visible() {
            return false;
        }
        unsafe {
            let mut p = POINT::default();
            let mut r = RECT::default();
            if GetCursorPos(&mut p).is_err() || GetWindowRect(self.hwnd, &mut r).is_err() {
                return false;
            }
            let l = r.left + self.panel_x as i32;
            p.x >= l && p.x < l + self.panel_size.0 as i32 && p.y >= r.top && p.y < r.bottom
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

/// Corner radius is set once when the popup is made; use the main display's scaling.
fn dock_gfx_scale() -> f32 {
    use windows::Win32::UI::HiDpi::GetDpiForSystem;
    unsafe { GetDpiForSystem() as f32 / 96.0 }
}

/// The part of a window's thumbnail (`src`, its full size) that is actually seen: Windows 11
/// windows have invisible resize borders around them, which would shrink the picture.
fn visible_part(hwnd: HWND, src: SIZE) -> RECT {
    let full = RECT { left: 0, top: 0, right: src.cx, bottom: src.cy };
    unsafe {
        let (mut wr, mut fr) = (RECT::default(), RECT::default());
        if GetWindowRect(hwnd, &mut wr).is_err()
            || DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut fr as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err()
        {
            return full;
        }
        let (ww, wh) = (wr.right - wr.left, wr.bottom - wr.top);
        if ww <= 0 || wh <= 0 {
            return full;
        }
        // Thumbnail pixels per screen pixel (they match unless the window is DPI-scaled).
        let (kx, ky) = (src.cx as f32 / ww as f32, src.cy as f32 / wh as f32);
        let r = RECT {
            left: ((fr.left - wr.left).max(0) as f32 * kx).round() as i32,
            top: ((fr.top - wr.top).max(0) as f32 * ky).round() as i32,
            right: (src.cx as f32 - (wr.right - fr.right).max(0) as f32 * kx).round() as i32,
            bottom: (src.cy as f32 - (wr.bottom - fr.bottom).max(0) as f32 * ky).round() as i32,
        };
        if r.right - r.left < 8 || r.bottom - r.top < 8 { full } else { r }
    }
}

/// The window titles' look (size in points, bold), from the settings.
static TITLE_PT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static TITLE_BOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_title_style(pt: f32, bold: bool) {
    TITLE_PT.store(pt.to_bits(), std::sync::atomic::Ordering::Relaxed);
    TITLE_BOLD.store(bold, std::sync::atomic::Ordering::Relaxed);
}

pub fn title_style() -> (f32, bool) {
    let pt = f32::from_bits(TITLE_PT.load(std::sync::atomic::Ordering::Relaxed));
    (if pt > 0.0 { pt } else { 14.0 }, TITLE_BOLD.load(std::sync::atomic::Ordering::Relaxed))
}
