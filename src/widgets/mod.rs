//! Atrium-style desktop widgets, re-implemented on RecycleGlass's own stack.
//!
//! The faces, typography, colours, sizes and layout follow the open-source
//! Atrium Desktop widgets (MIT); the glass body is RecycleGlass's own glass
//! shader and the windows are RecycleGlass composition windows sitting on the
//! desktop layer.

pub mod canvas;
pub mod dock_face;
pub mod faces;
pub mod faces_extra;
pub mod glow;
pub mod photos;
pub mod weather_face;
pub mod weather_icons;

use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tiny_skia::Pixmap;

use crate::color::Rgba;
use crate::sys::lunar::ChineseCalendar;
use crate::sys::shelf::{ShelfItem, ShelfPin};
use crate::sys::sysmon::{BluetoothBattery, NetworkSnapshot, SystemStatus};
use crate::sys::tz::{self, WTime};
use crate::sys::weather::Weather;

pub const CELL: f32 = 160.0;
pub const GAP: f32 = 16.0;
pub const MARGIN: f32 = 24.0;
pub const PAD: f32 = 16.0;
pub const RADIUS: f32 = 24.0;
/// Most desktop widgets RecycleGlass will keep at once.
pub const MAX_WIDGETS: usize = 20;
pub const MAX_SHELF_ENTRIES: usize = 64;

// --- Design tokens (Atrium's design_tokens.h, the subset the widgets use) ---
pub const TYPE_CAPTION: f32 = 11.0;
pub const TYPE_FOOTNOTE: f32 = 12.0;
pub const TYPE_FOOTNOTE_LINE: f32 = 16.0;
pub const TYPE_BODY: f32 = 13.0;
pub const TYPE_BODY_LINE: f32 = 20.0;
pub const TYPE_HEADLINE: f32 = 15.0;
pub const TYPE_TITLE: f32 = 20.0;
pub const TYPE_LARGE_TITLE: f32 = 28.0;
pub const TYPE_HERO: f32 = 48.0;
pub const SPACE_XS: f32 = 4.0;
pub const RADIUS_S: f32 = 8.0;
pub const RADIUS_M: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetKind {
    Clock,
    Calendar,
    Battery,
    Digital,
    System,
    Notes,
    Reminders,
    Photos,
    Weather,
    Bluetooth,
    Network,
    Music,
    DeskFiles,
    DeskApps,
}

impl WidgetKind {
    pub const ALL: [WidgetKind; 14] = [
        WidgetKind::Clock,
        WidgetKind::Calendar,
        WidgetKind::Battery,
        WidgetKind::Digital,
        WidgetKind::System,
        WidgetKind::Notes,
        WidgetKind::Reminders,
        WidgetKind::Photos,
        WidgetKind::Weather,
        WidgetKind::Bluetooth,
        WidgetKind::Network,
        WidgetKind::Music,
        WidgetKind::DeskFiles,
        WidgetKind::DeskApps,
    ];

    pub fn id(self) -> &'static str {
        match self {
            WidgetKind::Clock => "clock",
            WidgetKind::Calendar => "calendar",
            WidgetKind::Battery => "battery",
            WidgetKind::Digital => "digital",
            WidgetKind::System => "system",
            WidgetKind::Notes => "notes",
            WidgetKind::Reminders => "reminders",
            WidgetKind::Photos => "photos",
            WidgetKind::Weather => "weather",
            WidgetKind::Bluetooth => "bluetooth",
            WidgetKind::Network => "network",
            WidgetKind::Music => "music",
            WidgetKind::DeskFiles => "desk_files",
            WidgetKind::DeskApps => "desk_apps",
        }
    }

    pub fn name(self, english: bool) -> &'static str {
        if english {
            match self {
                WidgetKind::Clock => "Clock",
                WidgetKind::Calendar => "Calendar",
                WidgetKind::Battery => "Battery",
                WidgetKind::Digital => "Digital Clock",
                WidgetKind::System => "System",
                WidgetKind::Notes => "Notes",
                WidgetKind::Reminders => "Reminders",
                WidgetKind::Photos => "Photos",
                WidgetKind::Weather => "Weather",
                WidgetKind::Bluetooth => "Bluetooth",
                WidgetKind::Network => "Network",
                WidgetKind::Music => "Music",
                WidgetKind::DeskFiles => "Files",
                WidgetKind::DeskApps => "Apps",
            }
        } else {
            match self {
                WidgetKind::Clock => "时钟",
                WidgetKind::Calendar => "日历",
                WidgetKind::Battery => "电池",
                WidgetKind::Digital => "数字时钟",
                WidgetKind::System => "系统监控",
                WidgetKind::Notes => "备忘录",
                WidgetKind::Reminders => "提醒事项",
                WidgetKind::Photos => "照片",
                WidgetKind::Weather => "天气",
                WidgetKind::Bluetooth => "蓝牙",
                WidgetKind::Network => "网络",
                WidgetKind::Music => "音乐",
                WidgetKind::DeskFiles => "文件收纳盒",
                WidgetKind::DeskApps => "应用收纳盒",
            }
        }
    }

    pub fn supports(self, size: WidgetSize) -> bool {
        match self {
            WidgetKind::Battery => size == WidgetSize::Small,
            WidgetKind::Music => size != WidgetSize::Large,
            WidgetKind::DeskFiles => size != WidgetSize::Small,
            WidgetKind::Bluetooth
            | WidgetKind::Network
            | WidgetKind::Clock
            | WidgetKind::Digital
            | WidgetKind::System => size != WidgetSize::Large,
            _ => true,
        }
    }

    /// The size a newly added widget takes: medium where the kind allows it.
    pub fn default_size(self) -> WidgetSize {
        if self.supports(WidgetSize::Medium) {
            WidgetSize::Medium
        } else {
            WidgetSize::Small
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WidgetSize {
    #[default]
    Small,
    Medium,
    Large,
}

impl WidgetSize {
    pub fn cols(self) -> i32 {
        match self {
            WidgetSize::Small => 1,
            _ => 2,
        }
    }
    pub fn rows(self) -> i32 {
        match self {
            WidgetSize::Large => 2,
            _ => 1,
        }
    }
    pub fn width(self) -> f32 {
        self.cols() as f32 * CELL + (self.cols() - 1) as f32 * GAP
    }
    pub fn height(self) -> f32 {
        self.rows() as f32 * CELL + (self.rows() - 1) as f32 * GAP
    }
    pub fn name(self, english: bool) -> &'static str {
        match (self, english) {
            (WidgetSize::Small, true) => "Small",
            (WidgetSize::Medium, true) => "Medium",
            (WidgetSize::Large, true) => "Large",
            (WidgetSize::Small, false) => "小",
            (WidgetSize::Medium, false) => "中",
            (WidgetSize::Large, false) => "大",
        }
    }
    pub const ALL: [WidgetSize; 3] = [WidgetSize::Small, WidgetSize::Medium, WidgetSize::Large];
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Reminder {
    pub text: String,
    pub done: bool,
}

/// A widget's content and its editing state.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetContent {
    // --- saved ---
    pub text: String,
    pub items: Vec<Reminder>,
    pub folder: String,
    pub photo: String,
    pub cities: Vec<String>,
    pub pins: Vec<ShelfPin>,
    pub hidden: Vec<String>,
    pub order: Vec<String>,
    pub hide_names: bool,
    /// Organizer layout: false = icon grid, true = detailed list.
    pub view_list: bool,
    /// Organizer sort: 0 = name, 1 = modified, 2 = size, 3 = kind.
    pub sort_mode: u8,
    pub sort_desc: bool,
    // --- runtime ---
    #[serde(skip)]
    pub selected: Vec<String>,
    #[serde(skip)]
    pub rename_path: String,
    #[serde(skip)]
    pub rename_text: String,
    #[serde(skip)]
    pub rename_all: bool,
    #[serde(skip)]
    pub image: Option<Arc<Pixmap>>,
    #[serde(skip)]
    pub image_key: String,
    #[serde(skip)]
    pub editing: bool,
    #[serde(skip)]
    pub item: i32,
    #[serde(skip)]
    pub caret: usize,
    #[serde(skip)]
    pub anchor: Option<usize>,
    #[serde(skip)]
    pub place: Option<(f32, f32)>,
    #[serde(skip)]
    pub place_extends: bool,
    #[serde(skip)]
    pub caret_on: bool,
    #[serde(skip)]
    pub scroll: f32,
    /// Smooth-scroll target and spring velocity (runtime only).
    #[serde(skip)]
    pub scroll_target: f32,
    #[serde(skip)]
    pub scroll_vel: f32,
    #[serde(skip)]
    pub scroll_last_ms: f64,
    #[serde(skip)]
    pub scroll_hold_ms: f32,
    #[serde(skip)]
    pub pointer: Option<(f32, f32)>,
    #[serde(skip)]
    pub drop_hover: bool,
    #[serde(skip)]
    pub drag_path: String,
    #[serde(skip)]
    pub drag_at: Option<(f32, f32)>,
    #[serde(skip)]
    pub drag_target: i32,
    #[serde(skip)]
    pub slide: HashMap<String, (f32, f32)>,
    #[serde(skip)]
    pub slide_ms: f64,
    #[serde(skip)]
    pub drop_path: String,
    #[serde(skip)]
    pub drop_from: Option<(f32, f32)>,
    #[serde(skip)]
    pub states: States,
    /// Whether the widget's timer has shown the pointer over it recently.
    #[serde(skip)]
    pub hovered: bool,
    /// Rubber-band selection in a file shelf: the dragged rectangle in
    /// widget-local logical coordinates, plus the press origin and the
    /// selection snapshot it adds to (Ctrl/Shift).
    #[serde(skip)]
    pub marquee: Option<[f32; 4]>,
    #[serde(skip)]
    pub marquee_start: Option<(f32, f32)>,
    #[serde(skip)]
    pub marquee_base: Vec<String>,
    #[serde(skip)]
    pub marquee_add: bool,
    #[serde(skip)]
    pub marquee_active: bool,
}

impl Default for WidgetContent {
    fn default() -> Self {
        Self {
            text: String::new(),
            items: Vec::new(),
            folder: String::new(),
            photo: String::new(),
            cities: Vec::new(),
            pins: Vec::new(),
            hidden: Vec::new(),
            order: Vec::new(),
            hide_names: false,
            view_list: false,
            sort_mode: 0,
            sort_desc: false,
            selected: Vec::new(),
            rename_path: String::new(),
            rename_text: String::new(),
            rename_all: false,
            image: None,
            image_key: String::new(),
            editing: false,
            item: -1,
            caret: 0,
            anchor: None,
            place: None,
            place_extends: false,
            caret_on: true,
            scroll: 0.0,
            scroll_target: 0.0,
            scroll_vel: 0.0,
            scroll_last_ms: 0.0,
            scroll_hold_ms: 0.0,
            pointer: None,
            drop_hover: false,
            drag_path: String::new(),
            drag_at: None,
            drag_target: -1,
            slide: HashMap::new(),
            slide_ms: 0.0,
            drop_path: String::new(),
            drop_from: None,
            states: States::default(),
            hovered: false,
            marquee: None,
            marquee_start: None,
            marquee_base: Vec::new(),
            marquee_add: false,
            marquee_active: false,
        }
    }
}

impl PartialEq for WidgetContent {
    /// Compares the saved fields only (the runtime editing / pointer state is
    /// not part of a widget's identity).
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
            && self.items == other.items
            && self.folder == other.folder
            && self.photo == other.photo
            && self.cities == other.cities
            && self.pins == other.pins
            && self.hidden == other.hidden
            && self.order == other.order
            && self.hide_names == other.hide_names
            && self.view_list == other.view_list
            && self.sort_mode == other.sort_mode
            && self.sort_desc == other.sort_desc
    }
}

/// One widget in the saved layout.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WidgetCfg {
    pub kind: WidgetKind,
    pub size: WidgetSize,
    pub col: i32,
    pub row: i32,
    pub content: WidgetContent,
    /// Where the widget sits when pinned to the dock: -1 = left side,
    /// 0 = row above the dock, 1 = right side. Ignored on the desktop.
    #[serde(default)]
    pub dock_side: i8,
}

impl Default for WidgetCfg {
    fn default() -> Self {
        Self {
            kind: WidgetKind::Clock,
            size: WidgetSize::Small,
            col: 0,
            row: 0,
            content: WidgetContent::default(),
            dock_side: 0,
        }
    }
}

impl WidgetCfg {
    pub fn new(kind: WidgetKind, size: WidgetSize, col: i32, row: i32) -> Self {
        Self {
            kind,
            size,
            col,
            row,
            content: WidgetContent::default(),
            dock_side: 0,
        }
    }
}

/// The default desktop: the same top-left layout as Atrium's shipped desktop
/// (weather and system monitors over a clock, calendar, reminders and notes).
pub fn default_layout() -> Vec<WidgetCfg> {
    vec![
        WidgetCfg::new(WidgetKind::Weather, WidgetSize::Medium, 0, 0),
        WidgetCfg::new(WidgetKind::System, WidgetSize::Medium, 2, 0),
        WidgetCfg::new(WidgetKind::Clock, WidgetSize::Small, 0, 1),
        WidgetCfg::new(WidgetKind::Calendar, WidgetSize::Small, 1, 1),
        WidgetCfg::new(WidgetKind::Reminders, WidgetSize::Small, 2, 1),
        WidgetCfg::new(WidgetKind::Notes, WidgetSize::Small, 3, 1),
    ]
}

// --- Grid layout ---

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WidgetGridSlot {
    pub size: WidgetSize,
    pub saved_col: i32,
    pub saved_row: i32,
    pub col: i32,
    pub row: i32,
    pub overflow_hidden: bool,
}

impl Default for WidgetGridSlot {
    fn default() -> Self {
        Self {
            size: WidgetSize::Small,
            saved_col: 0,
            saved_row: 0,
            col: 0,
            row: 0,
            overflow_hidden: false,
        }
    }
}

/// Two-pass grid refit onto `cols x rows`: pass 1 locks every widget whose
/// saved cell still fits so overflowing widgets never evict valid
/// placements; pass 2 assigns the rest to the nearest non-overlapping cell or
/// hides them, keeping the saved position for when the display grows again.
pub fn refit_grid(items: &mut [WidgetGridSlot], cols: i32, rows: i32) {
    let cols = cols.max(1);
    let rows = rows.max(1);
    let mut placed: Vec<usize> = Vec::with_capacity(items.len());
    let mut displaced: Vec<usize> = Vec::new();
    fn fits(items: &[WidgetGridSlot], placed: &[usize], item: &WidgetGridSlot, c: i32, r: i32, cols: i32, rows: i32) -> bool {
        let sc = item.size.cols();
        let sr = item.size.rows();
        if c < 0 || r < 0 || c + sc > cols || r + sr > rows {
            return false;
        }
        for &j in placed {
            let o = &items[j];
            if c < o.col + o.size.cols()
                && o.col < c + sc
                && r < o.row + o.size.rows()
                && o.row < r + sr
            {
                return false;
            }
        }
        true
    }
    for i in 0..items.len() {
        let item = items[i];
        if fits(items, &placed, &item, item.saved_col, item.saved_row, cols, rows) {
            items[i].col = item.saved_col;
            items[i].row = item.saved_row;
            items[i].overflow_hidden = false;
            placed.push(i);
        } else {
            displaced.push(i);
        }
    }
    for i in displaced {
        let item = items[i];
        let (mut best_c, mut best_r) = (0, 0);
        let mut best_d = f64::MAX;
        let mut found = false;
        for r in 0..rows {
            for c in 0..cols {
                if !fits(items, &placed, &item, c, r, cols, rows) {
                    continue;
                }
                let dc = (c - item.saved_col) as f64;
                let dr = (r - item.saved_row) as f64;
                let d = dc * dc + dr * dr;
                if !found || d < best_d {
                    best_d = d;
                    best_c = c;
                    best_r = r;
                    found = true;
                }
            }
        }
        if found {
            items[i].col = best_c;
            items[i].row = best_r;
            items[i].overflow_hidden = false;
            placed.push(i);
        } else {
            items[i].overflow_hidden = true;
        }
    }
}

// --- Palette: Atrium's ink and colours, adapted to our measured glass polarity ---

#[derive(Clone, Copy, Debug)]
pub struct Pal {
    pub text: Rgba,
    pub sub: Rgba,
    pub faint: Rgba,
    pub track: Rgba,
    pub face: Rgba,
    pub red: Rgba,
    pub orange: Rgba,
    pub green: Rgba,
    pub blue: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
    pub night_face: Rgba,
    /// True when the glass under the widget is bright (dark ink).
    pub light: bool,
    /// True when the ink is white (dark glass).
    pub icon_light: bool,
}

impl Pal {
    /// `k = 1` when white ink reads better on the glass (dark backdrop), `0`
    /// for dark ink over bright glass — the same polarity `gpu_backdrop`
    /// measures for the card.
    pub fn for_ink(k: f32) -> Self {
        let k = k.clamp(0.0, 1.0);
        fn mix(white: (f32, f32, f32), dark: u32, k: f32, aw: f32, ad: f32) -> Rgba {
            let dr = ((dark >> 16) & 0xFF) as f32 / 255.0;
            let dg = ((dark >> 8) & 0xFF) as f32 / 255.0;
            let db = (dark & 0xFF) as f32 / 255.0;
            Rgba::new(
                white.0 * k + dr * (1.0 - k),
                white.1 * k + dg * (1.0 - k),
                white.2 * k + db * (1.0 - k),
                aw * k + ad * (1.0 - k),
            )
        }
        let ink = |aw: f32, ad: f32| mix((1.0, 1.0, 1.0), 0x111317, k, aw, ad);
        let col = |light: u32, dark: u32| {
            let a = ((light >> 16) & 0xFF) as f32 / 255.0;
            let b = ((light >> 8) & 0xFF) as f32 / 255.0;
            let c = (light & 0xFF) as f32 / 255.0;
            let d = ((dark >> 16) & 0xFF) as f32 / 255.0;
            let e = ((dark >> 8) & 0xFF) as f32 / 255.0;
            let f = (dark & 0xFF) as f32 / 255.0;
            Rgba::new(a * k + d * (1.0 - k), b * k + e * (1.0 - k), c * k + f * (1.0 - k), 1.0)
        };
        Self {
            text: ink(0.96, 0.92),
            sub: ink(0.76, 0.66),
            faint: ink(0.56, 0.46),
            track: ink(0.28, 0.22),
            face: ink(0.08, 0.05),
            red: col(0xFF453A, 0xE0352B),
            orange: Rgba::hex(0xFF9F0A, 1.0),
            green: Rgba::hex(0x30D158, 1.0),
            blue: Rgba::hex(0x0A84FF, 1.0),
            accent: Rgba::hex(0x0A84FF, 1.0),
            on_accent: Rgba::new(1.0, 1.0, 1.0, 0.98),
            night_face: Rgba::new(0.0, 0.0, 0.0, 0.42),
            light: k < 0.5,
            icon_light: k >= 0.5,
        }
    }

    /// The palette used by widget faces: the ink polarity comes from the
    /// glass measurement, colours from Atrium's light/dark pairs.
    pub fn glass(icon_light: bool) -> Self {
        Self::for_ink(if icon_light { 1.0 } else { 0.0 })
    }
}

/// Places in a widget that respond to the pointer (content DIP):
/// "toggle:<i>", "item:<i>", "add", "text", "music:play" and so on.
#[derive(Clone, Debug)]
pub struct WidgetHit {
    pub rect: [f32; 4],
    pub id: String,
}

impl WidgetHit {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32, id: impl Into<String>) -> Self {
        Self {
            rect: [x0, y0, x1, y1],
            id: id.into(),
        }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.rect[0] && x < self.rect[2] && y >= self.rect[1] && y < self.rect[3]
    }
}

/// Hover/press states for interactive tiles inside a widget.
#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    pub hover: f32,
    pub press: f32,
}

#[derive(Clone, Debug, Default)]
struct Eased {
    hover: f32,
    press: f32,
    last_ms: f64,
}

/// Eased hover/press states by id; snaps to the target when the widget
/// repaints after the pointer moved (hover 20/s in, 11/s out, press 30/s).
#[derive(Clone, Debug, Default)]
pub struct States {
    map: HashMap<String, Eased>,
}

impl States {
    pub fn of(&mut self, c: &canvas::Canvas, id: &str, hovered: bool, pressed: bool) -> State {
        let now = c.now_ms;
        let e = self.map.entry(id.to_string()).or_insert(Eased {
            hover: 0.0,
            press: 0.0,
            last_ms: now,
        });
        let dt = ((now - e.last_ms) / 1000.0).clamp(0.0, 0.1) as f32;
        e.last_ms = now;
        let step = |v: &mut f32, target: f32, rate: f32| {
            let d = (target - *v).clamp(-rate * dt, rate * dt);
            *v = if dt <= 0.0 { target } else { (*v + d).clamp(0.0, 1.0) };
            if (*v - target).abs() < 0.01 {
                *v = target;
            }
        };
        step(&mut e.hover, if hovered { 1.0 } else { 0.0 }, if hovered { 20.0 } else { 11.0 });
        step(&mut e.press, if pressed { 1.0 } else { 0.0 }, 30.0);
        State {
            hover: e.hover,
            press: e.press,
        }
    }
    pub fn hover(&mut self, c: &canvas::Canvas, id: &str, on: bool) -> f32 {
        self.of(c, id, on, false).hover
    }
    pub fn clear(&mut self) {
        self.map.clear();
    }
}

/// The music widget's session.
#[derive(Clone, Debug, Default)]
pub struct MediaInfo {
    pub active: bool,
    pub title: String,
    pub artist: String,
    pub app_name: String,
    pub playing: bool,
    /// Seconds.
    pub position: f32,
    pub duration: f32,
    pub can_prev: bool,
    pub can_play: bool,
    pub can_next: bool,
}

/// A world clock's local time and its label ("今天 +1小时").
#[derive(Clone, Debug)]
pub struct CityClock {
    pub name: String,
    pub time: WTime,
    pub when: String,
}

/// Everything the widget faces may show.
#[derive(Clone)]
pub struct WidgetWorld {
    pub now: WTime,
    /// 0 = Monday .. 6 = Sunday.
    pub weekday: i32,
    pub english: bool,
    /// The local time zone's first city (the clock widgets' caption).
    pub city: String,
    pub lunar: Option<ChineseCalendar>,
    pub status: SystemStatus,
    /// CPU, memory and disk in use, 0..1.
    pub cpu: f32,
    pub memory: f32,
    pub disk: f32,
    pub memory_gb: f64,
    pub memory_total_gb: f64,
    pub disk_free_gb: f64,
    pub weather: Weather,
    pub bluetooth: Vec<BluetoothBattery>,
    pub bluetooth_read: bool,
    pub network: NetworkSnapshot,
    pub media: Option<MediaInfo>,
    pub media_art: Option<Arc<Pixmap>>,
    pub media_tint: Option<Rgba>,
    pub media_bars: [f32; 5],
    pub shelf: Option<Vec<ShelfItem>>,
    /// Per-widget chosen folders, keyed by `shelf_folder_key(path)`.
    pub shelf_folders: HashMap<String, Vec<ShelfItem>>,
    pub shelf_read: bool,
}

impl Default for WidgetWorld {
    fn default() -> Self {
        let now = tz::now_local();
        Self {
            now,
            weekday: now.weekday(),
            english: false,
            city: String::new(),
            lunar: None,
            status: SystemStatus::default(),
            cpu: 0.0,
            memory: 0.0,
            disk: 0.0,
            memory_gb: 0.0,
            memory_total_gb: 0.0,
            disk_free_gb: 0.0,
            weather: Weather::default(),
            bluetooth: Vec::new(),
            bluetooth_read: false,
            network: NetworkSnapshot::default(),
            media: None,
            media_art: None,
            media_tint: None,
            media_bars: [0.0; 5],
            shelf: None,
            shelf_folders: HashMap::new(),
            shelf_read: false,
        }
    }
}

impl WidgetWorld {
    /// The time in a world city and how far it is from local time.
    pub fn city_clock(&self, name: &str) -> Option<CityClock> {
        let time = tz::city_time(name)?;
        let canon = tz::canonical_city(name);
        let display = if self.english {
            canon
        } else {
            match canon.as_str() {
                "Beijing" => "北京".to_string(),
                "Shanghai" => "上海".to_string(),
                "Hong Kong" => "香港".to_string(),
                "Taipei" => "台北".to_string(),
                "Tokyo" => "东京".to_string(),
                "Seoul" => "首尔".to_string(),
                "Singapore" => "新加坡".to_string(),
                "Bangkok" => "曼谷".to_string(),
                "New Delhi" => "新德里".to_string(),
                "Dubai" => "迪拜".to_string(),
                "Moscow" => "莫斯科".to_string(),
                "Istanbul" => "伊斯坦布尔".to_string(),
                "Cairo" => "开罗".to_string(),
                "Johannesburg" => "约翰内斯堡".to_string(),
                "Berlin" => "柏林".to_string(),
                "Paris" => "巴黎".to_string(),
                "London" => "伦敦".to_string(),
                "São Paulo" => "圣保罗".to_string(),
                "New York" => "纽约".to_string(),
                "Toronto" => "多伦多".to_string(),
                "Chicago" => "芝加哥".to_string(),
                "Denver" => "丹佛".to_string(),
                "Los Angeles" => "洛杉矶".to_string(),
                "Vancouver" => "温哥华".to_string(),
                "Anchorage" => "安克雷奇".to_string(),
                "Honolulu" => "檀香山".to_string(),
                "Sydney" => "悉尼".to_string(),
                "Melbourne" => "墨尔本".to_string(),
                "Auckland" => "奥克兰".to_string(),
                other => other.to_string(),
            }
        };
        Some(CityClock {
            name: display,
            time,
            when: tz::city_when(&time, &self.now, self.english),
        })
    }
}

/// Whether the clock widgets show a world list at this size.
pub fn has_world_clocks(kind: WidgetKind, size: WidgetSize) -> bool {
    size != WidgetSize::Small && (kind == WidgetKind::Clock || kind == WidgetKind::Digital)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_refits_and_keeps_saved_cells() {
        let mut items = vec![
            WidgetGridSlot { size: WidgetSize::Medium, saved_col: 0, saved_row: 0, ..Default::default() },
            WidgetGridSlot { size: WidgetSize::Medium, saved_col: 2, saved_row: 0, ..Default::default() },
            WidgetGridSlot { size: WidgetSize::Small, saved_col: 3, saved_row: 1, ..Default::default() },
        ];
        refit_grid(&mut items, 4, 2);
        assert_eq!((items[0].col, items[0].row), (0, 0));
        assert_eq!((items[2].col, items[2].row), (3, 1));
        assert!(items.iter().all(|i| !i.overflow_hidden));
        // Narrow display: the medium at col 2 moves, the small keeps its saved cell if it fits.
        refit_grid(&mut items, 2, 2);
        assert_eq!((items[0].col, items[0].row), (0, 0));
        assert!(items[2].overflow_hidden);
        // Restoring the display brings the saved cells back.
        refit_grid(&mut items, 4, 2);
        assert_eq!((items[1].col, items[1].row), (2, 0));
        assert_eq!((items[2].col, items[2].row), (3, 1));
    }

    #[test]
    fn default_layout_matches_atrium_desktop() {
        let lay = default_layout();
        assert_eq!(lay.len(), 6);
        assert!(lay.iter().all(|w| w.kind.supports(w.size)));
        let mut seen = std::collections::HashSet::new();
        for w in &lay {
            for c in w.col..w.col + w.size.cols() {
                for r in w.row..w.row + w.size.rows() {
                    assert!(seen.insert((c, r)), "cell {c},{r} used twice");
                }
            }
        }
    }

    #[test]
    fn pal_polarity_flips_ink() {
        let dark = Pal::for_ink(1.0);
        assert!(dark.text.r > 0.9 && dark.text.a > 0.9 && dark.icon_light);
        let light = Pal::for_ink(0.0);
        assert!(light.text.r < 0.2 && !light.icon_light);
        let mid = Pal::for_ink(0.5);
        assert!(mid.text.r > 0.4 && mid.text.r < 0.65 && mid.text.a > 0.85);
    }
}
