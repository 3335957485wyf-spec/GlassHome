//! Persistent settings.
//!
//! Stored as JSON in `%LOCALAPPDATA%\GlassHome\config.json`. Writes are
//! atomic (temp file + `MoveFileExW`), and every value is clamped on load so a
//! hand-edited file can never feed garbage into the renderer.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const SCHEMA: u32 = 3;

/// Maximum number of apps pinned to the dock.
pub const DOCK_MAX: usize = 30;
/// Maximum slots rendered on the Dock: pinned apps (up to `DOCK_MAX`) plus
/// temporary tiles for unpinned running applications.
pub const DOCK_DISPLAY_MAX: usize = 48;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum SizePreset {
    Small,
    Normal,
    Large,
}

impl SizePreset {
    pub const ALL: [SizePreset; 3] = [SizePreset::Small, SizePreset::Normal, SizePreset::Large];
    /// Uniform layout zoom applied to every logical dimension.
    pub fn zoom(self) -> f32 {
        match self {
            SizePreset::Small => 0.88,
            SizePreset::Normal => 1.0,
            SizePreset::Large => 1.12,
        }
    }
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(1)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    Auto,
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::Auto, ThemeMode::Light, ThemeMode::Dark];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }
}

/// How the floating top status bar is shown.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum TopBarMode {
    /// Always visible on the desktop layer (covered by normal app windows).
    #[default]
    Desktop,
    /// Always visible above normal application windows.
    Topmost,
    /// Hidden above the top edge until the pointer approaches it.
    AutoHide,
}

impl TopBarMode {
    pub const ALL: [TopBarMode; 3] = [
        TopBarMode::Desktop,
        TopBarMode::Topmost,
        TopBarMode::AutoHide,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&m| m == self).unwrap_or(0)
    }
}

/// How the top status bar behaves while a fullscreen / maximised app is
/// covering the work area.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum TopBarFullscreenMode {
    /// Keep the bar above fullscreen apps (overlays their top strip).
    Overlay,
    /// Hide the bar above the top edge in fullscreen; slide it out when the
    /// pointer reaches the top of the screen.
    #[default]
    AutoHide,
    /// Reserve a top strip in the desktop work area like the Windows taskbar,
    /// so maximised / snapped / fullscreen-to-work-area apps stop below it.
    /// Apps that ignore the work area fall back to the top-edge reveal.
    Reserve,
    /// Keep the bar visible above fullscreen apps (like Overlay) *and* reserve
    /// the top work-area strip at the same time, so maximised windows dock
    /// right below it and never cover it.
    Docked,
}

impl TopBarFullscreenMode {
    pub const ALL: [TopBarFullscreenMode; 4] = [
        TopBarFullscreenMode::Overlay,
        TopBarFullscreenMode::AutoHide,
        TopBarFullscreenMode::Reserve,
        TopBarFullscreenMode::Docked,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&m| m == self).unwrap_or(0)
    }
}

/// Where the pointer reveals a hidden (auto-hide / fullscreen) top status bar.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum TopBarTrigger {
    /// Legacy behaviour: the whole top screen row reveals the bar.
    Edge,
    /// Top-left screen corner (short dwell so window chrome clicks do not trigger it).
    Left,
    /// Top-right screen corner (short dwell).
    #[default]
    Right,
    /// Either top corner (short dwell).
    Both,
}

impl TopBarTrigger {
    pub const ALL: [TopBarTrigger; 4] = [
        TopBarTrigger::Edge,
        TopBarTrigger::Left,
        TopBarTrigger::Right,
        TopBarTrigger::Both,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&t| t == self).unwrap_or(2)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum GlassStyle {
    /// Old `aurora` configs migrate here: the aurora effect was removed.
    #[serde(alias = "aurora")]
    Crystal,
    Mist,
}

impl GlassStyle {
    pub const ALL: [GlassStyle; 2] = [GlassStyle::Crystal, GlassStyle::Mist];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }
}

/// The small function widgets that can be laid out in the dock's right-hand
/// capsule. Their order is user-configurable in the Dock settings page.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum DockWidget {
    /// Opens the app library and pins a new app.
    Add,
    /// Retired control-center button kept only so older config files still
    /// deserialize.
    Control,
    /// Retired standalone media widget button kept only so older config files
    /// still deserialize.
    Media,
    /// Historical variant kept only so older config files still deserialize.
    Desktop,
    /// Historical variant kept only so older config files still deserialize.
    Bin,
    /// Historical variant kept only so older config files still deserialize.
    Settings,
}

/// Number of active dock function widgets.
pub const DOCK_WIDGET_COUNT: usize = 1;

impl DockWidget {
    /// The widgets that actually appear in the dock capsule.
    pub const ACTIVE: [DockWidget; DOCK_WIDGET_COUNT] = [DockWidget::Add];
    /// All variants (including retired ones kept for config compatibility).
    pub const ALL: [DockWidget; 6] = [
        DockWidget::Add,
        DockWidget::Control,
        DockWidget::Media,
        DockWidget::Desktop,
        DockWidget::Bin,
        DockWidget::Settings,
    ];
    pub fn index(self) -> usize {
        Self::ACTIVE.iter().position(|&w| w == self).unwrap_or(0)
    }
    pub fn is_active(self) -> bool {
        Self::ACTIVE.contains(&self)
    }
}

pub fn default_dock_widgets() -> Vec<DockWidget> {
    DockWidget::ACTIVE.to_vec()
}

/// Normalises any saved widget list to the active widgets, once each, keeping
/// the user's order and dropping retired entries.
pub fn normalize_dock_widgets(order: &[DockWidget]) -> Vec<DockWidget> {
    let mut out: Vec<DockWidget> = Vec::with_capacity(DOCK_WIDGET_COUNT);
    for &w in order {
        if w.is_active() && out.len() < DOCK_WIDGET_COUNT && !out.contains(&w) {
            out.push(w);
        }
    }
    for w in DockWidget::ACTIVE {
        if !out.contains(&w) {
            out.push(w);
        }
    }
    out
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Accent {
    Blue,
    Violet,
    Mint,
    Peach,
    Amber,
    Lime,
}

impl Accent {
    pub const ALL: [Accent; 6] = [
        Accent::Blue,
        Accent::Violet,
        Accent::Mint,
        Accent::Peach,
        Accent::Amber,
        Accent::Lime,
    ];
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&s| s == self).unwrap_or(0)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Auto,
    Zh,
    En,
}

/// One app pinned to the dock. `target` is a file path, a `.lnk`, a shell
/// target (`shell:RecycleBinFolder`, `::{CLSID}`), a protocol (`ms-settings:`)
/// or the built-in `rg:console` action.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DockItemCfg {
    pub target: String,
    /// Custom display name; `None` = derive from the target (localized names
    /// for shell targets, file stem otherwise).
    #[serde(default)]
    pub name: Option<String>,
}

impl DockItemCfg {
    pub fn new(target: impl Into<String>, name: Option<String>) -> Self {
        Self {
            target: target.into(),
            name,
        }
    }
}

pub fn default_dock_items() -> Vec<DockItemCfg> {
    // Settings is intentionally not a Dock item: it lives in the top Control
    // Center, the tray menu and the recycle-card menu.
    vec![
        DockItemCfg::new("shell:RecycleBinFolder", None),
        DockItemCfg::new("shell:MyComputerFolder", None),
    ]
}

fn default_dock_bottom() -> f32 {
    10.0
}
fn default_widget_bottom() -> f32 {
    crate::widgets::MARGIN
}

pub const MATERIAL_RANGE: (f32, f32) = (0.0, 1.0);
pub const BLUR_RANGE: (f32, f32) = (0.0, 48.0);
pub const CORNER_RANGE: (f32, f32) = (10.0, 44.0);
pub const REFRACTION_RANGE: (f32, f32) = (0.0, 1.0);
/// Logical icon edge of the dock, in pixels.
pub const DOCK_ICON_RANGE: (f32, f32) = (32.0, 56.0);
/// Hover magnification strength of the dock, 0..2 (0%..200%).
pub const DOCK_MAGNIFY_RANGE: (f32, f32) = (0.0, 2.0);
/// Corner radius of the dock glass bar in logical pixels.
pub const DOCK_CORNER_RANGE: (f32, f32) = (0.0, 32.0);
/// Desktop widget size scale (1.0 = 160 DIP cell, everything inside scales).
pub const WIDGET_SCALE_RANGE: (f32, f32) = (0.75, 1.30);
/// Desktop widget corner radius in logical pixels.
pub const WIDGET_CORNER_RANGE: (f32, f32) = (8.0, 32.0);
/// Distance from the desktop-widget grid's bottom edge to the work-area
/// bottom, in logical pixels (0 = flush with the work area, default 24).
pub const WIDGET_BOTTOM_RANGE: (f32, f32) = (0.0, 320.0);
/// Distance from the revealed Dock body's bottom edge to the work-area
/// bottom, in logical pixels.
pub const DOCK_BOTTOM_RANGE: (f32, f32) = (0.0, 120.0);
/// Top status bar corner radius in logical pixels (half of its 42 px height
/// at maximum = full capsule). Material density behaves exactly like the
/// other glass surfaces (0..1, same range and shader path as Dock/widgets).
pub const TOPBAR_CORNER_RANGE: (f32, f32) = (8.0, 21.0);

/// Largest corner radius the dock can actually draw for a given icon size:
/// half of the bar's height (`icon + 24`), capped at the slider maximum.
fn default_top_bar() -> bool {
    true
}

fn default_true() -> bool {
    true
}

fn default_top_bar_corner() -> f32 {
    21.0
}

fn default_top_bar_blur() -> f32 {
    15.0
}

pub fn dock_max_corner(icon: f32) -> f32 {
    ((icon.clamp(DOCK_ICON_RANGE.0, DOCK_ICON_RANGE.1) + 24.0) * 0.5).min(DOCK_CORNER_RANGE.1)
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub schema: u32,
    /// Card position in logical (96-dpi) virtual-screen pixels.
    pub x: Option<f32>,
    pub y: Option<f32>,
    /// Console window position in logical virtual-screen pixels.
    pub console_x: Option<f32>,
    pub console_y: Option<f32>,
    pub size: SizePreset,
    pub theme: ThemeMode,
    pub glass: GlassStyle,
    pub accent: Accent,
    /// 0..1 — how dense and frosted the glass body is.
    pub material: f32,
    /// Logical pixels, 0..48.
    pub blur: f32,
    /// Corner radius in logical pixels (`CORNER_RANGE`).
    pub corner: f32,
    /// 0..1 — edge lensing strength.
    pub refraction: f32,
    /// Rich motion (springs, bounce, stagger). Off = near-instant transitions.
    pub motion: bool,
    /// Keep the backdrop live while the card is still.
    pub live: bool,
    /// Kept for config compatibility; widgets are always visible in captures.
    pub capture_visible: bool,
    pub topmost: bool,
    pub autostart: bool,
    /// Show the reusable glass Dock on the desktop.
    pub dock: bool,
    /// Where the recycle widget is snapped relative to the dock:
    /// -1 = left, 0 = free-floating, 1 = right, 2 = above the dock.
    #[serde(default)]
    pub card_snap: i8,
    /// Number of pinned side bubbles that sit between the dock and the
    /// recycle bubble on its snapped side (0 = adjacent to the dock, equal
    /// to the side count = outermost; new side bubbles append after it).
    #[serde(default)]
    pub card_side_before: u16,
    /// Left-to-right order of the dock's small function widgets.
    #[serde(default = "default_dock_widgets")]
    pub dock_widgets: Vec<DockWidget>,
    /// Apps pinned to the dock (max `DOCK_MAX`).
    pub dock_items: Vec<DockItemCfg>,
    /// Dock icon size in logical pixels (`DOCK_ICON_RANGE`).
    pub dock_icon: f32,
    /// Hover magnification strength (`DOCK_MAGNIFY_RANGE`).
    pub dock_magnify: f32,
    /// Corner radius of the dock bar in logical pixels (`DOCK_CORNER_RANGE`).
    pub dock_corner: f32,
    /// 0..1 — how dense and frosted the dock glass body is.
    #[serde(default)]
    pub dock_material: f32,
    /// Gap between the revealed dock body bottom and the work-area bottom
    /// (`DOCK_BOTTOM_RANGE`, logical px).
    #[serde(default = "default_dock_bottom")]
    pub dock_bottom: f32,
    /// Blur radius of the Dock's glass backdrop (`BLUR_RANGE`, logical px),
    /// independent from the recycle card's `blur`.
    #[serde(default)]
    pub dock_blur: f32,
    /// Show the app-name bubble while hovering a dock icon.
    pub dock_labels: bool,
    /// Slide the dock away until the pointer approaches its screen edge.
    pub dock_autohide: bool,
    /// Keep the dock above normal windows. Off = the dock lives at desktop
    /// level (still above the wallpaper, covered by app windows like icons).
    pub dock_topmost: bool,
    /// Hide the custom Dock while a fullscreen app is active; revealing it
    /// requires moving the pointer to the bottom edge.
    #[serde(default = "default_true")]
    pub dock_fullscreen_autohide: bool,
    /// Show the floating top status bar (clock, weather, system, foreground
    /// window). It sits below the Windows taskbar on the desktop layer.
    #[serde(default = "default_top_bar")]
    pub top_bar: bool,
    /// Display mode of the top status bar.
    #[serde(default)]
    pub top_bar_mode: TopBarMode,
    /// 0..1 — how dense and frosted the top status bar glass body is. Uses the
    /// same glass pipeline and range as the card/Dock/widgets, tuned independently.
    #[serde(default)]
    pub top_bar_material: f32,
    /// Corner radius of the top status bar in logical pixels.
    #[serde(default = "default_top_bar_corner")]
    pub top_bar_corner: f32,
    /// Blur radius of the top status bar's glass backdrop (`BLUR_RANGE`).
    #[serde(default = "default_top_bar_blur")]
    pub top_bar_blur: f32,
    /// Fullscreen behaviour of the top status bar.
    #[serde(default)]
    pub top_bar_fullscreen_mode: TopBarFullscreenMode,
    /// Pointer hot zone that reveals a hidden top status bar.
    #[serde(default)]
    pub top_bar_trigger: TopBarTrigger,
    /// Status bar items (system-tray style controls).
    #[serde(default = "default_true")]
    pub status_start: bool,
    /// Atrium-style Launchpad button (opens the application library).
    #[serde(default = "default_true")]
    pub status_launchpad: bool,
    #[serde(default = "default_true")]
    pub status_search: bool,
    #[serde(default = "default_true")]
    pub status_weather: bool,
    #[serde(default = "default_true")]
    pub status_task: bool,
    #[serde(default = "default_true")]
    pub status_system: bool,
    #[serde(default = "default_true")]
    pub status_wifi: bool,
    #[serde(default = "default_true")]
    pub status_bluetooth: bool,
    #[serde(default = "default_true")]
    pub status_battery: bool,
    #[serde(default = "default_true")]
    pub status_media: bool,
    #[serde(default = "default_true")]
    pub status_tray: bool,
    #[serde(default = "default_true")]
    pub status_notifications: bool,
    #[serde(default = "default_true")]
    pub status_control: bool,
    /// Theme-coloured accent rim around glass surfaces (recycle card, desktop
    /// widgets, Dock bubbles). Default on; switch off for neutral glass.
    #[serde(default = "default_true")]
    pub glass_accent_rim: bool,
    /// Hide the native Windows taskbar while the custom Dock is enabled.
    #[serde(default)]
    pub hide_win_taskbar: bool,
    /// Foreground scheduling ("Stage Manager"): show unpinned running apps in
    /// the Dock and enable the Alt+` window switcher.
    #[serde(default = "default_true")]
    pub front_schedule: bool,
    /// Show Dock activity/notification badges (progress / completed tasks).
    #[serde(default = "default_true")]
    pub show_notifications: bool,
    pub language: Lang,
    /// Atrium-style desktop widgets on the desktop layer.
    pub widgets: Vec<crate::widgets::WidgetCfg>,
    /// Show the desktop widgets.
    pub widgets_on: bool,
    /// Desktop widget size scale (`WIDGET_SCALE_RANGE`), 1.0 = 160 DIP cell.
    pub widget_scale: f32,
    /// Desktop widget corner radius in logical pixels (`WIDGET_CORNER_RANGE`).
    pub widget_corner: f32,
    /// 0..1 — how dense and frosted the desktop widgets' glass body is.
    #[serde(default)]
    pub widget_material: f32,
    /// Distance from the desktop widget grid's bottom edge to the work-area
    /// bottom (`WIDGET_BOTTOM_RANGE`, logical px; default matches MARGIN).
    #[serde(default = "default_widget_bottom")]
    pub widget_bottom: f32,
    /// Blur radius of desktop widgets' glass backdrops (`BLUR_RANGE`), kept
    /// independent from the recycle card's `blur`.
    #[serde(default)]
    pub widget_blur: f32,
    /// Widgets dragged onto the dock: they float above the dock bar as small
    /// glass bubbles (a circle, or a capsule for the music widget).
    #[serde(default)]
    pub dock_pinned: Vec<crate::widgets::WidgetCfg>,
    /// App library category order (persisted category keys, e.g. "all").
    #[serde(default)]
    pub launcher_cat_order: Vec<String>,
    /// App library custom category names, indexed by `AppCategory::index`
    /// (empty string = use the localized default).
    #[serde(default)]
    pub launcher_cat_names: Vec<String>,
    /// App library custom application order (launch targets).
    #[serde(default)]
    pub launcher_app_order: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            x: None,
            y: None,
            console_x: None,
            console_y: None,
            size: SizePreset::Normal,
            theme: ThemeMode::Auto,
            glass: GlassStyle::Crystal,
            accent: Accent::Blue,
            // Classic 4.16 look: clear glass, no backdrop blur, full lensing.
            material: 0.0,
            blur: 0.0,
            corner: 29.0,
            refraction: 1.0,
            motion: true,
            live: true,
            capture_visible: true,
            topmost: false,
            autostart: false,
            dock: false,
            card_snap: 0,
            card_side_before: 0,
            dock_widgets: default_dock_widgets(),
            dock_items: default_dock_items(),
            dock_icon: 40.0,
            dock_magnify: 0.5,
            dock_corner: 24.0,
            dock_material: 0.0,
            dock_bottom: default_dock_bottom(),
            dock_blur: 0.0,
            dock_labels: true,
            dock_autohide: false,
            dock_topmost: false,
            dock_fullscreen_autohide: true,
            top_bar: true,
            top_bar_mode: TopBarMode::Desktop,
            top_bar_material: 0.0,
            top_bar_corner: 21.0,
            top_bar_blur: 15.0,
            top_bar_fullscreen_mode: TopBarFullscreenMode::AutoHide,
            top_bar_trigger: TopBarTrigger::Right,
            status_start: true,
            status_launchpad: true,
            status_search: true,
            status_weather: true,
            status_task: true,
            status_system: true,
            status_wifi: true,
            status_bluetooth: true,
            status_battery: true,
            status_media: true,
            status_tray: true,
            status_notifications: true,
            status_control: true,
            glass_accent_rim: true,
            hide_win_taskbar: false,
            front_schedule: true,
            show_notifications: true,
            language: Lang::Auto,
            widgets: crate::widgets::default_layout(),
            widgets_on: true,
            widget_scale: 1.0,
            widget_corner: crate::widgets::RADIUS,
            widget_material: 0.0,
            widget_bottom: default_widget_bottom(),
            widget_blur: 0.0,
            dock_pinned: Vec::new(),
            launcher_cat_order: crate::render::launcher::AppCategory::ALL
                .iter()
                .map(|c| c.key().to_string())
                .collect(),
            launcher_cat_names: vec![String::new(); crate::render::launcher::AppCategory::COUNT],
            launcher_app_order: Vec::new(),
        }
    }
}

impl Settings {
    pub fn sanitise(&mut self) {
        fn clamp_finite(v: &mut f32, lo: f32, hi: f32) {
            if !v.is_finite() {
                *v = lo;
            }
            *v = v.clamp(lo, hi);
        }
        self.schema = SCHEMA;
        clamp_finite(&mut self.material, MATERIAL_RANGE.0, MATERIAL_RANGE.1);
        clamp_finite(&mut self.blur, BLUR_RANGE.0, BLUR_RANGE.1);
        clamp_finite(&mut self.corner, CORNER_RANGE.0, CORNER_RANGE.1);
        clamp_finite(&mut self.refraction, REFRACTION_RANGE.0, REFRACTION_RANGE.1);
        clamp_finite(&mut self.dock_icon, DOCK_ICON_RANGE.0, DOCK_ICON_RANGE.1);
        clamp_finite(&mut self.dock_magnify, DOCK_MAGNIFY_RANGE.0, DOCK_MAGNIFY_RANGE.1);
        clamp_finite(&mut self.dock_corner, DOCK_CORNER_RANGE.0, DOCK_CORNER_RANGE.1);
        clamp_finite(&mut self.dock_material, MATERIAL_RANGE.0, MATERIAL_RANGE.1);
        clamp_finite(&mut self.dock_bottom, DOCK_BOTTOM_RANGE.0, DOCK_BOTTOM_RANGE.1);
        clamp_finite(&mut self.dock_blur, BLUR_RANGE.0, BLUR_RANGE.1);
        clamp_finite(&mut self.top_bar_material, MATERIAL_RANGE.0, MATERIAL_RANGE.1);
        clamp_finite(&mut self.top_bar_corner, TOPBAR_CORNER_RANGE.0, TOPBAR_CORNER_RANGE.1);
        clamp_finite(&mut self.top_bar_blur, BLUR_RANGE.0, BLUR_RANGE.1);
        // A capsule corner can never exceed half the dock's height
        // (`icon + 24`), so the stored value always equals what is drawn.
        self.dock_corner = self.dock_corner.min(dock_max_corner(self.dock_icon));
        self.card_snap = self.card_snap.clamp(-1, 2);
        self.dock_widgets = normalize_dock_widgets(&self.dock_widgets);
        // The glass widgets are always visible in screenshots / recordings.
        self.capture_visible = true;
        if let Some(x) = self.x {
            if !x.is_finite() {
                self.x = None;
            }
        }
        if let Some(y) = self.y {
            if !y.is_finite() {
                self.y = None;
            }
        }
        // Dock items: trim, drop blanks, de-duplicate and cap the list.
        let mut seen: Vec<String> = Vec::new();
        let mut items: Vec<DockItemCfg> = Vec::new();
        for mut it in std::mem::take(&mut self.dock_items) {
            it.target = it.target.trim().to_string();
            if it.target.is_empty() {
                continue;
            }
            let name = it
                .name
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty());
            it.name = name;
            let key = it.target.to_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            items.push(it);
            if items.len() == DOCK_MAX {
                break;
            }
        }
        self.dock_items = items;
        clamp_finite(&mut self.widget_scale, WIDGET_SCALE_RANGE.0, WIDGET_SCALE_RANGE.1);
        clamp_finite(&mut self.widget_corner, WIDGET_CORNER_RANGE.0, WIDGET_CORNER_RANGE.1);
        clamp_finite(&mut self.widget_material, MATERIAL_RANGE.0, MATERIAL_RANGE.1);
        clamp_finite(&mut self.widget_bottom, WIDGET_BOTTOM_RANGE.0, WIDGET_BOTTOM_RANGE.1);
        clamp_finite(&mut self.widget_blur, BLUR_RANGE.0, BLUR_RANGE.1);
        // Desktop widgets: cap the count, keep a supported size and sane cells.
        fn tidy_widget(w: &mut crate::widgets::WidgetCfg) {
            if !w.kind.supports(w.size) {
                w.size = w.kind.default_size();
            }
            w.col = w.col.clamp(0, 63);
            w.row = w.row.clamp(0, 63);
            w.dock_side = w.dock_side.clamp(-1, 1);
            w.content.items.truncate(200);
            if w.content.text.chars().count() > 20_000 {
                w.content.text = w.content.text.chars().take(20_000).collect();
            }
        }
        let max = crate::widgets::MAX_WIDGETS;
        // Desktop + dock-pinned widgets share the fixed target pool.
        self.widgets.truncate(max);
        self.dock_pinned.truncate(max);
        let dock_room = max.saturating_sub(self.widgets.len());
        self.dock_pinned.truncate(dock_room);
        for w in &mut self.widgets {
            tidy_widget(w);
        }
        for w in &mut self.dock_pinned {
            tidy_widget(w);
        }
        for v in [&mut self.console_x, &mut self.console_y] {
            if let Some(c) = v {
                if !c.is_finite() {
                    *v = None;
                }
            }
        }
        // Launcher customisation: canonical category order, fixed-length
        // trimmed custom names, and a de-duplicated, trimmed app order.
        self.launcher_cat_order =
            crate::render::launcher::canonical_cat_order(&self.launcher_cat_order)
                .into_iter()
                .map(|c| c.key().to_string())
                .collect();
        let n_cats = crate::render::launcher::AppCategory::COUNT;
        self.launcher_cat_names.truncate(n_cats);
        self.launcher_cat_names.resize(n_cats, String::new());
        for name in &mut self.launcher_cat_names {
            *name = name.trim().chars().take(20).collect();
        }
        let mut seen = Vec::new();
        let mut order = Vec::new();
        for t in std::mem::take(&mut self.launcher_app_order) {
            let t = t.trim().to_string();
            if t.is_empty() || t.chars().count() > 1024 {
                continue;
            }
            let key = t.to_lowercase();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            order.push(t);
            if order.len() >= 512 {
                break;
            }
        }
        self.launcher_app_order = order;
    }

    /// All dock widgets in their configured left-to-right order.
    pub fn dock_widget_order(&self) -> [DockWidget; DOCK_WIDGET_COUNT] {
        let v = normalize_dock_widgets(&self.dock_widgets);
        std::array::from_fn(|i| v[i])
    }

    pub fn load(path: &std::path::Path) -> Self {
        let txt = std::fs::read_to_string(path).ok();
        let parsed = txt
            .as_deref()
            .and_then(|t| serde_json::from_str::<Settings>(t).ok());
        let raw = txt
            .as_deref()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());
        // A schema bump means the look was redesigned: start fresh from defaults.
        let mut s = match parsed {
            Some(p) if p.schema == SCHEMA => p,
            _ => Settings::default(),
        };
        // Older configs had one global blur for every glass surface. Keep
        // the previous look on first upgrade by seeding the new per-group
        // values from the old blur when those keys are absent.
        if let Some(obj) = raw.as_ref().and_then(|v| v.as_object()) {
            if !obj.contains_key("dock_blur") {
                s.dock_blur = s.blur;
            }
            if !obj.contains_key("widget_blur") {
                s.widget_blur = s.blur;
            }
            if !obj.contains_key("card_side_before") && s.card_snap.abs() == 1 {
                let side = s.card_snap.signum();
                s.card_side_before = s
                    .dock_pinned
                    .iter()
                    .filter(|w| w.dock_side.signum() == side)
                    .count() as u16;
            }
        }
        s.sanitise();
        s
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        let body = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, body)?;
        crate::sys::replace_file(&tmp, path)?;
        Ok(())
    }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("GlassHome")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn log_path() -> PathBuf {
    data_dir().join("glasshome.log")
}

/// One-time migration from the old `RecycleGlass` data folder: keeps the
/// user's pinned apps/widgets/theme, copies the weather cache, and removes
/// the old settings shortcuts from the Dock (settings now lives outside it).
pub fn migrate_legacy_data() {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let old = base.join("RecycleGlass");
    let new = data_dir();
    let new_cfg = new.join("config.json");
    if new_cfg.exists() || !old.join("config.json").exists() {
        return;
    }
    let _ = std::fs::create_dir_all(&new);
    for name in ["config.json", "widget_weather.json"] {
        let src = old.join(name);
        if src.exists() {
            let _ = std::fs::copy(&src, new.join(name));
        }
    }
    if new_cfg.exists() {
        let mut s = Settings::load(&new_cfg);
        s.dock_items.retain(|it| {
            !it.target.eq_ignore_ascii_case("ms-settings:")
                && !it.target.eq_ignore_ascii_case("rg:console")
        });
        let _ = s.save(&new_cfg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_in_range() {
        let mut s = Settings::default();
        let before = s.clone();
        s.sanitise();
        assert_eq!(s, before);
    }

    #[test]
    fn launcher_customisation_is_sanitised() {
        let mut s = Settings {
            launcher_cat_order: vec![
                "games".into(),
                "all".into(),
                "games".into(),
                " unknown ".into(),
            ],
            launcher_cat_names: vec!["  聊天  ".into(); 12],
            launcher_app_order: vec![
                "  C:\\a.lnk ".into(),
                "c:\\A.lnk".into(),
                "".into(),
            ],
            ..Default::default()
        };
        s.sanitise();
        assert_eq!(s.launcher_cat_order.len(), 9);
        assert_eq!(s.launcher_cat_order[0], "games");
        assert_eq!(s.launcher_cat_order[1], "all");
        assert_eq!(s.launcher_cat_names.len(), 9);
        assert_eq!(s.launcher_cat_names[0], "聊天");
        assert_eq!(s.launcher_app_order, vec!["C:\\a.lnk"]);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.launcher_cat_order, s.launcher_cat_order);
        assert_eq!(back.launcher_cat_names, s.launcher_cat_names);
        assert_eq!(back.launcher_app_order, s.launcher_app_order);
    }

    #[test]
    fn garbage_values_are_clamped() {
        let mut s = Settings {
            blur: f32::NAN,
            material: 9.0,
            corner: -5.0,
            x: Some(f32::INFINITY),
            ..Default::default()
        };
        s.sanitise();
        assert_eq!(s.blur, BLUR_RANGE.0);
        assert_eq!(s.material, 1.0);
        assert_eq!(s.corner, CORNER_RANGE.0);
        assert!(s.x.is_none());
    }

    #[test]
    fn round_trips_through_json() {
        let s = Settings {
            accent: Accent::Violet,
            glass: GlassStyle::Mist,
            blur: 31.5,
            ..Default::default()
        };
        let txt = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&txt).unwrap();
        assert_eq!(s, back);
        // Legacy `aurora` configs migrate to crystal now that the effect is gone.
        let legacy_txt = txt.replace("\"mist\"", "\"aurora\"");
        let legacy: Settings = serde_json::from_str(&legacy_txt).unwrap();
        assert_eq!(legacy.glass, GlassStyle::Crystal);
    }

    #[test]
    fn materials_and_dock_pinned_sanitise() {
        use crate::widgets::{WidgetCfg, WidgetKind, WidgetSize};
        let mut s = Settings {
            dock_material: 2.5,
            widget_material: -1.0,
            ..Default::default()
        };
        s.sanitise();
        assert_eq!(s.dock_material, 1.0);
        assert_eq!(s.widget_material, 0.0);
        // Desktop + dock-pinned widgets share the fixed target pool.
        for _ in 0..(crate::widgets::MAX_WIDGETS + 4) {
            s.dock_pinned
                .push(WidgetCfg::new(WidgetKind::Weather, WidgetSize::Small, 0, 0));
        }
        s.sanitise();
        assert_eq!(s.widgets.len() + s.dock_pinned.len(), crate::widgets::MAX_WIDGETS);
        assert!(s.dock_pinned.len() >= 4);
        let txt = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&txt).unwrap();
        assert_eq!(s.dock_pinned, back.dock_pinned);
        assert_eq!(back.widget_material, s.widget_material);
    }
}
