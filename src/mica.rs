//! Mica: the desktop wallpaper behind the dock, heavily blurred, like Windows' own apps.
//! The wallpaper is read once (and again when it changes), shrunk and blurred into a small
//! picture of the whole display that the dock stretches back up to size.

use std::sync::Mutex;
use windows::Graphics::Imaging::*;
use windows::Storage::Streams::{DataWriter, InMemoryRandomAccessStream};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::UI::Shell::*;
use windows::core::*;

/// How much smaller than the display the picture is (it's blurred so much it doesn't matter).
const SHRINK: i32 = 12;

/// A small blurred picture of the wallpaper (premultiplied BGRA, opaque) for the display at
/// `monitor` (screen pixels).
#[derive(Clone)]
pub struct Picture {
    pub pixels: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

static CACHE: Mutex<Option<(String, Picture)>> = Mutex::new(None);

/// The wallpaper picture for the display covering `monitor`, or None if it can't be read.
pub fn picture(monitor: RECT) -> Option<Picture> {
    // Read on a thread of its own: it uses COM and waits on WinRT calls.
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let p = read(monitor).ok();
        CoUninitialize();
        p
    })
    .join()
    .ok()
    .flatten()
}

fn read(monitor: RECT) -> Result<Picture> {
    unsafe {
        let wall: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL)?;
        // The wallpaper of this display (each display can have its own).
        let mut path = String::new();
        for i in 0..wall.GetMonitorDevicePathCount().unwrap_or(0) {
            let Ok(id) = wall.GetMonitorDevicePathAt(i) else { continue };
            let here = wall.GetMonitorRECT(PCWSTR(id.0)).is_ok_and(|r| r.left == monitor.left && r.top == monitor.top);
            if here {
                if let Ok(p) = wall.GetWallpaper(PCWSTR(id.0)) {
                    path = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                }
            }
            CoTaskMemFree(Some(id.0 as *const _));
            if here {
                break;
            }
        }
        // A slideshow or Spotlight leaves no path: Windows keeps a copy of the picture shown.
        if path.is_empty() || !std::path::Path::new(&path).exists() {
            if let Ok(appdata) = std::env::var("APPDATA") {
                path = format!(r"{appdata}\Microsoft\Windows\Themes\TranscodedWallpaper");
            }
        }
        let position = wall.GetPosition().unwrap_or(DWPOS_FILL);
        let back = wall.GetBackgroundColor().map(|c| c.0).unwrap_or(0);
        let (bw, bh) = ((monitor.right - monitor.left).max(1), (monitor.bottom - monitor.top).max(1));
        let (tw, th) = ((bw / SHRINK).max(8) as u32, (bh / SHRINK).max(8) as u32);
        let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).map(|t| format!("{t:?}")).unwrap_or_default();
        let key = format!("{path}|{stamp}|{}|{back}|{tw}x{th}", position.0);
        if let Some((k, p)) = CACHE.lock().ok().and_then(|c| c.clone()) {
            if k == key {
                return Ok(p);
            }
        }

        // Start from the background colour (shown around a fitted picture, or with no picture).
        let (br, bg, bb) = ((back & 0xFF) as u8, ((back >> 8) & 0xFF) as u8, ((back >> 16) & 0xFF) as u8);
        let mut out: Vec<u8> = [bb, bg, br, 255].repeat((tw * th) as usize);
        if let Ok(bytes) = std::fs::read(&path) {
            if let Ok((px, w, h, x, y)) = decode(&bytes, tw, th, position) {
                for row in 0..h {
                    for col in 0..w {
                        let (ox, oy) = (x + col as i32, y + row as i32);
                        if ox < 0 || oy < 0 || ox >= tw as i32 || oy >= th as i32 {
                            continue;
                        }
                        let s = ((row * w + col) * 4) as usize;
                        let d = ((oy as u32 * tw + ox as u32) * 4) as usize;
                        out[d..d + 3].copy_from_slice(&px[s..s + 3]);
                    }
                }
            }
        }
        blur(&mut out, tw as usize, th as usize, 2, 3);
        let p = Picture { pixels: out, w: tw, h: th };
        if let Ok(mut c) = CACHE.lock() {
            *c = Some((key, p.clone()));
        }
        Ok(p)
    }
}

/// The picture shrunk to fit a `tw` x `th` display the way Windows places it: its pixels, its
/// size, and where it goes.
fn decode(bytes: &[u8], tw: u32, th: u32, position: DESKTOP_WALLPAPER_POSITION) -> Result<(Vec<u8>, u32, u32, i32, i32)> {
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.get()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    let decoder = BitmapDecoder::CreateAsync(&stream)?.get()?;
    let (w, h) = (decoder.PixelWidth()? as f32, decoder.PixelHeight()? as f32);
    if w < 1.0 || h < 1.0 {
        return Err(Error::from(E_FAIL));
    }
    let (fw, fh) = (tw as f32, th as f32);
    let transform = BitmapTransform::new()?;
    transform.SetInterpolationMode(BitmapInterpolationMode::Fant)?;
    let (ow, oh, x, y) = if position == DWPOS_STRETCH {
        transform.SetScaledWidth(tw)?;
        transform.SetScaledHeight(th)?;
        (tw, th, 0, 0)
    } else if position == DWPOS_FIT {
        let k = (fw / w).min(fh / h);
        let (sw, sh) = (((w * k).round() as u32).max(1), ((h * k).round() as u32).max(1));
        transform.SetScaledWidth(sw)?;
        transform.SetScaledHeight(sh)?;
        (sw, sh, (tw as i32 - sw as i32) / 2, (th as i32 - sh as i32) / 2)
    } else {
        // Fill (and the rest, near enough): cover the display, cut evenly off the sides.
        let k = (fw / w).max(fh / h);
        let (sw, sh) = (((w * k).ceil() as u32).max(tw), ((h * k).ceil() as u32).max(th));
        transform.SetScaledWidth(sw)?;
        transform.SetScaledHeight(sh)?;
        transform.SetBounds(BitmapBounds { X: (sw - tw) / 2, Y: (sh - th) / 2, Width: tw, Height: th })?;
        (tw, th, 0, 0)
    };
    let data = decoder
        .GetPixelDataTransformedAsync(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Ignore, &transform, ExifOrientationMode::RespectExifOrientation, ColorManagementMode::DoNotColorManage)?
        .get()?;
    let px = data.DetachPixelData()?.to_vec();
    if px.len() < (ow * oh * 4) as usize {
        return Err(Error::from(E_FAIL));
    }
    Ok((px, ow, oh, x, y))
}

/// A soft blur: `passes` box blurs of radius `r` across and down (edges repeat).
fn blur(px: &mut [u8], w: usize, h: usize, r: usize, passes: usize) {
    let mut tmp = px.to_vec();
    for _ in 0..passes {
        for (len, count, step, stride) in [(w, h, 4, w * 4), (h, w, w * 4, 4)] {
            for line in 0..count {
                let base = line * stride;
                for i in 0..len {
                    let mut sum = [0u32; 3];
                    for k in 0..=2 * r {
                        let j = (i + k).saturating_sub(r).min(len - 1);
                        let p = base + j * step;
                        for c in 0..3 {
                            sum[c] += px[p + c] as u32;
                        }
                    }
                    let d = base + i * step;
                    for c in 0..3 {
                        tmp[d + c] = (sum[c] / (2 * r as u32 + 1)) as u8;
                    }
                }
            }
            px.copy_from_slice(&tmp);
        }
    }
}
