//! Open-source UI icon set: [Lucide](https://lucide.dev) (ISC License).
//!
//! The white-stroke Lucide glyphs are embedded as 128 px alpha masks and
//! tinted on demand, so every small icon in the glass widgets and settings
//! window comes from one consistent, professionally drawn 24 px grid family
//! instead of hand-drawn primitives.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use tiny_skia::{FilterQuality, Paint, Pattern, Pixmap, Rect, SpreadMode, Transform};

use crate::color::Rgba;
use crate::gfx::brand::decode_png;
use crate::render::widgets::mp;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UiIcon {
    Plus = 0,
    Sliders = 1,
    Music = 2,
    SkipBack = 3,
    Play = 4,
    Pause = 5,
    SkipForward = 6,
    Trash = 7,
    Settings = 8,
    LayoutGrid = 9,
    PanelBottom = 10,
    Palette = 11,
    SunMoon = 12,
    Check = 13,
    Close = 14,
    Minus = 15,
    FolderOpen = 16,
    Power = 17,
    Ellipsis = 18,
    Eye = 19,
    EyeOff = 20,
    Pin = 21,
    Image = 22,
    Bluetooth = 23,
    FileArchive = 24,
    FileText = 25,
    File = 26,
    Folder = 27,
    Gamepad = 28,
    Globe = 29,
    Headphones = 30,
    Keyboard = 31,
    Laptop = 32,
    Mouse = 33,
    Pen = 34,
    Smartphone = 35,
    StickyNote = 36,
    WifiOff = 37,
    Zap = 38,
    AppWindow = 39,
    List = 40,
    ArrowDownUp = 41,
    RefreshCw = 42,
    Copy = 43,
    Scissors = 44,
    Clipboard = 45,
    Info = 46,
    FolderInput = 47,
    Monitor = 48,
    ExternalLink = 49,
    FolderSearch = 50,
    Link = 51,
    Link2 = 52,
    ChevronRight = 53,
    ArrowDownAZ = 54,
    CalendarDays = 55,
    Shapes = 56,
    BatteryFull = 57,
    BatteryCharging = 58,
    BatteryLow = 59,
    Cpu = 60,
    MemoryStick = 61,
    HardDrive = 62,
    CloudSun = 63,
    Cloud = 64,
    CloudRain = 65,
    CloudSnow = 66,
    CloudLightning = 67,
    CloudFog = 68,
    Sun = 69,
    Moon = 70,
    Thermometer = 71,
    MapPin = 72,
    Wifi = 73,
    Bell = 74,
    BellOff = 75,
    Cast = 76,
    ChevronUp = 77,
    Search = 78,
    Volume = 79,
    ChevronLeft = 80,
}

const COUNT: usize = 81;

const PNG: [&[u8]; COUNT] = [
    include_bytes!("../../assets/ui/plus.png"),
    include_bytes!("../../assets/ui/sliders-horizontal.png"),
    include_bytes!("../../assets/ui/music-2.png"),
    include_bytes!("../../assets/ui/skip-back.png"),
    include_bytes!("../../assets/ui/play.png"),
    include_bytes!("../../assets/ui/pause.png"),
    include_bytes!("../../assets/ui/skip-forward.png"),
    include_bytes!("../../assets/ui/trash-2.png"),
    include_bytes!("../../assets/ui/settings.png"),
    include_bytes!("../../assets/ui/layout-grid.png"),
    include_bytes!("../../assets/ui/panel-bottom.png"),
    include_bytes!("../../assets/ui/palette.png"),
    include_bytes!("../../assets/ui/sun-moon.png"),
    include_bytes!("../../assets/ui/check.png"),
    include_bytes!("../../assets/ui/x.png"),
    include_bytes!("../../assets/ui/minus.png"),
    include_bytes!("../../assets/ui/folder-open.png"),
    include_bytes!("../../assets/ui/power.png"),
    include_bytes!("../../assets/ui/ellipsis.png"),
    include_bytes!("../../assets/ui/eye.png"),
    include_bytes!("../../assets/ui/eye-off.png"),
    include_bytes!("../../assets/ui/pin.png"),
    include_bytes!("../../assets/ui/image.png"),
    include_bytes!("../../assets/ui/bluetooth.png"),
    include_bytes!("../../assets/ui/file-archive.png"),
    include_bytes!("../../assets/ui/file-text.png"),
    include_bytes!("../../assets/ui/file.png"),
    include_bytes!("../../assets/ui/folder.png"),
    include_bytes!("../../assets/ui/gamepad-2.png"),
    include_bytes!("../../assets/ui/globe.png"),
    include_bytes!("../../assets/ui/headphones.png"),
    include_bytes!("../../assets/ui/keyboard.png"),
    include_bytes!("../../assets/ui/laptop.png"),
    include_bytes!("../../assets/ui/mouse.png"),
    include_bytes!("../../assets/ui/pen.png"),
    include_bytes!("../../assets/ui/smartphone.png"),
    include_bytes!("../../assets/ui/sticky-note.png"),
    include_bytes!("../../assets/ui/wifi-off.png"),
    include_bytes!("../../assets/ui/zap.png"),
    include_bytes!("../../assets/ui/app-window.png"),
    include_bytes!("../../assets/ui/list.png"),
    include_bytes!("../../assets/ui/arrow-down-up.png"),
    include_bytes!("../../assets/ui/refresh-cw.png"),
    include_bytes!("../../assets/ui/copy.png"),
    include_bytes!("../../assets/ui/scissors.png"),
    include_bytes!("../../assets/ui/clipboard.png"),
    include_bytes!("../../assets/ui/info.png"),
    include_bytes!("../../assets/ui/folder-input.png"),
    include_bytes!("../../assets/ui/monitor.png"),
    include_bytes!("../../assets/ui/external-link.png"),
    include_bytes!("../../assets/ui/folder-search.png"),
    include_bytes!("../../assets/ui/link.png"),
    include_bytes!("../../assets/ui/link-2.png"),
    include_bytes!("../../assets/ui/chevron-right.png"),
    include_bytes!("../../assets/ui/arrow-down-a-z.png"),
    include_bytes!("../../assets/ui/calendar-days.png"),
    include_bytes!("../../assets/ui/shapes.png"),
    include_bytes!("../../assets/ui/battery-full.png"),
    include_bytes!("../../assets/ui/battery-charging.png"),
    include_bytes!("../../assets/ui/battery-low.png"),
    include_bytes!("../../assets/ui/cpu.png"),
    include_bytes!("../../assets/ui/memory-stick.png"),
    include_bytes!("../../assets/ui/hard-drive.png"),
    include_bytes!("../../assets/ui/cloud-sun.png"),
    include_bytes!("../../assets/ui/cloud.png"),
    include_bytes!("../../assets/ui/cloud-rain.png"),
    include_bytes!("../../assets/ui/cloud-snow.png"),
    include_bytes!("../../assets/ui/cloud-lightning.png"),
    include_bytes!("../../assets/ui/cloud-fog.png"),
    include_bytes!("../../assets/ui/sun.png"),
    include_bytes!("../../assets/ui/moon.png"),
    include_bytes!("../../assets/ui/thermometer.png"),
    include_bytes!("../../assets/ui/map-pin.png"),
    include_bytes!("../../assets/ui/wifi.png"),
    include_bytes!("../../assets/ui/bell.png"),
    include_bytes!("../../assets/ui/bell-off.png"),
    include_bytes!("../../assets/ui/cast.png"),
    include_bytes!("../../assets/ui/chevron-up.png"),
    include_bytes!("../../assets/ui/search.png"),
    include_bytes!("../../assets/ui/volume-2.png"),
    include_bytes!("../../assets/ui/chevron-left.png"),
];

type TintKey = (u8, u32);
type TintCache = Mutex<HashMap<TintKey, Arc<Pixmap>>>;
type SpriteKey = (u8, u32, u32);
type SpriteCache = Mutex<HashMap<SpriteKey, Arc<Pixmap>>>;

impl UiIcon {
    fn color_key(self, color: Rgba) -> (u8, u32) {
        let a = color.a.clamp(0.0, 1.0);
        (
            self as u8,
            ((color.r.clamp(0.0, 1.0) * 255.0).round() as u32) << 24
                | ((color.g.clamp(0.0, 1.0) * 255.0).round() as u32) << 16
                | ((color.b.clamp(0.0, 1.0) * 255.0).round() as u32) << 8
                | (a * 255.0).round() as u32,
        )
    }

    /// Tinted glyph pre-filtered (area-averaged) to the exact physical pixel
    /// size it will be drawn at. Drawing a 128 px mask straight through
    /// bilinear minification aliases thin Lucide strokes into outlines and
    /// stair-steps; an exact-size sprite renders smoothly at 1:1.
    fn sprite(self, color: Rgba, px: u32) -> Option<Arc<Pixmap>> {
        static CACHE: OnceLock<SpriteCache> = OnceLock::new();
        let px = px.clamp(4, 512);
        let (icon_id, color_key) = self.color_key(color);
        let key = (icon_id, color_key, px);
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(g) = cache.lock() {
            if let Some(p) = g.get(&key) {
                return Some(Arc::clone(p));
            }
        }
        let base = self.tinted(color)?;
        let out = crate::gfx::resample::resample_premul(&base, px, px)?;
        let arc = Arc::new(out);
        if let Ok(mut g) = cache.lock() {
            g.insert(key, Arc::clone(&arc));
        }
        Some(arc)
    }

    fn tinted(self, color: Rgba) -> Option<Arc<Pixmap>> {
        static CACHE: OnceLock<TintCache> = OnceLock::new();
        let a = color.a.clamp(0.0, 1.0);
        let key = self.color_key(color);
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(g) = cache.lock() {
            if let Some(p) = g.get(&key) {
                return Some(Arc::clone(p));
            }
        }
        let base = decode_png(PNG[self as usize])?;
        let mut out = base.clone();
        let data = out.data_mut();
        for px in data.as_chunks_mut::<4>().0 {
            let alpha = px[3] as f32 / 255.0 * a;
            px[0] = (color.r.clamp(0.0, 1.0) * alpha * 255.0 + 0.5) as u8;
            px[1] = (color.g.clamp(0.0, 1.0) * alpha * 255.0 + 0.5) as u8;
            px[2] = (color.b.clamp(0.0, 1.0) * alpha * 255.0 + 0.5) as u8;
            px[3] = (alpha * 255.0 + 0.5) as u8;
        }
        let arc = Arc::new(out);
        if let Ok(mut g) = cache.lock() {
            g.insert(key, Arc::clone(&arc));
        }
        Some(arc)
    }
}

/// Draws `icon` centred at logical `(cx, cy)` with logical edge `size`,
/// using the logical→physical transform `xf` and the given tint colour.
/// When `opacity` is below 1 the whole glyph fades.
pub fn draw(
    dst: &mut Pixmap,
    icon: UiIcon,
    cx: f32,
    cy: f32,
    size: f32,
    color: Rgba,
    xf: Transform,
) {
    if size <= 0.5 || color.a <= 0.005 {
        return;
    }
    let p = mp(xf, cx, cy);
    let size_phys = size * xf.sx.abs();
    if size_phys <= 0.5 {
        return;
    }
    let px = size_phys.round().clamp(4.0, 512.0) as u32;
    let Some(sprite) = icon.sprite(color, px) else {
        return;
    };
    // Snap the sprite to the physical pixel grid and draw 1:1 (Nearest) so
    // the pre-filtered glyph is never resampled twice.
    let x = (p.x - px as f32 * 0.5).round();
    let y = (p.y - px as f32 * 0.5).round();
    let map = Transform::from_row(1.0, 0.0, 0.0, 1.0, x, y);
    let pat = Pattern::new(
        sprite.as_ref().as_ref(),
        SpreadMode::Pad,
        FilterQuality::Nearest,
        1.0,
        map,
    );
    let paint = Paint {
        shader: pat,
        anti_alias: false,
        ..Default::default()
    };
    if let Some(r) = Rect::from_xywh(x, y, px as f32, px as f32) {
        dst.fill_rect(r, &paint, Transform::identity(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_lucide_mask_decodes() {
        for (i, bytes) in PNG.iter().enumerate() {
            let p = decode_png(bytes).unwrap_or_else(|| panic!("icon {i} should decode"));
            assert_eq!((p.width(), p.height()), (128, 128));
            let lit = p.data().as_chunks::<4>().0.iter().filter(|c| c[3] > 20).count();
            assert!(lit > 100, "icon {i} looks empty");
        }
    }

    #[test]
    fn icons_draw_in_tint_colour() {
        let mut pix = Pixmap::new(64, 64).unwrap();
        draw(
            &mut pix,
            UiIcon::Music,
            32.0,
            32.0,
            32.0,
            Rgba::new(1.0, 0.2, 0.1, 1.0),
            Transform::identity(),
        );
        let lit: Vec<_> = pix
            .data()
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|c| c[3] > 200)
            .collect();
        assert!(!lit.is_empty(), "icon should draw pixels");
        assert!(lit.iter().all(|c| c[0] >= c[2] && c[0] > 150), "tint colour expected");
    }
}
