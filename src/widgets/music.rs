//! Now playing (see `media`): the album art, the song and the artist (click: go to the app),
//! previous, play/pause and next buttons, and a bar showing how far through the song it is
//! (dragged to jump, in apps that allow it). Shows while something plays.

use super::{Ctx, Drawn, Widget, WidgetId};
use crate::config::Config;
use crate::gfx::{color, v2, v3};
use crate::media::Now;
use windows::UI::Composition::*;
use windows::core::*;

#[derive(Default)]
pub struct MusicWidget {
    now: Now,
    c: Option<Compositor>,
    /// The bar: its box (clipped round) and the fill inside, stretched by the compositor as
    /// the song plays.
    bar_box: Option<ContainerVisual>,
    fill: Option<SpriteVisual>,
    /// Where the bar is within the widget: [left, top, right, bottom].
    bar: Option<[f32; 4]>,
    /// The fill's colour (white, or black on light glass).
    fill_ink: bool,
    /// Where in the song the bar is being dragged to (0 to 1), while it is.
    seeking: Option<f32>,
}

impl MusicWidget {
    /// How far along the bar `u` is (0 to 1).
    fn fraction(&self, u: f32) -> Option<f32> {
        let b = self.bar?;
        Some(((u - b[0]) / (b[2] - b[0]).max(1.0)).clamp(0.0, 1.0))
    }

    /// Holds the bar's fill at `at` (0 to 1).
    fn show_at(&self, at: f32) {
        let Some(fill) = &self.fill else { return };
        let _ = fill.StopAnimation(&HSTRING::from("Scale.X"));
        let _ = fill.SetScale(v3(at, 1.0, 1.0));
    }

    /// Puts the bar's fill where the song is and, while it plays, lets the compositor move it
    /// along to the end by itself (nothing to do here every second).
    fn progress(&self) {
        if self.seeking.is_some() || self.bar.is_none() {
            return;
        }
        let (Some(c), Some(fill)) = (&self.c, &self.fill) else { return };
        let Some((at, left)) = self.now.progress() else { return };
        self.show_at(at);
        if self.now.playing && left > 0.05 {
            let _ = (|| -> Result<()> {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, at)?;
                a.InsertKeyFrameWithEasingFunction(1.0, 1.0, &c.CreateLinearEasingFunction()?)?;
                a.SetDuration(windows::Foundation::TimeSpan { Duration: (left as f64 * 10_000_000.0) as i64 })?;
                fill.StartAnimation(&HSTRING::from("Scale.X"), &a)
            })();
        }
    }

    /// Puts the bar's box where the picture has its track.
    fn place_bar(&mut self, c: &Compositor, bar: Option<[f32; 4]>, ink: bool) -> Result<()> {
        if self.bar == bar && self.fill_ink == ink {
            return Ok(());
        }
        self.bar = bar;
        self.fill_ink = ink;
        let (Some(bar_box), Some(fill)) = (&self.bar_box, &self.fill) else { return Ok(()) };
        let Some(b) = bar else { return bar_box.SetIsVisible(false) };
        let size = v2(b[2] - b[0], b[3] - b[1]);
        bar_box.SetOffset(v3(b[0], b[1], 0.0))?;
        bar_box.SetSize(size)?;
        let round = c.CreateRoundedRectangleGeometry()?;
        round.SetSize(size)?;
        round.SetCornerRadius(v2(size.Y / 2.0, size.Y / 2.0))?;
        bar_box.SetClip(&c.CreateGeometricClipWithGeometry(&round)?)?;
        fill.SetSize(size)?;
        let v = if ink { 0 } else { 255 };
        fill.SetBrush(&c.CreateColorBrushWithColor(color((v, v, v, 235)))?)?;
        bar_box.SetIsVisible(true)
    }

    fn shows_bar(&self, cfg: &Config) -> bool {
        cfg.now_playing_bar && self.now.length >= 1.0
    }
}

impl Widget for MusicWidget {
    fn id(&self) -> WidgetId {
        WidgetId::Music
    }

    fn update(&mut self, cfg: &Config) -> bool {
        let Some(now) = crate::media::current() else { return false };
        if now.title.trim().is_empty() || !(now.playing || cfg.now_playing_paused) {
            return false;
        }
        self.now = now;
        true
    }

    fn key(&self, ctx: &Ctx) -> String {
        let cfg = ctx.cfg;
        let icon = cfg.now_playing_app_icon && self.now.app_icon.is_some();
        format!("{}|{}|{}|{}|{}", self.now.key(), cfg.now_playing_art, cfg.now_playing_controls, self.shows_bar(cfg), icon)
    }

    fn draw(&mut self, ctx: &Ctx, surface: &CompositionDrawingSurface) -> Result<Drawn> {
        let n = &self.now;
        // Without the extras ("- Remastered 2009", "(feat. …)"); the tip has it in full.
        let title = super::names::tidy(&n.title);
        let look = crate::gfx::MusicLook {
            title: &title,
            artist: &n.artist,
            playing: n.playing,
            art: n.art.as_deref(),
            show_art: ctx.cfg.now_playing_art,
            app_icon: if ctx.cfg.now_playing_app_icon { n.app_icon.as_deref() } else { None },
            controls: ctx.cfg.now_playing_controls,
            enabled: [n.can_prev, n.can_toggle, n.can_next],
            bar: self.shows_bar(ctx.cfg),
            hover: ctx.hover,
            pressed: ctx.pressed,
            width: ctx.width,
            ink: ctx.light,
        };
        let place = ctx.gfx.draw_music(surface, &look, ctx.h, ctx.s)?;
        let _ = self.place_bar(ctx.c, place.bar, ctx.light);
        Ok(Drawn { w: place.w, zones: place.zones, min: place.min, max: (520.0 * ctx.s).max(place.min), form: 0, page: 0 })
    }

    fn attach(&mut self, c: &Compositor, sprite: &SpriteVisual) -> Result<()> {
        let bar_box = c.CreateContainerVisual()?;
        let fill = c.CreateSpriteVisual()?;
        bar_box.Children()?.InsertAtTop(&fill)?;
        bar_box.SetIsVisible(false)?;
        sprite.Children()?.InsertAtTop(&bar_box)?;
        self.c = Some(c.clone());
        self.bar_box = Some(bar_box);
        self.fill = Some(fill);
        self.bar = None;
        Ok(())
    }

    fn sync(&mut self, _ctx: &Ctx) {
        self.progress();
    }

    fn click(&mut self, zone: usize) {
        use crate::media::Button;
        let n = &self.now;
        match zone {
            0 => crate::media::open_player(),
            1 if n.can_prev => crate::media::press(Button::Previous),
            2 if n.can_toggle => crate::media::press(Button::PlayPause),
            3 if n.can_next => crate::media::press(Button::Next),
            _ => {}
        }
    }

    fn tip(&self, zone: usize) -> String {
        let n = &self.now;
        match zone {
            0 if n.artist.is_empty() => n.title.clone(),
            0 => format!("{} – {}", n.title, n.artist),
            1 => "Previous".into(),
            2 => (if n.playing { "Pause" } else { "Play" }).into(),
            _ => "Next".into(),
        }
    }

    /// On the bar (with some room around it: it's thin), in an app that can jump: drag to seek.
    fn on_press(&mut self, u: f32, v: f32, s: f32) -> bool {
        let Some(b) = self.bar else { return false };
        if self.now.length < 1.0 || !self.now.can_seek {
            return false;
        }
        let room = 6.0 * s;
        if u < b[0] - room || u > b[2] + room || v < b[1] - room || v > b[3] + room {
            return false;
        }
        let Some(at) = self.fraction(u) else { return false };
        self.seeking = Some(at);
        self.show_at(at);
        true
    }

    fn on_drag(&mut self, u: f32) {
        if self.seeking.is_some() {
            if let Some(at) = self.fraction(u) {
                self.seeking = Some(at);
                self.show_at(at);
            }
        }
    }

    fn on_release(&mut self, u: f32) {
        let Some(at) = self.seeking.take() else { return };
        let at = self.fraction(u).unwrap_or(at);
        // Jump there now; the app confirms (or corrects) it a moment later.
        self.now.position = at as f64 * self.now.length;
        self.now.at = Some(std::time::Instant::now());
        crate::media::seek(self.now.position);
        self.progress();
    }
}
