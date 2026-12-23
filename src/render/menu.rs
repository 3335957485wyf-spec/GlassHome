//! Custom flat popup menu used by the widget and dock context menus.
//!
//! Solid surface, hairline border, rounded corners, small line icons — no
//! shadow, no blur, consistent with the flat settings window. Supports
//! keyboard-shortcut hints, checked states and one level of submenus.

use tiny_skia::{Pixmap, Transform};

use crate::color::Rgba;
use crate::gfx::canvas::{fill_rrect, solid_paint, stroke_rrect};
use crate::gfx::text::{FontId, TextSystem};
use crate::theme::Theme;

pub const MENU_W: f32 = 208.0;
pub const ITEM_H: f32 = 36.0;
pub const SEP_H: f32 = 9.0;
pub const PAD_Y: f32 = 6.0;
const RADIUS: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuIcon {
    Open,
    Empty,
    Settings,
    Exit,
    Plus,
    Remove,
    Hide,
    Folder,
    Pin,
    Eye,
    Play,
    Pause,
    SkipBack,
    SkipForward,
    Grid,
    Globe,
    Image,
    Copy,
    Cut,
    Paste,
    Delete,
    Properties,
    Refresh,
    Sort,
    OpenWith,
    Reveal,
    Compress,
    CopyPath,
    Shortcut,
    Rename,
    MoveToDesktop,
    More,
    ListView,
    FolderChoose,
    Desktop,
    Filter,
    Check,
    ChevronRight,
    SortName,
    SortDate,
    SortSize,
    SortType,
    FilterAll,
    FilterDoc,
    FilterPic,
    FilterFolder,
    FilterOther,
    Window,
    Admin,
}

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub label: String,
    pub icon: MenuIcon,
    pub danger: bool,
    /// Draw a separator line after this item.
    pub sep_after: bool,
    /// Right-aligned shortcut text (e.g. `Ctrl+C`).
    pub shortcut: Option<String>,
    /// Child items of a submenu; non-empty makes this row open a submenu.
    pub submenu: Vec<MenuItem>,
    /// Explicit action index; `None` falls back to the root row index.
    pub action: Option<usize>,
    /// Highlight this row as the current choice.
    pub checked: bool,
}

impl MenuItem {
    pub fn new(label: impl Into<String>, icon: MenuIcon) -> Self {
        Self {
            label: label.into(),
            icon,
            danger: false,
            sep_after: false,
            shortcut: None,
            submenu: Vec::new(),
            action: None,
            checked: false,
        }
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn sep(mut self) -> Self {
        self.sep_after = true;
        self
    }
    pub fn shortcut(mut self, s: &str) -> Self {
        self.shortcut = Some(s.to_string());
        self
    }
    pub fn submenu(mut self, items: Vec<MenuItem>) -> Self {
        self.submenu = items;
        self
    }
    pub fn with_action(mut self, action: usize) -> Self {
        self.action = Some(action);
        self
    }
    pub fn checked(mut self, on: bool) -> Self {
        self.checked = on;
        self
    }
}

/// Logical height of a menu holding `items`.
pub fn menu_height(items: &[MenuItem]) -> f32 {
    let mut h = PAD_Y * 2.0;
    for it in items {
        h += ITEM_H + if it.sep_after { SEP_H } else { 0.0 };
    }
    h
}

/// Logical top of the row at `index` inside a menu.
pub fn item_top(items: &[MenuItem], index: usize) -> f32 {
    let mut y = PAD_Y;
    for (i, it) in items.iter().enumerate() {
        if i == index {
            return y;
        }
        y += ITEM_H + if it.sep_after { SEP_H } else { 0.0 };
    }
    y
}

/// Item index under logical point `(lx, ly)`.
pub fn hit_test(items: &[MenuItem], lx: f32, ly: f32) -> Option<usize> {
    if !(0.0..=MENU_W).contains(&lx) {
        return None;
    }
    let mut y = PAD_Y;
    for (i, it) in items.iter().enumerate() {
        if ly >= y && ly < y + ITEM_H {
            return Some(i);
        }
        y += ITEM_H + if it.sep_after { SEP_H } else { 0.0 };
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn paint_menu_at(
    pix: &mut Pixmap,
    ox: f32,
    oy: f32,
    items: &[MenuItem],
    hover: Option<usize>,
    scale: f32,
    theme: &Theme,
    text: &mut TextSystem,
) {
    let (ww, wh) = (pix.width() as f32, pix.height() as f32);
    if ww == 0.0 || wh == 0.0 || items.is_empty() {
        return;
    }
    let xf = Transform::from_row(scale, 0.0, 0.0, scale, ox * scale, oy * scale);
    let dark = theme.is_dark();
    let bg = if dark {
        Rgba::hex(0x26262B, 1.0)
    } else {
        Rgba::hex(0xFBFBFD, 1.0)
    };
    let border = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.10)
    } else {
        Rgba::new(0.0, 0.0, 0.0, 0.10)
    };
    let ink = if dark {
        Rgba::hex(0xF2F3F5, 1.0)
    } else {
        Rgba::hex(0x1B1D22, 1.0)
    };
    let icon_idle = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.72)
    } else {
        Rgba::hex(0x3A3F4A, 1.0)
    };
    let shortcut_col = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.42)
    } else {
        Rgba::hex(0x6A707C, 1.0)
    };
    let hover_bg = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.085)
    } else {
        Rgba::hex(0x1B1D22, 0.065)
    };
    let accent = theme.accent.solid;
    let danger = if dark {
        Rgba::hex(0xFF7A7F, 1.0)
    } else {
        Rgba::hex(0xC42B1C, 1.0)
    };
    let sep = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.09)
    } else {
        Rgba::new(0.0, 0.0, 0.0, 0.08)
    };

    let w = MENU_W;
    let h = menu_height(items);
    fill_rrect(pix, 0.0, 0.0, w, h, RADIUS, &solid_paint(bg), xf);
    stroke_rrect(
        pix,
        0.5,
        0.5,
        w - 1.0,
        h - 1.0,
        RADIUS - 0.5,
        1.0,
        &solid_paint(border),
        xf,
    );

    let mut y = PAD_Y;
    for (i, it) in items.iter().enumerate() {
        let hov = hover == Some(i);
        if hov {
            fill_rrect(pix, 5.0, y, w - 10.0, ITEM_H, 6.0, &solid_paint(hover_bg), xf);
        }
        let cy = y + ITEM_H * 0.5;
        let col = if it.danger {
            danger
        } else if it.checked {
            accent
        } else {
            ink
        };
        let icol = if it.danger {
            danger
        } else if hov || it.checked {
            accent
        } else {
            icon_idle
        };
        draw_icon(pix, it.icon, 23.0, cy, 16.0, icol, xf);
        let label_px = (ox + 42.0) * scale;
        let base = text.baseline_center(FontId::Regular, 12.5 * scale, (oy + cy) * scale);
        // Keep long labels clear of shortcuts / submenu chevrons.
        let right_reserve = if !it.submenu.is_empty() {
            26.0
        } else if it.shortcut.is_some() {
            76.0
        } else {
            10.0
        };
        let max_label_w = ((w - right_reserve - 42.0).max(20.0)) * scale;
        let label_w = text.width(&it.label, FontId::Regular, 12.5 * scale);
        let label = if label_w > max_label_w {
            fit_label(text, &it.label, max_label_w, 12.5 * scale)
        } else {
            it.label.clone()
        };
        text.draw_fade(
            pix,
            &label,
            label_px,
            base,
            FontId::Regular,
            12.5 * scale,
            col,
            1.0,
        );
        if !it.submenu.is_empty() {
            draw_icon(
                pix,
                MenuIcon::ChevronRight,
                w - 17.0,
                cy,
                13.0,
                if hov { accent } else { icon_idle },
                xf,
            );
        } else if let Some(sc) = &it.shortcut {
            let sw = text.width(sc, FontId::Regular, 11.0 * scale);
            let sx = (ox + w - 12.0 - sw / scale) * scale;
            let sbase = text.baseline_center(FontId::Regular, 11.0 * scale, (oy + cy) * scale);
            text.draw_fade(
                pix,
                sc,
                sx,
                sbase,
                FontId::Regular,
                11.0 * scale,
                shortcut_col,
                1.0,
            );
        }
        y += ITEM_H;
        if it.sep_after {
            fill_rrect(
                pix,
                10.0,
                y + SEP_H * 0.5 - 0.5,
                w - 20.0,
                1.0,
                0.0,
                &solid_paint(sep),
                xf,
            );
            y += SEP_H;
        }
    }
}

/// Windows 11 style context menu: solid rounded surface, no leading icons,
/// generous row padding, inset separators and a soft hover highlight.
#[allow(clippy::too_many_arguments)]
pub fn paint_system_menu_at(
    pix: &mut Pixmap,
    ox: f32,
    oy: f32,
    items: &[MenuItem],
    hover: Option<usize>,
    scale: f32,
    theme: &Theme,
    text: &mut TextSystem,
) {
    let (ww, wh) = (pix.width() as f32, pix.height() as f32);
    if ww == 0.0 || wh == 0.0 || items.is_empty() {
        return;
    }
    let xf = Transform::from_row(scale, 0.0, 0.0, scale, ox * scale, oy * scale);
    let dark = theme.is_dark();
    let bg = if dark {
        Rgba::hex(0x2C2C2C, 1.0)
    } else {
        Rgba::hex(0xF9F9F9, 1.0)
    };
    let border = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.08)
    } else {
        Rgba::new(0.0, 0.0, 0.0, 0.07)
    };
    let ink = if dark {
        Rgba::hex(0xF3F3F3, 1.0)
    } else {
        Rgba::hex(0x1A1A1A, 1.0)
    };
    let muted = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.45)
    } else {
        Rgba::hex(0x5D5D5D, 1.0)
    };
    let hover_bg = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.09)
    } else {
        Rgba::new(0.0, 0.0, 0.0, 0.055)
    };
    let sep = if dark {
        Rgba::new(1.0, 1.0, 1.0, 0.10)
    } else {
        Rgba::new(0.0, 0.0, 0.0, 0.085)
    };

    let w = MENU_W;
    let h = menu_height(items);
    let radius = 8.0;
    fill_rrect(pix, 0.0, 0.0, w, h, radius, &solid_paint(bg), xf);
    stroke_rrect(
        pix,
        0.5,
        0.5,
        w - 1.0,
        h - 1.0,
        radius - 0.5,
        1.0,
        &solid_paint(border),
        xf,
    );
    let mut y = PAD_Y;
    for (i, it) in items.iter().enumerate() {
        if hover == Some(i) {
            fill_rrect(pix, 4.0, y + 1.0, w - 8.0, ITEM_H - 2.0, 4.5, &solid_paint(hover_bg), xf);
        }
        let cy = y + ITEM_H * 0.5;
        let label_px = (ox + 14.0) * scale;
        let base = text.baseline_center(FontId::Regular, 13.2 * scale, (oy + cy) * scale);
        let right_reserve = if !it.submenu.is_empty() {
            24.0
        } else if it.shortcut.is_some() {
            74.0
        } else {
            10.0
        };
        let max_label_w = ((w - right_reserve - 14.0).max(40.0)) * scale;
        let label_w = text.width(&it.label, FontId::Regular, 13.2 * scale);
        let label = if label_w > max_label_w {
            fit_label(text, &it.label, max_label_w, 13.2 * scale)
        } else {
            it.label.clone()
        };
        text.draw_fade(
            pix,
            &label,
            label_px,
            base,
            FontId::Regular,
            13.2 * scale,
            ink,
            1.0,
        );
        if !it.submenu.is_empty() {
            draw_icon(
                pix,
                MenuIcon::ChevronRight,
                w - 16.0,
                cy,
                13.0,
                muted,
                xf,
            );
        } else if let Some(sc) = &it.shortcut {
            let sw = text.width(sc, FontId::Regular, 11.5 * scale);
            let sx = (ox + w - 12.0 - sw / scale) * scale;
            let sbase = text.baseline_center(FontId::Regular, 11.5 * scale, (oy + cy) * scale);
            text.draw_fade(pix, sc, sx, sbase, FontId::Regular, 11.5 * scale, muted, 1.0);
        }
        y += ITEM_H;
        if it.sep_after {
            fill_rrect(
                pix,
                1.0,
                y + SEP_H * 0.5 - 0.5,
                w - 2.0,
                1.0,
                0.0,
                &solid_paint(sep),
                xf,
            );
            y += SEP_H;
        }
    }
}

fn fit_label(text: &mut TextSystem, s: &str, max_w: f32, px: f32) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        let mut probe = out.clone();
        probe.push(ch);
        probe.push('…');
        if text.width(&probe, FontId::Regular, px) > max_w {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

fn draw_icon(pix: &mut Pixmap, icon: MenuIcon, cx: f32, cy: f32, size: f32, color: Rgba, xf: Transform) {
    // Lucide icons (ISC License)
    use crate::gfx::ui_icons::{self, UiIcon};
    let ui = match icon {
        MenuIcon::Open => UiIcon::File,
        MenuIcon::Empty => UiIcon::Trash,
        MenuIcon::Settings => UiIcon::Settings,
        MenuIcon::Exit => UiIcon::Power,
        MenuIcon::Plus => UiIcon::Plus,
        MenuIcon::Remove => UiIcon::Close,
        MenuIcon::Hide => UiIcon::EyeOff,
        MenuIcon::Folder => UiIcon::FolderOpen,
        MenuIcon::Pin => UiIcon::Pin,
        MenuIcon::Eye => UiIcon::Eye,
        MenuIcon::Play => UiIcon::Play,
        MenuIcon::Pause => UiIcon::Pause,
        MenuIcon::SkipBack => UiIcon::SkipBack,
        MenuIcon::SkipForward => UiIcon::SkipForward,
        MenuIcon::Grid => UiIcon::LayoutGrid,
        MenuIcon::Globe => UiIcon::Globe,
        MenuIcon::Image => UiIcon::Image,
        MenuIcon::Copy => UiIcon::Copy,
        MenuIcon::Cut => UiIcon::Scissors,
        MenuIcon::Paste => UiIcon::Clipboard,
        MenuIcon::Delete => UiIcon::Trash,
        MenuIcon::Properties => UiIcon::Info,
        MenuIcon::Refresh => UiIcon::RefreshCw,
        MenuIcon::Sort => UiIcon::ArrowDownUp,
        MenuIcon::OpenWith => UiIcon::ExternalLink,
        MenuIcon::Reveal => UiIcon::FolderSearch,
        MenuIcon::Compress => UiIcon::FileArchive,
        MenuIcon::CopyPath => UiIcon::Link,
        MenuIcon::Shortcut => UiIcon::Link2,
        MenuIcon::Rename => UiIcon::Pen,
        MenuIcon::MoveToDesktop => UiIcon::Monitor,
        MenuIcon::More => UiIcon::Ellipsis,
        MenuIcon::ListView => UiIcon::List,
        MenuIcon::FolderChoose => UiIcon::FolderInput,
        MenuIcon::Desktop => UiIcon::Monitor,
        MenuIcon::Filter => UiIcon::Sliders,
        MenuIcon::Check => UiIcon::Check,
        MenuIcon::ChevronRight => UiIcon::ChevronRight,
        MenuIcon::SortName => UiIcon::ArrowDownAZ,
        MenuIcon::SortDate => UiIcon::CalendarDays,
        MenuIcon::SortSize => UiIcon::ArrowDownUp,
        MenuIcon::SortType => UiIcon::Shapes,
        MenuIcon::FilterAll => UiIcon::LayoutGrid,
        MenuIcon::FilterDoc => UiIcon::FileText,
        MenuIcon::FilterPic => UiIcon::Image,
        MenuIcon::FilterFolder => UiIcon::Folder,
        MenuIcon::FilterOther => UiIcon::FileArchive,
        MenuIcon::Window => UiIcon::AppWindow,
        MenuIcon::Admin => UiIcon::Zap,
    };
    ui_icons::draw(pix, ui, cx, cy, size * 1.15, color, xf);
}
