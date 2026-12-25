//! Application controller: owns the desktop widgets (recycle card, dock), the
//! control console, the animation state, the bin state machine and the frame
//! loop. Input, worker events and the frame timer all funnel into [`App::tick`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateRectRgn, CreateSolidBrush, DeleteObject, SetBkColor, SetTextColor,
    SetWindowRgn, ValidateRect, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FF_DONTCARE, FW_NORMAL, HBRUSH, HFONT,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Ole::{IDropTarget, OleInitialize, RevokeDragDrop};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, SetFocus, VK_DOWN, VK_ESCAPE, VK_LBUTTON, VK_LEFT, VK_RETURN,
    VK_RIGHT, VK_RBUTTON, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::anim::Spring;
use crate::config::{
    config_path, Accent, DockItemCfg, GlassStyle, Settings, SizePreset, ThemeMode, TopBarFullscreenMode,
    TopBarMode, TopBarTrigger,
    DOCK_DISPLAY_MAX, DOCK_MAX, DOCK_WIDGET_COUNT,
};
use crate::gfx::brand::BrandMark;
use crate::gfx::canvas::{composite_over, pixmap_to_bgra};
use crate::gfx::gpu::grabber::WM_GRAB_READY;
use crate::gfx::gpu::present::Presenter;
use crate::gfx::gpu::sys::{GpuBackdrop, GpuSys, Pump, WidgetGpu};
use crate::gfx::resample::IconImage;
use crate::gfx::text::TextSystem;
use crate::glass::capture::{work_area_near, Capturer, Plane};
use crate::glass::unblend::{remove_self, SelfLayer, UnblendScratch};
use crate::glass::worker::{
    Target, Worker, TARGET_CARD, TARGET_DESKTOP_BASE, TARGET_DOCK, TARGET_STATUS,
    WM_PLANES_READY,
};
use crate::i18n::{format_size, Tr};
use crate::render::card::{
    self, Backdrop, CardPhase, CardStyle, CardView, ToastKind, ToastView, CAP_MARGIN, CARD_H,
    CARD_W,
};
use crate::render::console::{self, ConsoleFx, ConsoleHit, ConsoleView};
use crate::render::dock::{self, DockView};
use crate::render::control_center::{
    self, ControlCenterData, ControlHit, ControlLayout,
};
use crate::render::dock_preview;
use crate::render::launcher::{self, EntryRef, LauncherView};
use crate::render::live_glass::{LiveGlass, LiveGlassConfig};
use crate::render::menu::{self, MenuIcon, MenuItem};
use crate::render::start_menu::{self, StartApp, StartHit};
use crate::render::status_bar::{self, TopBarData, TopBarHit};
use crate::render::top_panels::{self, PanelData, PanelHit, PanelKind, PanelNotice};
use crate::render::tray_panel;
use crate::render::window_switcher::{self, SwitcherData, SwitcherItem, SwitcherLayout};
use crate::render::{blur_sigma, BlurCache};
use crate::sys::appicon;
use crate::sys::dnd::{self, DropShared};
use crate::sys::icon::make_icon;
use crate::sys::media::Media;
use crate::sys::quick_actions;
use crate::sys::shell;
use crate::sys::startup;
use crate::sys::tray::{Tray, TrayCmd, WM_TRAY};
use crate::sys::tray_icons::{self, TrayAppEntry};
use crate::sys::lunar::ChineseCalendar;
use crate::sys::shelf::{self, ShelfItem, ShelfPin};
use crate::sys::stacking;
use crate::sys::sysmon::{self, BluetoothBattery};
use crate::sys::tz;
use crate::sys::weather;
use crate::sys::win::{
    self, LayeredSurface, CARD_CLASS, CONSOLE_CLASS, DESKTOP_WIDGET_CLASS, DOCK_CLASS,
    EDIT_HOST_CLASS, HINT_CLASS, LAUNCHER_CLASS, MENU_CLASS, OWNER_CLASS, PREVIEW_CLASS,
    CONTROL_CLASS, STACK_HELPER_CLASS, START_CLASS, STATUS_CLASS, SWITCHER_CLASS, TOP_PANEL_CLASS,
    TRAY_PANEL_CLASS, Z_NOTOPMOST, Z_TOPMOST,
};
use crate::sys::window_list::{self, WindowInfo, WindowSnapshot, WindowWatcher};
use crate::widgets::canvas::Canvas;
use crate::widgets::{
    self, faces, faces_extra, photos, MediaInfo, Pal, Reminder, WidgetCfg, WidgetContent, WidgetHit,
    WidgetKind, WidgetSize, WidgetWorld,
};
use crate::theme::ThemeAnim;

const TIMER_TICK: usize = 1;
const WM_APP_EVENT: u32 = WM_APP + 2;
const WM_APP_TICK: u32 = WM_APP + 3;
/// One-tick-at-a-time coalescing for the frame driver.
static TICK_POSTED: AtomicBool = AtomicBool::new(false);
static TICK_RUNNING: AtomicBool = AtomicBool::new(false);
/// Messages the native search EDIT (or the launcher itself) posts to the
/// launcher window: 1 close, 2 launch selected, 3 move selection (wp = delta),
/// 4 scroll rows (wp = rows).
const WM_APP_LAUNCHER: u32 = WM_APP + 12;
const EN_CHANGE: u32 = 0x0300;
const TICK_MS: u32 = 8;
/// Surface alpha of the glass widgets. Below 1 so the capture thread can solve
/// the desktop back out of a grab that includes the widgets themselves: the
/// lower the alpha, the less 8-bit quantisation noise gets amplified.
const GLASS_ALPHA: f32 = 0.80;
/// Seconds for a popup's fade-in / fade-out (linear progress, smoothstep eased).
const POPUP_FADE_SECS: f32 = 0.22;
/// How long the pointer must rest on one Dock icon before its hover preview
/// opens (or switches to that app), so sweeping across the icons never
/// flashes preview cards.
const DOCK_PREVIEW_DWELL: Duration = Duration::from_millis(170);
/// Grace period after leaving the Dock icons before the card fades out, so
/// crossing the narrow gaps between icons does not hide and re-show it.
const DOCK_PREVIEW_LEAVE: Duration = Duration::from_millis(140);

#[derive(Clone, Debug)]
enum Event {
    Bin { count: u64, size: u64 },
    EmptyDone(bool),
    RecycleDone { ok: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Btn {
    Open,
    Empty,
    More,
    Cancel,
    Delete,
}

struct ToastState {
    text: String,
    kind: ToastKind,
    age: f32,
    dur: f32,
    vis: Spring,
}

/// One entry in the status-bar notification center (background task
/// completion / Glass Home actions).
#[derive(Clone, Debug)]
struct AppNotification {
    title: String,
    body: String,
    time: String,
    read: bool,
}

/// A layered widget/console window together with its pixmaps and last surface.
struct Win {
    hwnd: HWND,
    surface: LayeredSurface,
    pix: Pixmap,
    ui_pix: Pixmap,
    snap: Option<Arc<Vec<u32>>>,
    pos: (i32, i32),
    size: (u32, u32),
    /// DirectComposition swap chain of a glass widget on the GPU path.
    gpu: Option<Presenter>,
}

impl Win {
    fn attach(hwnd: HWND, ww: u32, wh: u32) -> Option<Self> {
        let surface = LayeredSurface::new(hwnd, ww as usize, wh as usize)?;
        let pix = Pixmap::new(ww, wh)?;
        let ui_pix = Pixmap::new(ww, wh)?;
        Some(Self {
            hwnd,
            surface,
            pix,
            ui_pix,
            snap: None,
            pos: (0, 0),
            size: (ww, wh),
            gpu: None,
        })
    }

    /// Switches the window to DirectComposition presentation and releases the
    /// layered-window GDI DIB + its BGRA staging buffer (0 until the CPU
    /// fallback ever presents through the composition swap chain).
    fn attach_gpu(&mut self, presenter: Presenter) {
        self.gpu = Some(presenter);
        let opacity = self.surface.opacity;
        self.surface = LayeredSurface::empty();
        self.surface.opacity = opacity;
        self.snap = None;
    }

    /// Window-level opacity for fade animations (GPU compositions use the
    /// visual's opacity; layered fallbacks update SourceConstantAlpha).
    fn set_opacity(&mut self, opacity: f32) {
        let o = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if let Some(gpu) = &self.gpu {
            gpu.set_opacity(o);
            self.surface.opacity = o;
            return;
        }
        if (self.surface.opacity - o).abs() < 0.001 {
            return;
        }
        let (x, y) = self.pos;
        let snap = self.surface.present_scaled(&self.pix, x, y, true, o);
        if let Some(snap) = snap {
            self.snap = Some(Arc::new(snap));
        }
    }

    fn resize(&mut self, ww: u32, wh: u32) -> bool {
        let (Some(p), Some(u)) = (Pixmap::new(ww, wh), Pixmap::new(ww, wh)) else {
            return false;
        };
        if self.gpu.is_some() {
            // Composition windows render through DirectComposition; keep the
            // layered surface empty instead of reallocating a DIB per resize.
            let opacity = self.surface.opacity;
            self.surface = LayeredSurface::empty();
            self.surface.opacity = opacity;
        } else if !self.surface.resize(ww as usize, wh as usize) {
            return false;
        }
        if let Some(gpu) = &mut self.gpu {
            if let Err(e) = gpu.resize(ww, wh) {
                Self::log_present_error(e);
            }
        }
        self.pix = p;
        self.ui_pix = u;
        self.size = (ww, wh);
        true
    }

    fn present(&mut self) -> Option<Arc<Vec<u32>>> {
        if self.gpu.is_some() {
            // Composition window: a CPU-rendered frame (the CPU glass pipeline
            // after the GPU path gave up) goes straight into the swap chain.
            if let Err(e) = self.present_composition() {
                Self::log_present_error(e);
            }
            return None;
        }
        // Always keep a snapshot of the uploaded surface: the capture thread
        // needs it to un-blend the widget out of screen grabs.
        let snap = self
            .surface
            .present(&self.pix, self.pos.0, self.pos.1, true)
            .map(Arc::new);
        if snap.is_some() {
            self.snap = snap.clone();
        }
        snap
    }

    /// Composition window: uploads the CPU-rendered frame into the swap chain.
    /// No snapshot is kept — on the CPU pipeline these windows are excluded
    /// from screen captures, so there is nothing to un-blend.
    fn present_composition(&mut self) -> Result<(), String> {
        let gpu = self.gpu.as_mut().ok_or("no composition presenter")?;
        let (w, h) = (self.pix.width(), self.pix.height());
        if w == 0 || h == 0 {
            return Ok(());
        }
        pixmap_to_bgra(&self.pix, &mut self.surface.bgra);
        gpu.present_bgra(w, h, &self.surface.bgra)
    }

    /// Composition window: presents an already composited GPU frame.
    fn gpu_present(&mut self, src: &ID3D11Texture2D) -> Result<(), String> {
        self.gpu.as_mut().ok_or("no composition presenter")?.present(src)
    }

    /// Presents failing on the CPU fallback path have nowhere left to go:
    /// log them, but not once per frame.
    fn log_present_error(e: String) {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_multiple_of(60) {
            crate::log_info!("gpu present failed (#{n}): {e}");
        }
    }

    /// Fused composite + upload for the settings window: `ui_pix` over `base`.
    /// The settings window is not a capture target, so it never needs the
    /// un-blend snapshot (skipping it saves a 5 MB allocation + copy per frame).
    fn present_over(&mut self, base: &Pixmap) -> Option<Arc<Vec<u32>>> {
        let snap = self
            .surface
            .present_over(base, &self.ui_pix, self.pos.0, self.pos.1, false)
            .map(Arc::new);
        if snap.is_some() {
            self.snap = snap.clone();
        }
        snap
    }
}

struct CardAnims {
    intro: Spring,
    hover: Spring,
    h_more: Spring,
    h_open: Spring,
    h_empty: Spring,
    h_cancel: Spring,
    h_delete: Spring,
    p_more: Spring,
    p_open: Spring,
    p_empty: Spring,
    p_cancel: Spring,
    p_delete: Spring,
    confirm: Spring,
    drop: Spring,
    busy: Spring,
    card_scale: Spring,
    tilt: Spring,
    chip_lift: Spring,
    chip_scale: Spring,
    chip_px: Spring,
    chip_py: Spring,
    shake: Spring,
    lag_x: Spring,
    lag_y: Spring,
    ripple_t: f32,
    ripple_active: bool,
    roll_t: f32,
    roll_active: bool,
}

impl CardAnims {
    fn new() -> Self {
        Self {
            intro: Spring::gentle(0.0),
            hover: Spring::snappy(0.0),
            h_more: Spring::snappy(0.0),
            h_open: Spring::snappy(0.0),
            h_empty: Spring::snappy(0.0),
            h_cancel: Spring::snappy(0.0),
            h_delete: Spring::snappy(0.0),
            p_more: Spring::stiff(0.0),
            p_open: Spring::stiff(0.0),
            p_empty: Spring::stiff(0.0),
            p_cancel: Spring::stiff(0.0),
            p_delete: Spring::stiff(0.0),
            confirm: Spring::snappy(0.0),
            drop: Spring::snappy(0.0),
            busy: Spring::gentle(0.0),
            card_scale: Spring::bouncy(1.0),
            tilt: Spring::bouncy(0.0),
            chip_lift: Spring::snappy(0.0),
            chip_scale: Spring::bouncy(1.0),
            chip_px: Spring::gentle(0.0),
            chip_py: Spring::gentle(0.0),
            shake: Spring::new(0.0, 700.0, 22.0),
            lag_x: Spring::gentle(0.0),
            lag_y: Spring::gentle(0.0),
            ripple_t: 2.0,
            ripple_active: false,
            roll_t: 1.0,
            roll_active: false,
        }
    }

    fn springs(&mut self) -> [&mut Spring; 23] {
        [
            &mut self.intro,
            &mut self.hover,
            &mut self.h_more,
            &mut self.h_open,
            &mut self.h_empty,
            &mut self.h_cancel,
            &mut self.h_delete,
            &mut self.p_more,
            &mut self.p_open,
            &mut self.p_empty,
            &mut self.p_cancel,
            &mut self.p_delete,
            &mut self.confirm,
            &mut self.drop,
            &mut self.busy,
            &mut self.card_scale,
            &mut self.tilt,
            &mut self.chip_lift,
            &mut self.chip_scale,
            &mut self.chip_px,
            &mut self.chip_py,
            &mut self.shake,
            &mut self.lag_x,
        ]
    }

    fn step(&mut self, dt: f32) {
        for s in self.springs() {
            s.step(dt);
        }
        self.lag_y.step(dt);
        if self.ripple_active {
            self.ripple_t += dt / 0.8;
            if self.ripple_t >= 1.0 {
                self.ripple_active = false;
            }
        }
        if self.roll_active {
            self.roll_t += dt / 0.34;
            if self.roll_t >= 1.0 {
                self.roll_active = false;
            }
        }
    }

    fn active(&self) -> bool {
        let mut me = Self {
            intro: self.intro,
            hover: self.hover,
            h_more: self.h_more,
            h_open: self.h_open,
            h_empty: self.h_empty,
            h_cancel: self.h_cancel,
            h_delete: self.h_delete,
            p_more: self.p_more,
            p_open: self.p_open,
            p_empty: self.p_empty,
            p_cancel: self.p_cancel,
            p_delete: self.p_delete,
            confirm: self.confirm,
            drop: self.drop,
            busy: self.busy,
            card_scale: self.card_scale,
            tilt: self.tilt,
            chip_lift: self.chip_lift,
            chip_scale: self.chip_scale,
            chip_px: self.chip_px,
            chip_py: self.chip_py,
            shake: self.shake,
            lag_x: self.lag_x,
            lag_y: self.lag_y,
            ripple_t: 2.0,
            ripple_active: self.ripple_active,
            roll_t: 1.0,
            roll_active: self.roll_active,
        };
        me.springs().iter().any(|s| s.active())
            || me.lag_y.active()
            || self.ripple_active
            || self.roll_active
    }
}

struct ConsoleAnims {
    intro: Spring,
    page_t: Spring,
    h_close: Spring,
    p_close: Spring,
    h_min: Spring,
    p_min: Spring,
    h_nav: [Spring; console::NAV_COUNT],
    toggle: [Spring; console::TOGGLE_COUNT],
    h_toggle: [Spring; console::TOGGLE_COUNT],
    size_t: Spring,
    theme_t: Spring,
    swatch_t: Spring,
    h_swatch: [Spring; 6],
    style_t: Spring,
    h_style: [Spring; console::STYLE_N],
    status_toggle: [Spring; console::STATUS_TOGGLE_COUNT],
    h_status_toggle: [Spring; console::STATUS_TOGGLE_COUNT],
    trigger_t: Spring,
    slider: [Spring; console::SLIDER_COUNT],
    h_slider: [Spring; console::SLIDER_COUNT],
    dock_slider: [Spring; console::DOCK_SLIDER_COUNT],
    h_dock_slider: [Spring; console::DOCK_SLIDER_COUNT],
    desk_slider: [Spring; console::DESK_SLIDER_COUNT],
    h_desk_slider: [Spring; console::DESK_SLIDER_COUNT],
    top_bar_slider: [Spring; console::TOPBAR_SLIDER_COUNT],
    h_top_bar_slider: [Spring; console::TOPBAR_SLIDER_COUNT],
    dock_toggle: [Spring; 5],
    h_dock_toggle: [Spring; 5],
    top_bar_mode_t: Spring,
    top_bar_fs_t: Spring,
    h_tile: [Spring; DOCK_MAX + 1],
    h_remove: [Spring; DOCK_MAX],
    h_reset: Spring,
    h_cfg: Spring,
}

impl ConsoleAnims {
    fn new(s: &Settings) -> Self {
        Self {
            intro: Spring::gentle(0.0),
            page_t: Spring::snappy(1.0),
            h_close: Spring::snappy(0.0),
            p_close: Spring::stiff(0.0),
            h_min: Spring::snappy(0.0),
            p_min: Spring::stiff(0.0),
            h_nav: std::array::from_fn(|_| Spring::snappy(0.0)),
            toggle: std::array::from_fn(|i| {
                Spring::snappy(if console::toggle_bool(s, i) { 1.0 } else { 0.0 })
            }),
            h_toggle: std::array::from_fn(|_| Spring::snappy(0.0)),
            size_t: Spring::snappy(s.size.index() as f32),
            theme_t: Spring::snappy(s.theme.index() as f32),
            swatch_t: Spring::snappy(s.accent.index() as f32),
            h_swatch: std::array::from_fn(|_| Spring::snappy(0.0)),
            style_t: Spring::snappy(s.glass.index() as f32),
            h_style: std::array::from_fn(|_| Spring::snappy(0.0)),
            status_toggle: std::array::from_fn(|i| {
                Spring::snappy(if console::status_toggle_bool(s, i) { 1.0 } else { 0.0 })
            }),
            h_status_toggle: std::array::from_fn(|_| Spring::snappy(0.0)),
            trigger_t: Spring::snappy(s.top_bar_trigger.index() as f32),
            slider: std::array::from_fn(|i| Spring::gentle(console::slider_norm(s, i))),
            h_slider: std::array::from_fn(|_| Spring::snappy(0.0)),
            dock_slider: std::array::from_fn(|i| {
                Spring::gentle(console::dock_slider_norm(s, i))
            }),
            h_dock_slider: std::array::from_fn(|_| Spring::snappy(0.0)),
            desk_slider: std::array::from_fn(|i| Spring::gentle(console::desk_slider_norm(s, i))),
            h_desk_slider: std::array::from_fn(|_| Spring::snappy(0.0)),
            top_bar_slider: std::array::from_fn(|i| {
                Spring::gentle(console::top_bar_slider_norm(s, i))
            }),
            h_top_bar_slider: std::array::from_fn(|_| Spring::snappy(0.0)),
            dock_toggle: std::array::from_fn(|i| {
                Spring::snappy(if console::dock_toggle_bool(s, i) { 1.0 } else { 0.0 })
            }),
            h_dock_toggle: std::array::from_fn(|_| Spring::snappy(0.0)),
            top_bar_mode_t: Spring::snappy(s.top_bar_mode.index() as f32),
            top_bar_fs_t: Spring::snappy(s.top_bar_fullscreen_mode.index() as f32),
            h_tile: std::array::from_fn(|_| Spring::snappy(0.0)),
            h_remove: std::array::from_fn(|_| Spring::snappy(0.0)),
            h_reset: Spring::snappy(0.0),
            h_cfg: Spring::snappy(0.0),
        }
    }

    fn all(&mut self) -> Vec<&mut Spring> {
        let mut v: Vec<&mut Spring> = vec![
            &mut self.intro,
            &mut self.page_t,
            &mut self.h_close,
            &mut self.p_close,
            &mut self.h_min,
            &mut self.p_min,
            &mut self.size_t,
            &mut self.theme_t,
            &mut self.swatch_t,
            &mut self.style_t,
            &mut self.h_reset,
            &mut self.h_cfg,
        ];
        v.extend(self.h_nav.iter_mut());
        v.extend(self.toggle.iter_mut());
        v.extend(self.h_toggle.iter_mut());
        v.extend(self.h_swatch.iter_mut());
        v.extend(self.h_style.iter_mut());
        v.extend(self.status_toggle.iter_mut());
        v.extend(self.h_status_toggle.iter_mut());
        v.push(&mut self.trigger_t);
        v.extend(self.slider.iter_mut());
        v.extend(self.h_slider.iter_mut());
        v.extend(self.dock_slider.iter_mut());
        v.extend(self.h_dock_slider.iter_mut());
        v.extend(self.desk_slider.iter_mut());
        v.extend(self.h_desk_slider.iter_mut());
        v.extend(self.top_bar_slider.iter_mut());
        v.extend(self.h_top_bar_slider.iter_mut());
        v.extend(self.dock_toggle.iter_mut());
        v.extend(self.h_dock_toggle.iter_mut());
        v.push(&mut self.top_bar_mode_t);
        v.push(&mut self.top_bar_fs_t);
        v.extend(self.h_tile.iter_mut());
        v.extend(self.h_remove.iter_mut());
        v
    }

    /// Steps every spring; returns true while anything is still moving.
    fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for s in self.all() {
            s.step(dt);
            moving |= s.active();
        }
        moving
    }

    fn fx(&self, _time: f32) -> ConsoleFx {
        ConsoleFx {
            intro: self.intro.value.clamp(0.0, 1.0),
            page_t: self.page_t.value.clamp(0.0, 1.0),
            h_close: self.h_close.value.clamp(0.0, 1.0),
            p_close: self.p_close.value.clamp(0.0, 1.0),
            h_min: self.h_min.value.clamp(0.0, 1.0),
            p_min: self.p_min.value.clamp(0.0, 1.0),
            h_nav: std::array::from_fn(|i| self.h_nav[i].value.clamp(0.0, 1.0)),
            toggle: std::array::from_fn(|i| self.toggle[i].value.clamp(0.0, 1.0)),
            h_toggle: std::array::from_fn(|i| self.h_toggle[i].value.clamp(0.0, 1.0)),
            size_t: self.size_t.value,
            theme_t: self.theme_t.value,
            swatch_t: self.swatch_t.value,
            h_swatch: std::array::from_fn(|i| self.h_swatch[i].value.clamp(0.0, 1.0)),
            style_t: self.style_t.value,
            h_style: std::array::from_fn(|i| self.h_style[i].value.clamp(0.0, 1.0)),
            status_toggle: std::array::from_fn(|i| self.status_toggle[i].value.clamp(0.0, 1.0)),
            h_status_toggle: std::array::from_fn(|i| {
                self.h_status_toggle[i].value.clamp(0.0, 1.0)
            }),
            trigger_t: self.trigger_t.value,
            slider: std::array::from_fn(|i| self.slider[i].value),
            h_slider: std::array::from_fn(|i| self.h_slider[i].value.clamp(0.0, 1.0)),
            dock_slider: std::array::from_fn(|i| self.dock_slider[i].value),
            h_dock_slider: std::array::from_fn(|i| self.h_dock_slider[i].value.clamp(0.0, 1.0)),
            desk_slider: std::array::from_fn(|i| self.desk_slider[i].value),
            h_desk_slider: std::array::from_fn(|i| self.h_desk_slider[i].value.clamp(0.0, 1.0)),
            top_bar_slider: std::array::from_fn(|i| self.top_bar_slider[i].value),
            h_top_bar_slider: std::array::from_fn(|i| {
                self.h_top_bar_slider[i].value.clamp(0.0, 1.0)
            }),
            dock_toggle: std::array::from_fn(|i| self.dock_toggle[i].value.clamp(0.0, 1.0)),
            h_dock_toggle: std::array::from_fn(|i| self.h_dock_toggle[i].value.clamp(0.0, 1.0)),
            top_bar_mode_t: self.top_bar_mode_t.value,
            top_bar_fs_t: self.top_bar_fs_t.value,
            h_tile: std::array::from_fn(|i| self.h_tile[i].value.clamp(0.0, 1.0)),
            h_remove: std::array::from_fn(|i| self.h_remove[i].value.clamp(0.0, 1.0)),
            h_reset: self.h_reset.value.clamp(0.0, 1.0),
            h_cfg: self.h_cfg.value.clamp(0.0, 1.0),
        }
    }
}
struct ConsoleState {
    win: Win,
    base_pix: Pixmap,
    anims: ConsoleAnims,
    page: usize,
    dock_page: usize,
    studio_tab: usize,
    hover: ConsoleHit,
    pressed: ConsoleHit,
    slider_active: Option<usize>,
    /// Selected widget kind in the dedicated widget gallery page.
    widget_sel: usize,
    base_dirty: bool,
    ui_need: bool,
    /// Pace hover / spring repaints of the settings window to ~60 fps instead
    /// of repainting the 1380x1080 layered surface on every 8 ms tick.
    last_present: Instant,
}

struct DockAnims {
    intro: Spring,
    hover: [Spring; DOCK_DISPLAY_MAX],
    press: [Spring; DOCK_DISPLAY_MAX],
    /// Function-zone widgets, indexed by `DockWidget::index`.
    fn_hover: [Spring; DOCK_WIDGET_COUNT],
    fn_press: [Spring; DOCK_WIDGET_COUNT],
    drop_hint: Spring,
    hide: Spring,
    bounce: [Spring; DOCK_DISPLAY_MAX],
}

impl DockAnims {
    fn new() -> Self {
        Self {
            intro: Spring::gentle(0.0),
            hover: std::array::from_fn(|_| Spring::snappy(0.0)),
            press: std::array::from_fn(|_| Spring::stiff(0.0)),
            fn_hover: std::array::from_fn(|_| Spring::snappy(0.0)),
            fn_press: std::array::from_fn(|_| Spring::stiff(0.0)),
            drop_hint: Spring::snappy(0.0),
            // Quicker than the old gentle glide so revealing the Dock from
            // the fullscreen bottom edge (or auto-hide) feels immediate.
            hide: Spring::new(0.0, 480.0, 36.0),
            // Under-damped so a launch hops up and settles with one small
            // rebound — a playful "I heard you" acknowledgement.
            bounce: std::array::from_fn(|_| Spring::new(0.0, 520.0, 25.0)),
        }
    }

    fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for s in self
            .hover
            .iter_mut()
            .chain(self.press.iter_mut())
            .chain(self.fn_hover.iter_mut())
            .chain(self.fn_press.iter_mut())
            .chain(self.bounce.iter_mut())
            .chain([
                &mut self.drop_hint,
                &mut self.hide,
                &mut self.intro,
            ])
        {
            s.step(dt);
            moving |= s.active();
        }
        moving
    }

    fn active(&self) -> bool {
        self.hover.iter().any(|s| s.active())
            || self.press.iter().any(|s| s.active())
            || self.fn_hover.iter().any(|s| s.active())
            || self.fn_press.iter().any(|s| s.active())
            || self.bounce.iter().any(|s| s.active())
            || self.drop_hint.active()
            || self.hide.active()
            || self.intro.active()
    }
}

/// Pointer drag state while reordering dock icons.
struct DockDrag {
    from: usize,
    start_cursor: (i32, i32),
    active: bool,
    dx: f32,
}

struct DockState {
    win: Win,
    anims: DockAnims,
    hover_idx: Option<usize>,
    /// Hovered function button (0 = app library).
    hover_fn: Option<usize>,
    pressed: Option<usize>,
    /// Pressed function button (0 = app library).
    pressed_fn: Option<usize>,
    drag: Option<DockDrag>,
    drop_shared: dnd::DropState,
    _drop_target: Option<IDropTarget>,
    closing: bool,
    ui_need: bool,
    /// Aurora glass animation is due this tick (glass-only repaint, UI stays
    /// cached): lets the Aurora ribbons flow smoothly while hovered.
    glass_need: bool,
    /// True while the pointer is over the Dock window (updated by
    /// `step_dock_anims`); drives the hover-only Aurora animation.
    pointer_in: bool,
    /// Current WS_EX_TRANSPARENT state: true while the pointer is outside the
    /// dock capsule so the transparent headroom above it passes clicks through.
    click_through: bool,
    /// Window region currently limited to the capsule body while not hovered
    /// (full window restored during hover for magnified icons / name label).
    region_limited: bool,
    region_key: u64,
    plane_gen: u64,
    /// Running-app flags per slot (from the process watcher).
    running: [bool; DOCK_DISPLAY_MAX],
    /// Activity/notification badge per slot: 0 none, 1 progress, 2 done.
    activity: [u8; DOCK_DISPLAY_MAX],
    /// Dock slot whose app owns the current foreground window.
    foreground: Option<usize>,
    /// Temporary pill text above the dock (e.g. icon size while wheeling).
    hint: Option<(String, Instant)>,
    /// Cached glass-only frame. The glass does not depend on the hover /
    /// press / bounce springs (those only move the UI layer), so during a
    /// magnification animation only the cheap UI pass has to run: the cached
    /// glass is copied back instead of re-running the full per-pixel shader.
    glass: Option<Pixmap>,
    glass_key: u64,
    /// Last presented dock frame (paces hover animation paints at ~60 fps).
    last_frame: Instant,
}

/// Shared state for the background window-thumbnail worker used by the Dock
/// hover preview. Capture runs off the UI thread (PrintWindow can block).
struct PreviewCapture {
    token: AtomicU64,
    active: AtomicBool,
    version: AtomicU64,
    windows: Mutex<Vec<isize>>,
    cache: Mutex<HashMap<isize, (Instant, Pixmap)>>,
}

struct DockPreviewState {
    win: Win,
    item: usize,
    rows: Vec<(isize, [f32; 4])>,
    seen_version: u64,
    hover: Option<usize>,
    last_render: Instant,
    fade: f32,
    closing: bool,
    /// Hidden between two hovered Dock icons and kept for an instant reuse
    /// (destroying and recreating the layered window on every switch flashed).
    parked: bool,
}

/// Dedicated top-bar popup (weather, system occupancy, battery, calendar or
/// media) opened by clicking a block on the top status bar.
struct TopPanelState {
    win: Win,
    kind: PanelKind,
    data: PanelData,
    hover: PanelHit,
    max_width: f32,
    last_sec: Option<Instant>,
    fade: f32,
    closing: bool,
}

/// Global Control Center popup opened from the top status bar.
struct ControlCenterState {
    win: Win,
    data: ControlCenterData,
    layout: ControlLayout,
    hover: ControlHit,
    pressed: Option<ControlHit>,
    active_slider: Option<ControlHit>,
    max_width: f32,
    max_height: f32,
    last_sec: Option<Instant>,
    fade: f32,
    closing: bool,
    /// Live backdrop worker (real-time blurred desktop + cached glass tiles).
    live: Option<LiveGlass>,
    glass_base: Option<Pixmap>,
    ink_pol: f32,
    /// Window has been shown at opacity 0 and fade-in may start.
    shown: bool,
    live_key: u64,
    live_started: Instant,
}

/// Floating glass panel listing the hidden (overflow) tray applications.
struct TrayPanelState {
    win: Win,
    entries: Vec<TrayAppEntry>,
    layout: tray_panel::TrayLayout,
    hover: Option<usize>,
    live: Option<LiveGlass>,
    glass_base: Option<Pixmap>,
    ink_pol: f32,
    shown: bool,
    hidden_widgets: Vec<HWND>,
    fade: f32,
    closing: bool,
}

/// Lightweight snapshot for the Start menu's bottom capsule.
struct NetStartInfo {
    wifi_connected: bool,
    battery_pct: Option<i32>,
    battery_charging: bool,
}

struct StartScrollDrag {
    start_y: f32,
    start_scroll: f32,
    last_y: f32,
    last_t: Instant,
    active: bool,
}

/// Atrium-style custom Start menu: a glass panel + bottom capsule window,
/// with a native EDIT overlay for IME-friendly search.
struct StartMenuState {
    hwnd: HWND,
    edit: HWND,
    edit_font: HFONT,
    edit_brush: HBRUSH,
    win: Win,
    apps: Vec<StartApp>,
    icons: HashMap<String, Option<IconImage>>,
    view: start_menu::StartView,
    layout: start_menu::StartLayout,
    /// Live backdrop worker (real-time blurred desktop + cached glass layer).
    live: Option<LiveGlass>,
    glass_base: Option<Pixmap>,
    ink_pol: f32,
    /// First glass frame arrived and the window has been shown/focused.
    shown: bool,
    closing: bool,
    fade: f32,
    dirty: bool,
    scroll_vel: f32,
    scroll_target: f32,
    drag: Option<StartScrollDrag>,
    /// Widget/card windows we hid because they intersect the panel (GDI
    /// screen capture cannot see GPU composition surfaces); restored on close.
    hidden_widgets: Vec<HWND>,
}


/// Transient window switcher overlay (Alt+`; Windows Alt+Tab stays native).
struct SwitcherState {
    win: Win,
    data: SwitcherData,
    layout: SwitcherLayout,
    hwnds: Vec<isize>,
    prev_fg: Option<isize>,
    fade: f32,
    closing: bool,
}

const HOTKEY_SWITCHER: i32 = 0x5201;
/// MOD_ALT | MOD_NOREPEAT.
const HOTKEY_MODS: u32 = 0x0001 | 0x4000;
/// VK_OEM_3 = backtick / tilde key.
const HOTKEY_VK: u32 = 0xC0;

/// FNV-style mix used to key the dock glass cache.
fn key_mix(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x0000_0100_0000_01B3);
}

fn key_mix_f32(h: &mut u64, v: f32) {
    key_mix(h, v.to_bits() as u64);
}

fn key_mix_rgba(h: &mut u64, c: crate::color::Rgba) {
    key_mix_f32(h, c.r);
    key_mix_f32(h, c.g);
    key_mix_f32(h, c.b);
    key_mix_f32(h, c.a);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuAction {
    OpenBin,
    EmptyBin,
    Settings,
    Exit,
    DockOpen(usize),
    DockAdd,
    DockRemove(usize),
    DockHide,
    DockReveal(usize),
    DockToggleTopmost,
    DockToggleAutohide,
    DockCloseWindows(usize),
    DockPinExtra(usize),
    WindowActivate(isize),
    WindowClose(isize),
    ToggleTopBar,
    SetTopBarMode(TopBarMode),
    ToggleHideTaskbar,
    WidgetSize(usize, WidgetSize),
    WidgetPhotoFolder(usize),
    WidgetPhotoFile(usize),
    WidgetOpenPhoto(usize),
    WidgetToggleNames(usize),
    WidgetOpenDesktop,
    WidgetCities(usize, usize),
    WidgetSetCity(usize, usize, &'static str),
    WidgetShelfChooseFolder(usize),
    WidgetShelfUseDesktop(usize),
    WidgetShelfOpenFolder(usize),
    WidgetShelfSetView(usize, bool),
    WidgetShelfSetSort(usize, u8),
    WidgetShelfSetFilter(usize, &'static str),
    WidgetShelfOpenSelected(usize),
    WidgetShelfOpenWith(usize),
    WidgetShelfOpenNotepad(usize),
    WidgetShelfRevealSelected(usize),
    WidgetShelfCompress(usize, &'static str),
    WidgetShelfCopyNames(usize),
    WidgetShelfCreateShortcut(usize),
    WidgetShelfRename(usize),
    WidgetShelfMoveToDesktop(usize),
    WidgetShelfOpenTerminal(usize),
    WidgetShelfSelectAll(usize),
    WidgetShelfClearSelection(usize),
    WidgetShelfCopySelected(usize, bool),
    WidgetShelfCopyPath(usize),
    WidgetShelfPaste(usize),
    WidgetShelfDeleteSelected(usize),
    WidgetShelfPropertiesSelected(usize),
    WidgetShelfRefresh,
    WidgetMusic(i32),
    WidgetAddMenu,
    WidgetAdd(WidgetKind),
    WidgetRemove(usize),
    /// Snap the desktop widget with this config index onto the dock.
    WidgetPin(usize),
    /// Move the dock-pinned widget with this slot back onto the desktop.
    WidgetUnpin(usize),
    /// Remove the dock-pinned widget with this slot.
    WidgetRemovePinned(usize),
    /// Actions of the hidden-tray panel's right-click menu (target stored in
    /// `App::tray_menu_target`).
    TrayOpen,
    TrayToggleDock,
    TrayReveal,
    TrayExit,
    /// Actions of the app library's tile context menu (target stored in
    /// `App::launcher_menu_idx`).
    LauncherOpen,
    LauncherTogglePin,
    LauncherReveal,
    LauncherRunAdmin,
    LauncherCopyPath,
}

/// Pushes one actionable menu row with an explicit action index.
fn menu_push(
    items: &mut Vec<MenuItem>,
    actions: &mut Vec<MenuAction>,
    item: MenuItem,
    action: MenuAction,
) {
    let idx = actions.len();
    actions.push(action);
    items.push(item.with_action(idx));
}

/// The custom flat popup menu (widget / dock right-click).
struct MenuState {
    hwnd: HWND,
    surface: LayeredSurface,
    pix: Pixmap,
    /// Current window top-left (shifts left when a submenu opens leftwards).
    pos: (i32, i32),
    /// Root panel top-left; stays fixed while submenus open/close.
    root_pos: (i32, i32),
    size: (u32, u32),
    items: Vec<MenuItem>,
    actions: Vec<MenuAction>,
    hover: Option<usize>,
    sub_open: Option<usize>,
    sub_hover: Option<usize>,
    sub_left: bool,
    fade: f32,
    closing: bool,
    /// Render with the Windows 11 style (solid rounded card, no row icons).
    system_style: bool,
}

struct LauncherApp {
    name: String,
    target: String,
    cat: launcher::AppCategory,
}

/// Active pointer gesture inside the app library.
enum LauncherDrag {
    /// Pressing on the grid: scrolls once the pointer moves past a threshold,
    /// otherwise it is a click on the tile under the release point.
    Content {
        start_y: f32,
        start_scroll: f32,
        last_y: f32,
        last_t: Instant,
        active: bool,
    },
    /// Dragging the scrollbar thumb (`grab_dy` = pointer offset inside it).
    Thumb { grab_dy: f32 },
    /// Pressing / dragging a category chip: a click filters, a horizontal
    /// drag reorders the chip strip live.
    Cat {
        cat: launcher::AppCategory,
        start_x: f32,
        active: bool,
    },
    /// Pressing / dragging an application tile: a click launches / pins, a
    /// drag reorders the app list live; a mostly-vertical drag falls back to
    /// scrolling the grid like before.
    Tile {
        app_target: String,
        view_idx: usize,
        start_x: f32,
        start_y: f32,
        start_scroll: f32,
        last_y: f32,
        last_t: Instant,
        active: bool,
    },
}

struct LauncherRename {
    cat: launcher::AppCategory,
    text: String,
}

/// The dock's app library panel (rounded card + native search EDIT).
struct LauncherState {
    hwnd: HWND,
    edit: HWND,
    edit_font: HFONT,
    edit_brush: HBRUSH,
    surface: LayeredSurface,
    pix: Pixmap,
    pos: (i32, i32),
    size: (u32, u32),
    apps: Vec<LauncherApp>,
    icons: HashMap<String, Option<IconImage>>,
    /// Icons extracted by the background loader thread (target, icon).
    icon_rx: Receiver<(String, Option<IconImage>)>,
    query: String,
    filtered: Vec<usize>,
    /// Active auto-category filter chip.
    cat: launcher::AppCategory,
    selected: usize,
    scroll: f32,
    /// Kinetic scroll: velocity (px/s) and the offset the damped spring
    /// glides toward; the spring keeps velocity across retargets so flicking
    /// the wheel several notches in a row scrolls continuously with inertia.
    scroll_vel: f32,
    scroll_target: f32,
    drag: Option<LauncherDrag>,
    hover: Option<usize>,
    hover_pin: bool,
    hover_close: bool,
    hover_browse: bool,
    hover_cat: Option<launcher::AppCategory>,
    /// User category order + effective names (indexed by `AppCategory::index`).
    cat_order: Vec<launcher::AppCategory>,
    cat_names: Vec<String>,
    chips: Vec<(launcher::AppCategory, launcher::R4)>,
    /// Active inline category rename.
    rename: Option<LauncherRename>,
    /// Currently dragged chip (accent highlight).
    drag_cat: Option<launcher::AppCategory>,
    /// Currently dragged tile (view index, accent highlight).
    drag_tile: Option<usize>,
    last_cat_click: Option<(launcher::AppCategory, Instant)>,
    active_once: bool,
    /// Entrance / exit spring (0 = hidden, 1 = open).
    anim: Spring,
    closing: bool,
    edit_shown: bool,
    /// Cached chrome / grid / label layers of the panel.
    cache: launcher::LauncherCache,
    /// Input changed something since the last painted frame; the tick loop
    /// coalesces all pointer / wheel events of one frame into a single paint.
    dirty: bool,
    /// Last presented frame time (paces scrolling at ~60 fps even though the
    /// frame timer fires every 8 ms).
    last_present: Instant,
}

struct DragState {
    start_cursor: (i32, i32),
    start_win: (i32, i32),
    last_cursor: (i32, i32),
    last_time: Instant,
}

/// Target rects of the dock's attached bubbles: pins aligned with `dock_pins`
/// plus the recycle bubble's slot when it sits above the dock.
struct PinLayout {
    pins: Vec<(i32, i32, u32, u32)>,
    card: Option<(i32, i32, u32, u32)>,
    /// Side-row entry order from the dock outward (`Some(pin index)` or
    /// `None` for the recycle bubble), used to persist cursor-based drops.
    left_entries: Vec<Option<usize>>,
    right_entries: Vec<Option<usize>>,
}

pub struct App {
    cfg: Settings,
    cfg_path: PathBuf,
    cfg_dirty_at: Option<Instant>,
    tr: Tr,
    system_dark: bool,
    theme: ThemeAnim,
    scale: f32,
    brand: Option<BrandMark>,
    /// Accent-tinted variant of `brand`, rebuilt when accent / theme changes.
    brand_tint: Option<(usize, bool, Option<BrandMark>)>,
    /// Classic recycle-bin mark shown on the card chip.
    card_brand: Option<BrandMark>,
    card_brand_tint: Option<(usize, bool, Option<BrandMark>)>,
    hwnd: HWND,
    owner: HWND,
    card: Win,
    an: CardAnims,
    text: TextSystem,
    worker: Worker,
    sync_cap: Option<Capturer>,
    sync_gen: u64,
    blur_card: BlurCache,
    blur_dock: BlurCache,
    unblend_scratch: UnblendScratch,
    layers_arc: Arc<Vec<SelfLayer>>,
    layers_ui: Arc<Vec<SelfLayer>>,
    layers_epoch: u64,
    console: Option<ConsoleState>,
    dock: Option<DockState>,
    hicon_big: Option<HICON>,
    hicon_small: Option<HICON>,
    // domain state
    count: u64,
    size_bytes: u64,
    last_size: u64,
    bin_known: bool,
    phase: CardPhase,
    empty_total: u64,
    pending_recycle: Option<(usize, Instant)>,
    prev_line: Option<String>,
    toast: Option<ToastState>,
    events_tx: Sender<Event>,
    events_rx: Receiver<Event>,
    poll_fast: Arc<AtomicBool>,
    drop_shared: dnd::DropState,
    _drop_target: Option<IDropTarget>,
    tray: Option<Tray>,
    // input / time
    time: f32,
    last_tick: Instant,
    tick_count: u64,
    esc_was_down: bool,
    /// Mouse buttons sampled on the previous tick; used to notice clicks
    /// outside an open menu (non-activating popups never receive them).
    menu_btn_down: bool,
    /// Last time a missing/stale capture plane was re-requested (self-heal).
    last_plane_req: Instant,
    pressed: Option<Btn>,
    dragging: Option<DragState>,
    cursor: (i32, i32),
    hover_card: bool,
    hover_btn: Option<Btn>,
    autostart_actual: bool,
    force_render: bool,
    card_ui_need: bool,
    last_card_gen: u64,
    /// Real application icons of the pinned dock apps (shared by dock + settings).
    dock_icons: HashMap<String, IconImage>,
    /// Executable paths of the dock slots (empty string for shell entries),
    /// consumed by the background process watcher for the running dots.
    dock_proc_targets: Arc<Mutex<Vec<String>>>,
    dock_running: Arc<Mutex<Vec<bool>>>,
    /// Background foreground/window enumeration service and its latest snapshot.
    window_watcher: Option<WindowWatcher>,
    window_snapshot: WindowSnapshot,
    /// Open windows grouped by Dock slot (same order as `dock_display_items`).
    dock_windows: Vec<Vec<WindowInfo>>,
    /// Pinned + dynamically running unpinned apps shown in the Dock.
    dock_display_items: Vec<DockItemCfg>,
    /// Temporary tiles for running unpinned apps (appended after pinned ones).
    dock_extra: Vec<DockItemCfg>,
    /// Stable grouping keys of `dock_extra` (exe path, optionally + AUMID).
    dock_extra_keys: Vec<String>,
    /// Effective logical Dock icon size after shrinking to fit the screen.
    dock_fit_icon: f32,
    dock_fit_poll_at: Instant,
    win_poll_at: Instant,
    activity_poll_at: Instant,
    preview_capture: Arc<PreviewCapture>,
    dock_hover_preview: Option<DockPreviewState>,
    preview_dirty: bool,
    /// Dock icon currently being hovered for a preview and when the pointer
    /// first settled on it (dwell timer before the card opens).
    preview_hover: Option<(usize, Instant)>,
    /// When the pointer left the Dock icons while a preview was showing;
    /// brief grace so crossing a gap between icons does not hide the card.
    preview_away_at: Option<Instant>,
    /// Floating top status bar window and its rendered state.
    status_bar: Option<Win>,
    status_data: TopBarData,
    status_hover: TopBarHit,
    status_dirty: bool,
    status_last_sec: Option<Instant>,
    /// Background task indicators shown in the status bar (downloads,
    /// installs, copies, recent completion reminders).
    status_tasks: Vec<status_bar::TopBarTask>,
    /// Last badge/progress state per window handle, used to detect a task
    /// transitioning from in-progress to completed.
    status_task_seen: HashMap<isize, (u8, Option<u32>, String)>,
    /// Recent completion reminders (localised text, when they were raised).
    status_task_done: Vec<(String, Instant)>,
    /// Which task pill is currently displayed when several are active.
    status_task_sel: usize,
    /// When the pointer entered the trigger hot zone (dwell timer for corner reveals).
    status_hot_at: Option<Instant>,
    /// Notification center entries (newest last) shown from the bell button.
    notifications: Vec<AppNotification>,
    /// Background Wi-Fi / Bluetooth status poller.
    netinfo: crate::sys::netinfo::NetInfo,
    status_cursor: (i32, i32),
    status_width_logical: f32,
    /// 0 = top bar visible, 1 = slid away (auto-hide mode).
    status_slide: f32,
    /// Latch: the top edge was touched and the bar is being held open while
    /// the pointer stays in the top strip (prevents edge-trigger flicker).
    status_edge_open: bool,
    /// Latch for the fullscreen bottom-edge Dock reveal.
    dock_fs_open: bool,
    /// Backdrop captured behind the top status bar for the shared glass shader.
    status_plane: Option<Plane>,
    status_blur: BlurCache,
    /// Deferred clean-backdrop start: after hiding the desktop widgets the
    /// Control Center waits a frame before starting its live glass worker so
    /// the first grab cannot contain widget ghosts.
    cc_capture_at: Option<Instant>,
    /// Last time fading popup windows were re-presented (paced to ~60 fps).
    popup_fade_present_at: Instant,
    status_plane_at: Instant,
    /// Cached status-bar glass body so clock/status updates don't repaint the
    /// shader every second (eliminates the periodic hitch).
    status_glass: Option<Pixmap>,
    status_glass_key: u64,
    /// Last applied topmost state of the status bar window.
    status_top_z: bool,
    /// Whether the status bar window has been shown after its first rendered
    /// frame (it stays hidden until then so the initial backdrop capture sees
    /// the real desktop instead of the empty layered window).
    status_shown: bool,
    /// Backdrop must be re-captured from a clean desktop (wallpaper / theme /
    /// work-area change). The bar hides for one deferred capture frame so the
    /// grab never contains the bar itself (self-unblend left horizontal
    /// rounding bands across the wide strip).
    status_plane_stale: bool,
    status_capture_at: Option<Instant>,
    /// Small clean wallpaper sample below the bar used to notice wallpaper /
    /// desktop changes (Spotlight rotation) without recapturing the bar area
    /// every frame.
    status_watch_px: Vec<u32>,
    status_watch_at: Instant,
    /// GPU path: last adaptive ink polarity of the status bar.
    status_ink: f32,
    /// Cached fullscreen-foreground state (polled, used for fullscreen options).
    fullscreen_fg: bool,
    fullscreen_poll_at: Instant,
    dock_fs_raise_at: Instant,
    /// Top work-area reservation registered with the shell in Reserve mode.
    appbar: crate::sys::appbar::WorkAreaBar,
    appbar_rect: Option<(i32, i32, i32, i32)>,
    dock_icon_retry_at: Instant,
    cc_hidden: bool,
    /// Whether we hid the native Windows taskbar (restored on exit/toggle).
    taskbar_hidden: bool,
    taskbar_poll_at: Instant,
    /// Dedicated popup panel opened from a top-bar block.
    top_panel: Option<TopPanelState>,
    top_panel_btn_down: bool,
    /// Calendar month being browsed (None = today) and selected day.
    cal_view: Option<(i32, u32)>,
    cal_selected: Option<u32>,
    /// Global Control Center popup opened from the status bar's control button.
    control_center: Option<ControlCenterState>,
    control_center_btn_down: bool,
    /// Custom hidden-tray panel opened from the status bar's tray button.
    tray_panel: Option<TrayPanelState>,
    tray_panel_btn_down: bool,
    /// (display name, executable path) of the tray tile whose context menu is open.
    tray_menu_target: Option<(String, String)>,
    /// Hidden Shell_TrayWnd host receiving app notification icons directly.
    tray_host: Option<crate::sys::tray_host::TrayHost>,
    tray_host_gen: u64,
    /// Atrium-style custom Start menu opened from the top bar / Windows key.
    start_menu: Option<StartMenuState>,
    start_icons_rx: Option<std::sync::mpsc::Receiver<(String, Option<IconImage>)>>,
    start_btn_down: bool,
    /// View index of the app-library tile whose context menu is open.
    launcher_menu_idx: Option<usize>,
    /// Global-hotkey window switcher overlay and its icon cache.
    switcher: Option<SwitcherState>,
    switcher_icons: HashMap<String, Option<Arc<Pixmap>>>,
    switcher_hotkey_ok: bool,
    menu: Option<MenuState>,
    /// Last fully rendered card frame, reused whenever no fresh capture plane
    /// matches the card's current geometry (e.g. mid-drag), so the glass never
    /// flashes to the opaque fallback.
    card_last: Option<Pixmap>,
    /// Snap light effects: (started_at, contact on right edge).
    card_flash: Option<(Instant, bool)>,
    dock_flash: Option<(Instant, bool)>,
    /// Live snap-target preview while dragging the recycle widget:
    /// `Some(-1)` left of the dock, `Some(1)` right of it, `Some(2)` above it.
    card_preview: Option<i8>,
    /// Dock-edge glow preview: `true` = right edge, `false` = left edge.
    dock_preview: Option<bool>,
    /// Lazy handle for the desktop media widget's now-playing session.
    media: Option<Media>,
    /// App library panel opened from the dock's "+" button.
    launcher: Option<LauncherState>,
    /// Throttles widget repaints while an appearance slider is being dragged.
    widget_sync_at: Option<Instant>,
    /// A card/dock frame was uploaded and has not been flushed + handed to the
    /// capture thread yet.
    layers_dirty: bool,
    /// Per widget (0 = card, 1 = dock): when its uploaded frame was handed to
    /// the capture thread. That widget does not present again until the thread
    /// answers with `WM_PLANES_READY`, so every grab is un-blended against the
    /// exact snapshot that produced the frame on screen.
    grab_pending: [Option<Instant>; 2],
    /// Per widget: a new frame was uploaded since the last `commit_frame`.
    presented: [bool; 2],
    /// Ink polarity the card overlay was last painted with (title row, count row).
    card_ink: f32,
    card_ink2: f32,
    tick_ms_acc: f64,
    tick_ms_n: u32,
    exiting: bool,
    /// GPU glass pipeline (un-blend, glass shader, presentation).
    /// `None` on the pure CPU path (layered windows + GDI capture).
    gpu: Option<GpuSys>,
    /// Run a grab round on the next tick even when the cadence says no.
    gpu_force_pump: bool,
    /// A Dock grab arrived while its own frame was still animating; pump the
    /// latest one as soon as the Dock settles (keeps the glass off the
    /// fallback fill at startup and after hover animations).
    dock_pump_pending: bool,
    /// The hidden Dock was just woken by the pointer at the screen edge: a
    /// synchronous backdrop grab has been requested for this reveal.
    dock_wake_synced: bool,
    /// GPU state rebuilds tried so far.
    gpu_recoveries: u32,
    /// When the GPU state was last rebuilt (rebuilds are spaced out).
    gpu_last_recover: Option<Instant>,
    // --- Atrium-style desktop widgets (desktop-layer windows) ---
    desk: Vec<DeskWidgetState>,
    /// Pending/pressed shelf-file drag-out gesture.
    desk_file_drag: Option<DeskFileDrag>,
    /// Widgets snapped onto the dock: small glass bubbles (circle, or a
    /// capsule for music) floating just above the dock bar.
    dock_pins: Vec<DeskWidgetState>,
    /// A dragged widget or bubble is over the dock's attach zone: `Some(side)`
    /// with the side it would snap to (-1 left, 0 above the main bar, 1 right).
    dock_arm: Option<i8>,
    /// When the dragged widget (or the card) last presented a drag frame.
    drag_render_at: Instant,
    /// Click-through glowing landing-zone outline shown while a widget is
    /// dragged over the dock's attach zone.
    pin_hint: Option<Win>,
    pin_hint_on: bool,
    /// True while the pinned bubbles are live-previewing the drop layout.
    pin_preview: bool,
    /// Press point of a hover action on the dock-attached recycle bubble: a
    /// drag past 4 px turns the press into a bubble drag instead of a click.
    bubble_press: Option<(i32, i32)>,
    desk_world: WidgetWorld,
    desk_sources: Option<DeskSources>,
    desk_sentinel: HWND,
    desk_floor: HWND,
    desk_hooks: Vec<isize>,
    desk_show_desktop: bool,
    desk_restacking: bool,
    desk_restack_at: Option<Instant>,
    /// Throttles desktop widget relayouts while a widget slider is dragged.
    desk_sync_at: Option<Instant>,
    desk_last_sec: Option<Instant>,
    desk_caret_last: Instant,
    desk_last_bt: Instant,
    desk_last_shelf: Instant,
    desk_media_poll: Instant,
    desk_bars_last: Instant,
    desk_bars_t: f32,
    desk_media_now: Option<MediaInfo>,
    desk_pending_surrogate: Option<u16>,
    /// The invisible window holding keyboard focus while a widget is edited.
    desk_edit_host: HWND,
    desk_editing: Option<usize>,
    desk_prev_foreground: HWND,
}

/// After this many consecutive GPU errors the GPU state is rebuilt.
const GPU_MAX_ERRORS: u32 = 30;
/// GPU state rebuilds attempted before the CPU pipeline takes over for good.
const GPU_MAX_RECOVERIES: u32 = 5;
/// At most one GPU state rebuild in this window.
const GPU_RECOVER_GAP: Duration = Duration::from_secs(2);

static APP_CELL: Mutex<usize> = Mutex::new(0);

impl App {
    // ------------------------------------------------------------------
    // Construction
    // ------------------------------------------------------------------

    pub fn run() -> ! {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = timeBeginPeriod(1);
        }
        crate::sys::log::init();
        // Single instance: a named mutex held for the process lifetime.
        let mutex_name = crate::sys::to_wide("Local\\GlassHomeSingleton");
        let singleton = unsafe { CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) };
        if let Ok(m) = &singleton {
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                crate::sys::log::write_line("another instance is already running; exiting");
                std::process::exit(0);
            }
            let _ = m;
        }
        unsafe {
            let _ = OleInitialize(None);
        }

        crate::config::migrate_legacy_data();
        let cfg_path = config_path();
        let cfg = Settings::load(&cfg_path);
        // Keep the auto-start entry pointing at the executable that is running
        // (the user may have moved or replaced the build).
        if cfg.autostart {
            let exe = startup::current_exe();
            let registered = startup::registered_command().unwrap_or_default();
            if !exe.is_empty() && !registered.contains(&exe) {
                let _ = startup::set_enabled(&exe, true);
            }
        }
        let system_dark = system_prefers_dark();
        let tr = Tr::resolve(cfg.language);
        let theme = ThemeAnim::new(&cfg, system_dark);
        let scale = system_dpi() as f32 / 96.0;
        let (ww, wh) = card::window_size(scale, cfg.size.zoom());

        let (tx, rx) = channel::<Event>();
        let poll_fast = Arc::new(AtomicBool::new(false));
        let drop_shared: dnd::DropState = Arc::new(Mutex::new(DropShared::default()));
        let dock_proc_targets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let dock_running: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));

        let placeholder = Win {
            hwnd: HWND::default(),
            surface: LayeredSurface::empty(),
            pix: Pixmap::new(ww, wh).unwrap(),
            ui_pix: Pixmap::new(ww, wh).unwrap(),
            snap: None,
            pos: (0, 0),
            size: (ww, wh),
            gpu: None,
        };

        // App lives on the heap for the whole process: window procs keep raw pointers to it.
        let dock_items_init = cfg.dock_items.clone();
        let dock_icon_init = cfg.dock_icon;
        let status_slide_init = if cfg.top_bar_mode == TopBarMode::AutoHide {
            1.0
        } else {
            0.0
        };
        let mut app = Box::new(App {
            cfg,
            cfg_path,
            cfg_dirty_at: None,
            tr,
            system_dark,
            theme,
            scale,
            brand: BrandMark::build().into(),
            brand_tint: None,
            card_brand: BrandMark::classic().into(),
            card_brand_tint: None,
            hwnd: HWND::default(),
            owner: HWND::default(),
            card: placeholder,
            an: CardAnims::new(),
            text: TextSystem::new(),
            worker: Worker::spawn(0, false),
            sync_cap: Capturer::new(),
            sync_gen: 1_000_000,
            blur_card: BlurCache::default(),
            blur_dock: BlurCache::default(),
            unblend_scratch: UnblendScratch::default(),
            layers_arc: Arc::new(Vec::new()),
            layers_ui: Arc::new(Vec::new()),
            layers_epoch: 0,
            console: None,
            dock: None,
            hicon_big: None,
            hicon_small: None,
            count: 0,
            size_bytes: 0,
            last_size: 0,
            bin_known: false,
            phase: CardPhase::Idle,
            empty_total: 0,
            pending_recycle: None,
            prev_line: None,
            toast: None,
            events_tx: tx,
            events_rx: rx,
            poll_fast,
            drop_shared,
            _drop_target: None,
            tray: None,
            time: 0.0,
            last_tick: Instant::now(),
            tick_count: 0,
            esc_was_down: false,
            menu_btn_down: false,
            last_plane_req: Instant::now(),
            pressed: None,
            dragging: None,
            cursor: (0, 0),
            hover_card: false,
            hover_btn: None,
            autostart_actual: startup::is_enabled(),
            force_render: true,
            card_ui_need: true,
            last_card_gen: 0,
            dock_icons: HashMap::new(),
            dock_proc_targets,
            dock_running,
            window_watcher: None,
            window_snapshot: WindowSnapshot::default(),
            dock_windows: Vec::new(),
            dock_display_items: dock_items_init,
            dock_extra: Vec::new(),
            dock_extra_keys: Vec::new(),
            dock_fit_icon: dock_icon_init,
            dock_fit_poll_at: Instant::now(),
            win_poll_at: Instant::now() - Duration::from_secs(1),
            activity_poll_at: Instant::now(),
            preview_capture: Arc::new(PreviewCapture {
                token: AtomicU64::new(1),
                active: AtomicBool::new(false),
                version: AtomicU64::new(0),
                windows: Mutex::new(Vec::new()),
                cache: Mutex::new(HashMap::new()),
            }),
            dock_hover_preview: None,
            preview_dirty: false,
            preview_hover: None,
            preview_away_at: None,
            status_bar: None,
            status_data: TopBarData::default(),
            status_hover: TopBarHit::None,
            status_dirty: true,
            status_last_sec: None,
            status_tasks: Vec::new(),
            status_task_seen: HashMap::new(),
            status_task_done: Vec::new(),
            status_task_sel: 0,
            status_hot_at: None,
            notifications: Vec::new(),
            netinfo: crate::sys::netinfo::NetInfo::start(),
            status_cursor: (-1, -1),
            status_width_logical: 0.0,
            status_slide: status_slide_init,
            status_edge_open: false,
            dock_fs_open: false,
            status_plane: None,
            status_blur: BlurCache::default(),
            cc_capture_at: None,
            popup_fade_present_at: Instant::now() - Duration::from_secs(1),
            status_plane_at: Instant::now() - Duration::from_secs(10),
            status_glass: None,
            status_glass_key: 0,
            status_top_z: false,
            status_shown: false,
            status_plane_stale: true,
            status_capture_at: None,
            status_watch_px: Vec::new(),
            status_watch_at: Instant::now() - Duration::from_secs(1),
            status_ink: 0.0,
            fullscreen_fg: false,
            fullscreen_poll_at: Instant::now() - Duration::from_secs(1),
            dock_fs_raise_at: Instant::now() - Duration::from_secs(10),
            appbar: crate::sys::appbar::WorkAreaBar::new(),
            appbar_rect: None,
            dock_icon_retry_at: Instant::now() - Duration::from_secs(10),
            cc_hidden: false,
            taskbar_hidden: false,
            taskbar_poll_at: Instant::now(),
            top_panel: None,
            top_panel_btn_down: false,
            cal_view: None,
            cal_selected: None,
            control_center: None,
            control_center_btn_down: false,
            tray_panel: None,
            tray_panel_btn_down: false,
            tray_menu_target: None,
            tray_host: crate::sys::tray_host::TrayHost::start(),
            tray_host_gen: 0,
            start_menu: None,
            start_icons_rx: None,
            start_btn_down: false,
            launcher_menu_idx: None,
            switcher: None,
            switcher_icons: HashMap::new(),
            switcher_hotkey_ok: false,
            menu: None,
            card_last: None,
            card_flash: None,
            dock_flash: None,
            card_preview: None,
            dock_preview: None,
            media: None,
            launcher: None,
            widget_sync_at: None,
            layers_dirty: false,
            grab_pending: [None, None],
            presented: [false, false],
            card_ink: 0.0,
            card_ink2: 0.0,
            tick_ms_acc: 0.0,
            tick_ms_n: 0,
            exiting: false,
            gpu: None,
            gpu_force_pump: false,
            dock_pump_pending: false,
            dock_wake_synced: false,
            gpu_recoveries: 0,
            gpu_last_recover: None,
            desk: Vec::new(),
            desk_file_drag: None,
            dock_pins: Vec::new(),
            dock_arm: None,
            drag_render_at: Instant::now() - Duration::from_secs(1),
            pin_hint: None,
            pin_hint_on: false,
            pin_preview: false,
            bubble_press: None,
            desk_world: WidgetWorld::default(),
            desk_sources: None,
            desk_sentinel: HWND::default(),
            desk_floor: HWND::default(),
            desk_hooks: Vec::new(),
            desk_show_desktop: false,
            desk_restacking: false,
            desk_restack_at: None,
            desk_sync_at: None,
            desk_last_sec: None,
            desk_caret_last: Instant::now(),
            desk_last_bt: Instant::now(),
            desk_last_shelf: Instant::now(),
            desk_media_poll: Instant::now(),
            desk_bars_last: Instant::now(),
            desk_bars_t: 0.0,
            desk_media_now: None,
            desk_pending_surrogate: None,
            desk_edit_host: HWND::default(),
            desk_editing: None,
            desk_prev_foreground: HWND::default(),
        });
        let ptr: *mut App = &mut *app;
        *APP_CELL.lock().unwrap() = ptr as usize;

        win::register_class(CARD_CLASS, card_proc);
        win::register_class(CONSOLE_CLASS, console_proc);
        win::register_class(DOCK_CLASS, dock_proc);
        win::register_class(OWNER_CLASS, owner_proc);
        win::register_class(MENU_CLASS, menu_proc);
        win::register_class(LAUNCHER_CLASS, launcher_proc);
        win::register_class(DESKTOP_WIDGET_CLASS, desk_widget_proc);
        win::register_class(STACK_HELPER_CLASS, stack_helper_proc);
        win::register_class(EDIT_HOST_CLASS, desk_edit_host_proc);
        win::register_class(HINT_CLASS, hint_proc);
        win::register_class(STATUS_CLASS, status_bar_proc);
        win::register_class(PREVIEW_CLASS, preview_proc);
        win::register_class(TOP_PANEL_CLASS, top_panel_proc);
        win::register_class(SWITCHER_CLASS, switcher_proc);
        win::register_class(CONTROL_CLASS, control_center_proc);
        win::register_class(TRAY_PANEL_CLASS, tray_panel_proc);
        win::register_class(START_CLASS, start_menu_proc);

        // Hidden owner window: tray icon + menu host.
        let owner_title = crate::sys::to_wide("Glass Home");
        let owner = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                OWNER_CLASS,
                PCWSTR(owner_title.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                win::module_instance(),
                Some(ptr as *const std::ffi::c_void),
            )
        }
        .unwrap_or_default();
        app.owner = owner;

        // GPU glass pipeline probe. It has to run before the first widget
        // window exists: it decides whether the widgets are DirectComposition
        // windows (GPU path) or layered windows (CPU path). RG_NO_GPU=1 forces
        // the CPU path.
        let gpu_probe = if std::env::var_os("RG_NO_GPU").is_none() {
            match GpuSys::probe() {
                Ok(p) => Some(p),
                Err(e) => {
                    crate::log_info!("gpu pipeline unavailable, using the CPU pipeline: {e}");
                    None
                }
            }
        } else {
            crate::log_info!("gpu pipeline disabled by RG_NO_GPU");
            None
        };
        win::set_composition_windows(gpu_probe.is_some());

        let hwnd = win::create_widget_window(
            CARD_CLASS,
            PCWSTR(owner_title.as_ptr()),
            WINDOW_EX_STYLE(0),
            ww as i32,
            wh as i32,
            ptr.cast(),
        )
        .expect("create card window");
        app.hwnd = hwnd;
        app.card = Win::attach(hwnd, ww, wh).expect("card window resources");
        app.switcher_hotkey_ok =
            win::register_hotkey(hwnd, HOTKEY_SWITCHER, HOTKEY_MODS, HOTKEY_VK);
        crate::log_info!(
            "window switcher hotkey Alt+` registered={}",
            app.switcher_hotkey_ok
        );

        // Initial position.
        let (px, py) = app.initial_position(ww, wh);
        app.card.pos = (px, py);
        win::resize_window(
            hwnd,
            px,
            py,
            ww as i32,
            wh as i32,
            Some(if app.cfg.topmost {
                Z_TOPMOST
            } else {
                Z_NOTOPMOST
            }),
        );
        if let Some((gpu, dcomp)) = gpu_probe {
            let mut sys = GpuSys::start(gpu, dcomp, hwnd);
            sys.set_live(app.cfg.live);
            match sys.attach(hwnd, ww, wh) {
                Ok((wg, presenter)) => {
                    sys.widgets[TARGET_CARD] = Some(wg);
                    app.card.attach_gpu(presenter);
                }
                Err(e) => {
                    crate::log_info!("gpu pipeline: swap chain of the card window failed: {e}")
                }
            }
            app.gpu = Some(sys);
        }

        // Capture worker bound to the card window. On the full GPU pipeline it
        // gets no targets and opens no desktop duplication of its own (DXGI
        // allows one per output); the CPU fallback path keeps its shared stream.
        let composition = app.gpu.is_some();
        let cpu_fallback = app.gpu.as_ref().is_some_and(|g| !g.full());
        app.worker = Worker::spawn(hwnd.0 as isize, !app.gpu_full());
        app.worker.update(|st| {
            st.live = app.cfg.live;
            // The widgets stay visible in screenshots / recordings (WDA_NONE,
            // the default) on the layered windows and on the full GPU pipeline;
            // the capture un-blends them from its own grabs. Composition
            // windows on the CPU fallback path are excluded from capture instead.
            st.capture_visible = app.cfg.capture_visible && !composition;
        });
        if cpu_fallback {
            unsafe {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
        }

        // App / tray icons. The window (taskbar button) icon uses the glassy
        // Aurora-styled taskbar mark; the in-app brand and the tray icon keep
        // the classic mark, which is also what the widget chip / dock show.
        if let Some(mark) = app.brand.as_ref() {
            let taskbar_mark = BrandMark::taskbar();
            let window_mark = taskbar_mark.as_ref().unwrap_or(mark);
            app.hicon_big = make_icon(window_mark, 48);
            app.hicon_small = make_icon(window_mark, 32);
            if let Some(icon) = make_icon(window_mark, 32) {
                let tip = app.tray_tip();
                app.tray = Some(Tray::new(owner, icon, &tip));
            }
        }
        app._drop_target = dnd::register(hwnd, app.drop_shared.clone());
        spawn_bin_watcher(app.events_tx.clone(), hwnd, Arc::clone(&app.poll_fast));
        spawn_dock_proc_watcher(
            Arc::clone(&app.dock_proc_targets),
            Arc::clone(&app.dock_running),
        );
        app.window_watcher = Some(WindowWatcher::start());
        spawn_preview_worker(Arc::clone(&app.preview_capture));
        // Warm the Start-Menu app scan in the background so the app library
        // opens instantly (the shell-link pass takes 150-300 ms).
        std::thread::Builder::new()
            .name("rg-apps".into())
            .spawn(|| {
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(
                        None,
                        windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                    );
                }
                let v = appicon::start_menu_apps();
                if let Ok(mut g) = START_MENU_CACHE.lock() {
                    *g = Some(v);
                }
            })
            .ok();

        if app.cfg.dock {
            app.open_dock();
        }
        app.layout_dock_group();
        app.ensure_desktop_widgets();
        app.sync_status_bar();
        app.apply_win_taskbar();
        app.update_targets();
        app.worker.request_now();

        // First frame before showing, then play the entrance.
        app.render_card_now();
        if app.cfg.widgets_on {
            win::show_no_activate(hwnd);
        }
        // Frame driver: a dedicated thread wakes ~8 ms apart and delivers one
        // coalesced tick through the sent-message queue. This avoids both the
        // starvation of synthetic WM_TIMER under heavy capture traffic and
        // the latency of queued custom messages.
        TICK_POSTED.store(false, Ordering::Release);
        TICK_RUNNING.store(true, Ordering::Release);
        let tick_hwnd = hwnd.0 as isize;
        std::thread::Builder::new()
            .name("rg-tick".into())
            .spawn(move || {
                while TICK_RUNNING.load(Ordering::Relaxed) {
                    if !TICK_POSTED.swap(true, Ordering::AcqRel) {
                        win::send_notify(
                            HWND(tick_hwnd as *mut std::ffi::c_void),
                            WM_APP_TICK,
                            0,
                            0,
                        );
                    }
                    std::thread::sleep(std::time::Duration::from_millis(TICK_MS as u64));
                }
            })
            .ok();
        app.an.intro.jump(0.0);
        app.an.intro.to(1.0);
        app.force_render = true;
        crate::log_info!(
            "start v{} rust scale={:.3} card={}x{} pos=({},{}) capture_visible={} live={} dock={}",
            crate::config::VERSION,
            app.scale,
            ww,
            wh,
            px,
            py,
            app.cfg.capture_visible,
            app.cfg.live,
            app.cfg.dock
        );

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = timeEndPeriod(1);
        }
        std::process::exit(0);
    }

    fn tray_tip(&self) -> String {
        if !self.bin_known {
            "Glass Home".to_string()
        } else if self.count == 0 {
            format!("{} · {}", self.tr.app_title(), self.tr.word_empty())
        } else {
            format!(
                "{} · {}",
                self.tr.app_title(),
                self.tr
                    .items_line(self.count, &format_size(self.size_bytes))
            )
        }
    }

    fn status_line(&self) -> String {
        if !self.bin_known {
            "—".to_string()
        } else if self.count == 0 {
            format!("{} · 0 B", self.tr.word_empty())
        } else {
            self.tr
                .items_line(self.count, &format_size(self.size_bytes))
        }
    }

    fn initial_position(&self, ww: u32, wh: u32) -> (i32, i32) {
        let _ = wh;
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        let (mut x, mut y) = match (self.cfg.x, self.cfg.y) {
            (Some(lx), Some(ly)) => (
                (lx * self.scale).round() as i32,
                (ly * self.scale).round() as i32,
            ),
            _ => {
                // First run: left of centre, slightly above middle — clear of
                // the left desktop icon columns, the centred shortcut column
                // and the always-on-top weather / calendar widget at the right
                // edge (which would hide a non-topmost card behind it).
                let wa = work_area_near(vx + vw / 2, vy + vh / 2);
                let cw = (wa.right - wa.left) as f32;
                let ch = (wa.bottom - wa.top) as f32;
                (
                    wa.left + (cw * 0.30 - ww as f32 * 0.5) as i32,
                    wa.top + (ch * 0.40 - wh as f32 * 0.5) as i32,
                )
            }
        };
        let wa = work_area_near(x + ww as i32 / 2, y + wh as i32 / 2);
        x = x.clamp(wa.left, (wa.right - ww as i32).max(wa.left));
        y = y.clamp(wa.top, (wa.bottom - wh as i32).max(wa.top));
        (x, y)
    }

    // ------------------------------------------------------------------
    // Geometry helpers
    // ------------------------------------------------------------------

    fn zoom(&self) -> f32 {
        // When the recycle widget is snapped to the dock it adopts the dock
        // bar's height, so the whole group reads as one glass bar family.
        if self.cfg.card_snap != 0 && self.dock.is_some() {
            (dock::dock_h(self.cfg.dock_icon) / CARD_H).clamp(0.5, 1.25)
        } else {
            self.cfg.size.zoom()
        }
    }

    fn plane_rect(&self, x: i32, y: i32, ww: u32, wh: u32) -> (i32, i32, i32, i32) {
        let m = (CAP_MARGIN * self.scale).ceil() as i32;
        (x - m, y - m, ww as i32 + 2 * m, wh as i32 + 2 * m)
    }

    /// Capture margin of a GPU target: the glass widgets keep room for their
    /// shadows; desktop widgets have none and a smaller read is cheaper.
    fn gpu_margin(&self, target: usize) -> i32 {
        let logical = if target >= WIDGET_TARGET_BASE {
            DESK_MARGIN
        } else if target == TARGET_STATUS {
            // The bar sits just 4 logical px below the monitor edge: a 4 px
            // margin keeps its capture rectangle exactly on-screen (a rect
            // starting above y=0 made the status plane fail to publish).
            4.0
        } else {
            CAP_MARGIN
        };
        (logical * self.scale).ceil() as i32
    }

    /// Backdrop plane rectangle of a desktop widget.
    fn desk_plane_rect(&self, pos: (i32, i32), size: (u32, u32)) -> (i32, i32, i32, i32) {
        let m = self.gpu_margin(WIDGET_TARGET_BASE);
        (pos.0 - m, pos.1 - m, size.0 as i32 + 2 * m, size.1 as i32 + 2 * m)
    }

    /// Visible sibling app window rectangles that must be masked out of a
    /// target's screen grab: animating a bubble must never republish the Dock
    /// backdrop (or vice versa). The mask only covers capture margins outside
    /// the target's visible glass body.
    fn capture_occluders(&self, target: usize) -> Vec<(i32, i32, i32, i32)> {
        let mut out = Vec::with_capacity(12);
        if target != TARGET_CARD {
            out.push((
                self.card.pos.0,
                self.card.pos.1,
                self.card.size.0 as i32,
                self.card.size.1 as i32,
            ));
        }
        if target != TARGET_STATUS {
            if let Some(sb) = &self.status_bar {
                if self.status_shown {
                    out.push((
                        sb.pos.0,
                        sb.pos.1,
                        sb.size.0 as i32,
                        sb.size.1 as i32,
                    ));
                }
            }
        }
        if target != TARGET_DOCK {
            if let Some(d) = &self.dock {
                if !d.closing && d.anims.hide.value < 0.98 {
                    // Mask only the visible glass capsule, not the Dock
                    // window's transparent padding: that padding can overlap a
                    // neighbouring bubble (e.g. the recycle bubble at the row
                    // end) and masking it would paint a ghost strip into its
                    // backdrop.
                    if let Some((bx, by, bw, bh)) = self.dock_body_rect() {
                        out.push((
                            bx.round() as i32,
                            by.round() as i32,
                            bw.round() as i32,
                            bh.round() as i32,
                        ));
                    }
                }
            }
        }
        for d in &self.desk {
            let t = WIDGET_TARGET_BASE + d.slot;
            if t != target && d.shown && !d.hidden {
                out.push((
                    d.win.pos.0,
                    d.win.pos.1,
                    d.win.size.0 as i32,
                    d.win.size.1 as i32,
                ));
            }
        }
        for d in &self.dock_pins {
            let t = WIDGET_TARGET_BASE + d.slot;
            if t != target && d.shown {
                out.push((
                    d.win.pos.0,
                    d.win.pos.1,
                    d.win.size.0 as i32,
                    d.win.size.1 as i32,
                ));
            }
        }
        out
    }

    fn update_targets(&mut self) {
        let mut targets = Vec::new();
        let r = self.plane_rect(
            self.card.pos.0,
            self.card.pos.1,
            self.card.size.0,
            self.card.size.1,
        );
        targets.push(Target {
            id: TARGET_CARD,
            x: r.0,
            y: r.1,
            w: r.2,
            h: r.3,
        });
        if let Some(d) = &self.dock {
            let r = self.plane_rect(d.win.pos.0, d.win.pos.1, d.win.size.0, d.win.size.1);
            targets.push(Target {
                id: TARGET_DOCK,
                x: r.0,
                y: r.1,
                w: r.2,
                h: r.3,
            });
        }
        if let Some(sb) = &self.status_bar {
            let pos = self.status_anchor_pos().unwrap_or(sb.pos);
            let m = self.gpu_margin(TARGET_STATUS);
            let r = (
                pos.0 - m,
                pos.1 - m,
                sb.size.0 as i32 + 2 * m,
                sb.size.1 as i32 + 2 * m,
            );
            targets.push(Target {
                id: TARGET_STATUS,
                x: r.0,
                y: r.1,
                w: r.2,
                h: r.3,
            });
        }
        for d in &self.desk {
            if d.hidden || !d.shown {
                continue;
            }
            let r = self.desk_plane_rect(d.win.pos, d.win.size);
            targets.push(Target {
                id: WIDGET_TARGET_BASE + d.slot,
                x: r.0,
                y: r.1,
                w: r.2,
                h: r.3,
            });
        }
        for d in &self.dock_pins {
            if !d.shown {
                continue;
            }
            let r = self.desk_plane_rect(d.win.pos, d.win.size);
            targets.push(Target {
                id: WIDGET_TARGET_BASE + d.slot,
                x: r.0,
                y: r.1,
                w: r.2,
                h: r.3,
            });
        }
        // The CPU capture pump owns the widgets only on the CPU pipelines. The
        // GPU path tells its grab thread which rectangles to read; with the
        // live backdrop off it grabs on request instead (like the CPU pump's
        // `request_now`).
        if self.gpu_full() {
            if let Some(g) = self.gpu.as_ref() {
                g.set_specs(targets.iter().map(|t| (t.id, t.x, t.y, t.w, t.h)).collect());
            }
            if !self.cfg.live {
                self.gpu_force_pump = true;
            }
            return;
        }
        // The settings window is a flat opaque surface: it needs no capture.
        self.worker.update(|st| st.targets = targets);
        self.worker.request_now();
    }

    /// True while the recycle widget is snapped to the dock and renders as a
    /// small round bubble (just the bin mark; hover reveals open / empty).
    fn card_snapped(&self) -> bool {
        self.cfg.card_snap != 0 && self.dock.is_some()
    }

    /// Logical diameter of the dock-attached bin bubble: the same size as the
    /// pinned widget bubbles.
    fn bin_bubble_logical(&self) -> f32 {
        widgets::dock_face::dock_size(WidgetKind::Clock, self.dock_fit_icon).0
    }

    /// Physical (square) window size of the dock-attached bin bubble.
    fn bin_bubble_px(&self) -> (u32, u32) {
        let d = (self.bin_bubble_logical() * self.scale.max(0.1))
            .round()
            .max(24.0) as u32;
        (d, d)
    }

    fn bin_bubble_view(&self, d: f32, pal: Pal) -> card::BinBubbleView {
        let a = &self.an;
        let progress = match &self.phase {
            CardPhase::Busy { removed } if self.empty_total > 0 => {
                (*removed as f32 / self.empty_total as f32).clamp(0.0, 1.0)
            }
            _ => -1.0,
        };
        card::BinBubbleView {
            d,
            hover: a.hover.value.clamp(0.0, 1.0),
            hover_open: a.h_open.value,
            hover_empty: a.h_empty.value,
            hover_cancel: a.h_cancel.value,
            hover_delete: a.h_delete.value,
            press_open: a.p_open.value.clamp(0.0, 1.0),
            press_empty: a.p_empty.value.clamp(0.0, 1.0),
            press_cancel: a.p_cancel.value.clamp(0.0, 1.0),
            press_delete: a.p_delete.value.clamp(0.0, 1.0),
            confirm: a.confirm.value.clamp(0.0, 1.0),
            busy: a.busy.value.clamp(0.0, 1.0),
            progress,
            time: self.time,
            count: self.count,
            pal,
        }
    }

    /// Repaints the bin bubble's UI overlay into `self.card.ui_pix`.
    fn paint_bin_bubble_ui(&mut self, d: f32, pal: Pal) {
        let view = self.bin_bubble_view(d, pal);
        let scale = self.scale;
        let brand = accent_brand(
            self.card_brand.as_ref(),
            &mut self.card_brand_tint,
            self.cfg.accent,
            self.theme.theme.is_dark(),
        );
        let mut old = std::mem::replace(&mut self.card.ui_pix, Pixmap::new(1, 1).unwrap());
        // Fresh transparent overlay every frame: the painter only draws the
        // pieces that are visible right now.
        old.data_mut().fill(0);
        self.card.ui_pix = card::paint_bin_bubble(old, &view, &mut self.text, brand, scale);
    }

    fn card_body_phys(&self) -> (f32, f32, f32, f32) {
        if self.card_snapped() {
            return (0.0, 0.0, self.card.size.0 as f32, self.card.size.1 as f32);
        }
        let u = self.scale * self.zoom();
        let ww = self.card.size.0 as f32;
        let wh = self.card.size.1 as f32;
        let ox = (ww - CARD_W * u) * 0.5;
        let oy = (wh - CARD_H * u) * 0.5;
        (ox, oy, CARD_W * u, CARD_H * u)
    }

    /// Keeps the snapped recycle bubble window strictly square and at the
    /// current dock-bubble size. Any transient mismatch (e.g. mid-resize or
    /// a stale dock scale) would otherwise paint the round UI into a wide
    /// window and show up as a stretched/oval bubble.
    fn sync_card_bubble_size(&mut self) {
        if !self.card_snapped() {
            return;
        }
        let (d, dh) = self.bin_bubble_px();
        if self.card.size == (d, dh) {
            return;
        }
        let pos = self.card.pos;
        if self.card.resize(d, dh) {
            win::resize_window(self.hwnd, pos.0, pos.1, d as i32, dh as i32, None);
            self.card_ui_need = true;
            self.force_render = true;
            self.update_targets();
        }
    }

    fn relayout_card(&mut self) {
        if self.card_snapped() {
            return;
        }
        let (ww, wh) = card::window_size(self.scale, self.zoom());
        if (ww, wh) == self.card.size {
            return;
        }
        let cx = self.card.pos.0 + self.card.size.0 as i32 / 2;
        let cy = self.card.pos.1 + self.card.size.1 as i32 / 2;
        if !self.card.resize(ww, wh) {
            return;
        }
        self.set_card_pos(cx - ww as i32 / 2, cy - wh as i32 / 2);
        self.update_targets();
        self.force_render = true;
        self.card_ui_need = true;
    }

    fn set_card_pos(&mut self, x: i32, y: i32) {
        let wa = work_area_near(
            x + self.card.size.0 as i32 / 2,
            y + self.card.size.1 as i32 / 2,
        );
        let nx = x.clamp(wa.left, (wa.right - self.card.size.0 as i32).max(wa.left));
        let ny = y.clamp(wa.top, (wa.bottom - self.card.size.1 as i32).max(wa.top));
        self.card.pos = (nx, ny);
        win::move_window(self.hwnd, nx, ny, None);
    }

    // ------------------------------------------------------------------
    // Card rendering
    // ------------------------------------------------------------------

    fn card_view(&self) -> CardView {
        let a = &self.an;
        let progress = match &self.phase {
            CardPhase::Busy { removed } if self.empty_total > 0 => {
                (*removed as f32 / self.empty_total as f32).clamp(0.0, 1.0)
            }
            _ => -1.0,
        };
        CardView {
            win_x: self.card.pos.0,
            win_y: self.card.pos.1,
            scale: self.scale,
            zoom: self.zoom(),
            corner: self.cfg.corner,
            tr: self.tr,
            phase: self.phase.clone(),
            count: self.count,
            size_text: if self.bin_known {
                format_size(self.size_bytes)
            } else {
                "—".into()
            },
            roll: if a.roll_active {
                a.roll_t.clamp(0.0, 1.0)
            } else {
                1.0
            },
            prev_line: if a.roll_active {
                self.prev_line.clone()
            } else {
                None
            },
            card_scale: a.card_scale.value,
            intro: a.intro.value.clamp(0.0, 1.0),
            hover_card: a.hover.value.clamp(0.0, 1.0),
            hover_more: a.h_more.value.clamp(0.0, 1.0),
            hover_open: a.h_open.value,
            hover_empty: a.h_empty.value,
            hover_cancel: a.h_cancel.value,
            hover_delete: a.h_delete.value,
            press_more: a.p_more.value.clamp(0.0, 1.0),
            press_open: a.p_open.value.clamp(0.0, 1.0),
            press_empty: a.p_empty.value.clamp(0.0, 1.0),
            press_cancel: a.p_cancel.value.clamp(0.0, 1.0),
            press_delete: a.p_delete.value.clamp(0.0, 1.0),
            confirm: a.confirm.value.clamp(0.0, 1.0),
            drop: a.drop.value.clamp(0.0, 1.0),
            busy: a.busy.value.clamp(0.0, 1.0),
            progress,
            tilt_deg: a.tilt.value,
            chip_lift: a.chip_lift.value,
            chip_scale: a.chip_scale.value,
            chip_parallax: [a.chip_px.value, a.chip_py.value],
            ripple: if a.ripple_active {
                a.ripple_t.clamp(0.0, 1.0)
            } else {
                2.0
            },
            shake: a.shake.value,
            lag: [a.lag_x.value, a.lag_y.value],
            toast: self.toast.as_ref().map(|t| ToastView {
                text: t.text.clone(),
                kind: t.kind,
                t: t.vis.value.clamp(-0.2, 1.1),
            }),
            text_on_dark: 0.0,
            text_on_dark2: 0.0,
            time: self.time,
        }
    }

    fn render_card_now(&mut self) {
        if self.card_snapped() {
            self.sync_card_bubble_size();
            if !self.gpu_full() {
                self.render_card_bubble_cpu();
                return;
            }
        }
        if self.gpu_full() {
            self.gpu_render_card();
            return;
        }
        let prof_t0 = Instant::now();
        if profile_on() {
            static PREV: Mutex<Option<Instant>> = Mutex::new(None);
            if let Ok(mut p) = PREV.lock() {
                if let Some(t) = *p {
                    let us = prof_t0.duration_since(t).as_micros() as u64;
                    // Gaps above 250 ms are idle periods between interactions,
                    // not animation pacing: keep them out of the frame stats.
                    if us <= 250_000 {
                        CARD_FRAMES.fetch_add(1, Ordering::Relaxed);
                        CARD_GAP_US.fetch_add(us, Ordering::Relaxed);
                        CARD_GAP_MAX_US.fetch_max(us, Ordering::Relaxed);
                        if us > 25_000 {
                            CARD_SLOW_FRAMES.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                *p = Some(prof_t0);
            }
        }
        let planes = self.worker.latest();
        let rect = self.plane_rect(
            self.card.pos.0,
            self.card.pos.1,
            self.card.size.0,
            self.card.size.1,
        );
        let plane = valid_plane(planes[TARGET_CARD].as_deref(), rect);
        if plane.is_none() {
            if let Some(last) = self.card_last.as_ref() {
                let ok = blit_last_frame(&mut self.card.pix, last);
                if ok {
                    let _ = self.card.present();
                    self.layers_dirty = true;
                    self.presented[0] = true;
                    return;
                }
            }
        }
        if profile_on() && plane.is_none() && self.tick_count.is_multiple_of(30) {
            let info = planes[TARGET_CARD].as_ref().map(|p| (p.x, p.y, p.w, p.h, p.gen));
            crate::log_info!("card plane missing: want={:?} got={:?}", rect, info);
        }
        self.last_card_gen = plane.map(|p| p.gen).unwrap_or(0);
        let mut view = self.card_view();
        let (pos, size, scale, zoom) = (
            self.card.pos,
            self.card.size,
            self.scale,
            self.zoom(),
        );
        let (tint_a, tint_luma) = {
            let pal = &self.theme.theme.pal;
            let (ta, rgb) =
                crate::render::glass_fx::effective_tint(pal, self.cfg.glass, self.cfg.material, 0.0);
            (ta, rgb[0] * 0.299 + rgb[1] * 0.587 + rgb[2] * 0.114)
        };
        let sigma = blur_sigma(self.cfg.blur, self.cfg.glass, self.scale);
        let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
        let (blurred, bw, bh, bk) = match plane {
            Some(p) => {
                let (b, (w, h), k) = self.blur_card.get(p, sigma);
                (Some(b), w, h, k)
            }
            None => (None, 0, 0, 1.0),
        };
        let (k_title, k_row) = card_text_light(
            plane, blurred, bw, bh, bk, pos, size, scale, zoom, tint_a, tint_luma,
        );
        view.text_on_dark = k_title;
        view.text_on_dark2 = k_row;
        // The ink colour follows the backdrop: repaint the overlay whenever the
        // polarity flips (e.g. the settings window slides behind the card).
        if (k_title - self.card_ink).abs() > 0.03 || (k_row - self.card_ink2).abs() > 0.03 {
            if profile_on() {
                crate::log_info!(
                    "card ink {:.2}/{:.2} -> {:.2}/{:.2}",
                    self.card_ink,
                    self.card_ink2,
                    k_title,
                    k_row
                );
            }
            self.card_ink = k_title;
            self.card_ink2 = k_row;
            self.card_ui_need = true;
        }
        let bd = Backdrop {
            plane,
            blurred,
            blur_w: bw,
            blur_h: bh,
            blur_k: bk,
            sharp,
        };
        let style = CardStyle {
            theme: &self.theme.theme,
            style: self.cfg.glass,
            material: self.cfg.material,
            refraction: self.cfg.refraction,
            // Without a captured backdrop the de-bleed solve has no desktop to
            // cancel against: paint the fallback glass opaque so the live
            // desktop cannot shine through it sharply.
            surface_alpha: if plane.is_some() { GLASS_ALPHA } else { 1.0 },
            accent_rim: self.cfg.glass_accent_rim,
        };
        let t_glass = Instant::now();
        card::render_glass(&mut self.card.pix, &view, &bd, &style);
        let d_glass = t_glass.elapsed().as_secs_f64() * 1e3;
        let mut d_ui = 0.0;
        if self.card_ui_need {
            let t_ui = Instant::now();
            let brand = accent_brand(
                self.card_brand.as_ref(),
                &mut self.card_brand_tint,
                self.cfg.accent,
                self.theme.theme.is_dark(),
            );
            self.card.ui_pix.data_mut().fill(0);
            card::paint_ui(&mut self.card.ui_pix, &view, &style, &mut self.text, brand);
            self.card_ui_need = false;
            d_ui = t_ui.elapsed().as_secs_f64() * 1e3;
        }
        let t_comp = Instant::now();
        composite_over(&mut self.card.pix, &self.card.ui_pix);
        if plane.is_some() {
            self.card_last = Some(self.card.pix.clone());
        }
        let d_comp = t_comp.elapsed().as_secs_f64() * 1e3;
        let t_pres = Instant::now();
        self.card.present();
        self.layers_dirty = true;
        self.presented[0] = true;
        let d_pres = t_pres.elapsed().as_secs_f64() * 1e3;
        if profile_on() && self.tick_count.is_multiple_of(30) {
            crate::log_info!(
                "card frame: {:.2}ms (glass={:.2} ui={:.2} comp={:.2} present={:.2})",
                prof_t0.elapsed().as_secs_f64() * 1e3,
                d_glass,
                d_ui,
                d_comp,
                d_pres
            );
        }
    }

    // ------------------------------------------------------------------
    // Console: lifecycle, rendering, interaction
    // ------------------------------------------------------------------

    /// Renders the console frame (flat base and/or overlay) if anything changed.
    /// No capture, no blur and no glass shader run for this window.
    fn render_console_now(&mut self, force_ui: bool) {
        let Some(c) = self.console.as_ref() else {
            return;
        };
        let (page, dock_page, studio_tab, hover, pressed, slider_active, base_dirty, ui_need) = (
            c.page,
            c.dock_page,
            c.studio_tab,
            c.hover,
            c.pressed,
            c.slider_active,
            c.base_dirty,
            c.ui_need,
        );
        let need_ui = force_ui || ui_need || base_dirty;
        if !base_dirty && !need_ui {
            return;
        }
        let present_now = Instant::now();
        if !force_ui
            && !base_dirty
            && present_now.duration_since(self.console.as_ref().unwrap().last_present)
                < Duration::from_millis(14)
        {
            return;
        }
        if self.dock_icons.is_empty() && !self.cfg.dock_items.is_empty() {
            self.dock_icons = self.load_dock_icons();
        }
        let cfg = self.cfg.clone();
        let fx = self.console.as_ref().unwrap().anims.fx(self.time);
        // Gallery page state: live world snapshot, sample content per kind and
        // which kinds currently live on the desktop / on the dock.
        let world = self.desk_world.clone();
        let contents = self.gallery_contents();
        let mut gallery_desktop = [false; crate::render::gallery::KINDS];
        let mut gallery_pinned = [false; crate::render::gallery::KINDS];
        for (i, k) in WidgetKind::ALL.iter().enumerate() {
            gallery_desktop[i] = self.cfg.widgets.iter().any(|w| w.kind == *k);
            gallery_pinned[i] = self.cfg.dock_pinned.iter().any(|w| w.kind == *k);
        }
        let gallery_sel = self
            .console
            .as_ref()
            .map(|c| c.widget_sel)
            .unwrap_or(0)
            .min(crate::render::gallery::KINDS - 1);
        let view = ConsoleView {
            scale: self.scale,
            tr: self.tr,
            s: &cfg,
            dock_icons: &self.dock_icons,
            status_line: self.status_line(),
            fx: &fx,
            page,
            dock_page: dock_page.min(console::dock_page_count(cfg.dock_items.len()) - 1),
            studio_tab,
            hover,
            pressed,
            slider_active,
            gallery_sel,
            gallery_desktop,
            gallery_pinned,
            world: &world,
            contents: &contents,
        };
        let t0 = Instant::now();
        if base_dirty {
            let Some(c) = self.console.as_mut() else {
                return;
            };
            console::render_base(&mut c.base_pix, &view, &self.theme.theme);
            c.base_dirty = false;
        }
        let t1 = Instant::now();
        let Some(c) = self.console.as_mut() else {
            return;
        };
        if need_ui {
            let brand = accent_brand(
                self.brand.as_ref(),
                &mut self.brand_tint,
                self.cfg.accent,
                self.theme.theme.is_dark(),
            );
            c.win.ui_pix.data_mut().fill(0);
            console::paint_ui(
                &mut c.win.ui_pix,
                &view,
                &self.theme.theme,
                &mut self.text,
                brand,
            );
            c.ui_need = false;
        }
        let t2 = Instant::now();
        let _ = c.win.present_over(&c.base_pix);
        c.last_present = present_now;
        let t4 = Instant::now();
        if profile_on() {
            crate::log_info!(
                "console frame: base={:.1}ms ui={:.1}ms present={:.1}ms",
                (t1 - t0).as_secs_f64() * 1e3,
                (t2 - t1).as_secs_f64() * 1e3,
                (t4 - t2).as_secs_f64() * 1e3
            );
        }
    }

    fn show_console(&mut self) {
        self.refresh_missing_dock_icons();
        if let Some(c) = &self.console {
            unsafe {
                let _ = ShowWindow(c.win.hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(c.win.hwnd);
            }
            return;
        }
        let (ww, wh) = console::window_size(self.scale);
        let title = crate::sys::to_wide("Glass Home 控制台");
        let ptr: *mut App = self;
        let Some(hwnd) = win::create_app_window(
            CONSOLE_CLASS,
            PCWSTR(title.as_ptr()),
            ww as i32,
            wh as i32,
            ptr.cast(),
        ) else {
            return;
        };
        let Some(win) = Win::attach(hwnd, ww, wh) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        };
        let Some(base_pix) = Pixmap::new(ww, wh) else {
            return;
        };
        let pos = self.console_initial_position(ww, wh);
        let mut win = win;
        win.pos = pos;
        let mut anims = ConsoleAnims::new(&self.cfg);
        anims.intro.jump(0.0);
        anims.intro.to(1.0);
        self.console = Some(ConsoleState {
            win,
            base_pix,
            anims,
            page: console::PAGE_WIDGETS,
            dock_page: 0,
            studio_tab: 0,
            hover: ConsoleHit::None,
            pressed: ConsoleHit::None,
            slider_active: None,
            widget_sel: 0,
            base_dirty: true,
            ui_need: true,
            last_present: Instant::now() - Duration::from_secs(1),
        });
        // window icon + taskbar presence
        unsafe {
            if let Some(h) = self.hicon_big {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    WPARAM(ICON_BIG as usize),
                    LPARAM(h.0 as isize),
                );
            }
            if let Some(h) = self.hicon_small {
                let _ = SendMessageW(
                    hwnd,
                    WM_SETICON,
                    WPARAM(ICON_SMALL as usize),
                    LPARAM(h.0 as isize),
                );
            }
        }
        win::resize_window(hwnd, pos.0, pos.1, ww as i32, wh as i32, None);
        self.update_targets();
        self.render_console_now(true);
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        }
        self.force_render = true;
        crate::log_info!("console open at ({},{}) size={}x{}", pos.0, pos.1, ww, wh);
    }

    fn console_initial_position(&self, ww: u32, wh: u32) -> (i32, i32) {
        if let (Some(lx), Some(ly)) = (self.cfg.console_x, self.cfg.console_y) {
            let (x, y) = (
                (lx * self.scale).round() as i32,
                (ly * self.scale).round() as i32,
            );
            let wa = work_area_near(x + ww as i32 / 2, y + wh as i32 / 2);
            return (
                x.clamp(wa.left, (wa.right - ww as i32).max(wa.left)),
                y.clamp(wa.top, (wa.bottom - wh as i32).max(wa.top)),
            );
        }
        // centre on the monitor that hosts the recycle widget
        let wa = work_area_near(
            self.card.pos.0 + self.card.size.0 as i32 / 2,
            self.card.pos.1 + self.card.size.1 as i32 / 2,
        );
        (
            wa.left + (wa.right - wa.left - ww as i32) / 2,
            wa.top + (wa.bottom - wa.top - wh as i32) / 2,
        )
    }

    fn hide_console(&mut self) {
        let Some(c) = self.console.take() else { return };
        let hwnd = c.win.hwnd;
        win::hide_window(hwnd);
        drop(c);
        unsafe {
            let _ = RevokeDragDrop(hwnd);
            let _ = DestroyWindow(hwnd);
        }
        self.after_widget_removed();
    }

    fn toggle_console(&mut self) {
        if self.console.is_some() {
            self.hide_console();
        } else {
            self.show_console();
        }
    }

    fn on_console_hit(&mut self, hit: ConsoleHit) {
        match hit {
            ConsoleHit::Close | ConsoleHit::Minimize => self.hide_console(),
            ConsoleHit::Nav(i) => {
                let page = console::nav_page(i);
                if let Some(c) = &mut self.console {
                    let changed = c.page != page;
                    if changed {
                        c.page = page;
                        c.anims.page_t.jump(0.0);
                        c.anims.page_t.to(1.0);
                        c.hover = ConsoleHit::None;
                        c.pressed = ConsoleHit::None;
                        c.slider_active = None;
                        c.ui_need = true;
                        c.base_dirty = true;
                    }
                }
                self.force_render = true;
            }
            ConsoleHit::StudioTab(i) => {
                if let Some(c) = &mut self.console {
                    let i = i.min(console::STUDIO_TAB_COUNT - 1);
                    if c.studio_tab != i {
                        c.studio_tab = i;
                        c.hover = ConsoleHit::None;
                        c.pressed = ConsoleHit::None;
                        c.slider_active = None;
                        c.anims.page_t.jump(0.0);
                        c.anims.page_t.to(1.0);
                        c.ui_need = true;
                        c.base_dirty = true;
                    }
                }
                self.force_render = true;
            }
            ConsoleHit::SizeCell(i) => self.set_size(SizePreset::ALL[i]),
            ConsoleHit::StyleCell(i) => self.set_glass(GlassStyle::ALL[i]),
            ConsoleHit::Swatch(i) => self.set_accent(Accent::ALL[i]),
            ConsoleHit::ThemeCell(i) => self.set_theme(ThemeMode::ALL[i]),
            ConsoleHit::Toggle(i) => self.toggle_setting(i),
            ConsoleHit::DockToggle(i) => {
                let on = !console::dock_toggle_bool(&self.cfg, i);
                self.set_dock_option(i, on);
            }
            ConsoleHit::StatusToggle(i) => {
                let on = !console::status_toggle_bool(&self.cfg, i);
                console::set_status_toggle(&mut self.cfg, i, on);
                self.mark_dirty();
                self.build_status_data();
                self.status_dirty = true;
                self.console_changed_refresh();
            }
            ConsoleHit::StatusTriggerCell(i) => {
                let t = TopBarTrigger::ALL[i.min(TopBarTrigger::ALL.len() - 1)];
                if self.cfg.top_bar_trigger != t {
                    self.cfg.top_bar_trigger = t;
                    self.status_hot_at = None;
                    self.mark_dirty();
                    self.console_changed_refresh();
                }
            }
            ConsoleHit::TopBarModeCell(i) => {
                let m = TopBarMode::ALL[i.min(TopBarMode::ALL.len() - 1)];
                self.set_top_bar_mode(m);
                self.console_changed_refresh();
            }
            ConsoleHit::TopBarFsCell(i) => {
                let m = TopBarFullscreenMode::ALL[i.min(TopBarFullscreenMode::ALL.len() - 1)];
                self.set_top_bar_fullscreen_mode(m);
                self.console_changed_refresh();
            }
            ConsoleHit::Reset => self.reset_appearance(),
            ConsoleHit::RemoveItem(slot) => {
                let idx = self
                    .console
                    .as_ref()
                    .map(|c| c.dock_page * console::DOCK_PAGE_SIZE + slot)
                    .unwrap_or(slot);
                self.remove_dock_item(idx);
            }
            ConsoleHit::DockTile(slot) => {
                let idx = self
                    .console
                    .as_ref()
                    .map(|c| c.dock_page * console::DOCK_PAGE_SIZE + slot)
                    .unwrap_or(slot);
                self.launch_dock_index(idx);
            }
            ConsoleHit::DockPagePrev | ConsoleHit::DockPageNext => {
                let delta = if matches!(hit, ConsoleHit::DockPagePrev) {
                    -1isize
                } else {
                    1isize
                };
                let total = console::dock_page_count(self.cfg.dock_items.len());
                if let Some(c) = &mut self.console {
                    let next = (c.dock_page as isize + delta)
                        .clamp(0, total.saturating_sub(1) as isize)
                        as usize;
                    if c.dock_page != next {
                        c.dock_page = next;
                        c.hover = ConsoleHit::None;
                        c.pressed = ConsoleHit::None;
                        c.ui_need = true;
                    }
                }
                self.force_render = true;
            }
            ConsoleHit::AddApp => self.open_launcher(),
            ConsoleHit::OpenConfig => self.open_config_dir(),
            ConsoleHit::GallerySelect(i) => {
                if let Some(c) = &mut self.console {
                    if c.widget_sel != i {
                        c.widget_sel = i;
                        c.ui_need = true;
                        c.base_dirty = true;
                    }
                }
            }
            ConsoleHit::GalleryAdd => {
                let sel = self
                    .console
                    .as_ref()
                    .map(|c| c.widget_sel)
                    .unwrap_or(0)
                    .min(WidgetKind::ALL.len() - 1);
                let kind = WidgetKind::ALL[sel];
                if kind == WidgetKind::DeskFiles {
                    // Document shelves are additive: every click adds another
                    // independent instance instead of toggling the first one.
                    self.desk_add_widget(kind);
                } else if let Some(ci) = self.cfg.widgets.iter().position(|w| w.kind == kind) {
                    self.desk_remove_widget(ci);
                } else {
                    self.desk_add_widget(kind);
                }
                self.console_changed_refresh();
            }
            ConsoleHit::GalleryPin => {
                let sel = self
                    .console
                    .as_ref()
                    .map(|c| c.widget_sel)
                    .unwrap_or(0)
                    .min(WidgetKind::ALL.len() - 1);
                let kind = WidgetKind::ALL[sel];
                self.gallery_toggle_pin(kind);
                self.console_changed_refresh();
            }
            _ => {}
        }
    }

    /// Keeps the open console's gallery badges in sync after the widget
    /// configuration changed from the gallery page.
    fn console_changed_refresh(&mut self) {
        if let Some(c) = &mut self.console {
            c.ui_need = true;
            c.base_dirty = true;
        }
        self.force_render = true;
    }

    /// Gallery page "Pin to dock / Unpin": pins an existing desktop widget,
    /// creates a pinned widget, or moves a pinned widget back to the desktop.
    fn gallery_toggle_pin(&mut self, kind: WidgetKind) {
        if !self.gpu_full() {
            return;
        }
        if kind == WidgetKind::DeskFiles {
            // Allow several file shelves pinned to the Dock as separate
            // bubbles; removal stays available from each bubble's menu.
            if self.cfg.widgets.len() + self.cfg.dock_pinned.len() >= widgets::MAX_WIDGETS {
                return;
            }
            let size = kind.default_size();
            self.cfg.dock_pinned.push(WidgetCfg::new(kind, size, 0, 0));
            self.cfg_dirty_at = Some(Instant::now());
            self.ensure_desktop_widgets();
            self.layout_dock_pins();
            self.update_targets();
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
            return;
        }
        if let Some(pcfg) = self.cfg.dock_pinned.iter().position(|w| w.kind == kind) {
            if let Some(idx) = self.dock_pins.iter().position(|d| d.cfg == pcfg) {
                self.unpin_pinned_widget(idx);
            } else {
                self.cfg.dock_pinned.remove(pcfg);
                for d in &mut self.dock_pins {
                    if d.cfg > pcfg {
                        d.cfg -= 1;
                    }
                }
                self.cfg_dirty_at = Some(Instant::now());
            }
            return;
        }
        if let Some(ci) = self.cfg.widgets.iter().position(|w| w.kind == kind) {
            if let Some(idx) = self.desk.iter().position(|d| d.cfg == ci) {
                self.pin_desktop_widget(idx, 0);
                return;
            }
        }
        if self.cfg.widgets.len() + self.cfg.dock_pinned.len() >= widgets::MAX_WIDGETS {
            return;
        }
        let size = kind.default_size();
        self.cfg.dock_pinned.push(WidgetCfg::new(kind, size, 0, 0));
        self.cfg_dirty_at = Some(Instant::now());
        self.ensure_desktop_widgets();
        self.layout_dock_pins();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
    }

    /// Applies a slider value: appearance sliders use their own index, dock
    /// sliders are encoded as `100 + i` while dragging.
    fn apply_console_slider(&mut self, id: usize, norm: f32) {
        if id >= 300 {
            console::apply_top_bar_slider(&mut self.cfg, id - 300, norm);
            self.status_dirty = true;
            return;
        }
        if id >= 200 {
            console::apply_desk_slider(&mut self.cfg, id - 200, norm);
            if self.desk_sync_at.is_none() {
                self.desk_sync_at = Some(Instant::now());
            }
            return;
        }
        if id >= 100 {
            let idx = id - 100;
            console::apply_dock_slider(&mut self.cfg, idx, norm);
            if idx == 0 || idx == 5 {
                // Icon size changes the strip geometry; bottom gap (idx 5)
                // moves the whole dock (and its attached bubbles) vertically.
                self.relayout_dock();
            } else {
                if let Some(d) = &mut self.dock {
                    d.ui_need = true;
                }
                if idx == 2 || idx == 3 {
                    // Dock corner / material need a glass refresh on the dock.
                    self.force_render = true;
                }
            }
        } else {
            console::apply_slider(&mut self.cfg, id, norm);
            // Global material also drives the top status bar glass.
            if id == 0 {
                self.status_dirty = true;
            }
        }
    }

    fn on_console_mouse(&mut self, msg: u32, lp: LPARAM) {
        let Some(c) = &self.console else { return };
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let (lx, ly) = console::logical_point(
            x as f32,
            y as f32,
            c.win.size.0 as f32,
            c.win.size.1 as f32,
            self.scale,
        );
        let page = c.page;
        let studio_tab = c.studio_tab;
        let dock_page = c.dock_page;
        let hit = console::hit_test_page(
            page,
            lx,
            ly,
            self.cfg.dock_items.len(),
            studio_tab,
            dock_page,
        );
        let slider_id = match hit {
            ConsoleHit::Slider(5) if page == console::PAGE_DOCK => Some(105),
            ConsoleHit::Slider(i) if page == console::PAGE_STUDIO => {
                let count = console::studio_slider_count(studio_tab);
                if i >= count {
                    None
                } else if studio_tab == 0 {
                    // Mist has no refraction: its slider is inert.
                    if self.cfg.glass == GlassStyle::Mist && i == 3 {
                        None
                    } else {
                        Some(i)
                    }
                } else if studio_tab == 1 {
                    Some(100 + i)
                } else if studio_tab == 2 {
                    Some(200 + i)
                } else {
                    Some(300 + i)
                }
            }
            _ => None,
        };
        match msg {
            WM_MOUSEMOVE => {
                let mut changed = false;
                let active = self.console.as_ref().and_then(|c| c.slider_active);
                if let Some(id) = active {
                    let norm = console::slider_value_at(lx);
                    self.apply_console_slider(id, norm);
                    if let Some(c) = &mut self.console {
                        if id >= 300 {
                            c.anims.top_bar_slider[id - 300].jump(norm);
                        } else if id >= 200 {
                            c.anims.desk_slider[id - 200].jump(norm);
                        } else if id >= 100 {
                            c.anims.dock_slider[id - 100].jump(norm);
                        } else {
                            c.anims.slider[id].jump(norm);
                        }
                        c.ui_need = true;
                    }
                    changed = true;
                } else if let Some(c) = &mut self.console {
                    if c.hover != hit {
                        c.hover = hit;
                        c.ui_need = true;
                        changed = true;
                    }
                }
                if changed {
                    // Sliders only touch the console overlay: the cached flat
                    // base layer stays untouched. Plain hover changes only need
                    // the console overlay redrawn. Appearance sliders also need
                    // the desktop widgets repainted, but throttled to ~15 fps so
                    // the settings window itself stays at 60 fps.
                    if let Some(id) = active {
                        self.cfg_dirty_at = Some(Instant::now());
                        if id >= 300 {
                            self.status_dirty = true;
                        } else if id >= 200 {
                            if self.desk_sync_at.is_none() {
                                self.desk_sync_at = Some(Instant::now());
                            }
                        } else if id >= 100 {
                            if let Some(d) = &mut self.dock {
                                d.ui_need = true;
                            }
                        } else if self.widget_sync_at.is_none() {
                            self.widget_sync_at = Some(Instant::now());
                        }
                    }
                }
            }
            WM_LBUTTONDOWN => {
                let hwnd = c.win.hwnd;
                let mut capture = false;
                if let Some(id) = slider_id {
                    let norm = console::slider_value_at(lx);
                    self.apply_console_slider(id, norm);
                    if let Some(c) = &mut self.console {
                        if id >= 300 {
                            c.anims.top_bar_slider[id - 300].jump(norm);
                        } else if id >= 200 {
                            c.anims.desk_slider[id - 200].jump(norm);
                        } else if id >= 100 {
                            c.anims.dock_slider[id - 100].jump(norm);
                        } else {
                            c.anims.slider[id].jump(norm);
                        }
                        c.slider_active = Some(id);
                        c.pressed = hit;
                        c.ui_need = true;
                    }
                    capture = true;
                } else if let Some(c) = &mut self.console {
                    c.pressed = hit;
                    if hit != ConsoleHit::None {
                        capture = true;
                    }
                    c.ui_need = true;
                }
                if capture {
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
                if slider_id.is_some() {
                    self.mark_dirty_light(false);
                } else {
                    self.force_render = true;
                }
            }
            WM_LBUTTONUP => {
                let pressed = self
                    .console
                    .as_mut()
                    .map(|c| std::mem::replace(&mut c.pressed, ConsoleHit::None))
                    .unwrap_or(ConsoleHit::None);
                let slider = self.console.as_mut().and_then(|c| c.slider_active.take());
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(id) = slider {
                    let norm = console::slider_value_at(lx);
                    self.apply_console_slider(id, norm);
                    if let Some(c) = &mut self.console {
                        if id >= 300 {
                            let idx = id - 300;
                            c.anims.top_bar_slider[idx]
                                .to(console::top_bar_slider_norm(&self.cfg, idx));
                        } else if id >= 200 {
                            let idx = id - 200;
                            c.anims.desk_slider[idx].to(console::desk_slider_norm(&self.cfg, idx));
                        } else if id >= 100 {
                            let idx = id - 100;
                            c.anims.dock_slider[idx].to(console::dock_slider_norm(&self.cfg, idx));
                        } else {
                            c.anims.slider[id].to(norm);
                        }
                        c.ui_need = true;
                    }
                    if (200..300).contains(&id) {
                        self.desk_sync_at = None;
                        self.desk_apply_settings();
                    }
                    if id >= 300 {
                        self.status_dirty = true;
                    }
                    self.widget_sync_at = None;
                    self.mark_dirty_light(false);
                } else if pressed == hit && pressed != ConsoleHit::None {
                    self.on_console_hit(pressed);
                }
            }
            WM_CAPTURECHANGED => {
                let mut desk_changed = false;
                if let Some(c) = &mut self.console {
                    c.pressed = ConsoleHit::None;
                    if let Some(id) = c.slider_active.take() {
                        if id >= 300 {
                            let idx = id - 300;
                            c.anims.top_bar_slider[idx]
                                .to(console::top_bar_slider_norm(&self.cfg, idx));
                        } else if id >= 200 {
                            let idx = id - 200;
                            c.anims.desk_slider[idx].to(console::desk_slider_norm(&self.cfg, idx));
                            desk_changed = true;
                        } else if id >= 100 {
                            let idx = id - 100;
                            c.anims.dock_slider[idx].to(console::dock_slider_norm(&self.cfg, idx));
                        } else {
                            c.anims.slider[id].to(console::slider_norm(&self.cfg, id));
                        }
                        c.ui_need = true;
                    }
                }
                if desk_changed {
                    self.desk_sync_at = None;
                    self.desk_apply_settings();
                }
            }
            _ => {}
        }
    }

    fn on_console_moved(&mut self) {
        // The settings window is a layered surface: Windows moves the window
        // and its uploaded surface natively, so a move needs no repaint, no
        // layer-snapshot rebuild and no capture request — only the cached
        // position (for hit-testing / saving) is updated. Repainting here was
        // what made dragging the settings window feel sluggish.
        let Some(c) = &self.console else { return };
        let (x, y, w, h) = win::window_rect(c.win.hwnd);
        if (x, y) == c.win.pos && (w as u32, h as u32) == c.win.size {
            return;
        }
        if let Some(c) = &mut self.console {
            c.win.pos = (x, y);
        }
        self.cfg_dirty_at = Some(Instant::now());
    }

    // ------------------------------------------------------------------
    // Dock widget
    // ------------------------------------------------------------------

    /// Pinned Dock slots (configuration limit).
    fn dock_pinned_len(&self) -> usize {
        self.cfg.dock_items.len().min(DOCK_MAX)
    }

    /// Displayed Dock slots: pinned apps followed by temporary tiles for
    /// unpinned running applications (capped at DOCK_DISPLAY_MAX).
    fn dock_len(&self) -> usize {
        self.dock_display_items.len().min(DOCK_DISPLAY_MAX)
    }

    /// Width occupied by Dock-attached widget bubbles on the left side, right
    /// side and top row, for a given effective Dock icon size.
    fn dock_pin_extents_for_icon(&self, icon: f32) -> (f32, f32, f32) {
        const GAP: f32 = 10.0;
        let (mut left, mut right, mut top) = (0.0f32, 0.0f32, 0.0f32);
        let (mut lc, mut rc, mut tc) = (0usize, 0usize, 0usize);
        let mut add = |side: i8, w: f32| match side.signum() {
            -1 => {
                if lc > 0 {
                    left += GAP;
                }
                left += w;
                lc += 1;
            }
            1 => {
                if rc > 0 {
                    right += GAP;
                }
                right += w;
                rc += 1;
            }
            _ => {
                if tc > 0 {
                    top += GAP;
                }
                top += w;
                tc += 1;
            }
        };
        for w in &self.cfg.dock_pinned {
            let (bw, _) = widgets::dock_face::dock_size(w.kind, icon);
            add(w.dock_side, bw);
        }
        if self.cfg.card_snap != 0 {
            let (bw, _) = widgets::dock_face::dock_size(WidgetKind::Clock, icon);
            add(self.cfg.card_snap, bw);
        }
        (left, right, top)
    }

    /// Effective logical icon size: the user's preferred size until the Dock
    /// (plus any left/right widget bubbles and the top row) reaches the screen
    /// width, then shrinks so everything fits on screen together.
    fn compute_dock_icon(&self, n: usize, pinned_n: usize) -> f32 {
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        let (cx, cy) = self
            .dock
            .as_ref()
            .map(|d| (d.win.pos.0 + d.win.size.0 as i32 / 2, d.win.pos.1))
            .unwrap_or((vx + vw / 2, vy + vh / 2));
        let wa = work_area_near(cx, cy);
        let s = self.scale.max(0.1);
        let max_total = (((wa.right - wa.left) as f32) / s - 12.0).max(160.0);
        let max_body = (max_total - 2.0 * dock::DOCK_PAD).max(120.0);
        let pinned_n = pinned_n.min(n);
        let mut icon = dock::fit_icon(
            n,
            pinned_n,
            self.cfg.dock_icon,
            &self.cfg.dock_widgets,
            max_body,
        );
        // Also reserve horizontal room for bubbles attached to either side of
        // the Dock (and keep the top row within the screen as well). The Dock
        // capsule is centred on the work area, so both side rows get the same
        // half-width budget: the wider row must fit from the capsule edge to
        // the screen edge, otherwise the narrower side would push it off.
        for _ in 0..24 {
            let body = dock::metrics_pinned(n, pinned_n, icon, &self.cfg.dock_widgets).body_w;
            let (lw, rw, top) = self.dock_pin_extents_for_icon(icon);
            let gap = 10.0;
            let side = lw.max(rw);
            let total = body + if side > 0.0 { 2.0 * (gap + side) } else { 0.0 };
            let widest = total.max(top);
            if widest <= max_total || icon <= dock::ICON_FIT_MIN {
                break;
            }
            let factor = (max_total * 0.995 / widest).clamp(0.82, 0.98);
            let next = (icon * factor).max(dock::ICON_FIT_MIN);
            if (next - icon).abs() < 0.01 {
                break;
            }
            icon = next;
        }
        icon
    }

    /// Extracts (or reuses) the real application icon of every pinned app.
    fn load_dock_icons(&mut self) -> HashMap<String, IconImage> {
        let mut map = HashMap::new();
        for it in &self.cfg.dock_items {
            if map.contains_key(&it.target) {
                continue;
            }
            let pm = if it.target == "rg:console" {
                accent_brand(
                    self.brand.as_ref(),
                    &mut self.brand_tint,
                    self.cfg.accent,
                    self.theme.theme.is_dark(),
                )
                .and_then(|b| b.render_px(64))
            } else {
                appicon::load_icon(&it.target)
            };
            if let Some(p) = pm {
                map.insert(it.target.clone(), IconImage::new(p));
            }
        }
        map
    }

    /// Retries any pinned-app icon that failed to load earlier (for example
    /// when the shell wasn't ready yet during a very early autostart).
    fn refresh_missing_dock_icons(&mut self) {
        let targets: Vec<String> = self
            .cfg
            .dock_items
            .iter()
            .map(|it| it.target.clone())
            .filter(|t| !self.dock_icons.contains_key(t))
            .collect();
        if targets.is_empty() {
            return;
        }
        let mut changed = false;
        for target in targets {
            let pm = if target == "rg:console" {
                accent_brand(
                    self.brand.as_ref(),
                    &mut self.brand_tint,
                    self.cfg.accent,
                    self.theme.theme.is_dark(),
                )
                .and_then(|b| b.render_px(64))
            } else {
                appicon::load_icon(&target)
            };
            if let Some(p) = pm {
                self.dock_icons.insert(target, IconImage::new(p));
                changed = true;
            }
        }
        if changed {
            if let Some(d) = &mut self.dock {
                d.ui_need = true;
            }
            if let Some(c) = &mut self.console {
                c.ui_need = true;
                c.base_dirty = true;
            }
            self.force_render = true;
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
        }
    }

    fn open_dock(&mut self) {
        if self.dock.is_some() {
            return;
        }
        let n = self.dock_len();
        let pinned_n = self.dock_pinned_len().min(n);
        let icon = self.compute_dock_icon(n, pinned_n);
        self.dock_fit_icon = icon;
        let (ww, wh) = dock::window_size_pinned(
            self.scale,
            n,
            pinned_n,
            icon,
            &self.cfg.dock_widgets,
        );
        let title = crate::sys::to_wide("Glass Home Dock");
        let Some((hwnd, mut win)) = self.create_widget(
            TARGET_DOCK,
            DOCK_CLASS,
            PCWSTR(title.as_ptr()),
            WINDOW_EX_STYLE(0),
            ww,
            wh,
        ) else {
            return;
        };
        win.pos = self.dock_initial_position(ww, wh);
        let dock_z = if self.dock_layer_topmost() {
            Some(Z_TOPMOST)
        } else {
            Some(Z_NOTOPMOST)
        };
        win::resize_window(hwnd, win.pos.0, win.pos.1, ww as i32, wh as i32, dock_z);
        let drop_shared = dnd::new_state();
        let drop_target = dnd::register(hwnd, drop_shared.clone());
        self.dock_icons = self.load_dock_icons();
        let mut anims = DockAnims::new();
        anims.intro.jump(0.0);
        anims.intro.to(1.0);
        self.dock = Some(DockState {
            win,
            anims,
            hover_idx: None,
            hover_fn: None,
            pressed: None,
            pressed_fn: None,
            drag: None,
            drop_shared,
            _drop_target: drop_target,
            closing: false,
            ui_need: true,
            glass_need: false,
            pointer_in: false,
            click_through: false,
            region_limited: false,
            region_key: 0,
            plane_gen: 0,
            running: [false; DOCK_DISPLAY_MAX],
            activity: [0u8; DOCK_DISPLAY_MAX],
            foreground: None,
            hint: None,
            glass: None,
            glass_key: 0,
            last_frame: Instant::now() - Duration::from_secs(1),
        });
        self.refresh_dock_proc_targets();
        self.rebuild_dock_windows();
        self.update_targets();
        self.layout_dock_group();
        let over_body = self.dock_cursor_in_body();
        self.sync_dock_click_through(over_body);
        self.sync_dock_window_region(over_body);
        if !self.cfg.dock_topmost {
            self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        }
        win::show_no_activate(hwnd);
        self.force_render = true;
        crate::log_info!(
            "dock open at ({},{}) size={}x{} items={}",
            self.dock.as_ref().unwrap().win.pos.0,
            self.dock.as_ref().unwrap().win.pos.1,
            ww,
            wh,
            self.dock_len()
        );
    }

    /// Logical x of the centre of the whole dock capsule inside its window.
    /// The complete capsule (apps + separator + app library entry) is what
    /// gets centred on the work area, so the Dock stays visually centred.
    fn dock_center_x(&self, m: &dock::Metrics) -> f32 {
        dock::DOCK_PAD + m.body_w * 0.5
    }

    fn dock_initial_position(&self, _ww: u32, _wh: u32) -> (i32, i32) {
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        let wa = work_area_near(vx + vw / 2, vy + vh / 2);
        let s = self.scale;
        let n = self.dock_len();
        let pinned_n = self.dock_pinned_len().min(n);
        let icon = self.dock_fit_icon;
        let m = dock::metrics_pinned(n, pinned_n, icon, &self.cfg.dock_widgets);
        let anchor = self.dock_center_x(&m);
        let screen_cx = wa.left + (wa.right - wa.left) / 2;
        let x = screen_cx - (anchor * s).round() as i32;
        // Revealed dock body bottom sits `dock_bottom` logical px above the
        // work-area bottom (default 10 px, adjustable in Appearance).
        let bottom_gap = self
            .cfg
            .dock_bottom
            .clamp(crate::config::DOCK_BOTTOM_RANGE.0, crate::config::DOCK_BOTTOM_RANGE.1);
        let body_bottom_from_top = dock::revealed_bottom(icon) * s;
        let y = wa.bottom
            - (bottom_gap * s).round() as i32
            - body_bottom_from_top.round() as i32;
        (x, y.clamp(wa.top, wa.bottom))
    }

    /// Re-fits the dock window after the item count, icon size or bottom gap
    /// changed, keeping the whole capsule centred and bottom-anchored.
    fn relayout_dock(&mut self) {
        let n = self.dock_len();
        let pinned_n = self.dock_pinned_len().min(n);
        let icon = self.compute_dock_icon(n, pinned_n);
        self.dock_fit_icon = icon;
        let m = dock::metrics_pinned(n, pinned_n, icon, &self.cfg.dock_widgets);
        let (ww, wh) = dock::window_size_pinned(
            self.scale,
            n,
            pinned_n,
            icon,
            &self.cfg.dock_widgets,
        );
        let s = self.scale;
        let anchor = self.dock_center_x(&m) * s;
        let bottom_gap = self
            .cfg
            .dock_bottom
            .clamp(crate::config::DOCK_BOTTOM_RANGE.0, crate::config::DOCK_BOTTOM_RANGE.1);
        let revealed = dock::revealed_bottom(icon) * s;
        let layer_top = self.dock_layer_topmost();
        let Some(d) = &mut self.dock else {
            return;
        };
        let wa = work_area_near(d.win.pos.0 + d.win.size.0 as i32 / 2, d.win.pos.1);
        let screen_cx = wa.left + (wa.right - wa.left) / 2;
        let nx = screen_cx - anchor.round() as i32;
        let ny = (wa.bottom - (bottom_gap * s).round() as i32 - revealed.round() as i32)
            .clamp(wa.top, wa.bottom);
        if (ww, wh) == d.win.size {
            // Same size: still re-centre and apply the bottom-gap slider.
            let moved_x = nx != d.win.pos.0;
            let moved_y = ny != d.win.pos.1;
            if moved_x || moved_y {
                d.win.pos = (nx, ny);
                let hwnd = d.win.hwnd;
                let z = if layer_top {
                    Some(Z_TOPMOST)
                } else {
                    None
                };
                win::move_window(hwnd, nx, ny, z);
            }
            d.ui_need = true;
            if moved_x || moved_y {
                self.layout_dock_group();
                self.layout_dock_pins();
                self.update_targets();
                if !self.cfg.dock_topmost {
                    self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
                }
            }
            return;
        }
        if !d.win.resize(ww, wh) {
            return;
        }
        d.win.pos = (nx, ny);
        d.hover_idx = None;
        d.hover_fn = None;
        d.pressed = None;
        d.pressed_fn = None;
        d.drag = None;
        d.ui_need = true;
        let hwnd = d.win.hwnd;
        let dock_z = if layer_top {
            Some(Z_TOPMOST)
        } else {
            None
        };
        win::resize_window(hwnd, nx, ny, ww as i32, wh as i32, dock_z);
        self.after_widget_removed();
        self.layout_dock_group();
        self.layout_dock_pins();
        self.update_targets();
        if !self.cfg.dock_topmost {
            self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        }
    }

    fn teardown_dock(&mut self) {
        let Some(d) = self.dock.take() else { return };
        let hwnd = d.win.hwnd;
        win::hide_window(hwnd);
        drop(d);
        unsafe {
            let _ = RevokeDragDrop(hwnd);
            let _ = DestroyWindow(hwnd);
        }
        self.gpu_detach(TARGET_DOCK);
        self.after_widget_removed();
    }

    fn after_widget_removed(&mut self) {
        // Without a dock the recycle widget cannot stay a dock bubble: return
        // it to its normal card window.
        if self.dock.is_none() && self.cfg.card_snap != 0 {
            let (ww, wh) = card::window_size(self.scale, self.cfg.size.zoom());
            let old_cx = self.card.pos.0 + self.card.size.0 as i32 / 2;
            let old_cy = self.card.pos.1 + self.card.size.1 as i32 / 2;
            if self.card.size != (ww, wh) && self.card.resize(ww, wh) {
                let (cx, cy) = (old_cx, old_cy);
                let nx = cx - ww as i32 / 2;
                let ny = cy - wh as i32 / 2;
                self.card.pos = (nx, ny);
                self.cfg.x = Some(nx as f32 / self.scale);
                self.cfg.y = Some(ny as f32 / self.scale);
                win::resize_window(self.hwnd, nx, ny, ww as i32, wh as i32, None);
                self.card_ui_need = true;
            }
            // Without a dock there is nothing to snap to: clear the snap state
            // and any hover/preview leftovers so the next frame is a clean
            // normal card (never a stale bubble overlay).
            self.cfg.card_snap = 0;
            self.card_preview = None;
            self.dock_preview = None;
            self.pin_preview = false;
            self.pin_hint_hide();
            self.pressed = None;
            self.bubble_press = None;
            self.hover_btn = None;
            self.an.hover.to(0.0);
            self.an.h_open.to(0.0);
            self.an.h_empty.to(0.0);
            self.an.h_cancel.to(0.0);
            self.an.h_delete.to(0.0);
            self.an.p_open.to(0.0);
            self.an.p_empty.to(0.0);
            self.an.confirm.to(0.0);
            self.card_ui_need = true;
            self.cfg_dirty_at = Some(Instant::now());
        }
        // drop targets and self layers for windows that no longer exist
        self.update_targets();
        self.layout_dock_group();
        self.rebuild_layers_snapshot();
        self.force_render = true;
        self.card_ui_need = true;
        if let Some(c) = &mut self.console {
            c.ui_need = true;
        }
    }

    fn rebuild_layers_snapshot(&mut self) {
        let mut layers: Vec<SelfLayer> = Vec::new();
        if let Some(px) = self.card.snap.clone() {
            layers.push(SelfLayer {
                target: TARGET_CARD,
                x: self.card.pos.0,
                y: self.card.pos.1,
                w: self.card.size.0 as usize,
                h: self.card.size.1 as usize,
                px,
            });
        }
        if let Some(d) = &self.dock {
            if let Some(px) = d.win.snap.clone() {
                layers.push(SelfLayer {
                    target: TARGET_DOCK,
                    x: d.win.pos.0,
                    y: d.win.pos.1,
                    w: d.win.size.0 as usize,
                    h: d.win.size.1 as usize,
                    px,
                });
            }
        }
        self.layers_epoch = self.layers_epoch.wrapping_add(1);
        let epoch = self.layers_epoch;
        let arc = Arc::new(layers);
        self.layers_ui = Arc::clone(&arc);
        self.layers_arc = Arc::clone(&arc);
        self.worker.publish_layers(arc, epoch);
        self.layers_dirty = true;
    }

    /// Flushes the compositor after widget frames were uploaded and tells the
    /// capture thread to grab the frame that is now on screen. Until it
    /// answers (`WM_PLANES_READY`) the widgets do not present again, so every
    /// grab is un-blended against the exact frame that produced it.
    fn commit_frame(&mut self) {
        if !self.layers_dirty || !self.cfg.live || self.dragging.is_some() {
            return;
        }
        // Publish both widget snapshots as one consistent layer set right
        // before waking the capture threads (one publish per frame instead of
        // one per widget).
        self.rebuild_layers_snapshot();
        self.layers_dirty = false;
        let now = Instant::now();
        for i in 0..2 {
            if std::mem::take(&mut self.presented[i]) {
                self.grab_pending[i] = Some(now);
            }
        }
        // No DwmFlush here: the UI thread must never block on the compositor
        // (that made dragging the settings window stutter). The capture
        // threads pick the snapshot that actually matches the frame on
        // screen by comparing opaque pixels, so they simply consume this
        // signal once the upload has been composed.
        self.worker.signal_grab();
    }

    /// `WM_PLANES_READY`: the capture thread finished a grab; render whatever
    /// needs a fresh frame right away instead of waiting for the timer tick.
    fn on_planes_ready(&mut self, target: Option<usize>) {
        if profile_on() {
            static LAST: Mutex<Option<Instant>> = Mutex::new(None);
            if let Ok(mut l) = LAST.lock() {
                let now = Instant::now();
                if let Some(t) = *l {
                    let dt = now.duration_since(t).as_secs_f64() * 1e3;
                    if dt > 12.0 && dt < 60.0 {
                        static CNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                        if CNT.fetch_add(1, Ordering::Relaxed).is_multiple_of(20) {
                            crate::log_info!("planes_ready interval {:.1}ms", dt);
                        }
                    }
                }
                *l = Some(now);
            }
        }
        if let Some(t) = target {
            if t == TARGET_CARD {
                self.grab_pending[0] = None;
            } else if t == TARGET_DOCK {
                self.grab_pending[1] = None;
            }
        }
        // Only render what actually changed since the last frame: the spring
        // animations are advanced by `tick`, never here. The settings window
        // is not part of the capture loop at all, so it is only painted by the
        // tick timer — repainting it here made console animations render once
        // per capture round (~100 Hz) instead of once per tick.
        self.render_widgets_now(false);
        self.commit_frame();
    }

    /// Renders the desktop widgets (card + dock) when they need a new frame.
    /// `stepped` is true on timer ticks (animations were just advanced) and
    /// false when called from `WM_PLANES_READY` (only fresh backdrops matter).
    fn render_widgets_now(&mut self, stepped: bool) {
        if self.dragging.is_some() {
            return;
        }
        let an_active = stepped
            && (self.an.active()
                || self.an.ripple_active
                || self.an.roll_active
                || self.toast.is_some());
        if an_active || self.force_render {
            self.card_ui_need = true;
        }
        // The GPU path publishes planes from its own pump, never from the
        // worker: there the last rendered generation is the current one.
        let card_gen = if self.cfg.live && !self.gpu_full() {
            let planes = self.worker.latest();
            let rect = self.plane_rect(
                self.card.pos.0,
                self.card.pos.1,
                self.card.size.0,
                self.card.size.1,
            );
            valid_plane(planes[TARGET_CARD].as_deref(), rect)
                .map(|pl| pl.gen)
                .unwrap_or(0)
        } else {
            self.last_card_gen
        };
        let mut all_done = true;
        if self.grab_pending[0].is_some() {
            all_done = false;
        } else if self.force_render || an_active || card_gen != self.last_card_gen {
            self.render_card_now();
        }
        if self.grab_pending[1].is_some() {
            all_done = false;
        } else {
            self.render_dock_now();
        }
        if all_done {
            self.force_render = false;
        }
    }

    /// View of the dock for its glass and UI passes (owned apart from the
    /// settings and the icon atlas), shared by the CPU and GPU render paths.
    #[allow(clippy::too_many_arguments)]
    fn dock_view<'a>(
        cfg: &'a Settings,
        icons: &'a HashMap<String, IconImage>,
        items: &'a [DockItemCfg],
        tr: Tr,
        scale: f32,
        corner: f32,
        time: f32,
        icon: f32,
        d: &DockState,
        snap: (f32, f32),
        peek_hide: f32,
        labels_visible: bool,
    ) -> DockView<'a> {
        let (snap_left, snap_right) = snap;
        let pinned_n = cfg.dock_items.len().min(items.len());
        DockView {
            scale,
            corner,
            tr,
            intro: d.anims.intro.value.clamp(0.0, 1.0),
            hover: std::array::from_fn(|i| d.anims.hover[i].value.clamp(0.0, 1.3)),
            press: std::array::from_fn(|i| d.anims.press[i].value.clamp(0.0, 1.0)),
            hover_idx: d.hover_idx,
            order: cfg.dock_widget_order(),
            fn_hover: std::array::from_fn(|i| d.anims.fn_hover[i].value.clamp(0.0, 1.0)),
            fn_press: std::array::from_fn(|i| d.anims.fn_press[i].value.clamp(0.0, 1.0)),
            fn_label: d.hover_fn.map(|i| {
                let txt = tr.dock_add_app().to_string();
                (i, txt, d.anims.fn_hover[i].value.clamp(0.0, 1.0))
            }),
            time,
            items,
            pinned_n,
            icons,
            drag: d.drag.as_ref().filter(|g| g.active).map(|g| (g.from, g.dx)),
            drop_hint: d.anims.drop_hint.value.clamp(0.0, 1.0),
            icon_size: icon,
            magnify: cfg.dock_magnify,
            labels: cfg.dock_labels && labels_visible,
            hide: d.anims.hide.value.clamp(0.0, 1.0),
            peek_hide,
            running: d.running,
            activity: d.activity,
            foreground: d.foreground,
            bounce: std::array::from_fn(|i| d.anims.bounce[i].value),
            snap_left,
            snap_right,
            hint: d.hint.as_ref().map(|(txt, at)| {
                let t = at.elapsed().as_secs_f32();
                let a = if t < 0.85 {
                    1.0
                } else {
                    (1.0 - (t - 0.85) / 0.35).clamp(0.0, 1.0)
                };
                (txt.clone(), a)
            }),
        }
    }

    /// Cache key of the dock's glass layer. The glass body is a pure function
    /// of exactly these inputs (never of the hover / press / bounce springs),
    /// so a key match means the cached glass is still right.
    #[allow(clippy::too_many_arguments)]
    fn dock_glass_key(
        plane: Option<(u64, i32, i32, usize, usize)>,
        pos: (i32, i32),
        size: (u32, u32),
        scale: f32,
        corner: f32,
        hide: f32,
        glass: crate::config::GlassStyle,
        cfg: &Settings,
        theme: &crate::theme::Theme,
        time: f32,
        icon: f32,
        pinned_n: usize,
        dock_n: usize,
    ) -> u64 {
        let mut key: u64 = 0xcbf2_9ce4_8422_2325;
        match plane {
            Some((gen, x, y, w, h)) => {
                key_mix(&mut key, 1);
                key_mix(&mut key, gen);
                key_mix(&mut key, x as i64 as u64);
                key_mix(&mut key, y as i64 as u64);
                key_mix(&mut key, w as u64);
                key_mix(&mut key, h as u64);
            }
            None => key_mix(&mut key, 0),
        }
        key_mix(&mut key, pos.0 as i64 as u64);
        key_mix(&mut key, pos.1 as i64 as u64);
        key_mix(&mut key, size.0 as u64);
        key_mix(&mut key, size.1 as u64);
        key_mix_f32(&mut key, scale);
        key_mix_f32(&mut key, corner);
        key_mix_f32(&mut key, hide);
        key_mix(&mut key, cfg.dock_items.len() as u64);
        key_mix(&mut key, pinned_n as u64);
        key_mix(&mut key, dock_n as u64);
        key_mix_f32(&mut key, cfg.dock_icon);
        key_mix_f32(&mut key, icon);
        key_mix(&mut key, glass.index() as u64);
        key_mix_f32(&mut key, cfg.dock_material);
        key_mix_f32(&mut key, cfg.refraction);
        key_mix_f32(&mut key, cfg.dock_blur);
        key_mix_f32(&mut key, theme.dark_mix);
        key_mix_rgba(&mut key, theme.accent.from);
        key_mix_rgba(&mut key, theme.accent.to);
        key_mix_rgba(&mut key, theme.pal.tint);
        key_mix_rgba(&mut key, theme.pal.hi);
        key_mix_rgba(&mut key, theme.pal.shadow);
        key_mix_f32(&mut key, theme.pal.tint_gain);
        // All remaining styles keep their lighting static and are keyed only on
        // their inputs (no time bucket), so cache hits never re-render in steps.
        let _ = (glass, time);
        key
    }

    /// Cache key of a desktop widget / dock bubble's glass layer. The glass is
    /// a pure function of the backdrop plane, placement, appearance settings,
    /// theme and the widget's own hover-driven `glass_time` (never of the
    /// second-by-second UI data), so a key match means the stored GPU glass
    /// texture can be reused even while only the UI layer is refreshed.
    #[allow(clippy::too_many_arguments)]
    fn widget_glass_key(
        plane: Option<(u64, i32, i32, usize, usize)>,
        pos: (i32, i32),
        size: (u32, u32),
        scale: f32,
        radius_logical: f32,
        material: f32,
        cfg: &Settings,
        theme: &crate::theme::Theme,
        _time: f32,
    ) -> u64 {
        let mut key: u64 = 0xcbf2_9ce4_8422_2325;
        match plane {
            Some((gen, x, y, w, h)) => {
                key_mix(&mut key, 1);
                key_mix(&mut key, gen);
                key_mix(&mut key, x as i64 as u64);
                key_mix(&mut key, y as i64 as u64);
                key_mix(&mut key, w as u64);
                key_mix(&mut key, h as u64);
            }
            None => key_mix(&mut key, 0),
        }
        key_mix(&mut key, pos.0 as i64 as u64);
        key_mix(&mut key, pos.1 as i64 as u64);
        key_mix(&mut key, size.0 as u64);
        key_mix(&mut key, size.1 as u64);
        key_mix_f32(&mut key, scale);
        key_mix_f32(&mut key, radius_logical);
        key_mix_f32(&mut key, material);
        key_mix(&mut key, cfg.glass.index() as u64);
        key_mix_f32(&mut key, cfg.refraction);
        key_mix_f32(&mut key, cfg.widget_blur);
        key_mix(&mut key, u64::from(cfg.glass_accent_rim));
        key_mix_f32(&mut key, theme.dark_mix);
        key_mix_rgba(&mut key, theme.accent.from);
        key_mix_rgba(&mut key, theme.accent.to);
        key_mix_rgba(&mut key, theme.pal.tint);
        key_mix_rgba(&mut key, theme.pal.hi);
        key_mix_rgba(&mut key, theme.pal.shadow);
        key_mix_f32(&mut key, theme.pal.tint_gain);
        key
    }

    fn render_dock_now(&mut self) -> bool {
        if self.gpu_full() {
            return self.gpu_render_dock();
        }
        if self.dock.is_none() {
            return false;
        }
        let prof_t0 = Instant::now();
        let planes = self.worker.latest();
        let (pos, size, ui_need, plane_gen, closing) = {
            let d = self.dock.as_ref().unwrap();
            (d.win.pos, d.win.size, d.ui_need, d.plane_gen, d.closing)
        };
        let _ = closing;
        let rect = self.plane_rect(pos.0, pos.1, size.0, size.1);
        let plane = valid_plane(planes[TARGET_DOCK].as_deref(), rect);
        let gen = plane.map(|p| p.gen).unwrap_or(0);
        let need_ui = ui_need;
        let need_glass = gen != plane_gen || need_ui;
        if !need_glass && !need_ui {
            return false;
        }
        let icon = self.dock_fit_icon;
        let dock_n = self.dock_len();
        let dock_pinned = self.dock_pinned_len().min(dock_n);
        let sigma = blur_sigma(self.cfg.dock_blur, self.cfg.glass, self.scale);
        let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
        let hide_v = self.dock.as_ref().map(|d| d.anims.hide.value).unwrap_or(0.0);
        let peek_hide = self.dock_peek_hide(hide_v);
        let (blurred, bw, bh, bk) = match plane {
            Some(p) => {
                let (b, (w, h), k) = self.blur_dock.get(p, sigma);
                (Some(b), w, h, k)
            }
            None => (None, 0, 0, 1.0),
        };
        let scale = self.scale;
        let tr = self.tr;
        let time = self.time;
        let corner = self.cfg.dock_corner.clamp(0.0, 32.0);
        let glass = self.cfg.glass;
        let material = self.cfg.dock_material;
        let refraction = self.cfg.refraction;
        let theme = self.theme.theme.clone();
        // Snap hints are drawn as a single glowing landing ring only; the dock
        // itself never lights its edges while a widget is dragged nearby.
        let (snap_left, snap_right) = (0.0f32, 0.0f32);
        let labels_visible = self
            .dock_hover_preview
            .as_ref()
            .is_none_or(|p| p.closing || p.parked);
        let Some(d) = self.dock.as_mut() else {
            return false;
        };
        let hide = d.anims.hide.value.clamp(0.0, 1.0);
        let view = Self::dock_view(
            &self.cfg,
            &self.dock_icons,
            &self.dock_display_items,
            tr,
            scale,
            corner,
            time,
            icon,
            d,
            (snap_left, snap_right),
            peek_hide,
            labels_visible,
        );
        // The glass body is a pure function of the captured plane, the window
        // placement, the appearance settings, the theme and the (slowly
        // drifting) light direction. It never depends on the hover / press /
        // bounce springs — so key a cached glass frame on exactly those inputs
        // and skip the per-pixel shader while only the UI layer is animating.
        let key = Self::dock_glass_key(
            plane.map(|p| (p.gen, p.x, p.y, p.w, p.h)),
            pos,
            size,
            scale,
            corner,
            hide,
            glass,
            &self.cfg,
            &theme,
            time,
            icon,
            dock_pinned,
            dock_n,
        );
        let cache_hit = d.glass_key == key
            && d.glass
                .as_ref()
                .is_some_and(|g| g.width() == size.0 && g.height() == size.1);
        let t_glass = Instant::now();
        if cache_hit {
            if let Some(g) = &d.glass {
                d.win.pix.data_mut().copy_from_slice(g.data());
            }
        } else {
            d.win.pix.data_mut().fill(0);
            dock::render_glass(
                &mut d.win.pix,
                &view,
                plane,
                blurred,
                bw,
                bh,
                bk,
                pos.0,
                pos.1,
                &theme,
                glass,
                material,
                refraction,
                if plane.is_some() { GLASS_ALPHA } else { 1.0 },
                sharp,
            );
            d.glass = Some(d.win.pix.clone());
            d.glass_key = key;
        }
        let d_glass = t_glass.elapsed().as_secs_f64() * 1e3;
        let t_ui = Instant::now();
        d.win.ui_pix.data_mut().fill(0);
        dock::paint_ui(&mut d.win.ui_pix, &view, &theme, &mut self.text);
        let d_ui = t_ui.elapsed().as_secs_f64() * 1e3;
        let t_comp = Instant::now();
        composite_over(&mut d.win.pix, &d.win.ui_pix);
        let d_comp = t_comp.elapsed().as_secs_f64() * 1e3;
        let t_pres = Instant::now();
        d.win.present();
        let d_pres = t_pres.elapsed().as_secs_f64() * 1e3;
        d.plane_gen = gen;
        d.ui_need = false;
        self.layers_dirty = true;
        self.presented[1] = true;
        if profile_on() && self.tick_count.is_multiple_of(30) {
            crate::log_info!(
                "dock frame: {:.2}ms (glass={:.2} ui={:.2} comp={:.2} present={:.2})",
                prof_t0.elapsed().as_secs_f64() * 1e3,
                d_glass,
                d_ui,
                d_comp,
                d_pres
            );
        }
        true
    }

    fn dock_logical(&self, sx: i32, sy: i32) -> Option<(f32, f32)> {
        let d = self.dock.as_ref()?;
        let x = (sx - d.win.pos.0) as f32 / self.scale;
        let y = (sy - d.win.pos.1) as f32 / self.scale;
        Some((x, y))
    }

    fn on_dock_mouse(&mut self, msg: u32, lp: LPARAM, wp: WPARAM) {
        let Some((hwnd, closing)) = self.dock.as_ref().map(|d| (d.win.hwnd, d.closing)) else {
            return;
        };
        if closing {
            return;
        }
        let n = self.dock_len();
        let pinned_n = self.dock_pinned_len().min(n);
        let scale = self.scale;
        let icon = self.dock_fit_icon;
        let shift = self
            .dock
            .as_ref()
            .map(|d| self.dock_shift(icon, d.anims.hide.value))
            .unwrap_or(0.0);
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let lx = x as f32 / scale;
        let ly = y as f32 / scale;
        let hit = dock::hit_test_pinned(
            lx,
            ly,
            n,
            pinned_n,
            icon,
            shift,
            &self.cfg.dock_widgets,
        );
        match msg {
            WM_MOUSEMOVE => {
                let mut moved_item = false;
                if let Some(d) = &mut self.dock {
                    if let Some(g) = &mut d.drag {
                        let dx_px = x - g.start_cursor.0;
                        let dy_px = y - g.start_cursor.1;
                        if !g.active && dx_px * dx_px + dy_px * dy_px > 64 {
                            g.active = true;
                            d.hover_idx = None;
                        }
                        if g.active {
                            let (bx, _) = dock::body_point(lx, ly, icon, shift);
                            let idx = dock::slot_at(bx, n, icon);
                            let pinned_n = self.cfg.dock_items.len();
                            if idx != g.from && g.from < pinned_n && idx < pinned_n {
                                let item = self.cfg.dock_items.remove(g.from);
                                self.cfg.dock_items.insert(idx, item);
                                if self.dock_display_items.len() >= pinned_n {
                                    let display = self.dock_display_items.remove(g.from);
                                    self.dock_display_items.insert(idx, display);
                                }
                                g.from = idx;
                                moved_item = true;
                            }
                            g.dx = (bx - dock::item_cx(g.from, icon)).clamp(-24.0, 24.0);
                            d.ui_need = true;
                        }
                    }
                }
                if moved_item {
                    self.cfg_dirty_at = Some(Instant::now());
                    self.force_render = true;
                }
            }
            WM_LBUTTONDOWN => {
                let n = self.dock_len();
                if let Some(d) = &mut self.dock {
                    match hit {
                        dock::DockHit::Item(i) if i < n => {
                            d.pressed = Some(i);
                            if i < self.cfg.dock_items.len() {
                                d.drag = Some(DockDrag {
                                    from: i,
                                    start_cursor: (x, y),
                                    active: false,
                                    dx: 0.0,
                                });
                            } else {
                                d.drag = None;
                            }
                            d.ui_need = true;
                            unsafe {
                                SetCapture(hwnd);
                            }
                        }
                        _ if dock::widget_kind(hit).is_some() => {
                            d.pressed_fn = dock::widget_kind(hit);
                            d.ui_need = true;
                            unsafe {
                                SetCapture(hwnd);
                            }
                        }
                        _ => {}
                    }
                }
                self.force_render = true;
            }
            WM_LBUTTONUP => {
                let (pressed, pressed_fn, drag) = {
                    let Some(d) = &mut self.dock else { return };
                    (d.pressed.take(), d.pressed_fn.take(), d.drag.take())
                };
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(d) = &mut self.dock {
                    d.ui_need = true;
                }
                let reordered = drag.as_ref().map(|g| g.active).unwrap_or(false);
                if reordered {
                    self.cfg_dirty_at = Some(Instant::now());
                    self.rebuild_dock_windows();
                } else if let (Some(a), dock::DockHit::Item(b)) = (pressed, hit) {
                    if a == b {
                        self.launch_dock_index(a);
                    }
                }
                if let Some(kind) = pressed_fn {
                    if dock::widget_kind(hit) == Some(kind) && kind == 0 {
                        self.open_launcher();
                    }
                }
                self.force_render = true;
            }
            WM_RBUTTONUP => {
                self.show_dock_menu(hit);
            }
            WM_MOUSEWHEEL => {
                // Wheel over the dock resizes the icons live (2 px per notch).
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                if delta != 0 {
                    let (lo, hi) = crate::config::DOCK_ICON_RANGE;
                    let step = if delta > 0 { 2.0 } else { -2.0 };
                    let next = (self.cfg.dock_icon + step).clamp(lo, hi);
                    if (next - self.cfg.dock_icon).abs() > 0.01 {
                        self.cfg.dock_icon = next;
                        self.relayout_dock();
                        if let Some(d) = &mut self.dock {
                            d.hint = Some((
                                format!("{} {:.0} px", self.tr.dock_slider_label(0), next),
                                Instant::now(),
                            ));
                            d.ui_need = true;
                        }
                        self.cfg_dirty_at = Some(Instant::now());
                    }
                }
            }
            WM_CAPTURECHANGED => {
                if let Some(d) = &mut self.dock {
                    d.pressed = None;
                    d.pressed_fn = None;
                    d.drag = None;
                    d.ui_need = true;
                }
                self.force_render = true;
            }
            _ => {}
        }
    }

    fn show_dock_menu(&mut self, hit: dock::DockHit) {
        if self.dock.is_none() {
            return;
        }
        let tr = self.tr;
        let en = !tr.zh;
        let mut items: Vec<MenuItem> = Vec::new();
        let mut actions: Vec<MenuAction> = Vec::new();
        match hit {
            dock::DockHit::Item(i) if i < self.dock_len() => {
                let Some(item) = self.dock_display_items.get(i).cloned() else {
                    return;
                };
                let pinned = i < self.cfg.dock_items.len();
                let has_path = dock_item_path(&item.target).is_some();
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(tr.dock_open_item(), MenuIcon::Open),
                    MenuAction::DockOpen(i),
                );
                if has_path {
                    menu_push(
                        &mut items,
                        &mut actions,
                        MenuItem::new(tr.dock_reveal_item(), MenuIcon::Reveal),
                        MenuAction::DockReveal(i),
                    );
                }
                let wins = self
                    .dock_windows
                    .get(i)
                    .cloned()
                    .unwrap_or_default();
                if !wins.is_empty() {
                    let mut sub = Vec::new();
                    for w in &wins {
                        let title = if w.title.trim().is_empty() {
                            w.exe_name.clone()
                        } else {
                            w.title.clone()
                        };
                        menu_push(
                            &mut sub,
                            &mut actions,
                            MenuItem::new(title, MenuIcon::Window)
                                .checked(Some(w.hwnd) == self.window_snapshot.foreground),
                            MenuAction::WindowActivate(w.hwnd),
                        );
                    }
                    if let Some(last) = sub.last_mut() {
                        last.sep_after = true;
                    }
                    menu_push(
                        &mut sub,
                        &mut actions,
                        MenuItem::new(
                            if en { "Close all windows" } else { "关闭全部窗口" },
                            MenuIcon::Delete,
                        )
                        .danger(),
                        MenuAction::DockCloseWindows(i),
                    );
                    items.push(
                        MenuItem::new(
                            if en {
                                format!("Windows ({})", wins.len())
                            } else {
                                format!("窗口（{}）", wins.len())
                            },
                            MenuIcon::Window,
                        )
                        .submenu(sub)
                        .sep(),
                    );
                    // Let the user close one specific window when several are
                    // open for this app, instead of only "close all".
                    if wins.len() > 1 {
                        let mut close_sub = Vec::new();
                        for w in &wins {
                            let raw = if w.title.trim().is_empty() {
                                w.exe_name.clone()
                            } else {
                                w.title.clone()
                            };
                            let label = if raw.chars().count() > 34 {
                                let mut s: String = raw.chars().take(34).collect();
                                s.push('…');
                                s
                            } else {
                                raw
                            };
                            menu_push(
                                &mut close_sub,
                                &mut actions,
                                MenuItem::new(label, MenuIcon::Delete).danger(),
                                MenuAction::WindowClose(w.hwnd),
                            );
                        }
                        items.push(
                            MenuItem::new(
                                if en { "Close window" } else { "关闭窗口" },
                                MenuIcon::Delete,
                            )
                            .submenu(close_sub),
                        );
                    }
                } else if let Some(last) = items.last_mut() {
                    last.sep_after = true;
                }
                if pinned {
                    menu_push(
                        &mut items,
                        &mut actions,
                        MenuItem::new(tr.dock_remove_item(), MenuIcon::Remove).danger(),
                        MenuAction::DockRemove(i),
                    );
                } else {
                    menu_push(
                        &mut items,
                        &mut actions,
                        MenuItem::new(
                            if en { "Pin to Dock" } else { "固定到 Dock" },
                            MenuIcon::Pin,
                        ),
                        MenuAction::DockPinExtra(i),
                    );
                }
            }
            _ => {
                let top_label = if self.cfg.dock_topmost {
                    tr.dock_menu_topmost_off()
                } else {
                    tr.dock_menu_topmost_on()
                };
                let hide_label = if self.cfg.dock_autohide {
                    tr.dock_menu_autohide_off()
                } else {
                    tr.dock_menu_autohide_on()
                };
                let top_bar_label = if self.cfg.top_bar {
                    if en { "Hide top bar" } else { "隐藏顶部状态栏" }
                } else if en {
                    "Show top bar"
                } else {
                    "显示顶部状态栏"
                };
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(tr.dock_add_app(), MenuIcon::Plus),
                    MenuAction::DockAdd,
                );
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(top_bar_label, MenuIcon::Window),
                    MenuAction::ToggleTopBar,
                );
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(
                        if en {
                            "Hide Windows taskbar"
                        } else {
                            "隐藏 Windows 原始任务栏"
                        },
                        MenuIcon::Window,
                    )
                    .checked(self.cfg.hide_win_taskbar),
                    MenuAction::ToggleHideTaskbar,
                );
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(top_label, MenuIcon::Pin),
                    MenuAction::DockToggleTopmost,
                );
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(hide_label, MenuIcon::Eye),
                    MenuAction::DockToggleAutohide,
                );
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(tr.dock_menu_hide(), MenuIcon::Hide),
                    MenuAction::DockHide,
                );
                if let Some(first) = items.get_mut(0) {
                    first.sep_after = true;
                }
                let n = items.len();
                if n >= 2 {
                    if let Some(before_settings) = items.get_mut(n - 2) {
                        before_settings.sep_after = true;
                    }
                }
            }
        }
        self.show_custom_menu(items, actions);
    }

    fn launch_dock_index(&mut self, i: usize) {
        let Some(item) = self.dock_display_items.get(i).cloned() else {
            return;
        };
        if let Some(d) = &mut self.dock {
            if i < DOCK_DISPLAY_MAX {
                d.anims.bounce[i].kick(-3.4);
            }
            d.ui_need = true;
        }
        self.force_render = true;
        if item.target == "rg:console" {
            let fg = self.window_snapshot.foreground;
            let is_fg = fg.is_some_and(|h| {
                self.console
                    .as_ref()
                    .is_some_and(|c| c.win.hwnd.0 as isize == h)
            });
            if is_fg {
                self.hide_console();
            } else {
                self.show_console();
            }
            self.refresh_windows_now();
            return;
        }
        let wins = self.dock_windows.get(i).cloned().unwrap_or_default();
        if !wins.is_empty() {
            let fg = self.window_snapshot.foreground;
            if wins.len() == 1 {
                window_list::toggle_window(wins[0].hwnd);
            } else if let Some(pos) = wins.iter().position(|w| Some(w.hwnd) == fg) {
                let next = wins[(pos + 1) % wins.len()].hwnd;
                window_list::activate_window(next);
            } else {
                let pick = wins.iter().find(|w| !w.minimized).unwrap_or(&wins[0]);
                window_list::activate_window(pick.hwnd);
            }
            self.refresh_windows_now();
            return;
        }
        shell::launch_target(&item.target);
    }

    fn dock_close_windows(&mut self, i: usize) {
        let wins = self.dock_windows.get(i).cloned().unwrap_or_default();
        for w in wins {
            window_list::close_window(w.hwnd);
        }
        self.refresh_windows_now();
    }

    fn dock_pin_extra(&mut self, i: usize) {
        let Some(item) = self.dock_display_items.get(i).cloned() else {
            return;
        };
        if i < self.cfg.dock_items.len() || self.dock_pinned_len() >= DOCK_MAX {
            if self.dock_pinned_len() >= DOCK_MAX {
                self.show_toast(self.tr.toast_dock_full(), ToastKind::Warn, 2.2);
            }
            return;
        }
        if !self.cfg.dock_items.iter().any(|it| it.target.eq_ignore_ascii_case(&item.target)) {
            self.cfg.dock_items.push(item);
        }
        self.refresh_dock_proc_targets();
        self.rebuild_dock_windows();
        self.cfg_dirty_at = Some(Instant::now());
        self.relayout_dock();
        self.force_render = true;
    }

    /// Opens Explorer with the item's file selected.
    fn reveal_dock_item(&mut self, i: usize) {
        let Some(item) = self.dock_display_items.get(i) else {
            return;
        };
        if let Some(path) = dock_item_path(&item.target) {
            let arg = format!("/select,\"{}\"", path);
            shell::shell_open("explorer.exe", Some(&arg));
        }
    }

    /// Recomputes the executable path of every dock slot for the watcher.
    fn refresh_dock_proc_targets(&self) {
        let ts: Vec<String> = self
            .cfg
            .dock_items
            .iter()
            .map(|it| appicon::target_exe_path(&it.target).unwrap_or_default())
            .collect();
        if let Ok(mut g) = self.dock_proc_targets.lock() {
            *g = ts;
        }
    }

    /// Opens the native multi-select picker and pins every chosen app.
    fn add_dock_apps(&mut self) {
        if self.dock_pinned_len() >= DOCK_MAX {
            self.show_toast(self.tr.toast_dock_full(), ToastKind::Warn, 2.2);
            return;
        }
        let owner = self
            .console
            .as_ref()
            .map(|c| c.win.hwnd)
            .or_else(|| self.dock.as_ref().map(|d| d.win.hwnd))
            .unwrap_or(self.hwnd);
        let paths = appicon::pick_apps(owner);
        let mut added = 0usize;
        let mut full = false;
        for p in paths {
            let target = p.to_string_lossy().into_owned();
            let name = dock::name_for_path(&target);
            if self.add_dock_target(target, name) {
                added += 1;
            } else if self.dock_pinned_len() >= DOCK_MAX {
                full = true;
            }
        }
        if full {
            self.show_toast(self.tr.toast_dock_full(), ToastKind::Warn, 2.2);
        }
        let _ = added;
        self.force_render = true;
    }

    /// Pins one target; returns false when the dock is full.
    fn add_dock_target(&mut self, target: String, name: Option<String>) -> bool {
        let target = target.trim().to_string();
        if target.is_empty() {
            return false;
        }
        if self
            .cfg
            .dock_items
            .iter()
            .any(|it| it.target.eq_ignore_ascii_case(&target))
        {
            return true;
        }
        if self.cfg.dock_items.len() >= DOCK_MAX {
            return false;
        }
        let icon = if target == "rg:console" {
            accent_brand(
                self.brand.as_ref(),
                &mut self.brand_tint,
                self.cfg.accent,
                self.theme.theme.is_dark(),
            )
            .and_then(|b| b.render_px(64))
        } else {
            appicon::load_icon(&target)
        };
        self.cfg.dock_items.push(DockItemCfg::new(target.clone(), name));
        if let Some(pm) = icon {
            self.dock_icons.insert(target, IconImage::new(pm));
        }
        if let Some(d) = &mut self.dock {
            d.ui_need = true;
        }
        self.refresh_dock_proc_targets();
        self.rebuild_dock_windows();
        self.cfg_dirty_at = Some(Instant::now());
        if self.dock.is_some() {
            self.relayout_dock();
        }
        if let Some(c) = &mut self.console {
            c.hover = ConsoleHit::None;
            c.pressed = ConsoleHit::None;
            c.ui_need = true;
        }
        self.force_render = true;
        true
    }

    fn remove_dock_item(&mut self, i: usize) {
        if i >= self.cfg.dock_items.len() {
            return;
        }
        let removed = self.cfg.dock_items.remove(i);
        self.dock_icons.remove(&removed.target);
        if let Some(d) = &mut self.dock {
            if d.hover_idx == Some(i) {
                d.hover_idx = None;
            }
            d.pressed = None;
            d.drag = None;
            d.ui_need = true;
        }
        if let Some(c) = &mut self.console {
            c.hover = ConsoleHit::None;
            c.pressed = ConsoleHit::None;
            let max_page = console::dock_page_count(self.cfg.dock_items.len()) - 1;
            c.dock_page = c.dock_page.min(max_page);
            c.ui_need = true;
        }
        self.refresh_dock_proc_targets();
        self.rebuild_dock_windows();
        self.cfg_dirty_at = Some(Instant::now());
        self.relayout_dock();
        self.force_render = true;
    }

    /// Drag & drop of files from Explorer onto the dock.
    fn on_dock_dnd(&mut self) {
        let Some(d) = &self.dock else { return };
        let (hovering, dropped) = {
            let Ok(mut s) = d.drop_shared.lock() else {
                return;
            };
            (s.hovering.len(), s.dropped.take())
        };
        if let Some(d) = &mut self.dock {
            d.anims.drop_hint.to(if hovering > 0 { 1.0 } else { 0.0 });
            d.ui_need = true;
        }
        if let Some(paths) = dropped {
            let mut added = 0usize;
            let mut full = false;
            for p in paths {
                let Some(ext) = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase())
                else {
                    continue;
                };
                if !matches!(ext.as_str(), "exe" | "lnk" | "bat" | "cmd" | "url" | "msc") {
                    continue;
                }
                let target = p.to_string_lossy().into_owned();
                let name = dock::name_for_path(&target);
                if self.add_dock_target(target, name) {
                    added += 1;
                } else {
                    full = true;
                }
            }
            if added == 0 && !full {
                self.show_toast(self.tr.toast_dock_unsupported(), ToastKind::Warn, 2.4);
            } else if full {
                self.show_toast(self.tr.toast_dock_full(), ToastKind::Warn, 2.2);
            }
        }
        self.force_render = true;
    }

    fn open_config_dir(&mut self) {
        let dir = crate::config::data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let arg = format!("/select,\"{}\"", self.cfg_path.display());
        shell::shell_open("explorer.exe", Some(&arg));
    }

    // ------------------------------------------------------------------
    // Frame tick
    // ------------------------------------------------------------------

    fn tick(&mut self) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().clamp(0.0, 0.05);
        self.last_tick = now;
        let tick_t0 = now;
        self.time += dt;
        self.tick_count = self.tick_count.wrapping_add(1);

        self.theme.step(dt, 0.10);
        if !self.theme.settled() {
            self.force_render = true;
        }

        self.handle_dpi_change();
        let p0 = Instant::now();
        self.drain_events();
        self.poll_input();
        // Our menus are non-activating popups: Windows only honours
        // SetCapture for the foreground window, so a click on the desktop or
        // another app never reaches the menu window. Watch the buttons here
        // instead and dismiss the menu when a press lands outside it.
        if self.menu.as_ref().is_some_and(|m| !m.closing) {
            let down = win::async_key_down(VK_LBUTTON.0 as i32)
                || win::async_key_down(VK_RBUTTON.0 as i32);
            let clicked = down && !self.menu_btn_down;
            self.menu_btn_down = down;
            if clicked {
                let over = self.menu.as_ref().is_some_and(|m| {
                    let (x, y) = self.cursor;
                    x >= m.pos.0
                        && y >= m.pos.1
                        && x < m.pos.0 + m.size.0 as i32
                        && y < m.pos.1 + m.size.1 as i32
                });
                if !over {
                    self.close_menu();
                }
            }
        }
        if self.top_panel.as_ref().is_some_and(|p| !p.closing) {
            let down = win::async_key_down(VK_LBUTTON.0 as i32)
                || win::async_key_down(VK_RBUTTON.0 as i32);
            let clicked = down && !self.top_panel_btn_down;
            self.top_panel_btn_down = down;
            if clicked {
                let (px, py) = self.cursor;
                let over_panel = self.top_panel.as_ref().is_some_and(|p| {
                    px >= p.win.pos.0
                        && py >= p.win.pos.1
                        && px < p.win.pos.0 + p.win.size.0 as i32
                        && py < p.win.pos.1 + p.win.size.1 as i32
                });
                let over_bar = self.status_bar.as_ref().is_some_and(|sb| {
                    px >= sb.pos.0
                        && py >= sb.pos.1
                        && px < sb.pos.0 + sb.size.0 as i32
                        && py < sb.pos.1 + sb.size.1 as i32
                });
                if !over_panel && !over_bar {
                    self.close_top_panel();
                }
            }
        }
        if self.control_center.as_ref().is_some_and(|c| !c.closing) {
            let down = win::async_key_down(VK_LBUTTON.0 as i32)
                || win::async_key_down(VK_RBUTTON.0 as i32);
            let clicked = down && !self.control_center_btn_down;
            self.control_center_btn_down = down;
            if clicked {
                let (px, py) = self.cursor;
                let over_panel = self.control_center.as_ref().is_some_and(|c| {
                    px >= c.win.pos.0
                        && py >= c.win.pos.1
                        && px < c.win.pos.0 + c.win.size.0 as i32
                        && py < c.win.pos.1 + c.win.size.1 as i32
                });
                let over_bar = self.status_bar.as_ref().is_some_and(|sb| {
                    px >= sb.pos.0
                        && py >= sb.pos.1
                        && px < sb.pos.0 + sb.size.0 as i32
                        && py < sb.pos.1 + sb.size.1 as i32
                });
                if !over_panel && !over_bar {
                    self.close_control_center();
                }
            }
        }
        if self.tray_panel.as_ref().is_some_and(|t| !t.closing) {
            let down = win::async_key_down(VK_LBUTTON.0 as i32)
                || win::async_key_down(VK_RBUTTON.0 as i32);
            let clicked = down && !self.tray_panel_btn_down;
            self.tray_panel_btn_down = down;
            if clicked {
                let (px, py) = self.cursor;
                let over_panel = self.tray_panel.as_ref().is_some_and(|t| {
                    px >= t.win.pos.0
                        && py >= t.win.pos.1
                        && px < t.win.pos.0 + t.win.size.0 as i32
                        && py < t.win.pos.1 + t.win.size.1 as i32
                });
                let over_bar = self.status_bar.as_ref().is_some_and(|sb| {
                    px >= sb.pos.0
                        && py >= sb.pos.1
                        && px < sb.pos.0 + sb.size.0 as i32
                        && py < sb.pos.1 + sb.size.1 as i32
                });
                if !over_panel && !over_bar {
                    self.close_tray_panel();
                }
            }
        }
        self.on_dnd_update();
        let p1 = Instant::now();
        self.step_card_anims(dt);
        let pa = Instant::now();
        self.step_console_anims(dt);
        let pb = Instant::now();
        let dock_close_done = self.step_dock_anims(dt);
        // Waking the hidden Dock (fullscreen bottom-edge reveal or regular
        // auto-hide) refreshes its backdrop synchronously at the start of the
        // reveal instead of waiting for the hide spring to fully settle before
        // deferred publishing resumes — otherwise the glass shows the stale
        // pre-hide wallpaper for several hundred milliseconds.
        {
            let autohide = self.cfg.dock_autohide || self.dock_fs_hide_active();
            let state = self
                .dock
                .as_ref()
                .map(|d| (!d.closing, d.pointer_in, d.anims.hide.value));
            match state {
                Some((closing, pointer, hide)) if closing && autohide && pointer && hide > 0.05 => {
                    if !self.dock_wake_synced {
                        self.dock_wake_synced = true;
                        self.sync_dock_reveal_backdrop();
                    }
                }
                _ => self.dock_wake_synced = false,
            }
        }
        if self.dock_pump_pending && !self.dock_ui_transitioning() {
            self.dock_pump_pending = false;
            self.gpu_on_grabbed(TARGET_DOCK);
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
        }
        self.tick_fullscreen(now);
        self.step_launcher_anims(dt);
        let p2 = Instant::now();
        if profile_on() {
            TICK_PARTS[6].fetch_add((pa - p1).as_nanos() as u64, Ordering::Relaxed);
            TICK_PARTS[7].fetch_add((pb - pa).as_nanos() as u64, Ordering::Relaxed);
            TICK_PARTS[8].fetch_add((p2 - pb).as_nanos() as u64, Ordering::Relaxed);
        }
        if dock_close_done {
            self.teardown_dock();
        }

        // toast + recycle fallback
        if let Some(t) = &mut self.toast {
            t.age += dt;
            let leaving = t.age > t.dur;
            t.vis.to(if leaving { 0.0 } else { 1.0 });
            t.vis.step(dt);
            if leaving && t.vis.settled() {
                self.toast = None;
            }
        }
        if let Some((_, at)) = self.pending_recycle {
            if at.elapsed() > Duration::from_millis(2600) {
                self.pending_recycle = None;
            }
        }

        let an_active = self.an.active()
            || self.an.ripple_active
            || self.an.roll_active
            || self.toast.is_some();
        if an_active || self.force_render {
            self.card_ui_need = true;
        }
        // Keep the capture pump realtime only while something is moving;
        // otherwise it throttles to its idle cadence (a GDI grab at full rate
        // costs a noticeable share of a CPU core). A pointer resting on a
        // settled widget is not "moving": its springs have finished and no
        // frames are being produced.
        let dock_busy = self.dock.as_ref().is_some_and(|d| {
            d.anims.active()
                || d.pressed.is_some()
                || d.pressed_fn.is_some()
                || d.drag.is_some()
                || d.hint.is_some()
                || d.closing
                || d.ui_need
        });
        let busy = an_active
            || self.force_render
            || self.dragging.is_some()
            || self.grab_pending[0].is_some()
            || self.grab_pending[1].is_some()
            || dock_busy;
        self.worker.set_busy(busy);
        // Self-heal: if a widget's captured backdrop is missing or does not
        // match its rectangle for a moment, ask the pump for a fresh grab so
        // the glass never sits on the fallback fill.
        if !self.gpu_full() {
            let planes = self.worker.latest();
            let card_rect = self.plane_rect(
                self.card.pos.0,
                self.card.pos.1,
                self.card.size.0,
                self.card.size.1,
            );
            let card_ok = valid_plane(planes[TARGET_CARD].as_deref(), card_rect).is_some();
            let dock_ok = match &self.dock {
                Some(d) => {
                    let r = self.plane_rect(d.win.pos.0, d.win.pos.1, d.win.size.0, d.win.size.1);
                    valid_plane(planes[TARGET_DOCK].as_deref(), r).is_some()
                }
                None => true,
            };
            if (!card_ok || !dock_ok) && now.duration_since(self.last_plane_req) > Duration::from_millis(120) {
                self.last_plane_req = now;
                self.worker.request_now();
            }
        }
        if let Some(t) = self.cfg_dirty_at {
            if now.duration_since(t) > Duration::from_millis(450) {
                self.save_settings();
            }
        }

        if profile_on() && self.tick_count.is_multiple_of(60) {
            crate::log_info!(
                "tick: an={} drag={} hover={} dock={} theme_settled={} force={} card_gen={} last={}",
                an_active,
                self.dragging.is_some(),
                self.hover_card,
                self.dock.is_some(),
                self.theme.settled(),
                self.force_render,
                self.last_card_gen,
                self.worker.latest()[TARGET_CARD].as_ref().map(|p| p.gen).unwrap_or(0)
            );
        }

        // Appearance slider drags: repaint the desktop widgets at most every
        // ~70 ms while the slider is moving, then once more when it stops.
        if let Some(t) = self.widget_sync_at {
            let dragging_slider = self
                .console
                .as_ref()
                .and_then(|c| c.slider_active)
                .map(|id| id < 100)
                .unwrap_or(false);
            if !dragging_slider || now.duration_since(t) >= Duration::from_millis(70) {
                self.widget_sync_at = None;
                self.force_render = true;
                self.card_ui_need = true;
                if let Some(d) = &mut self.dock {
                    d.ui_need = true;
                }
                self.redraw_aux_glass();
            }
        }
        if let Some(t) = self.desk_sync_at {
            let dragging_slider = self
                .console
                .as_ref()
                .and_then(|c| c.slider_active)
                .is_some_and(|id| (200..300).contains(&id));
            if !dragging_slider || now.duration_since(t) >= Duration::from_millis(70) {
                self.desk_sync_at = None;
                self.desk_apply_settings();
            }
        }

        // While the capture thread is grabbing the frame on screen the widgets
        // must not present a new one; `WM_PLANES_READY` renders the deferred
        // frame right after the grab (a couple of milliseconds later).
        for slot in &mut self.grab_pending {
            if let Some(t) = *slot {
                if now.duration_since(t) > Duration::from_millis(60) {
                    *slot = None;
                }
            }
        }
        // Expire snap light effects and keep repainting while they fade.
        if self.card_flash.is_some_and(|(at, _)| at.elapsed() > Duration::from_millis(900)) {
            self.card_flash = None;
        }
        if self.dock_flash.is_some_and(|(at, _)| at.elapsed() > Duration::from_millis(900)) {
            self.dock_flash = None;
        }
        if self.card_flash.is_some() || self.card_preview.is_some() {
            self.force_render = true;
            self.card_ui_need = true;
        }
        if self.dock_flash.is_some() {
            if let Some(d) = &mut self.dock {
                d.ui_need = true;
            }
        }
        // GPU path: grab the desktop under the widgets on the pipeline's
        // cadence (fast while busy or moving, idle otherwise).
        self.gpu_tick(now, busy);
        let p3 = Instant::now();
        self.render_widgets_now(true);
        let p4 = Instant::now();
        // Wake the capture pump as soon as the widgets are uploaded; the flat
        // settings window is not captured and is painted afterwards.
        self.commit_frame();
        self.render_console_now(false);
        self.tick_desktop(now);
        self.tick_shell(now, dt);
        if self.cc_capture_at.is_some_and(|at| Instant::now() >= at) {
            if self.control_center.as_ref().is_some_and(|c| !c.closing) {
                self.finish_cc_open();
            } else {
                self.cc_capture_at = None;
            }
        }
        // Live backdrop frames for the tray panel.
        let mut tray_frame = None;
        if let Some(t) = &mut self.tray_panel {
            if let Some(live) = &mut t.live {
                while let Some(f) = live.try_recv() {
                    tray_frame = Some(f);
                }
            }
        }
        let had_tray_frame = tray_frame.is_some();
        if let Some(f) = tray_frame {
            if let Some(t) = &mut self.tray_panel {
                t.glass_base = Some(f.pix);
                t.ink_pol = f.ink;
            }
        }
        let mut need_tray_show = false;
        if let Some(t) = &self.tray_panel {
            if !t.shown && !t.closing && (t.glass_base.is_some() || t.live.is_none()) {
                need_tray_show = true;
            }
        }
        if need_tray_show {
            if let Some(t) = &mut self.tray_panel {
                t.shown = true;
                t.win.set_opacity(0.0);
            }
            self.render_tray_panel_now();
            if let Some(t) = &self.tray_panel {
                win::show_no_activate(t.win.hwnd);
            }
        } else if had_tray_frame && self.tray_panel.as_ref().is_some_and(|t| t.shown) {
            self.render_tray_panel_now();
        }
        if let Some(rx) = &self.start_icons_rx {
            while let Ok((target, icon)) = rx.try_recv() {
                if let Some(st) = self.start_menu.as_mut() {
                    st.icons.insert(target, icon);
                    st.dirty = true;
                }
            }
        }
        // Live backdrop: pick up the newest glass frame from the worker.
        let mut latest_frame = None;
        if let Some(st) = &mut self.start_menu {
            if let Some(live) = &mut st.live {
                while let Some(f) = live.try_recv() {
                    latest_frame = Some(f);
                }
            }
        }
        if let Some(f) = latest_frame {
            if let Some(st) = &mut self.start_menu {
                st.glass_base = Some(f.pix);
                st.ink_pol = f.ink;
                st.dirty = true;
            }
        }
        let mut need_show = false;
        let mut start_render = false;
        let mut start_destroy = false;
        if let Some(st) = &mut self.start_menu {
            if st.closing {
                st.fade = (st.fade - dt * 10.0).max(0.0);
                st.win.set_opacity(st.fade);
                if st.fade <= 0.0 {
                    start_destroy = true;
                }
            } else {
                if !st.shown && (st.glass_base.is_some() || st.live.is_none()) {
                    need_show = true;
                }
                if st.shown {
                    if st.fade < 1.0 {
                        st.fade = (st.fade + dt * 9.0).min(1.0);
                        st.win.set_opacity(st.fade);
                        st.dirty = true;
                    }
                    // Stepless scrolling with inertia and rubber-band bounce:
                    // the target is clamped, overscroll is pulled back by a
                    // stiff spring, and dragging follows the pointer directly.
                    let dragging = st.drag.as_ref().is_some_and(|d| d.active);
                    if !dragging {
                        let max = st.layout.scroll_max;
                        let tgt = st.scroll_target.clamp(0.0, max);
                        let mut sc = st.view.scroll;
                        let mut vel = st.scroll_vel;
                        let settled = (sc - tgt).abs() < 0.12
                            && vel.abs() < 1.0
                            && sc >= -0.05
                            && sc <= max + 0.05;
                        if !settled {
                            let steps = ((dt / 0.004).ceil() as usize).clamp(1, 8);
                            let h = dt / steps as f32;
                            for _ in 0..steps {
                                let mut acc = 185.0 * (tgt - sc) - 27.0 * vel;
                                if sc < 0.0 {
                                    acc += 1150.0 * (0.0 - sc) - 52.0 * vel;
                                } else if sc > max {
                                    acc += 1150.0 * (max - sc) - 52.0 * vel;
                                }
                                vel += acc * h;
                                sc += vel * h;
                            }
                            if (sc - tgt).abs() < 0.12
                                && vel.abs() < 1.0
                                && sc >= -0.05
                                && sc <= max + 0.05
                            {
                                sc = tgt;
                                vel = 0.0;
                            }
                            st.view.scroll = sc;
                            st.scroll_vel = vel;
                            st.scroll_target = tgt;
                            st.layout = start_menu::layout(&st.view);
                            st.dirty = true;
                        } else if (sc - tgt).abs() > 0.001 || vel.abs() > 0.001 {
                            st.view.scroll = tgt;
                            st.scroll_vel = 0.0;
                            st.scroll_target = tgt;
                            st.layout = start_menu::layout(&st.view);
                            st.dirty = true;
                        }
                    }
                    if st.dirty {
                        start_render = true;
                    }
                }
            }
        }
        if need_show {
            self.show_start_menu();
        }
        if start_render {
            self.render_start_now();
        } else if start_destroy {
            self.destroy_start_menu();
        }
        if self
            .status_capture_at
            .is_some_and(|at| Instant::now() >= at)
        {
            self.status_capture_at = None;
            self.status_dirty = true;
        }
        self.tick_popup_fades(dt);
        let p5 = Instant::now();
        if profile_on() {
            TICK_PARTS[0].fetch_add((p0 - tick_t0).as_nanos() as u64, Ordering::Relaxed);
            TICK_PARTS[1].fetch_add((p1 - p0).as_nanos() as u64, Ordering::Relaxed);
            TICK_PARTS[2].fetch_add((p2 - p1).as_nanos() as u64, Ordering::Relaxed);
            TICK_PARTS[3].fetch_add((p3 - p2).as_nanos() as u64, Ordering::Relaxed);
            TICK_PARTS[4].fetch_add((p4 - p3).as_nanos() as u64, Ordering::Relaxed);
            TICK_PARTS[5].fetch_add((p5 - p4).as_nanos() as u64, Ordering::Relaxed);
        }
        self.tick_ms_acc += tick_t0.elapsed().as_secs_f64() * 1e3;
        self.tick_ms_n += 1;
        if self.tick_ms_n >= 300 {
            crate::log_info!(
                "tick avg: {:.2}ms over {} ticks",
                self.tick_ms_acc / self.tick_ms_n as f64,
                self.tick_ms_n
            );
            if profile_on() {
                let n = self.tick_ms_n as f64 * 1e6;
                crate::log_info!(
                    "tick parts (ms/tick): theme={:.2} input={:.2} anims={:.2} (card={:.2} console={:.2} dock={:.2}) pre={:.2} widgets={:.2} tail={:.2}",
                    TICK_PARTS[0].swap(0, Ordering::Relaxed) as f64 / n,
                    TICK_PARTS[1].swap(0, Ordering::Relaxed) as f64 / n,
                    TICK_PARTS[2].swap(0, Ordering::Relaxed) as f64 / n,
                    TICK_PARTS[6].swap(0, Ordering::Relaxed) as f64 / n,
                    TICK_PARTS[7].swap(0, Ordering::Relaxed) as f64 / n,
                    TICK_PARTS[8].swap(0, Ordering::Relaxed) as f64 / n,
                    TICK_PARTS[3].swap(0, Ordering::Relaxed) as f64 / n,
                    TICK_PARTS[4].swap(0, Ordering::Relaxed) as f64 / n,
                    TICK_PARTS[5].swap(0, Ordering::Relaxed) as f64 / n,
                );
                let frames = CARD_FRAMES.swap(0, Ordering::Relaxed);
                let sum = CARD_GAP_US.swap(0, Ordering::Relaxed);
                let max = CARD_GAP_MAX_US.swap(0, Ordering::Relaxed);
                let slow = CARD_SLOW_FRAMES.swap(0, Ordering::Relaxed);
                if frames > 0 {
                    crate::log_info!(
                        "card pacing: frames={} avg_gap={:.1}ms max_gap={:.1}ms slow>25ms={}",
                        frames,
                        sum as f64 / frames as f64 / 1e3,
                        max as f64 / 1e3,
                        slow
                    );
                }
            }
            self.tick_ms_acc = 0.0;
            self.tick_ms_n = 0;
        }
    }

    fn step_card_anims(&mut self, dt: f32) {
        let in_drop = matches!(self.phase, CardPhase::Drop { .. });
        let in_confirm = matches!(self.phase, CardPhase::Confirm);
        let in_busy = matches!(self.phase, CardPhase::Busy { .. });
        let dragging = self.dragging.is_some();
        let hover_card = self.hover_card && !in_drop;
        let hover_btn = if dragging { None } else { self.hover_btn };
        let pressed = self.pressed;
        let (ox, oy, _, _) = self.card_body_phys();
        let u = self.scale * self.zoom();
        let lx = (self.cursor.0 as f32 - self.card.pos.0 as f32 - ox) / u;
        let ly = (self.cursor.1 as f32 - self.card.pos.1 as f32 - oy) / u;
        let an = &mut self.an;
        an.intro.to(1.0);
        an.hover.to(if hover_card { 1.0 } else { 0.0 });
        an.h_more.to(if hover_btn == Some(Btn::More) {
            1.0
        } else {
            0.0
        });
        an.h_open.to(if hover_btn == Some(Btn::Open) {
            1.0
        } else {
            0.0
        });
        an.h_empty.to(if hover_btn == Some(Btn::Empty) {
            1.0
        } else {
            0.0
        });
        an.h_cancel.to(if hover_btn == Some(Btn::Cancel) {
            1.0
        } else {
            0.0
        });
        an.h_delete.to(if hover_btn == Some(Btn::Delete) {
            1.0
        } else {
            0.0
        });
        an.p_more
            .to(if pressed == Some(Btn::More) { 1.0 } else { 0.0 });
        an.p_open
            .to(if pressed == Some(Btn::Open) { 1.0 } else { 0.0 });
        an.p_empty.to(if pressed == Some(Btn::Empty) {
            1.0
        } else {
            0.0
        });
        an.p_cancel.to(if pressed == Some(Btn::Cancel) {
            1.0
        } else {
            0.0
        });
        an.p_delete.to(if pressed == Some(Btn::Delete) {
            1.0
        } else {
            0.0
        });
        an.confirm.to(if in_confirm { 1.0 } else { 0.0 });
        an.drop.to(if in_drop { 1.0 } else { 0.0 });
        an.busy.to(if in_busy { 1.0 } else { 0.0 });
        an.card_scale.to(1.0 + 0.03 * an.drop.value);
        // The bin mark sits perfectly level at rest; tilting is reserved as
        // hover / confirm / drop / drag feedback.
        let tilt_base = -10.0 * an.hover.value
            - 15.0 * an.confirm.value
            - 20.0 * an.drop.value
            - if dragging { 8.0 } else { 0.0 };
        an.tilt.to(tilt_base);
        an.chip_lift.to(2.2 * an.hover.value + 4.5 * an.drop.value);
        an.chip_scale
            .to(1.0 + 0.03 * an.hover.value + 0.055 * an.drop.value);
        if dragging {
            // parallax targets were set by drag_move
        } else if hover_card {
            an.chip_px.to(((lx - 46.0) / 46.0).clamp(-1.0, 1.0));
            an.chip_py.to(((ly - 44.0) / 46.0).clamp(-1.0, 1.0));
        } else {
            an.chip_px.to(0.0);
            an.chip_py.to(0.0);
        }
        an.shake.to(0.0);
        if !dragging {
            an.lag_x.to(0.0);
            an.lag_y.to(0.0);
        }
        an.step(dt);
    }

    fn step_console_anims(&mut self, dt: f32) {
        if self.console.is_none() {
            return;
        }
        // Clear hover when the cursor leaves the window (mouse messages stop then).
        if let Some(c) = &self.console {
            if c.slider_active.is_none() && c.hover != ConsoleHit::None {
                let (px, py) = self.cursor;
                let inside = px >= c.win.pos.0
                    && py >= c.win.pos.1
                    && px < c.win.pos.0 + c.win.size.0 as i32
                    && py < c.win.pos.1 + c.win.size.1 as i32;
                if !inside || !window_under_cursor_is(c.win.hwnd) {
                    if let Some(c) = &mut self.console {
                        c.hover = ConsoleHit::None;
                        c.ui_need = true;
                    }
                }
            }
        }
        let cfg = &self.cfg;
        let dock_len = cfg.dock_items.len().min(DOCK_MAX);
        let Some(c) = &mut self.console else {
            return;
        };
        let hover = c.hover;
        let pressed = c.pressed;
        let slider_active = c.slider_active;
        let studio_tab = c.studio_tab;
        let page = c.page;
        let dock_page = c.dock_page;
        let tile_start = dock_page * console::DOCK_PAGE_SIZE;
        let moving = {
            let a = &mut c.anims;
            a.intro.to(1.0);
            a.page_t.to(1.0);
            a.h_close.to(if hover == ConsoleHit::Close { 1.0 } else { 0.0 });
            a.p_close.to(if pressed == ConsoleHit::Close { 1.0 } else { 0.0 });
            a.h_min.to(if hover == ConsoleHit::Minimize { 1.0 } else { 0.0 });
            a.p_min.to(if pressed == ConsoleHit::Minimize { 1.0 } else { 0.0 });
            for (i, spring) in a.h_nav.iter_mut().enumerate() {
                spring.to(if hover == ConsoleHit::Nav(i) { 1.0 } else { 0.0 });
            }
            for i in 0..console::TOGGLE_COUNT {
                a.toggle[i].to(if console::toggle_bool(cfg, i) {
                    1.0
                } else {
                    0.0
                });
                a.h_toggle[i].to(if hover == ConsoleHit::Toggle(i) { 1.0 } else { 0.0 });
            }
            a.size_t.to(cfg.size.index() as f32);
            a.theme_t.to(cfg.theme.index() as f32);
            a.swatch_t.to(cfg.accent.index() as f32);
            a.style_t.to(cfg.glass.index() as f32);
            for (i, spring) in a.h_swatch.iter_mut().enumerate() {
                spring.to(if hover == ConsoleHit::Swatch(i) { 1.0 } else { 0.0 });
            }
            for (i, spring) in a.h_style.iter_mut().enumerate() {
                spring.to(if hover == ConsoleHit::StyleCell(i) { 1.0 } else { 0.0 });
            }
            for i in 0..console::STATUS_TOGGLE_COUNT {
                a.status_toggle[i].to(if console::status_toggle_bool(cfg, i) {
                    1.0
                } else {
                    0.0
                });
                a.h_status_toggle[i].to(if hover == ConsoleHit::StatusToggle(i) {
                    1.0
                } else {
                    0.0
                });
            }
            a.trigger_t.to(cfg.top_bar_trigger.index() as f32);
            for i in 0..console::SLIDER_COUNT {
                if slider_active != Some(i) {
                    a.slider[i].to(console::slider_norm(cfg, i));
                }
                a.h_slider[i].to(if studio_tab == 0 && hover == ConsoleHit::Slider(i) {
                    1.0
                } else {
                    0.0
                });
            }
            for i in 0..console::DOCK_SLIDER_COUNT {
                if slider_active != Some(100 + i) {
                    a.dock_slider[i].to(console::dock_slider_norm(cfg, i));
                }
                let dock_tab_hover = studio_tab == 1
                    && page == console::PAGE_STUDIO
                    && i < console::DOCK_TAB_SLIDER_COUNT
                    && hover == ConsoleHit::Slider(i);
                let dock_page_hover =
                    page == console::PAGE_DOCK && i == 5 && hover == ConsoleHit::Slider(5);
                a.h_dock_slider[i].to(if dock_tab_hover || dock_page_hover {
                    1.0
                } else {
                    0.0
                });
            }
            for i in 0..console::DESK_SLIDER_COUNT {
                if slider_active != Some(200 + i) {
                    a.desk_slider[i].to(console::desk_slider_norm(cfg, i));
                }
                a.h_desk_slider[i].to(if studio_tab == 2 && hover == ConsoleHit::Slider(i) {
                    1.0
                } else {
                    0.0
                });
            }
            for i in 0..console::TOPBAR_SLIDER_COUNT {
                if slider_active != Some(300 + i) {
                    a.top_bar_slider[i].to(console::top_bar_slider_norm(cfg, i));
                }
                a.h_top_bar_slider[i].to(if studio_tab == 3 && hover == ConsoleHit::Slider(i) {
                    1.0
                } else {
                    0.0
                });
            }
            for i in 0..5 {
                a.dock_toggle[i].to(if console::dock_toggle_bool(cfg, i) {
                    1.0
                } else {
                    0.0
                });
                a.h_dock_toggle[i].to(if hover == ConsoleHit::DockToggle(i) {
                    1.0
                } else {
                    0.0
                });
            }
            a.top_bar_mode_t.to(cfg.top_bar_mode.index() as f32);
            a.top_bar_fs_t.to(cfg.top_bar_fullscreen_mode.index() as f32);
            for (k, spring) in a.h_tile.iter_mut().enumerate() {
                let h = match hover {
                    ConsoleHit::DockTile(i) | ConsoleHit::RemoveItem(i)
                        if tile_start + i == k =>
                    {
                        1.0
                    }
                    ConsoleHit::AddApp if k == dock_len => 1.0,
                    _ => 0.0,
                };
                spring.to(h);
            }
            for (k, spring) in a.h_remove.iter_mut().enumerate() {
                spring.to(if matches!(hover, ConsoleHit::RemoveItem(i) if tile_start + i == k) {
                    1.0
                } else {
                    0.0
                });
            }
            a.h_reset.to(if hover == ConsoleHit::Reset { 1.0 } else { 0.0 });
            a.h_cfg.to(if hover == ConsoleHit::OpenConfig { 1.0 } else { 0.0 });
            a.step(dt)
        };
        if moving {
            c.ui_need = true;
        }
        if c.base_dirty {
            self.force_render = true;
        }
    }

    fn dock_fs_hide_active(&self) -> bool {
        self.cfg.dock && self.cfg.dock_fullscreen_autohide && self.fullscreen_fg
    }

    /// While a fullscreen app is open, the Dock lives in the topmost band so
    /// that revealing it at the bottom edge shows it above the fullscreen app.
    fn dock_layer_topmost(&self) -> bool {
        self.cfg.dock_topmost || self.dock_fs_hide_active()
    }

    fn dock_peek_hide(&self, hide: f32) -> f32 {
        if self.dock_fs_hide_active() {
            // Cancel the normal auto-hide peek and the configured bottom gap so
            // the fully hidden capsule sits completely below the screen edge.
            let gap = self
                .cfg
                .dock_bottom
                .clamp(crate::config::DOCK_BOTTOM_RANGE.0, crate::config::DOCK_BOTTOM_RANGE.1);
            hide.clamp(0.0, 1.0) * (dock::DOCK_PEEK + gap)
        } else {
            0.0
        }
    }

    fn dock_shift(&self, icon: f32, hide: f32) -> f32 {
        dock::hidden_shift(icon, hide) + self.dock_peek_hide(hide)
    }

    /// The Dock window reserves transparent headroom above the capsule for
    /// hover magnification; a composition window's whole rectangle is clickable
    /// otherwise, blocking the app underneath. Toggle WS_EX_TRANSPARENT so only
    /// the capsule itself takes mouse input.
    fn sync_dock_click_through(&mut self, over_body: bool) {
        let fs_hide = self.dock_fs_hide_active();
        let Some(d) = &mut self.dock else { return };
        let hidden_now = (self.cfg.dock_autohide || fs_hide) && d.anims.hide.value > 0.85;
        let interactive = !hidden_now
            && (over_body
                || d.pressed.is_some()
                || d.pressed_fn.is_some()
                || d.drag.is_some());
        let want = !interactive;
        if d.click_through == want {
            return;
        }
        d.click_through = want;
        let hwnd = d.win.hwnd;
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let bit = WS_EX_TRANSPARENT.0 as isize;
            let next = if want { ex | bit } else { ex & !bit };
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
        }
    }

    /// Clips the Dock window to its capsule body while idle. The window is
    /// taller than the capsule to hold hover magnification and the name label;
    /// without a region that transparent headroom swallows clicks meant for
    /// the desktop/apps underneath. During hover the full window region is
    /// restored so the magnified icons and label are not clipped.
    fn sync_dock_window_region(&mut self, over_body: bool) {
        let n = self.dock_len();
        let pinned_n = self.dock_pinned_len().min(n);
        let icon = self.dock_fit_icon;
        let s = self.scale.max(0.1);
        let order = &self.cfg.dock_widgets;
        let peek_extra = self
            .dock
            .as_ref()
            .map(|d| self.dock_peek_hide(d.anims.hide.value))
            .unwrap_or(0.0);
        let fs_hide = self.dock_fs_hide_active();
        let Some(d) = &mut self.dock else { return };
        let hidden_now = (self.cfg.dock_autohide || fs_hide) && d.anims.hide.value > 0.85;
        let interactive = !hidden_now
            && (over_body
                || d.pressed.is_some()
                || d.pressed_fn.is_some()
                || d.drag.is_some());
        let hwnd = d.win.hwnd;
        if interactive {
            if d.region_limited {
                unsafe {
                    let _ = SetWindowRgn(hwnd, None, true);
                }
                d.region_limited = false;
                d.region_key = 0;
            }
            return;
        }
        let m = dock::metrics_pinned(n, pinned_n, icon, order);
        let shift = dock::hidden_shift(icon, d.anims.hide.value) + peek_extra;
        // Use a plain rectangle (never a rounded region: Windows window
        // regions are 1-bit masks and visibly stair-step the anti-aliased
        // glass rim). The rectangle encloses the capsule with a 2 px margin
        // so the shader's smooth corner pixels are never clipped.
        let pad = 2;
        let x = (dock::DOCK_PAD * s).round() as i32 - pad;
        let y = ((dock::body_base_y(icon) + shift) * s).round() as i32 - pad;
        let w = (m.body_w * s).round().max(1.0) as i32 + pad * 2;
        let h = (m.dock_h * s).round().max(1.0) as i32 + pad * 2;
        let key = (x as u32 as u64)
            | ((y as u32 as u64) << 16)
            | ((w as u32 as u64) << 32)
            | ((h as u32 as u64) << 48);
        if d.region_limited && d.region_key == key {
            return;
        }
        unsafe {
            let rgn = CreateRectRgn(x, y, x + w, y + h);
            if rgn.is_invalid() {
                return;
            }
            if SetWindowRgn(hwnd, rgn, true) == 0 {
                let _ = DeleteObject(rgn);
            } else {
                d.region_limited = true;
                d.region_key = key;
            }
        }
    }

    /// True while the Dock's own presented frame is still changing: a pending
    /// UI repaint, an active hover / press / bounce / hide / drop spring, or a
    /// glass-only animation (Aurora). Used to hold backdrop publishing until
    /// the screen matches the ring again.
    fn dock_ui_transitioning(&self) -> bool {
        self.dock
            .as_ref()
            .is_some_and(|d| d.ui_need || d.glass_need || d.anims.active())
    }

    /// Queues a Dock UI repaint (labels / preview visibility changed).
    fn invalidate_dock_ui(&mut self) {
        if let Some(d) = &mut self.dock {
            d.ui_need = true;
        }
    }

    /// Whether the cursor is inside the dock capsule body (not the transparent
    /// magnification headroom above it).
    fn dock_cursor_in_body(&self) -> bool {
        let Some(d) = &self.dock else { return false };
        let (px, py) = win::cursor_pos();
        if px < d.win.pos.0
            || py < d.win.pos.1
            || px >= d.win.pos.0 + d.win.size.0 as i32
            || py >= d.win.pos.1 + d.win.size.1 as i32
        {
            return false;
        }
        let s = self.scale.max(0.1);
        let lx = (px - d.win.pos.0) as f32 / s;
        let ly = (py - d.win.pos.1) as f32 / s;
        let n = self.dock_len();
        let pinned_n = self.dock_pinned_len().min(n);
        let icon = self.dock_fit_icon;
        let shift = self.dock_shift(icon, d.anims.hide.value);
        dock::inside_body_pinned(
            lx,
            ly,
            n,
            pinned_n,
            icon,
            shift,
            &self.cfg.dock_widgets,
        )
    }

    /// Returns true when a closing dock has finished its exit animation.
    fn step_dock_anims(&mut self, dt: f32) -> bool {
        let n = self.dock_len();
        let pinned_n = self.dock_pinned_len().min(n);
        let icon = self.dock_fit_icon;
        let fs_hide = self.dock_fs_hide_active();
        let autohide = self.cfg.dock_autohide || fs_hide;
        let peek_extra = self
            .dock
            .as_ref()
            .map(|d| self.dock_peek_hide(d.anims.hide.value))
            .unwrap_or(0.0);
        let bottom_hot = fs_hide
            && self.status_work_metrics().is_some_and(|(x, y, w, _, _, _)| {
                let (px, py) = self.cursor;
                crate::sys::fullscreen::monitor_rect_at(x + w as i32 / 2, y).is_some_and(
                    |(ml, _, mr, mb)| px >= ml && px < mr && py >= mb - 1,
                )
            });
        let (hwnd, inside_rect, over_body, in_fs_hold, hit) = {
            let Some(d) = &self.dock else { return false };
            let (px, py) = self.cursor;
            let inside_rect = px >= d.win.pos.0 - 2
                && py >= d.win.pos.1 - 2
                && px < d.win.pos.0 + d.win.size.0 as i32 + 2
                && py < d.win.pos.1 + d.win.size.1 as i32 + 2;
            let shift = dock::hidden_shift(icon, d.anims.hide.value) + peek_extra;
            let (lx, ly) = self.dock_logical(px, py).unwrap_or((-1.0, -1.0));
            let over_body = inside_rect
                && dock::inside_body_pinned(
                    lx,
                    ly,
                    n,
                    pinned_n,
                    icon,
                    shift,
                    &self.cfg.dock_widgets,
                );
            // Fixed hold zone for a revealed fullscreen Dock: from the
            // capsule's revealed top edge down to the screen bottom, including
            // the gap below the capsule. Using fixed geometry (not the sliding
            // body position) keeps the Dock from bobbing up and down, and the
            // separate latch means a hidden Dock never wakes without touching
            // the bottom screen row.
            let s = self.scale.max(0.1);
            let m = dock::metrics_pinned(n, pinned_n, icon, &self.cfg.dock_widgets);
            let hx0 = d.win.pos.0 as f32 + dock::DOCK_PAD * s;
            let hx1 = hx0 + m.body_w * s;
            let hy0 = d.win.pos.1 as f32 + dock::body_base_y(icon) * s - 2.0;
            let in_fs_hold = fs_hide
                && (px as f32) >= hx0
                && (px as f32) < hx1
                && (py as f32) >= hy0;
            // The transparent headroom above the capsule must neither trigger
            // hover nor swallow clicks meant for the window underneath.
            let in_zone = inside_rect && (autohide || over_body);
            let hit = if in_zone && d.pressed.is_none() && d.drag.is_none() && shift < 20.0 {
                dock::hit_test_pinned(
                    lx,
                    ly,
                    n,
                    pinned_n,
                    icon,
                    shift,
                    &self.cfg.dock_widgets,
                )
            } else {
                dock::DockHit::None
            };
            (d.win.hwnd, inside_rect, over_body, in_fs_hold, hit)
        };
        self.sync_dock_click_through(over_body);
        self.sync_dock_window_region(over_body);
        let pointer_in = if fs_hide {
            // Only the very last screen row wakes the Dock; the latch keeps it
            // open while the pointer moves up into the capsule hold zone.
            if bottom_hot {
                self.dock_fs_open = true;
            } else if self.dock_fs_open && !in_fs_hold {
                self.dock_fs_open = false;
            }
            bottom_hot || (self.dock_fs_open && in_fs_hold)
        } else {
            self.dock_fs_open = false;
            inside_rect && (autohide || (over_body && window_under_cursor_is(hwnd)))
        };
        let hit = if pointer_in { hit } else { dock::DockHit::None };
        let (hover_idx, hover_fn, closing) = {
            let Some(d) = &self.dock else { return false };
            match hit {
                dock::DockHit::Item(i) => (Some(i), None, d.closing),
                other => match dock::widget_kind(other) {
                    Some(kind) => (None, Some(kind), d.closing),
                    None => (None, None, d.closing),
                },
            }
        };
        let Some(d) = &mut self.dock else {
            return false;
        };
        d.pointer_in = pointer_in;
        if d.hover_idx != hover_idx {
            d.hover_idx = hover_idx;
            d.ui_need = true;
        }
        if d.hover_fn != hover_fn {
            d.hover_fn = hover_fn;
            d.ui_need = true;
        }
        let dragging = d.drag.as_ref().map(|g| g.active).unwrap_or(false);
        for i in 0..DOCK_DISPLAY_MAX {
            let target = match hover_idx {
                Some(h) if i == h => 1.0,
                Some(h) if i.abs_diff(h) == 1 => 0.36,
                Some(h) if i.abs_diff(h) == 2 => 0.08,
                _ => 0.0,
            };
            d.anims.hover[i].to(if i < n && !dragging { target } else { 0.0 });
            let pressed = d.pressed == Some(i) && !dragging;
            d.anims.press[i].to(if pressed { 1.0 } else { 0.0 });
        }
        for i in 0..DOCK_WIDGET_COUNT {
            d.anims.fn_hover[i].to(if hover_fn == Some(i) { 1.0 } else { 0.0 });
            d.anims.fn_press[i].to(if d.pressed_fn == Some(i) { 1.0 } else { 0.0 });
        }
        d.anims.intro.to(if closing { 0.0 } else { 1.0 });
        // Running-app dots from the background process watcher.
        let flags = match self.dock_running.lock() {
            Ok(r) => {
                let mut out = [false; DOCK_DISPLAY_MAX];
                for (i, v) in r.iter().enumerate().take(DOCK_DISPLAY_MAX) {
                    out[i] = *v;
                }
                // Temporary running-app tiles are always "running".
                for flag in out.iter_mut().take(n.min(DOCK_DISPLAY_MAX)).skip(pinned_n) {
                    *flag = true;
                }
                out
            }
            Err(_) => [false; DOCK_DISPLAY_MAX],
        };
        if d.running != flags {
            d.running = flags;
            d.ui_need = true;
        }
        if let Some((_, at)) = &d.hint {
            if at.elapsed() > Duration::from_millis(1200) {
                d.hint = None;
            }
            d.ui_need = true;
        }
        let keep_open = pointer_in || d.pressed.is_some() || d.pressed_fn.is_some() || d.drag.is_some();
        d.anims
            .hide
            .to(if autohide && !keep_open && !closing { 1.0 } else { 0.0 });
        let mut moving = d.anims.step(dt);
        // Snap the hide spring once it is visually indistinguishable from its
        // target: this lets deferred backdrop publishing resume promptly after
        // a reveal instead of waiting for the spring's 0.0004 settle tail.
        let hide_target = d.anims.hide.target;
        if (d.anims.hide.value - hide_target).abs() < 0.003
            && d.anims.hide.velocity.abs() < 0.05
        {
            d.anims.hide.jump(hide_target);
            moving = true;
        }
        if moving {
            d.ui_need = true;
        }
        closing && d.anims.intro.value < 0.03 && d.anims.intro.settled()
    }

    // ------------------------------------------------------------------
    // Input polling
    // ------------------------------------------------------------------

    fn poll_input(&mut self) {
        self.cursor = win::cursor_pos();
        let esc = win::async_key_down(VK_ESCAPE.0 as i32);
        if esc && !self.esc_was_down {
            if self.menu.as_ref().is_some_and(|m| !m.closing) {
                self.close_menu();
            } else if self.start_menu.as_ref().is_some_and(|s| !s.closing) {
                self.close_start_menu();
            } else if self.tray_panel.as_ref().is_some_and(|t| !t.closing) {
                self.close_tray_panel();
            } else if self.top_panel.as_ref().is_some_and(|p| !p.closing) {
                self.close_top_panel();
            } else if self.control_center.as_ref().is_some_and(|c| !c.closing) {
                self.close_control_center();
            } else if matches!(self.phase, CardPhase::Confirm) {
                self.cancel_confirm();
            } else if self.console.is_some() {
                self.hide_console();
            }
        }
        self.esc_was_down = esc;

        // hover for the recycle widget (positional, only when our window is on top)
        let was_hover = self.hover_card;
        self.hover_card = false;
        self.hover_btn = None;
        if self.dragging.is_some() {
            self.hover_card = true;
            if let Some(d) = &mut self.dragging {
                d.last_cursor = self.cursor;
            }
        } else if !matches!(self.phase, CardPhase::Drop { .. })
            && self.cursor_in_card_window()
            && window_under_cursor_is(self.hwnd)
        {
            self.hover_card = true;
            self.hover_btn = self.button_at(self.cursor);
        }
        if was_hover != self.hover_card {
            self.force_render = true;
        }
    }

    fn cursor_in_card_window(&self) -> bool {
        let (px, py) = self.cursor;
        px >= self.card.pos.0
            && py >= self.card.pos.1
            && px < self.card.pos.0 + self.card.size.0 as i32
            && py < self.card.pos.1 + self.card.size.1 as i32
    }

    fn card_logical(&self, sx: i32, sy: i32) -> (f32, f32) {
        if self.card_snapped() {
            let d = self.bin_bubble_logical();
            let k = self.card.size.0 as f32 / d.max(1.0);
            return (
                (sx as f32 - self.card.pos.0 as f32) / k.max(0.01),
                (sy as f32 - self.card.pos.1 as f32) / k.max(0.01),
            );
        }
        let (ox, oy, _, _) = self.card_body_phys();
        let u = self.scale * self.zoom();
        (
            (sx as f32 - self.card.pos.0 as f32 - ox) / u,
            (sy as f32 - self.card.pos.1 as f32 - oy) / u,
        )
    }

    fn button_at(&self, screen: (i32, i32)) -> Option<Btn> {
        let (lx, ly) = self.card_logical(screen.0, screen.1);
        if self.card_snapped() {
            let b = card::bin_bubble_layout(self.bin_bubble_logical());
            return match &self.phase {
                CardPhase::Confirm => {
                    if b.delete.contains(lx, ly) {
                        Some(Btn::Delete)
                    } else if b.cancel.contains(lx, ly) {
                        Some(Btn::Cancel)
                    } else {
                        None
                    }
                }
                CardPhase::Idle => {
                    if self.hover_card && b.open.contains(lx, ly) {
                        Some(Btn::Open)
                    } else if self.hover_card && b.empty.contains(lx, ly) {
                        Some(Btn::Empty)
                    } else {
                        None
                    }
                }
                _ => None,
            };
        }
        let lay = card::layout();
        match &self.phase {
            CardPhase::Confirm => {
                if lay.delete.contains(lx, ly) {
                    Some(Btn::Delete)
                } else if lay.cancel.contains(lx, ly) {
                    Some(Btn::Cancel)
                } else {
                    None
                }
            }
            // Clear / Open only exist while the pointer is over the card
            // (they fade in on hover), so they are only clickable then too.
            CardPhase::Idle => {
                if lay.more.contains(lx, ly) {
                    Some(Btn::More)
                } else if self.hover_card && lay.open.contains(lx, ly) {
                    Some(Btn::Open)
                } else if self.hover_card && lay.empty.contains(lx, ly) {
                    Some(Btn::Empty)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Screen position where the "…" menu should open: right-aligned with the
    /// button and just below it.
    fn more_menu_anchor(&self) -> (i32, i32) {
        let (ox, oy, _, h) = self.card_body_phys();
        let u = self.scale * self.zoom();
        let m = card::layout().more;
        let x = self.card.pos.0 as f32 + ox + (m.x + m.w) * u;
        let y = self.card.pos.1 as f32 + oy + h + 6.0 * u;
        (x.round() as i32, y.round() as i32)
    }

    // ------------------------------------------------------------------
    // Card mouse handling
    // ------------------------------------------------------------------

    fn on_card_mouse(&mut self, msg: u32, lp: LPARAM) {
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let sx = x + self.card.pos.0;
        let sy = y + self.card.pos.1;
        match msg {
            WM_LBUTTONDOWN => {
                self.cursor = (sx, sy);
                let btn = self.button_at((sx, sy));
                if matches!(self.phase, CardPhase::Confirm) {
                    match btn {
                        Some(b @ (Btn::Delete | Btn::Cancel)) => {
                            self.pressed = Some(b);
                            unsafe {
                                SetCapture(self.hwnd);
                            }
                        }
                        _ => self.cancel_confirm(),
                    }
                    return;
                }
                if let Some(b) = btn {
                    self.pressed = Some(b);
                    self.bubble_press = if self.card_snapped() {
                        Some((sx, sy))
                    } else {
                        None
                    };
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                    return;
                }
                let (lx, ly) = self.card_logical(sx, sy);
                let on_body = if self.card_snapped() {
                    let r = self.bin_bubble_logical() * 0.5;
                    (lx - r).powi(2) + (ly - r).powi(2) <= r * r
                } else {
                    card::layout().card.contains(lx, ly)
                };
                if on_body
                    && !matches!(self.phase, CardPhase::Busy { .. } | CardPhase::Drop { .. })
                {
                    self.begin_drag((sx, sy));
                }
            }
            WM_MOUSEMOVE => {
                self.cursor = (sx, sy);
                if self.dragging.is_some() {
                    self.drag_move((sx, sy));
                } else if let Some((px, py)) = self.bubble_press {
                    // Pressing a hover action and moving turns into a drag of
                    // the whole bin bubble.
                    if (sx - px).abs() + (sy - py).abs() >= 4 {
                        self.bubble_press = None;
                        self.pressed = None;
                        self.begin_drag((px, py));
                        self.drag_move((sx, sy));
                    }
                }
            }
            WM_LBUTTONUP => {
                self.cursor = (sx, sy);
                self.bubble_press = None;
                let pressed = self.pressed.take();
                let was_drag = self.dragging.is_some();
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(b) = pressed {
                    if self.button_at((sx, sy)) == Some(b) {
                        self.on_button(b);
                    }
                } else if was_drag {
                    self.end_drag();
                }
            }
            WM_RBUTTONUP => {
                self.cursor = (sx, sy);
                self.show_card_menu();
            }
            WM_CAPTURECHANGED => {
                self.pressed = None;
                self.bubble_press = None;
                if self.dragging.is_some() {
                    self.end_drag();
                }
            }
            _ => {}
        }
    }

    /// Right-click on the recycle widget: a small flat menu in the app's own
    /// style (open / empty / settings / exit).
    fn show_card_menu(&mut self) {
        let tr = self.tr;
        let items = vec![
            MenuItem::new(tr.tray_open(), MenuIcon::Open),
            MenuItem::new(tr.tray_empty(), MenuIcon::Empty).sep(),
            MenuItem::new(tr.tray_panel(), MenuIcon::Settings),
            MenuItem::new(tr.tray_exit(), MenuIcon::Exit),
        ];
        let actions = vec![
            MenuAction::OpenBin,
            MenuAction::EmptyBin,
            MenuAction::Settings,
            MenuAction::Exit,
        ];
        self.show_custom_menu(items, actions);
    }

    /// Opens the custom popup menu at the cursor (clamped to the work area).
    fn show_custom_menu(&mut self, items: Vec<MenuItem>, actions: Vec<MenuAction>) {
        let (cx, cy) = win::cursor_pos();
        self.show_custom_menu_at(items, actions, (cx, cy), false);
    }

    /// Opens the custom popup menu with its top-left corner at `anchor`
    /// (clamped to the work area). When `right_align` is set the menu's right
    /// edge is aligned with `anchor.0` instead (used by the "…" button).
    fn show_custom_menu_at(
        &mut self,
        items: Vec<MenuItem>,
        actions: Vec<MenuAction>,
        anchor: (i32, i32),
        right_align: bool,
    ) {
        self.show_menu_at_style(items, actions, anchor, right_align, false);
    }

    fn show_system_menu_at(
        &mut self,
        items: Vec<MenuItem>,
        actions: Vec<MenuAction>,
        anchor: (i32, i32),
        right_align: bool,
    ) {
        self.show_menu_at_style(items, actions, anchor, right_align, true);
    }

    fn show_menu_at_style(
        &mut self,
        mut items: Vec<MenuItem>,
        actions: Vec<MenuAction>,
        anchor: (i32, i32),
        right_align: bool,
        system_style: bool,
    ) {
        self.destroy_menu();
        if items.is_empty() {
            return;
        }
        // Menus without explicit action indices keep the historical parallel
        // `items[i] <-> actions[i]` mapping.
        for (i, it) in items.iter_mut().enumerate() {
            if it.action.is_none() && it.submenu.is_empty() {
                it.action = Some(i);
            }
        }
        let scale = self.scale;
        let w = (menu::MENU_W * scale).round().max(32.0) as u32;
        let h = (menu::menu_height(&items) * scale).round().max(32.0) as u32;
        let (cx, cy) = anchor;
        let wa = work_area_near(cx, cy);
        let want_x = if right_align { cx - w as i32 } else { cx };
        let x = want_x.min(wa.right - w as i32 - 4).max(wa.left + 4);
        let y = cy.min(wa.bottom - h as i32 - 4).max(wa.top + 4);
        let title = crate::sys::to_wide("Glass Home Menu");
        let ptr: *mut App = self;
        let Some(hwnd) = win::create_layered_window(
            MENU_CLASS,
            PCWSTR(title.as_ptr()),
            WS_EX_TOPMOST,
            w as i32,
            h as i32,
            ptr.cast(),
        ) else {
            return;
        };
        let Some(surface) = LayeredSurface::new(hwnd, w as usize, h as usize) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        };
        let Some(pix) = Pixmap::new(w, h) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        };
        self.menu = Some(MenuState {
            hwnd,
            surface,
            pix,
            pos: (x, y),
            root_pos: (x, y),
            size: (w, h),
            items,
            actions,
            hover: None,
            sub_open: None,
            sub_hover: None,
            sub_left: false,
            fade: 0.0,
            closing: false,
            system_style,
        });
        win::resize_window(hwnd, x, y, w as i32, h as i32, Some(Z_TOPMOST));
        self.render_menu_now();
        win::show_no_activate(hwnd);
        unsafe {
            SetCapture(hwnd);
        }
        // Sample the buttons now: the click that opened the menu (or the
        // button still held during a press) must not count as an outside click.
        self.menu_btn_down = win::async_key_down(VK_LBUTTON.0 as i32)
            || win::async_key_down(VK_RBUTTON.0 as i32);
    }

    /// Recomputes the popup window geometry for the current root/submenu
    /// state, resizes the layered surface and moves the window.
    fn layout_menu_window(&mut self) {
        let scale = self.scale;
        let Some(m) = self.menu.as_ref() else { return };
        let root_w = (menu::MENU_W * scale).round().max(32.0) as i32;
        let root_h = (menu::menu_height(&m.items) * scale).round().max(32.0) as i32;
        let (rx, ry) = m.root_pos;
        let wa = work_area_near(rx, ry);
        let sub = m
            .sub_open
            .and_then(|i| m.items.get(i).map(|it| (i, it)))
            .filter(|(_, it)| !it.submenu.is_empty());
        let (pos, size, sub_left) = if let Some((si, item)) = sub {
            let sub_w = root_w;
            let sub_h = (menu::menu_height(&item.submenu) * scale).round().max(32.0) as i32;
            let sub_top = (menu::item_top(&m.items, si) * scale).round() as i32;
            let left = rx + root_w + sub_w > wa.right - 4;
            let win_w = root_w + sub_w;
            let win_x = if left { rx - sub_w } else { rx };
            let sub_bottom = sub_top + sub_h;
            let win_h = root_h.max(sub_bottom);
            let win_y = if ry + win_h > wa.bottom - 4 && root_h <= wa.bottom - 4 - ry {
                (wa.bottom - 4 - root_h).max(wa.top + 4).min(ry)
            } else {
                ry
            };
            ((win_x, win_y), (win_w as u32, win_h as u32), left)
        } else {
            ((rx, ry), (root_w as u32, root_h as u32), false)
        };
        let changed = {
            let Some(m) = self.menu.as_mut() else { return };
            let changed = m.size != size || m.pos != pos || m.sub_left != sub_left;
            m.pos = pos;
            m.size = size;
            m.sub_left = sub_left;
            changed
        };
        if !changed {
            return;
        }
        let (Some(new_pix), true) = (Pixmap::new(size.0, size.1), {
            let Some(m) = self.menu.as_mut() else { return };
            m.surface.resize(size.0 as usize, size.1 as usize)
        }) else {
            return;
        };
        let hwnd = {
            let Some(m) = self.menu.as_mut() else { return };
            m.pix = new_pix;
            m.hwnd
        };
        win::resize_window(hwnd, pos.0, pos.1, size.0 as i32, size.1 as i32, Some(Z_TOPMOST));
    }

    fn menu_open_submenu(&mut self, idx: Option<usize>) {
        let same = {
            let Some(m) = self.menu.as_mut() else { return };
            let same = m.sub_open == idx;
            if !same {
                m.sub_open = idx;
                m.sub_hover = None;
            }
            same
        };
        if !same {
            self.layout_menu_window();
            self.render_menu_now();
        }
    }

    fn render_menu_now(&mut self) {
        let scale = self.scale;
        let theme = self.theme.theme.clone();
        let Some(m) = self.menu.as_mut() else { return };
        m.pix.data_mut().fill(0);
        let root_x = if m.sub_open.is_some() && m.sub_left {
            menu::MENU_W
        } else {
            0.0
        };
        let sub = m.sub_open.and_then(|i| m.items.get(i).map(|it| (i, it)));
        if let Some((si, item)) = sub {
            menu::paint_menu_at(
                &mut m.pix,
                root_x,
                0.0,
                &m.items,
                m.hover,
                scale,
                &theme,
                &mut self.text,
            );
            let sub_x = if m.sub_left { 0.0 } else { menu::MENU_W };
            let sub_y = menu::item_top(&m.items, si);
            menu::paint_menu_at(
                &mut m.pix,
                sub_x,
                sub_y,
                &item.submenu,
                m.sub_hover,
                scale,
                &theme,
                &mut self.text,
            );
        } else if m.system_style {
            menu::paint_system_menu_at(
                &mut m.pix,
                0.0,
                0.0,
                &m.items,
                m.hover,
                scale,
                &theme,
                &mut self.text,
            );
        } else {
            menu::paint_menu_at(
                &mut m.pix,
                0.0,
                0.0,
                &m.items,
                m.hover,
                scale,
                &theme,
                &mut self.text,
            );
        }
        let t = m.fade.clamp(0.0, 1.0);
        let op = t * t * (3.0 - 2.0 * t);
        let _ = m
            .surface
            .present_scaled(&m.pix, m.pos.0, m.pos.1, false, op);
    }

    /// Starts the menu's fade-out; the window is destroyed once transparent.
    fn close_menu(&mut self) {
        let Some(m) = self.menu.as_mut() else { return };
        if m.closing {
            return;
        }
        m.closing = true;
        unsafe {
            let _ = ReleaseCapture();
        }
        self.force_render = true;
    }

    /// Destroys the menu window immediately (used before opening a new menu
    /// or when the app shuts down).
    fn destroy_menu(&mut self) {
        let Some(m) = self.menu.take() else { return };
        unsafe {
            let _ = ReleaseCapture();
            let _ = DestroyWindow(m.hwnd);
        }
        self.force_render = true;
    }

    fn on_menu_mouse(&mut self, msg: u32, lp: LPARAM) {
        let Some(m) = self.menu.as_ref() else { return };
        if m.closing {
            return;
        }
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let scale = self.scale;
        let (w, h) = (m.size.0 as i32, m.size.1 as i32);
        match msg {
            WM_MOUSEMOVE => {
                let (lx, ly) = (x as f32 / scale, y as f32 / scale);
                let root_x = if m.sub_open.is_some() && m.sub_left {
                    menu::MENU_W
                } else {
                    0.0
                };
                let root_hit = menu::hit_test(&m.items, lx - root_x, ly);
                // Inside the open submenu?
                if let Some(si) = m.sub_open {
                    if let Some(item) = m.items.get(si) {
                        let sub_x = if m.sub_left { 0.0 } else { menu::MENU_W };
                        let sub_y = menu::item_top(&m.items, si);
                        let sub_h = menu::menu_height(&item.submenu);
                        if lx >= sub_x
                            && lx <= sub_x + menu::MENU_W
                            && ly >= sub_y
                            && ly <= sub_y + sub_h
                        {
                            let hit = menu::hit_test(&item.submenu, lx - sub_x, ly - sub_y);
                            if let Some(m) = self.menu.as_mut() {
                                let changed = m.hover != Some(si) || m.sub_hover != hit;
                                m.hover = Some(si);
                                m.sub_hover = hit;
                                if changed {
                                    self.render_menu_now();
                                }
                            }
                            return;
                        }
                    }
                }
                if let Some(hi) = root_hit {
                    let has_sub = self
                        .menu
                        .as_ref()
                        .and_then(|m| m.items.get(hi))
                        .is_some_and(|it| !it.submenu.is_empty());
                    if has_sub {
                        self.menu_open_submenu(Some(hi));
                        let changed = {
                            let Some(m) = self.menu.as_mut() else { return };
                            let c = m.hover != Some(hi);
                            m.hover = Some(hi);
                            m.sub_hover = None;
                            c
                        };
                        if changed {
                            self.render_menu_now();
                        }
                    } else {
                        let changed = {
                            let Some(m) = self.menu.as_mut() else { return };
                            let c = m.hover != Some(hi)
                                || m.sub_open.is_some()
                                || m.sub_hover.is_some();
                            m.hover = Some(hi);
                            m.sub_open = None;
                            m.sub_hover = None;
                            c
                        };
                        if changed {
                            self.layout_menu_window();
                            self.render_menu_now();
                        }
                    }
                } else if m.sub_open.is_none() {
                    let changed = {
                        let Some(m) = self.menu.as_mut() else { return };
                        let c = m.hover.is_some();
                        m.hover = None;
                        c
                    };
                    if changed {
                        self.render_menu_now();
                    }
                }
            }
            WM_LBUTTONUP => {
                let mut action: Option<MenuAction> = None;
                let mut keep = false;
                {
                    let Some(m) = self.menu.as_ref() else { return };
                    if (0..w).contains(&x) && (0..h).contains(&y) {
                        let (lx, ly) = (x as f32 / scale, y as f32 / scale);
                        let root_x = if m.sub_open.is_some() && m.sub_left {
                            menu::MENU_W
                        } else {
                            0.0
                        };
                        if let Some(si) = m.sub_open {
                            if let Some(item) = m.items.get(si) {
                                let sub_x = if m.sub_left { 0.0 } else { menu::MENU_W };
                                let sub_y = menu::item_top(&m.items, si);
                                let sub_h = menu::menu_height(&item.submenu);
                                if lx >= sub_x
                                    && lx <= sub_x + menu::MENU_W
                                    && ly >= sub_y
                                    && ly <= sub_y + sub_h
                                {
                                    if let Some(ci) =
                                        menu::hit_test(&item.submenu, lx - sub_x, ly - sub_y)
                                    {
                                        if let Some(child) = item.submenu.get(ci) {
                                            action = child.action.and_then(|a| m.actions.get(a).copied());
                                        }
                                    }
                                    if action.is_none() {
                                        keep = true;
                                    }
                                }
                            }
                        }
                        if action.is_none() && !keep {
                            if let Some(hi) = menu::hit_test(&m.items, lx - root_x, ly) {
                                if let Some(item) = m.items.get(hi) {
                                    if !item.submenu.is_empty() {
                                        keep = true;
                                        // Defer opening after borrow ends.
                                        let _ = hi;
                                    } else {
                                        action =
                                            item.action.and_then(|a| m.actions.get(a).copied());
                                    }
                                }
                            }
                        }
                    }
                }
                if keep {
                    // Clicking a submenu parent toggles its submenu open.
                    let hi = menu::hit_test(
                        &self.menu.as_ref().unwrap().items,
                        x as f32 / scale
                            - if self.menu.as_ref().unwrap().sub_left
                                && self.menu.as_ref().unwrap().sub_open.is_some()
                            {
                                menu::MENU_W
                            } else {
                                0.0
                            },
                        y as f32 / scale,
                    );
                    self.menu_open_submenu(hi);
                    return;
                }
                self.close_menu();
                if let Some(a) = action {
                    self.on_menu_action(a);
                }
            }
            WM_LBUTTONDOWN => {
                if !(0..w).contains(&x) || !(0..h).contains(&y) {
                    self.close_menu();
                }
            }
            WM_RBUTTONUP | WM_RBUTTONDOWN => self.close_menu(),
            WM_CAPTURECHANGED => self.close_menu(),
            _ => {}
        }
    }

    fn on_menu_action(&mut self, a: MenuAction) {
        match a {
            MenuAction::OpenBin => shell::open_bin(),
            MenuAction::EmptyBin => self.request_empty(),
            MenuAction::Settings => self.show_console(),
            MenuAction::Exit => self.request_exit(),
            MenuAction::TrayOpen => {
                let Some((_, exe)) = self.tray_menu_target.clone() else {
                    return;
                };
                self.close_tray_panel();
                if exe.ends_with("\\glasshome.exe") {
                    self.show_console();
                } else {
                    tray_icons::activate_tray_app(&exe);
                }
            }
            MenuAction::TrayToggleDock => {
                let Some((name, exe)) = self.tray_menu_target.clone() else {
                    return;
                };
                self.close_tray_panel();
                if let Some(pos) = self
                    .cfg
                    .dock_items
                    .iter()
                    .position(|it| it.target.eq_ignore_ascii_case(&exe))
                {
                    self.remove_dock_item(pos);
                } else if !self.add_dock_target(exe.clone(), Some(name)) {
                    self.show_toast(self.tr.dock_full(), ToastKind::Warn, 2.0);
                }
                self.force_render = true;
            }
            MenuAction::TrayReveal => {
                let Some((_, exe)) = self.tray_menu_target.clone() else {
                    return;
                };
                self.close_tray_panel();
                let arg = format!("/select,\"{}\"", exe);
                shell::shell_open("explorer.exe", Some(&arg));
            }
            MenuAction::TrayExit => {
                let Some((_, exe)) = self.tray_menu_target.clone() else {
                    return;
                };
                self.close_tray_panel();
                let _ = tray_icons::terminate_tray_app(&exe);
            }
            MenuAction::LauncherOpen => {
                if let Some(idx) = self.launcher_menu_idx {
                    self.launcher_launch(idx);
                }
            }
            MenuAction::LauncherTogglePin => {
                if let Some(idx) = self.launcher_menu_idx {
                    self.launcher_toggle_pin(idx);
                }
            }
            MenuAction::LauncherReveal => {
                let Some(idx) = self.launcher_menu_idx else { return };
                let Some(target) = self.launcher.as_ref().and_then(|l| {
                    l.filtered
                        .get(idx)
                        .and_then(|&ai| l.apps.get(ai))
                        .map(|a| a.target.clone())
                }) else {
                    return;
                };
                if std::path::Path::new(&target).exists() {
                    let arg = format!("/select,\"{}\"", target);
                    shell::shell_open("explorer.exe", Some(&arg));
                } else if let Some(rest) = target.strip_prefix("shell:") {
                    shell::shell_open("explorer.exe", Some(rest));
                }
            }
            MenuAction::LauncherRunAdmin => {
                let Some(idx) = self.launcher_menu_idx else { return };
                let Some(target) = self.launcher.as_ref().and_then(|l| {
                    l.filtered
                        .get(idx)
                        .and_then(|&ai| l.apps.get(ai))
                        .map(|a| a.target.clone())
                }) else {
                    return;
                };
                if std::path::Path::new(&target).exists() {
                    self.close_launcher();
                    let _ = shell::shell_open_elevated(&target);
                }
            }
            MenuAction::LauncherCopyPath => {
                let Some(idx) = self.launcher_menu_idx else { return };
                let Some((hwnd, target)) = self.launcher.as_ref().and_then(|l| {
                    l.filtered
                        .get(idx)
                        .and_then(|&ai| l.apps.get(ai))
                        .map(|a| (l.hwnd, a.target.clone()))
                }) else {
                    return;
                };
                if shelf::copy_text_to_clipboard(hwnd, &target) {
                    let msg = if self.tr.zh { "已复制路径" } else { "Path copied" };
                    self.show_toast(msg, ToastKind::Ok, 1.6);
                }
            }
            MenuAction::DockOpen(i) => self.launch_dock_index(i),
            MenuAction::DockAdd => self.open_launcher(),
            MenuAction::DockRemove(i) => self.remove_dock_item(i),
            MenuAction::DockHide => self.set_dock(false),
            MenuAction::DockReveal(i) => self.reveal_dock_item(i),
            MenuAction::DockCloseWindows(i) => self.dock_close_windows(i),
            MenuAction::DockPinExtra(i) => self.dock_pin_extra(i),
            MenuAction::WindowActivate(hwnd) => {
                if window_list::activate_window(hwnd) {
                    self.refresh_windows_now();
                }
            }
            MenuAction::WindowClose(hwnd) => {
                if window_list::close_window(hwnd) {
                    self.refresh_windows_now();
                }
            }
            MenuAction::ToggleTopBar => self.toggle_top_bar(!self.cfg.top_bar),
            MenuAction::SetTopBarMode(m) => self.set_top_bar_mode(m),
            MenuAction::ToggleHideTaskbar => self.toggle_hide_win_taskbar(),
            MenuAction::DockToggleTopmost => {
                let on = !self.cfg.dock_topmost;
                self.set_dock_option(2, on);
            }
            MenuAction::DockToggleAutohide => {
                let on = !self.cfg.dock_autohide;
                self.set_dock_option(1, on);
                if let Some(d) = &mut self.dock {
                    d.ui_need = true;
                }
            }
            MenuAction::WidgetSize(cfg_idx, size) => self.desk_set_size(cfg_idx, size),
            MenuAction::WidgetPhotoFolder(cfg_idx) => self.desk_photo_folder(cfg_idx),
            MenuAction::WidgetPhotoFile(cfg_idx) => self.desk_photo_file(cfg_idx),
            MenuAction::WidgetOpenPhoto(cfg_idx) => self.desk_open_photo(cfg_idx),
            MenuAction::WidgetToggleNames(cfg_idx) => self.desk_toggle_names(cfg_idx),
            MenuAction::WidgetOpenDesktop => self.desk_open_desktop_folder(),
            MenuAction::WidgetCities(cfg_idx, slot) => self.show_desk_city_menu(cfg_idx, slot),
            MenuAction::WidgetSetCity(cfg_idx, slot, city) => self.desk_set_city(cfg_idx, slot, city),
            MenuAction::WidgetShelfChooseFolder(cfg_idx) => self.desk_shelf_choose_folder(cfg_idx),
            MenuAction::WidgetShelfUseDesktop(cfg_idx) => self.desk_shelf_use_desktop(cfg_idx),
            MenuAction::WidgetShelfOpenFolder(cfg_idx) => self.desk_shelf_open_folder(cfg_idx),
            MenuAction::WidgetShelfSetView(cfg_idx, list) => self.desk_shelf_set_view(cfg_idx, list),
            MenuAction::WidgetShelfSetSort(cfg_idx, mode) => self.desk_shelf_set_sort(cfg_idx, mode),
            MenuAction::WidgetShelfSetFilter(cfg_idx, tag) => self.desk_shelf_set_filter(cfg_idx, tag),
            MenuAction::WidgetShelfOpenSelected(cfg_idx) => self.desk_shelf_open_selected(cfg_idx),
            MenuAction::WidgetShelfOpenWith(cfg_idx) => self.desk_shelf_open_with(cfg_idx),
            MenuAction::WidgetShelfOpenNotepad(cfg_idx) => self.desk_shelf_open_notepad(cfg_idx),
            MenuAction::WidgetShelfRevealSelected(cfg_idx) => self.desk_shelf_reveal_selected(cfg_idx),
            MenuAction::WidgetShelfCompress(cfg_idx, fmt) => self.desk_shelf_compress(cfg_idx, fmt),
            MenuAction::WidgetShelfCopyNames(cfg_idx) => self.desk_shelf_copy_names(cfg_idx),
            MenuAction::WidgetShelfCreateShortcut(cfg_idx) => self.desk_shelf_create_shortcut(cfg_idx),
            MenuAction::WidgetShelfRename(cfg_idx) => self.desk_shelf_begin_rename(cfg_idx),
            MenuAction::WidgetShelfMoveToDesktop(cfg_idx) => self.desk_shelf_move_to_desktop(cfg_idx),
            MenuAction::WidgetShelfOpenTerminal(cfg_idx) => self.desk_shelf_open_terminal(cfg_idx),
            MenuAction::WidgetShelfSelectAll(cfg_idx) => self.desk_shelf_select_all(cfg_idx),
            MenuAction::WidgetShelfClearSelection(cfg_idx) => self.desk_shelf_clear_selection(cfg_idx),
            MenuAction::WidgetShelfCopySelected(cfg_idx, cut) => self.desk_shelf_copy_selected(cfg_idx, cut),
            MenuAction::WidgetShelfCopyPath(cfg_idx) => self.desk_shelf_copy_path(cfg_idx),
            MenuAction::WidgetShelfPaste(cfg_idx) => self.desk_shelf_paste(cfg_idx),
            MenuAction::WidgetShelfDeleteSelected(cfg_idx) => self.desk_shelf_delete_selected(cfg_idx),
            MenuAction::WidgetShelfPropertiesSelected(cfg_idx) => self.desk_shelf_properties_selected(cfg_idx),
            MenuAction::WidgetShelfRefresh => self.desk_shelf_refresh(),
            MenuAction::WidgetMusic(what) => self.desk_music_action(what),
            MenuAction::WidgetAddMenu => self.show_desk_add_menu(),
            MenuAction::WidgetAdd(kind) => self.desk_add_widget(kind),
            MenuAction::WidgetRemove(cfg_idx) => self.desk_remove_widget(cfg_idx),
            MenuAction::WidgetPin(cfg_idx) => {
                if let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) {
                    self.pin_desktop_widget(idx, 0);
                }
            }
            MenuAction::WidgetUnpin(slot) => {
                if let Some(idx) = self.dock_pins.iter().position(|d| d.slot == slot) {
                    self.unpin_pinned_widget(idx);
                }
            }
            MenuAction::WidgetRemovePinned(slot) => {
                if let Some(idx) = self.dock_pins.iter().position(|d| d.slot == slot) {
                    self.remove_pinned_widget(idx);
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Glass cards: desktop widgets + dock-attached bubbles
    // ------------------------------------------------------------------

    /// Glass specification of an auxiliary glass card (widgets / bubbles)
    /// whose window is `pix_w x pix_h`: one rounded body that fills the
    /// window with a half-pixel inset. Shared by the CPU and GPU glass passes.
    #[allow(clippy::too_many_arguments)]
    fn aux_glass_spec<'a>(
        pix_w: f32,
        pix_h: f32,
        win_pos: (i32, i32),
        scale: f32,
        radius_logical: f32,
        plane: Option<&'a crate::glass::capture::Plane>,
        blurred: Option<&'a [u32]>,
        bw: usize,
        bh: usize,
        bk: f32,
        sharp: bool,
        material: f32,
        cfg: &Settings,
        theme: &'a crate::theme::Theme,
        time: f32,
        surface_alpha: f32,
    ) -> Option<crate::render::glass_fx::GlassSpec<'a>> {
        use crate::render::glass_fx::{GlassSpec, Shape};
        let (w, h) = (pix_w, pix_h);
        if w < 2.0 || h < 2.0 {
            return None;
        }
        Some(GlassSpec {
            win_x: win_pos.0,
            win_y: win_pos.1,
            shape: Shape {
                x: 0.5,
                y: 0.5,
                w: w - 1.0,
                h: h - 1.0,
                r: (radius_logical * scale).min((h - 1.0) * 0.5),
            },
            plane,
            blurred,
            blur_w: bw,
            blur_h: bh,
            blur_k: bk,
            scale,
            dark: theme.dark_mix,
            pal: &theme.pal,
            accent_from: theme.accent.from,
            accent_to: theme.accent.to,
            style: cfg.glass,
            material: material.clamp(0.0, 1.0),
            refraction: cfg.refraction,
            time,
            surface_alpha,
            frost_boost: 0.0,
            // Unified accent rim light for every widget/bubble (brighter so
            // it reads clearly against both dark and light backdrops).
            glow: theme
                .accent
                .solid
                .with_a(if cfg.glass_accent_rim { 0.46 } else { 0.0 }),
            shadow: 0.0,
            hover: 0.0,
            composite: false,
            sharp_backdrop: sharp,
        })
    }

    /// Paints the glass body for an auxiliary glass card (widgets / bubbles)
    /// with the *same* shader settings as the card and dock:
    /// material, refraction, blur and corner radius all come straight from the
    /// user's appearance settings (corner radius follows the dock unless set
    /// separately), so every glass surface in the app matches.
    #[allow(clippy::too_many_arguments)]
    fn paint_aux_glass(
        pix: &mut Pixmap,
        win_pos: (i32, i32),
        scale: f32,
        radius_logical: f32,
        plane: Option<&crate::glass::capture::Plane>,
        blurred: Option<&[u32]>,
        bw: usize,
        bh: usize,
        bk: f32,
        sharp: bool,
        material: f32,
        cfg: &Settings,
        theme: &crate::theme::Theme,
        time: f32,
        surface_alpha: f32,
    ) {
        use crate::render::glass_fx::paint_glass;
        let w = pix.width() as f32;
        let h = pix.height() as f32;
        if w < 2.0 || h < 2.0 {
            return;
        }
        pix.data_mut().fill(0);
        let spec = Self::aux_glass_spec(
            w,
            h,
            win_pos,
            scale,
            radius_logical,
            plane,
            blurred,
            bw,
            bh,
            bk,
            sharp,
            material,
            cfg,
            theme,
            time,
            surface_alpha,
        );
        if let Some(spec) = spec {
            paint_glass(pix, &spec);
        }
    }

    // ------------------------------------------------------------------
    // Dock group snapping: dock + recycle widget
    // ------------------------------------------------------------------

    /// Physical rect (x, y, w, h) of the dock's glass bar.
    fn dock_body_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let d = self.dock.as_ref()?;
        let s = self.scale;
        let n = self.dock_len();
        let pinned_n = self.dock_pinned_len().min(n);
        let icon = self.dock_fit_icon;
        let m = dock::metrics_pinned(n, pinned_n, icon, &self.cfg.dock_widgets);
        let shift = self.dock_shift(icon, d.anims.hide.value);
        let x = d.win.pos.0 as f32 + dock::DOCK_PAD * s;
        let y = d.win.pos.1 as f32 + (dock::body_base_y(icon) + shift) * s;
        Some((x, y, m.body_w * s, m.dock_h * s))
    }

    /// Physical rect of the card's glass body inside its window.
    fn card_glass_rect(&self) -> (f32, f32, f32, f32) {
        if self.card_snapped() {
            return (
                self.card.pos.0 as f32,
                self.card.pos.1 as f32,
                self.card.size.0 as f32,
                self.card.size.1 as f32,
            );
        }
        let u = self.scale * self.zoom();
        let ww = self.card.size.0 as f32;
        let wh = self.card.size.1 as f32;
        let ox = (ww - CARD_W * u) * 0.5;
        let oy = (wh - CARD_H * u) * 0.5;
        (self.card.pos.0 as f32 + ox, self.card.pos.1 as f32 + oy, CARD_W * u, CARD_H * u)
    }

    /// Places the recycle widget on the dock's left or right side according
    /// to `card_snap` (0 = free-floating, nothing to do). While snapped it is
    /// a round bubble (same size as the pinned widget bubbles).
    /// Places the recycle bubble window at `target` (logical layout rect);
    /// returns true when resized or moved.
    fn place_card_window(&mut self, target: Option<(i32, i32, u32, u32)>) -> bool {
        let Some((px, py, pw, ph)) = target else {
            return false;
        };
        let mut changed = false;
        if self.card.size != (pw, ph) {
            if self.card.resize(pw, ph) {
                self.card.pos = (px, py);
                win::resize_window(self.hwnd, px, py, pw as i32, ph as i32, None);
                self.card_ui_need = true;
                changed = true;
            }
        } else if self.card.pos != (px, py) {
            self.card.pos = (px, py);
            win::move_window(self.hwnd, px, py, None);
            changed = true;
        }
        if changed {
            self.update_targets();
            self.force_render = true;
            self.card_ui_need = true;
        }
        changed
    }

    /// Puts the snapped recycle bubble in the slot computed by the shared
    /// dock-bubble layout (above = top row, left/right = outermost side slot).
    fn layout_dock_group(&mut self) -> bool {
        if self.cfg.card_snap == 0 || self.dragging.is_some() {
            return false;
        }
        let target = self.pin_layout_for(None, None, None).and_then(|l| l.card);
        self.place_card_window(target)
    }

    /// Updates the recycle widget's live snap preview while it is dragged.
    /// Every dock side (above, left, right) shows the same single glowing
    /// landing ring; above the dock also reflows the top-row bubbles. No
    /// dock-edge indicator is lit any more.
    fn set_card_snap_preview(&mut self, side: Option<i8>) {
        if self.card_preview == side && (side.is_some() == self.pin_preview) {
            return;
        }
        let changed = self.card_preview != side || self.dock_preview.is_some();
        self.card_preview = side;
        self.dock_preview = None;
        let mut target: Option<(i32, i32, u32, u32)> = None;
        match side {
            Some(s) if s == -1 || s == 1 || s == 2 => {
                // The shared layout computes the landing slot: above docks in
                // the top row, left/right at the outermost end of that side
                // row (never squeezing existing bubbles toward the dock).
                let layout = self.pin_layout_for(None, None, None);
                target = layout.as_ref().and_then(|l| l.card);
                if self.apply_pin_preview(None, None, None, None) {
                    self.update_targets();
                    if let Some(g) = self.gpu.as_ref() {
                        g.request();
                    }
                }
                self.pin_preview = true;
            }
            _ => {
                if self.pin_preview {
                    self.pin_preview = false;
                    self.restore_pin_layout();
                }
            }
        }
        match target {
            Some(rect) => self.show_pin_hint(WidgetKind::Clock, rect),
            None => self.pin_hint_hide(),
        }
        if changed {
            self.force_render = true;
        }
    }

    fn decide_card_snap(&mut self) {
        let now = Instant::now();
        self.pin_hint_hide();
        self.pin_preview = false;
        // Same attach zone / side rules as every other widget: -1 left,
        // +1 right, 0 (above) mapped to the retired card's `2` side.
        let snapped = self
            .dock_arm_zone(win::cursor_pos())
            .map(|s| if s == 0 { 2 } else { s });
        self.card_preview = None;
        self.dock_preview = None;
        self.card_flash = None;
        self.dock_flash = None;
        let was = self.cfg.card_snap;
        if let Some(side) = snapped {
            let old_side = self.cfg.card_snap;
            if side == -1 || side == 1 {
                if old_side != side {
                    // Snapping onto a side places the recycle bubble at the
                    // outer end of that side row; later bubbles dropped there
                    // append outside it.
                    self.cfg.card_side_before = self
                        .cfg
                        .dock_pinned
                        .iter()
                        .filter(|w| w.dock_side.signum() == side)
                        .count() as u16;
                }
            } else {
                self.cfg.card_side_before = 0;
            }
            self.cfg.card_snap = side;
            self.layout_dock_group();
            self.layout_dock_pins();
            self.update_targets();
            // A dock-attached bubble follows the Dock's z-order band.
            let z = if self.dock_layer_topmost() {
                Z_TOPMOST
            } else {
                Z_NOTOPMOST
            };
            win::move_window(self.hwnd, self.card.pos.0, self.card.pos.1, Some(z));
            if !self.cfg.dock_topmost {
                self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
            }
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
            self.cfg_dirty_at = Some(now);
            return;
        }
        // Dropped away from the dock: free-floating card again.
        let s = self.scale;
        self.cfg.card_snap = 0;
        self.cfg.card_side_before = 0;
        if was != 0 {
            let old_cx = self.card.pos.0 + self.card.size.0 as i32 / 2;
            let old_cy = self.card.pos.1 + self.card.size.1 as i32 / 2;
            let (ww, wh) = card::window_size(s, self.cfg.size.zoom());
            if self.card.size != (ww, wh) && self.card.resize(ww, wh) {
                let nx = old_cx - ww as i32 / 2;
                let ny = old_cy - wh as i32 / 2;
                self.card.pos = (nx, ny);
                win::resize_window(self.hwnd, nx, ny, ww as i32, wh as i32, None);
                self.update_targets();
                self.force_render = true;
                self.card_ui_need = true;
            }
            // Free-floating again: restore the recycle card's own topmost
            // preference instead of the Dock's band.
            let z = if self.cfg.topmost {
                Z_TOPMOST
            } else {
                Z_NOTOPMOST
            };
            win::move_window(self.hwnd, self.card.pos.0, self.card.pos.1, Some(z));
        }
        self.layout_dock_pins();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        self.cfg.x = Some(self.card.pos.0 as f32 / s);
        self.cfg.y = Some(self.card.pos.1 as f32 / s);
        self.cfg_dirty_at = Some(now);
    }

    /// Marks the desktop widgets dirty after an appearance or theme change so
    /// they never lag behind the card.
    fn redraw_aux_glass(&mut self) {
        for d in self.desk.iter_mut().chain(self.dock_pins.iter_mut()) {
            d.ui_need = true;
        }
        self.status_dirty = true;
    }

    fn on_button(&mut self, b: Btn) {
        match b {
            Btn::Open => {
                shell::open_bin();
                self.an.chip_scale.kick(0.5);
            }
            Btn::Empty => self.request_empty(),
            Btn::More => {
                let anchor = self.more_menu_anchor();
                let tr = self.tr;
                let items = vec![
                    MenuItem::new(tr.tray_open(), MenuIcon::Open),
                    MenuItem::new(tr.tray_empty(), MenuIcon::Empty).sep(),
                    MenuItem::new(tr.tray_panel(), MenuIcon::Settings),
                    MenuItem::new(tr.tray_exit(), MenuIcon::Exit),
                ];
                let actions = vec![
                    MenuAction::OpenBin,
                    MenuAction::EmptyBin,
                    MenuAction::Settings,
                    MenuAction::Exit,
                ];
                self.show_custom_menu_at(items, actions, anchor, true);
            }
            Btn::Cancel => self.cancel_confirm(),
            Btn::Delete => self.confirm_empty(),
        }
    }

    // ------------------------------------------------------------------
    // App library (launcher) panel
    // ------------------------------------------------------------------

    /// Opens the app library panel (or focuses it when already open).
    fn open_launcher(&mut self) {
        match &self.launcher {
            Some(l) if !l.closing => {
                let (hwnd, edit, shown) = (l.hwnd, l.edit, l.edit_shown);
                unsafe {
                    let _ = SetForegroundWindow(hwnd);
                    if shown {
                        let _ = SetFocus(edit);
                    }
                }
                return;
            }
            Some(_) => self.finalize_launcher(),
            None => {}
        }
        self.destroy_menu();
        let tr = self.tr;
        let mut apps: Vec<LauncherApp> = vec![
            LauncherApp {
                name: tr.dock_recycle().to_string(),
                target: "shell:RecycleBinFolder".into(),
                cat: launcher::classify(tr.dock_recycle(), "shell:RecycleBinFolder"),
            },
            LauncherApp {
                name: tr.dock_this_pc().to_string(),
                target: "shell:MyComputerFolder".into(),
                cat: launcher::classify(tr.dock_this_pc(), "shell:MyComputerFolder"),
            },
            LauncherApp {
                name: tr.dock_settings().to_string(),
                target: "ms-settings:".into(),
                cat: launcher::classify(tr.dock_settings(), "ms-settings:"),
            },
        ];
        let mut seen: Vec<String> = apps.iter().map(|a| a.name.to_lowercase()).collect();
        for (name, path) in start_menu_cached() {
            let low = name.to_lowercase();
            if low.contains("recycleglass")
                || low.contains("glass home")
                || low.contains("glasshome")
                || seen.contains(&low)
            {
                continue;
            }
            seen.push(low);
            let cat = launcher::classify(&name, &path);
            apps.push(LauncherApp { name, target: path, cat });
        }
        // Apply the user's saved application order (unknown/new apps keep the
        // default order and are appended at the end).
        if !self.cfg.launcher_app_order.is_empty() {
            let saved = &self.cfg.launcher_app_order;
            apps.sort_by_key(|a| {
                saved
                    .iter()
                    .position(|t| t.eq_ignore_ascii_case(&a.target))
                    .unwrap_or(usize::MAX)
            });
        }
        let cat_order = launcher::canonical_cat_order(&self.cfg.launcher_cat_order);
        let cat_names = launcher::effective_cat_names(tr, &self.cfg.launcher_cat_names);
        let scale = self.scale;
        let chips = launcher::chip_layout(&mut self.text, scale, &cat_order, &cat_names);
        let w = (launcher::WIN_W * scale).round().max(64.0) as u32;
        let h = (launcher::WIN_H * scale).round().max(64.0) as u32;
        // Centre on the monitor that hosts the dock (or the recycle card).
        let (cx, cy) = match &self.dock {
            Some(d) => (d.win.pos.0 + d.win.size.0 as i32 / 2, d.win.pos.1 + d.win.size.1 as i32 / 2),
            None => (self.card.pos.0 + self.card.size.0 as i32 / 2, self.card.pos.1 + self.card.size.1 as i32 / 2),
        };
        let wa = work_area_near(cx, cy);
        let x = wa.left + ((wa.right - wa.left) - w as i32) / 2;
        let y = wa.top + ((wa.bottom - wa.top) - h as i32) / 2;
        let title = crate::sys::to_wide("Glass Home Apps");
        let ptr: *mut App = self;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                LAUNCHER_CLASS,
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                x,
                y,
                w as i32,
                h as i32,
                None,
                None,
                win::module_instance(),
                Some(ptr.cast()),
            )
        }
        .ok();
        let Some(hwnd) = hwnd else {
            crate::log_info!("launcher: create window failed");
            return;
        };
        let (Some(surface), Some(pix)) = (
            LayeredSurface::new(hwnd, w as usize, h as usize),
            Pixmap::new(w, h),
        ) else {
            crate::log_info!("launcher: surface/pixmap failed");
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        };
        // Native single-line EDIT inside the search pill: gives IME support,
        // caret blinking and text selection for free.
        let dark = self.theme.theme.is_dark();
        let (bg, fg) = if dark {
            (0x002E2A2Au32, 0x00FFF7F3u32)
        } else {
            (0x00FFFFFFu32, 0x002E2017u32)
        };
        let edit = unsafe {
            let empty = crate::sys::to_wide("");
            // Created hidden: the search pill fades in with the card; the EDIT
            // is revealed (and focused) once the entrance animation settles.
            let style = WS_POPUP | WINDOW_STYLE((ES_AUTOHSCROLL | ES_LEFT) as u32);
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                windows::core::w!("EDIT"),
                PCWSTR(empty.as_ptr()),
                style,
                x + ((launcher::MARGIN + launcher::EDIT_X) * scale).round() as i32,
                y + ((launcher::MARGIN + launcher::EDIT_Y) * scale).round() as i32,
                (launcher::EDIT_W * scale).round() as i32,
                (launcher::EDIT_H * scale).round() as i32,
                HWND(hwnd.0),
                None,
                win::module_instance(),
                None,
            )
        }
        .ok();
        let Some(edit) = edit else {
            crate::log_info!("launcher: edit creation failed");
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        };
        crate::log_info!("launcher open at ({},{}) size={}x{} apps={}", x, y, w, h, apps.len());
        if profile_on() {
            let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
            crate::log_info!("launcher entries: {}", names.join(" | "));
        }
        let edit_font = unsafe {
            // Same typeface as the rest of the UI (MiSans when installed).
            let face = crate::sys::to_wide("MiSans");
            CreateFontW(
                -((17.0 * scale).round() as i32),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
                PCWSTR(face.as_ptr()),
            )
        };
        let edit_brush = unsafe { CreateSolidBrush(COLORREF(bg)) };
        EDIT_BG.store(bg, Ordering::Relaxed);
        EDIT_FG.store(fg, Ordering::Relaxed);
        EDIT_CUE_COLOR.store(if dark { 0x00B8B3AE } else { 0x007A746E }, Ordering::Relaxed);
        EDIT_BRUSH.store(edit_brush.0 as isize, Ordering::Relaxed);
        EDIT_OWNER.store(hwnd.0 as isize, Ordering::Relaxed);
        unsafe {
            let old = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as *const () as usize as isize);
            EDIT_OLD_PROC.store(old, Ordering::Relaxed);
            let _ = SendMessageW(edit, WM_SETFONT, WPARAM(edit_font.0 as usize), LPARAM(1));
            let cue: &'static [u16] = Box::leak(crate::sys::to_wide(tr.launcher_cue()).into_boxed_slice());
            EDIT_CUE.store(cue.as_ptr() as isize, Ordering::Relaxed);
        }
        let filtered: Vec<usize> = (0..apps.len()).collect();
        // Extract shell icons on a background thread in list order: blocking
        // the UI thread on SHGetFileInfo/GetIcon while scrolling into new rows
        // was the main source of scroll hitches. Results stream in through a
        // channel and are drained by the tick loop.
        let (icon_tx, icon_rx) =
            std::sync::mpsc::channel::<(String, Option<IconImage>)>();
        let icon_targets: Vec<String> = apps.iter().map(|a| a.target.clone()).collect();
        let _ = std::thread::Builder::new()
            .name("rg-launcher-icons".into())
            .spawn(move || {
                for target in icon_targets {
                    // Shell icons that are blank or just a tiny emblem
                    // upscaled into the 256 px slot look broken at tile size:
                    // treat them as missing so the tile shows the clean letter
                    // fallback instead.
                    let icon = appicon::load_icon(&target)
                        .filter(appicon::icon_is_usable)
                        .map(|pm| IconImage::new_capped(pm, 128));
                    if icon_tx.send((target, icon)).is_err() {
                        break;
                    }
                }
            });
        // Snappy, mostly critically damped open: quick soft pop-in without a
        // long tail, so opening/closing feels immediate and smooth.
        let mut anim = Spring::new(0.0, 320.0, 30.0);
        anim.jump(0.0);
        self.launcher = Some(LauncherState {
            hwnd,
            edit,
            edit_font,
            edit_brush,
            surface,
            pix,
            pos: (x, y),
            size: (w, h),
            apps,
            icons: HashMap::new(),
            icon_rx,
            query: String::new(),
            filtered,
            cat: launcher::AppCategory::All,
            selected: 0,
            scroll: 0.0,
            scroll_vel: 0.0,
            scroll_target: 0.0,
            drag: None,
            hover: None,
            hover_pin: false,
            hover_close: false,
            hover_browse: false,
            hover_cat: None,
            cat_order,
            cat_names,
            chips,
            rename: None,
            drag_cat: None,
            drag_tile: None,
            last_cat_click: None,
            active_once: false,
            anim,
            closing: false,
            edit_shown: false,
            cache: launcher::LauncherCache::default(),
            dirty: false,
            last_present: Instant::now(),
        });
        // First frame at anim = 0 (transparent), then play the entrance.
        self.render_launcher_now();
        if let Some(l) = &mut self.launcher {
            l.anim.to(1.0);
        }
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    /// Starts the exit animation; the window is destroyed by
    /// `step_launcher_anims` once the card has fully faded out.
    fn close_launcher(&mut self) {
        let Some(l) = &mut self.launcher else { return };
        if l.closing {
            return;
        }
        l.closing = true;
        l.drag = None;
        // Fast, near-critically damped exit (~160 ms) instead of the slow open
        // spring's long settling tail — closing must feel immediate.
        l.anim.stiffness = 900.0;
        l.anim.damping = 64.0;
        l.anim.to(0.0);
        // Hide the native EDIT at once so its opaque rectangle never lingers
        // over the fading card.
        if l.edit_shown || !l.edit.is_invalid() {
            unsafe {
                let _ = ShowWindow(l.edit, SW_HIDE);
            }
        }
        l.edit_shown = false;
        l.hover = None;
        l.hover_pin = false;
        l.hover_close = false;
        l.hover_browse = false;
        l.hover_cat = None;
        l.rename = None;
        l.drag_cat = None;
        l.drag_tile = None;
        EDIT_RENAME.store(false, Ordering::Relaxed);
    }

    fn finalize_launcher(&mut self) {
        let Some(l) = self.launcher.take() else { return };
        unsafe {
            let _ = DestroyWindow(l.edit);
            let _ = DestroyWindow(l.hwnd);
            if !l.edit_font.0.is_null() {
                let _ = DeleteObject(l.edit_font);
            }
            if !l.edit_brush.0.is_null() {
                let _ = DeleteObject(l.edit_brush);
            }
        }
        EDIT_RENAME.store(false, Ordering::Relaxed);
        EDIT_OLD_PROC.store(0, Ordering::Relaxed);
        EDIT_BRUSH.store(0, Ordering::Relaxed);
        // `l` (the icon atlas of up to 110 apps) is dropped right here; give
        // its pages back to the OS instead of keeping the peak resident.
        drop(l);
        crate::sys::trim_working_set();
    }

    /// Advances the launcher's entrance/exit spring and kinetic scrolling.
    fn step_launcher_anims(&mut self, dt: f32) {
        enum Act {
            None,
            Render,
            Finalize,
            Raw(bool, HWND),
        }
        let act = {
            let Some(l) = &mut self.launcher else { return };
            l.anim.step(dt);
            // Drain icons finished by the background loader (no blocking).
            let mut got_icons = false;
            while let Ok((target, icon)) = l.icon_rx.try_recv() {
                l.icons.insert(target, icon);
                got_icons = true;
            }
            let mut need = l.anim.active() || got_icons || std::mem::take(&mut l.dirty);
            let max_s = launcher::max_scroll(l.filtered.len());
            if !l.closing && l.drag.is_none() {
                let settled =
                    (l.scroll - l.scroll_target).abs() < 0.15 && l.scroll_vel.abs() < 1.2;
                if !settled {
                    let steps = ((dt / 0.004).ceil() as usize).clamp(1, 8);
                    let h = dt / steps as f32;
                    for _ in 0..steps {
                        let mut acc =
                            170.0 * (l.scroll_target - l.scroll) - 26.0 * l.scroll_vel;
                        if l.scroll < 0.0 {
                            acc += 900.0 * (0.0 - l.scroll) - 46.0 * l.scroll_vel;
                        } else if l.scroll > max_s {
                            acc += 900.0 * (max_s - l.scroll) - 46.0 * l.scroll_vel;
                        }
                        l.scroll_vel += acc * h;
                        l.scroll += l.scroll_vel * h;
                    }
                    l.scroll = l.scroll.clamp(-24.0, max_s + 24.0);
                    l.scroll_target = l.scroll_target.clamp(0.0, max_s);
                    if (l.scroll - l.scroll_target).abs() < 0.15 && l.scroll_vel.abs() < 1.5 {
                        l.scroll = l.scroll_target;
                        l.scroll_vel = 0.0;
                    }
                    need = true;
                }
            }
            // Pace paints at ~60 fps: the 8 ms frame timer advances the springs
            // twice per display frame, but presenting every tick wasted CPU on
            // duplicate frames.
            let due = l.last_present.elapsed() >= Duration::from_millis(12);
            let render = need && due;
            if need && !due {
                l.dirty = true;
            }
            if l.closing && l.anim.value < 0.006 {
                Act::Finalize
            } else {
                let reveal = !l.closing && !l.edit_shown && l.anim.value >= 0.86;
                if reveal {
                    l.edit_shown = true;
                }
                if reveal {
                    Act::Raw(render, l.edit)
                } else if render {
                    Act::Render
                } else {
                    Act::None
                }
            }
        };
        match act {
            Act::Raw(need, edit) => {
                if need {
                    self.render_launcher_now();
                }
                if !edit.is_invalid() {
                    unsafe {
                        // Keep the search EDIT above the card in the topmost
                        // band and hand it keyboard focus.
                        let _ = ShowWindow(edit, SW_SHOWNA);
                        let _ = SetWindowPos(
                            edit,
                            HWND_TOPMOST,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                        let _ = SetFocus(edit);
                    }
                }
            }
            Act::Render => self.render_launcher_now(),
            Act::Finalize => self.finalize_launcher(),
            Act::None => {}
        }
    }

    /// Recomputes the category chip rects after a rename / reorder.
    fn launcher_rebuild_chips(&mut self) {
        let Some(l) = &self.launcher else { return };
        let order = l.cat_order.clone();
        let names = l.cat_names.clone();
        let chips = launcher::chip_layout(&mut self.text, self.scale, &order, &names);
        if let Some(l) = &mut self.launcher {
            l.chips = chips;
        }
    }

    /// Moves category `cat` to `target`'s position and persists the order.
    fn launcher_reorder_cat(&mut self, cat: launcher::AppCategory, target: launcher::AppCategory) {
        let Some(l) = &mut self.launcher else { return };
        let Some(from) = l.cat_order.iter().position(|c| *c == cat) else { return };
        let Some(to) = l.cat_order.iter().position(|c| *c == target) else { return };
        if from == to {
            return;
        }
        let c = l.cat_order.remove(from);
        l.cat_order.insert(to, c);
        let keys: Vec<String> = l.cat_order.iter().map(|c| c.key().to_string()).collect();
        l.dirty = true;
        self.cfg.launcher_cat_order = keys;
        self.cfg_dirty_at = Some(Instant::now());
        self.launcher_rebuild_chips();
    }

    /// Moves the visible tile at `from` onto `to`'s position in the app list,
    /// keeping the full master list in sync and persisting the new order.
    fn launcher_reorder_view(&mut self, from: usize, to: usize) {
        let Some(l) = &mut self.launcher else { return };
        let n = l.filtered.len();
        if from >= n || to >= n || from == to {
            return;
        }
        let Some(&from_app) = l.filtered.get(from) else { return };
        let Some(&to_app) = l.filtered.get(to) else { return };
        if from_app >= l.apps.len() {
            return;
        }
        let moved = l.apps.remove(from_app);
        let moved_target = moved.target.clone();
        let insert = to_app.min(l.apps.len());
        l.apps.insert(insert, moved);
        let q = l.query.trim().to_lowercase();
        let cat = l.cat;
        l.filtered = l
            .apps
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                (cat == launcher::AppCategory::All || a.cat == cat)
                    && (q.is_empty() || a.name.to_lowercase().contains(&q))
            })
            .map(|(i, _)| i)
            .collect();
        if let Some(pos) = l
            .filtered
            .iter()
            .position(|&ai| l.apps[ai].target == moved_target)
        {
            if let Some(LauncherDrag::Tile { view_idx, .. }) = l.drag.as_mut() {
                *view_idx = pos;
            }
            l.drag_tile = Some(pos);
            l.selected = l.selected.min(l.filtered.len().saturating_sub(1));
        }
        l.hover = None;
        l.dirty = true;
        let order: Vec<String> = l.apps.iter().map(|a| a.target.clone()).collect();
        self.cfg.launcher_app_order = order;
        self.cfg_dirty_at = Some(Instant::now());
    }

    /// Shows / refocuses the search EDIT after an inline rename ends, moving
    /// it back from the chip position to the search pill.
    fn launcher_restore_search_edit(&mut self) {
        EDIT_RENAME.store(false, Ordering::Relaxed);
        let (edit, query, pos) = match &self.launcher {
            Some(l) if !l.closing => (l.edit, l.query.clone(), l.pos),
            _ => return,
        };
        let scale = self.scale;
        let x = pos.0 + ((launcher::MARGIN + launcher::EDIT_X) * scale).round() as i32;
        let y = pos.1 + ((launcher::MARGIN + launcher::EDIT_Y) * scale).round() as i32;
        let w = (launcher::EDIT_W * scale).round() as i32;
        let h = (launcher::EDIT_H * scale).round() as i32;
        unsafe {
            let wide = crate::sys::to_wide(&query);
            let _ = SetWindowTextW(edit, PCWSTR(wide.as_ptr()));
            let _ = SetWindowPos(
                edit,
                HWND_TOPMOST,
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = SetFocus(edit);
        }
        if let Some(l) = &mut self.launcher {
            l.edit_shown = true;
        }
    }

    /// Starts the inline rename editor over category chip `cat`. The native
    /// search EDIT is reused (moved over the chip) so Chinese IME input works.
    fn launcher_begin_rename(&mut self, cat: launcher::AppCategory) {
        let scale = self.scale;
        let (edit, current, rx, ry, rw, rh) = {
            let Some(l) = &mut self.launcher else { return };
            if l.closing || l.rename.is_some() || l.anim.value < 0.85 {
                return;
            }
            let Some(r) = launcher::category_rect(&l.chips, cat) else {
                return;
            };
            let current = l
                .cat_names
                .get(cat.index())
                .cloned()
                .unwrap_or_else(|| self.tr.category_name(cat).to_string());
            let w = r.2.max(124.0);
            let x = l.pos.0 + ((launcher::MARGIN + r.0 + 5.0) * scale).round() as i32;
            let y = l.pos.1 + ((launcher::MARGIN + r.1) * scale).round() as i32;
            let ew = ((w - 10.0) * scale).round().max(40.0) as i32;
            let eh = (r.3 * scale).round().max(20.0) as i32;
            l.rename = Some(LauncherRename {
                cat,
                text: current.clone(),
            });
            l.drag = None;
            l.drag_cat = None;
            l.hover = None;
            l.hover_cat = None;
            l.last_cat_click = None;
            l.dirty = true;
            l.edit_shown = true;
            (l.edit, current, x, y, ew, eh)
        };
        EDIT_RENAME.store(true, Ordering::Relaxed);
        unsafe {
            let wide = crate::sys::to_wide(&current);
            let _ = SetWindowTextW(edit, PCWSTR(wide.as_ptr()));
            let _ = SetWindowPos(
                edit,
                HWND_TOPMOST,
                rx,
                ry,
                rw,
                rh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            // EM_SETSEL(0, -1): select the current name so typing replaces it.
            let _ = SendMessageW(edit, 0x00B1, WPARAM(0), LPARAM(-1));
            let _ = SetFocus(edit);
        }
    }

    fn launcher_cancel_rename(&mut self) {
        let Some(l) = &mut self.launcher else { return };
        if l.rename.take().is_none() {
            return;
        }
        l.dirty = true;
        self.launcher_restore_search_edit();
    }

    fn launcher_commit_rename(&mut self) {
        let Some(rename) = self.launcher.as_mut().and_then(|l| l.rename.take()) else {
            return;
        };
        let name: String = rename.text.trim().chars().take(20).collect();
        let default = self.tr.category_name(rename.cat).to_string();
        let idx = rename.cat.index();
        if idx < self.cfg.launcher_cat_names.len() {
            self.cfg.launcher_cat_names[idx] = if name.is_empty() || name == default {
                String::new()
            } else {
                name
            };
        }
        self.cfg_dirty_at = Some(Instant::now());
        let names = launcher::effective_cat_names(self.tr, &self.cfg.launcher_cat_names);
        if let Some(l) = &mut self.launcher {
            l.cat_names = names;
            l.dirty = true;
        }
        self.launcher_rebuild_chips();
        self.launcher_restore_search_edit();
    }

    fn launcher_refilter(&mut self) {
        let Some(l) = &mut self.launcher else { return };
        let q = l.query.trim().to_lowercase();
        let cat = l.cat;
        l.filtered = l
            .apps
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                (cat == launcher::AppCategory::All || a.cat == cat)
                    && (q.is_empty() || a.name.to_lowercase().contains(&q))
            })
            .map(|(i, _)| i)
            .collect();
        l.selected = 0;
        l.scroll = 0.0;
        l.scroll_target = 0.0;
        l.scroll_vel = 0.0;
        l.drag = None;
        l.hover = None;
        self.render_launcher_now();
    }

    /// `EN_CHANGE` from the search box: read its text and filter the grid.
    fn launcher_on_text(&mut self) {
        let Some(l) = &self.launcher else { return };
        let mut buf = [0u16; 128];
        let n = unsafe { GetWindowTextW(l.edit, &mut buf) } as usize;
        let q = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        if self
            .launcher
            .as_ref()
            .is_some_and(|l| l.rename.is_some())
        {
            if let Some(l) = &mut self.launcher {
                if let Some(r) = &mut l.rename {
                    r.text = q.chars().take(20).collect();
                }
                l.dirty = true;
            }
            return;
        }
        if let Some(l) = &mut self.launcher {
            if l.query == q {
                return;
            }
            l.query = q;
        }
        self.launcher_refilter();
    }

    fn launcher_move(&mut self, delta: i32) {
        let Some(l) = &mut self.launcher else { return };
        let n = l.filtered.len();
        if n == 0 {
            return;
        }
        let cur = l.selected as i32;
        let next = (cur + delta).clamp(0, n as i32 - 1) as usize;
        l.selected = next;
        // keep the selected tile inside the visible 3 rows
        let row = (next / launcher::COLS) as f32;
        let step = launcher::ROW_STEP;
        let max_s = launcher::max_scroll(n);
        // Move the scroll *target* so the view glides there smoothly.
        if (row * step) < l.scroll_target {
            l.scroll_target = (row * step).min(max_s);
        } else if (row - (launcher::VISIBLE_ROWS - 1) as f32) * step > l.scroll_target {
            l.scroll_target = ((row - (launcher::VISIBLE_ROWS - 1) as f32) * step).min(max_s);
        }
        l.hover = None;
        self.render_launcher_now();
    }

    /// Adds a wheel / keyboard scroll impulse (pixels, positive = down) to the
    /// kinetic scroller: retargets the damped spring and kicks its velocity so
    /// a quick run of notches glides on with inertia.
    fn launcher_scroll_px(&mut self, delta_px: f32) {
        let Some(l) = &mut self.launcher else { return };
        let max_s = launcher::max_scroll(l.filtered.len());
        l.scroll_target = (l.scroll_target + delta_px).clamp(0.0, max_s);
        l.scroll_vel = (l.scroll_vel + delta_px * 2.6).clamp(-4500.0, 4500.0);
        l.hover = None;
    }

    fn launcher_launch(&mut self, idx: usize) {
        let target = self
            .launcher
            .as_ref()
            .and_then(|l| l.filtered.get(idx).and_then(|&i| l.apps.get(i)))
            .map(|a| a.target.clone());
        let Some(target) = target else { return };
        crate::log_info!("launcher launch idx={idx} target={target}");
        self.close_launcher();
        if target == "shell:RecycleBinFolder" {
            shell::open_bin();
        } else if let Some(rest) = target.strip_prefix("shell:") {
            shell::shell_open("explorer.exe", Some(rest));
        } else {
            shell::shell_open(&target, None);
        }
    }

    fn launcher_toggle_pin(&mut self, idx: usize) {
        let app = self
            .launcher
            .as_ref()
            .and_then(|l| l.filtered.get(idx).and_then(|&i| l.apps.get(i)))
            .map(|a| (a.name.clone(), a.target.clone()));
        let Some((name, target)) = app else { return };
        if let Some(pos) = self
            .cfg
            .dock_items
            .iter()
            .position(|it| it.target.eq_ignore_ascii_case(&target))
        {
            self.remove_dock_item(pos);
        } else if !self.add_dock_target(target.clone(), Some(name)) {
            // dock is full
            self.show_toast(self.tr.dock_full(), ToastKind::Warn, 2.0);
        }
        self.render_launcher_now();
    }

    fn render_launcher_now(&mut self) {
        if self.launcher.is_none() {
            return;
        }
        let scale = self.scale;
        let tr = self.tr;
        let theme = self.theme.theme.clone();
        let Some(l) = &mut self.launcher else { return };
        let entries: Vec<EntryRef> = l
            .filtered
            .iter()
            .filter_map(|&ai| l.apps.get(ai))
            .map(|a| EntryRef {
                name: &a.name,
                target: &a.target,
                pinned: self
                    .cfg
                    .dock_items
                    .iter()
                    .any(|it| it.target.eq_ignore_ascii_case(&a.target)),
            })
            .collect();
        let rename = l.rename.as_ref().map(|r| (r.cat, r.text.as_str()));
        let view = LauncherView {
            scale,
            tr,
            entries: &entries,
            icons: &l.icons,
            hover: l.hover,
            hover_pin: l.hover_pin,
            hover_close: l.hover_close,
            hover_browse: l.hover_browse,
            selected: l.selected,
            scroll: l.scroll,
            cat: l.cat,
            chips: &l.chips,
            cat_names: &l.cat_names,
            hover_cat: l.hover_cat,
            drag_cat: l.drag_cat,
            drag_tile: l.drag_tile,
            rename,
            anim: l.anim.value,
        };
        let t0 = Instant::now();
        launcher::paint(&mut l.pix, &view, &theme, &mut self.text, &mut l.cache);
        let d_paint = t0.elapsed().as_secs_f64() * 1e3;
        l.dirty = false;
        l.last_present = Instant::now();
        let t1 = Instant::now();
        let _ = l.surface.present(&l.pix, l.pos.0, l.pos.1, false);
        let d_present = t1.elapsed().as_secs_f64() * 1e3;
        if profile_on() {
            LAUNCHER_FRAMES.fetch_add(1, Ordering::Relaxed);
            LAUNCHER_PAINT_US.fetch_add((d_paint * 1000.0) as u64, Ordering::Relaxed);
            LAUNCHER_PRESENT_US.fetch_add((d_present * 1000.0) as u64, Ordering::Relaxed);
            let n = LAUNCHER_FRAMES.load(Ordering::Relaxed);
            if n >= 60 {
                LAUNCHER_FRAMES.store(0, Ordering::Relaxed);
                let p = LAUNCHER_PAINT_US.swap(0, Ordering::Relaxed) as f64 / n as f64 / 1000.0;
                let q = LAUNCHER_PRESENT_US.swap(0, Ordering::Relaxed) as f64 / n as f64 / 1000.0;
                crate::log_info!("launcher frame/60: paint={:.2}ms present={:.2}ms", p, q);
            }
        }
    }

    fn on_launcher_mouse(&mut self, msg: u32, lp: LPARAM, wp: WPARAM) {
        let (hwnd, w, h, closing) = match &self.launcher {
            Some(l) => (l.hwnd, l.size.0 as i32, l.size.1 as i32, l.closing),
            None => return,
        };
        if closing {
            return;
        }
        let scale = self.scale;
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        // Panel-local logical coordinates (window has a transparent margin).
        let (lx, ly) = (
            x as f32 / scale - launcher::MARGIN,
            y as f32 / scale - launcher::MARGIN,
        );
        match msg {
            WM_MOUSEMOVE => {
                let (active_drag, open) = match &self.launcher {
                    Some(l) => (l.drag.is_some(), l.anim.value >= 0.85),
                    None => return,
                };
                if active_drag {
                    let mut changed = false;
                    let now = Instant::now();
                    let mut tile_reorder: Option<(usize, usize)> = None;
                    let mut cat_target: Option<launcher::AppCategory> = None;
                    let mut to_content: Option<(f32, f32)> = None;
                    {
                        let Some(l) = &mut self.launcher else { return };
                        let max_s = launcher::max_scroll(l.filtered.len());
                        match l.drag.as_mut() {
                            Some(LauncherDrag::Content {
                                start_y,
                                start_scroll,
                                last_y,
                                last_t,
                                active,
                            }) => {
                                if !*active && (ly - *start_y).abs() > 4.5 {
                                    *active = true;
                                }
                                if *active {
                                    let dt = (now - *last_t).as_secs_f32().clamp(0.002, 0.08);
                                    let dy = ly - *last_y;
                                    // dragging the content down moves it toward the top (scroll decreases)
                                    let inst = (-dy / dt).clamp(-4200.0, 4200.0);
                                    l.scroll_vel = l.scroll_vel * 0.55 + inst * 0.45;
                                    l.scroll = (*start_scroll + (*start_y - ly)).clamp(-24.0, max_s + 24.0);
                                    l.scroll_target = l.scroll.clamp(0.0, max_s);
                                    *last_y = ly;
                                    *last_t = now;
                                    changed = true;
                                }
                            }
                            Some(LauncherDrag::Thumb { grab_dy }) => {
                                let s = launcher::scroll_for_thumb(l.filtered.len(), *grab_dy, ly);
                                l.scroll = s;
                                l.scroll_target = s;
                                l.scroll_vel = 0.0;
                                changed = true;
                            }
                            Some(LauncherDrag::Cat { cat, start_x, active }) => {
                                if !*active && (lx - *start_x).abs() > 6.0 {
                                    *active = true;
                                }
                                if *active {
                                    l.drag_cat = Some(*cat);
                                    l.hover = None;
                                    l.hover_cat = None;
                                    if let Some((tc, _)) = l.chips.iter().min_by(|a, b| {
                                        let ca = a.1 .0 + a.1 .2 * 0.5;
                                        let cb = b.1 .0 + b.1 .2 * 0.5;
                                        (lx - ca)
                                            .abs()
                                            .partial_cmp(&(lx - cb).abs())
                                            .unwrap_or(std::cmp::Ordering::Equal)
                                    }) {
                                        if *tc != *cat {
                                            cat_target = Some(*tc);
                                        }
                                    }
                                    changed = true;
                                }
                            }
                            Some(LauncherDrag::Tile {
                                app_target,
                                view_idx,
                                start_x,
                                start_y,
                                start_scroll,
                                last_y: _last_y,
                                last_t: _last_t,
                                active,
                            }) => {
                                if !*active {
                                    let dx = (lx - *start_x).abs();
                                    let dy = (ly - *start_y).abs();
                                    if dx > 6.0 && dx >= dy {
                                        *active = true;
                                    } else if dy > 4.5 && dy > dx {
                                        // Mostly vertical: behave like the old
                                        // drag-to-scroll gesture.
                                        to_content = Some((*start_y, *start_scroll));
                                        l.drag_tile = None;
                                        changed = true;
                                    }
                                }
                                if *active {
                                    if let Some(ti) = launcher::tile_at(
                                        lx,
                                        ly,
                                        l.filtered.len(),
                                        l.scroll,
                                    ) {
                                        if let Some(cur) = l.filtered.iter().position(|&ai| {
                                            l.apps
                                                .get(ai)
                                                .is_some_and(|a| a.target == *app_target)
                                        }) {
                                            if ti != cur {
                                                tile_reorder = Some((cur, ti));
                                            }
                                            l.drag_tile = Some(cur);
                                        }
                                    }
                                    let _ = view_idx;
                                    l.hover = None;
                                    changed = true;
                                }
                            }
                            None => {}
                        }
                    }
                    if let Some((sy, ss)) = to_content {
                        if let Some(l) = &mut self.launcher {
                            let max_s = launcher::max_scroll(l.filtered.len());
                            l.drag = Some(LauncherDrag::Content {
                                start_y: sy,
                                start_scroll: ss,
                                last_y: ly,
                                last_t: now,
                                active: true,
                            });
                            l.scroll = (ss + (sy - ly)).clamp(-24.0, max_s + 24.0);
                            l.scroll_target = l.scroll.clamp(0.0, max_s);
                            l.scroll_vel = 0.0;
                        }
                        changed = true;
                    }
                    if let Some((from, to)) = tile_reorder {
                        self.launcher_reorder_view(from, to);
                        changed = true;
                    }
                    if let Some(tc) = cat_target {
                        if let Some(LauncherDrag::Cat { cat, .. }) =
                            self.launcher.as_ref().and_then(|l| l.drag.as_ref())
                        {
                            let cat = *cat;
                            self.launcher_reorder_cat(cat, tc);
                            changed = true;
                        }
                    }
                    if changed {
                        if let Some(l) = &mut self.launcher {
                            l.hover = None;
                            l.dirty = true;
                        }
                    }
                    return;
                }
                if !open {
                    return;
                }
                if self.launcher.as_ref().is_some_and(|l| l.rename.is_some()) {
                    return;
                }
                let Some(l) = &self.launcher else { return };
                let n = l.filtered.len();
                let scroll = l.scroll;
                let inside = (0.0..=launcher::LAUNCHER_W).contains(&lx)
                    && (0.0..=launcher::LAUNCHER_H).contains(&ly);
                let tile = if inside { launcher::tile_at(lx, ly, n, scroll) } else { None };
                let pin = tile.is_some() && launcher::pin_at(lx, ly, n, scroll).is_some();
                let cat = if inside { launcher::category_at(&l.chips, lx, ly) } else { None };
                let cr = launcher::close_rect();
                let close = lx >= cr.0 && lx <= cr.0 + cr.2 && ly >= cr.1 && ly <= cr.1 + cr.3;
                let br = launcher::browse_rect();
                let browse = lx >= br.0 && lx <= br.0 + br.2 && ly >= br.1 && ly <= br.1 + br.3;
                let changed = l.hover != tile
                    || l.hover_pin != pin
                    || l.hover_close != close
                    || l.hover_browse != browse
                    || l.hover_cat != cat;
                if changed {
                    if let Some(l) = &mut self.launcher {
                        l.hover = tile;
                        l.hover_pin = pin;
                        l.hover_close = close;
                        l.hover_browse = browse;
                        l.hover_cat = cat;
                        l.dirty = true;
                    }
                }
            }
            WM_LBUTTONDOWN => {
                if !(0..w).contains(&x) || !(0..h).contains(&y) {
                    self.close_launcher();
                    return;
                }
                let (anim, outside, n, scroll) = match &self.launcher {
                    Some(l) => (
                        l.anim.value,
                        lx < 0.0
                            || lx > launcher::LAUNCHER_W
                            || ly < 0.0
                            || ly > launcher::LAUNCHER_H,
                        l.filtered.len(),
                        l.scroll,
                    ),
                    None => return,
                };
                if anim < 0.85 {
                    return;
                }
                if outside {
                    self.close_launcher();
                    return;
                }
                // An inline rename commits when clicking anywhere else.
                if self.launcher.as_ref().is_some_and(|l| l.rename.is_some()) {
                    self.launcher_commit_rename();
                    return;
                }
                let cr = launcher::close_rect();
                if lx >= cr.0 && lx <= cr.0 + cr.2 && ly >= cr.1 && ly <= cr.1 + cr.3 {
                    self.close_launcher();
                    return;
                }
                let br = launcher::browse_rect();
                if lx >= br.0 && lx <= br.0 + br.2 && ly >= br.1 && ly <= br.1 + br.3 {
                    self.close_launcher();
                    self.add_dock_apps();
                    return;
                }
                let cat_hit = self
                    .launcher
                    .as_ref()
                    .and_then(|l| launcher::category_at(&l.chips, lx, ly));
                if let Some(cat) = cat_hit {
                    let dbl = self.launcher.as_ref().is_some_and(|l| {
                        matches!(l.last_cat_click, Some((c, t)) if c == cat && t.elapsed() < Duration::from_millis(400))
                    });
                    if dbl {
                        self.launcher_begin_rename(cat);
                        return;
                    }
                    if let Some(l) = &mut self.launcher {
                        l.last_cat_click = Some((cat, Instant::now()));
                        l.drag = Some(LauncherDrag::Cat {
                            cat,
                            start_x: lx,
                            active: false,
                        });
                        l.hover = None;
                    }
                    unsafe {
                        SetCapture(hwnd);
                    }
                    return;
                }
                if launcher::scrollbar_hit(lx, ly, n) {
                    let grab_dy = launcher::scrollbar_grab(n, scroll, ly);
                    let s = launcher::scroll_for_thumb(n, grab_dy, ly);
                    if let Some(l) = &mut self.launcher {
                        l.drag = Some(LauncherDrag::Thumb { grab_dy });
                        l.scroll = s;
                        l.scroll_target = s;
                        l.scroll_vel = 0.0;
                        l.hover = None;
                        l.dirty = true;
                    }
                    unsafe {
                        SetCapture(hwnd);
                    }
                    return;
                }
                let tile_info = self.launcher.as_ref().and_then(|l| {
                    let vi = launcher::tile_at(lx, ly, l.filtered.len(), l.scroll)?;
                    let ai = *l.filtered.get(vi)?;
                    let a = l.apps.get(ai)?;
                    Some((vi, a.target.clone()))
                });
                if let Some((view_idx, app_target)) = tile_info {
                    if let Some(l) = &mut self.launcher {
                        l.drag = Some(LauncherDrag::Tile {
                            app_target,
                            view_idx,
                            start_x: lx,
                            start_y: ly,
                            start_scroll: l.scroll,
                            last_y: ly,
                            last_t: Instant::now(),
                            active: false,
                        });
                        l.drag_tile = None;
                        l.scroll_vel = 0.0;
                        l.scroll_target = l.scroll.clamp(0.0, launcher::max_scroll(n));
                    }
                    unsafe {
                        SetCapture(hwnd);
                    }
                    return;
                }
                if (launcher::GRID_Y..=launcher::GRID_Y + launcher::GRID_H).contains(&ly) {
                    if let Some(l) = &mut self.launcher {
                        l.drag = Some(LauncherDrag::Content {
                            start_y: ly,
                            start_scroll: l.scroll,
                            last_y: ly,
                            last_t: Instant::now(),
                            active: false,
                        });
                        l.scroll_vel = 0.0;
                        l.scroll_target = l.scroll.clamp(0.0, launcher::max_scroll(n));
                    }
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
            }
            WM_RBUTTONUP => {
                let cat_hit = self
                    .launcher
                    .as_ref()
                    .and_then(|l| launcher::category_at(&l.chips, lx, ly));
                if let Some(cat) = cat_hit {
                    self.launcher_begin_rename(cat);
                    return;
                }
                let tile = self.launcher.as_ref().and_then(|l| {
                    let vi = launcher::tile_at(lx, ly, l.filtered.len(), l.scroll)?;
                    let ai = *l.filtered.get(vi)?;
                    let app = l.apps.get(ai)?;
                    Some((vi, app.name.clone(), app.target.clone()))
                });
                let Some((view_idx, _name, target)) = tile else { return };
                let pinned = self
                    .cfg
                    .dock_items
                    .iter()
                    .any(|it| it.target.eq_ignore_ascii_case(&target));
                let en = !self.tr.zh;
                let path_exists = std::path::Path::new(&target).exists();
                let mut items = Vec::new();
                let mut actions = Vec::new();
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(
                        if en {
                            "Open".to_string()
                        } else {
                            "打开".to_string()
                        },
                        MenuIcon::Open,
                    )
                    .sep(),
                    MenuAction::LauncherOpen,
                );
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(
                        if pinned {
                            if en { "Remove from Dock" } else { "从 Dock 移除" }
                        } else if en {
                            "Pin to Dock"
                        } else {
                            "固定到 Dock"
                        },
                        if pinned { MenuIcon::Remove } else { MenuIcon::Pin },
                    ),
                    MenuAction::LauncherTogglePin,
                );
                if path_exists {
                    menu_push(
                        &mut items,
                        &mut actions,
                        MenuItem::new(
                            if en { "Open file location" } else { "打开文件位置" },
                            MenuIcon::Reveal,
                        ),
                        MenuAction::LauncherReveal,
                    );
                    menu_push(
                        &mut items,
                        &mut actions,
                        MenuItem::new(
                            if en {
                                "Run as administrator"
                            } else {
                                "以管理员身份运行"
                            },
                            MenuIcon::Admin,
                        ),
                        MenuAction::LauncherRunAdmin,
                    );
                }
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(
                        if en { "Copy path" } else { "复制路径" },
                        MenuIcon::CopyPath,
                    ),
                    MenuAction::LauncherCopyPath,
                );
                self.launcher_menu_idx = Some(view_idx);
                if let Some(l) = &mut self.launcher {
                    l.selected = view_idx;
                    l.hover = Some(view_idx);
                    l.dirty = true;
                }
                self.render_launcher_now();
                let anchor = win::cursor_pos();
                self.show_custom_menu_at(items, actions, anchor, false);
            }
            WM_LBUTTONUP => {
                let drag = self.launcher.as_mut().and_then(|l| l.drag.take());
                unsafe {
                    let _ = ReleaseCapture();
                }
                match drag {
                    Some(LauncherDrag::Content { active: true, .. }) => {
                        // release with velocity → fling: keep the kinetic
                        // energy and let the damped spring glide to a stop.
                        if let Some(l) = &mut self.launcher {
                            let max_s = launcher::max_scroll(l.filtered.len());
                            let v = l.scroll_vel.clamp(-3600.0, 3600.0);
                            l.scroll_vel = v;
                            l.scroll_target = (l.scroll + v * 0.12).clamp(0.0, max_s);
                        }
                    }
                    Some(LauncherDrag::Content { active: false, .. }) => {
                        // plain click on a tile (or its pin badge)
                        let (n, scroll) = match &self.launcher {
                            Some(l) => (l.filtered.len(), l.scroll),
                            None => return,
                        };
                        if let Some(i) = launcher::pin_at(lx, ly, n, scroll) {
                            self.launcher_toggle_pin(i);
                        } else if let Some(i) = launcher::tile_at(lx, ly, n, scroll) {
                            if let Some(l) = &mut self.launcher {
                                l.selected = i;
                            }
                            self.launcher_launch(i);
                        }
                    }
                    Some(LauncherDrag::Cat { cat, active, .. }) => {
                        if active {
                            if let Some(l) = &mut self.launcher {
                                l.drag_cat = None;
                                l.dirty = true;
                            }
                        } else {
                            let changed = self
                                .launcher
                                .as_ref()
                                .is_some_and(|l| l.cat != cat);
                            if let Some(l) = &mut self.launcher {
                                l.drag_cat = None;
                                l.hover_cat = Some(cat);
                            }
                            if changed {
                                if let Some(l) = &mut self.launcher {
                                    l.cat = cat;
                                }
                                self.launcher_refilter();
                            }
                        }
                    }
                    Some(LauncherDrag::Tile { active, .. }) => {
                        if active {
                            if let Some(l) = &mut self.launcher {
                                l.drag_tile = None;
                                l.dirty = true;
                            }
                        } else {
                            let (n, scroll) = match &self.launcher {
                                Some(l) => (l.filtered.len(), l.scroll),
                                None => return,
                            };
                            if let Some(i) = launcher::pin_at(lx, ly, n, scroll) {
                                self.launcher_toggle_pin(i);
                            } else if let Some(i) = launcher::tile_at(lx, ly, n, scroll) {
                                if let Some(l) = &mut self.launcher {
                                    l.selected = i;
                                }
                                self.launcher_launch(i);
                            }
                        }
                    }
                    _ => {}
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                if delta != 0 {
                    let px = -(delta as f32 / 120.0) * launcher::ROW_STEP * 1.15;
                    self.launcher_scroll_px(px);
                }
            }
            WM_CAPTURECHANGED => {
                if let Some(l) = &mut self.launcher {
                    l.drag = None;
                    l.drag_cat = None;
                    l.drag_tile = None;
                }
            }
            _ => {}
        }
    }

    fn on_launcher_cmd(&mut self, cmd: i32) {
        // While renaming a category the search EDIT forwards keys here:
        // Esc cancels, Enter commits, everything else is ignored.
        if self
            .launcher
            .as_ref()
            .is_some_and(|l| l.rename.is_some())
        {
            if cmd == 1 {
                self.launcher_cancel_rename();
            } else if cmd == 2 {
                self.launcher_commit_rename();
            }
            return;
        }
        if (2000..2200).contains(&cmd) {
            let notches = (cmd - 2100) as f32;
            if notches != 0.0 {
                self.launcher_scroll_px(-notches * launcher::ROW_STEP * 1.15);
            }
            return;
        }
        match cmd {
            1 => self.close_launcher(),
            2 => {
                let sel = self.launcher.as_ref().map(|l| l.selected).unwrap_or(0);
                self.launcher_launch(sel);
            }
            _ => {
                if cmd >= 1000 {
                    let delta = cmd - 1000 - 50; // 1000..1100 → -50..+50
                    self.launcher_move(delta);
                } else if cmd == 4 || cmd == 5 {
                    let page = launcher::VISIBLE_ROWS as f32 * launcher::ROW_STEP * 0.92;
                    self.launcher_scroll_px(if cmd == 4 { -page } else { page });
                }
            }
        }
    }

    // ---- dragging ------------------------------------------------------------

    fn begin_drag(&mut self, cursor: (i32, i32)) {
        self.dragging = Some(DragState {
            start_cursor: cursor,
            start_win: self.card.pos,
            last_cursor: cursor,
            last_time: Instant::now(),
        });
        self.an.chip_lift.kick(-28.0);
        self.an.tilt.kick(-60.0);
        self.worker.update(|st| st.paused = true);
        if let Some(g) = self.gpu.as_ref() {
            g.set_desk_paused(true);
        }
        self.grab_pending = [None, None];
        self.presented = [false, false];
        unsafe {
            // A press on a bin-bubble action is already captured; calling
            // SetCapture again on the same window would drop that capture.
            if GetCapture() != self.hwnd {
                SetCapture(self.hwnd);
            }
        }
        self.force_render = true;
    }

    fn drag_move(&mut self, cursor: (i32, i32)) {
        let (new_x, new_y, vx, vy) = {
            let Some(d) = &mut self.dragging else { return };
            let now = Instant::now();
            let dt = (now - d.last_time).as_secs_f32().max(0.004);
            let dx = cursor.0 - d.last_cursor.0;
            let dy = cursor.1 - d.last_cursor.1;
            d.last_time = now;
            d.last_cursor = cursor;
            (
                d.start_win.0 + (cursor.0 - d.start_cursor.0),
                d.start_win.1 + (cursor.1 - d.start_cursor.1),
                dx as f32 / dt,
                dy as f32 / dt,
            )
        };
        // Same attach zone and side rules as every other widget: the card
        // follows the pointer freely while the landing ring / reflow preview
        // shows where it will snap. `0` (above) maps to card side `2`.
        let arm = self
            .dock_arm_zone(cursor)
            .map(|s| if s == 0 { 2 } else { s });
        if (new_x, new_y) != self.card.pos {
            self.set_card_pos(new_x, new_y);
        }
        self.set_card_snap_preview(arm);
        self.an.lag_x.to((-vx * 0.012).clamp(-6.0, 6.0));
        self.an.lag_y.to((-vy * 0.010).clamp(-4.5, 4.5));
        self.an.chip_px.to((-vx * 0.004).clamp(-1.0, 1.0));
        self.an.chip_py.to((-vy * 0.004).clamp(-1.0, 1.0));
        // High-polling mice send far more move messages than frames: the
        // window follows every message immediately, the glass frame is paced.
        let now = Instant::now();
        if now.duration_since(self.drag_render_at) >= Duration::from_millis(7) {
            self.drag_render_at = now;
            self.drag_frame();
        }
    }

    /// One dragging frame: synchronous, frame-exact capture under the card.
    fn drag_frame(&mut self) {
        if self.gpu_full() {
            self.gpu_drag_frame();
            return;
        }
        // The window has already moved; the grab's own wait for the next
        // composition picks up the window at its new position, so refreshing
        // the layer snapshot (new position + last uploaded surface) before
        // grabbing lets us subtract exactly what is on screen. No explicit
        // DwmFlush: the BitBlt in `sync_capture_now` already syncs to the
        // compositor, which keeps dragging at a full 60 fps.
        self.rebuild_layers_snapshot();
        self.sync_capture_now(TARGET_CARD);
        self.render_card_now();
    }

    /// Grabs `target` synchronously on the UI thread (drag frames and widgets
    /// that only capture on demand).
    fn sync_capture_now(&mut self, target: usize) {
        let (pos, size) = match target {
            TARGET_CARD => (self.card.pos, self.card.size),
            _ => match &self.dock {
                Some(d) => (d.win.pos, d.win.size),
                None => return,
            },
        };
        let rect = self.plane_rect(pos.0, pos.1, size.0, size.1);
        let Some(cap) = self.sync_cap.as_mut() else {
            return;
        };
        let mut px = Vec::new();
        if !cap.grab(rect.0, rect.1, rect.2 as usize, rect.3 as usize, &mut px) {
            return;
        }
        self.sync_gen = self.sync_gen.wrapping_add(1);
        let mut plane = Plane {
            w: rect.2 as usize,
            h: rect.3 as usize,
            x: rect.0,
            y: rect.1,
            px,
            gen: self.sync_gen,
        };
        remove_self(&mut plane, &self.layers_ui, target, &mut self.unblend_scratch);
        if let Ok(mut slots) = self.worker.slots.lock() {
            slots.planes[target] = Some(Arc::new(plane));
        }
    }

    fn end_drag(&mut self) {
        let Some(_d) = self.dragging.take() else {
            return;
        };
        unsafe {
            let _ = ReleaseCapture();
        }
        self.grab_pending = [None, None];
        self.presented = [false, false];
        self.worker.update(|st| st.paused = false);
        self.worker.request_now();
        if let Some(g) = self.gpu.as_ref() {
            g.set_desk_paused(false);
            g.request();
        }
        self.an.lag_x.to(0.0);
        self.an.lag_y.to(0.0);
        self.an.chip_px.to(0.0);
        self.an.chip_py.to(0.0);
        self.an.chip_lift.kick(24.0);
        self.decide_card_snap();
        self.mark_dirty();
        self.update_targets();
    }

    // ------------------------------------------------------------------
    // Bin actions
    // ------------------------------------------------------------------

    fn request_empty(&mut self) {
        if matches!(self.phase, CardPhase::Busy { .. } | CardPhase::Confirm) {
            return;
        }
        if self.count == 0 {
            self.show_toast(self.tr.toast_already_empty(), ToastKind::Warn, 2.0);
            self.an.shake.kick(260.0);
            self.an.chip_scale.kick(2.0);
            return;
        }
        self.phase = CardPhase::Confirm;
        self.an.tilt.kick(-90.0);
        self.an.chip_scale.kick(-0.9);
        self.force_render = true;
    }

    fn cancel_confirm(&mut self) {
        if matches!(self.phase, CardPhase::Confirm) {
            self.phase = CardPhase::Idle;
            self.pressed = None;
            self.an.tilt.kick(40.0);
            self.force_render = true;
        }
    }

    fn confirm_empty(&mut self) {
        if !matches!(self.phase, CardPhase::Confirm) {
            return;
        }
        self.phase = CardPhase::Busy { removed: 0 };
        self.empty_total = self.count;
        self.pressed = None;
        self.poll_fast.store(true, Ordering::Relaxed);
        self.an.chip_scale.kick(-1.2);
        let tx = self.events_tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let ok = shell::empty_blocking();
            let _ = tx.send(Event::EmptyDone(ok));
            win::post(HWND(hwnd_raw as *mut std::ffi::c_void), WM_APP_EVENT, 0, 0);
        });
        self.force_render = true;
    }

    fn on_empty_done(&mut self, ok: bool) {
        self.poll_fast.store(false, Ordering::Relaxed);
        let was_busy = matches!(self.phase, CardPhase::Busy { .. });
        self.phase = CardPhase::Idle;
        if !was_busy {
            return;
        }
        if ok {
            self.show_toast(self.tr.toast_emptied(), ToastKind::Ok, 2.4);
            let reminder = if self.tr.zh {
                "已清空回收站".to_string()
            } else {
                "Recycle Bin emptied".to_string()
            };
            self.push_task_reminder(reminder);
            self.celebrate();
            let _ = self.events_tx.send(Event::Bin { count: 0, size: 0 });
            win::post(self.hwnd, WM_APP_EVENT, 0, 0);
        } else {
            self.show_toast(self.tr.toast_failed(), ToastKind::Warn, 2.4);
            self.an.shake.kick(240.0);
        }
        self.force_render = true;
    }

    fn celebrate(&mut self) {
        self.an.ripple_t = 0.0;
        self.an.ripple_active = true;
        self.an.tilt.kick(-260.0);
        self.an.chip_scale.kick(1.4);
        self.an.card_scale.kick(0.5);
    }

    fn show_toast(&mut self, text: impl Into<String>, kind: ToastKind, dur: f32) {
        self.toast = Some(ToastState {
            text: text.into(),
            kind,
            age: 0.0,
            dur,
            vis: Spring::snappy(0.0),
        });
        self.force_render = true;
    }

    fn on_bin_event(&mut self, count: u64, size: u64) {
        let first = !self.bin_known;
        let prev_count = self.count;
        self.bin_known = true;
        if matches!(self.phase, CardPhase::Busy { .. }) && count <= self.empty_total {
            self.phase = CardPhase::Busy {
                removed: self.empty_total - count,
            };
        }
        self.count = count;
        self.size_bytes = size;
        if !first && count != prev_count {
            self.prev_line = Some(self.tr.items_line(prev_count, &format_size(self.last_size)));
            self.an.roll_t = 0.0;
            self.an.roll_active = true;
        }
        self.last_size = size;
        if let Some((n, _)) = self.pending_recycle.take() {
            if count != prev_count || first {
                self.show_toast(self.tr.toast_recycled(n), ToastKind::Ok, 2.3);
                let reminder = if self.tr.zh {
                    format!("已移入回收站 {n} 项")
                } else {
                    format!("Recycled {n} item(s)")
                };
                self.push_task_reminder(reminder);
                self.celebrate();
            }
        }
        let tip = self.tray_tip();
        if let Some(t) = &self.tray {
            t.set_tip(&tip);
        }
        if let Some(c) = &mut self.console {
            c.ui_need = true;
        }
        self.force_render = true;
    }

    // ------------------------------------------------------------------
    // Drag & drop
    // ------------------------------------------------------------------

    fn on_dnd_update(&mut self) {
        let (hovering, dropped) = {
            let Ok(mut s) = self.drop_shared.lock() else {
                return;
            };
            let dropped = s.dropped.take();
            (s.hovering.clone(), dropped)
        };
        let prev_drop = match &self.phase {
            CardPhase::Drop { count, size_text } => Some((*count, size_text.clone())),
            _ => None,
        };
        if dropped.is_none() && hovering.is_empty() && prev_drop.is_none() {
            return;
        }
        let mut dropped_happened = false;
        if let Some(paths) = dropped {
            if !paths.is_empty() {
                dropped_happened = true;
                let n = paths.len();
                self.pending_recycle = Some((n, Instant::now()));
                self.poll_fast.store(true, Ordering::Relaxed);
                self.an.tilt.kick(-220.0);
                self.an.chip_scale.kick(1.0);
                let tx = self.events_tx.clone();
                let hwnd_raw = self.hwnd.0 as isize;
                std::thread::spawn(move || {
                    let ok = shell::recycle_blocking(&paths);
                    let _ = tx.send(Event::RecycleDone { ok });
                    win::post(HWND(hwnd_raw as *mut std::ffi::c_void), WM_APP_EVENT, 0, 0);
                });
            }
        }
        let mut changed = dropped_happened;
        if !matches!(self.phase, CardPhase::Busy { .. } | CardPhase::Confirm) {
            if !hovering.is_empty() {
                let size = dnd::total_size(&hovering);
                let next = (
                    hovering.len(),
                    if size > 0 {
                        Some(format_size(size))
                    } else {
                        None
                    },
                );
                if prev_drop.as_ref() != Some(&next) {
                    self.phase = CardPhase::Drop {
                        count: next.0,
                        size_text: next.1,
                    };
                    changed = true;
                }
            } else if prev_drop.is_some() {
                self.phase = CardPhase::Idle;
                changed = true;
            }
        }
        if changed {
            self.force_render = true;
            self.card_ui_need = true;
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.events_rx.try_recv() {
            match ev {
                Event::Bin { count, size } => self.on_bin_event(count, size),
                Event::EmptyDone(ok) => self.on_empty_done(ok),
                Event::RecycleDone { ok } => {
                    self.poll_fast.store(false, Ordering::Relaxed);
                    if !ok && self.pending_recycle.take().is_some() {
                        self.show_toast(self.tr.toast_failed(), ToastKind::Warn, 2.4);
                        self.an.shake.kick(240.0);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Settings mutations
    // ------------------------------------------------------------------

    /// Mark the look dirty without saving coordinates (slider drags).
    fn mark_dirty_light(&mut self, base_too: bool) {
        self.cfg_dirty_at = Some(Instant::now());
        self.force_render = true;
        self.card_ui_need = true;
        if let Some(c) = &mut self.console {
            c.ui_need = true;
            if base_too {
                c.base_dirty = true;
            }
        }
        if let Some(d) = &mut self.dock {
            d.ui_need = true;
        }
        self.redraw_aux_glass();
    }

    fn mark_dirty(&mut self) {
        self.mark_dirty_light(true);
    }

    fn save_settings(&mut self) {
        self.cfg_dirty_at = None;
        for d in &self.dock_pins {
            if let Some(w) = self.cfg.dock_pinned.get_mut(d.cfg) {
                w.content = d.content.clone();
            }
        }
        self.cfg.x = Some(self.card.pos.0 as f32 / self.scale);
        self.cfg.y = Some(self.card.pos.1 as f32 / self.scale);
        if let Some(c) = &self.console {
            self.cfg.console_x = Some(c.win.pos.0 as f32 / self.scale);
            self.cfg.console_y = Some(c.win.pos.1 as f32 / self.scale);
        }
        if let Err(e) = self.cfg.save(&self.cfg_path) {
            crate::log_info!("config save failed: {e}");
        }
    }

    fn toggle_setting(&mut self, idx: usize) {
        match idx {
            0 => self.set_dock(!self.cfg.dock),
            1 => self.set_live(!self.cfg.live),
            2 => {
                self.cfg.motion = !self.cfg.motion;
                self.theme
                    .retarget(&self.cfg, self.system_dark, self.cfg.motion);
                self.mark_dirty();
            }
            3 => self.set_topmost(!self.cfg.topmost),
            4 => self.set_autostart(!self.cfg.autostart),
            5 => {
                self.cfg.widgets_on = !self.cfg.widgets_on;
                self.desk_apply_settings();
                if self.cfg.widgets_on {
                    if self.control_center.is_none() && !self.cc_hidden {
                        win::show_no_activate(self.card.hwnd);
                    }
                } else {
                    win::hide_window(self.card.hwnd);
                }
                self.mark_dirty();
            }
            6 => self.toggle_top_bar(!self.cfg.top_bar),
            _ => {
                self.cfg.glass_accent_rim = !self.cfg.glass_accent_rim;
                self.card_ui_need = true;
                self.force_render = true;
                if let Some(d) = &mut self.dock {
                    d.ui_need = true;
                }
                for d in self.desk.iter_mut().chain(self.dock_pins.iter_mut()) {
                    d.ui_need = true;
                }
                self.mark_dirty();
            }
        }
    }

    /// Updates one of the dock behaviour toggles (0 = names, 1 = auto-hide,
    /// 2 = always on top, 3 = hide native Windows taskbar, 4 = hide Dock in
    /// fullscreen).
    fn set_dock_option(&mut self, i: usize, on: bool) {
        match i {
            0 => self.cfg.dock_labels = on,
            1 => self.cfg.dock_autohide = on,
            2 => {
                self.cfg.dock_topmost = on;
                self.apply_dock_z();
            }
            3 => {
                self.cfg.hide_win_taskbar = on;
                self.apply_win_taskbar();
            }
            _ => {
                self.cfg.dock_fullscreen_autohide = on;
            }
        }
        if let Some(d) = &mut self.dock {
            d.ui_need = true;
        }
        self.mark_dirty();
    }

    fn set_top_bar_fullscreen_mode(&mut self, mode: TopBarFullscreenMode) {
        if self.cfg.top_bar_fullscreen_mode == mode {
            return;
        }
        self.cfg.top_bar_fullscreen_mode = mode;
        self.status_slide = 0.0;
        self.status_dirty = true;
        self.sync_status_bar();
        self.sync_status_reservation();
        self.apply_dock_z();
        self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        self.force_render = true;
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        self.mark_dirty();
    }

    /// Re-applies the dock's z-order band: topmost when "always on top" is
    /// on, desktop level (above wallpaper / below app windows) when off.
    fn apply_dock_z(&mut self) {
        let top = self.dock_layer_topmost();
        let z = if top { Z_TOPMOST } else { Z_NOTOPMOST };
        let lower = |hwnd: HWND, z: HWND| unsafe {
            let _ = SetWindowPos(
                hwnd,
                z,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        };
        if let Some(d) = &self.dock {
            lower(d.win.hwnd, z);
        }
        let pin_z = self.pin_band_z();
        for st in &self.dock_pins {
            if st.shown {
                lower(st.win.hwnd, pin_z);
            }
        }
        if self.card_snapped() {
            lower(self.hwnd, z);
        }
        if let Some(sb) = &self.status_bar {
            if self.cfg.top_bar {
                let zb = if self.status_bar_topmost_wanted() {
                    Z_TOPMOST
                } else {
                    Z_NOTOPMOST
                };
                lower(sb.hwnd, zb);
            }
        }
        if !top {
            self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        }
    }

    /// Re-tints the built-in console icon of the dock after an accent / theme change.
    fn refresh_console_icon(&mut self) {
        if !self.cfg.dock_items.iter().any(|it| it.target == "rg:console") {
            return;
        }
        let icon = accent_brand(
            self.brand.as_ref(),
            &mut self.brand_tint,
            self.cfg.accent,
            self.theme.theme.is_dark(),
        )
        .and_then(|b| b.render_px(64));
        match icon {
            Some(p) => {
                self.dock_icons
                    .insert("rg:console".to_string(), IconImage::new(p));
            }
            None => {
                self.dock_icons.remove("rg:console");
            }
        }
        if let Some(d) = &mut self.dock {
            d.ui_need = true;
        }
    }

    fn set_theme(&mut self, mode: ThemeMode) {
        self.cfg.theme = mode;
        self.theme
            .retarget(&self.cfg, self.system_dark, self.cfg.motion);
        self.refresh_console_icon();
        self.mark_dirty();
    }

    fn set_accent(&mut self, accent: Accent) {
        self.cfg.accent = accent;
        self.theme
            .retarget(&self.cfg, self.system_dark, self.cfg.motion);
        self.refresh_console_icon();
        self.mark_dirty();
    }

    fn set_glass(&mut self, glass: GlassStyle) {
        self.cfg.glass = glass;
        self.mark_dirty();
    }

    fn set_size(&mut self, size: SizePreset) {
        if self.cfg.size == size {
            return;
        }
        self.cfg.size = size;
        if self.console.is_some() {
            // re-render the console so the "size" reflects immediately; nothing else to move
            self.relayout_card();
        } else {
            self.relayout_card();
        }
        self.mark_dirty();
    }

    fn set_live(&mut self, live: bool) {
        self.cfg.live = live;
        self.worker.update(|st| st.live = live);
        self.worker.request_now();
        if self.gpu_full() {
            // Everything under the widgets may have changed while the live
            // backdrop was off.
            if let Some(g) = self.gpu.as_ref() {
                g.set_live(live);
                g.request();
            }
            self.gpu_force_pump = true;
        }
        self.mark_dirty();
    }

    fn set_topmost(&mut self, topmost: bool) {
        self.cfg.topmost = topmost;
        win::move_window(
            self.hwnd,
            self.card.pos.0,
            self.card.pos.1,
            Some(if topmost { Z_TOPMOST } else { Z_NOTOPMOST }),
        );
        self.mark_dirty();
    }

    fn set_dock(&mut self, on: bool) {
        self.cfg.dock = on;
        self.apply_win_taskbar();
        if on {
            if let Some(d) = &mut self.dock {
                d.closing = false;
                d.anims.intro.to(1.0);
                d.ui_need = true;
            } else {
                self.open_dock();
            }
        } else if let Some(d) = &mut self.dock {
            d.closing = true;
            d.anims.intro.to(0.0);
            d.hover_idx = None;
            d.ui_need = true;
        }
        self.mark_dirty();
    }

    fn set_autostart(&mut self, enable: bool) {
        let exe = startup::current_exe();
        let ok = startup::set_enabled(&exe, enable);
        self.autostart_actual = startup::is_enabled();
        if ok && self.autostart_actual == enable {
            self.cfg.autostart = enable;
            self.mark_dirty();
        } else {
            self.show_toast(self.tr.toast_failed(), ToastKind::Warn, 2.2);
        }
    }

    fn reset_appearance(&mut self) {
        let d = Settings::default();
        self.cfg.material = d.material;
        self.cfg.blur = d.blur;
        self.cfg.corner = d.corner;
        self.cfg.refraction = d.refraction;
        self.cfg.glass = d.glass;
        self.cfg.accent = d.accent;
        self.cfg.theme = d.theme;
        self.cfg.glass_accent_rim = d.glass_accent_rim;
        // Appearance now also owns Dock and desktop-widget parameters.
        self.cfg.dock_icon = d.dock_icon;
        self.cfg.dock_magnify = d.dock_magnify;
        self.cfg.dock_corner = d.dock_corner;
        self.cfg.dock_material = d.dock_material;
        self.cfg.dock_bottom = d.dock_bottom;
        self.cfg.dock_blur = d.dock_blur;
        self.cfg.widget_scale = d.widget_scale;
        self.cfg.widget_corner = d.widget_corner;
        self.cfg.widget_material = d.widget_material;
        self.cfg.widget_bottom = d.widget_bottom;
        self.cfg.widget_blur = d.widget_blur;
        self.theme
            .retarget(&self.cfg, self.system_dark, self.cfg.motion);
        if self.cfg.size != d.size {
            self.cfg.size = d.size;
            self.relayout_card();
        }
        if self.dock.is_some() {
            self.relayout_dock();
            if let Some(dk) = &mut self.dock {
                dk.ui_need = true;
            }
        }
        self.desk_apply_settings();
        if let Some(c) = &mut self.console {
            c.ui_need = true;
            c.base_dirty = true;
        }
        self.refresh_console_icon();
        self.show_toast(self.tr.toast_reset(), ToastKind::Info, 2.2);
        self.mark_dirty();
    }

    // ------------------------------------------------------------------
    // Tray / lifecycle
    // ------------------------------------------------------------------

    fn on_tray_cmd(&mut self, cmd: TrayCmd) {
        match cmd {
            TrayCmd::None => {}
            TrayCmd::Open => shell::open_bin(),
            TrayCmd::Empty => self.request_empty(),
            TrayCmd::Settings => self.show_console(),
            TrayCmd::Autostart => self.set_autostart(!self.cfg.autostart),
            TrayCmd::Center => {
                let wa = work_area_rect_for(self.hwnd);
                let x = wa.left + (wa.right - wa.left - self.card.size.0 as i32) / 2;
                let y = wa.top + (wa.bottom - wa.top - self.card.size.1 as i32) / 2;
                self.set_card_pos(x, y);
                self.mark_dirty();
                self.update_targets();
            }
            TrayCmd::Exit => self.request_exit(),
        }
    }

    fn request_exit(&mut self) {
        if self.exiting {
            return;
        }
        self.exiting = true;
        self.save_settings();
        crate::log_info!("exit requested");
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn shutdown(&mut self) {
        TICK_RUNNING.store(false, Ordering::Relaxed);
        if self.taskbar_hidden {
            crate::sys::taskbar::set_hidden(false);
            self.taskbar_hidden = false;
        }
        if self.switcher_hotkey_ok {
            win::unregister_hotkey(self.hwnd, HOTKEY_SWITCHER);
            self.switcher_hotkey_ok = false;
        }
        self.destroy_switcher();
        self.destroy_dock_preview();
        self.destroy_menu();
        self.teardown_status_bar();
        self.tray = None;
        // The grab thread posts to the card window: stop it before the
        // windows go.
        if let Some(g) = self.gpu.as_mut() {
            g.stop_grabber();
        }
        if let Some(c) = self.console.take() {
            let hwnd = c.win.hwnd;
            drop(c);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        if let Some(d) = self.dock.take() {
            let hwnd = d.win.hwnd;
            drop(d);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        if let Some(h) = self.hicon_big.take() {
            crate::sys::icon::destroy_icon(h);
        }
        if let Some(h) = self.hicon_small.take() {
            crate::sys::icon::destroy_icon(h);
        }
        self.teardown_desktop_widgets(true);
        self.worker.update(|st| st.quit = true);
    }

    fn check_system_theme(&mut self) {
        let sd = system_prefers_dark();
        if sd != self.system_dark {
            self.system_dark = sd;
            self.theme
                .retarget(&self.cfg, self.system_dark, self.cfg.motion);
            self.refresh_console_icon();
            self.mark_dirty();
        }
    }

    fn handle_dpi_change(&mut self) {
        let dpi = win::dpi_of_window(self.hwnd);
        let new_scale = dpi as f32 / 96.0;
        if (new_scale - self.scale).abs() <= 0.002 {
            return;
        }
        let cx = (self.card.pos.0 as f32 + self.card.size.0 as f32 * 0.5) / self.scale;
        let cy = (self.card.pos.1 as f32 + self.card.size.1 as f32 * 0.5) / self.scale;
        self.scale = new_scale;
        if self.console.is_some() {
            self.hide_console();
        }
        self.close_dock_preview();
        self.teardown_status_bar();
        if self.dock.is_some() {
            self.teardown_dock();
        }
        let (ww, wh) = card::window_size(self.scale, self.zoom());
        if self.card.resize(ww, wh) {
            self.card = Win {
                hwnd: self.card.hwnd,
                surface: std::mem::replace(&mut self.card.surface, LayeredSurface::empty()),
                pix: std::mem::replace(&mut self.card.pix, Pixmap::new(1, 1).unwrap()),
                ui_pix: std::mem::replace(&mut self.card.ui_pix, Pixmap::new(1, 1).unwrap()),
                snap: None,
                pos: self.card.pos,
                size: (ww, wh),
                gpu: self.card.gpu.take(),
            };
            // rebuild the GDI surface at the new size (LayeredSurface::resize keeps the same HDC)
            if self.card.gpu.is_none() {
                self.card.surface.resize(ww as usize, wh as usize);
            }
        }
        self.card.pos = (
            (cx * self.scale - ww as f32 * 0.5).round() as i32,
            (cy * self.scale - wh as f32 * 0.5).round() as i32,
        );
        self.set_card_pos(self.card.pos.0, self.card.pos.1);
        self.card_ui_need = true;
        if self.cfg.dock {
            self.open_dock();
        }
        self.desk_rebuild_for_scale();
        self.sync_status_bar();
        self.update_targets();
        self.force_render = true;
        crate::log_info!("dpi change -> scale={:.3} card={}x{}", self.scale, ww, wh);
    }
}

// ---------------------------------------------------------------------------
// GPU glass pipeline
//
// The GPU twin of the CPU pipeline above: per-widget desktop grabs uploaded
// to screen textures, un-blend / hole filling / blur / glass / composite in
// pixel shaders and presentation through a DirectComposition swap chain. The
// CPU pipeline stays in place as the automatic fallback.
// ---------------------------------------------------------------------------

/// Ink sampling bands of a widget in screen pixels (title band, second band).
type InkBands = ([f32; 4], Option<[f32; 4]>);

/// A glass widget window: `(target, hwnd, pos, size)`.
type GpuWindow = (usize, HWND, (i32, i32), (u32, u32));

impl App {
    /// True while the full GPU pipeline runs (GPU capture + glass shader).
    fn gpu_full(&self) -> bool {
        self.gpu.as_ref().is_some_and(|g| g.full())
    }

    /// Effective blur radius of the top status bar; legacy/default zero falls
    /// back to the desktop-widget radius so its frosted look matches.
    fn top_bar_blur_eff(&self) -> f32 {
        if self.cfg.top_bar_blur <= 0.01 {
            self.cfg.widget_blur.max(15.0)
        } else {
            self.cfg.top_bar_blur
        }
    }

    /// Window position and size of a glass widget target.
    fn gpu_widget(&self, target: usize) -> Option<((i32, i32), (u32, u32))> {
        match target {
            TARGET_CARD => Some((self.card.pos, self.card.size)),
            TARGET_STATUS => self.status_bar.as_ref().map(|w| (w.pos, w.size)),
            TARGET_DOCK => self.dock.as_ref().map(|d| (d.win.pos, d.win.size)),
            t if t >= WIDGET_TARGET_BASE => self
                .desk
                .iter()
                .find(|d| WIDGET_TARGET_BASE + d.slot == t && !d.hidden)
                .map(|d| (d.win.pos, d.win.size))
                .or_else(|| {
                    self.dock_pins
                        .iter()
                        .find(|d| WIDGET_TARGET_BASE + d.slot == t && d.shown)
                        .map(|d| (d.win.pos, d.win.size))
                }),
            _ => None,
        }
    }

    /// Every glass widget window that exists: `(target, hwnd, pos, size)`.
    fn gpu_windows(&self) -> Vec<GpuWindow> {
        let mut v = vec![(TARGET_CARD, self.card.hwnd, self.card.pos, self.card.size)];
        if let Some(sb) = &self.status_bar {
            v.push((TARGET_STATUS, sb.hwnd, sb.pos, sb.size));
        }
        if let Some(d) = &self.dock {
            v.push((TARGET_DOCK, d.win.hwnd, d.win.pos, d.win.size));
        }
        for d in &self.desk {
            if !d.hidden && d.shown {
                v.push((WIDGET_TARGET_BASE + d.slot, d.win.hwnd, d.win.pos, d.win.size));
            }
        }
        for d in &self.dock_pins {
            // Even a hidden pinned bubble keeps its window and swap chain so a
            // GPU rebuild while the dock is closed leaves nothing stale.
            v.push((WIDGET_TARGET_BASE + d.slot, d.win.hwnd, d.win.pos, d.win.size));
        }
        v
    }

    /// Creates a glass widget window (recycle card, dock, desktop widget)
    /// with its window resources and, on the GPU path, its swap chain and
    /// GPU state.
    fn create_widget(
        &mut self,
        target: usize,
        class: PCWSTR,
        title: PCWSTR,
        ex: WINDOW_EX_STYLE,
        w: u32,
        h: u32,
    ) -> Option<(HWND, Win)> {
        let ptr: *mut App = self;
        let hwnd =
            win::create_widget_window(class, title, ex, w as i32, h as i32, ptr.cast())?;
        let mut win = Win::attach(hwnd, w, h)?;
        let mut failure = None;
        if let Some(g) = self.gpu.as_mut() {
            match g.attach(hwnd, w, h) {
                Ok((wg, presenter)) => {
                    g.widgets[target] = Some(wg);
                    win.attach_gpu(presenter);
                }
                Err(e) => failure = Some(e),
            }
            // On the CPU fallback path the capture pump must not see the
            // widget (it has no frame history to un-blend against).
            if !g.full() {
                unsafe {
                    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                }
            }
        }
        if let Some(e) = failure {
            // A composition window without a swap chain shows nothing: let
            // the error accounting rebuild the GPU state.
            self.gpu_fail(e);
        }
        Some((hwnd, win))
    }

    /// Forgets the GPU state of a widget whose window is gone.
    fn gpu_detach(&mut self, target: usize) {
        if let Some(g) = self.gpu.as_mut() {
            g.detach(target);
        }
    }

    /// Error accounting of the GPU pipeline: a burst of errors means the
    /// device, the capture or the shader stack is broken, and the GPU state
    /// is rebuilt (see [`App::gpu_rebuild`]).
    fn gpu_fail(&mut self, e: String) {
        if !self.gpu_full() {
            return;
        }
        {
            let Some(g) = self.gpu.as_mut() else {
                return;
            };
            g.errors = g.errors.saturating_add(1);
            let n = g.errors;
            if n.is_multiple_of(10) {
                crate::log_info!("gpu pipeline error #{n}: {e}");
            }
            if n < GPU_MAX_ERRORS {
                return;
            }
        }
        self.gpu_rebuild(&format!(
            "{GPU_MAX_ERRORS} pipeline errors in a row, the last one: {e}"
        ));
    }

    /// Rebuilds the GPU state or, when the rebuild budget is spent, puts the
    /// CPU glass pipeline in charge.
    fn gpu_rebuild(&mut self, reason: &str) {
        if !self.gpu_full() {
            return;
        }
        if self.gpu_recoveries >= GPU_MAX_RECOVERIES {
            self.gpu_degrade(reason);
            return;
        }
        // Rebuilds are spaced out: a fault that kills the pipeline again right
        // after a rebuild must not turn into a rebuild loop. The error burst
        // and the tick's health check keep asking until the gap has passed.
        if self
            .gpu_last_recover
            .is_some_and(|t| t.elapsed() < GPU_RECOVER_GAP)
        {
            return;
        }
        self.gpu_recoveries += 1;
        self.gpu_last_recover = Some(Instant::now());
        crate::log_info!(
            "gpu pipeline: rebuilding the GPU state ({reason}; attempt {})",
            self.gpu_recoveries
        );
        self.gpu_recover();
    }

    /// New D3D11 and DirectComposition devices, new swap chains for every
    /// widget window, a fresh capture thread and shader state.
    fn gpu_recover(&mut self) -> bool {
        let Ok((gpu, dcomp)) = GpuSys::probe() else {
            crate::log_info!("gpu pipeline: no usable D3D11 / DirectComposition device yet");
            return false;
        };
        let windows = self.gpu_windows();
        let mut sys = GpuSys::start(gpu, dcomp, self.hwnd);
        sys.set_live(self.cfg.live);
        let mut presenters = Vec::new();
        let mut ok = true;
        for (t, hwnd, _, size) in windows {
            match sys.presenter(hwnd, size.0, size.1) {
                Ok(p) => {
                    sys.widgets[t] = Some(WidgetGpu::new(&sys.gpu.device));
                    presenters.push((t, p));
                }
                Err(e) => {
                    ok = false;
                    crate::log_info!("gpu pipeline: swap chain of widget {t} failed: {e}");
                }
            }
        }
        if !sys.full() {
            ok = false;
        }
        self.gpu = Some(sys);
        for (t, p) in presenters {
            match t {
                TARGET_STATUS => {
                    if let Some(sb) = &mut self.status_bar {
                        sb.attach_gpu(p);
                    }
                }
                TARGET_DOCK => {
                    if let Some(d) = &mut self.dock {
                        d.win.attach_gpu(p);
                    }
                }
                t if t >= WIDGET_TARGET_BASE => {
                    if let Some(d) = self.desk.iter_mut().find(|d| WIDGET_TARGET_BASE + d.slot == t) {
                        d.win.attach_gpu(p);
                    } else if let Some(d) =
                        self.dock_pins.iter_mut().find(|d| WIDGET_TARGET_BASE + d.slot == t)
                    {
                        d.win.attach_gpu(p);
                    }
                }
                _ => self.card.attach_gpu(p),
            }
        }
        // Every plane belonged to the old device: grab everything again.
        self.gpu_force_pump = true;
        self.update_targets();
        self.force_render = true;
        self.card_ui_need = true;
        if let Some(d) = &mut self.dock {
            d.ui_need = true;
        }
        for d in &mut self.desk {
            d.ui_need = true;
        }
        for d in &mut self.dock_pins {
            d.ui_need = true;
        }
        if !ok {
            self.gpu_degrade("the GPU capture or shader stack stayed unavailable");
        }
        ok
    }

    fn gpu_degrade(&mut self, reason: &str) {
        if let Some(g) = self.gpu.as_mut() {
            g.degrade(reason);
        }
        self.gpu_enter_cpu_mode();
    }

    /// The CPU glass pipeline takes over on the composition windows: its
    /// capture must not see the widgets, and it needs the widget targets.
    fn gpu_enter_cpu_mode(&mut self) {
        if !self.desk.is_empty() {
            crate::log_info!("desktop widgets: hidden (CPU glass pipeline)");
            self.teardown_desktop_widgets(true);
        }
        let composition = self.gpu.is_some();
        if composition {
            for (_, hwnd, _, _) in self.gpu_windows() {
                unsafe {
                    let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                }
            }
        }
        let visible = self.cfg.capture_visible && !composition;
        self.worker.update(|st| st.capture_visible = visible);
        self.gpu_force_pump = false;
        self.update_targets();
        self.force_render = true;
        self.card_ui_need = true;
        if let Some(d) = &mut self.dock {
            d.ui_need = true;
        }
    }

    // -- desktop capture pump ----------------------------------------------

    /// A fresh desktop grab for `target` arrived from the grab thread: probe
    /// it against the ring of presented frames, publish the plane when the
    /// desktop changed and render the widget.
    fn gpu_on_grabbed(&mut self, target: usize) {
        if !self.gpu_full() {
            return;
        }
        // Never publish a Dock backdrop from a grab taken while the Dock's own
        // frame is changing (hover magnification, presses, launch bounce,
        // Aurora, preview label toggle): the ring of recently presented frames
        // then doesn't match what the screen showed, and un-blending against a
        // stale frame leaves the icon's bright edge in the desktop plane —
        // which the glass blur turned into a visible halo/glow behind the
        // hovered white icons. Wait until the Dock settles; the next grab is
        // then un-blended against an exact frame.
        let defer_publish = target == TARGET_DOCK && self.dock_ui_transitioning();
        if defer_publish {
            self.dock_pump_pending = true;
        }
        let Some((pos, size)) = self.gpu_widget(target) else {
            return;
        };
        // The status bar's capture rect stays pinned at the top-edge resting
        // position while the window slides, so its glass is rendered from a
        // clean backdrop before it enters the screen (no white fallback flash);
        // the capture ring still tracks the real presentation position.
        let cap_pos = if target == TARGET_STATUS {
            self.status_anchor_pos().unwrap_or(pos)
        } else {
            pos
        };
        let margin = self.gpu_margin(target);
        let occluders = self.capture_occluders(target);
        let res = match self.gpu.as_mut() {
            Some(g) => {
                g.set_ring_pos(target, pos);
                g.pump_slot(target, cap_pos, size, margin, &occluders, defer_publish)
            }
            None => return,
        };
        match res {
            Ok(Pump::Published) => {
                if let Some(g) = self.gpu.as_mut() {
                    g.errors = 0;
                }
                // A pipeline that worked for a while gets its rebuild budget back.
                if self
                    .gpu_last_recover
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(60))
                {
                    self.gpu_recoveries = 0;
                }
                if let Some(g) = self.gpu.as_ref() {
                    g.boost();
                }
                self.gpu_render_changed(&[target]);
            }
            Ok(_) => {}
            Err(e) => self.gpu_fail(e),
        }
    }

    /// Frame-exact backdrop grab when a hidden Dock is revealed, so the glass
    /// is painted with the current desktop/fullscreen frame immediately.
    fn sync_dock_reveal_backdrop(&mut self) {
        if !self.gpu_full() {
            return;
        }
        let Some(d) = &self.dock else { return };
        if d.closing {
            return;
        }
        let (pos, size) = (d.win.pos, d.win.size);
        let margin = self.gpu_margin(TARGET_DOCK);
        let occluders = self.capture_occluders(TARGET_DOCK);
        let res = self
            .gpu
            .as_mut()
            .map(|g| g.pump_sync(TARGET_DOCK, pos, size, margin, &occluders));
        match res {
            Some(Ok(Pump::Published)) => {
                if let Some(g) = self.gpu.as_mut() {
                    g.errors = 0;
                }
                if let Some(d) = &mut self.dock {
                    d.ui_need = true;
                    d.glass_need = true;
                }
                self.gpu_render_dock();
            }
            Some(Err(e)) => self.gpu_fail(e),
            _ => {}
        }
    }

    /// Tells the grab thread what the widget pump needs: the interaction
    /// state (cadence) and, on request, one extra round.
    fn gpu_tick(&mut self, _now: Instant, busy: bool) {
        if !self.gpu_full() {
            return;
        }
        let Some(g) = self.gpu.as_ref() else {
            return;
        };
        g.set_busy(busy);
        if self.gpu_force_pump {
            self.gpu_force_pump = false;
            g.request();
        }
    }

    /// One dragging frame on the GPU path: synchronous frame-exact capture
    /// under the card (the window has just moved; the GDI grab is taken after
    /// the move reached the compositor), then the card is rendered.
    fn gpu_drag_frame(&mut self) {
        let margin = (CAP_MARGIN * self.scale).ceil() as i32;
        let (pos, size) = (self.card.pos, self.card.size);
        let occluders = self.capture_occluders(TARGET_CARD);
        let res = match self.gpu.as_mut() {
            Some(g) => g.pump_sync(TARGET_CARD, pos, size, margin, &occluders),
            None => return,
        };
        match res {
            Ok(Pump::Published) => {
                if let Some(g) = self.gpu.as_mut() {
                    g.errors = 0;
                }
            }
            Ok(_) => {}
            Err(e) => self.gpu_fail(e),
        }
        self.gpu_render_card();
    }

    // -- rendering ----------------------------------------------------------

    /// Renders the widgets whose backdrop plane was just published.
    fn gpu_render_changed(&mut self, changed: &[usize]) {
        if self.dragging.is_some() {
            return;
        }
        if changed.contains(&TARGET_CARD) {
            self.gpu_render_card();
        }
        if changed.contains(&TARGET_DOCK) {
            self.gpu_render_dock();
        }
        if changed.contains(&TARGET_STATUS) {
            self.gpu_render_status_bar();
        }
        for &t in changed {
            if t >= WIDGET_TARGET_BASE {
                self.gpu_render_desk_widget(t);
            }
        }
    }

    /// The glass-pass inputs of a widget: its published backdrop plane with
    /// the cached blur of that plane (`None` = no plane, paint the fallback)
    /// and the ink polarity sampled from the blur in `bands` (screen px).
    fn gpu_backdrop(
        &mut self,
        target: usize,
        pos: (i32, i32),
        size: (u32, u32),
        bands: Option<InkBands>,
    ) -> Result<(Option<GpuBackdrop>, [f32; 2]), String> {
        // Each glass family has its own blur radius (recycle card / Dock /
        // desktop widgets), so one slider no longer changes every surface.
        let blur = if target >= WIDGET_TARGET_BASE {
            self.cfg.widget_blur
        } else if target == TARGET_STATUS {
            self.top_bar_blur_eff()
        } else if target == TARGET_DOCK {
            self.cfg.dock_blur
        } else {
            self.cfg.blur
        };
        let sigma = blur_sigma(blur, self.cfg.glass, self.scale);
        // The plane rectangle has to match the one the grab thread reads.
        let rect = if target >= WIDGET_TARGET_BASE {
            self.desk_plane_rect(pos, size)
        } else if target == TARGET_STATUS {
            let m = self.gpu_margin(TARGET_STATUS);
            (
                pos.0 - m,
                pos.1 - m,
                size.0 as i32 + 2 * m,
                size.1 as i32 + 2 * m,
            )
        } else {
            self.plane_rect(pos.0, pos.1, size.0, size.1)
        };
        let backdrop = match self.gpu.as_mut() {
            Some(g) => g.backdrop(target, rect, size, sigma)?,
            None => return Err("gpu pipeline not running".to_string()),
        };
        let ink = match (&backdrop, bands, self.gpu.as_mut()) {
            (Some(b), Some((band1, band2)), Some(g)) => {
                let pal = &self.theme.theme.pal;
                // Ink polarity follows the tint of the glass actually drawn
                // over the sampled band (dock, widgets and the rest each
                // have their own material).
                let material = if target >= WIDGET_TARGET_BASE {
                    self.cfg.widget_material
                } else if target == TARGET_STATUS {
                    self.cfg.top_bar_material
                } else if target == TARGET_DOCK {
                    self.cfg.dock_material
                } else {
                    self.cfg.material
                };
                let (tint_a, rgb) = crate::render::glass_fx::effective_tint(
                    pal,
                    self.cfg.glass,
                    material,
                    0.0,
                );
                let tint_luma = rgb[0] * 0.299 + rgb[1] * 0.587 + rgb[2] * 0.114;
                g.ink(
                    &b.blurred,
                    b.bw,
                    b.bh,
                    b.bk,
                    (b.x, b.y),
                    band1,
                    band2,
                    tint_a,
                    tint_luma,
                )?
            }
            _ => [0.0; 2],
        };
        Ok((backdrop, ink))
    }

    /// Records the composite of a widget as presented: it is the next frame
    /// the desktop capture may have to subtract.
    fn gpu_frame_presented(&mut self, target: usize, pos: (i32, i32), size: (u32, u32)) {
        if let Some(g) = self.gpu.as_mut() {
            if let Err(e) = g.frame_presented(target, pos, size) {
                self.gpu_fail(e);
            }
        }
    }

    fn gpu_profile(&self, t0: Instant, what: &str, plane: bool) {
        if profile_on() && self.tick_count.is_multiple_of(30) {
            crate::log_info!(
                "{what} gpu frame: {:.2}ms (plane={plane})",
                t0.elapsed().as_secs_f64() * 1e3
            );
        }
    }

    /// GPU twin of `render_card_now`.
    /// CPU-pipeline twin of `gpu_render_card_bubble` (fallback path only:
    /// desktop widgets are hidden there, the recycle bubble still works).
    fn render_card_bubble_cpu(&mut self) {
        let pos = self.card.pos;
        let size = self.card.size;
        let scale = self.scale.max(0.1);
        let d = self.card.size.0.min(self.card.size.1) as f32 / scale;
        let planes = self.worker.latest();
        let rect = self.plane_rect(pos.0, pos.1, size.0, size.1);
        let plane_arc = match &planes[TARGET_CARD] {
            Some(a) if valid_plane(Some(a.as_ref()), rect).is_some() => Some(Arc::clone(a)),
            _ => None,
        };
        let plane = plane_arc.as_deref();
        let sigma = blur_sigma(self.cfg.blur, self.cfg.glass, scale);
        let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
        let (blurred, bw, bh, bk) = match plane {
            Some(pl) => {
                let (b, (w, h), k) = self.blur_card.get(pl, sigma);
                (Some(b), w, h, k)
            }
            None => (None, 0, 0, 1.0),
        };
        let theme = self.theme.theme.clone();
        let cfg = self.cfg.clone();
        Self::paint_aux_glass(
            &mut self.card.pix,
            pos,
            scale,
            d * 0.5,
            plane,
            blurred,
            bw,
            bh,
            bk,
            sharp,
            cfg.widget_material,
            &cfg,
            &theme,
            self.time,
            if plane.is_some() { GLASS_ALPHA } else { 1.0 },
        );
        let pal = Pal::for_ink(if theme.is_dark() { 1.0 } else { 0.0 });
        self.paint_bin_bubble_ui(d, pal);
        composite_over(&mut self.card.pix, &self.card.ui_pix);
        let _ = self.card.present();
        self.layers_dirty = true;
        self.presented[0] = true;
        self.last_card_gen = plane.map(|p| p.gen).unwrap_or(0);
        self.card_ui_need = false;
    }

    /// Renders the recycle widget in its dock-attached bubble form: round
    /// glass with the same material / radius rules as the pinned widget
    /// bubbles and the bin-mark / hover-actions UI on top.
    fn gpu_render_card_bubble(&mut self) -> bool {
        if !self.gpu_full() {
            return false;
        }
        let t0 = Instant::now();
        let pos = self.card.pos;
        let size = self.card.size;
        let scale = self.scale.max(0.1);
        let d = self.card.size.0.min(self.card.size.1) as f32 / scale;
        let pad = (8.0 * scale).round();
        let band = [
            pos.0 as f32 + pad,
            pos.1 as f32 + pad,
            pos.0 as f32 + size.0 as f32 - pad,
            pos.1 as f32 + size.1 as f32 - pad,
        ];
        let (backdrop, ink) = match self.gpu_backdrop(TARGET_CARD, pos, size, Some((band, None))) {
            Ok(v) => v,
            Err(e) => {
                self.gpu_fail(e);
                return false;
            }
        };
        let k_raw = ink[0];
        let k_prev = self.card_ink;
        let k = if (k_raw - k_prev).abs() > 0.10 { k_raw } else { k_prev };
        if (k - k_prev).abs() > 0.001 {
            self.card_ink = k;
            self.card_ui_need = true;
        }
        let pal = Pal::for_ink(k);
        let ui_dirty = self.card_ui_need;
        if ui_dirty {
            self.paint_bin_bubble_ui(d, pal);
            self.card_ui_need = false;
        }
        let gen = backdrop.as_ref().map(|b| b.gen).unwrap_or(0);
        self.last_card_gen = gen;
        let sigma = blur_sigma(self.cfg.blur, self.cfg.glass, scale);
        let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
        let (bw, bh, bk) = backdrop
            .as_ref()
            .map(|b| (b.bw, b.bh, b.bk))
            .unwrap_or((0, 0, 1.0));
        let origin = backdrop.as_ref().map(|b| b.spec_plane());
        let spec = Self::aux_glass_spec(
            size.0 as f32,
            size.1 as f32,
            pos,
            scale,
            d * 0.5,
            origin.as_ref(),
            None,
            bw,
            bh,
            bk,
            sharp,
            self.cfg.widget_material,
            &self.cfg,
            &self.theme.theme,
            self.time,
            if backdrop.is_some() { GLASS_ALPHA } else { 1.0 },
        );
        let painted = match self.gpu.as_mut() {
            Some(g) => g.render(
                TARGET_CARD,
                Some(&self.card.ui_pix),
                None,
                ui_dirty,
                |gpu, w, glass, u| {
                    gpu.clear(w.glass.rtv(), [0.0; 4]);
                    if let Some(spec) = &spec {
                        match &backdrop {
                            Some(b) => glass.paint(
                                gpu,
                                &w.glass,
                                spec,
                                Some((&b.srv, b.w, b.h)),
                                Some(&b.blurred),
                            )?,
                            None => {
                                if !ui_dirty && w.reuse_last(gpu, u) {
                                    return Ok(true);
                                }
                                glass.paint(gpu, &w.glass, spec, None, None)?;
                            }
                        }
                    }
                    Ok(false)
                },
            ),
            None => Err("gpu pipeline not running".to_string()),
        };
        let src = match painted {
            Ok(src) => src,
            Err(e) => {
                self.gpu_fail(e);
                return false;
            }
        };
        let mut ok = false;
        match self.card.gpu_present(&src) {
            Ok(()) => {
                self.gpu_frame_presented(TARGET_CARD, pos, size);
                ok = true;
            }
            Err(e) => self.gpu_fail(e),
        }
        self.gpu_profile(t0, "card-bin", backdrop.is_some());
        ok
    }

    fn gpu_render_card(&mut self) -> bool {
        if !self.gpu_full() {
            return false;
        }
        if self.card_snapped() {
            self.sync_card_bubble_size();
            return self.gpu_render_card_bubble();
        }
        let t0 = Instant::now();
        let (pos, size, scale, zoom) = (self.card.pos, self.card.size, self.scale, self.zoom());
        let u = scale * zoom;
        let (ox, oy) = (
            (size.0 as f32 - CARD_W * u) * 0.5,
            (size.1 as f32 - CARD_H * u) * 0.5,
        );
        let band = |y0: f32, y1: f32| {
            [
                pos.0 as f32 + ox + 80.0 * u,
                pos.1 as f32 + oy + y0 * u,
                pos.0 as f32 + ox + 212.0 * u,
                pos.1 as f32 + oy + y1 * u,
            ]
        };
        let (backdrop, [k_title, k_row]) = match self.gpu_backdrop(
            TARGET_CARD,
            pos,
            size,
            Some((band(16.5, 45.5), Some(band(49.5, 70.5)))),
        ) {
            Ok(v) => v,
            Err(e) => {
                self.gpu_fail(e);
                return false;
            }
        };
        let mut view = self.card_view();
        view.text_on_dark = k_title;
        view.text_on_dark2 = k_row;
        // The ink colour follows the backdrop: repaint the overlay whenever the
        // polarity flips (e.g. the settings window slides behind the card).
        if (k_title - self.card_ink).abs() > 0.03 || (k_row - self.card_ink2).abs() > 0.03 {
            if profile_on() {
                crate::log_info!(
                    "card ink {:.2}/{:.2} -> {:.2}/{:.2}",
                    self.card_ink,
                    self.card_ink2,
                    k_title,
                    k_row
                );
            }
            self.card_ink = k_title;
            self.card_ink2 = k_row;
            self.card_ui_need = true;
        }
        self.last_card_gen = backdrop.as_ref().map(|b| b.gen).unwrap_or(0);
        let sigma = blur_sigma(self.cfg.blur, self.cfg.glass, scale);
        let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
        let (bw, bh, bk) = backdrop
            .as_ref()
            .map(|b| (b.bw, b.bh, b.bk))
            .unwrap_or((0, 0, 1.0));
        // The GPU glass shader takes the pixels from the textures; the plane
        // in the spec only carries its screen origin.
        let origin = backdrop.as_ref().map(|b| b.spec_plane());
        let bd = Backdrop {
            plane: origin.as_ref(),
            blurred: None,
            blur_w: bw,
            blur_h: bh,
            blur_k: bk,
            sharp,
        };
        let style = CardStyle {
            theme: &self.theme.theme,
            style: self.cfg.glass,
            material: self.cfg.material,
            refraction: self.cfg.refraction,
            // Without a captured backdrop the de-bleed solve has no desktop to
            // cancel against: paint the fallback glass opaque so the live
            // desktop cannot shine through it sharply.
            surface_alpha: if backdrop.is_some() {
                GLASS_ALPHA
            } else {
                1.0
            },
            accent_rim: self.cfg.glass_accent_rim,
        };
        let spec = card::glass_spec(size.0 as f32, size.1 as f32, &view, &bd, &style);
        let ui_dirty = self.card_ui_need;
        if ui_dirty {
            let brand = accent_brand(
                self.card_brand.as_ref(),
                &mut self.card_brand_tint,
                self.cfg.accent,
                self.theme.theme.is_dark(),
            );
            self.card.ui_pix.data_mut().fill(0);
            card::paint_ui(&mut self.card.ui_pix, &view, &style, &mut self.text, brand);
            self.card_ui_need = false;
        }
        // Dock snap hints are a single landing ring on the hint window; the
        // recycle card no longer paints side flashes.
        let flash: Option<(f32, bool)> = None;
        let painted = match self.gpu.as_mut() {
            Some(g) => g.render(
                TARGET_CARD,
                Some(&self.card.ui_pix),
                flash.map(|_| &self.card.pix),
                ui_dirty,
                |gpu, w, glass, u| {
                    gpu.clear(w.glass.rtv(), [0.0; 4]);
                    match &backdrop {
                        Some(b) => glass.paint(
                            gpu,
                            &w.glass,
                            &spec,
                            Some((&b.srv, b.w, b.h)),
                            Some(&b.blurred),
                        )?,
                        None => {
                            // No plane (yet): the last frame beats the fallback
                            // unless the UI itself changed (card/bubble morph).
                            if !ui_dirty && w.reuse_last(gpu, u) {
                                return Ok(true);
                            }
                            glass.paint(gpu, &w.glass, &spec, None, None)?;
                        }
                    }
                    Ok(false)
                },
            ),
            None => Err("gpu pipeline not running".to_string()),
        };
        let src = match painted {
            Ok(src) => src,
            Err(e) => {
                self.gpu_fail(e);
                return false;
            }
        };
        let mut ok = false;
        match self.card.gpu_present(&src) {
            Ok(()) => {
                self.gpu_frame_presented(TARGET_CARD, pos, size);
                ok = true;
            }
            Err(e) => self.gpu_fail(e),
        }
        self.gpu_profile(t0, "card", backdrop.is_some());
        ok
    }

    /// GPU twin of `render_dock_now`.
    /// GPU twin of the top status bar: same capture/un-blend/blur/glass
    /// pipeline as the Dock and desktop widgets (no CPU self-capture).
    fn gpu_render_status_bar(&mut self) -> bool {
        if !self.gpu_full() {
            return false;
        }
        let Some((actual_pos, size)) = self.status_bar.as_ref().map(|w| (w.pos, w.size)) else {
            return false;
        };
        let pos = self.status_anchor_pos().unwrap_or(actual_pos);
        let t0 = Instant::now();
        let scale = self.scale;
        let hover = match self.status_hover {
            TopBarHit::None => None,
            h => Some(h),
        };
        let theme = self.theme.theme.clone();
        let glass_style = self.cfg.glass;
        let corner = self.cfg.top_bar_corner.clamp(4.0, size.1 as f32 / scale * 0.5);
        let material = self.cfg.top_bar_material;
        let refraction = self.cfg.refraction;
        let blur_eff = self.top_bar_blur_eff();
        let time = self.time;
        // Adaptive ink band: the central text area (clock/date).
        let pad = (10.0 * scale).round();
        let band = [
            pos.0 as f32 + pad,
            pos.1 as f32 + pad * 0.5,
            pos.0 as f32 + size.0 as f32 - pad,
            pos.1 as f32 + size.1 as f32 - pad * 0.5,
        ];
        let (backdrop, ink) = match self.gpu_backdrop(TARGET_STATUS, pos, size, Some((band, None))) {
            Ok(v) => v,
            Err(e) => {
                self.gpu_fail(e);
                return false;
            }
        };
        // Once shown, never replace the bar with the opaque fallback glass
        // when a backdrop plane is momentarily missing (e.g. right after a
        // geometry change); keep the previous completed frame instead.
        if backdrop.is_none() && self.status_shown {
            return false;
        }
        let k_raw = ink[0];
        let k_prev = self.status_ink;
        let k = if (k_raw - k_prev).abs() > 0.10 {
            k_raw
        } else {
            k_prev
        };
        let pal_changed = (k - k_prev).abs() > 0.001;
        let ink_pal = Pal::for_ink(k);
        let mut content_theme = theme.clone();
        content_theme.pal.ink = ink_pal.text;
        content_theme.pal.ink2 = ink_pal.sub;
        content_theme.pal.ink3 = ink_pal.faint;

        let sigma = blur_sigma(blur_eff.max(4.0), glass_style, scale);
        let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
        let (bw, bh, bk) = backdrop
            .as_ref()
            .map(|b| (b.bw, b.bh, b.bk))
            .unwrap_or((0, 0, 1.0));
        let surface_alpha = if backdrop.is_some() {
            GLASS_ALPHA
        } else {
            1.0
        };
        let origin = backdrop.as_ref().map(|b| b.spec_plane());
        let pw = size.0 as f32;
        let ph = size.1 as f32;
        let spec = crate::render::glass_fx::GlassSpec {
            win_x: pos.0,
            win_y: pos.1,
            shape: crate::render::glass_fx::Shape {
                x: 0.0,
                y: 0.0,
                w: pw,
                h: ph,
                r: (corner * scale).min(ph * 0.5),
            },
            plane: origin.as_ref(),
            blurred: None,
            blur_w: bw,
            blur_h: bh,
            blur_k: bk,
            scale,
            dark: theme.dark_mix,
            pal: &theme.pal,
            accent_from: theme.accent.from,
            accent_to: theme.accent.to,
            style: glass_style,
            material,
            refraction,
            time,
            surface_alpha,
            frost_boost: 0.04,
            glow: theme.accent.solid.with_a(0.0),
            shadow: 0.0,
            hover: 0.0,
            composite: false,
            sharp_backdrop: sharp,
        };
        let mut key = 0xcbf2_9ce4_8422_2325u64;
        match backdrop.as_ref() {
            Some(b) => {
                key_mix(&mut key, b.gen);
                key_mix(&mut key, b.x as i64 as u64);
                key_mix(&mut key, b.y as i64 as u64);
                key_mix(&mut key, b.w as u64);
                key_mix(&mut key, b.h as u64);
            }
            None => key_mix(&mut key, 0),
        }
        key_mix(&mut key, pos.0 as i64 as u64);
        key_mix(&mut key, pos.1 as i64 as u64);
        key_mix(&mut key, size.0 as u64);
        key_mix(&mut key, size.1 as u64);
        key_mix_f32(&mut key, scale);
        key_mix_f32(&mut key, corner);
        key_mix_f32(&mut key, material);
        key_mix_f32(&mut key, blur_eff);
        key_mix_f32(&mut key, refraction);
        key_mix(&mut key, glass_style.index() as u64);
        key_mix_f32(&mut key, theme.dark_mix);
        key_mix_rgba(&mut key, theme.accent.from);
        key_mix_rgba(&mut key, theme.accent.to);
        key_mix_rgba(&mut key, theme.pal.tint);
        key_mix_rgba(&mut key, theme.pal.hi);
        key_mix_rgba(&mut key, theme.pal.shadow);
        key_mix_f32(&mut key, theme.pal.tint_gain);
        key_mix(&mut key, (time / 12.0).floor() as i64 as u64);

        let ui_valid = self
            .gpu
            .as_ref()
            .and_then(|g| g.widgets[TARGET_STATUS].as_ref())
            .is_some_and(|w| w.ui_valid);
        let ui_dirty = self.status_dirty || pal_changed || !ui_valid;
        if ui_dirty {
            let Some(sb) = self.status_bar.as_mut() else {
                return false;
            };
            sb.ui_pix.data_mut().fill(0);
            status_bar::paint_status_bar_over_glass(
                &mut sb.ui_pix,
                &self.status_data,
                &content_theme,
                &mut self.text,
                scale,
                hover,
                1.0,
            );
        }
        let painted = match self.gpu.as_mut() {
            Some(g) => g.render(
                TARGET_STATUS,
                self.status_bar.as_ref().map(|w| &w.ui_pix),
                None,
                ui_dirty,
                |gpu, w, glass, _| {
                    if w.glass_key != key {
                        gpu.clear(w.glass.rtv(), [0.0; 4]);
                        match &backdrop {
                            Some(b) => glass.paint(
                                gpu,
                                &w.glass,
                                &spec,
                                Some((&b.srv, b.w, b.h)),
                                Some(&b.blurred),
                            )?,
                            None => glass.paint(gpu, &w.glass, &spec, None, None)?,
                        }
                        w.glass_key = key;
                    }
                    Ok(false)
                },
            ),
            None => Err("gpu pipeline not running".to_string()),
        };
        let src = match painted {
            Ok(src) => src,
            Err(e) => {
                self.gpu_fail(e);
                return false;
            }
        };
        let mut ok = false;
        match self.status_bar.as_mut().map(|w| w.gpu_present(&src)) {
            Some(Ok(())) => {
                self.gpu_frame_presented(TARGET_STATUS, actual_pos, size);
                self.status_ink = k;
                self.status_dirty = false;
                if !self.status_shown {
                    if let Some(w) = self.status_bar.as_ref() {
                        win::show_no_activate(w.hwnd);
                    }
                    self.status_shown = true;
                }
                ok = true;
            }
            Some(Err(e)) => self.gpu_fail(e),
            None => {}
        }
        self.gpu_profile(t0, "status", backdrop.is_some());
        ok
    }

    fn gpu_render_dock(&mut self) -> bool {
        if !self.gpu_full() {
            return false;
        }
        let t0 = Instant::now();
        let Some(d) = self.dock.as_ref() else {
            return false;
        };
        let (pos, size, ui_need, plane_gen, glass_need) = (
            d.win.pos,
            d.win.size,
            d.ui_need,
            d.plane_gen,
            d.glass_need,
        );
        let (backdrop, _) = match self.gpu_backdrop(TARGET_DOCK, pos, size, None) {
            Ok(v) => v,
            Err(e) => {
                self.gpu_fail(e);
                return false;
            }
        };
        let gen = backdrop.as_ref().map(|b| b.gen).unwrap_or(0);
        if gen == plane_gen && !ui_need && !glass_need {
            return false;
        }
        // Pace dock paints at ~60 fps: the 8 ms tick advances the hover
        // springs twice per display frame, and repainting/uploading the whole
        // dock twice per frame was the main cost with Aurora enabled.
        if self
            .dock
            .as_ref()
            .is_some_and(|d| d.last_frame.elapsed() < Duration::from_millis(12))
        {
            return false;
        }
        let scale = self.scale;
        let tr = self.tr;
        let time = self.time;
        let corner = self.cfg.dock_corner.clamp(0.0, 32.0);
        let glass = self.cfg.glass;
        let material = self.cfg.dock_material;
        let refraction = self.cfg.refraction;
        let theme = self.theme.theme.clone();
        let (snap_left, snap_right) = (0.0f32, 0.0f32);
        let icon = self.dock_fit_icon;
        let dock_n = self.dock_len();
        let dock_pinned = self.dock_pinned_len().min(dock_n);
        let peek_hide = self
            .dock
            .as_ref()
            .map(|d| self.dock_peek_hide(d.anims.hide.value))
            .unwrap_or(0.0);
        let labels_visible = self
            .dock_hover_preview
            .as_ref()
            .is_none_or(|p| p.closing || p.parked);
        let Some((view, key)) = self.dock.as_ref().map(|d| {
            let hide = d.anims.hide.value.clamp(0.0, 1.0);
            let view = Self::dock_view(
                &self.cfg,
                &self.dock_icons,
                &self.dock_display_items,
                tr,
                scale,
                corner,
                time,
                icon,
                d,
                (snap_left, snap_right),
                peek_hide,
                labels_visible,
            );
            // The glass body is a pure function of the inputs in
            // `dock_glass_key` (never of the hover / press / bounce springs):
            // a key match means the cached glass layer is still right.
            let key = Self::dock_glass_key(
                backdrop.as_ref().map(|b| (b.gen, b.x, b.y, b.w, b.h)),
                pos,
                size,
                scale,
                corner,
                hide,
                glass,
                &self.cfg,
                &theme,
                time,
                icon,
                dock_pinned,
                dock_n,
            );
            (view, key)
        }) else {
            return false;
        };
        let sigma = blur_sigma(self.cfg.dock_blur, glass, scale);
        let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
        let (bw, bh, bk) = backdrop
            .as_ref()
            .map(|b| (b.bw, b.bh, b.bk))
            .unwrap_or((0, 0, 1.0));
        let surface_alpha = if backdrop.is_some() {
            GLASS_ALPHA
        } else {
            1.0
        };
        // The GPU glass shader takes the pixels from the textures; the plane
        // in the spec only carries its screen origin.
        let origin = backdrop.as_ref().map(|b| b.spec_plane());
        let specs = dock::glass_specs(
            &view,
            origin.as_ref(),
            None,
            bw,
            bh,
            bk,
            pos.0,
            pos.1,
            &theme,
            glass,
            material,
            refraction,
            surface_alpha,
            sharp,
        );
        // Only touch the UI layer when the dock UI actually changed; a
        // backdrop-only/glass-only refresh keeps the uploaded UI texture.
        let ui_dirty = ui_need;
        if ui_dirty {
            let Some(d) = self.dock.as_mut() else {
                return false;
            };
            d.win.ui_pix.data_mut().fill(0);
            dock::paint_ui(&mut d.win.ui_pix, &view, &theme, &mut self.text);
        }
        let painted = match self.gpu.as_mut() {
            Some(g) => g.render(
                TARGET_DOCK,
                self.dock.as_ref().map(|d| &d.win.ui_pix),
                None,
                ui_dirty,
                |gpu, w, glass, _| {
                    if w.glass_key != key {
                        gpu.clear(w.glass.rtv(), [0.0; 4]);
                        for spec in &specs {
                            match &backdrop {
                                Some(b) => glass.paint(
                                    gpu,
                                    &w.glass,
                                    spec,
                                    Some((&b.srv, b.w, b.h)),
                                    Some(&b.blurred),
                                )?,
                                None => glass.paint(gpu, &w.glass, spec, None, None)?,
                            }
                        }
                        w.glass_key = key;
                    }
                    Ok(false)
                },
            ),
            None => Err("gpu pipeline not running".to_string()),
        };
        let src = match painted {
            Ok(src) => src,
            Err(e) => {
                self.gpu_fail(e);
                return false;
            }
        };
        let mut ok = false;
        match self.dock.as_mut().map(|d| d.win.gpu_present(&src)) {
            Some(Ok(())) => {
                self.gpu_frame_presented(TARGET_DOCK, pos, size);
                if let Some(d) = self.dock.as_mut() {
                    d.plane_gen = gen;
                    if ui_dirty {
                        d.ui_need = false;
                    }
                    d.glass_need = false;
                    d.last_frame = Instant::now();
                }
                ok = true;
            }
            Some(Err(e)) => self.gpu_fail(e),
            None => {}
        }
        self.gpu_profile(t0, "dock", backdrop.is_some());
        ok
    }


}

// ---------------------------------------------------------------------------
// Desktop widgets (Atrium-style): desktop-layer windows painted on the GPU
// glass pipeline. They exist only while the full GPU path runs; on the CPU
// fallback pipeline (or multi-monitor / RG_NO_GPU desktops) they are torn down.
// ---------------------------------------------------------------------------

/// Target id of the first desktop widget slot.
const WIDGET_TARGET_BASE: usize = TARGET_DESKTOP_BASE;
/// Private un-blend tag for the Control Center's own backdrop capture; never
/// indexed into worker planes.
const TARGET_CC_UI: usize = 1001;
/// Message posted by the WinEvent hooks when the z-order should be rechecked.
const WM_DESK_RESTACK: u32 = WM_APP + 13;
/// Debounce between a restack request and the run.
const DESK_RESTACK_DELAY: Duration = Duration::from_millis(36);
/// Capture margin (logical px) around a desktop widget: the widgets have no
/// cast shadow, so the backdrop read stays small.
const DESK_MARGIN: f32 = 12.0;
/// Duration of the magnetic glide into a snapped cell.
const DESK_GLIDE_SECS: f32 = 0.16;
/// Duration of the connection light's settle flash after a drop.
const DESK_FLASH_SECS: f32 = 0.95;
/// `WM_MOUSELEAVE` (not generated by windows-rs 0.58 for this module).
const WM_MOUSELEAVE: u32 = 0x02A3;
/// Pause after a Show desktop transition: the shell settles late.
const DESK_RESTACK_SETTLE: Duration = Duration::from_millis(240);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DeskDragKind {
    Move,
    Resize,
    /// Press outside the top drag strip: only activates hit regions on release.
    Click,
}

#[derive(Clone)]
struct DeskDrag {
    kind: DeskDragKind,
    start_cursor: (i32, i32),
    start_pos: (i32, i32),
    active: bool,
}

/// Press on a file inside a DeskFiles shelf: after a small movement starts an
/// OLE drag of the file(s) out to Explorer / the desktop (move, not copy).
struct DeskFileDrag {
    idx: usize,
    paths: Vec<std::path::PathBuf>,
    start_cursor: (i32, i32),
    start_l: (f32, f32),
    shift: bool,
    ctrl: bool,
    active: bool,
}

/// Connection light of a widget: weights of the four sides (left, top,
/// right, bottom) and the overall strength.
#[derive(Clone, Copy, Default)]
struct DeskGlow {
    sides: [f32; 4],
    strength: f32,
}

/// Magnetic glide of a dropped widget into its snapped cell.
#[derive(Clone, Copy)]
struct DeskGlide {
    from: (i32, i32),
    to: (i32, i32),
    start: Instant,
}

/// One desktop widget window (one GPU target, one slot).
struct DeskWidgetState {
    /// Target id offset (`WIDGET_TARGET_BASE + slot`).
    slot: usize,
    /// Index into `cfg.widgets`.
    cfg: usize,
    kind: WidgetKind,
    size: WidgetSize,
    win: Win,
    /// Runtime content + editing state (its saved fields mirror `cfg.widgets[cfg].content`).
    content: WidgetContent,
    /// Hit regions of the last painted frame (content DIP).
    hits: Vec<WidgetHit>,
    ui_need: bool,
    ink: f32,
    plane_gen: u64,
    col: i32,
    row: i32,
    hidden: bool,
    shown: bool,
    pointer: Option<(f32, f32)>,
    pointer_hit: Option<usize>,
    in_corner: bool,
    drag: Option<DeskDrag>,
    /// When the widget's glass was last painted (throttles backdrop-driven
    /// repaints while the desktop behind it is animating).
    last_paint: Instant,
    /// Aurora glass clock for this widget: only advances while the pointer is
    /// hovering it, so its background stays still otherwise (UI data ticks
    /// reuse the cached glass frame).
    glass_time: f32,
    /// A hover frame is due to advance the glass clock; unlike `ui_need` this
    /// only repaints the glass layer and keeps the cached UI texture.
    glass_anim: bool,
    /// Connection light (snap preview while dragging).
    glow: DeskGlow,
    /// Settle flash after a drop: `(start, sides)`.
    flash: Option<(Instant, [f32; 4])>,
    /// Magnetic glide to the snapped cell after a drop.
    glide: Option<DeskGlide>,
    /// Pending click (logical point + shift + ctrl) of a press that has not
    /// become a drag yet.
    press: Option<(f32, f32, bool, bool)>,
}

#[derive(Default)]
struct DeskBtResult {
    seq: u64,
    read: bool,
    items: Vec<BluetoothBattery>,
    busy: bool,
}

type ShelfSnapshot = (Vec<ShelfItem>, HashMap<String, Vec<ShelfItem>>);

#[derive(Default)]
struct DeskShelfResult {
    seq: u64,
    items: Vec<ShelfItem>,
    /// Listings of folders selected by DeskFiles widgets (keyed by
    /// `shelf::folder_key`).
    folders: HashMap<String, Vec<ShelfItem>>,
    busy: bool,
}

/// Background data shared by the desktop widgets.
struct DeskSources {
    lunar: ChineseCalendar,
    weather: weather::WeatherSource,
    res: sysmon::ResourceMonitor,
    net: sysmon::NetworkMonitor,
    bt: Arc<Mutex<DeskBtResult>>,
    shelf: Arc<Mutex<DeskShelfResult>>,
    bt_seen: u64,
    shelf_seen: u64,
}

fn desk_city_label(name: &str, english: bool) -> String {
    if english {
        return name.to_string();
    }
    match name {
        "Beijing" => "北京",
        "Shanghai" => "上海",
        "Hong Kong" => "香港",
        "Taipei" => "台北",
        "Tokyo" => "东京",
        "Seoul" => "首尔",
        "Singapore" => "新加坡",
        "Bangkok" => "曼谷",
        "New Delhi" => "新德里",
        "Dubai" => "迪拜",
        "Moscow" => "莫斯科",
        "Istanbul" => "伊斯坦布尔",
        "Cairo" => "开罗",
        "Johannesburg" => "约翰内斯堡",
        "Berlin" => "柏林",
        "Paris" => "巴黎",
        "London" => "伦敦",
        "São Paulo" => "圣保罗",
        "New York" => "纽约",
        "Toronto" => "多伦多",
        "Chicago" => "芝加哥",
        "Denver" => "丹佛",
        "Los Angeles" => "洛杉矶",
        "Vancouver" => "温哥华",
        "Anchorage" => "安克雷奇",
        "Honolulu" => "檀香山",
        "Sydney" => "悉尼",
        "Melbourne" => "墨尔本",
        "Auckland" => "奥克兰",
        other => other,
    }
    .to_string()
}

/// A short fingerprint of the weather that changes whenever the face would
/// show something different.
fn weather_fp(w: &weather::Weather) -> String {
    let hours: Vec<String> = w
        .hours
        .iter()
        .map(|h| format!("{}:{}:{}:{}:{}", h.label, h.code, h.temp, h.event, h.day as u8))
        .collect();
    let days: Vec<String> = w
        .days
        .iter()
        .map(|d| format!("{}:{}:{}:{}", d.label, d.code, d.lo, d.hi))
        .collect();
    format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        w.ok,
        w.city,
        w.temp,
        w.hi,
        w.lo,
        w.code,
        w.day as u8,
        w.error,
        hours.join(","),
        days.join(","),
        w.utc_offset_seconds
    )
}

fn desk_bt_fp(items: &[BluetoothBattery]) -> Vec<(String, i32)> {
    items.iter().map(|b| (b.name.clone(), b.percent)).collect()
}

/// Locates the state index of a widget window.
fn desk_slot_of_window(desk: &[DeskWidgetState], hwnd: HWND) -> Option<usize> {
    desk.iter().position(|d| d.win.hwnd.0 == hwnd.0)
}

/// Byte offset of character index `ci` in `t`.
fn desk_byte_at(t: &str, ci: usize) -> usize {
    t.char_indices().nth(ci).map(|(b, _)| b).unwrap_or(t.len())
}

fn desk_char_count(t: &str) -> usize {
    t.chars().count()
}

impl App {
    // -- geometry -----------------------------------------------------------

    fn desk_phys_size(size: WidgetSize, scale: f32) -> (u32, u32) {
        (
            (size.width() * scale).round().max(32.0) as u32,
            (size.height() * scale).round().max(32.0) as u32,
        )
    }

    /// Physical pixels per logical DIP of the desktop widgets (monitor DPI 脳
    /// the widget size setting).
    fn widget_scale(&self) -> f32 {
        self.scale.max(0.1) * self.cfg.widget_scale.clamp(0.75, 1.30)
    }

    /// Corner radius (logical DIP) of the desktop widgets.
    fn widget_radius(&self) -> f32 {
        self.cfg.widget_corner.clamp(8.0, 32.0)
    }

    /// `(origin_x, origin_y, cols, rows)` of the desktop widget grid on the
    /// primary monitor's work area, in screen pixels / cells.
        fn desk_grid(&self) -> (i32, i32, i32, i32) {
            let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
            let wa = work_area_near(vx + vw / 2, vy + vh / 2);
            let mon = crate::sys::fullscreen::monitor_rect_at(vx + vw / 2, vy + vh / 2)
                .unwrap_or((wa.left, wa.top, wa.right, wa.bottom));
            let s = self.widget_scale();
            // Horizontal grid spans exactly the status bar width: left and
            // right insets both use the bar's 12 logical px margin so the
            // rightmost widget can align flush with the bar's right edge.
            let wl = (mon.2 - mon.0) as f32 / s;
            let hl = (wa.bottom - wa.top) as f32 / s;
            let cell_step = widgets::CELL + widgets::GAP;
            let cols = (((wl - 24.0 + widgets::GAP) / cell_step).floor() as i32)
                .clamp(1, 12);
        // Vertical grid: fixed top margin, user-adjustable distance from the
        // bottom edge of the work area.
        let bottom = self
            .cfg
            .widget_bottom
            .clamp(crate::config::WIDGET_BOTTOM_RANGE.0, crate::config::WIDGET_BOTTOM_RANGE.1);
        // Reserve space for the floating top status bar when enabled so the
        // widget grid starts below it instead of overlapping.
        let top_reserve = if self.cfg.top_bar {
            status_bar::TOPBAR_H + 12.0
        } else {
            0.0
        };
        let rows =
            (((hl - widgets::MARGIN - bottom - top_reserve + widgets::GAP) / cell_step).floor()
                as i32)
                .clamp(1, 12);
            let m = (widgets::MARGIN * s).round() as i32;
            let edge_x = (12.0 * self.scale.max(0.1)).round() as i32;
            let (mut ox, mut oy) = (
                mon.0 + edge_x,
                wa.top + m + (top_reserve * s).round() as i32,
            );
        // Diagnostic: place the grid elsewhere (`RG_DESK_ORIGIN=x,y`, logical DIP).
        if let Some(v) = std::env::var_os("RG_DESK_ORIGIN") {
            let v = v.to_string_lossy().to_string();
            if let Some((x, y)) = v.split_once(',') {
                if let (Ok(x), Ok(y)) = (x.trim().parse::<f32>(), y.trim().parse::<f32>()) {
                    let sc = self.scale.max(0.1);
                    ox = (x * sc).round() as i32;
                    oy = (y * sc).round() as i32;
                }
            }
        }
            (ox, oy, cols, rows)
        }

        /// Horizontal grid step so `cols` columns span from `ox` to exactly
        /// the status bar's right edge (monitor right minus 12 logical px).
        fn desk_hstep(&self, ox: i32, cols: i32) -> f32 {
            let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
            let mon = crate::sys::fullscreen::monitor_rect_at(vx + vw / 2, vy + vh / 2)
                .unwrap_or((vx, vy, vx + vw, vy + vh));
            let right = mon.2 as f32 - 12.0 * self.scale.max(0.1);
            let cell = widgets::CELL * self.widget_scale();
            if cols > 1 {
                ((right - ox as f32 - cell) / (cols - 1) as f32).max(cell)
            } else {
                cell
            }
        }

    fn desk_in_corner(&self, idx: usize, lx: f32, ly: f32) -> bool {
        let st = &self.desk[idx];
        let choices = WidgetSize::ALL.iter().filter(|s| st.kind.supports(**s)).count();
        if choices <= 1 {
            return false;
        }
        lx >= st.size.width() - 26.0 && ly >= st.size.height() - 26.0
    }

    // -- lifecycle ----------------------------------------------------------

    fn ensure_desk_helpers(&mut self) {
        if !self.desk_sentinel.0.is_null() {
            return;
        }
        let inst = win::module_instance();
        let mk = |ex: WINDOW_EX_STYLE, title: &str, x: i32, y: i32| -> HWND {
            let t = crate::sys::to_wide(title);
            unsafe {
                let h = CreateWindowExW(
                    ex,
                    STACK_HELPER_CLASS,
                    PCWSTR(t.as_ptr()),
                    WS_POPUP,
                    x,
                    y,
                    1,
                    1,
                    None,
                    None,
                    inst,
                    None,
                )
                .unwrap_or_default();
                if !h.0.is_null() {
                    let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
                    let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                }
                h
            }
        };
        // The sentinel sits at the very bottom of the non-topmost band: Show
        // desktop raises the desktop host above it, which is how the plan
        // recognises Win+D.
        let sentinel = mk(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            "Glass Home Z Sentinel",
            0,
            0,
        );
        let floor = mk(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST,
            "Glass Home Topmost Floor",
            -32000,
            -32000,
        );
        self.desk_sentinel = sentinel;
        self.desk_floor = floor;
        stacking::pin_sentinel_bottom(sentinel);
        stacking::park_topmost_floor(floor);
        if sentinel.0.is_null() || floor.0.is_null() {
            crate::log_info!("desktop widgets: stack helper windows could not be created");
        }
    }

    /// Ensures the stacking helpers and the WinEvent hook that drives the
    /// desktop-level z-order are installed (shared by desktop widgets and a
    /// non-topmost Dock).
    fn ensure_stacking_hooks(&mut self) {
        self.ensure_desk_helpers();
        if self.desk_hooks.is_empty() && !self.owner.0.is_null() {
            self.desk_hooks = stacking::install_hooks(self.owner.0 as isize, WM_DESK_RESTACK);
        }
    }

    fn ensure_desk_sources(&mut self) {
        if self.desk_sources.is_some() {
            return;
        }
        let ws = weather::WeatherSource::new();
        ws.set_english(!self.tr.zh);
        self.desk_sources = Some(DeskSources {
            lunar: ChineseCalendar::new(),
            weather: ws,
            res: sysmon::ResourceMonitor::new(),
            net: sysmon::NetworkMonitor::new(),
            bt: Arc::new(Mutex::new(DeskBtResult::default())),
            shelf: Arc::new(Mutex::new(DeskShelfResult::default())),
            bt_seen: 0,
            shelf_seen: 0,
        });
        self.desk_last_bt = Instant::now() - Duration::from_secs(3600);
        self.desk_last_shelf = Instant::now() - Duration::from_secs(3600);
        self.ensure_stacking_hooks();
    }

    /// Creates the widget windows the current configuration asks for. Called
    /// once at startup (and after a DPI change, when every window is rebuilt).
    fn ensure_desktop_widgets(&mut self) {
        if !self.cfg.widgets_on
            || !self.gpu_full()
            || (self.cfg.widgets.is_empty() && self.cfg.dock_pinned.is_empty())
        {
            return;
        }
        self.ensure_desk_helpers();
        self.ensure_desk_sources();
        if self.desk_last_sec.is_none() {
            // Seed the world before the first frame paints (clock, battery,
            // resources) so the widgets never flash placeholder zeros.
            self.desk_refresh_world();
            self.desk_last_sec = Some(Instant::now());
        }
        let mut created = false;
        for i in 0..self.cfg.widgets.len() {
            if self.desk.iter().any(|d| d.cfg == i) {
                continue;
            }
            if self.desk.len() + self.dock_pins.len() >= widgets::MAX_WIDGETS {
                break;
            }
            let Some(slot) = (0..widgets::MAX_WIDGETS).find(|s| {
                !self.desk.iter().any(|d| d.slot == *s)
                    && !self.dock_pins.iter().any(|d| d.slot == *s)
            }) else {
                break;
            };
            let (kind, size, content) = {
                let w = &self.cfg.widgets[i];
                (w.kind, w.size, w.content.clone())
            };
            let (w, h) = Self::desk_phys_size(size, self.widget_scale());
            let title = crate::sys::to_wide("Glass Home Widget");
            let Some((hwnd, win)) = self.create_widget(
                WIDGET_TARGET_BASE + slot,
                DESKTOP_WIDGET_CLASS,
                PCWSTR(title.as_ptr()),
                WINDOW_EX_STYLE(0),
                w,
                h,
            ) else {
                continue;
            };
            let _ = hwnd;
            self.desk.push(DeskWidgetState {
                slot,
                cfg: i,
                kind,
                size,
                win,
                content,
                hits: Vec::new(),
                ui_need: true,
                ink: 0.0,
                plane_gen: 0,
                col: 0,
                row: 0,
                hidden: false,
                shown: false,
                pointer: None,
                pointer_hit: None,
                in_corner: false,
                drag: None,
                last_paint: Instant::now() - Duration::from_secs(1),
                glass_time: 0.0,
                glass_anim: false,
                glow: DeskGlow::default(),
                flash: None,
                glide: None,
                press: None,
            });
            created = true;
        }
        // Dock-pinned widgets: small glass bubbles above the dock bar.
        for i in 0..self.cfg.dock_pinned.len() {
            if self.dock_pins.iter().any(|d| d.cfg == i) {
                continue;
            }
            if self.desk.len() + self.dock_pins.len() >= widgets::MAX_WIDGETS {
                break;
            }
            let Some(slot) = (0..widgets::MAX_WIDGETS).find(|s| {
                !self.desk.iter().any(|d| d.slot == *s)
                    && !self.dock_pins.iter().any(|d| d.slot == *s)
            }) else {
                break;
            };
            let (kind, size, content) = {
                let w = &self.cfg.dock_pinned[i];
                (w.kind, w.size, w.content.clone())
            };
            let ((w, h), _) = self.pin_dims(kind);
            let title = crate::sys::to_wide("Glass Home Dock Widget");
            let Some((hwnd, win)) = self.create_widget(
                WIDGET_TARGET_BASE + slot,
                DESKTOP_WIDGET_CLASS,
                PCWSTR(title.as_ptr()),
                WINDOW_EX_STYLE(0),
                w,
                h,
            ) else {
                continue;
            };
            let _ = hwnd;
            self.dock_pins.push(DeskWidgetState {
                slot,
                cfg: i,
                kind,
                size,
                win,
                content,
                hits: Vec::new(),
                ui_need: true,
                ink: 0.0,
                plane_gen: 0,
                col: 0,
                row: 0,
                hidden: false,
                shown: false,
                pointer: None,
                pointer_hit: None,
                in_corner: false,
                drag: None,
                last_paint: Instant::now() - Duration::from_secs(1),
                glass_time: 0.0,
                glass_anim: false,
                glow: DeskGlow::default(),
                flash: None,
                glide: None,
                press: None,
            });
            created = true;
        }
        if created {
            self.layout_desk();
            self.layout_dock_pins();
            self.update_targets();
            self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
            for i in 0..self.desk.len() {
                let slot = self.desk[i].slot;
                self.render_desktop_widget(slot);
            }
            for i in 0..self.dock_pins.len() {
                let slot = self.dock_pins[i].slot;
                self.render_pinned_widget(slot);
            }
            crate::log_info!(
                "desktop widgets: {} on the desktop layer, {} pinned to the dock",
                self.desk.len(),
                self.dock_pins.len()
            );
        }
    }

    /// Destroys every desktop widget window (config untouched).
    fn teardown_desktop_widgets(&mut self, drop_sources: bool) {
        if self.desk.is_empty() && self.dock_pins.is_empty() && !drop_sources {
            return;
        }
        self.desk_end_edit_all();
        self.desk_destroy_edit_host();
        self.dock_arm = None;
        self.pin_hint_hide();
        if let Some(g) = self.gpu.as_ref() {
            g.set_desk_paused(false);
        }
        let mut states: Vec<DeskWidgetState> = std::mem::take(&mut self.desk);
        states.append(&mut std::mem::take(&mut self.dock_pins));
        let mut targets = Vec::new();
        for st in states {
            let hwnd = st.win.hwnd;
            targets.push(st.slot);
            win::hide_window(hwnd);
            drop(st);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        if let Some(g) = self.gpu.as_mut() {
            for slot in targets {
                g.detach(WIDGET_TARGET_BASE + slot);
            }
        }
        if drop_sources {
            self.desk_sources = None;
            stacking::uninstall_hooks(&mut self.desk_hooks);
            for h in [self.desk_sentinel, self.desk_floor] {
                if !h.0.is_null() {
                    unsafe {
                        let _ = DestroyWindow(h);
                    }
                }
            }
            self.desk_sentinel = HWND::default();
            self.desk_floor = HWND::default();
            self.desk_show_desktop = false;
        }
        self.desk_world.media = None;
        self.desk_world.shelf = None;
        self.desk_world.shelf_folders.clear();
        self.desk_world.shelf_read = false;
        self.desk_world.bluetooth.clear();
        self.desk_world.bluetooth_read = false;
        self.update_targets();
    }

    /// Refits every widget onto the current grid and moves its window.
    fn layout_desk(&mut self) {
        let (ox, oy, cols, rows) = self.desk_grid();
        let s = self.widget_scale();
        let mut slots: Vec<widgets::WidgetGridSlot> = self
            .cfg
            .widgets
            .iter()
            .map(|w| widgets::WidgetGridSlot {
                size: w.size,
                saved_col: w.col,
                saved_row: w.row,
                ..Default::default()
            })
            .collect();
        widgets::refit_grid(&mut slots, cols, rows);
        let hstep = self.desk_hstep(ox, cols);
        let vstep = (widgets::CELL + widgets::GAP) * s;
        for st in &mut self.desk {
            let Some(slot) = slots.get(st.cfg) else { continue };
            st.col = slot.col;
            st.row = slot.row;
            st.hidden = slot.overflow_hidden;
            let x = ox + (slot.col as f32 * hstep).round() as i32;
            let y = oy + (slot.row as f32 * vstep).round() as i32;
            let (w, h) = st.win.size;
            if st.hidden {
                if st.shown {
                    win::hide_window(st.win.hwnd);
                    st.shown = false;
                }
                continue;
            }
            if st.glide.is_some() {
                // A gliding widget keeps its animated position; the glide
                // stepper in the tick carries it to (x, y).
                continue;
            }
            if !st.shown {
                st.win.pos = (x, y);
                win::resize_window(st.win.hwnd, x, y, w as i32, h as i32, None);
                win::show_no_activate(st.win.hwnd);
                st.shown = true;
                st.ui_need = true;
            } else if st.win.pos != (x, y) {
                st.win.pos = (x, y);
                win::move_window(st.win.hwnd, x, y, None);
                st.ui_need = true;
            }
        }
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
    }

    /// Rebuilds every widget window at the current DPI scale.
    fn desk_rebuild_for_scale(&mut self) {
        if self.desk.is_empty() && self.dock_pins.is_empty() {
            return;
        }
        for i in 0..self.desk.len() {
            let (cfg_idx, content) = (self.desk[i].cfg, self.desk[i].content.clone());
            if let Some(c) = self.cfg.widgets.get_mut(cfg_idx) {
                c.content = content;
            }
        }
        for i in 0..self.dock_pins.len() {
            let (cfg_idx, content) = (self.dock_pins[i].cfg, self.dock_pins[i].content.clone());
            if let Some(c) = self.cfg.dock_pinned.get_mut(cfg_idx) {
                c.content = content;
            }
        }
        self.teardown_desktop_widgets(false);
        self.ensure_desktop_widgets();
    }

    /// Applies the widget settings (shown / size / corner): resizes the
    /// windows and repaints every widget.
    fn desk_apply_settings(&mut self) {
        if !self.gpu_full() {
            return;
        }
        if !self.cfg.widgets_on {
            if !self.desk.is_empty() || !self.dock_pins.is_empty() {
                self.teardown_desktop_widgets(true);
            }
            // Recycle component shares the "desktop widgets" visibility rule.
            win::hide_window(self.card.hwnd);
            return;
        }
        if self.desk.is_empty() && self.dock_pins.is_empty() {
            self.ensure_desktop_widgets();
            if self.desk.is_empty() && self.dock_pins.is_empty() {
                return;
            }
        }
        let ws = self.widget_scale();
        for i in 0..self.desk.len() {
            let (w, h) = Self::desk_phys_size(self.desk[i].size, ws);
            if self.desk[i].win.size != (w, h) {
                let keep = self.desk[i].win.pos;
                if self.desk[i].win.resize(w, h) {
                    self.desk[i].win.pos = keep;
                    let hwnd = self.desk[i].win.hwnd;
                    win::resize_window(hwnd, keep.0, keep.1, w as i32, h as i32, None);
                }
            }
            self.desk[i].ui_need = true;
        }
        self.layout_desk();
        self.layout_dock_pins();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        for i in 0..self.desk.len() {
            self.desk[i].ui_need = true;
            let s = self.desk[i].slot;
            self.render_desktop_widget(s);
        }
        for i in 0..self.dock_pins.len() {
            self.dock_pins[i].ui_need = true;
            let s = self.dock_pins[i].slot;
            self.render_pinned_widget(s);
        }
    }

    // -- content bookkeeping ------------------------------------------------

    /// Writes the runtime content back into the saved configuration.
    fn desk_store(&mut self, idx: usize) {
        let (cfg_idx, content) = (self.desk[idx].cfg, self.desk[idx].content.clone());
        if let Some(c) = self.cfg.widgets.get_mut(cfg_idx) {
            c.content = content;
        }
        self.cfg_dirty_at = Some(Instant::now());
    }

    fn desk_has(&self, kind: WidgetKind) -> bool {
        self.desk.iter().any(|d| d.kind == kind) || self.dock_pins.iter().any(|d| d.kind == kind)
    }

    fn desk_mark(&mut self, kind: WidgetKind, cond: bool) {
        if !cond {
            return;
        }
        for d in self.desk.iter_mut().chain(self.dock_pins.iter_mut()) {
            if d.kind == kind {
                d.ui_need = true;
            }
        }
    }

    fn desk_all_shelf_pins(&self) -> Vec<ShelfPin> {
        let mut out: Vec<ShelfPin> = Vec::new();
        for d in self.desk.iter().chain(self.dock_pins.iter()) {
            if matches!(d.kind, WidgetKind::DeskFiles | WidgetKind::DeskApps) {
                for p in &d.content.pins {
                    if !out.contains(p) {
                        out.push(p.clone());
                    }
                }
            }
        }
        out
    }

    /// Folders explicitly chosen by file-organization widgets, deduplicated by
    /// their canonical key.
    fn desk_shelf_folders(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        let mut add = |folder: &str| {
            let folder = folder.trim();
            if folder.is_empty() {
                return;
            }
            let key = shelf::folder_key(folder);
            if !keys.contains(&key) {
                keys.push(key);
                out.push(folder.to_string());
            }
        };
        for cfg in self.cfg.widgets.iter().chain(self.cfg.dock_pinned.iter()) {
            if cfg.kind == WidgetKind::DeskFiles {
                add(&cfg.content.folder);
            }
        }
        for d in self.desk.iter().chain(self.dock_pins.iter()) {
            if d.kind == WidgetKind::DeskFiles {
                add(&d.content.folder);
            }
        }
        out
    }

    /// Sample content per widget kind for the console gallery previews: the
    /// live content of an existing widget of that kind, else the default.
    fn gallery_contents(&self) -> [WidgetContent; crate::render::gallery::KINDS] {
        std::array::from_fn(|i| {
            let kind = WidgetKind::ALL[i];
            self.desk
                .iter()
                .chain(self.dock_pins.iter())
                .find(|d| d.kind == kind)
                .map(|d| d.content.clone())
                .or_else(|| {
                    self.cfg
                        .widgets
                        .iter()
                        .chain(self.cfg.dock_pinned.iter())
                        .find(|w| w.kind == kind)
                        .map(|w| w.content.clone())
                })
                .unwrap_or_default()
        })
    }

    // -- rendering ----------------------------------------------------------

    /// Renders one desktop widget: glass body (the app's own glass style) plus
    /// its face painted with the ink polarity measured under it.
    fn render_desktop_widget(&mut self, slot: usize) {
        if !self.gpu_full() {
            return;
        }
        let Some(idx) = self.desk.iter().position(|d| d.slot == slot) else {
            return;
        };
        if self.desk[idx].hidden {
            return;
        }
        let target = WIDGET_TARGET_BASE + slot;
        let (pos, size) = (self.desk[idx].win.pos, self.desk[idx].win.size);
        let scale = self.widget_scale();
        let kind = self.desk[idx].kind;
        let w_size = self.desk[idx].size;
        if kind == WidgetKind::Photos {
            let st = &mut self.desk[idx];
            if photos::ensure_image(&mut st.content, size.0, size.1) {
                st.ui_need = true;
            }
        }
        // Ink band: the widget's content area (inset 8 physical px).
        let pad = (8.0 * scale).round();
        let band = [
            pos.0 as f32 + pad,
            pos.1 as f32 + pad,
            pos.0 as f32 + size.0 as f32 - pad,
            pos.1 as f32 + size.1 as f32 - pad,
        ];
        let (backdrop, ink) = match self.gpu_backdrop(target, pos, size, Some((band, None))) {
            Ok(v) => v,
            Err(e) => {
                self.gpu_fail(e);
                return;
            }
        };
        // Ink polarity with a small deadband so a backdrop hovering around the
        // threshold does not flip the text between dark and white every frame.
        let k_raw = ink[0];
        let k_prev = self.desk[idx].ink;
        let k = if (k_raw - k_prev).abs() > 0.10 { k_raw } else { k_prev };
        let pal = Pal::for_ink(k);
        let pal_changed = (k - k_prev).abs() > 0.001;
        // The UI layer only needs a repaint when its content changed or the
        // ink polarity flipped; a backdrop-only update reuses the uploaded UI
        // texture instead of re-rasterising the whole widget every frame.
        let ui_dirty_needed = self.desk[idx].ui_need || pal_changed;
        let mut ui_painted = false;
        let mut keep_ui = false;
        let has_last = self
            .gpu
            .as_ref()
            .and_then(|g| g.widgets[target].as_ref())
            .is_some_and(|w| w.has_last());
        let dragging = self.desk[idx].drag.as_ref().is_some_and(|d| d.active);
        // Connection light (snap preview / settle flash) goes on the fx layer.
        let (glow_sides, glow_strength, glow_rim) = self.desk_glow_frame(idx);
        // Until a plane of the new geometry is published keep the last
        // presented frame instead of flashing the fallback (only when the UI
        // and window size did not change).
        let reuse = backdrop.is_none() && has_last && !ui_dirty_needed;
        // The glass animation clock only advances while hovered; otherwise it
        // stays frozen so per-second UI ticks hit the cached glass texture.
        let now_t = Instant::now();
        let hovered = self.desk[idx].pointer.is_some();
        let glass_time = {
            let st = &mut self.desk[idx];
            if hovered {
                let dt = now_t
                    .saturating_duration_since(st.last_paint)
                    .as_secs_f32()
                    .clamp(0.0, 0.05);
                st.glass_time += dt;
            }
            st.glass_time
        };
        let glass_key = Self::widget_glass_key(
            backdrop.as_ref().map(|b| (b.gen, b.x, b.y, b.w, b.h)),
            pos,
            size,
            scale,
            self.widget_radius(),
            self.cfg.widget_material,
            &self.cfg,
            &self.theme.theme,
            glass_time,
        );
        let painted = if reuse {
            let has_fx = self.desk_pix_glow(idx, glow_sides, glow_strength, glow_rim);
            let fx = if has_fx { Some(&self.desk[idx].win.pix) } else { None };
            self.gpu
                .as_mut()
                .map(|g| g.render(target, None, fx, false, |gpu, w, _, u| Ok(w.reuse_last(gpu, u))))
        } else {
            if ui_dirty_needed {
                let st = &mut self.desk[idx];
                let mut old = std::mem::replace(&mut st.win.ui_pix, Pixmap::new(1, 1).unwrap());
                // The face paints over a fresh transparent layer (the previous
                // frame's UI must never show through, or hands and caret
                // trails would accumulate).
                old.data_mut().fill(0);
                let mut c = Canvas::new(old, &mut self.text, scale);
                c.now_ms = self.time as f64 * 1000.0;
                faces::paint_widget(
                    &mut c,
                    kind,
                    w_size,
                    &mut st.content,
                    &self.desk_world,
                    &pal,
                    &mut st.hits,
                );
                keep_ui = c.frame_wanted;
                st.win.ui_pix = c.finish();
                ui_painted = true;
            }
            let has_fx = self.desk_pix_glow(idx, glow_sides, glow_strength, glow_rim);
            let sigma = blur_sigma(self.cfg.widget_blur, self.cfg.glass, scale);
            let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
            let (bw, bh, bk) = backdrop.as_ref().map(|b| (b.bw, b.bh, b.bk)).unwrap_or((0, 0, 1.0));
            let origin = backdrop.as_ref().map(|b| b.spec_plane());
            let spec = Self::aux_glass_spec(
                size.0 as f32,
                size.1 as f32,
                pos,
                scale,
                self.widget_radius(),
                origin.as_ref(),
                None,
                bw,
                bh,
                bk,
                sharp,
                self.cfg.widget_material,
                &self.cfg,
                &self.theme.theme,
                glass_time,
                if backdrop.is_some() { GLASS_ALPHA } else { 1.0 },
            );
            let ui = &self.desk[idx].win.ui_pix;
            let fx = if has_fx { Some(&self.desk[idx].win.pix) } else { None };
            self.gpu.as_mut().map(|g| {
                g.render(target, Some(ui), fx, ui_dirty_needed, |gpu, w, glass, _| {
                    if w.glass_key != glass_key {
                        gpu.clear(w.glass.rtv(), [0.0; 4]);
                        if let Some(spec) = &spec {
                            match &backdrop {
                                Some(b) => glass.paint(
                                    gpu,
                                    &w.glass,
                                    spec,
                                    Some((&b.srv, b.w, b.h)),
                                    Some(&b.blurred),
                                )?,
                                None => glass.paint(gpu, &w.glass, spec, None, None)?,
                            }
                        }
                        w.glass_key = glass_key;
                    }
                    Ok(false)
                })
            })
        };
        let src = match painted {
            Some(Ok(src)) => src,
            Some(Err(e)) => {
                self.gpu_fail(e);
                return;
            }
            None => return,
        };
        let gen = backdrop.as_ref().map(|b| b.gen).unwrap_or(0);
        match self.desk[idx].win.gpu_present(&src) {
            Ok(()) => {
                self.gpu_frame_presented(target, pos, size);
                let st = &mut self.desk[idx];
                st.plane_gen = gen;
                st.ink = k;
                st.last_paint = Instant::now();
                st.glass_anim = false;
                if ui_painted {
                    // Content animations may ask for the next frame; during a
                    // drag the cached UI stays put until the drag ends.
                    st.ui_need = keep_ui && !dragging;
                }
            }
            Err(e) => self.gpu_fail(e),
        }
    }

    /// The backdrop of a desktop widget target was just republished: repaint
    /// right away, on the same frame as the recycle card (the grab thread
    /// already only notifies us when the pixels under the widget changed).
    fn gpu_render_desk_widget(&mut self, target: usize) {
        if let Some(slot) = target.checked_sub(WIDGET_TARGET_BASE) {
            if let Some(d) = self.desk.iter_mut().find(|d| d.slot == slot) {
                // The drag loop renders the dragged widget itself (with the
                // throttled live grab); never repaint it twice per frame.
                if d.drag.as_ref().is_some_and(|dr| dr.active) {
                    d.ui_need = true;
                    return;
                }
                self.render_desktop_widget(slot);
            } else if let Some(d) = self.dock_pins.iter_mut().find(|d| d.slot == slot) {
                if d.drag.as_ref().is_some_and(|dr| dr.active) {
                    d.ui_need = true;
                    return;
                }
                self.render_pinned_widget(slot);
            }
        }
    }

    // ------------------------------------------------------------------
    // Widgets snapped onto the dock (circular / capsule glass bubbles)
    // ------------------------------------------------------------------

    /// Physical and logical size of a dock-attached bubble for `kind`.
    fn pin_dims(&self, kind: WidgetKind) -> ((u32, u32), (f32, f32)) {
        let (wl, hl) = widgets::dock_face::dock_size(kind, self.dock_fit_icon);
        let s = self.scale.max(0.1);
        let w = (wl * s).round().max(16.0) as u32;
        let h = (hl * s).round().max(16.0) as u32;
        ((w, h), (wl, hl))
    }

    /// Whether the dock bar is on screen (pinned bubbles follow it).
    fn dock_pins_visible(&self) -> bool {
        self.dock
            .as_ref()
            .is_some_and(|d| !d.closing && d.anims.hide.value < 0.92)
    }

    /// While a fullscreen app is open the Dock enters the topmost band only so
    /// it can be revealed above that app. Pinned bubbles must follow the same
    /// rule: topmost only while the Dock is actually being held open, and
    /// explicitly demoted otherwise so a bubble can never stay above the
    /// fullscreen app after the Dock slides away.
    fn dock_fs_pins_revealed(&self) -> bool {
        self.dock
            .as_ref()
            .is_some_and(|d| !d.closing && d.pointer_in && d.anims.hide.value < 0.5)
    }

    fn pin_band_z(&self) -> HWND {
        if self.cfg.dock_topmost {
            win::Z_TOPMOST
        } else if self.dock_layer_topmost() {
            if self.dock_fs_pins_revealed() {
                win::Z_TOPMOST
            } else {
                win::Z_NOTOPMOST
            }
        } else {
            win::Z_NOTOPMOST
        }
    }

    fn pin_z(&self) -> Option<HWND> {
        if self.cfg.dock_topmost {
            Some(win::Z_TOPMOST)
        } else if self.dock_layer_topmost() {
            Some(self.pin_band_z())
        } else {
            // Non-topmost bubbles are lowered onto the desktop layer by the
            // restacker; moving them must not raise them to the top of the
            // non-topmost band.
            None
        }
    }

    /// Moves/resizes a pinned bubble window without activating it.
    fn place_pin_window(
        st: &mut DeskWidgetState,
        px: i32,
        py: i32,
        w: u32,
        h: u32,
        z: Option<HWND>,
        show: bool,
    ) -> bool {
        let hwnd = st.win.hwnd;
        let mut changed = false;
        if st.win.size != (w, h) {
            if !st.win.resize(w, h) {
                return false;
            }
            st.win.pos = (px, py);
            win::resize_window(hwnd, px, py, w as i32, h as i32, z);
            changed = true;
        } else if st.win.pos != (px, py) {
            st.win.pos = (px, py);
            win::move_window(hwnd, px, py, z);
            changed = true;
        }
        if show && !st.shown {
            win::show_no_activate(hwnd);
            st.shown = true;
            changed = true;
        }
        if changed {
            st.ui_need = true;
        }
        changed
    }

    /// Target `(x, y, w, h)` of every pinned bubble for the current dock
    /// geometry and each widget's `dock_side`: -1 = left row, 0 = top row,
    /// 1 = right row.
    fn pin_targets(&self) -> Option<Vec<(i32, i32, u32, u32)>> {
        self.pin_layout_for(None, None, None).map(|l| l.pins)
    }

    /// Effective snap side of the recycle widget for the current frame: while
    /// it is being dragged the live preview side wins (0 = no snap preview).
    fn card_effective_side(&self) -> i8 {
        if self.dragging.is_some() {
            // Keep the previous slot reserved while dragging (like a pinned
            // bubble), switching only once a new snap side is previewed.
            self.card_preview.unwrap_or(self.cfg.card_snap)
        } else {
            self.cfg.card_snap
        }
    }

    /// Layout of the pinned bubbles, optionally with one extra bubble appended
    /// (`extra`) and/or one existing bubble moved to another side (`moved`).
    /// Entries `0..dock_pins.len()` stay aligned with `self.dock_pins`; an
    /// `extra` bubble is the last entry. When the recycle bubble is snapped
    /// above the dock it joins the top row at the left end and reserves its
    /// slot there; `card` carries its target rect.
    fn pin_layout_for(
        &self,
        extra: Option<(WidgetKind, i8)>,
        moved: Option<(usize, i8)>,
        cursor_x: Option<f32>,
    ) -> Option<PinLayout> {
        let (dx, dy, dw, dh) = self.dock_body_rect()?;
        let s = self.scale.max(0.1);
        let gap = 10.0 * s;
        // The top row (including a lone widget / the recycle bubble) is
        // centred over the whole dock capsule, not just the app-icon zone.
        let bar_cx = dx + dw * 0.5;
        let mut items: Vec<(WidgetKind, i8)> = Vec::with_capacity(self.dock_pins.len() + 1);
        for (i, st) in self.dock_pins.iter().enumerate() {
            let mut side = self
                .cfg
                .dock_pinned
                .get(st.cfg)
                .map(|c| c.dock_side.signum())
                .unwrap_or(0);
            if let Some((mi, ms)) = moved {
                if mi == i {
                    side = ms.clamp(-1, 1);
                }
            }
            items.push((st.kind, side));
        }
        if let Some((kind, side)) = extra {
            items.push((kind, side.clamp(-1, 1)));
        }
        let sizes: Vec<(u32, u32)> = items.iter().map(|&(k, _)| self.pin_dims(k).0).collect();
        let card_side = self.card_effective_side();
        let card_top = card_side == 2 && self.dock.is_some();
        let (cw, ch) = self.bin_bubble_px();
        // Top row, centred over the dock's main app zone; the recycle bubble
        // (when above the dock) takes the leftmost slot.
        let mut top_w = 0.0f32;
        let mut top_n = 0usize;
        if card_top {
            top_w += cw as f32;
            top_n += 1;
        }
        for (i, &(_, side)) in items.iter().enumerate() {
            if side == 0 {
                top_w += sizes[i].0 as f32;
                top_n += 1;
            }
        }
        let mut card_rect = None;
        let mut out: Vec<(i32, i32, u32, u32)> = vec![(0, 0, 0, 0); items.len()];
        if top_n > 0 {
            top_w += gap * (top_n - 1) as f32;
            let mut x = bar_cx - top_w * 0.5;
            if card_top {
                card_rect = Some((
                    x.round() as i32,
                    (dy - ch as f32 - gap).round() as i32,
                    cw,
                    ch,
                ));
                x += cw as f32 + gap;
            }
            for (i, &(_, side)) in items.iter().enumerate() {
                if side != 0 {
                    continue;
                }
                let (w, h) = sizes[i];
                out[i] = (
                    x.round() as i32,
                    (dy - h as f32 - gap).round() as i32,
                    w,
                    h,
                );
                x += w as f32 + gap;
            }
        }
        // Side rows: anchored to the dock and growing outward. A moved/extra
        // bubble is inserted at the slot nearest the cursor x (so dropping it
        // right of the recycle bubble puts it outside the recycle bubble).
        // The recycle bubble itself sits at its saved rank among the side
        // pins (`card_side_before` pins between it and the dock).
        let moved_idx = moved.map(|(mi, ms)| (mi, ms.clamp(-1, 1))).filter(|(_, ms)| *ms != 0);
        let extra_idx = extra.map(|_| items.len().saturating_sub(1));
        let mut card_rank = self.cfg.card_side_before as usize;
        if let Some((mi, ms)) = moved_idx {
            if mi < items.len() {
                let old_side = self
                    .dock_pins
                    .get(mi)
                    .and_then(|st| self.cfg.dock_pinned.get(st.cfg))
                    .map(|w| w.dock_side.signum())
                    .unwrap_or(0);
                if old_side == ms {
                    // Same side: keep the card's relative rank after the
                    // dragged pin is removed from before it.
                    let before = (0..mi)
                        .filter(|&j| {
                            self.dock_pins
                                .get(j)
                                .and_then(|st| self.cfg.dock_pinned.get(st.cfg))
                                .map(|w| w.dock_side.signum())
                                .unwrap_or(0)
                                == ms
                        })
                        .count();
                    if before < card_rank {
                        card_rank = card_rank.saturating_sub(1);
                    }
                }
            }
        }
        if self.dragging.is_some() && !card_top && (card_side == -1 || card_side == 1) {
            // While dragging the recycle bubble itself, preview its target at
            // the outer end of that side row.
            card_rank = usize::MAX;
        }
        let mut left = dx - gap;
        let mut right = dx + dw + gap;
        let cy_mid = dy + dh * 0.5;
        let mut left_entries: Vec<Option<usize>> = Vec::new();
        let mut right_entries: Vec<Option<usize>> = Vec::new();
        for side_val in [-1i8, 1i8] {
            let mut pins: Vec<usize> = Vec::new();
            for (i, &(_, side)) in items.iter().enumerate() {
                if side == 0 || moved_idx.is_some_and(|(mi, _)| mi == i) {
                    continue;
                }
                if (side < 0) == (side_val < 0) {
                    pins.push(i);
                }
            }
            let insert_pin = moved_idx
                .and_then(|(mi, ms)| (ms == side_val && mi < items.len()).then_some(mi))
                .or_else(|| {
                    extra_idx.and_then(|ei| {
                        items
                            .get(ei)
                            .is_some_and(|x| x.1 == side_val)
                            .then_some(ei)
                    })
                });
            let mut entries: Vec<Option<usize>> = pins.into_iter().map(Some).collect();
            if card_side == side_val && !card_top && self.dock.is_some() {
                let pos = card_rank.min(entries.len());
                entries.insert(pos, None);
            }
            if let Some(pi) = insert_pin {
                let k = match cursor_x {
                    Some(cx) => {
                        let mut pos = if side_val < 0 {
                            dx - gap
                        } else {
                            dx + dw + gap
                        };
                        let mut centers: Vec<f32> = Vec::with_capacity(entries.len());
                        for &e in &entries {
                            let w = match e {
                                Some(i) => sizes[i].0 as f32,
                                None => cw as f32,
                            };
                            let center = if side_val < 0 {
                                pos - w * 0.5
                            } else {
                                pos + w * 0.5
                            };
                            centers.push(center);
                            pos += if side_val < 0 { -(w + gap) } else { w + gap };
                        }
                        if side_val < 0 {
                            centers.iter().filter(|&&c| c > cx).count()
                        } else {
                            centers.iter().filter(|&&c| c < cx).count()
                        }
                    }
                    None => entries.len(),
                }
                .min(entries.len());
                entries.insert(k, Some(pi));
            }
            for &entry in &entries {
                if side_val < 0 {
                    if let Some(i) = entry {
                        let (w, h) = sizes[i];
                        let x = left - w as f32;
                        left = x - gap;
                        let o = &mut out[i];
                        o.0 = x.round() as i32;
                        o.1 = (cy_mid - h as f32 * 0.5).round() as i32;
                        o.2 = w;
                        o.3 = h;
                    } else {
                        let x = left - cw as f32;
                        left = x - gap;
                        card_rect = Some((
                            x.round() as i32,
                            (cy_mid - ch as f32 * 0.5).round() as i32,
                            cw,
                            ch,
                        ));
                    }
                } else if let Some(i) = entry {
                    let (w, h) = sizes[i];
                    let x = right;
                    right = x + w as f32 + gap;
                    let o = &mut out[i];
                    o.0 = x.round() as i32;
                    o.1 = (cy_mid - h as f32 * 0.5).round() as i32;
                    o.2 = w;
                    o.3 = h;
                } else {
                    let x = right;
                    right = x + cw as f32 + gap;
                    card_rect = Some((
                        x.round() as i32,
                        (cy_mid - ch as f32 * 0.5).round() as i32,
                        cw,
                        ch,
                    ));
                }
            }
            if side_val < 0 {
                left_entries = entries;
            } else {
                right_entries = entries;
            }
        }
        Some(PinLayout {
            pins: out,
            card: card_rect,
            left_entries,
            right_entries,
        })
    }

    /// Hides the glowing landing-zone outline (if it is showing).
    fn pin_hint_hide(&mut self) {
        if let Some(w) = self.pin_hint.as_ref() {
            if self.pin_hint_on {
                win::hide_window(w.hwnd);
            }
        }
        self.pin_hint_on = false;
    }

    /// Shows (or moves) the glowing landing-zone outline at `rect`, the
    /// bubble-sized slot a dragged widget of `kind` would snap into.
    fn show_pin_hint(&mut self, kind: WidgetKind, rect: (i32, i32, u32, u32)) {
        let s = self.scale.max(0.1);
        let margin = 10.0f32; // logical DIP
        let (wl, hl) = widgets::dock_face::dock_size(kind, self.dock_fit_icon);
        let wl_px = ((wl + 2.0 * margin) * s).round().max(24.0) as u32;
        let hl_px = ((hl + 2.0 * margin) * s).round().max(24.0) as u32;
        let x = rect.0 - (margin * s).round() as i32;
        let y = rect.1 - (margin * s).round() as i32;
        if self.pin_hint.as_ref().is_none_or(|w| w.size != (wl_px, hl_px)) {
            if let Some(old) = self.pin_hint.take() {
                let h = old.hwnd;
                win::hide_window(h);
                drop(old);
                unsafe {
                    let _ = DestroyWindow(h);
                }
            }
            let title = crate::sys::to_wide("Glass Home Snap Hint");
            let ptr: *mut App = self;
            let Some(hwnd) = win::create_layered_window(
                HINT_CLASS,
                PCWSTR(title.as_ptr()),
                WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                wl_px as i32,
                hl_px as i32,
                ptr.cast(),
            ) else {
                return;
            };
            let Some(win) = Win::attach(hwnd, wl_px, hl_px) else {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return;
            };
            self.pin_hint = Some(win);
            self.pin_hint_on = false;
        }
        let accent_from = self.theme.theme.accent.from;
        let accent_to = self.theme.theme.accent.to;
        let z = if self.cfg.dock_topmost {
            Some(win::Z_TOPMOST)
        } else {
            Some(win::Z_NOTOPMOST)
        };
        let Some(w) = self.pin_hint.as_mut() else {
            return;
        };
        let w_log = wl_px as f32 / s;
        let h_log = hl_px as f32 / s;
        let radius = hl * 0.5 + margin;
        // Only a single glowing ring around the landing slot (no filled
        // placeholder, no side indicators).
        w.pix.data_mut().fill(0);
        widgets::glow::paint_connection_glow(
            &mut w.pix,
            w_log,
            h_log,
            radius,
            [1.0; 4],
            0.0,
            0.72,
            accent_from,
            accent_to,
        );
        win::move_window(w.hwnd, x, y, z);
        w.pos = (x, y);
        if !self.pin_hint_on {
            win::show_no_activate(w.hwnd);
            self.pin_hint_on = true;
        }
        let _ = w.present();
    }

    /// Moves the pinned bubbles (except a `dragged` one) to the positions they
    /// will occupy once the dragged widget/bubble lands, so the glowing target
    /// slot is left empty. Returns true when any bubble actually moved.
    fn apply_pin_preview(
        &mut self,
        extra: Option<(WidgetKind, i8)>,
        moved: Option<(usize, i8)>,
        dragged: Option<usize>,
        cursor_x: Option<f32>,
    ) -> bool {
        let Some(layout) = self.pin_layout_for(extra, moved, cursor_x) else {
            return false;
        };
        let targets = layout.pins;
        let card_target = layout.card;
        let z = self.pin_z();
        // The periodic Dock-follow layout must not resurrect bubbles while the
        // Control Center has faded/hidden the desktop components.
        let allow_show = !self.cc_hidden;
        let mut changed = false;
        for (i, st) in self.dock_pins.iter_mut().enumerate() {
            if dragged == Some(i) || st.glide.is_some() {
                continue;
            }
            let Some(&(px, py, w, h)) = targets.get(i) else { continue };
            if w == 0 {
                continue;
            }
            changed |= Self::place_pin_window(st, px, py, w, h, z, allow_show);
        }
        // The recycle bubble participates in the same preview: when another
        // widget is dragged toward the Dock the card slides outward/inward
        // with the layout instead of being overlapped (unless the card itself
        // is the one being dragged).
        if self.dragging.is_none() {
            changed |= self.place_card_window(card_target);
        }
        changed
    }

    fn restore_pin_layout(&mut self) {
        let moved = self.layout_dock_pins();
        self.layout_dock_group();
        if moved {
            self.update_targets();
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
        }
    }

    /// Refreshes the landing-zone outline and the live reflow preview for a
    /// dragged desktop widget (`dragged = None` means a new pin for `kind`) or
    /// pinned bubble (`dragged = Some(index into dock_pins)`); hides and
    /// restores when not armed.
    fn update_pin_hint(&mut self, kind: WidgetKind, arm: Option<i8>, dragged: Option<usize>) {
        let Some(side) = arm else {
            self.pin_hint_hide();
            if self.pin_preview {
                self.pin_preview = false;
                self.restore_pin_layout();
            }
            return;
        };
        // Side rows use the pointer x to choose the insertion slot (so a
        // bubble dropped right of the recycle bubble lands outside it).
        let cursor_x = if side == 0 {
            None
        } else {
            Some(win::cursor_pos().0 as f32)
        };
        let (target, extra, moved) = match dragged {
            Some(idx) => (
                self.pin_layout_for(None, Some((idx, side)), cursor_x)
                    .and_then(|l| l.pins.get(idx).copied()),
                None,
                Some((idx, side)),
            ),
            None => {
                let slot = self.dock_pins.len();
                (
                    self.pin_layout_for(Some((kind, side)), None, cursor_x)
                        .and_then(|l| l.pins.get(slot).copied()),
                    Some((kind, side)),
                    None,
                )
            }
        };
        if self.apply_pin_preview(extra, moved, dragged, cursor_x) {
            self.update_targets();
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
        }
        self.pin_preview = true;
        match target {
            Some(rect) if rect.2 > 0 => self.show_pin_hint(kind, rect),
            _ => self.pin_hint_hide(),
        }
    }

    /// Moves the pinned bubble at `from` to position `to` in the shared order
    /// and keeps `cfg.dock_pinned` / every `cfg` index in sync. Returns the
    /// dragged bubble's new index.
    fn reorder_dock_pin(&mut self, from: usize, to: usize) -> usize {
        let n = self.dock_pins.len();
        if from >= n || to >= n || from == to {
            return from;
        }
        let st = self.dock_pins.remove(from);
        self.dock_pins.insert(to, st);
        let mut old: Vec<Option<WidgetCfg>> = std::mem::take(&mut self.cfg.dock_pinned)
            .into_iter()
            .map(Some)
            .collect();
        let mut new = Vec::with_capacity(old.len());
        for (new_i, st) in self.dock_pins.iter_mut().enumerate() {
            let old_i = st.cfg;
            if let Some(w) = old.get_mut(old_i).and_then(|slot| slot.take()) {
                st.cfg = new_i;
                new.push(w);
            }
        }
        for w in old.into_iter().flatten() {
            new.push(w);
        }
        self.cfg.dock_pinned = new;
        to
    }

    /// Applies the cursor-determined entry order of one side row: reorders
    /// `dock_pins` + `cfg.dock_pinned` so the pins appear in `entries` order
    /// and updates `card_side_before` when the recycle bubble (`None`) is in
    /// the sequence. Returns the dragged pin's new index.
    fn apply_side_entries(&mut self, entries: &[Option<usize>], moved_old_idx: usize) -> usize {
        let n = self.dock_pins.len();
        let desired: Vec<usize> = entries
            .iter()
            .filter_map(|e| *e)
            .filter(|&i| i < n)
            .collect();
        if desired.is_empty() {
            return moved_old_idx;
        }
        if entries.iter().any(|e| e.is_none()) {
            let before = entries.iter().take_while(|e| e.is_some()).count();
            self.cfg.card_side_before = before.min(u16::MAX as usize) as u16;
        }
        let target: Vec<bool> = (0..n).map(|i| desired.contains(&i)).collect();
        let mut order: Vec<usize> = Vec::with_capacity(n);
        let mut di = 0usize;
        let mut oi = 0usize;
        for pos in 0..n {
            if target[pos] {
                order.push(desired[di]);
                di += 1;
            } else {
                while oi < n && target[oi] {
                    oi += 1;
                }
                order.push(oi);
                oi += 1;
            }
        }
        let mut old_pins: Vec<Option<DeskWidgetState>> =
            self.dock_pins.drain(..).map(Some).collect();
        let mut old_cfgs: Vec<Option<WidgetCfg>> =
            self.cfg.dock_pinned.drain(..).map(Some).collect();
        let mut new_pins = Vec::with_capacity(n);
        let mut new_cfgs = Vec::with_capacity(old_cfgs.len());
        for (new_i, &old_i) in order.iter().enumerate() {
            let Some(mut st) = old_pins.get_mut(old_i).and_then(|o| o.take()) else {
                continue;
            };
            let ci = st.cfg;
            if let Some(w) = old_cfgs.get_mut(ci).and_then(|o| o.take()) {
                st.cfg = new_i;
                new_cfgs.push(w);
                new_pins.push(st);
            }
        }
        for w in old_cfgs.into_iter().flatten() {
            new_cfgs.push(w);
        }
        self.cfg.dock_pinned = new_cfgs;
        self.dock_pins = new_pins;
        order
            .iter()
            .position(|&oi| oi == moved_old_idx)
            .unwrap_or(moved_old_idx)
    }

    /// Target position of the `idx`-th pinned bubble.
    fn pin_slot_pos(&self, idx: usize) -> Option<(i32, i32)> {
        let targets = self.pin_targets()?;
        targets.get(idx).map(|&(x, y, _, _)| (x, y))
    }

    /// Lays the pinned bubbles out according to their dock sides, following
    /// the dock as it moves, hides or changes size. Returns true when any
    /// window moved, resized or changed visibility.
    fn layout_dock_pins(&mut self) -> bool {
        // While the Control Center has faded/hidden the desktop components,
        // keep Dock-pinned bubbles hidden and don't let the periodic layout
        // resurrect them.
        let visible = self.dock_pins_visible() && !self.cc_hidden;
        let targets = if visible {
            self.pin_targets()
        } else {
            None
        };
        let z = self.pin_z();
        let mut changed = false;
        if let Some(targets) = targets {
            for (i, st) in self.dock_pins.iter_mut().enumerate() {
                let Some(&(px, py, w, h)) = targets.get(i) else { continue };
                if w == 0 {
                    continue;
                }
                if st.drag.is_some() || st.glide.is_some() {
                    continue;
                }
                changed |= Self::place_pin_window(st, px, py, w, h, z, visible);
            }
        } else {
            for st in &mut self.dock_pins {
                if st.shown {
                    win::hide_window(st.win.hwnd);
                    st.shown = false;
                    changed = true;
                }
            }
        }
        // Keep the snapped recycle bubble in sync with the pin layout (it is
        // outermost in a side row, so adding/removing side bubbles can shift
        // it; resizing during preview is handled by `apply_pin_preview`).
        if !self.pin_preview && self.cfg.card_snap != 0 {
            changed |= self.layout_dock_group();
        }
        if changed && !self.cfg.dock_topmost {
            self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        }
        changed
    }

    /// Paints the connection light into a pinned bubble's fx pixmap.
    fn pin_pix_glow(
        &mut self,
        idx: usize,
        sides: [f32; 4],
        strength: f32,
        rim: f32,
        wl: f32,
        hl: f32,
    ) -> bool {
        if strength <= 0.004 {
            return false;
        }
        let accent_from = self.theme.theme.accent.from;
        let accent_to = self.theme.theme.accent.to;
        let pix = &mut self.dock_pins[idx].win.pix;
        pix.data_mut().fill(0);
        widgets::glow::paint_connection_glow(
            pix,
            wl,
            hl,
            hl * 0.5,
            sides,
            rim,
            strength,
            accent_from,
            accent_to,
        );
        true
    }

    fn pin_glow_frame(&self, idx: usize) -> ([f32; 4], f32, f32) {
        let st = &self.dock_pins[idx];
        if let Some((t0, sides)) = st.flash {
            let p = t0.elapsed().as_secs_f32() / DESK_FLASH_SECS;
            if p < 1.0 {
                let k = (1.0 - p).powf(1.8) * 0.72;
                return (sides, k.clamp(0.0, 1.0), 0.0);
            }
            return ([0.0; 4], 0.0, 0.0);
        }
        if st.glow.strength > 0.004 {
            return (st.glow.sides, st.glow.strength.clamp(0.0, 1.0), 0.0);
        }
        ([0.0; 4], 0.0, 0.0)
    }

    /// Renders one dock-attached bubble: the bubble takes the app's own glass
    /// with a fully rounded radius (a circle, or a capsule for music) and the
    /// widget's compact dock face.
    fn render_pinned_widget(&mut self, slot: usize) {
        if !self.gpu_full() {
            return;
        }
        let Some(idx) = self.dock_pins.iter().position(|d| d.slot == slot) else {
            return;
        };
        if !self.dock_pins[idx].shown {
            return;
        }
        let target = WIDGET_TARGET_BASE + slot;
        let (pos, size) = (self.dock_pins[idx].win.pos, self.dock_pins[idx].win.size);
        let scale = self.scale.max(0.1);
        let kind = self.dock_pins[idx].kind;
        let (_, (wl, hl)) = self.pin_dims(kind);
        if kind == WidgetKind::Photos {
            let st = &mut self.dock_pins[idx];
            if photos::ensure_image(&mut st.content, size.0, size.1) {
                st.ui_need = true;
            }
        }
        let pad = (8.0 * scale).round();
        let band = [
            pos.0 as f32 + pad,
            pos.1 as f32 + pad,
            pos.0 as f32 + size.0 as f32 - pad,
            pos.1 as f32 + size.1 as f32 - pad,
        ];
        let (backdrop, ink) = match self.gpu_backdrop(target, pos, size, Some((band, None))) {
            Ok(v) => v,
            Err(e) => {
                self.gpu_fail(e);
                return;
            }
        };
        let k_raw = ink[0];
        let k_prev = self.dock_pins[idx].ink;
        let k = if (k_raw - k_prev).abs() > 0.10 { k_raw } else { k_prev };
        let pal = Pal::for_ink(k);
        let pal_changed = (k - k_prev).abs() > 0.001;
        let ui_dirty_needed = self.dock_pins[idx].ui_need || pal_changed;
        let mut ui_painted = false;
        let mut keep_ui = false;
        let has_last = self
            .gpu
            .as_ref()
            .and_then(|g| g.widgets[target].as_ref())
            .is_some_and(|w| w.has_last());
        let dragging = self.dock_pins[idx].drag.as_ref().is_some_and(|d| d.active);
        let (glow_sides, glow_strength, glow_rim) = self.pin_glow_frame(idx);
        let reuse = backdrop.is_none() && has_last && !ui_dirty_needed;
        let now_t = Instant::now();
        let hovered = self.dock_pins[idx].pointer.is_some();
        let glass_time = {
            let st = &mut self.dock_pins[idx];
            if hovered {
                let dt = now_t
                    .saturating_duration_since(st.last_paint)
                    .as_secs_f32()
                    .clamp(0.0, 0.05);
                st.glass_time += dt;
            }
            st.glass_time
        };
        let glass_key = Self::widget_glass_key(
            backdrop.as_ref().map(|b| (b.gen, b.x, b.y, b.w, b.h)),
            pos,
            size,
            scale,
            hl * 0.5,
            self.cfg.widget_material,
            &self.cfg,
            &self.theme.theme,
            glass_time,
        );
        let painted = if reuse {
            let has_fx = self.pin_pix_glow(idx, glow_sides, glow_strength, glow_rim, wl, hl);
            let fx = if has_fx { Some(&self.dock_pins[idx].win.pix) } else { None };
            self.gpu
                .as_mut()
                .map(|g| g.render(target, None, fx, false, |gpu, w, _, u| Ok(w.reuse_last(gpu, u))))
        } else {
            if ui_dirty_needed {
                let st = &mut self.dock_pins[idx];
                let mut old = std::mem::replace(&mut st.win.ui_pix, Pixmap::new(1, 1).unwrap());
                old.data_mut().fill(0);
                let mut c = Canvas::new(old, &mut self.text, scale);
                c.now_ms = self.time as f64 * 1000.0;
                widgets::dock_face::paint_docked(
                    &mut c,
                    kind,
                    wl,
                    hl,
                    &mut st.content,
                    &self.desk_world,
                    &pal,
                );
                keep_ui = c.frame_wanted;
                st.win.ui_pix = c.finish();
                ui_painted = true;
            }
            let has_fx = self.pin_pix_glow(idx, glow_sides, glow_strength, glow_rim, wl, hl);
            let sigma = blur_sigma(self.cfg.widget_blur, self.cfg.glass, scale);
            let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
            let (bw, bh, bk) = backdrop.as_ref().map(|b| (b.bw, b.bh, b.bk)).unwrap_or((0, 0, 1.0));
            let origin = backdrop.as_ref().map(|b| b.spec_plane());
            let spec = Self::aux_glass_spec(
                size.0 as f32,
                size.1 as f32,
                pos,
                scale,
                hl * 0.5,
                origin.as_ref(),
                None,
                bw,
                bh,
                bk,
                sharp,
                self.cfg.widget_material,
                &self.cfg,
                &self.theme.theme,
                glass_time,
                if backdrop.is_some() { GLASS_ALPHA } else { 1.0 },
            );
            let ui = &self.dock_pins[idx].win.ui_pix;
            let fx = if has_fx { Some(&self.dock_pins[idx].win.pix) } else { None };
            self.gpu.as_mut().map(|g| {
                g.render(target, Some(ui), fx, ui_dirty_needed, |gpu, w, glass, _| {
                    if w.glass_key != glass_key {
                        gpu.clear(w.glass.rtv(), [0.0; 4]);
                        if let Some(spec) = &spec {
                            match &backdrop {
                                Some(b) => glass.paint(
                                    gpu,
                                    &w.glass,
                                    spec,
                                    Some((&b.srv, b.w, b.h)),
                                    Some(&b.blurred),
                                )?,
                                None => glass.paint(gpu, &w.glass, spec, None, None)?,
                            }
                        }
                        w.glass_key = glass_key;
                    }
                    Ok(false)
                })
            })
        };
        let src = match painted {
            Some(Ok(src)) => src,
            Some(Err(e)) => {
                self.gpu_fail(e);
                return;
            }
            None => return,
        };
        let gen = backdrop.as_ref().map(|b| b.gen).unwrap_or(0);
        match self.dock_pins[idx].win.gpu_present(&src) {
            Ok(()) => {
                self.gpu_frame_presented(target, pos, size);
                let st = &mut self.dock_pins[idx];
                st.plane_gen = gen;
                st.ink = k;
                st.last_paint = Instant::now();
                st.glass_anim = false;
                if ui_painted {
                    st.ui_need = keep_ui && !dragging;
                }
            }
            Err(e) => self.gpu_fail(e),
        }
    }

    /// Where a dragged widget / bubble would snap to if released at `cursor`:
    /// `None` outside the dock's attach zone, `Some(-1)` beside the left end,
    /// `Some(1)` beside the right end, `Some(0)` in the row above the main bar.
    fn dock_arm_zone(&self, cursor: (i32, i32)) -> Option<i8> {
        if !self.dock_pins_visible() {
            return None;
        }
        let (dx, dy, dw, dh) = self.dock_body_rect()?;
        let s = self.scale.max(0.1);
        // Generous side margin: it must also cover the slot a *new* side bubble
        // would occupy beyond the outermost existing side bubble.
        let ex = 160.0 * s;
        let above = 110.0 * s;
        let below = 28.0 * s;
        let (cx, cy) = (cursor.0 as f32, cursor.1 as f32);
        // The attach zone grows to include everything already attached around
        // the dock (side bubbles, top row, recycle card). Otherwise dropping a
        // new bubble at the outer end of an existing side row would fall
        // outside the zone and cancel the snap.
        let (mut left_edge, mut right_edge) = (dx, dx + dw);
        if let Some(layout) = self.pin_layout_for(None, None, None) {
            for &(x, _y, w, _h) in &layout.pins {
                if w == 0 {
                    continue;
                }
                left_edge = left_edge.min(x as f32);
                right_edge = right_edge.max((x + w as i32) as f32);
            }
            if let Some((x, _y, w, _h)) = layout.card {
                left_edge = left_edge.min(x as f32);
                right_edge = right_edge.max((x + w as i32) as f32);
            }
        }
        if (self.cfg.card_snap == -1 || self.cfg.card_snap == 1) && self.dock.is_some() {
            let (cx0, _cy, cw, _ch) = self.card_glass_rect();
            if self.cfg.card_snap < 0 {
                left_edge = left_edge.min(cx0);
            } else {
                right_edge = right_edge.max(cx0 + cw);
            }
        }
        if cx < left_edge - ex || cx > right_edge + ex || cy < dy - above || cy > dy + dh + below {
            return None;
        }
        // Horizontally outside the bar always means the corresponding side
        // row (at any height inside the attach zone) — previously side rows
        // only armed inside the bar's narrow vertical band, so a bubble
        // dragged straight left from the top row was treated as "above" and
        // could not be moved to the left side.
        if cx < dx {
            return Some(-1);
        }
        if cx > dx + dw {
            return Some(1);
        }
        Some(0)
    }

    /// Turns the dock's attach highlight on/off (and which side is lit);
    /// returns true when it changed.
    fn set_dock_arm(&mut self, arm: Option<i8>) -> bool {
        if self.dock_arm == arm {
            return false;
        }
        self.dock_arm = arm;
        true
    }

    /// Moves the desktop widget at `idx` (index into `self.desk`) onto the dock
    /// at `side` (-1 left, 0 above, 1 right).
    fn pin_desktop_widget(&mut self, idx: usize, side: i8) {
        if idx >= self.desk.len() || !self.gpu_full() {
            return;
        }
        self.desk_end_edit_all();
        let cfg_i = self.desk[idx].cfg;
        if cfg_i >= self.cfg.widgets.len() {
            return;
        }
        let mut w = self.cfg.widgets.remove(cfg_i);
        w.content = self.desk[idx].content.clone();
        w.dock_side = side.clamp(-1, 1);
        let pin_i = self.cfg.dock_pinned.len();
        self.cfg.dock_pinned.push(w);
        for d in &mut self.desk {
            if d.cfg > cfg_i {
                d.cfg -= 1;
            }
        }
        let mut st = self.desk.remove(idx);
        st.cfg = pin_i;
        st.pointer = None;
        st.pointer_hit = None;
        st.in_corner = false;
        st.drag = None;
        st.press = None;
        st.glow = DeskGlow::default();
        st.glide = None;
        let now = Instant::now();
        st.ui_need = true;
        let ((bw_, bh_), _) = self.pin_dims(st.kind);
        let cx = st.win.pos.0 as f32 + st.win.size.0 as f32 * 0.5;
        let cy = st.win.pos.1 as f32 + st.win.size.1 as f32 * 0.5;
        let from = (
            (cx - bw_ as f32 * 0.5).round() as i32,
            (cy - bh_ as f32 * 0.5).round() as i32,
        );
        let z = self.pin_z();
        Self::place_pin_window(&mut st, from.0, from.1, bw_, bh_, z, true);
        self.dock_pins.push(st);
        let new_i = self.dock_pins.len() - 1;
        if let Some(to) = self.pin_slot_pos(new_i) {
            let from = self.dock_pins[new_i].win.pos;
            let max = (260.0 * self.scale) as i32;
            if from != to && (from.0 - to.0).abs().max((from.1 - to.1).abs()) <= max {
                self.dock_pins[new_i].glide = Some(DeskGlide { from, to, start: now });
            }
        }
        self.dock_arm = None;
        if let Some(g) = self.gpu.as_ref() {
            g.set_desk_paused(false);
        }
        self.dock_flash = None;
        self.cfg_dirty_at = Some(now);
        self.layout_dock_pins();
        self.layout_desk();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        self.desk_restack_at = Some(now + DESK_RESTACK_DELAY);
        for i in 0..self.desk.len() {
            self.desk[i].ui_need = true;
            let s = self.desk[i].slot;
            self.render_desktop_widget(s);
        }
        let slot = self.dock_pins[new_i].slot;
        self.render_pinned_widget(slot);
        crate::log_info!("desktop widgets: {} pinned to the dock", self.dock_pins[new_i].kind.id());
    }

    /// Moves the dock-pinned widget at `idx` (index into `self.dock_pins`)
    /// back onto the desktop grid.
    fn unpin_pinned_widget(&mut self, idx: usize) {
        if idx >= self.dock_pins.len() || !self.gpu_full() {
            return;
        }
        let cfg_i = self.dock_pins[idx].cfg;
        if cfg_i >= self.cfg.dock_pinned.len() {
            return;
        }
        let mut w = self.cfg.dock_pinned.remove(cfg_i);
        w.content = self.dock_pins[idx].content.clone();
        let size = w.size;
        let ws = self.widget_scale();
        let (dw, dh) = Self::desk_phys_size(size, ws);
        let (ox, oy, cols, rows) = self.desk_grid();
        let hstep = self.desk_hstep(ox, cols);
        let vstep = (widgets::CELL + widgets::GAP) * ws;
        let cx = self.dock_pins[idx].win.pos.0 as f32 + self.dock_pins[idx].win.size.0 as f32 * 0.5;
        let cy = self.dock_pins[idx].win.pos.1 as f32 + self.dock_pins[idx].win.size.1 as f32 * 0.5;
        let col = (((cx - dw as f32 * 0.5) - ox as f32) / hstep).round() as i32;
        let row = (((cy - dh as f32 * 0.5) - oy as f32) / vstep).round() as i32;
        w.col = col.clamp(0, (cols - size.cols()).max(0));
        w.row = row.clamp(0, (rows - size.rows()).max(0));
        w.dock_side = 0;
        let new_cfg = self.cfg.widgets.len();
        self.cfg.widgets.push(w);
        for d in &mut self.dock_pins {
            if d.cfg > cfg_i {
                d.cfg -= 1;
            }
        }
        let mut st = self.dock_pins.remove(idx);
        st.cfg = new_cfg;
        st.size = size;
        st.glow = DeskGlow::default();
        st.flash = None;
        st.drag = None;
        st.press = None;
        st.pointer = None;
        st.pointer_hit = None;
        st.in_corner = false;
        st.hidden = false;
        st.glide = None;
        st.ui_need = true;
        let now = Instant::now();
        // Swap the bubble window back to the widget's desktop size around the
        // same centre, then let `layout_desk` refit it onto the grid.
        let from = (
            (cx - dw as f32 * 0.5).round() as i32,
            (cy - dh as f32 * 0.5).round() as i32,
        );
        let hwnd = st.win.hwnd;
        if st.win.resize(dw, dh) {
            st.win.pos = from;
            win::resize_window(hwnd, from.0, from.1, dw as i32, dh as i32, None);
            win::move_window(hwnd, from.0, from.1, Some(win::Z_NOTOPMOST));
        }
        st.shown = true;
        self.desk.push(st);
        let new_i = self.desk.len() - 1;
        self.layout_desk();
        // Glide from where it was dropped into its grid cell.
        let to = self.desk[new_i].win.pos;
        let max = (2.5 * hstep.max(vstep)) as i32;
        if !self.desk[new_i].hidden
            && from != to
            && (from.0 - to.0).abs().max((from.1 - to.1).abs()) <= max
        {
            self.desk[new_i].win.pos = from;
            self.desk[new_i].glide = Some(DeskGlide { from, to, start: now });
            win::move_window(hwnd, from.0, from.1, Some(win::Z_NOTOPMOST));
        }
        self.dock_arm = None;
        if let Some(g) = self.gpu.as_ref() {
            g.set_desk_paused(false);
        }
        self.cfg_dirty_at = Some(now);
        self.layout_dock_pins();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        self.desk_restack_at = Some(now + DESK_RESTACK_DELAY);
        for i in 0..self.desk.len() {
            self.desk[i].ui_need = true;
            let s = self.desk[i].slot;
            self.render_desktop_widget(s);
        }
        for i in 0..self.dock_pins.len() {
            self.dock_pins[i].ui_need = true;
            let s = self.dock_pins[i].slot;
            self.render_pinned_widget(s);
        }
        crate::log_info!("desktop widgets: {} moved back to the desktop", self.desk[new_i].kind.id());
    }

    /// Removes the dock-pinned widget at `idx` (index into `self.dock_pins`).
    fn remove_pinned_widget(&mut self, idx: usize) {
        if idx >= self.dock_pins.len() {
            return;
        }
        let cfg_i = self.dock_pins[idx].cfg;
        if cfg_i < self.cfg.dock_pinned.len() {
            self.cfg.dock_pinned.remove(cfg_i);
        }
        for d in &mut self.dock_pins {
            if d.cfg > cfg_i {
                d.cfg -= 1;
            }
        }
        let st = self.dock_pins.remove(idx);
        let hwnd = st.win.hwnd;
        let slot = st.slot;
        win::hide_window(hwnd);
        drop(st);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        if let Some(g) = self.gpu.as_mut() {
            g.detach(WIDGET_TARGET_BASE + slot);
        }
        self.cfg_dirty_at = Some(Instant::now());
        if self.desk.is_empty() && self.dock_pins.is_empty() {
            self.teardown_desktop_widgets(true);
            return;
        }
        self.layout_dock_pins();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        for i in 0..self.dock_pins.len() {
            self.dock_pins[i].ui_need = true;
            let s = self.dock_pins[i].slot;
            self.render_pinned_widget(s);
        }
    }

    fn pin_click(&mut self, idx: usize) {
        if idx >= self.dock_pins.len() {
            return;
        }
        let kind = self.dock_pins[idx].kind;
        if kind == WidgetKind::Music {
            self.desk_music_action(0);
        }
        let now = Instant::now();
        let st = &mut self.dock_pins[idx];
        st.flash = Some((now, [1.0; 4]));
        st.ui_need = true;
        let slot = st.slot;
        self.render_pinned_widget(slot);
        if kind == WidgetKind::Weather {
            self.desk_last_sec = None;
        }
    }

    fn on_pin_mouse(&mut self, idx: usize, msg: u32, wp: WPARAM, lp: LPARAM) {
        if idx >= self.dock_pins.len() {
            return;
        }
        let _ = (wp, lp);
        let hwnd = self.dock_pins[idx].win.hwnd;
        match msg {
            WM_MOUSEMOVE => {
                if self.dock_pins[idx].drag.is_some() {
                    self.pin_drag_move(idx);
                    return;
                }
                unsafe {
                    use windows::Win32::UI::Input::KeyboardAndMouse as km;
                    let mut tr = km::TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<km::TRACKMOUSEEVENT>() as u32,
                        dwFlags: km::TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = km::TrackMouseEvent(&mut tr);
                }
                // Hovering a pinned bubble starts its live glass animation.
                let st = &mut self.dock_pins[idx];
                if st.pointer.is_none() {
                    st.pointer = Some((0.0, 0.0));
                    st.ui_need = true;
                }
                let hand = st.kind == WidgetKind::Music;
                win::set_pointer_cursor(if hand { 1 } else { 0 });
            }
            WM_MOUSELEAVE => {
                if self.dock_pins[idx].drag.is_some() {
                    return;
                }
                let st = &mut self.dock_pins[idx];
                if st.pointer.take().is_some() {
                    st.ui_need = true;
                }
                st.glass_anim = false;
                win::set_pointer_cursor(0);
            }
            WM_LBUTTONDOWN => {
                let (scx, scy) = win::cursor_pos();
                let st = &mut self.dock_pins[idx];
                st.drag = Some(DeskDrag {
                    kind: DeskDragKind::Move,
                    start_cursor: (scx, scy),
                    start_pos: st.win.pos,
                    active: false,
                });
                unsafe {
                    SetCapture(hwnd);
                }
            }
            WM_LBUTTONUP => {
                let drag = self.dock_pins[idx].drag.take();
                if drag.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                if let Some(d) = drag {
                    if d.active {
                        self.pin_finish_drag(idx, d);
                    } else {
                        self.pin_click(idx);
                    }
                }
            }
            WM_RBUTTONUP => {
                if let Some(d) = self.dock_pins[idx].drag.take() {
                    if d.active {
                        self.pin_finish_drag(idx, d);
                        return;
                    }
                }
                let slot = self.dock_pins[idx].slot;
                self.show_pin_menu(slot);
            }
            WM_CAPTURECHANGED => {
                if let Some(d) = self.dock_pins[idx].drag.take() {
                    if d.active {
                        self.pin_finish_drag(idx, d);
                    } else {
                        let st = &mut self.dock_pins[idx];
                        st.glow = DeskGlow::default();
                        st.ui_need = true;
                        let slot = st.slot;
                        self.render_pinned_widget(slot);
                    }
                }
            }
            _ => {}
        }
    }

    fn pin_drag_move(&mut self, mut idx: usize) {
        let Some(d) = self.dock_pins[idx].drag.clone() else { return };
        if d.kind != DeskDragKind::Move {
            return;
        }
        let (scx, scy) = win::cursor_pos();
        let (dx, dy) = (scx - d.start_cursor.0, scy - d.start_cursor.1);
        let active = d.active || dx.abs() + dy.abs() >= 4;
        if !active {
            return;
        }
        let kind = self.dock_pins[idx].kind;
        let (nx, ny) = (d.start_pos.0 + dx, d.start_pos.1 + dy);
        let z = self.pin_z();
        let (hwnd, slot, target, size, moved) = {
            let st = &mut self.dock_pins[idx];
            if let Some(dd) = st.drag.as_mut() {
                dd.active = true;
            }
            let moved = st.win.pos != (nx, ny);
            if moved {
                st.win.pos = (nx, ny);
            }
            (st.win.hwnd, st.slot, WIDGET_TARGET_BASE + st.slot, st.win.size, moved)
        };
        if !d.active {
            // The background grab threads pause while a bubble is dragged so
            // the drag owns the screen reads and the GPU time.
            if let Some(g) = self.gpu.as_ref() {
                g.set_desk_paused(true);
            }
        }
        let now = Instant::now();
        if moved {
            win::move_window(hwnd, nx, ny, z);
        }
        let arm = self.dock_arm_zone((scx, scy));
        let arm_changed = self.set_dock_arm(arm);
        let mut reordered = false;
        if arm == Some(0) {
            // Reorder the top row live: once the dragged bubble's centre
            // crosses a neighbour's target slot centre, swap them in the
            // shared order so the other bubbles immediately make room.
            let scale = self.scale.max(0.1);
            let margin = 2.0 * scale;
            let center_x = self.dock_pins[idx].win.pos.0 as f32
                + self.dock_pins[idx].win.size.0 as f32 * 0.5;
            for _ in 0..self.dock_pins.len().max(1) {
                let mut top: Vec<usize> = self
                    .dock_pins
                    .iter()
                    .enumerate()
                    .filter(|(i, st)| {
                        if *i == idx {
                            true
                        } else {
                            self.cfg
                                .dock_pinned
                                .get(st.cfg)
                                .is_some_and(|c| c.dock_side.signum() == 0)
                        }
                    })
                    .map(|(i, _)| i)
                    .collect();
                let Some(pos) = top.iter().position(|&i| i == idx) else {
                    break;
                };
                let Some(layout) = self.pin_layout_for(None, Some((idx, 0)), None) else {
                    break;
                };
                let mut swap_to = None;
                if pos + 1 < top.len() {
                    let ni = top[pos + 1];
                    if let Some(r) = layout.pins.get(ni) {
                        let ncx = r.0 as f32 + r.2 as f32 * 0.5;
                        if center_x > ncx + margin {
                            swap_to = Some(ni);
                        }
                    }
                }
                if swap_to.is_none() && pos > 0 {
                    let pi = top[pos - 1];
                    if let Some(r) = layout.pins.get(pi) {
                        let pcx = r.0 as f32 + r.2 as f32 * 0.5;
                        if center_x < pcx - margin {
                            swap_to = Some(pi);
                        }
                    }
                }
                let Some(to) = swap_to else { break };
                idx = self.reorder_dock_pin(idx, to);
                self.cfg_dirty_at = Some(Instant::now());
                reordered = true;
                top.clear();
            }
        }
        let glow_changed = {
            let st = &mut self.dock_pins[idx];
            // The landing ring is the only snap hint; the dragged bubble never
            // draws a side/rim indicator of its own.
            let want = DeskGlow::default();
            let changed =
                st.glow.sides != want.sides || (st.glow.strength - want.strength).abs() > 0.02;
            if changed {
                st.glow = want;
                st.ui_need = true;
            }
            changed
        };
        let due = now.duration_since(self.drag_render_at) >= Duration::from_millis(7);
        if arm_changed || reordered || glow_changed || (moved && due) {
            self.update_pin_hint(kind, arm, Some(idx));
        }
        if moved && due {
            self.drag_render_at = now;
            // Same ~7 ms live-glass cadence as the recycle card drag.
            let margin = self.gpu_margin(target);
            let occluders = self.capture_occluders(target);
            let res = self.gpu.as_mut().map(|g| g.pump_sync(target, (nx, ny), size, margin, &occluders));
            match res {
                Some(Ok(Pump::Published)) => {
                    if let Some(g) = self.gpu.as_mut() {
                        g.errors = 0;
                    }
                }
                Some(Err(e)) => self.gpu_fail(e),
                _ => {}
            }
            self.render_pinned_widget(slot);
        } else if arm_changed || glow_changed || reordered {
            self.drag_render_at = now;
            self.render_pinned_widget(slot);
        }
    }

    fn pin_finish_drag(&mut self, mut idx: usize, drag: DeskDrag) {
        self.pin_hint_hide();
        let preview = self.pin_preview;
        self.pin_preview = false;
        if let Some(g) = self.gpu.as_ref() {
            g.set_desk_paused(false);
            g.request();
        }
        if idx >= self.dock_pins.len() {
            if preview {
                self.restore_pin_layout();
            }
            return;
        }
        let slot = self.dock_pins[idx].slot;
        if !drag.active {
            if preview {
                self.restore_pin_layout();
            }
            self.dock_pins[idx].ui_need = true;
            self.dock_pins[idx].glow = DeskGlow::default();
            self.render_pinned_widget(slot);
            return;
        }
        let arm = self.dock_arm_zone(win::cursor_pos());
        self.set_dock_arm(None);
        self.dock_pins[idx].glow = DeskGlow::default();
        if arm.is_none() && preview {
            self.restore_pin_layout();
        }
        if let Some(side) = arm {
            // Dropped near the dock: stay pinned on that side and glide into
            // the row (top row, or a side row beside the bar).
            let now = Instant::now();
            if side != 0 {
                // Persist the cursor-chosen slot from the preview: reorder the
                // side's pins and, when the recycle bubble is on this side,
                // record how many pins precede it. This allows dropping a
                // bubble to the right of the recycle bubble (outside it).
                let cursor_x = Some(win::cursor_pos().0 as f32);
                if let Some(layout) = self.pin_layout_for(None, Some((idx, side)), cursor_x) {
                    let entries = if side < 0 {
                        layout.left_entries
                    } else {
                        layout.right_entries
                    };
                    idx = self.apply_side_entries(&entries, idx);
                }
            }
            let cfg_i = self.dock_pins[idx].cfg;
            if let Some(c) = self.cfg.dock_pinned.get_mut(cfg_i) {
                if c.dock_side != side {
                    c.dock_side = side;
                    self.cfg_dirty_at = Some(now);
                }
            }
            self.dock_pins[idx].ui_need = true;
            self.dock_flash = None;
            if let Some(to) = self.pin_slot_pos(idx) {
                let from = self.dock_pins[idx].win.pos;
                let max = (320.0 * self.scale) as i32;
                if from != to && (from.0 - to.0).abs().max((from.1 - to.1).abs()) <= max {
                    self.dock_pins[idx].glide = Some(DeskGlide { from, to, start: now });
                }
            }
            self.layout_dock_pins();
            self.update_targets();
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
            for i in 0..self.dock_pins.len() {
                if i != idx {
                    self.dock_pins[i].ui_need = true;
                    let s = self.dock_pins[i].slot;
                    self.render_pinned_widget(s);
                }
            }
            self.render_pinned_widget(slot);
            return;
        }
        // Dragged away from the dock: it becomes a desktop widget again.
        self.cfg_dirty_at = Some(Instant::now());
        self.unpin_pinned_widget(idx);
    }

    fn show_pin_menu(&mut self, slot: usize) {
        let Some(st) = self.dock_pins.iter().find(|d| d.slot == slot) else {
            return;
        };
        let en = !self.tr.zh;
        let kind = st.kind;
        let mut items: Vec<MenuItem> = Vec::new();
        let mut actions: Vec<MenuAction> = Vec::new();
        if kind == WidgetKind::Music {
            let playing = self
                .desk_world
                .media
                .as_ref()
                .is_some_and(|m| m.active && m.playing);
            items.push(MenuItem::new(
                match (playing, en) {
                    (true, true) => "Pause",
                    (true, false) => "暂停",
                    (false, true) => "Play",
                    (false, false) => "播放",
                },
                if playing { MenuIcon::Pause } else { MenuIcon::Play },
            ));
            actions.push(MenuAction::WidgetMusic(0));
            items.push(MenuItem::new(
                if en { "Previous" } else { "上一首" },
                MenuIcon::SkipBack,
            ));
            actions.push(MenuAction::WidgetMusic(-1));
            items.push(MenuItem::new(
                if en { "Next" } else { "下一首" },
                MenuIcon::SkipForward,
            ));
            actions.push(MenuAction::WidgetMusic(1));
            if let Some(last) = items.last_mut() {
                last.sep_after = true;
            }
        }
        items.push(MenuItem::new(
            if en { "Move to desktop" } else { "移回桌面" },
            MenuIcon::Grid,
        ));
        actions.push(MenuAction::WidgetUnpin(slot));
        items.push(
            MenuItem::new(
                if en { "Remove widget" } else { "移除组件" },
                MenuIcon::Remove,
            )
            .danger(),
        );
        actions.push(MenuAction::WidgetRemovePinned(slot));
        self.show_custom_menu(items, actions);
    }

    /// Paints the connection light into the widget's fx pixmap; returns true
    /// when there is light to upload.
    fn desk_pix_glow(&mut self, idx: usize, sides: [f32; 4], strength: f32, rim: f32) -> bool {
        if strength <= 0.004 {
            return false;
        }
        let w_log = self.desk[idx].size.width();
        let h_log = self.desk[idx].size.height();
        let radius = self.widget_radius();
        let accent_from = self.theme.theme.accent.from;
        let accent_to = self.theme.theme.accent.to;
        let pix = &mut self.desk[idx].win.pix;
        pix.data_mut().fill(0);
        widgets::glow::paint_connection_glow(
            pix,
            w_log,
            h_log,
            radius,
            sides,
            rim,
            strength,
            accent_from,
            accent_to,
        );
        true
    }

    /// Connection light of a widget for this frame: `(sides, strength, rim)`.
    fn desk_glow_frame(&self, idx: usize) -> ([f32; 4], f32, f32) {
        let st = &self.desk[idx];
        if let Some((t0, sides)) = st.flash {
            let p = t0.elapsed().as_secs_f32() / DESK_FLASH_SECS;
            if p < 1.0 {
                // A smooth one-way fade (no blinking): bright at the drop and
                // settling to nothing.
                let k = (1.0 - p).powf(1.8) * 0.72;
                return (sides, k.clamp(0.0, 1.0), 0.0);
            }
            return ([0.0; 4], 0.0, 0.0);
        }
        if st.glow.strength > 0.004 {
            // A faint steady rim hints at the snap target; the connected sides
            // carry the light. No pulsing: the light stays where it is.
            return (st.glow.sides, st.glow.strength.clamp(0.0, 1.0), 0.075);
        }
        ([0.0; 4], 0.0, 0.0)
    }

    /// Where the dragged widget `idx` would land and which neighbours it would
    /// connect to: `(placed cells per cfg index, target cell, dragged sides,
    /// neighbour sides per state index, strength)`.
    #[allow(clippy::type_complexity)]
    fn desk_drag_target(&self, idx: usize) -> Option<(Vec<(i32, i32, bool)>, (i32, i32), [f32; 4], Vec<(usize, [f32; 4])>, f32)> {
        let (ox, oy, cols, rows) = self.desk_grid();
        let ws = self.widget_scale();
        let hstep = self.desk_hstep(ox, cols);
        let vstep = (widgets::CELL + widgets::GAP) * ws;
        let (pos, size, cfg_i) = {
            let st = &self.desk[idx];
            (st.win.pos, st.size, st.cfg)
        };
        let col = (((pos.0 - ox) as f32) / hstep).round() as i32;
        let row = (((pos.1 - oy) as f32) / vstep).round() as i32;
        let mut slots: Vec<widgets::WidgetGridSlot> = self
            .cfg
            .widgets
            .iter()
            .map(|w| widgets::WidgetGridSlot {
                size: w.size,
                saved_col: w.col,
                saved_row: w.row,
                ..Default::default()
            })
            .collect();
        let size_cols = size.cols();
        let size_rows = size.rows();
        if let Some(s) = slots.get_mut(cfg_i) {
            s.size = size;
            s.saved_col = col.max(0).min((cols - size_cols).max(0));
            s.saved_row = row.max(0).min((rows - size_rows).max(0));
        }
        widgets::refit_grid(&mut slots, cols, rows);
        let ts = slots.get(cfg_i)?;
        let placed: Vec<(i32, i32, bool)> = slots.iter().map(|s| (s.col, s.row, s.overflow_hidden)).collect();
        if ts.overflow_hidden {
            return Some((placed, (0, 0), [0.0; 4], Vec::new(), 0.0));
        }
        let (tc, tr) = (ts.col, ts.row);
        let tx = ox + (tc as f32 * hstep).round() as i32;
        let ty = oy + (tr as f32 * vstep).round() as i32;
        let dx = (pos.0 - tx) as f32;
        let dy = (pos.1 - ty) as f32;
        let dist = (dx * dx + dy * dy).sqrt();
        let prox = (1.0 - dist / (0.62 * (hstep + vstep) * 0.5)).clamp(0.0, 1.0);
        let strength = 0.32 + 0.68 * (prox * prox * (3.0 - 2.0 * prox));
        let mut sides = [0.0f32; 4];
        let mut neighbours: Vec<(usize, [f32; 4])> = Vec::new();
        for (k, d) in self.desk.iter().enumerate() {
            if k == idx {
                continue;
            }
            let Some(os) = slots.get(d.cfg) else { continue };
            if os.overflow_hidden {
                continue;
            }
            let oc = os.col;
            let orow = os.row;
            let oc2 = oc + d.size.cols();
            let or2 = orow + d.size.rows();
            let row_overlap = orow < tr + size_rows && tr < or2;
            let col_overlap = oc < tc + size_cols && tc < oc2;
            let mut ns = [0.0f32; 4];
            if row_overlap {
                if oc2 == tc {
                    sides[0] = 1.0;
                    ns[2] = 1.0;
                }
                if oc == tc + size_cols {
                    sides[2] = 1.0;
                    ns[0] = 1.0;
                }
            }
            if col_overlap {
                if or2 == tr {
                    sides[1] = 1.0;
                    ns[3] = 1.0;
                }
                if orow == tr + size_rows {
                    sides[3] = 1.0;
                    ns[1] = 1.0;
                }
            }
            if ns.iter().any(|&v| v > 0.0) {
                neighbours.push((k, ns));
            }
        }
        Some((placed, (tc, tr), sides, neighbours, strength))
    }

    /// Recomputes the magnetic snap preview while a widget is dragged: the
    /// dragged widget and the neighbours its slot would touch light up their
    /// facing sides.
    /// Recomputes the magnetic snap preview while a widget is dragged; returns
    /// true when any widget's light changed.
    fn desk_update_drag_glow(&mut self, idx: usize) -> bool {
        let mut changed = false;
        if self.dock_arm.is_some() {
            // Over the dock's attach zone: only the landing ring is shown; no
            // connection light on the dragged widget or its grid neighbours.
            for d in self.desk.iter_mut() {
                let want = DeskGlow::default();
                if d.glow.sides != want.sides || (d.glow.strength - want.strength).abs() > 0.02 {
                    d.glow = want;
                    d.ui_need = true;
                    changed = true;
                }
            }
            return changed;
        }
        let Some((_placed, _target, sides, neighbours, strength)) = self.desk_drag_target(idx) else {
            return false;
        };
        for (k, d) in self.desk.iter_mut().enumerate() {
            let want = if k == idx {
                DeskGlow { sides, strength }
            } else if let Some((_, ns)) = neighbours.iter().find(|(j, _)| *j == k) {
                DeskGlow { sides: *ns, strength }
            } else {
                DeskGlow::default()
            };
            if d.glow.sides != want.sides || (d.glow.strength - want.strength).abs() > 0.02 {
                d.glow = want;
                d.ui_need = true;
                changed = true;
            }
        }
        changed
    }

    // -- periodic refresh ---------------------------------------------------

    fn tick_desktop(&mut self, now: Instant) {
        if !self.gpu_full() || (self.desk.is_empty() && self.dock_pins.is_empty()) {
            return;
        }
        if !self.cfg.widgets_on {
            self.teardown_desktop_widgets(true);
            return;
        }
        if let Some(at) = self.desk_restack_at {
            if now >= at {
                self.desk_restack_at = None;
                self.restack_desktop_widgets();
            }
        }
        // Pinned bubbles follow the dock bar (movement, autohide, resize).
        // While a drag is previewing the drop layout (`pin_preview`), the
        // preview owns the bubble positions: re-running the normal layout here
        // would bounce them between the old and the previewed places.
        if !self.pin_preview && self.layout_dock_pins() {
            self.update_targets();
            if let Some(g) = self.gpu.as_ref() {
                g.request();
            }
        }
        let sec_due = self
            .desk_last_sec
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(1000));
        if sec_due {
            self.desk_last_sec = Some(now);
            self.desk_refresh_world();
            if self.desk_show_desktop {
                self.restack_desktop_widgets();
            }
        }
        // Caret blink while something is being edited.
        if self.desk.iter().any(|d| d.content.editing)
            && now.duration_since(self.desk_caret_last) >= Duration::from_millis(530)
        {
            self.desk_caret_last = now;
            for d in &mut self.desk {
                if d.content.editing {
                    d.content.caret_on = !d.content.caret_on;
                    d.ui_need = true;
                }
            }
        }
        if self.desk_has(WidgetKind::Music) {
            self.desk_tick_music(now);
        }
        self.desk_poll_sources(now);
        // Hover-driven glass animation: only the widget under the pointer
        // advances its Aurora clock (see `render_*_widget`). No idle animation
        // is scheduled here, so the per-second data refresh never animates
        // the background.
        for d in self.desk.iter_mut().chain(self.dock_pins.iter_mut()) {
            if d.pointer.is_some() && d.shown && !d.hidden {
                d.glass_anim = true;
            }
        }
        // Magnetic glide: a dropped widget eases into its cell with live glass.
        let glides: Vec<usize> = self
            .desk
            .iter()
            .filter(|d| d.glide.is_some())
            .map(|d| d.slot)
            .collect();
        for slot in glides {
            let Some(idx) = self.desk.iter().position(|d| d.slot == slot) else {
                continue;
            };
            let Some(g) = self.desk[idx].glide else { continue };
            let p = (now.duration_since(g.start).as_secs_f32() / DESK_GLIDE_SECS).clamp(0.0, 1.0);
            let e = 1.0 - (1.0 - p).powi(3);
            let pos = if p >= 1.0 {
                g.to
            } else {
                (
                    g.from.0 + ((g.to.0 - g.from.0) as f32 * e).round() as i32,
                    g.from.1 + ((g.to.1 - g.from.1) as f32 * e).round() as i32,
                )
            };
            let target = WIDGET_TARGET_BASE + slot;
            let (hwnd, size) = {
                let st = &mut self.desk[idx];
                let changed = st.win.pos != pos;
                st.win.pos = pos;
                if changed {
                    st.ui_need = true;
                }
                if p >= 1.0 {
                    st.glide = None;
                }
                (st.win.hwnd, st.win.size)
            };
            win::move_window(hwnd, pos.0, pos.1, None);
            let margin = self.gpu_margin(target);
            let occluders = self.capture_occluders(target);
            let res = self.gpu.as_mut().map(|g| g.pump_sync(target, pos, size, margin, &occluders));
            match res {
                Some(Ok(Pump::Published)) => {
                    if let Some(g) = self.gpu.as_mut() {
                        g.errors = 0;
                    }
                }
                Some(Err(e)) => self.gpu_fail(e),
                _ => {}
            }
            self.render_desktop_widget(slot);
            if p >= 1.0 {
                self.update_targets();
                if let Some(g) = self.gpu.as_ref() {
                    g.request();
                }
            }
        }
        // Pinned bubbles glide back into the dock row with live glass.
        let pin_glides: Vec<usize> = self
            .dock_pins
            .iter()
            .filter(|d| d.glide.is_some())
            .map(|d| d.slot)
            .collect();
        for slot in pin_glides {
            let Some(idx) = self.dock_pins.iter().position(|d| d.slot == slot) else {
                continue;
            };
            let Some(g) = self.dock_pins[idx].glide else { continue };
            let p = (now.duration_since(g.start).as_secs_f32() / DESK_GLIDE_SECS).clamp(0.0, 1.0);
            let e = 1.0 - (1.0 - p).powi(3);
            let pos = if p >= 1.0 {
                g.to
            } else {
                (
                    g.from.0 + ((g.to.0 - g.from.0) as f32 * e).round() as i32,
                    g.from.1 + ((g.to.1 - g.from.1) as f32 * e).round() as i32,
                )
            };
            let target = WIDGET_TARGET_BASE + slot;
            let z = self.pin_z();
            let (hwnd, size) = {
                let st = &mut self.dock_pins[idx];
                let changed = st.win.pos != pos;
                st.win.pos = pos;
                if changed {
                    st.ui_need = true;
                }
                if p >= 1.0 {
                    st.glide = None;
                }
                (st.win.hwnd, st.win.size)
            };
            win::move_window(hwnd, pos.0, pos.1, z);
            let margin = self.gpu_margin(target);
            let occluders = self.capture_occluders(target);
            let res = self.gpu.as_mut().map(|g| g.pump_sync(target, pos, size, margin, &occluders));
            match res {
                Some(Ok(Pump::Published)) => {
                    if let Some(g) = self.gpu.as_mut() {
                        g.errors = 0;
                    }
                }
                Some(Err(e)) => self.gpu_fail(e),
                _ => {}
            }
            self.render_pinned_widget(slot);
            if p >= 1.0 {
                self.update_targets();
                if let Some(g) = self.gpu.as_ref() {
                    g.request();
                }
            }
        }
        // Settle flashes fade out (one-way, ~40 fps); steady connection lights
        // are repainted only when the drag loop changes them.
        for d in self.desk.iter_mut().chain(self.dock_pins.iter_mut()) {
            if let Some((t0, _)) = d.flash {
                if now.duration_since(t0).as_secs_f32() >= DESK_FLASH_SECS {
                    d.flash = None;
                    d.ui_need = true;
                } else if now.duration_since(d.last_paint) >= Duration::from_millis(24) {
                    d.ui_need = true;
                }
            }
        }
        // While one widget is being dragged the other widgets' pulsing glow
        // and flash animations are repainted at ~30 Hz instead of 60 Hz, so
        // the dragged widget keeps its frame budget.
        let drag_slot: Option<usize> = self
            .desk
            .iter()
            .chain(self.dock_pins.iter())
            .find(|d| {
                d.drag
                    .as_ref()
                    .is_some_and(|dr| dr.active && dr.kind == DeskDragKind::Move)
            })
            .map(|d| d.slot);
        let dirty: Vec<usize> = self
            .desk
            .iter()
            .filter(|d| d.ui_need || d.glass_anim)
            .map(|d| d.slot)
            .collect();
        for slot in dirty {
            if drag_slot == Some(slot) {
                // The drag loop renders the dragged widget itself.
                continue;
            }
            let Some(idx) = self.desk.iter().position(|d| d.slot == slot) else { continue };
            if drag_slot.is_some() && now.duration_since(self.desk[idx].last_paint) < Duration::from_millis(30) {
                continue;
            }
            self.render_desktop_widget(slot);
        }
        let dirty_pins: Vec<usize> = self
            .dock_pins
            .iter()
            .filter(|d| d.ui_need || d.glass_anim)
            .map(|d| d.slot)
            .collect();
        for slot in dirty_pins {
            if drag_slot == Some(slot) {
                continue;
            }
            let Some(idx) = self.dock_pins.iter().position(|d| d.slot == slot) else { continue };
            if drag_slot.is_some() && now.duration_since(self.dock_pins[idx].last_paint) < Duration::from_millis(30) {
                continue;
            }
            self.render_pinned_widget(slot);
        }
    }

    /// Once a second: sample the world and mark the faces that show live data.
    fn desk_refresh_world(&mut self) {
        let now_t = tz::now_local();
        let prev_minute = self.desk_world.now.minute;
        let prev_hour = self.desk_world.now.hour;
        let prev_date = (
            self.desk_world.now.year,
            self.desk_world.now.month,
            self.desk_world.now.day,
        );
        let prev_status = (
            self.desk_world.status.battery,
            self.desk_world.status.battery_percent,
            self.desk_world.status.charging,
        );
        let prev_weather = weather_fp(&self.desk_world.weather);
        let prev_city = self.desk_world.city.clone();
        let prev_bt = desk_bt_fp(&self.desk_world.bluetooth);

        let has_weather = self.desk_has(WidgetKind::Weather);
        let has_network = self.desk_has(WidgetKind::Network);
        let english = !self.tr.zh;
        let city = tz::local_city_name(english);

        // Sources first.
        let status = sysmon::system_status();
        let mut sample = None;
        let mut bt_items: Option<(Vec<BluetoothBattery>, bool)> = None;
        let mut shelf_items: Option<ShelfSnapshot> = None;
        if let Some(src) = self.desk_sources.as_mut() {
            src.weather.set_english(english);
            src.weather.set_active(has_weather);
            src.net.set_active(has_network);
            if has_network {
                src.net.sample();
            }
            sample = Some(src.res.sample());
            if let Ok(b) = src.bt.lock() {
                if b.seq != src.bt_seen {
                    src.bt_seen = b.seq;
                    bt_items = Some((b.items.clone(), b.read));
                }
            }
            if let Ok(s) = src.shelf.lock() {
                if s.seq != src.shelf_seen {
                    src.shelf_seen = s.seq;
                    shelf_items = Some((s.items.clone(), s.folders.clone()));
                }
            }
        }

        // Now the world snapshot.
        let weather = self
            .desk_sources
            .as_ref()
            .map(|s| s.weather.latest())
            .unwrap_or_default();
        let network = self
            .desk_sources
            .as_ref()
            .map(|s| s.net.snapshot())
            .unwrap_or_default();
        let lunar = self.desk_sources.as_ref().map(|s| s.lunar.clone());
        let media = self.desk_media_now.clone();
        let shelf_changed = shelf_items.is_some();
        let bt_changed = bt_items.is_some();
        {
            let w = &mut self.desk_world;
            w.now = now_t;
            w.weekday = now_t.weekday();
            w.english = english;
            w.city = city;
            if let Some(l) = lunar {
                w.lunar = Some(l);
            }
            if has_network {
                w.network = network;
            }
            w.weather = weather;
            if let Some(s) = sample {
                w.cpu = s.cpu;
                w.memory = s.memory;
                w.disk = s.disk;
                w.memory_gb = s.memory_gb;
                w.memory_total_gb = s.memory_total_gb;
                w.disk_free_gb = s.disk_free_gb;
                w.status = status;
            }
            w.media = media;
            if let Some((items, read)) = bt_items {
                w.bluetooth = items;
                w.bluetooth_read = read;
            }
            if let Some((items, folders)) = shelf_items {
                w.shelf = Some(items);
                w.shelf_folders = folders;
                w.shelf_read = true;
            }
        }
        let status_now = (
            self.desk_world.status.battery,
            self.desk_world.status.battery_percent,
            self.desk_world.status.charging,
        );
        let status_changed = status_now != prev_status;
        let date_now = (
            self.desk_world.now.year,
            self.desk_world.now.month,
            self.desk_world.now.day,
        );
        let minute_changed = self.desk_world.now.minute != prev_minute
            || self.desk_world.now.hour != prev_hour
            || date_now != prev_date;
        let day_changed = date_now != prev_date;
        let city_changed = self.desk_world.city != prev_city;
        let weather_changed = weather_fp(&self.desk_world.weather) != prev_weather;
        let bt_changed = bt_changed || desk_bt_fp(&self.desk_world.bluetooth) != prev_bt;

        self.desk_mark(WidgetKind::Clock, true);
        self.desk_mark(WidgetKind::Digital, minute_changed);
        self.desk_mark(WidgetKind::Calendar, day_changed || minute_changed);
        self.desk_mark(WidgetKind::System, true);
        self.desk_mark(WidgetKind::Network, true);
        self.desk_mark(WidgetKind::Battery, status_changed);
        self.desk_mark(WidgetKind::Bluetooth, status_changed || bt_changed);
        self.desk_mark(WidgetKind::Weather, weather_changed || city_changed);
        self.desk_mark(WidgetKind::DeskFiles, shelf_changed);
        self.desk_mark(WidgetKind::DeskApps, shelf_changed);
    }

    fn desk_tick_music(&mut self, now: Instant) {
        let playing_now = self.desk_world.media.as_ref().is_some_and(|m| m.active && m.playing);
        let poll_ms = if playing_now { 450 } else { 900 };
        if now.duration_since(self.desk_media_poll) >= Duration::from_millis(poll_ms) {
            self.desk_media_poll = now;
            if self.media.is_none() {
                self.media = Some(Media::open());
            }
            let np = self.media.as_ref().map(|m| m.snapshot()).unwrap_or_default();
            let mi = MediaInfo {
                active: np.has_session,
                title: np.title,
                artist: np.artist,
                app_name: String::new(),
                playing: np.playing,
                position: np.position,
                duration: np.duration,
                can_prev: np.has_session,
                can_play: np.has_session,
                can_next: np.has_session,
            };
            let changed = match self.desk_world.media.as_ref() {
                Some(p) => {
                    p.active != mi.active
                        || p.playing != mi.playing
                        || p.title != mi.title
                        || p.artist != mi.artist
                        || (p.duration - mi.duration).abs() > 0.5
                        || (!mi.playing && (p.position - mi.position).abs() > 0.4)
                }
                None => true,
            };
            let pos = mi.position;
            self.desk_media_now = Some(mi);
            if changed {
                self.desk_world.media = self.desk_media_now.clone();
                self.desk_mark(WidgetKind::Music, true);
            } else if let Some(m) = self.desk_world.media.as_mut() {
                // keep the polled position authoritative
                m.position = pos;
            }
        }
        let playing = self
            .desk_world
            .media
            .as_ref()
            .is_some_and(|m| m.active && m.playing);
        if playing {
            if now.duration_since(self.desk_bars_last) >= Duration::from_millis(80) {
                let dt = now.duration_since(self.desk_bars_last).as_secs_f32().min(0.3);
                self.desk_bars_last = now;
                self.desk_bars_t += dt;
                if let Some(m) = self.desk_world.media.as_mut() {
                    if m.duration > 0.0 {
                        m.position = (m.position + dt).min(m.duration);
                    }
                }
                let t = self.desk_bars_t;
                for (i, b) in self.desk_world.media_bars.iter_mut().enumerate() {
                    let ph = t * (5.0 + i as f32 * 1.7) + i as f32 * 1.3;
                    let v = 0.5 + 0.5 * (ph.sin() * 0.6 + (ph * 1.9 + i as f32).sin() * 0.4);
                    *b = (0.25 + 0.75 * v).clamp(0.0, 1.0);
                }
                self.desk_mark(WidgetKind::Music, true);
            }
        } else if self.desk_world.media_bars.iter().any(|&b| b > 0.01)
            && now.duration_since(self.desk_bars_last) >= Duration::from_millis(80)
        {
            self.desk_bars_last = now;
            for b in &mut self.desk_world.media_bars {
                *b *= 0.8;
                if *b < 0.01 {
                    *b = 0.0;
                }
            }
            self.desk_mark(WidgetKind::Music, true);
        }
    }

    fn desk_poll_sources(&mut self, now: Instant) {
        let Some(src) = self.desk_sources.as_ref() else { return };
        let want_bt = self.desk_has(WidgetKind::Bluetooth);
        let want_shelf = self.desk_has(WidgetKind::DeskFiles) || self.desk_has(WidgetKind::DeskApps);
        if want_bt && now.duration_since(self.desk_last_bt) >= Duration::from_secs(30) {
            let bt = Arc::clone(&src.bt);
            let launch = bt
                .lock()
                .map(|mut b| {
                    if b.busy {
                        false
                    } else {
                        b.busy = true;
                        true
                    }
                })
                .unwrap_or(false);
            if launch {
                self.desk_last_bt = now;
                std::thread::Builder::new()
                    .name("rg-widget-bt".into())
                    .spawn(move || {
                        let items = sysmon::read_bluetooth_batteries();
                        if let Ok(mut b) = bt.lock() {
                            b.items = items;
                            b.read = true;
                            b.seq = b.seq.wrapping_add(1);
                            b.busy = false;
                        }
                    })
                    .ok();
            }
        }
        if want_shelf && now.duration_since(self.desk_last_shelf) >= Duration::from_secs(4) {
            let sh = Arc::clone(&src.shelf);
            let launch = sh
                .lock()
                .map(|mut s| {
                    if s.busy {
                        false
                    } else {
                        s.busy = true;
                        true
                    }
                })
                .unwrap_or(false);
            if launch {
                self.desk_last_shelf = now;
                let px = (64.0 * self.scale).round().max(32.0) as u32;
                let pins = self.desk_all_shelf_pins();
                let folders = self.desk_shelf_folders();
                std::thread::Builder::new()
                    .name("rg-widget-shelf".into())
                    .spawn(move || {
                        let items = shelf::read_desktop_items(&pins, px);
                        let mut listings: HashMap<String, Vec<ShelfItem>> = HashMap::new();
                        for folder in &folders {
                            let key = shelf::folder_key(folder);
                            let list = shelf::read_folder_items(folder, &pins, px);
                            listings.insert(key, list);
                        }
                        if let Ok(mut s) = sh.lock() {
                            s.items = items;
                            s.folders = listings;
                            s.seq = s.seq.wrapping_add(1);
                            s.busy = false;
                        }
                    })
                    .ok();
            }
        }
    }

    // -- z-order ------------------------------------------------------------

    fn restack_desktop_widgets(&mut self) {
        if self.desk_restacking {
            return;
        }
        self.ensure_stacking_hooks();
        let mut hwnds: Vec<HWND> = self
            .desk
            .iter()
            .filter(|d| !d.hidden && d.shown)
            .map(|d| d.win.hwnd)
            .collect();
        // With "always on top" off the Dock, its pinned bubbles and the
        // snapped recycle bubble live on the desktop layer too: above the
        // wallpaper, below normal app windows.
        if !self.dock_layer_topmost() {
            if let Some(d) = &self.dock {
                if !d.closing && d.anims.hide.value < 0.98 {
                    hwnds.push(d.win.hwnd);
                }
            }
            for st in &self.dock_pins {
                if st.shown {
                    hwnds.push(st.win.hwnd);
                }
            }
            if self.card_snapped() {
                hwnds.push(self.card.hwnd);
            }
        }
        if self.cfg.top_bar && !self.status_bar_topmost_wanted() {
            if let Some(sb) = &self.status_bar {
                hwnds.push(sb.hwnd);
            }
        }
        if hwnds.is_empty() {
            return;
        }
        self.desk_restacking = true;
        let monitor = stacking::primary_monitor_rect();
        let fg = stacking::foreground_root();
        let mut fg_ours = false;
        if !fg.0.is_null() {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(fg, Some(&mut pid));
                fg_ours = pid == windows::Win32::System::Threading::GetCurrentProcessId();
            }
        }
        let snapshot = stacking::collect_stack_snapshot(&hwnds, self.desk_sentinel);
        let plan = stacking::compute_plan(&snapshot, monitor, fg, fg_ours, self.desk_show_desktop);
        let transition = plan.show_desktop != self.desk_show_desktop;
        self.desk_show_desktop = plan.show_desktop;
        let (err, restored) = stacking::apply_z_order(&hwnds, &plan, self.desk_floor);
        if !plan.desktop_raised && !plan.sentinel_at_bottom {
            stacking::pin_sentinel_bottom(self.desk_sentinel);
        }
        if transition || err != 0 || restored {
            crate::log_info!(
                "desktop widgets restack: show_desktop={} transition={} err={} restored={}",
                plan.show_desktop,
                transition,
                err,
                restored
            );
        }
        if transition {
            self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_SETTLE);
        }
        if plan.show_desktop {
            // Win+D announcements settle over a few frames.
            self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_SETTLE);
        }
        self.desk_restacking = false;
    }

    // -- input --------------------------------------------------------------

    /// The widget window currently being edited (if any).
    fn desk_editing_widget(&self) -> Option<HWND> {
        self.desk
            .iter()
            .find(|d| d.content.editing)
            .map(|d| d.win.hwnd)
    }

    /// Creates the invisible edit host: a 1x1 layered tool window with an
    /// empty region that takes keyboard focus while a note or reminder is
    /// being edited (the widget windows themselves never activate), like
    /// Atrium's `AtriumWidgetEditHost`.
    fn desk_ensure_edit_host(&mut self) -> bool {
        if !self.desk_edit_host.0.is_null() && unsafe { IsWindow(self.desk_edit_host).as_bool() } {
            return true;
        }
        let ptr: *mut App = self;
        let title = crate::sys::to_wide("Glass Home Edit Host");
        unsafe {
            let h = match CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                EDIT_HOST_CLASS,
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                win::module_instance(),
                Some(ptr.cast()),
            ) {
                Ok(h) => h,
                Err(_) => return false,
            };
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
            let rgn = windows::Win32::Graphics::Gdi::CreateRectRgn(0, 0, 0, 0);
            if !rgn.is_invalid() && windows::Win32::Graphics::Gdi::SetWindowRgn(h, rgn, true) == 0 {
                let _ = DeleteObject(rgn);
            }
            self.desk_edit_host = h;
        }
        true
    }

    fn desk_destroy_edit_host(&mut self) {
        let h = std::mem::take(&mut self.desk_edit_host);
        self.desk_editing = None;
        self.desk_prev_foreground = HWND::default();
        if !h.0.is_null() {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }

    fn desk_focus_edit(&mut self, idx: usize) {
        if !self.desk_ensure_edit_host() {
            return;
        }
        let slot = self.desk[idx].slot;
        let (pos, size) = (self.desk[idx].win.pos, self.desk[idx].win.size);
        self.desk_editing = Some(slot);
        let host = self.desk_edit_host;
        let fg = unsafe { GetForegroundWindow() };
        if !fg.0.is_null() && fg.0 != host.0 && !desk_window_is_ours(fg) {
            self.desk_prev_foreground = fg;
        }
        unsafe {
            let _ = SetWindowPos(
                host,
                HWND_TOP,
                pos.0,
                pos.1,
                size.0.max(1) as i32,
                size.1.max(1) as i32,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            );
            if GetForegroundWindow().0 != host.0 {
                desk_set_foreground_attached(host);
            }
            let _ = SetFocus(host);
        }
        self.desk_caret_last = Instant::now();
    }

    /// Ends editing in every widget other than `keep`.
    fn desk_end_other_edit(&mut self, keep: usize) {
        let mut any = false;
        for i in 0..self.desk.len() {
            if i != keep && self.desk[i].content.editing {
                any = true;
                self.desk_end_edit_idx(i);
            }
        }
        let _ = any;
    }

    fn desk_end_edit_idx(&mut self, idx: usize) {
        if !self.desk[idx].content.editing {
            return;
        }
        let kind = self.desk[idx].kind;
        {
            let st = &mut self.desk[idx];
            if kind == WidgetKind::Reminders && st.content.item >= 0 {
                let it = st.content.item as usize;
                if st.content.items.get(it).is_some_and(|r| r.text.trim().is_empty()) {
                    st.content.items.remove(it);
                    if st.content.scroll > faces::reminder_scroll_max(&st.content, st.size) {
                        st.content.scroll = faces::reminder_scroll_max(&st.content, st.size);
                    }
                }
            }
            st.content.editing = false;
            st.content.item = -1;
            st.content.anchor = None;
            st.content.place = None;
            st.content.place_extends = false;
            st.content.caret_on = true;
            st.content.rename_path.clear();
            st.content.rename_text.clear();
            st.content.rename_all = false;
            st.ui_need = true;
        }
        self.desk_store(idx);
        // The edit host gave keyboard focus: hide it and hand the focus back
        // to wherever it came from.
        if self.desk_editing == Some(self.desk[idx].slot) {
            self.desk_editing = None;
            let host = self.desk_edit_host;
            if !host.0.is_null() {
                unsafe {
                    let _ = ShowWindow(host, SW_HIDE);
                }
            }
            let prev = std::mem::take(&mut self.desk_prev_foreground);
            if !prev.0.is_null() && unsafe { IsWindow(prev).as_bool() } && !desk_window_is_ours(prev) {
                unsafe {
                    desk_set_foreground_attached(prev);
                }
            }
        }
    }

    fn desk_end_edit_all(&mut self) {
        for i in 0..self.desk.len() {
            self.desk_end_edit_idx(i);
        }
    }

    /// Handles a left click on one of the face's hit regions. Returns true when
    /// the click was consumed (no move drag).
    fn desk_click_hit(&mut self, idx: usize, lx: f32, ly: f32, shift: bool, ctrl: bool) -> bool {
        let Some(id) = self.desk[idx]
            .hits
            .iter()
            .find(|h| h.contains(lx, ly))
            .map(|h| h.id.clone())
        else {
            return false;
        };
        let kind = self.desk[idx].kind;
        if let Some(rest) = id.strip_prefix("toggle:") {
            if let Ok(i) = rest.parse::<usize>() {
                self.desk_end_other_edit(idx);
                {
                    let st = &mut self.desk[idx];
                    if let Some(r) = st.content.items.get_mut(i) {
                        r.done = !r.done;
                    }
                    st.ui_need = true;
                }
                self.desk_store(idx);
            }
            return true;
        }
        if id == "add" {
            self.desk_end_other_edit(idx);
            {
                let st = &mut self.desk[idx];
                st.content.editing = true;
                st.content.items.push(Reminder {
                    text: String::new(),
                    done: false,
                });
                let n = st.content.items.len();
                st.content.item = n as i32 - 1;
                st.content.caret = 0;
                st.content.anchor = None;
                st.content.scroll = faces::reminder_scroll_max(&st.content, st.size);
                st.content.caret_on = true;
                st.ui_need = true;
            }
            self.desk_focus_edit(idx);
            return true;
        }
        if matches!(kind, WidgetKind::DeskFiles | WidgetKind::DeskApps) {
            let cfg_idx = self.desk[idx].cfg;
            if id == "shelf-choose" {
                self.desk_shelf_choose_folder(cfg_idx);
                return true;
            }
            if id == "shelf-menu" {
                self.show_desk_widget_menu(cfg_idx);
                return true;
            }
            if let Some(path) = id.strip_prefix("shelf:") {
                if kind == WidgetKind::DeskFiles && ctrl {
                    let st = &mut self.desk[idx];
                    if let Some(pos) = st
                        .content
                        .selected
                        .iter()
                        .position(|s| faces_extra::shelf_path_equal(s, path))
                    {
                        st.content.selected.remove(pos);
                    } else {
                        st.content.selected.push(path.to_string());
                    }
                    st.ui_need = true;
                    return true;
                }
                if kind == WidgetKind::DeskFiles {
                    let st = &mut self.desk[idx];
                    if !st.content.selected.is_empty() {
                        st.content.selected.clear();
                        st.ui_need = true;
                    }
                }
                shelf::open_item(path);
                return true;
            }
            if id == "shelf-add" {
                // Pick files (or apps' shortcuts) to pin into this box.
                let files = shelf::pick_files(self.desk[idx].win.hwnd);
                if !files.is_empty() {
                    let st = &mut self.desk[idx];
                    let changed = faces_extra::shelf_add_paths(kind, &mut st.content, &files, widgets::MAX_SHELF_ENTRIES);
                    if changed {
                        faces_extra::shelf_reset_scroll(&mut st.content);
                        st.ui_need = true;
                        self.desk_store(idx);
                        self.desk_last_shelf = Instant::now() - Duration::from_secs(3600);
                    }
                }
                return true;
            }
            if let Some(tag) = id.strip_prefix("filter:") {
                self.desk_shelf_set_filter(cfg_idx, tag);
                return true;
            }
        }
        if id == "caret" && self.desk[idx].content.editing {
            // Clicking on the caret keeps editing where it is; the note face
            // resolves a click position into a caret itself ("text" hit).
            let st = &mut self.desk[idx];
            if st.content.item < 0 {
                st.content.place = Some((lx, ly));
                st.content.place_extends = shift;
                st.ui_need = true;
            }
            st.content.caret_on = true;
            self.desk_focus_edit(idx);
            return true;
        }
        if let Some(rest) = id.strip_prefix("item:") {
            if kind == WidgetKind::Reminders {
                if let Ok(i) = rest.parse::<usize>() {
                    self.desk_end_other_edit(idx);
                    {
                        let st = &mut self.desk[idx];
                        if !(st.content.editing && st.content.item == i as i32) {
                            st.content.editing = true;
                            st.content.item = i as i32;
                            st.content.caret = st.content.items.get(i).map(|r| desk_char_count(&r.text)).unwrap_or(0);
                            st.content.anchor = None;
                            st.content.place = None;
                        }
                        st.content.place = Some((lx, ly));
                        st.content.place_extends = shift;
                        st.content.caret_on = true;
                        st.ui_need = true;
                    }
                    self.desk_focus_edit(idx);
                }
            }
            return true;
        }
        if id == "text" && kind == WidgetKind::Notes {
            {
                let st = &mut self.desk[idx];
                if !st.content.editing || st.content.item != -1 {
                    st.content.editing = true;
                    st.content.item = -1;
                    st.content.anchor = None;
                }
                st.content.place = Some((lx, ly));
                st.content.place_extends = shift;
                st.content.caret_on = true;
                st.ui_need = true;
            }
            self.desk_focus_edit(idx);
            return true;
        }
        if let Some(rest) = id.strip_prefix("music:") {
            if self.media.is_none() {
                self.media = Some(Media::open());
            }
            match rest {
                "play" => {
                    if let Some(m) = &self.media {
                        m.toggle_play_pause();
                    }
                    if let Some(mi) = self.desk_media_now.as_mut() {
                        mi.playing = !mi.playing;
                    }
                }
                "prev" => {
                    if let Some(m) = &self.media {
                        m.previous();
                    }
                    self.desk_media_poll = Instant::now() - Duration::from_millis(2000);
                }
                "next" => {
                    if let Some(m) = &self.media {
                        m.next();
                    }
                    self.desk_media_poll = Instant::now() - Duration::from_millis(2000);
                }
                _ => {}
            }
            self.desk_world.media = self.desk_media_now.clone();
            self.desk_mark(WidgetKind::Music, true);
            self.desk_media_poll = Instant::now() - Duration::from_millis(2000);
            return true;
        }
        if let Some(rest) = id.strip_prefix("city:") {
            if let Ok(slot) = rest.parse::<usize>() {
                let cfg_idx = self.desk[idx].cfg;
                self.show_desk_city_menu(cfg_idx, slot);
            }
            return true;
        }
        true
    }

    /// Only the top strip of a widget drags the whole widget; below it,
    /// presses either operate a hit region or start a file-shelf marquee.
    fn desk_top_drag_band(&self, idx: usize) -> f32 {
        if self.desk[idx].kind == WidgetKind::DeskFiles {
            faces_extra::SHELF_HEADER_BAND
        } else {
            28.0
        }
    }

    /// Updates the rubber-band rectangle and derives the selected files from
    /// the shelf tile hit rects painted with the current frame.
    fn desk_marquee_update(&mut self, idx: usize, lx: f32, ly: f32) {
        let st = &mut self.desk[idx];
        let Some((sx, sy)) = st.content.marquee_start else {
            return;
        };
        if !st.content.marquee_active && (lx - sx).abs() + (ly - sy).abs() < 3.0 {
            return;
        }
        st.content.marquee_active = true;
        let rect = [sx.min(lx), sy.min(ly), sx.max(lx), sy.max(ly)];
        let mut sel = if st.content.marquee_add {
            st.content.marquee_base.clone()
        } else {
            Vec::new()
        };
        for h in &st.hits {
            let Some(path) = h.id.strip_prefix("shelf:") else {
                continue;
            };
            if h.rect[0] < rect[2]
                && h.rect[2] > rect[0]
                && h.rect[1] < rect[3]
                && h.rect[3] > rect[1]
                && !sel
                    .iter()
                    .any(|s| faces_extra::shelf_path_equal(s, path))
            {
                sel.push(path.to_string());
            }
        }
        st.content.selected = sel;
        st.content.marquee = Some(rect);
        st.ui_need = true;
    }

    /// Starts a rubber-band selection from the empty shelf background.
    fn desk_begin_marquee(
        &mut self,
        idx: usize,
        lx: f32,
        ly: f32,
        shift: bool,
        ctrl: bool,
    ) {
        let st = &mut self.desk[idx];
        let additive = ctrl || shift;
        if !additive {
            st.content.selected.clear();
        }
        st.content.marquee_base = st.content.selected.clone();
        st.content.marquee_start = Some((lx, ly));
        st.content.marquee = None;
        st.content.marquee_add = additive;
        st.content.marquee_active = false;
        st.glow = DeskGlow::default();
        st.press = Some((lx, ly, shift, ctrl));
        st.ui_need = true;
        unsafe {
            SetCapture(self.desk[idx].win.hwnd);
        }
    }

    fn on_desk_mouse(&mut self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) {
        let Some(idx) = desk_slot_of_window(&self.desk, hwnd) else {
            return;
        };
        let scale = self.widget_scale();
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        match msg {
            WM_MOUSEMOVE => {
                let (lx, ly) = (x as f32 / scale, y as f32 / scale);
                if self.desk[idx].content.marquee_start.is_some() {
                    self.desk_marquee_update(idx, lx, ly);
                    return;
                }
                if self
                    .desk_file_drag
                    .as_ref()
                    .is_some_and(|d| d.idx == idx)
                {
                    let (scx, scy) = win::cursor_pos();
                    let active = self.desk_file_drag.as_ref().is_some_and(|d| {
                        let dx = scx - d.start_cursor.0;
                        let dy = scy - d.start_cursor.1;
                        dx.abs() + dy.abs() >= 4
                    });
                    if active {
                        if let Some(d) = self.desk_file_drag.take() {
                            if !d.active {
                                unsafe {
                                    let _ = ReleaseCapture();
                                }
                                self.desk[idx].press = None;
                                self.desk[idx].drag = None;
                                let _ = crate::sys::dnd::drag_files_move(&d.paths);
                                self.desk_last_shelf =
                                    Instant::now() - Duration::from_secs(3600);
                                self.desk[idx].ui_need = true;
                                self.force_render = true;
                            }
                        }
                    }
                    return;
                }
                if self.desk[idx].drag.is_some() {
                    self.desk_drag_move(idx);
                    return;
                }
                let (lx, ly) = (x as f32 / scale, y as f32 / scale);
                let corner = self.desk_in_corner(idx, lx, ly);
                unsafe {
                    use windows::Win32::UI::Input::KeyboardAndMouse as km;
                    let mut tr = km::TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<km::TRACKMOUSEEVENT>() as u32,
                        dwFlags: km::TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = km::TrackMouseEvent(&mut tr);
                }
                let hit = self.desk[idx].hits.iter().position(|h| h.contains(lx, ly));
                let mut need = false;
                {
                    let st = &mut self.desk[idx];
                    st.pointer = Some((lx, ly));
                    st.content.pointer = Some((lx, ly));
                    st.content.hovered = true;
                    if st.pointer_hit != hit || st.in_corner != corner {
                        need = true;
                    }
                    st.pointer_hit = hit;
                    st.in_corner = corner;
                }
                win::set_pointer_cursor(if corner {
                    2
                } else if hit.is_some() {
                    1
                } else {
                    0
                });
                if need {
                    self.desk[idx].ui_need = true;
                }
            }
            WM_MOUSELEAVE => {
                if self.desk[idx].drag.is_some() {
                    return;
                }
                let st = &mut self.desk[idx];
                if st.pointer.is_some() || st.pointer_hit.is_some() || st.in_corner {
                    st.pointer = None;
                    st.content.pointer = None;
                    st.content.hovered = false;
                    st.pointer_hit = None;
                    st.in_corner = false;
                    st.ui_need = true;
                }
                st.glass_anim = false;
                win::set_pointer_cursor(0);
            }
            WM_LBUTTONDOWN => {
                self.desk_end_other_edit(idx);
                let (lx, ly) = (x as f32 / scale, y as f32 / scale);
                let shift = unsafe {
                    (windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(
                        windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32,
                    ) as u16
                        & 0x8000)
                        != 0
                };
                let ctrl = unsafe {
                    (windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(
                        windows::Win32::UI::Input::KeyboardAndMouse::VK_CONTROL.0 as i32,
                    ) as u16
                        & 0x8000)
                        != 0
                };
                if self.desk_in_corner(idx, lx, ly) {
                    let (scx, scy) = win::cursor_pos();
                    let st = &mut self.desk[idx];
                    st.drag = Some(DeskDrag {
                        kind: DeskDragKind::Resize,
                        start_cursor: (scx, scy),
                        start_pos: st.win.pos,
                        active: true,
                    });
                    unsafe {
                        SetCapture(hwnd);
                    }
                    return;
                }
                // Pressing a file tile in the files organiser starts a drag-out
                // gesture (moves the file to the drop target). A click without
                // movement still activates the tile on release.
                if !self.desk[idx].content.editing
                    && self.desk[idx].kind == WidgetKind::DeskFiles
                {
                    let hit_path = self.desk[idx]
                        .hits
                        .iter()
                        .find(|h| h.contains(lx, ly))
                        .and_then(|h| h.id.strip_prefix("shelf:").map(str::to_string));
                    if let Some(path) = hit_path {
                        // Pressing a file tile starts the OLE drag-out
                        // immediately (4px threshold) so dragging a file to
                        // the desktop, Explorer or the recycle card reacts at
                        // once. If the tile is part of the current selection
                        // the whole selection moves together.
                        let paths = {
                            let st = &self.desk[idx];
                            if !st.content.selected.is_empty()
                                && st
                                    .content
                                    .selected
                                    .iter()
                                    .any(|s| faces_extra::shelf_path_equal(s, &path))
                            {
                                st.content
                                    .selected
                                    .iter()
                                    .map(std::path::PathBuf::from)
                                    .collect()
                            } else {
                                vec![std::path::PathBuf::from(path)]
                            }
                        };
                        let (scx, scy) = win::cursor_pos();
                        self.desk_file_drag = Some(DeskFileDrag {
                            idx,
                            paths,
                            start_cursor: (scx, scy),
                            start_l: (lx, ly),
                            shift,
                            ctrl,
                            active: false,
                        });
                        unsafe {
                            SetCapture(hwnd);
                        }
                        return;
                    }
                }
                // While editing, presses go straight to the text (caret / rows).
                if self.desk[idx].content.editing {
                    if self.desk_click_hit(idx, lx, ly, shift, ctrl) {
                        return;
                    }
                    self.desk_end_edit_idx(idx);
                    return;
                }
                let hit_id = self.desk[idx]
                    .hits
                    .iter()
                    .find(|h| h.contains(lx, ly))
                    .map(|h| h.id.clone());
                let band = self.desk_top_drag_band(idx);
                // File shelf below its header: empty space starts a marquee
                // selection instead of moving the widget.
                if self.desk[idx].kind == WidgetKind::DeskFiles
                    && ly > band
                    && hit_id.is_none()
                {
                    self.desk_begin_marquee(idx, lx, ly, shift, ctrl);
                    return;
                }
                // Whole-widget movement is restricted to the top strip of the
                // widget (a file shelf's header / a plain top edge); anywhere
                // else a press only operates hit regions on release (or starts
                // a file drag / marquee above).
                let top_drag = ly <= band;
                let (scx, scy) = win::cursor_pos();
                let st = &mut self.desk[idx];
                st.drag = Some(DeskDrag {
                    kind: if top_drag {
                        DeskDragKind::Move
                    } else {
                        DeskDragKind::Click
                    },
                    start_cursor: (scx, scy),
                    start_pos: st.win.pos,
                    active: false,
                });
                st.press = Some((lx, ly, shift, ctrl));
                unsafe {
                    SetCapture(hwnd);
                }
            }
            WM_LBUTTONUP => {
                if self.desk[idx].content.marquee_start.is_some() {
                    let active = self.desk[idx].content.marquee_active;
                    let additive = self.desk[idx].content.marquee_add;
                    {
                        let st = &mut self.desk[idx];
                        st.content.marquee_start = None;
                        st.content.marquee = None;
                        st.content.marquee_active = false;
                        st.content.marquee_base.clear();
                        st.glow = DeskGlow::default();
                        st.press = None;
                        if !active && !additive {
                            st.content.selected.clear();
                        }
                        st.ui_need = true;
                    }
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return;
                }
                if self
                    .desk_file_drag
                    .as_ref()
                    .is_some_and(|d| d.idx == idx)
                {
                    let d = self.desk_file_drag.take().unwrap();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    self.desk[idx].glow = DeskGlow::default();
                    self.desk[idx].ui_need = true;
                    let kind = self.desk[idx].kind;
                    let consumed = self.desk_click_hit(idx, d.start_l.0, d.start_l.1, d.shift, d.ctrl);
                    if !consumed && self.desk[idx].content.editing {
                        self.desk_end_edit_idx(idx);
                    } else if !consumed {
                        let st = &mut self.desk[idx];
                        if matches!(kind, WidgetKind::DeskFiles | WidgetKind::DeskApps)
                            && !st.content.selected.is_empty()
                        {
                            st.content.selected.clear();
                        }
                        st.ui_need = true;
                    }
                    return;
                }
                let drag = self.desk[idx].drag.take();
                let press = self.desk[idx].press.take();
                if drag.is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                if let Some(d) = drag {
                    if d.active {
                        self.desk_finish_drag(idx, d);
                    } else if let Some((plx, ply, pshift, pctrl)) = press {
                        self.desk[idx].glow = DeskGlow::default();
                        self.desk[idx].ui_need = true;
                        let consumed = self.desk_click_hit(idx, plx, ply, pshift, pctrl);
                        if !consumed && self.desk[idx].content.editing {
                            self.desk_end_edit_idx(idx);
                        } else if !consumed {
                            let kind = self.desk[idx].kind;
                            let st = &mut self.desk[idx];
                            if matches!(kind, WidgetKind::DeskFiles | WidgetKind::DeskApps)
                                && !st.content.selected.is_empty()
                            {
                                st.content.selected.clear();
                            }
                            st.ui_need = true;
                        }
                    }
                }
            }
            WM_RBUTTONUP => {
                if let Some(d) = self.desk[idx].drag.take() {
                    if d.active {
                        self.desk_finish_drag(idx, d);
                    }
                }
                let cfg_idx = self.desk[idx].cfg;
                let kind = self.desk[idx].kind;
                let lx = (lp.0 & 0xFFFF) as i16 as f32 / scale;
                let ly = ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                if kind == WidgetKind::DeskFiles {
                    let hit_path = self.desk[idx]
                        .hits
                        .iter()
                        .find(|h| h.contains(lx, ly))
                        .and_then(|h| h.id.strip_prefix("shelf:").map(str::to_string));
                    if let Some(path) = hit_path {
                        {
                            let st = &mut self.desk[idx];
                            if !st
                                .content
                                .selected
                                .iter()
                                .any(|s| faces_extra::shelf_path_equal(s, &path))
                            {
                                st.content.selected = vec![path];
                            }
                            st.ui_need = true;
                        }
                        self.show_desk_shelf_item_menu(cfg_idx);
                        return;
                    }
                }
                self.show_desk_widget_menu(cfg_idx);
            }
            WM_RBUTTONDOWN => {}
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
                let (sx, sy) = win::cursor_pos();
                let st = &self.desk[idx];
                let kind = st.kind;
                let size = st.size;
                match kind {
                    WidgetKind::Reminders => {
                        let max = faces::reminder_scroll_max(&st.content, size);
                        let st = &mut self.desk[idx];
                        st.content.scroll = (st.content.scroll
                            - (delta as f32 / 120.0) * faces::REMINDER_ROW)
                            .clamp(0.0, max);
                        st.ui_need = true;
                    }
                    WidgetKind::DeskFiles | WidgetKind::DeskApps => {
                        let row = faces_extra::shelf_row_height(kind, size, &st.content);
                        let max = faces_extra::shelf_scroll_max(kind, size, &st.content, &self.desk_world);
                        let st = &mut self.desk[idx];
                        faces_extra::shelf_scroll_by(
                            &mut st.content,
                            delta as f32 / 120.0,
                            row,
                            max,
                        );
                        st.ui_need = true;
                    }
                    _ => {
                        let _ = (sx, sy);
                    }
                }
            }
            WM_CAPTURECHANGED => {
                {
                    let st = &mut self.desk[idx];
                    if st.content.marquee_start.is_some() || st.content.marquee.is_some() {
                        st.content.marquee_start = None;
                        st.content.marquee = None;
                        st.content.marquee_active = false;
                        st.content.marquee_base.clear();
                        st.glow = DeskGlow::default();
                        st.ui_need = true;
                    }
                }
                if self
                    .desk_file_drag
                    .as_ref()
                    .is_some_and(|d| d.idx == idx)
                {
                    self.desk_file_drag = None;
                    self.desk[idx].press = None;
                    self.desk[idx].glow = DeskGlow::default();
                    self.desk[idx].ui_need = true;
                    return;
                }
                self.desk[idx].press = None;
                if let Some(d) = self.desk[idx].drag.take() {
                    if d.active {
                        self.desk_finish_drag(idx, d);
                    } else {
                        self.desk[idx].glow = DeskGlow::default();
                        self.desk[idx].ui_need = true;
                    }
                }
            }
            _ => {}
        }
    }

    fn desk_drag_move(&mut self, idx: usize) {
        let Some(d) = self.desk[idx].drag.clone() else { return };
        if d.kind != DeskDragKind::Move {
            return;
        }
        let (scx, scy) = win::cursor_pos();
        let (dx, dy) = (scx - d.start_cursor.0, scy - d.start_cursor.1);
        let active = d.active || dx.abs() + dy.abs() >= 4;
        if !active {
            return;
        }
        let kind = self.desk[idx].kind;
        let (nx, ny) = (d.start_pos.0 + dx, d.start_pos.1 + dy);
        let (hwnd, slot, target, size, moved) = {
            let st = &mut self.desk[idx];
            if let Some(dd) = st.drag.as_mut() {
                dd.active = true;
            }
            let moved = st.win.pos != (nx, ny);
            if moved {
                st.win.pos = (nx, ny);
            }
            (st.win.hwnd, st.slot, WIDGET_TARGET_BASE + st.slot, st.win.size, moved)
        };
        if !d.active {
            // The background grab threads pause while a widget is dragged so
            // the drag owns the screen reads and the GPU time.
            if let Some(g) = self.gpu.as_ref() {
                g.set_desk_paused(true);
            }
        }
        let now = Instant::now();
        if moved {
            win::move_window(hwnd, nx, ny, None);
        }
        // Dragging a widget over the dock's attach zone arms the snap; the
        // glowing landing-zone outline shows exactly where it will attach.
        let arm = self.dock_arm_zone((scx, scy));
        let arm_changed = self.set_dock_arm(arm);
        // Live glass under the moving widget: one synchronous, frame-exact
        // grab + render per ~7 ms step — the same cadence as the recycle card
        // drag — so the backdrop refreshes smoothly instead of stepping at
        // ~35 Hz. High-polling mouse moves between steps are coalesced.
        let due = now.duration_since(self.drag_render_at) >= Duration::from_millis(7);
        if arm_changed || (moved && due) {
            self.update_pin_hint(kind, arm, None);
        }
        if moved && due {
            self.drag_render_at = now;
            let margin = self.gpu_margin(target);
            let occluders = self.capture_occluders(target);
            let res = self.gpu.as_mut().map(|g| g.pump_sync(target, (nx, ny), size, margin, &occluders));
            match res {
                Some(Ok(Pump::Published)) => {
                    if let Some(g) = self.gpu.as_mut() {
                        g.errors = 0;
                    }
                }
                Some(Err(e)) => self.gpu_fail(e),
                _ => {}
            }
            // Magnetic snap preview: light the sides that would connect.
            self.desk_update_drag_glow(idx);
            self.render_desktop_widget(slot);
        }
    }

    fn desk_finish_drag(&mut self, idx: usize, drag: DeskDrag) {
        self.pin_hint_hide();
        let preview = self.pin_preview;
        self.pin_preview = false;
        if let Some(g) = self.gpu.as_ref() {
            g.set_desk_paused(false);
            g.request();
        }
        let slot = self.desk[idx].slot;
        if drag.kind == DeskDragKind::Resize {
            let (cx, cy) = win::cursor_pos();
            let st = &self.desk[idx];
            let dx = (cx - st.win.pos.0) as f32 / self.widget_scale();
            let dy = (cy - st.win.pos.1) as f32 / self.widget_scale();
            let cols = if dx > widgets::CELL + widgets::GAP * 0.5 { 2 } else { 1 };
            let rows = if dy > widgets::CELL + widgets::GAP * 0.5 { 2 } else { 1 };
            let mut best = st.size;
            let mut best_score = i32::MAX;
            for s in WidgetSize::ALL {
                if !st.kind.supports(s) {
                    continue;
                }
                let score = (s.cols() - cols).abs() + (s.rows() - rows).abs();
                if score < best_score {
                    best_score = score;
                    best = s;
                }
            }
            let cfg_idx = st.cfg;
            if best != st.size {
                self.desk_set_size(cfg_idx, best);
            } else {
                self.desk[idx].ui_need = true;
                self.render_desktop_widget(slot);
            }
            return;
        }
        if !drag.active {
            self.set_dock_arm(None);
            if preview {
                self.restore_pin_layout();
            }
            self.desk[idx].ui_need = true;
            self.desk[idx].glow = DeskGlow::default();
            self.render_desktop_widget(slot);
            return;
        }
        // Dropped over the dock's attach zone: the widget snaps onto the dock
        // on the side under the cursor (left / right end or above the bar) and
        // turns into a small glass bubble that follows the dock.
        let arm = self.dock_arm_zone(win::cursor_pos());
        self.set_dock_arm(None);
        if let Some(side) = arm {
            for d in &mut self.desk {
                d.glow = DeskGlow::default();
            }
            self.desk[idx].glow = DeskGlow::default();
            self.pin_desktop_widget(idx, side);
            return;
        }
        if preview {
            self.restore_pin_layout();
        }
        // Grid-snapping drop: the preview computed while dragging becomes the
        // saved layout, the dropped widget glides into its cell and both it
        // and its new neighbours flash the connection light.
        let Some((placed, (tcol, trow), sides, neighbours, _strength)) = self.desk_drag_target(idx) else {
            self.desk[idx].ui_need = true;
            self.render_desktop_widget(slot);
            return;
        };
        for (i, (c, r, _h)) in placed.iter().enumerate() {
            if let Some(w) = self.cfg.widgets.get_mut(i) {
                w.col = *c;
                w.row = *r;
            }
        }
        if let Some(w) = self.cfg.widgets.get(self.desk[idx].cfg) {
            crate::log_info!("desktop widgets: {} moved to {},{}", w.kind.id(), w.col, w.row);
        }
        let now = Instant::now();
        let neigh: Vec<(usize, [f32; 4])> = neighbours
            .iter()
            .filter_map(|(k, ns)| self.desk.get(*k).map(|d| (d.slot, *ns)))
            .collect();
        for d in &mut self.desk {
            d.glow = DeskGlow::default();
            d.ui_need = true;
            if d.slot == slot {
                d.flash = Some((now, sides));
            } else if let Some((_, ns)) = neigh.iter().find(|(s, _)| *s == d.slot) {
                d.flash = Some((now, *ns));
            }
        }
        let (ox, oy, cols, _r) = self.desk_grid();
        let hstep = self.desk_hstep(ox, cols);
        let vstep = (widgets::CELL + widgets::GAP) * self.widget_scale();
        let to = (
            ox + (tcol as f32 * hstep).round() as i32,
            oy + (trow as f32 * vstep).round() as i32,
        );
        let from = self.desk[idx].win.pos;
        let glide_max = 2.5 * hstep.max(vstep);
        if from != to && (from.0 - to.0).abs().max((from.1 - to.1).abs()) as f32 <= glide_max {
            self.desk[idx].glide = Some(DeskGlide { from, to, start: now });
        }
        self.cfg_dirty_at = Some(Instant::now());
        self.layout_desk();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        for i in 0..self.desk.len() {
            self.desk[i].ui_need = true;
        }
        for i in 0..self.desk.len() {
            let s = self.desk[i].slot;
            self.render_desktop_widget(s);
        }
    }

    // -- editing ------------------------------------------------------------

    fn desk_keydown(&mut self, hwnd: HWND, vk: u16, shift: bool, ctrl: bool) {
        let Some(idx) = desk_slot_of_window(&self.desk, hwnd) else {
            return;
        };
        if !self.desk[idx].content.editing {
            return;
        }
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let kind = self.desk[idx].kind;
        if kind == WidgetKind::DeskFiles {
            if self.desk[idx].content.rename_path.is_empty() {
                return;
            }
            if ctrl && vk == VK_A.0 {
                let st = &mut self.desk[idx];
                st.content.rename_all = true;
                st.content.caret_on = true;
                st.ui_need = true;
                return;
            }
            if ctrl {
                return;
            }
            match vk {
                x if x == VK_RETURN.0 => self.desk_shelf_commit_rename(idx),
                x if x == VK_ESCAPE.0 => self.desk_end_edit_idx(idx),
                x if x == VK_BACK.0 => {
                    let st = &mut self.desk[idx];
                    if st.content.rename_all {
                        st.content.rename_text.clear();
                        st.content.rename_all = false;
                    } else {
                        st.content.rename_text.pop();
                    }
                    st.content.caret_on = true;
                    st.ui_need = true;
                    self.desk_caret_last = Instant::now();
                }
                x if x == VK_DELETE.0 => {
                    let st = &mut self.desk[idx];
                    if st.content.rename_all {
                        st.content.rename_text.clear();
                        st.content.rename_all = false;
                    }
                    st.content.caret_on = true;
                    st.ui_need = true;
                    self.desk_caret_last = Instant::now();
                }
                _ => {}
            }
            return;
        }
        if !matches!(kind, WidgetKind::Notes | WidgetKind::Reminders) {
            return;
        }
        if kind == WidgetKind::Reminders && self.desk[idx].content.item < 0 {
            return;
        }
        let mut finish = false;
        let mut changed = false;
        {
            let st = &mut self.desk[idx];
            let item = st.content.item;
            let content = &mut st.content;
            let (text, caret, anchor) = if item >= 0 && (item as usize) < content.items.len() {
                (&mut content.items[item as usize].text, &mut content.caret, &mut content.anchor)
            } else {
                (&mut content.text, &mut content.caret, &mut content.anchor)
            };
            let len = desk_char_count(text);
            if *caret > len {
                *caret = len;
            }
            if let Some(a) = *anchor {
                if a > len {
                    *anchor = Some(len);
                }
            }
            let sel = anchor.map(|a| (a.min(*caret), a.max(*caret))).filter(|(a, b)| a != b);
            let delete_sel = |text: &mut String, anchor: &mut Option<usize>, caret: &mut usize, sel: (usize, usize)| {
                let (a, b) = sel;
                let (ba, bb) = (desk_byte_at(text, a), desk_byte_at(text, b));
                text.replace_range(ba..bb, "");
                *caret = a;
                *anchor = None;
            };
            if ctrl {
                // Ctrl+B/C/V/A/X are not handled: keep the plain navigation only.
                match vk {
                    x if x == VK_A.0 => {
                        *anchor = Some(0);
                        *caret = len;
                    }
                    _ => {}
                }
                changed = true; // let the blink timer refresh the caret
            } else {
                match vk {
                    x if x == VK_BACK.0 => {
                        if let Some(s) = sel {
                            delete_sel(text, anchor, caret, s);
                        } else if *caret > 0 {
                            let c = *caret - 1;
                            let (a, b) = (desk_byte_at(text, c), desk_byte_at(text, *caret));
                            text.replace_range(a..b, "");
                            *caret = c;
                        }
                        *anchor = None;
                        changed = true;
                    }
                    x if x == VK_DELETE.0 => {
                        if let Some(s) = sel {
                            delete_sel(text, anchor, caret, s);
                        } else if *caret < len {
                            let (a, b) = (desk_byte_at(text, *caret), desk_byte_at(text, *caret + 1));
                            text.replace_range(a..b, "");
                        }
                        *anchor = None;
                        changed = true;
                    }
                    x if x == VK_LEFT.0 => {
                        let old = *caret;
                        *caret = if let Some((a, _)) = sel { a } else { old.saturating_sub(1) };
                        if shift {
                            if anchor.is_none() {
                                *anchor = Some(old);
                            }
                        } else {
                            *anchor = None;
                        }
                        changed = true;
                    }
                    x if x == VK_RIGHT.0 => {
                        let old = *caret;
                        *caret = if let Some((_, b)) = sel { b } else { (old + 1).min(len) };
                        if shift {
                            if anchor.is_none() {
                                *anchor = Some(old);
                            }
                        } else {
                            *anchor = None;
                        }
                        changed = true;
                    }
                    x if x == VK_HOME.0 => {
                        let old = *caret;
                        *caret = 0;
                        *anchor = if shift { Some(anchor.unwrap_or(old)) } else { None };
                        changed = true;
                    }
                    x if x == VK_END.0 => {
                        let old = *caret;
                        *caret = len;
                        *anchor = if shift { Some(anchor.unwrap_or(old)) } else { None };
                        changed = true;
                    }
                    x if x == VK_RETURN.0 => {
                        if kind == WidgetKind::Notes {
                            if let Some(s) = sel {
                                delete_sel(text, anchor, caret, s);
                            }
                            let b = desk_byte_at(text, *caret);
                            text.insert(b, '\n');
                            *caret += 1;
                            *anchor = None;
                            changed = true;
                        } else {
                            finish = true;
                        }
                    }
                    x if x == VK_ESCAPE.0 || x == VK_TAB.0 => finish = true,
                    _ => {}
                }
            }
            // Update the scroll of the reminder list while typing in the
            // edited row.
            if changed && kind == WidgetKind::Reminders && st.content.item >= 0 {
                let item_i = st.content.item as usize;
                let row_top = faces::REMINDER_TOP + item_i as f32 * faces::REMINDER_ROW - st.content.scroll;
                if row_top < faces::REMINDER_TOP {
                    st.content.scroll -= faces::REMINDER_TOP - row_top;
                }
                let row_bottom = row_top + faces::REMINDER_ROW;
                let view_bottom = st.size.height() - faces::REMINDER_BOTTOM;
                if row_bottom > view_bottom {
                    st.content.scroll += row_bottom - view_bottom;
                }
                st.content.scroll = st.content.scroll.clamp(0.0, faces::reminder_scroll_max(&st.content, st.size));
            }
            st.content.caret_on = true;
            st.ui_need = true;
        }
        if finish {
            self.desk_end_edit_idx(idx);
            return;
        }
        if changed {
            self.desk_caret_last = Instant::now();
            self.desk_store(idx);
        }
    }

    fn desk_char(&mut self, hwnd: HWND, ch: char) {
        if (ch as u32) < 0x20 || ch == '\u{7f}' {
            return;
        }
        let Some(idx) = desk_slot_of_window(&self.desk, hwnd) else {
            return;
        };
        if !self.desk[idx].content.editing {
            return;
        }
        let kind = self.desk[idx].kind;
        if kind == WidgetKind::DeskFiles {
            if self.desk[idx].content.rename_path.is_empty() {
                return;
            }
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                return;
            }
            {
                let st = &mut self.desk[idx];
                if st.content.rename_all {
                    st.content.rename_text.clear();
                    st.content.rename_all = false;
                }
                if st.content.rename_text.chars().count() >= 180 {
                    return;
                }
                st.content.rename_text.push(ch);
                st.content.caret_on = true;
                st.ui_need = true;
            }
            self.desk_caret_last = Instant::now();
            return;
        }
        if !matches!(kind, WidgetKind::Notes | WidgetKind::Reminders) {
            return;
        }
        if kind == WidgetKind::Reminders && self.desk[idx].content.item < 0 {
            return;
        }
        {
            let st = &mut self.desk[idx];
            let item = st.content.item;
            let content = &mut st.content;
            let (text, caret, anchor) = if item >= 0 && (item as usize) < content.items.len() {
                (&mut content.items[item as usize].text, &mut content.caret, &mut content.anchor)
            } else {
                (&mut content.text, &mut content.caret, &mut content.anchor)
            };
            let len = desk_char_count(text);
            if *caret > len {
                *caret = len;
            }
            if let Some(a) = *anchor {
                let (mut lo, mut hi) = (a.min(*caret), a.max(*caret));
                hi = hi.min(len);
                lo = lo.min(hi);
                if lo != hi {
                    let (ba, bb) = (desk_byte_at(text, lo), desk_byte_at(text, hi));
                    text.replace_range(ba..bb, "");
                    *caret = lo;
                }
                *anchor = None;
            }
            if desk_char_count(text) >= 2000 {
                return;
            }
            let b = desk_byte_at(text, *caret);
            text.insert(b, ch);
            *caret += 1;
            st.content.caret_on = true;
            st.ui_need = true;
        }
        self.desk_caret_last = Instant::now();
        self.desk_store(idx);
    }

    fn desk_kill_focus(&mut self, hwnd: HWND) {
        let Some(idx) = desk_slot_of_window(&self.desk, hwnd) else {
            return;
        };
        if self.desk[idx].content.editing {
            self.desk_end_edit_idx(idx);
        }
    }

    // -- menus & structural edits -------------------------------------------

    fn show_desk_widget_menu(&mut self, cfg_idx: usize) {
        self.desk_end_edit_all();
        let Some(w) = self.cfg.widgets.get(cfg_idx).cloned() else {
            return;
        };
        let en = !self.tr.zh;
        let kind = w.kind;
        let mut items: Vec<MenuItem> = Vec::new();
        let mut actions: Vec<MenuAction> = Vec::new();
        let sizes: Vec<WidgetSize> = WidgetSize::ALL
            .iter()
            .copied()
            .filter(|&s| kind.supports(s))
            .collect();
        if sizes.len() > 1 && kind != WidgetKind::DeskFiles {
            for &s in &sizes {
                let label = if en {
                    format!("Size: {}", s.name(true))
                } else {
                    format!("尺寸：{}", s.name(false))
                };
                let label = if s == w.size {
                    if en {
                        format!("{label} (current)")
                    } else {
                        format!("{label}（当前）")
                    }
                } else {
                    label
                };
                items.push(MenuItem::new(label, MenuIcon::Grid));
                actions.push(MenuAction::WidgetSize(cfg_idx, s));
            }
            if let Some(last) = items.last_mut() {
                last.sep_after = true;
            }
        }
        match kind {
            WidgetKind::Photos => {
                items.push(MenuItem::new(
                    if en { "Choose photo folder…" } else { "选择照片文件夹…" },
                    MenuIcon::Folder,
                ));
                actions.push(MenuAction::WidgetPhotoFolder(cfg_idx));
                items.push(MenuItem::new(
                    if en { "Choose photo…" } else { "选择照片…" },
                    MenuIcon::Image,
                ));
                actions.push(MenuAction::WidgetPhotoFile(cfg_idx));
                items.push(MenuItem::new(
                    if en { "Open photo" } else { "打开照片" },
                    MenuIcon::Open,
                ));
                actions.push(MenuAction::WidgetOpenPhoto(cfg_idx));
                if let Some(last) = items.last_mut() {
                    last.sep_after = true;
                }
            }
            WidgetKind::DeskFiles => {
                let mut size_sub = Vec::new();
                for s in &sizes {
                    let label = if en {
                        s.name(true).to_string()
                    } else {
                        s.name(false).to_string()
                    };
                    menu_push(
                        &mut size_sub,
                        &mut actions,
                        MenuItem::new(label, MenuIcon::Grid).checked(*s == w.size),
                        MenuAction::WidgetSize(cfg_idx, *s),
                    );
                }
                if sizes.len() > 1 {
                    items.push(
                        MenuItem::new(if en { "Size" } else { "尺寸" }, MenuIcon::Grid)
                            .submenu(size_sub),
                    );
                }
                let mut view_sub = Vec::new();
                menu_push(
                    &mut view_sub,
                    &mut actions,
                    MenuItem::new(if en { "Icon view" } else { "图标视图" }, MenuIcon::Grid)
                        .checked(!w.content.view_list),
                    MenuAction::WidgetShelfSetView(cfg_idx, false),
                );
                menu_push(
                    &mut view_sub,
                    &mut actions,
                    MenuItem::new(if en { "List view" } else { "列表视图" }, MenuIcon::ListView)
                        .checked(w.content.view_list),
                    MenuAction::WidgetShelfSetView(cfg_idx, true),
                );
                menu_push(
                    &mut view_sub,
                    &mut actions,
                    MenuItem::new(
                        if en {
                            if w.content.hide_names { "Show names" } else { "Hide names" }
                        } else if w.content.hide_names {
                            "显示名称"
                        } else {
                            "隐藏名称"
                        },
                        if w.content.hide_names { MenuIcon::Eye } else { MenuIcon::Hide },
                    )
                    .checked(w.content.hide_names),
                    MenuAction::WidgetToggleNames(cfg_idx),
                );
                items.push(
                    MenuItem::new(if en { "View" } else { "视图" }, MenuIcon::Grid)
                        .submenu(view_sub),
                );
                let mut sort_sub = Vec::new();
                for (mode, en_l, zh_l, icon) in [
                    (0u8, "By name", "按名称", MenuIcon::SortName),
                    (1u8, "By date", "按修改时间", MenuIcon::SortDate),
                    (2u8, "By size", "按大小", MenuIcon::SortSize),
                    (3u8, "By type", "按类型", MenuIcon::SortType),
                ] {
                    let mut label = if en { en_l.to_string() } else { zh_l.to_string() };
                    if w.content.sort_mode == mode && w.content.sort_desc {
                        label.push_str(if en { " (desc)" } else { "（降序）" });
                    }
                    menu_push(
                        &mut sort_sub,
                        &mut actions,
                        MenuItem::new(label, icon).checked(w.content.sort_mode == mode),
                        MenuAction::WidgetShelfSetSort(cfg_idx, mode),
                    );
                }
                items.push(
                    MenuItem::new(if en { "Sort" } else { "排序" }, MenuIcon::Sort)
                        .submenu(sort_sub),
                );
                let mut filter_sub = Vec::new();
                let filter_icons = [
                    MenuIcon::FilterAll,
                    MenuIcon::FilterDoc,
                    MenuIcon::FilterPic,
                    MenuIcon::FilterFolder,
                    MenuIcon::FilterOther,
                ];
                for (i, &(tag, en_l, zh_l)) in faces_extra::FILTERS.iter().enumerate() {
                    menu_push(
                        &mut filter_sub,
                        &mut actions,
                        MenuItem::new(if en { en_l } else { zh_l }, filter_icons[i])
                            .checked(w.content.text == tag),
                        MenuAction::WidgetShelfSetFilter(cfg_idx, tag),
                    );
                }
                items.push(
                    MenuItem::new(if en { "Filter" } else { "筛选" }, MenuIcon::Filter)
                        .submenu(filter_sub),
                );
                if let Some(last) = items.last_mut() {
                    last.sep_after = true;
                }
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(
                        if en { "Choose folder…" } else { "选择文件夹…" },
                        MenuIcon::FolderChoose,
                    ),
                    MenuAction::WidgetShelfChooseFolder(cfg_idx),
                );
                if !w.content.folder.trim().is_empty() {
                    menu_push(
                        &mut items,
                        &mut actions,
                        MenuItem::new(
                            if en { "Use desktop" } else { "恢复桌面默认" },
                            MenuIcon::Desktop,
                        ),
                        MenuAction::WidgetShelfUseDesktop(cfg_idx),
                    );
                }
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(
                        if en { "Open in Explorer" } else { "在资源管理器中打开" },
                        MenuIcon::Folder,
                    ),
                    MenuAction::WidgetShelfOpenFolder(cfg_idx),
                );
                if let Some(last) = items.last_mut() {
                    last.sep_after = true;
                }
                if !shelf::clipboard_paths().is_empty() {
                    menu_push(
                        &mut items,
                        &mut actions,
                        MenuItem::new(if en { "Paste" } else { "粘贴" }, MenuIcon::Paste)
                            .shortcut("Ctrl+V"),
                        MenuAction::WidgetShelfPaste(cfg_idx),
                    );
                }
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(if en { "Refresh" } else { "刷新" }, MenuIcon::Refresh),
                    MenuAction::WidgetShelfRefresh,
                );
                if let Some(last) = items.last_mut() {
                    last.sep_after = true;
                }
            }
            WidgetKind::DeskApps => {
                let hide = w.content.hide_names;
                items.push(MenuItem::new(
                    match (hide, en) {
                        (true, true) => "Show names",
                        (true, false) => "显示名称",
                        (false, true) => "Hide names",
                        (false, false) => "隐藏名称",
                    },
                    MenuIcon::Eye,
                ));
                actions.push(MenuAction::WidgetToggleNames(cfg_idx));
                items.push(MenuItem::new(
                    if en { "Open desktop folder" } else { "打开桌面文件夹" },
                    MenuIcon::Folder,
                ));
                actions.push(MenuAction::WidgetOpenDesktop);
                if let Some(last) = items.last_mut() {
                    last.sep_after = true;
                }
            }
            WidgetKind::Clock | WidgetKind::Digital if widgets::has_world_clocks(kind, w.size) => {
                items.push(MenuItem::new(
                    if en { "Change city…" } else { "更换城市…" },
                    MenuIcon::Globe,
                ));
                actions.push(MenuAction::WidgetCities(cfg_idx, 0));
                if let Some(last) = items.last_mut() {
                    last.sep_after = true;
                }
            }
            WidgetKind::Music => {
                let playing = self
                    .desk_world
                    .media
                    .as_ref()
                    .is_some_and(|m| m.active && m.playing);
                items.push(MenuItem::new(
                    match (playing, en) {
                        (true, true) => "Pause",
                        (true, false) => "暂停",
                        (false, true) => "Play",
                        (false, false) => "播放",
                    },
                    if playing { MenuIcon::Pause } else { MenuIcon::Play },
                ));
                actions.push(MenuAction::WidgetMusic(0));
                items.push(MenuItem::new(
                    if en { "Previous" } else { "上一首" },
                    MenuIcon::SkipBack,
                ));
                actions.push(MenuAction::WidgetMusic(-1));
                items.push(MenuItem::new(
                    if en { "Next" } else { "下一首" },
                    MenuIcon::SkipForward,
                ));
                actions.push(MenuAction::WidgetMusic(1));
                if let Some(last) = items.last_mut() {
                    last.sep_after = true;
                }
            }
            _ => {}
        }
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en { "Snap to dock" } else { "吸附到 Dock" },
                MenuIcon::Pin,
            ),
            MenuAction::WidgetPin(cfg_idx),
        );
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en { "Add widget" } else { "添加组件" },
                MenuIcon::Plus,
            ),
            MenuAction::WidgetAddMenu,
        );
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en { "Remove widget" } else { "移除组件" },
                MenuIcon::Remove,
            )
            .danger(),
            MenuAction::WidgetRemove(cfg_idx),
        );
        self.show_custom_menu(items, actions);
    }

    /// Context menu for a selected file/folder inside a file organizer.
    fn show_desk_shelf_item_menu(&mut self, cfg_idx: usize) {
        self.desk_end_edit_all();
        let en = !self.tr.zh;
        let count = self
            .desk
            .iter()
            .find(|d| d.cfg == cfg_idx)
            .map(|d| d.content.selected.len())
            .unwrap_or(0);
        let suffix = if count > 1 {
            format!(" ({count})")
        } else {
            String::new()
        };
        let mut items: Vec<MenuItem> = Vec::new();
        let mut actions: Vec<MenuAction> = Vec::new();
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en {
                    format!("Open{suffix}")
                } else {
                    format!("打开{suffix}")
                },
                MenuIcon::Open,
            )
            .shortcut("Enter"),
            MenuAction::WidgetShelfOpenSelected(cfg_idx),
        );
        let mut open_with = Vec::new();
        menu_push(
            &mut open_with,
            &mut actions,
            MenuItem::new(
                if en { "Choose another app…" } else { "选择其他应用…" },
                MenuIcon::OpenWith,
            ),
            MenuAction::WidgetShelfOpenWith(cfg_idx),
        );
        menu_push(
            &mut open_with,
            &mut actions,
            MenuItem::new(
                if en { "Open in Notepad" } else { "用记事本打开" },
                MenuIcon::Rename,
            ),
            MenuAction::WidgetShelfOpenNotepad(cfg_idx),
        );
        items.push(
            MenuItem::new(if en { "Open with" } else { "打开方式" }, MenuIcon::OpenWith)
                .submenu(open_with),
        );
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en { "Show in Explorer" } else { "打开文件所在的位置" },
                MenuIcon::Reveal,
            ),
            MenuAction::WidgetShelfRevealSelected(cfg_idx),
        );
        let mut compress = Vec::new();
        menu_push(
            &mut compress,
            &mut actions,
            MenuItem::new(
                if en { "ZIP archive" } else { "ZIP 压缩文件" },
                MenuIcon::Compress,
            ),
            MenuAction::WidgetShelfCompress(cfg_idx, "zip"),
        );
        menu_push(
            &mut compress,
            &mut actions,
            MenuItem::new(
                if en { "TAR.GZ archive" } else { "TAR.GZ 压缩归档" },
                MenuIcon::Compress,
            ),
            MenuAction::WidgetShelfCompress(cfg_idx, "tar.gz"),
        );
        items.push(
            MenuItem::new(if en { "Compress to" } else { "压缩到" }, MenuIcon::Compress)
                .submenu(compress),
        );
        if let Some(last) = items.last_mut() {
            last.sep_after = true;
        }
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en { "Copy file address" } else { "复制文件地址" },
                MenuIcon::CopyPath,
            )
            .shortcut("Ctrl+Shift+C"),
            MenuAction::WidgetShelfCopyPath(cfg_idx),
        );
        if let Some(last) = items.last_mut() {
            last.sep_after = true;
        }
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(if en { "Cut" } else { "剪切" }, MenuIcon::Cut)
                .shortcut("Ctrl+X"),
            MenuAction::WidgetShelfCopySelected(cfg_idx, true),
        );
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(if en { "Copy" } else { "复制" }, MenuIcon::Copy)
                .shortcut("Ctrl+C"),
            MenuAction::WidgetShelfCopySelected(cfg_idx, false),
        );
        if let Some(last) = items.last_mut() {
            last.sep_after = true;
        }
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en { "Create shortcut" } else { "创建快捷方式" },
                MenuIcon::Shortcut,
            ),
            MenuAction::WidgetShelfCreateShortcut(cfg_idx),
        );
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(if en { "Delete" } else { "删除" }, MenuIcon::Delete)
                .shortcut("Delete")
                .danger(),
            MenuAction::WidgetShelfDeleteSelected(cfg_idx),
        );
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(if en { "Rename" } else { "重命名" }, MenuIcon::Rename)
                .shortcut("F2"),
            MenuAction::WidgetShelfRename(cfg_idx),
        );
        if let Some(last) = items.last_mut() {
            last.sep_after = true;
        }
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en { "Move to desktop" } else { "移回桌面" },
                MenuIcon::MoveToDesktop,
            ),
            MenuAction::WidgetShelfMoveToDesktop(cfg_idx),
        );
        if let Some(last) = items.last_mut() {
            last.sep_after = true;
        }
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(if en { "Properties" } else { "属性" }, MenuIcon::Properties)
                .shortcut("Alt+Enter"),
            MenuAction::WidgetShelfPropertiesSelected(cfg_idx),
        );
        if let Some(last) = items.last_mut() {
            last.sep_after = true;
        }
        let mut more = Vec::new();
        menu_push(
            &mut more,
            &mut actions,
            MenuItem::new(if en { "Select all" } else { "全选" }, MenuIcon::Check)
                .shortcut("Ctrl+A"),
            MenuAction::WidgetShelfSelectAll(cfg_idx),
        );
        menu_push(
            &mut more,
            &mut actions,
            MenuItem::new(
                if en { "Clear selection" } else { "取消选择" },
                MenuIcon::Remove,
            ),
            MenuAction::WidgetShelfClearSelection(cfg_idx),
        );
        menu_push(
            &mut more,
            &mut actions,
            MenuItem::new(
                if en { "Copy file names" } else { "复制文件名" },
                MenuIcon::CopyPath,
            ),
            MenuAction::WidgetShelfCopyNames(cfg_idx),
        );
        menu_push(
            &mut more,
            &mut actions,
            MenuItem::new(
                if en { "Open terminal here" } else { "在终端中打开" },
                MenuIcon::OpenWith,
            ),
            MenuAction::WidgetShelfOpenTerminal(cfg_idx),
        );
        items.push(
            MenuItem::new(if en { "Show more options" } else { "显示更多选项" }, MenuIcon::More)
                .submenu(more),
        );
        self.show_custom_menu(items, actions);
    }

    fn show_desk_city_menu(&mut self, cfg_idx: usize, slot: usize) {
        self.desk_end_edit_all();
        let en = !self.tr.zh;
        let mut items = Vec::new();
        let mut actions = Vec::new();
        for c in &tz::WORLD_CITIES {
            items.push(MenuItem::new(desk_city_label(c.name, en), MenuIcon::Globe));
            actions.push(MenuAction::WidgetSetCity(cfg_idx, slot, c.name));
        }
        self.show_custom_menu(items, actions);
    }

    fn show_desk_add_menu(&mut self) {
        let en = !self.tr.zh;
        let mut items = Vec::new();
        let mut actions = Vec::new();
        for kind in WidgetKind::ALL {
            items.push(MenuItem::new(kind.name(en), MenuIcon::Plus));
            actions.push(MenuAction::WidgetAdd(kind));
        }
        self.show_custom_menu(items, actions);
    }

    fn desk_add_widget(&mut self, kind: WidgetKind) {
        if self.cfg.widgets.len() + self.cfg.dock_pinned.len() >= widgets::MAX_WIDGETS
            || !self.gpu_full()
        {
            return;
        }
        let size = kind.default_size();
        let (_ox, _oy, cols, rows) = self.desk_grid();
        // First free cell on the current grid.
        let mut slots: Vec<widgets::WidgetGridSlot> = self
            .cfg
            .widgets
            .iter()
            .map(|w| widgets::WidgetGridSlot {
                size: w.size,
                saved_col: w.col,
                saved_row: w.row,
                ..Default::default()
            })
            .collect();
        widgets::refit_grid(&mut slots, cols, rows);
        let mut free: Option<(i32, i32)> = None;
        'outer: for r in 0..rows {
            for c in 0..cols {
                if c + size.cols() > cols || r + size.rows() > rows {
                    continue;
                }
                let clash = slots.iter().any(|s| {
                    !s.overflow_hidden
                        && c < s.col + s.size.cols()
                        && s.col < c + size.cols()
                        && r < s.row + s.size.rows()
                        && s.row < r + size.rows()
                });
                if !clash {
                    free = Some((c, r));
                    break 'outer;
                }
            }
        }
        let Some((col, row)) = free else {
            crate::log_info!("desktop widgets: no free grid cell for {}", kind.id());
            return;
        };
        self.cfg.widgets.push(WidgetCfg::new(kind, size, col, row));
        self.cfg_dirty_at = Some(Instant::now());
        self.ensure_desktop_widgets();
        self.layout_desk();
        self.update_targets();
        self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        for i in 0..self.desk.len() {
            if self.desk[i].cfg == self.cfg.widgets.len() - 1 {
                self.desk[i].ui_need = true;
                let slot = self.desk[i].slot;
                self.render_desktop_widget(slot);
            }
        }
        self.desk_last_shelf = Instant::now() - Duration::from_secs(3600);
        self.desk_last_bt = Instant::now() - Duration::from_secs(3600);
    }

    fn desk_remove_widget(&mut self, cfg_idx: usize) {
        if cfg_idx >= self.cfg.widgets.len() {
            return;
        }
        self.desk_end_edit_all();
        self.cfg.widgets.remove(cfg_idx);
        self.cfg_dirty_at = Some(Instant::now());
        if let Some(pos) = self.desk.iter().position(|d| d.cfg == cfg_idx) {
            let st = self.desk.remove(pos);
            let hwnd = st.win.hwnd;
            let slot = st.slot;
            win::hide_window(hwnd);
            drop(st);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            if let Some(g) = self.gpu.as_mut() {
                g.detach(WIDGET_TARGET_BASE + slot);
            }
        }
        for d in &mut self.desk {
            if d.cfg > cfg_idx {
                d.cfg -= 1;
            }
        }
        if self.desk.is_empty() && self.dock_pins.is_empty() {
            self.teardown_desktop_widgets(true);
            return;
        }
        self.layout_desk();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        for i in 0..self.desk.len() {
            self.desk[i].ui_need = true;
            let s = self.desk[i].slot;
            self.render_desktop_widget(s);
        }
    }

    fn desk_set_size(&mut self, cfg_idx: usize, size: WidgetSize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let kind = self.desk[idx].kind;
        if !kind.supports(size) || self.desk[idx].size == size {
            return;
        }
        self.desk_end_edit_all();
        let (w, h) = Self::desk_phys_size(size, self.widget_scale());
        let keep = self.desk[idx].win.pos;
        if !self.desk[idx].win.resize(w, h) {
            return;
        }
        let hwnd = self.desk[idx].win.hwnd;
        self.desk[idx].win.pos = keep;
        self.desk[idx].size = size;
        self.desk[idx].ui_need = true;
        win::resize_window(hwnd, keep.0, keep.1, w as i32, h as i32, None);
        if let Some(c) = self.cfg.widgets.get_mut(cfg_idx) {
            c.size = size;
        }
        self.cfg_dirty_at = Some(Instant::now());
        self.layout_desk();
        self.update_targets();
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
        self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        for i in 0..self.desk.len() {
            self.desk[i].ui_need = true;
            let s = self.desk[i].slot;
            self.render_desktop_widget(s);
        }
    }

    // -- menu action helpers ------------------------------------------------

    fn desk_photo_changed(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        {
            let st = &mut self.desk[idx];
            st.content.image = None;
            st.content.image_key.clear();
            st.ui_need = true;
        }
        self.desk_store(idx);
        let slot = self.desk[idx].slot;
        self.render_desktop_widget(slot);
    }

    fn desk_photo_folder(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let Some(dir) = photos::choose_folder(hwnd) else {
            return;
        };
        self.desk[idx].content.folder = dir;
        self.desk[idx].content.photo.clear();
        self.desk_photo_changed(cfg_idx);
    }

    fn desk_photo_file(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let start = photos::folder_to_use(&self.desk[idx].content);
        let Some(path) = photos::choose_photo(hwnd, &start) else {
            return;
        };
        self.desk[idx].content.photo = path;
        self.desk_photo_changed(cfg_idx);
    }

    fn desk_open_photo(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let content = &self.desk[idx].content;
        let target = if !content.photo.is_empty() {
            content.photo.clone()
        } else {
            photos::folder_to_use(content)
        };
        if !target.is_empty() {
            photos::open_photo(&target);
        }
    }

    fn desk_toggle_names(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        {
            let st = &mut self.desk[idx];
            st.content.hide_names = !st.content.hide_names;
            faces_extra::shelf_reset_scroll(&mut st.content);
            st.ui_need = true;
        }
        self.desk_store(idx);
        let slot = self.desk[idx].slot;
        self.render_desktop_widget(slot);
    }

    fn desk_open_desktop_folder(&mut self) {
        if let Some(dir) = shelf::desktop_dirs().into_iter().next() {
            shelf::open_item(&dir);
        }
    }

    // -- file organizer actions ---------------------------------------------

    fn desk_shelf_choose_folder(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let start = {
            let f = &self.desk[idx].content.folder;
            if !f.trim().is_empty() {
                f.clone()
            } else {
                shelf::desktop_dirs().into_iter().next().unwrap_or_default()
            }
        };
        let Some(dir) = shelf::choose_folder(hwnd, &start) else {
            return;
        };
        {
            let st = &mut self.desk[idx];
            st.content.folder = dir;
            faces_extra::shelf_reset_scroll(&mut st.content);
            st.content.selected.clear();
            st.content.order.clear();
            st.ui_need = true;
        }
        self.desk_store(idx);
        self.desk_last_shelf = Instant::now() - Duration::from_secs(3600);
        let slot = self.desk[idx].slot;
        self.render_desktop_widget(slot);
    }

    fn desk_shelf_use_desktop(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        {
            let st = &mut self.desk[idx];
            st.content.folder.clear();
            faces_extra::shelf_reset_scroll(&mut st.content);
            st.content.selected.clear();
            st.content.order.clear();
            st.ui_need = true;
        }
        self.desk_store(idx);
        self.desk_last_shelf = Instant::now() - Duration::from_secs(3600);
        let slot = self.desk[idx].slot;
        self.render_desktop_widget(slot);
    }

    fn desk_shelf_open_folder(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let folder = self.desk[idx].content.folder.trim().to_string();
        let target = if folder.is_empty() {
            shelf::desktop_dirs().into_iter().next().unwrap_or_default()
        } else {
            folder
        };
        if !target.is_empty() {
            shelf::open_item(&target);
        }
    }

    fn desk_shelf_set_view(&mut self, cfg_idx: usize, list: bool) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        {
            let st = &mut self.desk[idx];
            if st.content.view_list == list {
                return;
            }
            st.content.view_list = list;
            faces_extra::shelf_reset_scroll(&mut st.content);
            st.ui_need = true;
        }
        self.desk_store(idx);
        let slot = self.desk[idx].slot;
        self.render_desktop_widget(slot);
    }

    fn desk_shelf_set_sort(&mut self, cfg_idx: usize, mode: u8) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        {
            let st = &mut self.desk[idx];
            if st.content.sort_mode == mode && st.content.order.is_empty() {
                st.content.sort_desc = !st.content.sort_desc;
            } else {
                st.content.sort_mode = mode.min(3);
                st.content.sort_desc = false;
            }
            st.content.order.clear();
            faces_extra::shelf_reset_scroll(&mut st.content);
            st.ui_need = true;
        }
        self.desk_store(idx);
        let slot = self.desk[idx].slot;
        self.render_desktop_widget(slot);
    }

    fn desk_shelf_set_filter(&mut self, cfg_idx: usize, tag: &str) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        {
            let st = &mut self.desk[idx];
            st.content.text = tag.to_string();
            faces_extra::shelf_reset_scroll(&mut st.content);
            st.ui_need = true;
        }
        self.desk_store(idx);
        let slot = self.desk[idx].slot;
        self.render_desktop_widget(slot);
    }

    fn desk_shelf_selected_paths(&self, idx: usize) -> Vec<String> {
        self.desk
            .get(idx)
            .map(|st| st.content.selected.clone())
            .unwrap_or_default()
    }

    fn desk_shelf_open_selected(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        for path in self.desk_shelf_selected_paths(idx) {
            shelf::open_item(&path);
        }
    }

    fn desk_shelf_reveal_selected(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        for path in self.desk_shelf_selected_paths(idx) {
            shelf::reveal_item(&path);
        }
    }

    fn desk_shelf_open_with(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        if let Some(path) = self.desk_shelf_selected_paths(idx).into_iter().next() {
            shelf::open_with_dialog(&path);
        }
    }

    fn desk_shelf_open_notepad(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        if let Some(path) = self.desk_shelf_selected_paths(idx).into_iter().next() {
            shelf::open_in_notepad(&path);
        }
    }

    fn desk_shelf_compress(&mut self, cfg_idx: usize, format: &str) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let paths = self.desk_shelf_selected_paths(idx);
        if shelf::compress_paths(&paths, format) {
            self.shelf_toast("已压缩", "Compressed");
            self.desk_shelf_refresh();
        } else {
            self.shelf_toast("压缩失败", "Compression failed");
        }
    }

    fn desk_shelf_copy_names(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let names: Vec<String> = self
            .desk_shelf_selected_paths(idx)
            .iter()
            .filter_map(|p| {
                std::path::Path::new(p)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
            })
            .collect();
        if !names.is_empty() && shelf::copy_text_to_clipboard(hwnd, &names.join("\r\n")) {
            self.shelf_toast("已复制文件名", "Names copied");
        }
    }

    fn desk_shelf_create_shortcut(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let paths = self.desk_shelf_selected_paths(idx);
        let any = paths.iter().any(|p| shelf::create_shortcut(p));
        if any {
            self.shelf_toast("已创建快捷方式", "Shortcut created");
            self.desk_shelf_refresh();
        } else {
            self.shelf_toast("创建快捷方式失败", "Could not create shortcut");
        }
    }

    fn desk_shelf_move_to_desktop(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let paths = self.desk_shelf_selected_paths(idx);
        if shelf::move_to_desktop(hwnd, &paths) {
            if let Some(st) = self.desk.get_mut(idx) {
                st.content.selected.clear();
                st.ui_need = true;
            }
            self.shelf_toast("已移至桌面", "Moved to desktop");
            self.desk_shelf_refresh();
        }
    }

    fn desk_shelf_open_terminal(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let dir = self
            .desk_shelf_selected_paths(idx)
            .into_iter()
            .next()
            .and_then(|p| {
                let path = std::path::Path::new(&p);
                if path.is_dir() {
                    Some(path.to_string_lossy().to_string())
                } else {
                    path.parent().map(|d| d.to_string_lossy().to_string())
                }
            })
            .or_else(|| {
                let f = self.desk[idx].content.folder.trim();
                (!f.is_empty()).then(|| f.to_string())
            })
            .or_else(|| shelf::desktop_dirs().into_iter().next());
        if let Some(dir) = dir {
            shelf::open_terminal(&dir);
        }
    }

    fn desk_shelf_begin_rename(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let Some(path) = self.desk_shelf_selected_paths(idx).into_iter().next() else {
            return;
        };
        let name = std::path::Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.is_empty() {
            return;
        }
        {
            let st = &mut self.desk[idx];
            st.content.editing = true;
            st.content.rename_path = path;
            st.content.rename_text = name;
            st.content.rename_all = true;
            st.content.caret_on = true;
            st.ui_need = true;
        }
        self.desk_focus_edit(idx);
    }

    fn desk_shelf_commit_rename(&mut self, idx: usize) {
        let (path, new_name) = {
            let st = &self.desk[idx];
            (
                st.content.rename_path.clone(),
                st.content.rename_text.trim().to_string(),
            )
        };
        if path.is_empty() {
            self.desk_end_edit_idx(idx);
            return;
        }
        let src = std::path::PathBuf::from(&path);
        let old_name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if new_name.is_empty() || new_name == old_name {
            self.desk_end_edit_idx(idx);
            return;
        }
        if new_name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            self.shelf_toast("名称包含无效字符", "Invalid file name");
            return;
        }
        let Some(parent) = src.parent() else {
            self.desk_end_edit_idx(idx);
            return;
        };
        let dst = parent.join(&new_name);
        let dst_s = dst.to_string_lossy().to_string();
        if !faces_extra::shelf_path_equal(&dst_s, &path) && dst.exists() {
            self.shelf_toast("同名文件已存在", "A file with that name already exists");
            return;
        }
        match std::fs::rename(&path, &dst) {
            Ok(()) => {
                {
                    let st = &mut self.desk[idx];
                    for pin in &mut st.content.pins {
                        if faces_extra::shelf_path_equal(&pin.path, &path) {
                            pin.path = dst_s.clone();
                            pin.name.clear();
                        }
                    }
                    for o in &mut st.content.order {
                        if faces_extra::shelf_path_equal(o, &path) {
                            *o = dst_s.clone();
                        }
                    }
                    for h in &mut st.content.hidden {
                        if faces_extra::shelf_path_equal(h, &path) {
                            *h = dst_s.clone();
                        }
                    }
                    for s in &mut st.content.selected {
                        if faces_extra::shelf_path_equal(s, &path) {
                            *s = dst_s.clone();
                        }
                    }
                }
                self.desk_end_edit_idx(idx);
                self.desk_store(idx);
                self.desk_shelf_refresh();
                self.shelf_toast("已重命名", "Renamed");
            }
            Err(_) => self.shelf_toast("重命名失败", "Rename failed"),
        }
    }

    fn desk_shelf_select_all(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let kind = self.desk[idx].kind;
        let paths: Vec<String> = faces_extra::shelf_source(kind, &self.desk[idx].content, &self.desk_world)
            .map(|shelf| {
                faces_extra::shelf_visible_items(kind, &self.desk[idx].content, shelf)
                    .into_iter()
                    .map(|i| shelf[i].path.clone())
                    .collect()
            })
            .unwrap_or_default();
        let st = &mut self.desk[idx];
        st.content.selected = paths;
        st.ui_need = true;
    }

    fn desk_shelf_clear_selection(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let st = &mut self.desk[idx];
        st.content.selected.clear();
        st.ui_need = true;
    }

    fn shelf_toast(&mut self, zh: &str, en: &str) {
        let msg = if self.tr.zh { zh } else { en };
        self.show_toast(msg, ToastKind::Info, 1.4);
    }

    fn desk_shelf_copy_selected(&mut self, cfg_idx: usize, cut: bool) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let paths = self.desk_shelf_selected_paths(idx);
        if shelf::copy_paths_to_clipboard(hwnd, &paths, cut) {
            if cut {
                self.shelf_toast("已剪切", "Cut");
            } else {
                self.shelf_toast("已复制", "Copied");
            }
        }
    }

    fn desk_shelf_copy_path(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let paths = self.desk_shelf_selected_paths(idx);
        if paths.is_empty() {
            return;
        }
        if shelf::copy_text_to_clipboard(hwnd, &paths.join("\r\n")) {
            self.shelf_toast("已复制路径", "Path copied");
        }
    }

    fn desk_shelf_paste(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let folder = self.desk[idx].content.folder.trim().to_string();
        let target = if folder.is_empty() {
            shelf::desktop_dirs().into_iter().next().unwrap_or_default()
        } else {
            folder
        };
        if target.is_empty() {
            return;
        }
        if shelf::paste_clipboard_into(hwnd, &target) {
            self.shelf_toast("已粘贴", "Pasted");
            self.desk_shelf_refresh();
        }
    }

    fn desk_shelf_delete_selected(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        let paths = self.desk_shelf_selected_paths(idx);
        if paths.is_empty() {
            return;
        }
        if shelf::delete_to_recycle_bin(hwnd, &paths) {
            {
                let st = &mut self.desk[idx];
                st.content.selected.clear();
                st.ui_need = true;
            }
            self.shelf_toast("已移到回收站", "Moved to Recycle Bin");
            self.desk_shelf_refresh();
        }
    }

    fn desk_shelf_properties_selected(&mut self, cfg_idx: usize) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        let hwnd = self.desk[idx].win.hwnd;
        if let Some(path) = self.desk_shelf_selected_paths(idx).into_iter().next() {
            shelf::show_properties(hwnd, &path);
        }
    }

    fn desk_shelf_refresh(&mut self) {
        self.desk_last_shelf = Instant::now() - Duration::from_secs(3600);
        if let Some(src) = self.desk_sources.as_ref() {
            if let Ok(mut s) = src.shelf.lock() {
                s.busy = false;
            }
        }
        for d in self.desk.iter_mut().chain(self.dock_pins.iter_mut()) {
            if matches!(d.kind, WidgetKind::DeskFiles | WidgetKind::DeskApps) {
                d.ui_need = true;
            }
        }
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
    }

    fn desk_set_city(&mut self, cfg_idx: usize, slot: usize, city: &str) {
        let Some(idx) = self.desk.iter().position(|d| d.cfg == cfg_idx) else {
            return;
        };
        {
            let st = &mut self.desk[idx];
            while st.content.cities.len() <= slot {
                st.content.cities.push(String::new());
            }
            st.content.cities[slot] = tz::canonical_city(city);
            st.ui_need = true;
        }
        self.desk_store(idx);
        let s = self.desk[idx].slot;
        self.render_desktop_widget(s);
    }

    fn desk_music_action(&mut self, what: i32) {
        if self.media.is_none() {
            self.media = Some(Media::open());
        }
        match what {
            0 => {
                if let Some(m) = &self.media {
                    m.toggle_play_pause();
                }
                if let Some(mi) = self.desk_media_now.as_mut() {
                    mi.playing = !mi.playing;
                }
            }
            -1 => {
                if let Some(m) = &self.media {
                    m.previous();
                }
            }
            1 => {
                if let Some(m) = &self.media {
                    m.next();
                }
            }
            _ => {}
        }
        self.desk_world.media = self.desk_media_now.clone();
        self.desk_mark(WidgetKind::Music, true);
        self.desk_media_poll = Instant::now() - Duration::from_millis(2000);
    }

    /// `WM_CHAR` of a widget window: UTF-16 code units assembled into chars
    /// (a surrogate pair arrives as two messages).
    fn desk_wm_char(&mut self, hwnd: HWND, unit: u16) {
        if (0xD800..0xDC00).contains(&unit) {
            self.desk_pending_surrogate = Some(unit);
            return;
        }
        if (0xDC00..0xE000).contains(&unit) {
            if let Some(hi) = self.desk_pending_surrogate.take() {
                let cp = 0x10000 + (((hi as u32 - 0xD800) << 10) | (unit as u32 - 0xDC00));
                if let Some(ch) = char::from_u32(cp) {
                    self.desk_char(hwnd, ch);
                }
            }
            return;
        }
        self.desk_pending_surrogate = None;
        if let Some(ch) = char::from_u32(unit as u32) {
            self.desk_char(hwnd, ch);
        }
    }

    // ------------------------------------------------------------------
    // Desktop shell: foreground window service, Dock taskbar mode, top bar
    // ------------------------------------------------------------------

    fn refresh_windows_now(&mut self) {
        if let Some(w) = &self.window_watcher {
            w.refresh();
        }
        self.win_poll_at = Instant::now() - Duration::from_secs(1);
    }

    fn poll_window_snapshot(&mut self, now: Instant) {
        if now.duration_since(self.win_poll_at) < Duration::from_millis(80) {
            return;
        }
        self.win_poll_at = now;
        let Some(w) = &self.window_watcher else { return };
        let snap = w.snapshot();
        if snap.seq != self.window_snapshot.seq {
            self.window_snapshot = snap;
            self.rebuild_dock_windows();
            self.status_dirty = true;
            self.status_last_sec = None;
        }
    }

    fn rebuild_dock_windows(&mut self) {
        let pinned = self.cfg.dock_items.clone();
        let snap = self.window_snapshot.clone();
        let mut lists: Vec<Vec<WindowInfo>> = Vec::with_capacity(pinned.len());
        let mut matched_hwnds: Vec<isize> = Vec::new();
        for item in &pinned {
            let mut ws: Vec<WindowInfo> = Vec::new();
            if item.target == "rg:console" {
                for w in &snap.windows {
                    if w.class == "RecycleGlassConsoleRust" {
                        matched_hwnds.push(w.hwnd);
                        ws.push(w.clone());
                    }
                }
            } else if item.target == "ms-settings:" || item.target.starts_with("ms-settings:") {
                for w in &snap.windows {
                    if w.exe_name.eq_ignore_ascii_case("systemsettings.exe") {
                        matched_hwnds.push(w.hwnd);
                        ws.push(w.clone());
                    }
                }
            } else {
                if let Some(exe) = appicon::target_exe_path(&item.target) {
                    let exe = exe.trim();
                    if !exe.is_empty() {
                        for w in &snap.windows {
                            if window_list::match_window_to_exe(w, exe) {
                                matched_hwnds.push(w.hwnd);
                                ws.push(w.clone());
                            }
                        }
                    }
                }
                // Launchers/versioned installs update the real exe path behind
                // a pinned shortcut; fall back to an exact window-title match
                // against the pinned display name.
                if ws.is_empty() {
                    let want_name = item.name.as_deref().map(str::trim).unwrap_or("");
                    if !want_name.is_empty() {
                        for w in &snap.windows {
                            if !matched_hwnds.contains(&w.hwnd)
                                && w.title.trim().eq_ignore_ascii_case(want_name)
                            {
                                matched_hwnds.push(w.hwnd);
                                ws.push(w.clone());
                            }
                        }
                    }
                }
            }
            lists.push(ws);
        }
        // Group remaining (unpinned) running windows by application.
        let own_exe = std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().to_string().replace('/', "\\"));
        let mut cands: Vec<(String, Vec<WindowInfo>)> = Vec::new();
        for w in &snap.windows {
            if matched_hwnds.contains(&w.hwnd) {
                continue;
            }
            let exe = w.exe.trim();
            if exe.is_empty() {
                continue;
            }
            // Glass Home's own settings/console window gets a Dock tile too,
            // like its taskbar button, instead of being skipped as "own exe".
            let own = own_exe.as_deref().is_some_and(|o| o.eq_ignore_ascii_case(exe));
            let key = if own {
                "rg:console".to_string()
            } else {
                exe.to_string()
            };
            // Group every window of the same executable under one tile, like
            // the Windows taskbar. A per-window AUMID is not reliable (some
            // apps give every window a different/empty id), and UWP windows
            // are already resolved to their real app executable above.
            if let Some((_, ws)) = cands.iter_mut().find(|(k, _)| k == &key) {
                ws.push(w.clone());
            } else {
                cands.push((key, vec![w.clone()]));
            }
        }
        let mut ordered: Vec<(String, Vec<WindowInfo>)> = Vec::new();
        for k in &self.dock_extra_keys {
            if let Some(c) = cands.iter().find(|(ck, _)| ck == k) {
                ordered.push(c.clone());
            }
        }
        for c in &cands {
            if !ordered.iter().any(|(k, _)| k == &c.0) {
                ordered.push(c.clone());
            }
        }
        if !self.cfg.front_schedule {
            ordered.clear();
        }
        let remaining = DOCK_DISPLAY_MAX.saturating_sub(pinned.len());
        ordered.truncate(remaining);
        let mut extras: Vec<DockItemCfg> = Vec::with_capacity(ordered.len());
        let mut extra_keys: Vec<String> = Vec::with_capacity(ordered.len());
        let mut extra_windows: Vec<Vec<WindowInfo>> = Vec::with_capacity(ordered.len());
        for (key, ws) in ordered {
            let Some(first) = ws.first() else { continue };
            let own_console = key == "rg:console";
            let exe = if own_console {
                "rg:console".to_string()
            } else {
                first.exe.clone()
            };
            let name = if own_console {
                "Glass Home".to_string()
            } else if first.exe_name.eq_ignore_ascii_case("explorer.exe") {
                if self.tr.zh {
                    "文件资源管理器".to_string()
                } else {
                    "File Explorer".to_string()
                }
            } else if first.exe_name.eq_ignore_ascii_case("systemsettings.exe") {
                if self.tr.zh {
                    "设置".to_string()
                } else {
                    "Settings".to_string()
                }
            } else {
                let stem = first.exe_name.trim_end_matches(".exe");
                dock::name_for_path(&exe).unwrap_or_else(|| stem.to_string())
            };
            if !self.dock_icons.contains_key(&exe) {
                if own_console {
                    if let Some(pm) = BrandMark::build().render_px(64) {
                        self.dock_icons.insert(exe.clone(), IconImage::new(pm));
                    }
                } else if let Some(pm) = appicon::load_icon(&exe) {
                    self.dock_icons.insert(exe.clone(), IconImage::new(pm));
                }
            }
            extra_keys.push(key);
            extras.push(DockItemCfg::new(exe, Some(name)));
            extra_windows.push(ws);
        }
        let mut display = pinned;
        display.extend(extras.iter().cloned());
        display.truncate(DOCK_DISPLAY_MAX);
        let old_targets: Vec<String> = self
            .dock_display_items
            .iter()
            .map(|it| it.target.clone())
            .collect();
        let new_targets: Vec<String> = display.iter().map(|it| it.target.clone()).collect();
        let old_len = old_targets.len();
        let changed = old_targets != new_targets;
        let mut all_lists = lists;
        all_lists.extend(extra_windows);
        self.dock_windows = all_lists;
        self.dock_display_items = display;
        self.dock_extra = extras;
        self.dock_extra_keys = extra_keys;
        let fg = snap.foreground;
        let fg_item = fg.and_then(|h| {
            self.dock_windows
                .iter()
                .position(|ws| ws.iter().any(|w| w.hwnd == h))
        });
        let mut len_changed = false;
        if let Some(d) = &mut self.dock {
            if d.foreground != fg_item {
                d.foreground = fg_item;
                d.ui_need = true;
            }
            if changed {
                d.ui_need = true;
                len_changed = old_len != self.dock_display_items.len();
            }
        }
        if changed {
            self.force_render = true;
        }
        if len_changed && self.dock.is_some() {
            self.relayout_dock();
        }
        self.preview_dirty = true;
        self.refresh_dock_activity();
    }

    /// Recomputes per-tile activity/notification badges (progress / done).
    fn refresh_dock_activity(&mut self) {
        if self.dock.is_none() {
            return;
        }
        let mut activity = [0u8; DOCK_DISPLAY_MAX];
        if self.cfg.show_notifications {
            for (i, ws) in self.dock_windows.iter().take(DOCK_DISPLAY_MAX).enumerate() {
                activity[i] = dock_activity_for_windows(ws);
            }
        }
        if let Some(d) = &mut self.dock {
            if d.activity != activity {
                d.activity = activity;
                d.ui_need = true;
            }
        }
    }

    /// Adds a completion reminder to the status bar (used by Glass Home's own
    /// finished tasks, e.g. recycling files).
    fn push_task_reminder(&mut self, text: String) {
        let now = Instant::now();
        if !self
            .status_task_done
            .iter()
            .any(|(t, at)| *t == text && now.duration_since(*at) < Duration::from_secs(4))
        {
            self.status_task_done.push((text.clone(), now));
            let title = if self.tr.zh { "任务完成" } else { "Task complete" };
            self.push_notification(title, text);
        }
        self.refresh_status_tasks(now);
    }

    /// Appends an entry to the notification center (kept for the session).
    fn push_notification(&mut self, title: &str, body: String) {
        let time = format!(
            "{:02}:{:02}",
            self.desk_world.now.hour, self.desk_world.now.minute
        );
        self.notifications.push(AppNotification {
            title: title.to_string(),
            body,
            time,
            read: false,
        });
        if self.notifications.len() > 30 {
            self.notifications.remove(0);
        }
        self.status_dirty = true;
    }

    /// Scans application windows for downloads / installs / copies (title
    /// keywords or standard taskbar progress bars) and turns transitions to a
    /// completed state into short-lived reminder entries for the status bar.
    fn refresh_status_tasks(&mut self, now: Instant) {
        let en = !self.tr.zh;
        let mut progress: Vec<(u8, String, Option<u32>)> = Vec::new();
        let mut done_events: Vec<String> = Vec::new();
        let mut seen: HashMap<isize, (u8, Option<u32>, String)> = HashMap::new();
        for w in &self.window_snapshot.windows {
            if w.exe_name.eq_ignore_ascii_case("glasshome.exe") {
                continue;
            }
            let low = w.title.to_lowercase();
            let mut badge = window_title_badge(&w.title);
            let mut pct = title_percent(&w.title);
            if let Some(p) = window_list::progress_bar_percent(w.hwnd) {
                if pct.is_none() {
                    pct = Some(p);
                }
                if p >= 100 {
                    if badge == 0 {
                        badge = 2;
                    }
                } else if badge == 0 {
                    badge = 1;
                }
            }
            if badge == 0 {
                continue;
            }
            let app = task_app_name(&w.exe_name, &w.title);
            let prev = self.status_task_seen.get(&w.hwnd).map(|(b, _, _)| *b);
            let pct = pct.map(|p| p.min(100));
            if badge == 1 {
                let label = task_action_label(&low, false, en);
                let text = match pct {
                    Some(p) => format!("{label} {p}% · {app}"),
                    None => format!("{label} · {app}"),
                };
                progress.push((if pct.is_some() { 0 } else { 1 }, text, pct));
            } else if badge == 2 && prev != Some(2) {
                let label = task_action_label(&low, true, en);
                done_events.push(format!("{label} · {app}"));
            }
            seen.insert(w.hwnd, (badge, pct, app));
        }
        // A window that had a running task and disappeared usually finished
        // (or closed); surface a neutral reminder rather than dropping it.
        for (hwnd, (badge, _, app)) in &self.status_task_seen {
            if *badge == 1 && !seen.contains_key(hwnd) {
                done_events.push(format!(
                    "{} · {}",
                    if en { "Task ended" } else { "任务已结束" },
                    app
                ));
            }
        }
        for text in done_events {
            if !self
                .status_task_done
                .iter()
                .any(|(t, at)| *t == text && now.duration_since(*at) < Duration::from_secs(4))
            {
                self.status_task_done.push((text.clone(), now));
                let title = if en { "Task complete" } else { "任务完成" };
                self.push_notification(title, text);
            }
        }
        self.status_task_done
            .retain(|(_, at)| now.duration_since(*at) < Duration::from_secs(12));
        while self.status_task_done.len() > 4 {
            self.status_task_done.remove(0);
        }
        self.status_task_seen = seen;

        let mut tasks: Vec<status_bar::TopBarTask> = Vec::new();
        let fresh_done = self
            .status_task_done
            .iter()
            .rev()
            .find(|(_, at)| now.duration_since(*at) < Duration::from_secs(4))
            .map(|(t, _)| t.clone());
        if let Some(t) = fresh_done {
            tasks.push(status_bar::TopBarTask {
                text: t,
                percent: None,
                done: true,
            });
        }
        progress.sort_by_key(|p| p.0);
        for (_, text, pct) in progress {
            tasks.push(status_bar::TopBarTask {
                text,
                percent: pct,
                done: false,
            });
        }
        for (text, _) in self.status_task_done.iter().rev() {
            if tasks.iter().any(|t| t.done && t.text == *text) {
                continue;
            }
            if tasks.len() >= 5 {
                break;
            }
            tasks.push(status_bar::TopBarTask {
                text: text.clone(),
                percent: None,
                done: true,
            });
        }
        let changed = tasks != self.status_tasks;
        self.status_tasks = tasks;
        if self.status_task_sel >= self.status_tasks.len() {
            self.status_task_sel = 0;
        }
        if changed {
            self.build_status_data();
            self.status_dirty = true;
        }
    }

    // -- top status bar ----------------------------------------------------

    fn status_work_metrics(&self) -> Option<(i32, i32, u32, u32, f32, f32)> {
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        // Anchor to the monitor rect, never to the (possibly reserved) work
        // area: otherwise reserving a top strip would push the bar down again
        // on the next frame.
        let (ml, mt, mr, _) = crate::sys::fullscreen::monitor_rect_at(vx + vw / 2, vy + vh / 2)?;
        let s = self.scale.max(0.1);
        let lw = (((mr - ml) as f32) / s - 24.0).max(360.0);
        let lh = status_bar::TOPBAR_H;
        let w = (lw * s).round().max(64.0) as u32;
        let h = (lh * s).round().max(24.0) as u32;
        let x = ml + (12.0 * s).round() as i32;
        let y = mt + (4.0 * s).round() as i32;
        Some((x, y, w, h, lw, lh))
    }

    /// Screen position the status bar's glass backdrop represents: the normal
    /// window position, or the top-edge resting position while an auto-hide /
    /// fullscreen-edge bar is sliding. Keeping the capture rect fixed lets the
    /// GPU plane stay valid and freshly captured before the bar slides into
    /// view, so the reveal never flashes the opaque fallback glass.
    fn status_anchor_pos(&self) -> Option<(i32, i32)> {
        self.status_bar.as_ref()?;
        if self.status_auto_hide_active() {
            self.status_work_metrics().map(|(x, y, _, _, _, _)| (x, y))
        } else {
            self.status_bar.as_ref().map(|sb| sb.pos)
        }
    }

    fn sync_status_bar(&mut self) {
        if !self.cfg.top_bar {
            self.teardown_status_bar();
            return;
        }
        let Some((x, y_base, w, h, lw, _)) = self.status_work_metrics() else {
            return;
        };
        self.status_width_logical = lw;
        let fs_overlay = self.status_fullscreen_overlay();
        let auto_hide = self.status_auto_hide_active();
        let (ml, mt, _, _) =
            crate::sys::fullscreen::monitor_rect_at(x + w as i32 / 2, y_base)
                .unwrap_or((x, y_base, x + w as i32, y_base + h as i32));
        let slide = if fs_overlay {
            0.0
        } else if auto_hide {
            self.status_slide.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let hidden_dist = ((y_base - mt) as f32 + h as f32).max(1.0);
        let y = y_base - (slide * hidden_dist).round() as i32;
        let top_z = self.status_bar_topmost_wanted();
        let z = if top_z { Some(Z_TOPMOST) } else { Some(Z_NOTOPMOST) };
        let _ = ml;
        if let Some(sb) = &self.status_bar {
            if sb.size != (w, h) {
                self.teardown_status_bar();
                self.sync_status_bar();
                return;
            }
            let z_changed = self.status_top_z != top_z;
            if sb.pos != (x, y) || z_changed {
                let hwnd = sb.hwnd;
                let moved = sb.pos != (x, y);
                if let Some(sb) = &mut self.status_bar {
                    sb.pos = (x, y);
                }
                // Only touch the z-order when the band actually changes. Passing
                // HWND_TOPMOST on every slide frame (or periodically while a
                // fullscreen app is foreground) re-inserts the composition window
                // at the top of the topmost band and makes it flicker.
                let insert = z_changed.then_some(z).flatten();
                win::move_window(hwnd, x, y, insert);
                self.status_top_z = top_z;
                if moved {
                    self.update_targets();
                    self.status_dirty = true;
                }
            }
            if !top_z {
                self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
            }
            return;
        }
        let title = crate::sys::to_wide("Glass Home Status Bar");
        let Some((hwnd, mut win)) = self.create_widget(
            TARGET_STATUS,
            STATUS_CLASS,
            PCWSTR(title.as_ptr()),
            WINDOW_EX_STYLE(0),
            w,
            h,
        ) else {
            return;
        };
        win.pos = (x, y);
        win::resize_window(hwnd, x, y, w as i32, h as i32, z);
        self.status_bar = Some(win);
        self.status_dirty = true;
        self.status_last_sec = None;
        self.status_top_z = top_z;
        self.status_glass = None;
        self.status_glass_key = 0;
        self.status_shown = false;
        self.status_ink = 0.0;
        self.update_targets();
        self.ensure_desk_sources();
        if !top_z {
            self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        }
    }

    fn teardown_status_bar(&mut self) {
        self.appbar.remove();
        self.appbar_rect = None;
        self.destroy_top_panel();
        self.destroy_control_center();
        self.destroy_tray_panel();
        if let Some(w) = self.status_bar.take() {
            let hwnd = w.hwnd;
            self.gpu_detach(TARGET_STATUS);
            unsafe {
                win::hide_window(hwnd);
                drop(w);
                let _ = DestroyWindow(hwnd);
            }
        }
        self.status_plane = None;
        self.status_glass = None;
        self.status_glass_key = 0;
        self.status_top_z = false;
        self.status_shown = false;
        self.status_plane_stale = true;
        self.status_capture_at = None;
        self.status_watch_px.clear();
        self.status_dirty = true;
        self.update_targets();
    }

    fn build_status_data(&mut self) {
        let en = !self.tr.zh;
        let w = &self.desk_world;
        let time = format!("{:02}:{:02}", w.now.hour, w.now.minute);
        let zh_wd = ["周一", "周二", "周三", "周四", "周五", "周六", "周日"];
        let en_wd = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let wi = w.weekday.rem_euclid(7) as usize;
        let date = if en {
            format!("{}, {} {}", en_wd[wi], w.now.month, w.now.day)
        } else {
            format!("{}月{}日 {}", w.now.month, w.now.day, zh_wd[wi])
        };
        let lunar = w
            .lunar
            .as_ref()
            .map(|c| c.month_day(w.now.year, w.now.month, w.now.day))
            .unwrap_or_default();
        let weather_s = if w.weather.ok {
            format!(
                "{:.0}°C {}",
                w.weather.temp,
                crate::sys::weather::condition(w.weather.code, en)
            )
        } else {
            String::new()
        };
        let weather_code = w.weather.code;
        let weather_day = w.weather.day;
        let cpu_pct = Some((w.cpu * 100.0).clamp(0.0, 100.0));
        let memory_pct = Some((w.memory * 100.0).clamp(0.0, 100.0));
        let (battery_pct, battery_charging) = if w.status.battery && w.status.battery_percent >= 0 {
            (Some(w.status.battery_percent), w.status.charging)
        } else {
            (None, false)
        };
        let media_s = match &w.media {
            Some(m) if m.active => {
                if m.artist.trim().is_empty() {
                    m.title.clone()
                } else {
                    format!("{} - {}", m.title, m.artist)
                }
            }
            _ => {
                if en {
                    "Not playing".to_string()
                } else {
                    "未播放".to_string()
                }
            }
        };
        let mut tasks = self.status_tasks.clone();
        if !tasks.is_empty() {
            let sel = self.status_task_sel % tasks.len();
            tasks.rotate_left(sel);
        }
        let net = self.netinfo.snapshot();
        let wifi_text = if !net.wifi_ssid.is_empty() {
            net.wifi_ssid.clone()
        } else if net.wifi_connected {
            "Wi-Fi".to_string()
        } else if en {
            "Not connected".to_string()
        } else {
            "未连接".to_string()
        };
        let bluetooth_text = if net.bluetooth_on {
            if en { "On".to_string() } else { "已开".to_string() }
        } else if en {
            "Off".to_string()
        } else {
            "已关".to_string()
        };
        let unread_notifications = self.notifications.iter().filter(|n| !n.read).count();
        self.status_data = TopBarData {
            time,
            date,
            lunar,
            weather: weather_s,
            weather_code,
            weather_day,
            cpu_pct,
            memory_pct,
            battery_pct,
            battery_charging,
            media: media_s,
            english: en,
            tasks,
            show_start: self.cfg.status_start,
            show_launchpad: self.cfg.status_launchpad,
            show_search: self.cfg.status_search,
            show_weather: self.cfg.status_weather,
            show_task: self.cfg.status_task,
            show_system: self.cfg.status_system,
            show_wifi: self.cfg.status_wifi,
            wifi_text,
            show_bluetooth: self.cfg.status_bluetooth
                && (net.bluetooth_present || net.bluetooth_on),
            bluetooth_text,
            show_battery: self.cfg.status_battery,
            show_media: self.cfg.status_media,
            show_tray: self.cfg.status_tray,
            show_notifications: self.cfg.status_notifications,
            unread_notifications,
            show_control: self.cfg.status_control,
        };
    }

    fn render_status_bar(&mut self) {
        let theme = self.theme.theme.clone();
        let scale = self.scale;
        let hover = match self.status_hover {
            TopBarHit::None => None,
            h => Some(h),
        };
        let style = status_bar::StatusBarStyle {
            material: self.cfg.top_bar_material,
            opacity: 1.0,
            corner: self.cfg.top_bar_corner,
        };
        let Some(size) = self.status_bar.as_ref().map(|w| w.size) else {
            return;
        };
        if self.gpu_full() {
            self.gpu_render_status_bar();
            return;
        }
        // Always sample the uncovered anchor strip, even while an auto-hide
        // slide parks the window off-screen: grabbing the moving window rect
        // would sample outside the monitor and turn the glass white.
        let Some((ax, ay, _, _, _, _)) = self.status_work_metrics() else {
            return;
        };
        let rect = self.plane_rect(ax, ay, size.0, size.1);
        let now = Instant::now();
        if self.status_capture_at.is_some() {
            // Waiting for the deferred clean capture after hiding the bar.
            return;
        }
        // Keep application windows out of the top-bar backdrop. If any visible
        // app window overlaps the captured strip (a snapped / maximised window,
        // a window being dragged near the top, a fullscreen app), keep the last
        // clean wallpaper backdrop instead of re-grabbing.
        let plane_dims_ok = self.status_plane.as_ref().is_some_and(|p| {
            p.x == rect.0 && p.y == rect.1 && p.w == rect.2 as usize && p.h == rect.3 as usize
        });
        let refresh_plane = !plane_dims_ok || self.status_plane_stale;
        if refresh_plane {
            let area = (rect.0, rect.1, rect.0 + rect.2, rect.1 + rect.3);
            let overlaps = crate::sys::fullscreen::visible_app_window_rects(area);
            if overlaps.is_empty() || !plane_dims_ok {
                if self.status_shown {
                    // Hide the bar and re-capture on a later tick: the grab must
                    // not contain our own layered window (self-unblending it
                    // amplified 8-bit rounding into horizontal bands).
                    if let Some(w) = self.status_bar.as_ref() {
                        win::hide_window(w.hwnd);
                    }
                    self.status_shown = false;
                    self.status_capture_at = Some(now + Duration::from_millis(22));
                    self.status_dirty = true;
                    return;
                }
                let mut px = Vec::new();
                let grabbed = self
                    .sync_cap
                    .as_mut()
                    .is_some_and(|cap| cap.grab(rect.0, rect.1, rect.2 as usize, rect.3 as usize, &mut px));
                if grabbed {
                    let mut plane = Plane {
                        w: rect.2 as usize,
                        h: rect.3 as usize,
                        x: rect.0,
                        y: rect.1,
                        px,
                        gen: self.sync_gen,
                    };
                    if !overlaps.is_empty() {
                        mask_rects_in_plane(&mut plane, &overlaps, rect);
                    }
                    let changed = self
                        .status_plane
                        .as_ref()
                        .is_none_or(|old| !planes_visually_same(old, &plane));
                    if changed || self.status_plane.is_none() {
                        self.sync_gen = self.sync_gen.wrapping_add(1);
                        plane.gen = self.sync_gen;
                        self.status_plane = Some(plane);
                        self.status_glass = None;
                        self.status_glass_key = 0;
                    }
                    self.status_plane_at = now;
                    self.status_plane_stale = false;
                    self.status_watch_px.clear();
                }
            } else {
                // Existing clean backdrop stays frozen while an app overlaps.
                self.status_plane_stale = false;
            }
        }
        // Watch a tiny wallpaper patch just below the bar so wallpaper/
        // Spotlight changes trigger a clean (bar-hidden) re-capture. The bar
        // itself is never used to detect changes (no self-capture feedback).
        if self.status_shown
            && self.status_plane.is_some()
            && now.duration_since(self.status_watch_at) >= Duration::from_millis(450)
        {
            self.status_watch_at = now;
            let sw = 64i32;
            let sh = 12i32;
            let sx = ax + ((size.0 as i32 - sw) / 2).max(0);
            let sy = ay + size.1 as i32 + 14;
            let sample_area = (sx, sy, sx + sw, sy + sh);
            if crate::sys::fullscreen::visible_app_window_rects(sample_area).is_empty() {
                let mut sample = Vec::new();
                let ok = self.sync_cap.as_mut().is_some_and(|cap| {
                    cap.grab(sx, sy, sw as usize, sh as usize, &mut sample)
                });
                if ok && sample.len() == (sw * sh) as usize {
                    if self.status_watch_px.len() == sample.len() {
                        let mut sum = 0u64;
                        for (a, b) in self.status_watch_px.iter().zip(sample.iter()) {
                            for shift in [16u32, 8, 0] {
                                let da = ((a >> shift) & 0xFF) as i32;
                                let db = ((b >> shift) & 0xFF) as i32;
                                sum += (da - db).unsigned_abs() as u64;
                            }
                        }
                        let mean = sum as f32 / (sample.len() as f32 * 3.0);
                        if mean > 9.0 {
                            self.status_plane_stale = true;
                            self.status_watch_px.clear();
                            self.status_dirty = true;
                            return;
                        }
                    } else {
                        self.status_watch_px = sample;
                    }
                }
            }
        }
        // Match the frosted look of the desktop widgets when the status bar's
        // blur slider is still at its legacy zero/default: fall back to the
        // widget blur radius instead of sampling almost-raw desktop pixels
        // (which looked darker/sharper than every other glass surface and
        // exposed fine horizontal capture lines).
        let blur_eff = if self.cfg.top_bar_blur <= 0.01 {
            self.cfg.widget_blur.max(15.0)
        } else {
            self.cfg.top_bar_blur
        };
        let sigma = blur_sigma(blur_eff.max(4.0), self.cfg.glass, scale);
        let sharp = crate::glass::blur::boxes_for_gauss(sigma) == [0, 0, 0];
        let (blurred, bw, bh, bk) = match self.status_plane.as_ref() {
            Some(p) => {
                let (b, (w, h), k) = self.status_blur.get(p, sigma);
                (Some(b), w, h, k)
            }
            None => (None, 0, 0, 1.0),
        };
        let plane_ref = self.status_plane.as_ref();
        let mut content_theme = theme.clone();
        if let Some(p) = plane_ref {
            let ink = crate::widgets::Pal::for_ink(plane_ink_polarity(p));
            content_theme.pal.ink = ink.text;
            content_theme.pal.ink2 = ink.sub;
            content_theme.pal.ink3 = ink.faint;
        }
        let plane_gen = plane_ref.map(|p| p.gen).unwrap_or(0);
        let mut key = 0xcbf2_9ce4_8422_2325u64;
        key_mix(&mut key, plane_gen);
        key_mix(&mut key, ax as i64 as u64);
        key_mix(&mut key, ay as i64 as u64);
        key_mix(&mut key, size.0 as u64);
        key_mix(&mut key, size.1 as u64);
        key_mix_f32(&mut key, scale);
        key_mix_f32(&mut key, self.cfg.top_bar_material);
        key_mix_f32(&mut key, self.cfg.top_bar_corner);
        key_mix_f32(&mut key, blur_eff);
        key_mix_f32(&mut key, self.cfg.refraction);
        key_mix(&mut key, self.cfg.glass.index() as u64);
        key_mix_f32(&mut key, theme.dark_mix);
        key_mix_rgba(&mut key, theme.accent.from);
        key_mix_rgba(&mut key, theme.accent.to);
        key_mix_rgba(&mut key, theme.pal.tint);
        key_mix_rgba(&mut key, theme.pal.hi);
        key_mix_rgba(&mut key, theme.pal.shadow);
        key_mix_f32(&mut key, theme.pal.tint_gain);
        key_mix(&mut key, (self.time / 12.0).floor() as i64 as u64);
        let same_glass = self.status_glass_key == key
            && self.status_glass.as_ref().is_some_and(|g| {
                g.width() == size.0 && g.height() == size.1
            });
        let Some(w) = self.status_bar.as_mut() else {
            return;
        };
        if let Some(p) = plane_ref {
            let mut reused = false;
            if same_glass {
                if let Some(g) = self.status_glass.as_ref() {
                    if g.width() == w.pix.width() && g.height() == w.pix.height() {
                        w.pix.data_mut().fill(0);
                        w.pix.data_mut().copy_from_slice(g.data());
                        reused = true;
                    }
                }
            }
            if !reused {
                w.pix.data_mut().fill(0);
                let pw = w.pix.width() as f32;
                let ph = w.pix.height() as f32;
                let spec = crate::render::glass_fx::GlassSpec {
                    win_x: ax,
                    win_y: ay,
                    shape: crate::render::glass_fx::Shape {
                        x: 0.0,
                        y: 0.0,
                        w: pw,
                        h: ph,
                        r: (style.corner * scale).min(ph * 0.5),
                    },
                    plane: Some(p),
                    blurred,
                    blur_w: bw,
                    blur_h: bh,
                    blur_k: bk,
                    scale,
                    dark: theme.dark_mix,
                    pal: &theme.pal,
                    accent_from: theme.accent.from,
                    accent_to: theme.accent.to,
                    style: self.cfg.glass,
                    material: self.cfg.top_bar_material,
                    refraction: self.cfg.refraction,
                    time: self.time,
                    // Same stable 0.8 surface alpha as the Dock / widgets; no
                    // extra low-opacity blend with the raw backdrop (that
                    // exposed 1-px capture grain as dense horizontal lines and
                    // made the bar look flat/dark at low values).
                    surface_alpha: GLASS_ALPHA,
                    frost_boost: 0.04,
                    glow: theme.accent.solid.with_a(0.0),
                    shadow: 0.0,
                    hover: 0.0,
                    composite: false,
                    sharp_backdrop: sharp,
                };
                crate::render::glass_fx::paint_glass(&mut w.pix, &spec);
                self.status_glass = Some(w.pix.clone());
                self.status_glass_key = key;
            }
            status_bar::paint_status_bar_over_glass(
                &mut w.pix,
                &self.status_data,
                &content_theme,
                &mut self.text,
                scale,
                hover,
                1.0,
            );
        } else {
            status_bar::paint_status_bar_styled(
                &mut w.pix,
                &self.status_data,
                &theme,
                &mut self.text,
                scale,
                hover,
                &style,
            );
        }
        let _ = w.present();
        if !self.status_shown {
            // Show only after the first frame exists: showing an empty layered
            // window first made the initial backdrop capture grab that empty
            // (dark) surface and locked the bar into a dark-glass feedback loop.
            win::show_no_activate(w.hwnd);
            self.status_shown = true;
        }
        self.status_dirty = false;
    }

    fn on_status_bar_mouse(&mut self, msg: u32, lp: LPARAM) {
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let lx = x as f32 / self.scale.max(0.1);
        let ly = y as f32 / self.scale.max(0.1);
        match msg {
            WM_RBUTTONUP => self.show_status_menu(),
            WM_LBUTTONUP => {
                let hit = status_bar::hit_test(
                    &self.status_data,
                    self.status_width_logical,
                    lx,
                    ly,
                    &mut self.text,
                );
                if hit == TopBarHit::Control {
                    self.close_tray_panel();
                    self.toggle_control_center();
                } else if hit == TopBarHit::Tray {
                    self.toggle_tray_panel();
                } else if hit == TopBarHit::Start {
                    self.close_tray_panel();
                    self.close_control_center();
                    self.close_top_panel();
                    if self.start_menu.as_ref().is_some_and(|s| !s.closing) {
                        self.close_start_menu();
                    } else {
                        self.open_start_menu();
                    }
                } else if hit == TopBarHit::Launchpad || hit == TopBarHit::Search {
                    self.close_tray_panel();
                    self.close_control_center();
                    self.close_top_panel();
                    if self.start_menu.as_ref().is_some_and(|s| !s.closing) {
                        self.close_start_menu();
                    }
                    self.open_launcher();
                } else if hit == TopBarHit::Wifi || hit == TopBarHit::Bluetooth {
                    self.close_tray_panel();
                    self.close_top_panel();
                    self.toggle_control_center();
                } else if hit == TopBarHit::Notifications {
                    self.close_tray_panel();
                    self.close_control_center();
                    let opening = !self
                        .top_panel
                        .as_ref()
                        .is_some_and(|p| !p.closing && p.kind == PanelKind::Notifications);
                    if opening {
                        for n in &mut self.notifications {
                            n.read = true;
                        }
                        self.status_dirty = true;
                    }
                    self.toggle_top_panel(PanelKind::Notifications);
                } else {
                    self.close_tray_panel();
                    self.close_control_center();
                    match hit {
                        TopBarHit::Weather => self.toggle_top_panel(PanelKind::Weather),
                        TopBarHit::Task => {
                            let n = self.status_tasks.len();
                            if n > 1 {
                                self.status_task_sel = (self.status_task_sel + 1) % n;
                                self.build_status_data();
                                self.status_dirty = true;
                            } else if n == 1 && self.status_tasks[0].done {
                                self.status_task_done.clear();
                                self.refresh_status_tasks(Instant::now());
                            }
                        }
                        TopBarHit::Clock => self.toggle_top_panel(PanelKind::Calendar),
                        TopBarHit::System => self.toggle_top_panel(PanelKind::System),
                        TopBarHit::Battery => self.toggle_top_panel(PanelKind::Battery),
                        TopBarHit::Media => self.toggle_top_panel(PanelKind::Media),
                        TopBarHit::None => self.close_top_panel(),
                        TopBarHit::Control
                        | TopBarHit::Tray
                        | TopBarHit::Start
                        | TopBarHit::Launchpad
                        | TopBarHit::Search
                        | TopBarHit::Wifi
                        | TopBarHit::Bluetooth
                        | TopBarHit::Notifications => {}
                    }
                }
            }
            _ => {}
        }
    }

    // -- Atrium-style custom Start menu ------------------------------------

    /// Start menu app list: built-ins first, then the user's Dock pins in
    /// order, then every Start-Menu application (duplicates removed). This is
    /// the same catalog the app library and tray host use.
    fn start_build_apps(&mut self) -> Vec<StartApp> {
        let tr = self.tr;
        let mut apps: Vec<StartApp> = vec![
            StartApp {
                name: tr.dock_recycle().to_string(),
                target: "shell:RecycleBinFolder".into(),
            },
            StartApp {
                name: tr.dock_this_pc().to_string(),
                target: "shell:MyComputerFolder".into(),
            },
            StartApp {
                name: tr.dock_settings().to_string(),
                target: "ms-settings:".into(),
            },
        ];
        let mut seen_targets: Vec<String> = apps
            .iter()
            .map(|a| a.target.to_ascii_lowercase())
            .collect();
        let mut seen_names: Vec<String> = apps
            .iter()
            .map(|a| a.name.to_lowercase())
            .collect();
        for (name, path) in start_menu_cached() {
            let low = name.to_lowercase();
            let tlow = path.to_ascii_lowercase();
            if low.contains("recycleglass")
                || low.contains("glass home")
                || low.contains("glasshome")
                || seen_names.contains(&low)
                || seen_targets.contains(&tlow)
            {
                continue;
            }
            seen_names.push(low);
            seen_targets.push(tlow);
            apps.push(StartApp {
                name,
                target: path,
            });
        }
        // Move the user's pinned Dock apps to the front of the first page.
        let pins = self.cfg.dock_items.clone();
        let mut pinned: Vec<StartApp> = Vec::new();
        for item in pins {
            let t = item.target.trim();
            if t.is_empty() || t.to_ascii_lowercase().starts_with("rg:") {
                continue;
            }
            let tlow = t.to_ascii_lowercase();
            if let Some(pos) = apps
                .iter()
                .position(|a| a.target.to_ascii_lowercase() == tlow)
            {
                let a = apps.remove(pos);
                if !pinned
                    .iter()
                    .any(|p| p.target.eq_ignore_ascii_case(&a.target))
                {
                    pinned.push(a);
                }
            } else if !pinned
                .iter()
                .any(|p| p.target.eq_ignore_ascii_case(t))
            {
                let name = item
                    .name
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| {
                        Path::new(t)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or(t)
                            .to_string()
                    });
                pinned.push(StartApp {
                    name,
                    target: t.to_string(),
                });
            }
        }
        pinned.extend(apps);
        pinned
    }

    fn start_refilter(&mut self) {
        let Some(st) = &mut self.start_menu else {
            return;
        };
        let q = st.view.query.trim().to_lowercase();
        let apps = &st.apps;
        let filtered: Vec<usize> = apps
            .iter()
            .enumerate()
            .filter(|(_, a)| {
                q.is_empty()
                    || a.name.to_lowercase().contains(&q)
                    || a.target.to_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        let mut list_order = filtered.clone();
        if st.view.all_apps {
            list_order.sort_by(|&a, &b| {
                apps[a]
                    .name
                    .to_lowercase()
                    .cmp(&apps[b].name.to_lowercase())
            });
        }
        st.view.filtered = filtered;
        st.view.list_order = list_order;
        st.view.scroll = 0.0;
        st.scroll_vel = 0.0;
        st.scroll_target = 0.0;
        st.drag = None;
        st.layout = start_menu::layout(&st.view);
        st.dirty = true;
    }

    fn open_start_menu(&mut self) {
        self.destroy_start_menu();
        self.destroy_tray_panel();
        self.destroy_control_center();
        self.destroy_top_panel();
        self.destroy_menu();
        self.close_launcher();
        if !self.cfg.top_bar {
            return;
        }
        let Some(sb) = self.status_bar.as_ref() else {
            return;
        };
        let (sbx, sby, sbh) = (sb.pos.0, sb.pos.1, sb.size.1 as i32);
        let s = self.scale.max(0.1);
        let w = (start_menu::PANEL_W * s).round().max(200.0) as u32;
        let h = (start_menu::TOTAL_H * s).round().max(200.0) as u32;
        let bar = status_bar::layout(&self.status_data, self.status_width_logical, &mut self.text);
        let block = bar.start;
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        let wa = work_area_near(vx + vw / 2, vy + vh / 2);
        let left = if block[2] > 0.0 {
            sbx + (block[0] * s).round() as i32 - (18.0 * s).round() as i32
        } else {
            sbx + (12.0 * s).round() as i32
        };
        let x = left.clamp(wa.left + 6, (wa.right - 6 - w as i32).max(wa.left + 6));
        let y = (sby + sbh + (6.0 * s).round() as i32)
            .min((wa.bottom - h as i32 - 6).max(wa.top + 4));

        let apps = self.start_build_apps();
        let en = !self.tr.zh;
        let dark = self.theme.theme.is_dark();
        let (bg, fg, cue_col) = if dark {
            (0x002B2422u32, 0x00F5F5F5u32, 0x00A8A6A0u32)
        } else {
            (0x00FFFFFFu32, 0x002E2017u32, 0x00807A74u32)
        };
        let title = crate::sys::to_wide("Glass Home Start");
        let ptr: *mut App = self;
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                START_CLASS,
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                x,
                y,
                w as i32,
                h as i32,
                None,
                None,
                win::module_instance(),
                Some(ptr.cast()),
            )
        }
        .ok();
        let Some(hwnd) = hwnd else {
            crate::log_info!("start: create window failed");
            return;
        };
        let Some(mut win) = Win::attach(hwnd, w, h) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            };
            return;
        };
        win.pos = (x, y);
        win::resize_window(hwnd, x, y, w as i32, h as i32, Some(Z_TOPMOST));
        // Native single-line EDIT inside the search pill: IME composition,
        // caret blinking and selection come for free; Enter/Esc/wheel are
        // forwarded by the shared edit subclass.
        let edit = unsafe {
            let empty = crate::sys::to_wide("");
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                windows::core::w!("EDIT"),
                PCWSTR(empty.as_ptr()),
                WS_POPUP | WINDOW_STYLE((ES_AUTOHSCROLL | ES_LEFT) as u32),
                x + ((start_menu::EDIT_X) * s).round() as i32,
                y + ((start_menu::EDIT_Y) * s).round() as i32,
                (start_menu::EDIT_W * s).round() as i32,
                (start_menu::EDIT_H * s).round() as i32,
                HWND(hwnd.0),
                None,
                win::module_instance(),
                None,
            )
        }
        .ok();
        let Some(edit) = edit else {
            crate::log_info!("start: edit creation failed");
            unsafe {
                let _ = DestroyWindow(hwnd);
            };
            return;
        };
        let edit_font = unsafe {
            let face = crate::sys::to_wide("MiSans");
            CreateFontW(
                -((15.5 * s).round() as i32),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
                PCWSTR(face.as_ptr()),
            )
        };
        let edit_brush = unsafe { CreateSolidBrush(COLORREF(bg)) };
        unsafe {
            let old = SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as *const () as usize as isize);
            EDIT_OLD_PROC.store(old, Ordering::Relaxed);
            EDIT_OWNER.store(hwnd.0 as isize, Ordering::Relaxed);
            EDIT_BRUSH.store(edit_brush.0 as isize, Ordering::Relaxed);
            EDIT_BG.store(bg, Ordering::Relaxed);
            EDIT_FG.store(fg, Ordering::Relaxed);
            EDIT_CUE_COLOR.store(cue_col, Ordering::Relaxed);
            EDIT_RENAME.store(false, Ordering::Relaxed);
            let cue_text = if en { "Search apps" } else { "搜索应用" };
            let cue: &'static [u16] =
                Box::leak(crate::sys::to_wide(cue_text).into_boxed_slice());
            EDIT_CUE.store(cue.as_ptr() as isize, Ordering::Relaxed);
            let _ = SendMessageW(edit, WM_SETFONT, WPARAM(edit_font.0 as usize), LPARAM(1));
        }
        // Extract icons on a background thread; tiles show a clean letter
        // placeholder until each result streams in.
        let (icon_tx, icon_rx) = channel::<(String, Option<IconImage>)>();
        let targets: Vec<String> = apps.iter().map(|a| a.target.clone()).collect();
        let _ = std::thread::Builder::new()
            .name("rg-start-icons".into())
            .spawn(move || {
                for target in targets {
                    let icon = appicon::load_icon(&target)
                        .filter(appicon::icon_is_usable)
                        .map(|pm| IconImage::new_capped(pm, 128));
                    if icon_tx.send((target, icon)).is_err() {
                        break;
                    }
                }
            });
        self.start_icons_rx = Some(icon_rx);
        let user_name = std::env::var("USERNAME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "User".into());
        let data = self.build_status_data_net();
        let filtered: Vec<usize> = (0..apps.len()).collect();
        let mut list_order = filtered.clone();
        list_order.sort_by(|&a, &b| {
            apps[a]
                .name
                .to_lowercase()
                .cmp(&apps[b].name.to_lowercase())
        });
        let view = start_menu::StartView {
            apps: apps.clone(),
            filtered,
            list_order,
            query: String::new(),
            all_apps: false,
            scroll: 0.0,
            english: en,
            hover: StartHit::None,
            power_open: false,
            user_name,
            wifi_on: data.wifi_connected,
            muted: quick_actions::is_muted().unwrap_or(false),
            battery_pct: data.battery_pct,
            battery_charging: data.battery_charging,
        };
        let layout = start_menu::layout(&view);
        let mut hidden_widgets = self.hide_widgets_overlapping((x, y, w as i32, h as i32));
        // GPU composited desktop widgets are invisible to GDI screen grabs;
        // hide the ones under the panel (they are covered by it anyway) so the
        // live backdrop matches the real desktop and no sharp widget edges
        // bleed through the glass.
        let theme = self.theme.theme.clone();
        let scale = self.scale.max(0.1);
        let material = (self.cfg.widget_material + 0.16).min(1.0);
        let shapes = vec![
            (
                crate::render::glass_fx::Shape {
                    x: 0.0,
                    y: 0.0,
                    w: w as f32,
                    h: start_menu::PANEL_H * scale,
                    r: start_menu::PANEL_RADIUS * scale,
                },
                false,
            ),
            (
                crate::render::glass_fx::Shape {
                    x: 0.0,
                    y: start_menu::CAPSULE_Y * scale,
                    w: w as f32,
                    h: start_menu::CAPSULE_H * scale,
                    r: start_menu::CAPSULE_RADIUS * scale,
                },
                true,
            ),
        ];
        let live = LiveGlass::start(LiveGlassConfig {
            pos: (x, y),
            size: (w, h),
            shapes,
            scale,
            theme: theme.clone(),
            style: self.cfg.glass,
            material,
            refraction: self.cfg.refraction,
            surface_alpha: GLASS_ALPHA,
            frost_boost: 0.04,
            time: self.time,
            blur: self.cfg.widget_blur,
            target: TARGET_CC_UI,
        });
        if live.is_none() {
            hidden_widgets.clear();
        }
        self.start_menu = Some(StartMenuState {
            hwnd,
            edit,
            edit_font,
            edit_brush,
            win,
            apps,
            icons: HashMap::new(),
            view,
            layout,
            live,
            glass_base: None,
            ink_pol: 0.0,
            shown: false,
            closing: false,
            fade: 0.0,
            dirty: true,
            scroll_vel: 0.0,
            scroll_target: 0.0,
            drag: None,
            hidden_widgets,
        });
    }

    /// Hides desktop widgets, pinned bubbles and the recycle card whose rects
    /// intersect `rect`; returns the windows so they can be restored on close.
    fn hide_widgets_overlapping(&mut self, rect: (i32, i32, i32, i32)) -> Vec<HWND> {
        let (rx, ry, rw, rh) = rect;
        let intersects = |px: i32, py: i32, pw: u32, ph: u32| {
            px < rx + rw && px + pw as i32 > rx && py < ry + rh && py + ph as i32 > ry
        };
        let mut hidden = Vec::new();
        let mut hide = |hwnd: HWND, px: i32, py: i32, pw: u32, ph: u32| {
            if intersects(px, py, pw, ph) && unsafe { IsWindowVisible(hwnd).as_bool() } {
                win::hide_window(hwnd);
                hidden.push(hwnd);
            }
        };
        for d in &self.desk {
            if !d.hidden && d.shown {
                hide(d.win.hwnd, d.win.pos.0, d.win.pos.1, d.win.size.0, d.win.size.1);
            }
        }
        for d in &self.dock_pins {
            if d.shown {
                hide(d.win.hwnd, d.win.pos.0, d.win.pos.1, d.win.size.0, d.win.size.1);
            }
        }
        hide(self.card.hwnd, self.card.pos.0, self.card.pos.1, self.card.size.0, self.card.size.1);
        hidden
    }

    fn restore_hidden_widgets(&mut self, list: &[HWND]) {
        for &hwnd in list {
            if unsafe { IsWindow(hwnd).as_bool() } {
                win::show_no_activate(hwnd);
            }
        }
    }

    /// (wifi_connected, volume, muted, battery_pct, battery_charging) snapshot
    /// for the Start capsule without mutating the whole status bar.
    fn build_status_data_net(&mut self) -> NetStartInfo {
        let net = self.netinfo.snapshot();
        let battery_present = self.desk_world.status.battery
            && self.desk_world.status.battery_percent >= 0;
        NetStartInfo {
            wifi_connected: net.wifi_connected,
            battery_pct: battery_present.then(|| self.desk_world.status.battery_percent.clamp(0, 100)),
            battery_charging: self.desk_world.status.charging,
        }
    }

    fn close_start_menu(&mut self) {
        if let Some(st) = self.start_menu.as_mut() {
            st.closing = true;
        }
    }

    fn destroy_start_menu(&mut self) {
        self.start_icons_rx = None;
        self.start_btn_down = false;
        let Some(mut st) = self.start_menu.take() else {
            return;
        };
        // Stop the live backdrop worker before restoring covered widgets.
        drop(st.live.take());
        let hidden = std::mem::take(&mut st.hidden_widgets);
        unsafe {
            win::hide_window(st.edit);
            let _ = DestroyWindow(st.edit);
            EDIT_OWNER.store(0, Ordering::Relaxed);
            EDIT_OLD_PROC.store(0, Ordering::Relaxed);
            win::hide_window(st.hwnd);
        }
        st.win.set_opacity(0.0);
        unsafe {
            let _ = DestroyWindow(st.hwnd);
            if !st.edit_font.0.is_null() {
                let _ = DeleteObject(st.edit_font);
            }
            if !st.edit_brush.0.is_null() {
                let _ = DeleteObject(st.edit_brush);
            }
        }
        self.restore_hidden_widgets(&hidden);
    }

    /// Shows and focuses the Start menu once its first live glass frame is
    /// ready (or immediately when the live worker is unavailable).
    fn show_start_menu(&mut self) {
        let (hwnd, edit) = match self.start_menu.as_mut() {
            Some(st) if !st.shown && !st.closing => {
                st.shown = true;
                st.fade = 0.0;
                st.win.set_opacity(0.0);
                (st.hwnd, st.edit)
            }
            _ => return,
        };
        self.render_start_now();
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            // Same reveal as the app library: hand keyboard focus directly to
            // the popup EDIT so it becomes the active window and typing works
            // immediately (clicking the panel later re-focuses it via
            // WM_ACTIVATE / WM_APP_REFOCUS_EDIT).
            let _ = ShowWindow(edit, SW_SHOWNA);
            let _ = SetWindowPos(
                edit,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(edit);
            let _ = SetFocus(edit);
        }
    }

    fn render_start_now(&mut self) {
        let theme = self.theme.theme.clone();
        let scale = self.scale.max(0.1);
        let Some(st) = self.start_menu.as_mut() else {
            return;
        };
        if !st.shown && st.glass_base.is_none() {
            return;
        }
        // Glass layer: reuse the worker's cached, live-updated glass pixmap.
        // Only the (cheap) text/icon content is repainted on hover/scroll.
        if let Some(base) = st.glass_base.as_ref() {
            if base.width() == st.win.pix.width() && base.height() == st.win.pix.height() {
                st.win.pix.data_mut().copy_from_slice(base.data());
            }
        } else {
            // Fallback (live worker unavailable): paint plain glass once.
            st.win.pix.data_mut().fill(0);
            let pw = st.win.size.0 as f32;
            let material = (self.cfg.widget_material + 0.16).min(1.0);
            let make = |shape: crate::render::glass_fx::Shape, composite: bool| {
                crate::render::glass_fx::GlassSpec {
                    win_x: st.win.pos.0,
                    win_y: st.win.pos.1,
                    shape,
                    plane: None,
                    blurred: None,
                    blur_w: 0,
                    blur_h: 0,
                    blur_k: 1.0,
                    scale,
                    dark: theme.dark_mix,
                    pal: &theme.pal,
                    accent_from: theme.accent.from,
                    accent_to: theme.accent.to,
                    style: self.cfg.glass,
                    material,
                    refraction: self.cfg.refraction,
                    time: self.time,
                    surface_alpha: 1.0,
                    frost_boost: 0.04,
                    glow: theme.accent.solid.with_a(0.0),
                    shadow: 0.0,
                    hover: 0.0,
                    composite,
                    sharp_backdrop: true,
                }
            };
            let panel = crate::render::glass_fx::Shape {
                x: 0.0,
                y: 0.0,
                w: pw,
                h: start_menu::PANEL_H * scale,
                r: start_menu::PANEL_RADIUS * scale,
            };
            crate::render::glass_fx::paint_glass(&mut st.win.pix, &make(panel, false));
            let capsule = crate::render::glass_fx::Shape {
                x: 0.0,
                y: start_menu::CAPSULE_Y * scale,
                w: pw,
                h: start_menu::CAPSULE_H * scale,
                r: start_menu::CAPSULE_RADIUS * scale,
            };
            crate::render::glass_fx::paint_glass(&mut st.win.pix, &make(capsule, true));
        }
        let mut content_theme = theme.clone();
        // Light crystal glass over a bright wallpaper is still a bright
        // surface: keep dark ink in the light theme instead of letting the
        // raw wallpaper luminance flip the Start menu to pale text.
        let pol = st.ink_pol;
        let ink = crate::widgets::Pal::for_ink(if theme.is_dark() { pol } else { pol.min(0.22) });
        content_theme.pal.ink = ink.text;
        content_theme.pal.ink2 = ink.sub;
        content_theme.pal.ink3 = ink.faint;
        st.layout = start_menu::layout(&st.view);
        start_menu::paint_content(
            &mut st.win.pix,
            &st.view,
            &st.layout,
            &st.icons,
            &content_theme,
            &mut self.text,
            scale,
        );
        let snap = st.win.present();
        if let (Some(snap), Some(live)) = (snap, st.live.as_ref()) {
            live.set_snapshot(snap);
        }
        st.dirty = false;
    }

    fn on_start_mouse(&mut self, msg: u32, lp: LPARAM, wp: WPARAM) {
        if self.start_menu.as_ref().is_none_or(|s| s.closing) {
            return;
        }
        let s = self.scale.max(0.1);
        match msg {
            WM_MOUSEMOVE => {
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                let (lx, ly) = (x as f32 / s, y as f32 / s);
                // Drag-to-scroll (finger-style): once the pointer moves past a
                // small threshold it pans the app flow with rubber-band
                // resistance beyond either end and releases with inertia.
                if self.start_btn_down {
                    let now = Instant::now();
                    if let Some(st) = self.start_menu.as_mut() {
                        if let Some(d) = st.drag.as_mut() {
                            if !d.active && (ly - d.start_y).abs() > 6.0 {
                                d.active = true;
                            }
                            if d.active {
                                let max = st.layout.scroll_max;
                                let raw = d.start_scroll - (ly - d.start_y);
                                let resisted = if raw < 0.0 {
                                    raw * 0.35
                                } else if raw > max {
                                    max + (raw - max) * 0.35
                                } else {
                                    raw
                                };
                                let dt = now.duration_since(d.last_t).as_secs_f32().max(0.001);
                                let v = (-(ly - d.last_y) / dt).clamp(-3200.0, 3200.0);
                                d.last_y = ly;
                                d.last_t = now;
                                st.view.scroll = resisted;
                                st.scroll_vel = v;
                                st.scroll_target = resisted.clamp(0.0, max);
                                st.view.hover = StartHit::None;
                                st.layout = start_menu::layout(&st.view);
                                st.dirty = true;
                                return;
                            }
                        }
                    }
                }
                let hit = match self.start_menu.as_ref() {
                    Some(st) => start_menu::hit_test(&st.view, &st.layout, lx, ly),
                    None => StartHit::None,
                };
                let changed = self.start_menu.as_ref().is_some_and(|st| st.view.hover != hit);
                if changed {
                    if let Some(st) = self.start_menu.as_mut() {
                        st.view.hover = hit;
                        st.dirty = true;
                    }
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
                self.start_wheel(delta);
            }
            WM_LBUTTONDOWN => {
                self.start_btn_down = true;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                let ly = y as f32 / s;
                if let Some(st) = self.start_menu.as_mut() {
                    let now = Instant::now();
                    st.drag = Some(StartScrollDrag {
                        start_y: ly,
                        start_scroll: st.view.scroll,
                        last_y: ly,
                        last_t: now,
                        active: false,
                    });
                }
            }
            WM_LBUTTONUP => {
                if !self.start_btn_down {
                    return;
                }
                self.start_btn_down = false;
                let was_drag = self
                    .start_menu
                    .as_ref()
                    .and_then(|st| st.drag.as_ref())
                    .is_some_and(|d| d.active);
                if let Some(st) = self.start_menu.as_mut() {
                    if was_drag {
                        st.scroll_target = st.view.scroll.clamp(0.0, st.layout.scroll_max);
                    }
                    st.drag = None;
                }
                if was_drag {
                    return;
                }
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                let (lx, ly) = (x as f32 / s, y as f32 / s);
                let hit = match self.start_menu.as_ref() {
                    Some(st) => start_menu::hit_test(&st.view, &st.layout, lx, ly),
                    None => StartHit::None,
                };
                self.start_activate(hit);
                // Hand keyboard/IME focus back to the search EDIT once the
                // click on the glass has been processed (posting it avoids
                // stealing the click from the panel).
                if let Some(st) = self.start_menu.as_ref().filter(|s| !s.closing) {
                    let _ = unsafe {
                        PostMessageW(st.edit, WM_APP_REFOCUS_EDIT, WPARAM(0), LPARAM(0))
                    };
                }
            }
            _ => {}
        }
    }

    fn start_wheel(&mut self, delta: i16) {
        let notches = (delta as f32 / 120.0).round() as i32;
        if notches == 0 {
            return;
        }
        let Some(st) = self.start_menu.as_mut() else {
            return;
        };
        let max = st.layout.scroll_max;
        let dpx = -notches as f32 * 74.0;
        st.scroll_target = (st.scroll_target + dpx).clamp(0.0, max);
        st.scroll_vel = (st.scroll_vel + dpx * 4.2).clamp(-2800.0, 2800.0);
        // Pushing further past either end kicks the flow a little way out so
        // the spring visibly rebounds it (rubber-band feedback on the wheel).
        if (st.scroll_target <= 0.0 && dpx < 0.0) || (st.scroll_target >= max && dpx > 0.0) {
            st.view.scroll = (st.view.scroll + dpx * 0.22).clamp(-64.0, max + 64.0);
        }
        st.drag = None;
        st.view.hover = StartHit::None;
        st.dirty = true;
    }

    fn start_activate(&mut self, hit: StartHit) {
        if hit == StartHit::None {
            if self.start_menu.as_ref().is_some_and(|s| s.view.power_open) {
                if let Some(st) = self.start_menu.as_mut() {
                    st.view.power_open = false;
                    st.dirty = true;
                }
            }
            return;
        }
        match hit {
            StartHit::AllApps => {
                if let Some(st) = self.start_menu.as_mut() {
                    st.view.all_apps = !st.view.all_apps;
                    st.view.scroll = 0.0;
                    st.scroll_vel = 0.0;
                    st.scroll_target = 0.0;
                    st.drag = None;
                    st.view.hover = StartHit::None;
                }
                self.start_refilter();
            }
            StartHit::Tile(idx) | StartHit::ListApp(idx) => {
                self.start_launch(idx);
            }
            StartHit::Power => {
                if let Some(st) = self.start_menu.as_mut() {
                    st.view.power_open = !st.view.power_open;
                    st.dirty = true;
                }
            }
            StartHit::PowerAction(action) => {
                self.start_power_action(action);
            }
            StartHit::Tray => {
                self.close_start_menu();
                self.toggle_tray_panel();
            }
            StartHit::Wifi | StartHit::Volume | StartHit::Battery => {
                self.close_start_menu();
                self.toggle_control_center();
            }
            StartHit::Account => {
                self.close_start_menu();
                shell::shell_open("ms-settings:yourinfo", None);
            }
            StartHit::Search => {
                if let Some(st) = self.start_menu.as_mut() {
                    st.view.power_open = false;
                    st.dirty = true;
                }
            }
            StartHit::None => {}
        }
    }

    fn start_launch(&mut self, idx: usize) {
        let target = self
            .start_menu
            .as_ref()
            .and_then(|s| s.apps.get(idx))
            .map(|a| a.target.clone());
        let Some(target) = target else { return };
        self.close_start_menu();
        if target == "shell:RecycleBinFolder" {
            shell::open_bin();
        } else if let Some(rest) = target.strip_prefix("shell:") {
            shell::shell_open("explorer.exe", Some(rest));
        } else {
            shell::shell_open(&target, None);
        }
    }

    fn start_power_action(&mut self, action: start_menu::PowerAction) {
        use start_menu::PowerAction;
        self.close_start_menu();
        match action {
            PowerAction::Lock => {
                shell::shell_open("rundll32.exe", Some("user32.dll,LockWorkStation"));
            }
            PowerAction::Sleep => {
                shell::shell_open("rundll32.exe", Some("powrprof.dll,SetSuspendState 0,1,0"));
            }
            PowerAction::Shutdown => {
                shell::shell_open("shutdown.exe", Some("/s /t 0"));
            }
            PowerAction::Restart => {
                shell::shell_open("shutdown.exe", Some("/r /t 0"));
            }
            PowerAction::SignOut => {
                shell::shell_open("shutdown.exe", Some("/l"));
            }
        }
    }

    /// `WM_COMMAND` EN_CHANGE from the Start search EDIT.
    fn start_on_text(&mut self) {
        let Some(st) = &self.start_menu else { return };
        let mut buf = [0u16; 128];
        let n = unsafe { GetWindowTextW(st.edit, &mut buf) } as usize;
        let q = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
        let changed = self
            .start_menu
            .as_ref()
            .is_some_and(|s| s.view.query != q);
        if changed {
            if let Some(st) = self.start_menu.as_mut() {
                st.view.query = q;
            }
            self.start_refilter();
        }
    }

    /// Commands forwarded by the shared EDIT subclass: 1 Esc, 2 Enter, and
    /// `2000 + 100 + notches` for wheel scrolling.
    fn on_start_cmd(&mut self, cmd: i32) {
        if self.start_menu.is_none() {
            return;
        }
        match cmd {
            1 => {
                if self.start_menu.as_ref().is_some_and(|s| s.view.power_open) {
                    if let Some(st) = self.start_menu.as_mut() {
                        st.view.power_open = false;
                        st.dirty = true;
                    }
                } else if self.start_menu.as_ref().is_some_and(|s| !s.view.query.is_empty()) {
                    unsafe {
                        if let Some(st) = self.start_menu.as_ref() {
                            let _ = SetWindowTextW(st.edit, PCWSTR(crate::sys::to_wide("").as_ptr()));
                        }
                    }
                    self.start_on_text();
                } else {
                    self.close_start_menu();
                }
            }
            2 => {
                let first = self
                    .start_menu
                    .as_ref()
                    .and_then(|s| s.view.filtered.first().copied());
                if let Some(idx) = first {
                    self.start_launch(idx);
                }
            }
            c if c >= 2100 => self.start_wheel((((c - 2100) as f32) * 120.0) as i16),
            _ => {}
        }
    }

    // -- custom hidden-tray panel ------------------------------------------

    /// Tray icons for the panel: live icons captured by our tray host first,
    /// then registry-discovered running apps that the host has not seen yet.
    fn tray_entries(&mut self) -> Vec<TrayAppEntry> {
        let mut entries: Vec<TrayAppEntry> = Vec::new();
        let mut seen_exes: Vec<String> = Vec::new();
        if let Some(h) = &self.tray_host {
            if h.is_alive() {
                for icon in h.snapshot() {
                    let exe = icon.exe.to_ascii_lowercase();
                    if exe.is_empty() || exe.ends_with("\\explorer.exe") {
                        continue;
                    }
                    let name = tray_icons::friendly_name_from_tip(&icon.tip, &exe);
                    let pix = icon.icon.or_else(|| appicon::load_icon(&exe));
                    seen_exes.push(exe.clone());
                    entries.push(TrayAppEntry {
                        name,
                        exe,
                        icon: pix,
                        host_key: Some(icon.key),
                    });
                }
            }
        }
        // The host sees every icon registered through the shell from now on.
        // Show only those while the host is live: every one of them answers
        // left/right clicks with the app's own native callback/menu. The
        // registry list is kept only as a fallback when the host has nothing
        // (e.g. it could not start), so the panel never mixes in icons whose
        // right-click would have to fall back to an in-app substitute menu.
        if entries.is_empty() {
            for e in tray_icons::list_hidden_tray_apps() {
                if e.exe.ends_with("\\glasshome.exe") {
                    continue;
                }
                if !seen_exes.iter().any(|x| x == &e.exe) {
                    entries.push(e);
                }
            }
        }
        entries
    }

    fn toggle_tray_panel(&mut self) {
        if self.tray_panel.as_ref().is_some_and(|t| !t.closing) {
            self.close_tray_panel();
        } else {
            self.open_tray_panel();
        }
    }

    /// Begins the tray panel's fade-out; `tick_popup_fades` destroys it.
    fn close_tray_panel(&mut self) {
        self.tray_panel_btn_down = false;
        if let Some(h) = &self.tray_host {
            h.hover(
                None,
                windows::Win32::Foundation::POINT::default(),
                windows::Win32::Foundation::RECT::default(),
            );
        }
        if let Some(t) = self.tray_panel.as_mut() {
            t.closing = true;
        }
    }

    fn destroy_tray_panel(&mut self) {
        self.tray_panel_btn_down = false;
        if let Some(mut t) = self.tray_panel.take() {
            drop(t.live.take());
            let hidden = std::mem::take(&mut t.hidden_widgets);
            let hwnd = t.win.hwnd;
            win::hide_window(hwnd);
            t.win.set_opacity(0.0);
            drop(t);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            self.restore_hidden_widgets(&hidden);
        }
    }

    fn open_tray_panel(&mut self) {
        self.destroy_tray_panel();
        self.destroy_top_panel();
        self.destroy_control_center();
        if !self.cfg.top_bar {
            return;
        }
        let Some(sb) = self.status_bar.as_ref() else {
            return;
        };
        let (sbx, sby, sbw, sbh) = (sb.pos.0, sb.pos.1, sb.size.0 as i32, sb.size.1 as i32);
        let entries = self.tray_entries();
        let layout = tray_panel::layout(entries.len());
        let s = self.scale.max(0.1);
        let pw = (layout.w * s).round().max(120.0) as u32;
        let ph = (layout.h * s).round().max(80.0) as u32;
        let bar = status_bar::layout(&self.status_data, self.status_width_logical, &mut self.text);
        let block = bar.tray;
        if let Some(h) = &self.tray_host {
            h.set_anchor(windows::Win32::Foundation::RECT {
                left: sbx + (block[0] * s).round() as i32,
                top: sby + (block[1] * s).round() as i32,
                right: sbx + ((block[0] + block[2]) * s).round() as i32,
                bottom: sby + ((block[1] + block[3]) * s).round() as i32,
            });
            self.tray_host_gen = h.version();
        }
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        let wa = work_area_near(vx + vw / 2, vy + vh / 2);
        let right = if block[2] > 0.0 {
            sbx + ((block[0] + block[2]) * s).round() as i32
        } else {
            sbx + sbw
        };
        let x = (right - pw as i32).clamp(wa.left + 6, (wa.right - 6 - pw as i32).max(wa.left + 6));
        let y = (sby + sbh + (3.0 * s).round() as i32)
            .min((wa.bottom - ph as i32 - 6).max(wa.top + 4));
        let win_y = y.max(wa.top + 4);
        // Hide GPU-composited widgets under the panel so the GDI backdrop
        // grab sees the same desktop that DWM composites behind the glass.
        let hidden_widgets = self.hide_widgets_overlapping((x, win_y, pw as i32, ph as i32));
        let title = crate::sys::to_wide("Glass Home Tray Panel");
        let ptr: *mut App = self;
        let Some(hwnd) = win::create_layered_window(
            TRAY_PANEL_CLASS,
            PCWSTR(title.as_ptr()),
            WS_EX_TOPMOST,
            pw as i32,
            ph as i32,
            ptr.cast(),
        ) else {
            self.restore_hidden_widgets(&hidden_widgets);
            return;
        };
        let Some(mut win) = Win::attach(hwnd, pw, ph) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            self.restore_hidden_widgets(&hidden_widgets);
            return;
        };
        win.pos = (x, win_y);
        win::resize_window(hwnd, x, win_y, pw as i32, ph as i32, Some(Z_TOPMOST));
        let live = LiveGlass::start(LiveGlassConfig {
            pos: (x, win_y),
            size: (pw, ph),
            shapes: vec![(
                crate::render::glass_fx::Shape {
                    x: 0.0,
                    y: 0.0,
                    w: pw as f32,
                    h: ph as f32,
                    r: tray_panel::RADIUS * s,
                },
                false,
            )],
            scale: s,
            theme: self.theme.theme.clone(),
            style: self.cfg.glass,
            material: self.cfg.widget_material,
            refraction: self.cfg.refraction,
            surface_alpha: GLASS_ALPHA,
            frost_boost: 0.04,
            time: self.time,
            blur: self.cfg.widget_blur,
            target: TARGET_CC_UI,
        });
        let hidden_widgets = if live.is_some() {
            hidden_widgets
        } else {
            self.restore_hidden_widgets(&hidden_widgets);
            Vec::new()
        };
        self.tray_panel = Some(TrayPanelState {
            win,
            entries,
            layout,
            hover: None,
            live,
            glass_base: None,
            ink_pol: 0.0,
            shown: false,
            hidden_widgets,
            fade: 0.0,
            closing: false,
        });
    }

    fn render_tray_panel_now(&mut self) {
        let theme = self.theme.theme.clone();
        let scale = self.scale;
        let Some(t) = self.tray_panel.as_mut() else {
            return;
        };
        if !t.shown && t.glass_base.is_none() {
            return;
        }
        let mut content_theme = theme.clone();
        let ink = crate::widgets::Pal::for_ink(if theme.is_dark() {
            t.ink_pol
        } else {
            t.ink_pol.min(0.22)
        });
        content_theme.pal.ink = ink.text;
        content_theme.pal.ink2 = ink.sub;
        content_theme.pal.ink3 = ink.faint;
        if let Some(base) = t.glass_base.as_ref() {
            if base.width() == t.win.pix.width() && base.height() == t.win.pix.height() {
                t.win.pix.data_mut().copy_from_slice(base.data());
            }
        } else {
            // Fallback when the live worker is unavailable.
            let (pw, ph) = (t.win.size.0 as f32, t.win.size.1 as f32);
            t.win.pix.data_mut().fill(0);
            let spec = crate::render::glass_fx::GlassSpec {
                win_x: t.win.pos.0,
                win_y: t.win.pos.1,
                shape: crate::render::glass_fx::Shape {
                    x: 0.0,
                    y: 0.0,
                    w: pw,
                    h: ph,
                    r: tray_panel::RADIUS * scale,
                },
                plane: None,
                blurred: None,
                blur_w: 0,
                blur_h: 0,
                blur_k: 1.0,
                scale,
                dark: theme.dark_mix,
                pal: &theme.pal,
                accent_from: theme.accent.from,
                accent_to: theme.accent.to,
                style: self.cfg.glass,
                material: self.cfg.widget_material,
                refraction: self.cfg.refraction,
                time: self.time,
                surface_alpha: 1.0,
                frost_boost: 0.04,
                glow: theme.accent.solid.with_a(0.0),
                shadow: 0.0,
                hover: 0.0,
                composite: false,
                sharp_backdrop: true,
            };
            crate::render::glass_fx::paint_glass(&mut t.win.pix, &spec);
        }
        let english = !self.tr.zh;
        tray_panel::paint_tray_panel_content(
            &mut t.win.pix,
            &t.entries,
            &content_theme,
            &mut self.text,
            scale,
            t.hover,
            english,
        );
        let snap = t.win.present();
        if let (Some(snap), Some(live)) = (snap, t.live.as_ref()) {
            live.set_snapshot(snap);
        }
    }

    fn on_tray_panel_mouse(&mut self, msg: u32, lp: LPARAM) {
        if self.tray_panel.as_ref().is_none_or(|t| t.closing) {
            return;
        }
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let s = self.scale.max(0.1);
        let lx = x as f32 / s;
        let ly = y as f32 / s;
        let hit = self
            .tray_panel
            .as_ref()
            .and_then(|t| tray_panel::hit_test(&t.layout, lx, ly));
        // Screen-space rect of a cell + the pointer position inside the panel,
        // used for `Shell_NotifyIconGetRect` answers and v4 callback wParam.
        let cell_screen = |t: &TrayPanelState, i: usize| -> windows::Win32::Foundation::RECT {
            let c = &t.layout.cells[i];
            windows::Win32::Foundation::RECT {
                left: t.win.pos.0 + (c[0] * s).round() as i32,
                top: t.win.pos.1 + (c[1] * s).round() as i32,
                right: t.win.pos.0 + ((c[0] + c[2]) * s).round() as i32,
                bottom: t.win.pos.1 + ((c[1] + c[3]) * s).round() as i32,
            }
        };
        let at_screen = |t: &TrayPanelState| windows::Win32::Foundation::POINT {
            x: t.win.pos.0 + x,
            y: t.win.pos.1 + y,
        };
        match msg {
            WM_MOUSEMOVE => {
                let changed = self.tray_panel.as_ref().is_some_and(|t| t.hover != hit);
                if changed {
                    if let Some(t) = self.tray_panel.as_mut() {
                        t.hover = hit;
                    }
                    if let Some(h) = &self.tray_host {
                        if let (Some(t), Some(i)) = (self.tray_panel.as_ref(), hit) {
                            let key = t.entries.get(i).and_then(|e| e.host_key.clone());
                            h.hover(key.as_deref(), at_screen(t), cell_screen(t, i));
                        } else {
                            h.hover(
                                None,
                                windows::Win32::Foundation::POINT::default(),
                                windows::Win32::Foundation::RECT::default(),
                            );
                        }
                    }
                    self.render_tray_panel_now();
                }
            }
            WM_LBUTTONUP => {
                let Some(i) = hit else { return };
                let Some((exe, host_key)) = self
                    .tray_panel
                    .as_ref()
                    .and_then(|t| t.entries.get(i))
                    .map(|e| (e.exe.clone(), e.host_key.clone()))
                else {
                    return;
                };
                if let Some(key) = host_key {
                    // Send the shell's left-click callback directly to the app;
                    // it raises its own window (or shows a menu) as it would
                    // from the real notification area.
                    let (at, cell) = match self.tray_panel.as_ref() {
                        Some(t) => (at_screen(t), cell_screen(t, i)),
                        None => return,
                    };
                    if let Some(h) = &self.tray_host {
                        h.hover(
                            None,
                            windows::Win32::Foundation::POINT::default(),
                            windows::Win32::Foundation::RECT::default(),
                        );
                    }
                    self.destroy_tray_panel();
                    if let Some(h) = &self.tray_host {
                        h.send(&key, crate::sys::tray_host::HostAction::Left, at, cell);
                    }
                    return;
                }
                self.close_tray_panel();
                if exe.ends_with("\\glasshome.exe") {
                    self.show_console();
                } else {
                    tray_icons::activate_tray_app(&exe);
                }
            }
            WM_RBUTTONUP => {
                let Some(i) = hit else { return };
                let Some((name, exe, host_key)) = self
                    .tray_panel
                    .as_ref()
                    .and_then(|t| t.entries.get(i))
                    .map(|e| (e.name.clone(), e.exe.clone(), e.host_key.clone()))
                else {
                    return;
                };
                if let Some(key) = host_key {
                    // Native app context menu: right-click callback straight to
                    // the tray icon's owner; our panel disappears first so the
                    // menu never overlaps it and no custom menu is substituted.
                    let (at, cell) = match self.tray_panel.as_ref() {
                        Some(t) => (at_screen(t), cell_screen(t, i)),
                        None => return,
                    };
                    if let Some(h) = &self.tray_host {
                        h.hover(
                            None,
                            windows::Win32::Foundation::POINT::default(),
                            windows::Win32::Foundation::RECT::default(),
                        );
                    }
                    self.destroy_tray_panel();
                    if let Some(h) = &self.tray_host {
                        h.send(&key, crate::sys::tray_host::HostAction::Right, at, cell);
                    }
                    return;
                }
                // Registry-only fallback entry (host never saw this icon): show
                // the in-app menu as before.
                let cursor = win::cursor_pos();
                self.tray_menu_target = Some((name, exe.clone()));
                self.close_tray_panel();
                let en = !self.tr.zh;
                let pinned = self
                    .cfg
                    .dock_items
                    .iter()
                    .any(|it| it.target.eq_ignore_ascii_case(&exe));
                let mut items = Vec::new();
                let mut actions = Vec::new();
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(if en { "Open" } else { "打开" }, MenuIcon::Open).sep(),
                    MenuAction::TrayOpen,
                );
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(
                        if pinned {
                            if en { "Remove from Dock" } else { "从 Dock 移除" }
                        } else if en {
                            "Pin to Dock"
                        } else {
                            "固定到 Dock"
                        },
                        if pinned { MenuIcon::Remove } else { MenuIcon::Pin },
                    ),
                    MenuAction::TrayToggleDock,
                );
                menu_push(
                    &mut items,
                    &mut actions,
                    MenuItem::new(
                        if en { "Open file location" } else { "打开文件位置" },
                        MenuIcon::Reveal,
                    )
                    .sep(),
                    MenuAction::TrayReveal,
                );
                if !exe.ends_with("\\glasshome.exe") {
                    menu_push(
                        &mut items,
                        &mut actions,
                        MenuItem::new(if en { "Exit app" } else { "退出应用" }, MenuIcon::Exit)
                            .danger(),
                        MenuAction::TrayExit,
                    );
                }
                self.show_system_menu_at(items, actions, cursor, false);
            }
            _ => {}
        }
    }

    fn show_status_menu(&mut self) {
        let en = !self.tr.zh;
        let mut items = Vec::new();
        let mut actions = Vec::new();
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if self.cfg.top_bar {
                    if en { "Hide top bar" } else { "隐藏顶部状态栏" }
                } else if en {
                    "Show top bar"
                } else {
                    "显示顶部状态栏"
                },
                MenuIcon::Window,
            ),
            MenuAction::ToggleTopBar,
        );
        let mode = self.cfg.top_bar_mode;
        for (label_zh, label_en, m) in [
            ("桌面常显", "Always visible (desktop)", TopBarMode::Desktop),
            ("置顶常显", "Always on top", TopBarMode::Topmost),
            ("自动隐藏", "Auto-hide", TopBarMode::AutoHide),
        ] {
            menu_push(
                &mut items,
                &mut actions,
                MenuItem::new(if en { label_en } else { label_zh }, MenuIcon::Window)
                    .checked(mode == m),
                MenuAction::SetTopBarMode(m),
            );
        }
        menu_push(
            &mut items,
            &mut actions,
            MenuItem::new(
                if en {
                    "Hide Windows taskbar"
                } else {
                    "隐藏 Windows 原始任务栏"
                },
                MenuIcon::Window,
            )
            .checked(self.cfg.hide_win_taskbar),
            MenuAction::ToggleHideTaskbar,
        );
        if let Some(first) = items.first_mut() {
            first.sep_after = true;
        }
        self.show_custom_menu(items, actions);
    }

    // -- top-bar dedicated panels -----------------------------------------

    fn build_panel_data(&self) -> PanelData {
        let en = !self.tr.zh;
        let w = &self.desk_world;
        let time = format!("{:02}:{:02}", w.now.hour, w.now.minute);
        let zh_wd = [
            "周一", "周二", "周三", "周四", "周五", "周六", "周日",
        ];
        let en_wd = [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ];
        let en_mon = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let wi = w.weekday.rem_euclid(7) as usize;
        let date_long = if en {
            let mon = en_mon
                .get((w.now.month as usize).saturating_sub(1))
                .copied()
                .unwrap_or("");
            format!("{}, {} {}, {}", en_wd[wi], mon, w.now.day, w.now.year)
        } else {
            format!("{}年{}月{}日 {}", w.now.year, w.now.month, w.now.day, zh_wd[wi])
        };
        let lunar = w
            .lunar
            .as_ref()
            .map(|c| c.month_day(w.now.year, w.now.month, w.now.day))
            .unwrap_or_default();
        let city = if w.city.trim().is_empty() {
            if en { "Local".to_string() } else { "本地".to_string() }
        } else {
            w.city.clone()
        };
        let weather_hours = w
            .weather
            .hours
            .iter()
            .take(6)
            .map(|h| (h.label.clone(), h.code, h.day, h.temp))
            .collect();
        let weather_days = w
            .weather
            .days
            .iter()
            .take(4)
            .map(|d| (d.label.clone(), d.code, d.lo, d.hi))
            .collect();
        let (
            media_active,
            media_title,
            media_artist,
            media_app,
            media_playing,
            media_pos,
            media_dur,
            media_can_prev,
            media_can_play,
            media_can_next,
        ) = match &w.media {
            Some(m) if m.active => (
                true,
                m.title.clone(),
                m.artist.clone(),
                m.app_name.clone(),
                m.playing,
                m.position,
                m.duration,
                m.can_prev,
                m.can_play,
                m.can_next,
            ),
            _ => (
                false,
                String::new(),
                String::new(),
                String::new(),
                false,
                0.0,
                0.0,
                false,
                false,
                false,
            ),
        };
        let battery_present = w.status.battery && w.status.battery_percent >= 0;
        let notifications: Vec<PanelNotice> = self
            .notifications
            .iter()
            .rev()
            .map(|n| PanelNotice {
                title: n.title.clone(),
                body: n.body.clone(),
                time: n.time.clone(),
            })
            .collect();
        PanelData {
            english: en,
            time,
            date_long,
            lunar,
            city,
            year: w.now.year,
            month: w.now.month.clamp(1, 12) as u32,
            day: w.now.day.clamp(1, 31) as u32,
            weekday: w.weekday.rem_euclid(7),
            cal_view_year: self.cal_view.map(|(y, _)| y).unwrap_or(0),
            cal_view_month: self.cal_view.map(|(_, m)| m).unwrap_or(0),
            cal_selected: self.cal_selected.unwrap_or(0),
            weather_ok: w.weather.ok,
            weather_city: w.weather.city.clone(),
            weather_temp: w.weather.temp,
            weather_hi: w.weather.hi,
            weather_lo: w.weather.lo,
            weather_code: w.weather.code,
            weather_day: w.weather.day,
            weather_hours,
            weather_days,
            weather_error: w.weather.error.clone(),
            cpu: w.cpu.clamp(0.0, 1.0),
            memory: w.memory.clamp(0.0, 1.0),
            disk: w.disk.clamp(0.0, 1.0),
            memory_gb: w.memory_gb,
            memory_total_gb: w.memory_total_gb,
            disk_free_gb: w.disk_free_gb,
            battery_present,
            battery_pct: if battery_present {
                w.status.battery_percent.clamp(0, 100)
            } else {
                0
            },
            charging: w.status.charging,
            media_active,
            media_title,
            media_artist,
            media_app,
            media_playing,
            media_pos,
            media_dur,
            media_art: w.media_art.clone(),
            media_can_prev,
            media_can_play,
            media_can_next,
            notifications,
        }
    }

    /// Begins the top panel's fade-out; `tick_popup_fades` destroys it.
    fn close_top_panel(&mut self) {
        self.top_panel_btn_down = false;
        if let Some(p) = self.top_panel.as_mut() {
            p.closing = true;
        }
    }

    fn destroy_top_panel(&mut self) {
        self.top_panel_btn_down = false;
        if let Some(p) = self.top_panel.take() {
            let hwnd = p.win.hwnd;
            unsafe {
                win::hide_window(hwnd);
                drop(p);
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    fn toggle_top_panel(&mut self, kind: PanelKind) {
        if self
            .top_panel
            .as_ref()
            .is_some_and(|p| p.kind == kind && !p.closing)
        {
            self.close_top_panel();
            return;
        }
        if kind == PanelKind::Calendar {
            self.cal_view = None;
            self.cal_selected = None;
        }
        self.open_top_panel(kind);
    }

    fn open_top_panel(&mut self, kind: PanelKind) {
        self.destroy_top_panel();
        if !self.cfg.top_bar {
            return;
        }
        let Some(sb) = self.status_bar.as_ref() else {
            return;
        };
        let (sbx, sby, sbw, sbh) = (sb.pos.0, sb.pos.1, sb.size.0 as i32, sb.size.1 as i32);
        let _ = sbw;
        let max_width = (self.status_width_logical - 24.0).max(320.0);
        let data = self.build_panel_data();
        let layout = top_panels::layout(kind, &data, &mut self.text, max_width);
        let s = self.scale.max(0.1);
        let pw = (layout.visible[2] * s).round().max(120.0) as u32;
        let ph = (layout.visible[3] * s).round().max(120.0) as u32;
        let bar = status_bar::layout(&self.status_data, self.status_width_logical, &mut self.text);
        let block = match kind {
            PanelKind::Weather => bar.weather,
            PanelKind::System => bar.system,
            PanelKind::Battery => bar.battery,
            PanelKind::Media => bar.media,
            PanelKind::Calendar => bar.clock,
            PanelKind::Notifications => bar.notifications,
        };
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        let wa = work_area_near(vx + vw / 2, vy + vh / 2);
        let center_x = if block[2] > 0.0 {
            sbx + ((block[0] + block[2] * 0.5) * s).round() as i32
        } else {
            sbx + (sbw / 2)
        };
        let x = (center_x - pw as i32 / 2)
            .clamp(wa.left + 6, (wa.right - 6 - pw as i32).max(wa.left + 6));
        let y = (sby + sbh + (3.0 * s).round() as i32).min(wa.bottom - ph as i32 - 6);
        let title = crate::sys::to_wide("Glass Home Top Panel");
        let ptr: *mut App = self;
        let Some(hwnd) = win::create_layered_window(
            TOP_PANEL_CLASS,
            PCWSTR(title.as_ptr()),
            WS_EX_TOPMOST,
            pw as i32,
            ph as i32,
            ptr.cast(),
        ) else {
            return;
        };
        let Some(mut win) = Win::attach(hwnd, pw, ph) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            };
            return;
        };
        win.pos = (x, y.max(wa.top + 4));
        win::resize_window(hwnd, x, win.pos.1, pw as i32, ph as i32, Some(Z_TOPMOST));
        self.top_panel = Some(TopPanelState {
            win,
            kind,
            data,
            hover: PanelHit::None,
            max_width,
            last_sec: Some(Instant::now()),
            fade: 0.0,
            closing: false,
        });
        self.render_top_panel_now();
        if let Some(p) = self.top_panel.as_mut() {
            p.win.set_opacity(0.0);
        }
        win::show_no_activate(hwnd);
    }

    fn render_top_panel_now(&mut self) {
        let theme = self.theme.theme.clone();
        let scale = self.scale;
        let Some(p) = self.top_panel.as_mut() else {
            return;
        };
        top_panels::paint_top_panel(
            &mut p.win.pix,
            p.kind,
            &p.data,
            &theme,
            &mut self.text,
            scale,
            p.hover,
        );
        let _ = p.win.present();
    }

    fn refresh_top_panel(&mut self) {
        let Some((kind, max_width)) = self
            .top_panel
            .as_ref()
            .filter(|p| !p.closing)
            .map(|p| (p.kind, p.max_width))
        else {
            return;
        };
        let data = self.build_panel_data();
        let layout = top_panels::layout(kind, &data, &mut self.text, max_width);
        let s = self.scale.max(0.1);
        let pw = (layout.visible[2] * s).round().max(120.0) as u32;
        let ph = (layout.visible[3] * s).round().max(120.0) as u32;
        let mut resized = None;
        if let Some(p) = self.top_panel.as_mut() {
            if (pw, ph) != p.win.size && p.win.resize(pw, ph) {
                resized = Some((p.win.hwnd, p.win.pos.0, p.win.pos.1));
            }
            p.data = data;
            p.last_sec = Some(Instant::now());
        }
        if let Some((hwnd, x, y)) = resized {
            win::resize_window(hwnd, x, y, pw as i32, ph as i32, Some(Z_TOPMOST));
        }
        self.render_top_panel_now();
    }

    fn on_top_panel_mouse(&mut self, msg: u32, lp: LPARAM) {
        if self.top_panel.as_ref().is_none_or(|p| p.closing) {
            return;
        }
        let (x, y) = {
            let x = (lp.0 & 0xFFFF) as i16 as i32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
            (x, y)
        };
        let s = self.scale.max(0.1);
        let lx = x as f32 / s;
        let ly = y as f32 / s;
        let hit = match self.top_panel.as_ref() {
            Some(p) => {
                top_panels::hit_test(p.kind, &p.data, &mut self.text, p.max_width, lx, ly)
            }
            None => return,
        };
        match msg {
            WM_MOUSEMOVE => {
                let changed = self.top_panel.as_ref().is_some_and(|p| p.hover != hit);
                if changed {
                    if let Some(p) = self.top_panel.as_mut() {
                        p.hover = hit;
                    }
                    self.render_top_panel_now();
                }
            }
            WM_LBUTTONUP => {
                let (can_prev, can_play, can_next) = self
                    .top_panel
                    .as_ref()
                    .map(|p| {
                        (
                            p.data.media_can_prev,
                            p.data.media_can_play,
                            p.data.media_can_next,
                        )
                    })
                    .unwrap_or((false, false, false));
                match hit {
                    PanelHit::Close => self.close_top_panel(),
                    PanelHit::MediaPrev if can_prev => {
                        self.desk_music_action(-1);
                        self.refresh_top_panel();
                    }
                    PanelHit::MediaPlay if can_play => {
                        self.desk_music_action(0);
                        self.refresh_top_panel();
                    }
                    PanelHit::MediaNext if can_next => {
                        self.desk_music_action(1);
                        self.refresh_top_panel();
                    }
                    PanelHit::CalendarPrev
                    | PanelHit::CalendarNext
                    | PanelHit::CalendarToday
                    | PanelHit::CalendarDay(_) => self.on_calendar_hit(hit),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn on_top_panel_wheel(&mut self, wp: WPARAM) {
        if !self
            .top_panel
            .as_ref()
            .is_some_and(|p| p.kind == PanelKind::Calendar && !p.closing)
        {
            return;
        }
        let delta = ((wp.0 >> 16) & 0xFFFF) as i16;
        if delta > 0 {
            self.on_calendar_hit(PanelHit::CalendarPrev);
        } else if delta < 0 {
            self.on_calendar_hit(PanelHit::CalendarNext);
        }
    }

    /// Previous / next month, jump to today, or select a day in the calendar
    /// panel; the panel refreshes (and resizes when the week count changes).
    fn on_calendar_hit(&mut self, hit: PanelHit) {
        let Some(p) = self.top_panel.as_ref() else {
            return;
        };
        if p.kind != PanelKind::Calendar {
            return;
        }
        let (vy, vm) = if p.data.cal_view_year > 0 && (1..=12).contains(&p.data.cal_view_month) {
            (p.data.cal_view_year, p.data.cal_view_month)
        } else if p.data.month >= 1 && p.data.month <= 12 {
            (p.data.year, p.data.month)
        } else {
            return;
        };
        match hit {
            PanelHit::CalendarToday => {
                self.cal_view = None;
                self.cal_selected = None;
            }
            PanelHit::CalendarPrev => {
                let (y, m) = if vm <= 1 { (vy - 1, 12) } else { (vy, vm - 1) };
                if !(1..=9999).contains(&y) {
                    return;
                }
                self.cal_view = Some((y, m));
                self.cal_selected = None;
            }
            PanelHit::CalendarNext => {
                let (y, m) = if vm >= 12 { (vy + 1, 1) } else { (vy, vm + 1) };
                if !(1..=9999).contains(&y) {
                    return;
                }
                self.cal_view = Some((y, m));
                self.cal_selected = None;
            }
            PanelHit::CalendarDay(d) => {
                self.cal_selected = if self.cal_selected == Some(d) {
                    None
                } else {
                    Some(d)
                };
            }
            _ => return,
        }
        if let Some(p) = self.top_panel.as_mut() {
            p.hover = PanelHit::None;
        }
        self.refresh_top_panel();
    }

    // -- top-bar global control center -------------------------------------

    fn build_control_center_data(&mut self) -> ControlCenterData {
        let en = !self.tr.zh;
        let w = &self.desk_world;
        let battery_present = w.status.battery && w.status.battery_percent >= 0;
        let brightness = quick_actions::brightness_percent()
            .map(|p| p as f32 / 100.0)
            .unwrap_or(0.5);
        let volume = quick_actions::volume_percent()
            .map(|p| p as f32 / 100.0)
            .unwrap_or(0.5);
        let net = self.netinfo.snapshot();
        ControlCenterData {
            english: en,
            battery_present,
            battery_pct: if battery_present {
                w.status.battery_percent.clamp(0, 100)
            } else {
                0
            },
            charging: w.status.charging,
            stage_manager: self.cfg.front_schedule,
            dark_mode: self.theme.theme.is_dark(),
            notifications_on: self.cfg.show_notifications,
            desktop_icons_hidden: quick_actions::desktop_icons_hidden(),
            brightness,
            volume,
            muted: quick_actions::is_muted().unwrap_or(false),
            material: self.cfg.top_bar_material,
            wifi_connected: net.wifi_connected,
            wifi_ssid: net.wifi_ssid,
            bluetooth_present: net.bluetooth_present,
            bluetooth_on: net.bluetooth_on,
        }
    }

    fn hide_cc_components(&mut self) {
        // Treat the desktop widgets, Dock-pinned widgets and the recycle
        // component as one family: all hide together.
        for st in self.desk.iter_mut().chain(self.dock_pins.iter_mut()) {
            if !st.hidden || st.shown {
                win::hide_window(st.win.hwnd);
                st.shown = false;
            }
        }
        win::hide_window(self.card.hwnd);
        self.cc_hidden = true;
    }

    fn show_cc_components(&mut self) {
        for st in self.desk.iter_mut().chain(self.dock_pins.iter_mut()) {
            st.win.set_opacity(1.0);
        }
        self.card.set_opacity(1.0);
        self.desk_apply_settings();
        if self.cfg.widgets_on {
            win::show_no_activate(self.card.hwnd);
        }
        self.cc_hidden = false;
    }

    /// Begins the Control Center's fade-out; `tick_popup_fades` destroys it.
    /// Smoothstep-eased opacity and linear progress for popup fade animations.
    fn advance_popup_fade(fade: &mut f32, closing: bool, dt: f32) -> f32 {
        let step = dt.clamp(0.0, 0.05) / POPUP_FADE_SECS;
        if closing {
            *fade = (*fade - step).max(0.0);
        } else {
            *fade = (*fade + step).min(1.0);
        }
        let t = fade.clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// Advances every popup's fade-in / fade-out and destroys windows once
    /// their exit animation has fully finished.
    fn tick_popup_fades(&mut self, dt: f32) {
        // Present fading windows at ~60 fps rather than every 8 ms tick:
        // re-uploading 1.5 MB layered surfaces at 125 Hz caused visible
        // hitching during the fade. The fade progress itself still advances
        // every tick, and the endpoints always present the exact opacity.
        let now = Instant::now();
        let due = now.duration_since(self.popup_fade_present_at) >= Duration::from_millis(16);
        let mut presented = false;
        // Menu (LayeredSurface window).
        let mut menu_dead = false;
        if let Some(m) = self.menu.as_mut() {
            let op = Self::advance_popup_fade(&mut m.fade, m.closing, dt);
            if due || m.fade >= 1.0 || m.fade <= 0.0 {
                let _ = m
                    .surface
                    .present_scaled(&m.pix, m.pos.0, m.pos.1, false, op);
                presented = true;
            }
            menu_dead = m.closing && m.fade <= 0.0;
        }
        if menu_dead {
            self.destroy_menu();
        }
        // Top-bar detail panel.
        let mut dead = false;
        if let Some(p) = self.top_panel.as_mut() {
            let op = Self::advance_popup_fade(&mut p.fade, p.closing, dt);
            if due || p.fade >= 1.0 || p.fade <= 0.0 {
                p.win.set_opacity(op);
                presented = true;
            }
            dead = p.closing && p.fade <= 0.0;
        }
        if dead {
            self.destroy_top_panel();
        }
        // Control Center: pick up live glass frames, reveal on the first one,
        // then keep the backdrop in sync with the real desktop.
        let mut cc_frame = None;
        if let Some(c) = self.control_center.as_mut() {
            if let Some(live) = &mut c.live {
                while let Some(f) = live.try_recv() {
                    cc_frame = Some(f);
                }
            }
        }
        let had_cc_frame = cc_frame.is_some();
        if let Some(f) = cc_frame {
            if let Some(c) = self.control_center.as_mut() {
                c.glass_base = Some(f.pix);
                c.ink_pol = f.ink;
            }
        }
        let mut cc_show = false;
        if let Some(c) = &self.control_center {
            if !c.shown
                && !c.closing
                && (c.glass_base.is_some()
                    || c.live.is_none()
                    || c.live_started.elapsed() >= Duration::from_millis(400))
            {
                cc_show = true;
            }
        }
        if cc_show {
            if let Some(c) = self.control_center.as_mut() {
                c.shown = true;
                c.win.set_opacity(0.0);
            }
            self.render_control_center_now();
            if let Some(hwnd) = self.control_center.as_ref().map(|c| c.win.hwnd) {
                win::show_no_activate(hwnd);
            }
        } else if had_cc_frame
            && self
                .control_center
                .as_ref()
                .is_some_and(|c| c.shown && !c.closing)
        {
            self.render_control_center_now();
        }
        let mut dead = false;
        if let Some(c) = self.control_center.as_mut() {
            if c.closing || c.shown {
                let op = Self::advance_popup_fade(&mut c.fade, c.closing, dt);
                if due || c.fade >= 1.0 || c.fade <= 0.0 {
                    c.win.set_opacity(op);
                    presented = true;
                }
            }
            dead = c.closing && c.fade <= 0.0;
        }
        if dead {
            self.destroy_control_center();
        }
        // Hidden-tray panel (fade starts once the first live glass frame has
        // shown it).
        let mut dead = false;
        if let Some(t) = self.tray_panel.as_mut() {
            if t.closing || t.shown {
                let op = Self::advance_popup_fade(&mut t.fade, t.closing, dt);
                if due || t.fade >= 1.0 || t.fade <= 0.0 {
                    t.win.set_opacity(op);
                    presented = true;
                }
            }
            dead = t.closing && t.fade <= 0.0;
        }
        if dead {
            self.destroy_tray_panel();
        }
        // Window switcher.
        let mut dead = false;
        if let Some(s) = self.switcher.as_mut() {
            let op = Self::advance_popup_fade(&mut s.fade, s.closing, dt);
            if due || s.fade >= 1.0 || s.fade <= 0.0 {
                s.win.set_opacity(op);
                presented = true;
            }
            dead = s.closing && s.fade <= 0.0;
        }
        if dead {
            self.destroy_switcher();
        }
        // Dock hover preview (skipped while parked hidden between icons: no
        // point re-uploading a hidden layered surface, and it must survive).
        let mut dead = false;
        if let Some(p) = self.dock_hover_preview.as_mut() {
            if !p.parked {
                let op = Self::advance_popup_fade(&mut p.fade, p.closing, dt);
                if due || p.fade >= 1.0 || p.fade <= 0.0 {
                    p.win.set_opacity(op);
                    presented = true;
                }
                dead = p.closing && p.fade <= 0.0;
            }
        }
        if dead {
            self.destroy_dock_preview();
        }
        if presented {
            self.popup_fade_present_at = now;
        }
    }

    fn close_control_center(&mut self) {
        self.control_center_btn_down = false;
        if let Some(c) = self.control_center.as_mut() {
            c.closing = true;
            c.pressed = None;
            c.active_slider = None;
        }
    }

    fn destroy_control_center(&mut self) {
        self.control_center_btn_down = false;
        self.cc_capture_at = None;
        if let Some(c) = self.control_center.take() {
            let hwnd = c.win.hwnd;
            win::hide_window(hwnd);
            drop(c);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        if self.cc_hidden {
            self.show_cc_components();
        }
    }

    fn toggle_control_center(&mut self) {
        if self
            .control_center
            .as_ref()
            .is_some_and(|c| !c.closing)
        {
            self.close_control_center();
        } else {
            self.open_control_center();
        }
    }

    fn open_control_center(&mut self) {
        self.destroy_control_center();
        self.destroy_top_panel();
        self.destroy_tray_panel();
        if !self.cfg.top_bar {
            return;
        }
        let Some(sb) = self.status_bar.as_ref() else {
            return;
        };
        let (sbx, sby, sbw, sbh) = (sb.pos.0, sb.pos.1, sb.size.0 as i32, sb.size.1 as i32);
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        let wa = work_area_near(vx + vw / 2, vy + vh / 2);
        let s = self.scale.max(0.1);
        let max_width = (((wa.right - wa.left) as f32) / s - 24.0).max(260.0);
        let max_height = (((wa.bottom - wa.top) as f32) / s - 70.0).max(260.0);
        let data = self.build_control_center_data();
        let layout = control_center::layout(&data, &mut self.text, max_width, max_height);
        let pw = (layout.visible[2] * s).round().max(200.0) as u32;
        let ph = (layout.visible[3] * s).round().max(160.0) as u32;
        // Right edge aligned with the status bar's right edge (same margin).
        let x = (sbx + sbw - pw as i32)
            .clamp(wa.left + 4, (wa.right - 4 - pw as i32).max(wa.left + 4));
        let y = (sby + sbh + (3.0 * s).round() as i32)
            .min((wa.bottom - ph as i32 - 4).max(wa.top + 4));
        let title = crate::sys::to_wide("Glass Home Control Center");
        let ptr: *mut App = self;
        let Some(hwnd) = win::create_layered_window(
            CONTROL_CLASS,
            PCWSTR(title.as_ptr()),
            WS_EX_TOPMOST,
            pw as i32,
            ph as i32,
            ptr.cast(),
        ) else {
            return;
        };
        let Some(mut win) = Win::attach(hwnd, pw, ph) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        };
        win.pos = (x, y);
        win::resize_window(hwnd, x, y, pw as i32, ph as i32, Some(Z_TOPMOST));
        self.control_center = Some(ControlCenterState {
            win,
            data,
            layout,
            hover: ControlHit::None,
            pressed: None,
            active_slider: None,
            max_width,
            max_height,
            last_sec: Some(Instant::now()),
            fade: 0.0,
            closing: false,
            live: None,
            glass_base: None,
            ink_pol: 0.0,
            shown: false,
            live_key: 0,
            live_started: Instant::now(),
        });
        // Hide the desktop widgets first, then wait one compositor frame so
        // the first live grab is guaranteed clean (no widget ghost in glass).
        self.hide_cc_components();
        self.cc_capture_at = Some(Instant::now() + Duration::from_millis(24));
    }

    /// Completes the deferred Control Center open: starts the live glass
    /// worker; the window is revealed on the first finished glass frame and
    /// fades in from opacity zero.
    fn finish_cc_open(&mut self) {
        self.cc_capture_at = None;
        if self.control_center.is_none() {
            return;
        }
        self.start_cc_live(false);
    }

    /// Hash of everything that changes the rendered glass layer. When it
    /// changes (layout resize, theme switch, glass settings) the worker is
    /// restarted; hover/content changes keep the cached layer.
    fn cc_live_key(
        &self,
        layout: &control_center::ControlLayout,
        pos: (i32, i32),
        size: (u32, u32),
        scale: f32,
        theme: &crate::theme::Theme,
    ) -> u64 {
        let mut k = 0xcbf2_9ce4_8422_2325u64;
        key_mix(&mut k, pos.0 as i64 as u64);
        key_mix(&mut k, pos.1 as i64 as u64);
        key_mix(&mut k, size.0 as u64);
        key_mix(&mut k, size.1 as u64);
        key_mix_f32(&mut k, scale);
        key_mix_f32(&mut k, self.cfg.widget_material);
        key_mix_f32(&mut k, self.cfg.widget_blur);
        key_mix_f32(&mut k, self.cfg.refraction);
        key_mix(&mut k, self.cfg.glass.index() as u64);
        key_mix_f32(&mut k, theme.dark_mix);
        key_mix_rgba(&mut k, theme.accent.from);
        key_mix_rgba(&mut k, theme.accent.to);
        key_mix_rgba(&mut k, theme.pal.tint);
        key_mix_rgba(&mut k, theme.pal.hi);
        key_mix_rgba(&mut k, theme.pal.shadow);
        key_mix_f32(&mut k, theme.pal.tint_gain);
        for (r, radius) in control_center::glass_shapes(layout) {
            for v in r {
                key_mix_f32(&mut k, v);
            }
            key_mix_f32(&mut k, radius);
        }
        k
    }

    /// (Re)starts the Control Center live backdrop worker for its current
    /// geometry and theme. `reset_show` clears the presented glass base so the
    /// window waits for the fresh frame before revealing.
    fn start_cc_live(&mut self, reset_show: bool) {
        let scale = self.scale.max(0.1);
        let Some((pos, size, layout)) = self
            .control_center
            .as_ref()
            .map(|c| (c.win.pos, c.win.size, c.layout))
        else {
            return;
        };
        let shapes: Vec<(crate::render::glass_fx::Shape, bool)> =
            control_center::glass_shapes(&layout)
                .into_iter()
                .enumerate()
                .map(|(i, (r, radius))| {
                    (
                        crate::render::glass_fx::Shape {
                            x: r[0] * scale,
                            y: r[1] * scale,
                            w: r[2] * scale,
                            h: r[3] * scale,
                            r: radius * scale,
                        },
                        i > 0,
                    )
                })
                .collect();
        let cfg = LiveGlassConfig {
            pos,
            size,
            shapes,
            scale,
            theme: self.theme.theme.clone(),
            style: self.cfg.glass,
            material: self.cfg.widget_material,
            refraction: self.cfg.refraction,
            surface_alpha: GLASS_ALPHA,
            frost_boost: 0.04,
            time: self.time,
            blur: self.cfg.widget_blur,
            target: TARGET_CC_UI,
        };
        let key = self.cc_live_key(&layout, pos, size, scale, &self.theme.theme);
        let snap = self.control_center.as_ref().and_then(|c| {
            c.win
                .snap
                .clone()
                .filter(|s| s.len() == size.0 as usize * size.1 as usize)
        });
        let live = LiveGlass::start(cfg);
        if let (Some(live), Some(snap)) = (live.as_ref(), snap) {
            live.set_snapshot(snap);
        }
        if let Some(c) = self.control_center.as_mut() {
            c.live = live;
            c.live_key = key;
            c.live_started = Instant::now();
            if reset_show {
                c.glass_base = None;
                c.shown = false;
            } else {
                c.glass_base = c
                    .glass_base
                    .take()
                    .filter(|p| p.width() == size.0 && p.height() == size.1);
            }
        }
    }

    fn render_control_center_now(&mut self) {
        let theme = self.theme.theme.clone();
        let scale = self.scale;
        // Restart the backdrop worker if geometry/theme changed since it was
        // started (e.g. Dark Mode toggled from inside the Control Center or
        // the panel resized after its data changed).
        let need_restart = self.control_center.as_ref().is_some_and(|c| {
            c.live_key != self.cc_live_key(&c.layout, c.win.pos, c.win.size, scale, &theme)
        });
        if need_restart {
            self.start_cc_live(false);
        }
        let Some((shapes, hover, active, ink_pol)) = self.control_center.as_ref().map(|c| {
            (
                control_center::glass_shapes(&c.layout),
                c.hover,
                c.active_slider,
                c.ink_pol,
            )
        }) else {
            return;
        };
        let mut content_theme = theme.clone();
        // Control Center tiles follow the wallpaper like the desktop widgets
        // do: dark wallpapers get light ink even in the light theme (the
        // clear/mist glass lets the backdrop dominate), so do not clamp the
        // polarity to dark ink here.
        let ink = crate::widgets::Pal::for_ink(ink_pol);
        content_theme.pal.ink = ink.text;
        content_theme.pal.ink2 = ink.sub;
        content_theme.pal.ink3 = ink.faint;
        let Some(c) = self.control_center.as_mut() else {
            return;
        };
        let (pos, size) = (c.win.pos, c.win.size);
        let base_ok = c
            .glass_base
            .as_ref()
            .is_some_and(|b| b.width() == size.0 && b.height() == size.1);
        if base_ok {
            if let Some(base) = c.glass_base.as_ref() {
                c.win.pix.data_mut().copy_from_slice(base.data());
            }
        } else {
            // Fallback while the first live frame is pending (or if the
            // worker could not capture): flat glass tiles without backdrop.
            c.win.pix.data_mut().fill(0);
            for (r, radius) in &shapes {
                let spec = crate::render::glass_fx::GlassSpec {
                    win_x: pos.0,
                    win_y: pos.1,
                    shape: crate::render::glass_fx::Shape {
                        x: r[0] * scale,
                        y: r[1] * scale,
                        w: r[2] * scale,
                        h: r[3] * scale,
                        r: radius * scale,
                    },
                    plane: None,
                    blurred: None,
                    blur_w: 0,
                    blur_h: 0,
                    blur_k: 1.0,
                    scale,
                    dark: theme.dark_mix,
                    pal: &theme.pal,
                    accent_from: theme.accent.from,
                    accent_to: theme.accent.to,
                    style: self.cfg.glass,
                    material: self.cfg.widget_material,
                    refraction: self.cfg.refraction,
                    time: self.time,
                    surface_alpha: 1.0,
                    frost_boost: 0.04,
                    glow: theme.accent.solid.with_a(0.0),
                    shadow: 0.0,
                    hover: 0.0,
                    composite: false,
                    sharp_backdrop: true,
                };
                crate::render::glass_fx::paint_glass(&mut c.win.pix, &spec);
            }
        }
        control_center::paint_control_center_over_glass(
            &mut c.win.pix,
            &c.data,
            &content_theme,
            &mut self.text,
            scale,
            hover,
            active,
        );
        let snap = c.win.present();
        if let (Some(snap), Some(live)) = (snap, c.live.as_ref()) {
            live.set_snapshot(snap);
        }
    }

    fn refresh_control_center(&mut self) {
        let Some((max_width, max_height)) = self
            .control_center
            .as_ref()
            .filter(|c| !c.closing)
            .map(|c| (c.max_width, c.max_height))
        else {
            return;
        };
        let data = self.build_control_center_data();
        let layout = control_center::layout(&data, &mut self.text, max_width, max_height);
        let s = self.scale.max(0.1);
        let pw = (layout.visible[2] * s).round().max(200.0) as u32;
        let ph = (layout.visible[3] * s).round().max(160.0) as u32;
        let mut resized = None;
        if let Some(c) = self.control_center.as_mut() {
            if (pw, ph) != c.win.size && c.win.resize(pw, ph) {
                resized = Some((c.win.hwnd, c.win.pos.0, c.win.pos.1));
            }
            c.data = data;
            c.layout = layout;
            c.last_sec = Some(Instant::now());
        }
        if let Some((hwnd, x, y)) = resized {
            win::resize_window(hwnd, x, y, pw as i32, ph as i32, Some(Z_TOPMOST));
        }
        self.render_control_center_now();
    }

    fn apply_control_slider(&mut self, hit: ControlHit, value: f32) {
        let v = value.clamp(0.0, 1.0);
        let pct = (v * 100.0).round() as u8;
        match hit {
            ControlHit::Brightness => {
                quick_actions::set_brightness_percent(pct);
            }
            ControlHit::Volume => {
                let changed = quick_actions::set_volume_percent(pct);
                if changed && v > 0.0 {
                    let _ = quick_actions::set_muted(false);
                }
            }
            _ => {}
        }
        if let Some(c) = self.control_center.as_mut() {
            match hit {
                ControlHit::Brightness => c.data.brightness = v,
                ControlHit::Volume => {
                    c.data.volume = v;
                    if v > 0.0 {
                        c.data.muted = false;
                    }
                }
                _ => {}
            }
        }
        self.render_control_center_now();
    }

    fn on_control_center_hit(&mut self, hit: ControlHit) {
        match hit {
            // Connectivity tiles are direct shortcuts to the native Windows
            // Settings pages: no radio probing, scanning or toggling here.
            ControlHit::Wifi => {
                self.close_control_center();
                quick_actions::open_wifi_settings();
                return;
            }
            ControlHit::Bluetooth => {
                self.close_control_center();
                quick_actions::open_bluetooth_settings();
                return;
            }
            ControlHit::Battery => {
                self.close_control_center();
                self.open_top_panel(PanelKind::Battery);
                return;
            }
            ControlHit::Cast => {
                self.close_control_center();
                quick_actions::open_cast();
                return;
            }
            ControlHit::StageManager => {
                self.cfg.front_schedule = !self.cfg.front_schedule;
                self.mark_dirty();
                self.rebuild_dock_windows();
                self.layout_dock_group();
            }
            ControlHit::DarkMode => {
                let next = if self.theme.theme.is_dark() {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                };
                self.set_theme(next);
                self.status_dirty = true;
            }
            ControlHit::Notifications => {
                self.cfg.show_notifications = !self.cfg.show_notifications;
                self.mark_dirty();
                self.refresh_dock_activity();
            }
            ControlHit::Settings => {
                self.close_control_center();
                self.show_console();
                return;
            }
            ControlHit::Snipping => {
                self.close_control_center();
                quick_actions::open_snipping();
                return;
            }
            ControlHit::DesktopIcons => {
                let hidden = quick_actions::desktop_icons_hidden();
                let _ = quick_actions::set_desktop_icons_hidden(!hidden);
            }
            ControlHit::VolumeMore => {
                self.close_control_center();
                quick_actions::open_sound_mixer();
                return;
            }
            ControlHit::Brightness
            | ControlHit::Volume
            | ControlHit::None => {}
        }
        if let Some(c) = self.control_center.as_mut() {
            c.last_sec = None;
        }
        self.refresh_control_center();
    }

    fn on_control_center_mouse(&mut self, msg: u32, lp: LPARAM) {
        if self.control_center.as_ref().is_none_or(|c| c.closing) {
            return;
        }
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let s = self.scale.max(0.1);
        let lx = x as f32 / s;
        let ly = y as f32 / s;
        let hit = match self.control_center.as_ref() {
            Some(c) => control_center::hit_test(
                &c.data,
                &mut self.text,
                c.max_width,
                c.max_height,
                lx,
                ly,
            ),
            None => return,
        };
        let close_clicked = self.control_center.as_ref().is_some_and(|c| {
            let r = c.layout.close;
            r[2] > 0.0
                && r[3] > 0.0
                && lx >= r[0]
                && lx < r[0] + r[2]
                && ly >= r[1]
                && ly < r[1] + r[3]
        });
        let on_track = self.control_center.as_ref().is_some_and(|c| {
            let r = match hit {
                ControlHit::Brightness => c.layout.brightness_track,
                ControlHit::Volume => c.layout.volume_track,
                _ => return false,
            };
            r[2] > 0.0 && lx >= r[0] && lx <= r[0] + r[2] && ly >= r[1] - 8.0 && ly <= r[1] + r[3] + 8.0
        });
        if msg == WM_LBUTTONUP && close_clicked {
            self.close_control_center();
            return;
        }
        match msg {
            WM_MOUSEMOVE => {
                if let Some(active) = self
                    .control_center
                    .as_ref()
                    .and_then(|c| c.active_slider)
                {
                    let value = self
                        .control_center
                        .as_ref()
                        .and_then(|c| control_center::slider_value(&c.layout, active, lx));
                    if let Some(v) = value {
                        self.apply_control_slider(active, v);
                    }
                } else {
                    let changed = self
                        .control_center
                        .as_ref()
                        .is_some_and(|c| c.hover != hit);
                    if changed {
                        if let Some(c) = self.control_center.as_mut() {
                            c.hover = hit;
                        }
                        self.render_control_center_now();
                    }
                }
            }
            WM_LBUTTONDOWN => {
                if close_clicked {
                    if let Some(c) = self.control_center.as_mut() {
                        c.pressed = None;
                    }
                    return;
                }
                if on_track && matches!(hit, ControlHit::Brightness | ControlHit::Volume) {
                    let value = self
                        .control_center
                        .as_ref()
                        .and_then(|c| control_center::slider_value(&c.layout, hit, lx));
                    if let Some(v) = value {
                        self.apply_control_slider(hit, v);
                    }
                    let hwnd = self.control_center.as_ref().map(|c| c.win.hwnd);
                    if let Some(c) = self.control_center.as_mut() {
                        c.active_slider = Some(hit);
                        c.pressed = Some(hit);
                        c.hover = hit;
                    }
                    if let Some(h) = hwnd {
                        unsafe {
                            SetCapture(h);
                        }
                    }
                } else if let Some(c) = self.control_center.as_mut() {
                    c.pressed = Some(hit);
                    c.hover = hit;
                }
                self.render_control_center_now();
            }
            WM_LBUTTONUP => {
                let (pressed, active) = match self.control_center.as_mut() {
                    Some(c) => (c.pressed.take(), c.active_slider.take()),
                    None => return,
                };
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(active) = active {
                    let value = self
                        .control_center
                        .as_ref()
                        .and_then(|c| control_center::slider_value(&c.layout, active, lx));
                    if let Some(v) = value {
                        self.apply_control_slider(active, v);
                    }
                    if let Some(c) = self.control_center.as_mut() {
                        c.last_sec = None;
                    }
                    self.refresh_control_center();
                } else if pressed == Some(hit) && hit != ControlHit::None {
                    self.on_control_center_hit(hit);
                }
            }
            WM_CAPTURECHANGED => {
                if let Some(c) = self.control_center.as_mut() {
                    c.pressed = None;
                    c.active_slider = None;
                    c.hover = ControlHit::None;
                }
                self.render_control_center_now();
            }
            _ => {}
        }
    }

    // -- global-hotkey window switcher (Alt+`; native Alt+Tab untouched) ----

    fn switcher_icon(&mut self, exe: &str) -> Option<Arc<Pixmap>> {
        let key = exe.trim().to_lowercase();
        if key.is_empty() {
            return None;
        }
        if let Some(v) = self.switcher_icons.get(&key) {
            return v.clone();
        }
        let icon = appicon::load_icon_sized(&key, 64).map(Arc::new);
        self.switcher_icons.insert(key, icon.clone());
        icon
    }

    fn switcher_app_name(&self, w: &WindowInfo) -> String {
        let en = !self.tr.zh;
        if w.exe_name.eq_ignore_ascii_case("explorer.exe") {
            if en { "File Explorer".to_string() } else { "文件资源管理器".to_string() }
        } else if w.exe_name.eq_ignore_ascii_case("systemsettings.exe") {
            if en { "Settings".to_string() } else { "设置".to_string() }
        } else {
            let stem = w.exe_name.trim_end_matches(".exe");
            dock::name_for_path(&w.exe).unwrap_or_else(|| stem.to_string())
        }
    }

    fn open_switcher(&mut self) {
        self.destroy_switcher();
        let snap = window_list::snapshot_current();
        if snap.windows.is_empty() {
            return;
        }
        let en = !self.tr.zh;
        let prev_fg = snap.foreground;
        let start = prev_fg
            .and_then(|fg| snap.windows.iter().position(|w| w.hwnd == fg))
            .map(|i| (i + 1) % snap.windows.len())
            .unwrap_or(0);
        let mut hwnds = Vec::with_capacity(snap.windows.len());
        let mut items = Vec::with_capacity(snap.windows.len());
        for w in &snap.windows {
            hwnds.push(w.hwnd);
            let app_name = self.switcher_app_name(w);
            let title = if w.title.trim().is_empty() {
                app_name.clone()
            } else {
                w.title.clone()
            };
            let icon = self.switcher_icon(&w.exe);
            items.push(SwitcherItem {
                title,
                app_name,
                icon,
                foreground: Some(w.hwnd) == prev_fg,
                minimized: w.minimized,
            });
        }
        let data = SwitcherData {
            items,
            selected: start.min(snap.windows.len().saturating_sub(1)),
            english: en,
        };
        let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
        let wa = work_area_near(vx + vw / 2, vy + vh / 2);
        let s = self.scale.max(0.1);
        let max_w = (((wa.right - wa.left) as f32) / s - 32.0).max(260.0);
        let max_h = (((wa.bottom - wa.top) as f32) / s - 80.0).max(180.0);
        let layout = window_switcher::layout(&data, &mut self.text, max_w, max_h);
        let pw = (layout.visible[2] * s).round().max(160.0) as u32;
        let ph = (layout.visible[3] * s).round().max(100.0) as u32;
        let x = wa.left + ((wa.right - wa.left) - pw as i32) / 2;
        let y = wa.top + ((wa.bottom - wa.top) - ph as i32) / 2;
        let title = crate::sys::to_wide("Glass Home Window Switcher");
        let ptr: *mut App = self;
        let Some(hwnd) = win::create_layered_window(
            SWITCHER_CLASS,
            PCWSTR(title.as_ptr()),
            WS_EX_TOPMOST,
            pw as i32,
            ph as i32,
            ptr.cast(),
        ) else {
            return;
        };
        let Some(mut win) = Win::attach(hwnd, pw, ph) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return;
        };
        win.pos = (x, y);
        win::resize_window(hwnd, x, y, pw as i32, ph as i32, Some(Z_TOPMOST));
        self.switcher = Some(SwitcherState {
            win,
            data,
            layout,
            hwnds,
            prev_fg,
            fade: 0.0,
            closing: false,
        });
        self.render_switcher_now();
        if let Some(s) = self.switcher.as_mut() {
            s.win.set_opacity(0.0);
        }
        win::show_no_activate(hwnd);
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(hwnd);
        }
    }

    fn render_switcher_now(&mut self) {
        let theme = self.theme.theme.clone();
        let scale = self.scale;
        let Some(s) = self.switcher.as_mut() else {
            return;
        };
        window_switcher::paint_window_switcher(
            &mut s.win.pix,
            &s.data,
            &theme,
            &mut self.text,
            scale,
        );
        let _ = s.win.present();
    }

    fn switcher_cycle(&mut self, delta: isize) {
        let Some(s) = self.switcher.as_mut() else {
            return;
        };
        if s.closing {
            return;
        }
        let n = s.hwnds.len();
        if n == 0 {
            return;
        }
        let cur = s.data.selected.min(n - 1) as isize;
        s.data.selected = ((cur + delta).rem_euclid(n as isize)) as usize;
        self.render_switcher_now();
    }

    fn activate_switcher_selected(&mut self) {
        let Some(s) = self.switcher.as_ref() else {
            return;
        };
        let n = s.hwnds.len();
        if n == 0 {
            self.close_switcher(true);
            return;
        }
        let hwnd = s.hwnds[s.data.selected.min(n - 1)];
        self.close_switcher(false);
        if window_list::activate_window(hwnd) {
            self.refresh_windows_now();
        }
    }

    /// Begins the switcher's fade-out (restoring focus right away when asked).
    fn close_switcher(&mut self, restore_focus: bool) {
        let Some(s) = self.switcher.as_mut() else {
            return;
        };
        let prev_fg = s.prev_fg;
        s.closing = true;
        if restore_focus {
            if let Some(fg) = prev_fg {
                if window_list::activate_window(fg) {
                    self.refresh_windows_now();
                }
            }
        }
    }

    fn destroy_switcher(&mut self) {
        let Some(s) = self.switcher.take() else {
            return;
        };
        let hwnd = s.win.hwnd;
        win::hide_window(hwnd);
        drop(s);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    fn on_switcher_hotkey(&mut self) {
        if !self.cfg.front_schedule {
            return;
        }
        if self.switcher.as_ref().is_some_and(|s| !s.closing) {
            self.switcher_cycle(1);
        } else {
            self.open_switcher();
        }
    }

    fn on_switcher_mouse(&mut self, msg: u32, lp: LPARAM) {
        if self.switcher.as_ref().is_none_or(|s| s.closing) {
            return;
        }
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let s = self.scale.max(0.1);
        let lx = x as f32 / s;
        let ly = y as f32 / s;
        match msg {
            WM_MOUSEMOVE => {
                let hit = self
                    .switcher
                    .as_ref()
                    .and_then(|st| window_switcher::hit_item(&st.layout, lx, ly));
                if let Some(i) = hit {
                    let changed = self
                        .switcher
                        .as_ref()
                        .is_some_and(|st| st.data.selected != i);
                    if changed {
                        if let Some(st) = self.switcher.as_mut() {
                            st.data.selected = i;
                        }
                        self.render_switcher_now();
                    }
                }
            }
            WM_LBUTTONUP => {
                let hit = self
                    .switcher
                    .as_ref()
                    .and_then(|st| window_switcher::hit_item(&st.layout, lx, ly));
                if let Some(i) = hit {
                    if let Some(st) = self.switcher.as_mut() {
                        st.data.selected = i;
                    }
                    self.activate_switcher_selected();
                }
            }
            _ => {}
        }
    }

    fn toggle_top_bar(&mut self, on: bool) {
        if self.cfg.top_bar == on {
            return;
        }
        self.cfg.top_bar = on;
        self.mark_dirty();
        if on {
            self.status_slide = 0.0;
            self.sync_status_bar();
        } else {
            self.teardown_status_bar();
        }
        self.layout_desk();
        self.update_targets();
        self.apply_dock_z();
        self.force_render = true;
        self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
    }

    /// Overlay mode keeps the bar topmost over fullscreen apps.
    fn status_fullscreen_overlay(&self) -> bool {
        self.cfg.top_bar
            && self.fullscreen_fg
            && matches!(
                self.cfg.top_bar_fullscreen_mode,
                TopBarFullscreenMode::Overlay | TopBarFullscreenMode::Docked
            )
    }

    /// Reserve mode reserves a top work-area strip whenever the bar is shown;
    /// Docked additionally keeps the bar above fullscreen apps.
    fn status_reserve_active(&self) -> bool {
        self.cfg.top_bar
            && matches!(
                self.cfg.top_bar_fullscreen_mode,
                TopBarFullscreenMode::Reserve | TopBarFullscreenMode::Docked
            )
    }

    /// Fullscreen apps that still cover the whole monitor (borderless
    /// fullscreen cannot be constrained by the work area) make the bar slide
    /// away above the top edge; the pointer at the top reveals it again.
    fn status_fs_edge_hide(&self) -> bool {
        self.cfg.top_bar
            && self.fullscreen_fg
            && matches!(
                self.cfg.top_bar_fullscreen_mode,
                TopBarFullscreenMode::AutoHide | TopBarFullscreenMode::Reserve
            )
    }

    fn status_auto_hide_active(&self) -> bool {
        self.cfg.top_bar
            && (self.cfg.top_bar_mode == TopBarMode::AutoHide || self.status_fs_edge_hide())
    }

    fn status_bar_topmost_wanted(&self) -> bool {
        self.cfg.top_bar_mode != TopBarMode::Desktop
            || self.cfg.dock_topmost
            || self.status_fullscreen_overlay()
            || self.status_fs_edge_hide()
            || self.status_reserve_active()
    }

    fn sync_status_reservation(&mut self) {
        if !self.status_reserve_active() {
            if self.appbar.is_registered() {
                self.appbar.remove();
                self.appbar_rect = None;
            }
            return;
        }
        let Some((hwnd, cx, cy)) = self
            .status_bar
            .as_ref()
            .map(|sb| (sb.hwnd, sb.pos.0 + sb.size.0 as i32 / 2, sb.pos.1))
        else {
            self.appbar.remove();
            self.appbar_rect = None;
            return;
        };
        let Some((ml, mt, mr, _)) = crate::sys::fullscreen::monitor_rect_at(cx, cy) else {
            return;
        };
        let s = self.scale.max(0.1);
        let inset = ((4.0 + status_bar::TOPBAR_H + 3.0) * s).round() as i32;
        let rect = RECT {
            left: ml,
            top: mt,
            right: mr,
            bottom: mt + inset,
        };
        let key = (ml, mt, mr, rect.bottom);
        if (self.appbar_rect != Some(key) || !self.appbar.is_registered())
            && self.appbar.apply(hwnd, rect)
        {
            self.appbar_rect = Some(key);
        }
    }

    fn tick_fullscreen(&mut self, now: Instant) {
        if now.duration_since(self.fullscreen_poll_at) < Duration::from_millis(200) {
            return;
        }
        self.fullscreen_poll_at = now;
        let fs = crate::sys::fullscreen::foreground_fullscreen();
        if fs != self.fullscreen_fg {
            let was_fs = self.fullscreen_fg;
            self.fullscreen_fg = fs;
            self.status_dirty = true;
            self.force_render = true;
            if let Some(d) = &mut self.dock {
                d.ui_need = true;
            }
            // Entering fullscreen promotes the Dock (and its attached bubbles)
            // to the topmost band; leaving returns it to the configured layer.
            self.apply_dock_z();
            self.dock_fs_raise_at = now - Duration::from_secs(1);
            self.desk_restack_at = Some(now + DESK_RESTACK_DELAY);
            if was_fs && !fs && self.dock.is_some() {
                // The desktop just came back under the Dock. Grabbing a fresh
                // backdrop synchronously prevents the Dock from painting its
                // glass with the fullscreen app's colours for a moment (which
                // looked like the Dock changing colour after leaving fullscreen).
                if self.gpu_full() {
                    if let Some((pos, size)) = self.dock.as_ref().map(|d| (d.win.pos, d.win.size)) {
                        let margin = (CAP_MARGIN * self.scale).ceil() as i32;
                        let occluders = self.capture_occluders(TARGET_DOCK);
                        let res = self
                            .gpu
                            .as_mut()
                            .map(|g| g.pump_sync(TARGET_DOCK, pos, size, margin, &occluders));
                        if let Some(Err(e)) = res {
                            self.gpu_fail(e);
                        }
                    }
                    self.gpu_force_pump = true;
                } else {
                    self.worker.request_now();
                }
                if let Some(d) = &mut self.dock {
                    d.plane_gen = 0;
                    d.glass_key = 0;
                    d.ui_need = true;
                }
                self.force_render = true;
            }
        }
        if self.dock_fs_hide_active()
            && self.dock_fs_pins_revealed()
            && now.duration_since(self.dock_fs_raise_at) >= Duration::from_millis(350)
        {
            // Fullscreen apps may re-raise themselves; keep the revealed Dock
            // above them while the pointer is holding it open. Only reinsert
            // windows that actually lost the topmost band, so a steady reveal
            // never flickers.
            let is_topmost = |h: HWND| -> bool {
                unsafe {
                    (GetWindowLongPtrW(h, GWL_EXSTYLE)
                        & WS_EX_TOPMOST.0 as isize)
                        != 0
                }
            };
            self.dock_fs_raise_at = now;
            let raise = |h: HWND| {
                if !is_topmost(h) {
                    unsafe {
                        let _ = SetWindowPos(
                            h,
                            Z_TOPMOST,
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                        );
                    }
                }
            };
            if let Some(d) = &self.dock {
                raise(d.win.hwnd);
            }
            for st in &self.dock_pins {
                if st.shown {
                    raise(st.win.hwnd);
                }
            }
            if self.card_snapped() {
                raise(self.hwnd);
            }
        }
    }

    fn apply_win_taskbar(&mut self) {
        let want = self.cfg.dock && self.cfg.hide_win_taskbar;
        self.taskbar_poll_at = Instant::now();
        if want {
            // Safety first: only hide the native taskbar if the detached
            // crash-watchdog is running to restore it if we die unexpectedly.
            if crate::sys::taskbar::ensure_watchdog()
                && crate::sys::taskbar::set_hidden(true)
            {
                self.taskbar_hidden = true;
            } else {
                crate::sys::taskbar::set_hidden(false);
                self.taskbar_hidden = false;
            }
        } else if self.taskbar_hidden {
            crate::sys::taskbar::set_hidden(false);
            self.taskbar_hidden = false;
        }
    }

    fn toggle_hide_win_taskbar(&mut self) {
        self.cfg.hide_win_taskbar = !self.cfg.hide_win_taskbar;
        self.mark_dirty();
        self.apply_win_taskbar();
    }

    fn tick_win_taskbar(&mut self, now: Instant) {
        let want = self.cfg.dock && self.cfg.hide_win_taskbar;
        if want {
            let every = if self.taskbar_hidden { 1500 } else { 400 };
            if now.duration_since(self.taskbar_poll_at) >= Duration::from_millis(every) {
                self.taskbar_poll_at = now;
                if self.taskbar_hidden {
                    if crate::sys::taskbar::any_visible() {
                        crate::sys::taskbar::set_hidden(true);
                    }
                } else if crate::sys::taskbar::ensure_watchdog()
                    && crate::sys::taskbar::set_hidden(true)
                {
                    self.taskbar_hidden = true;
                }
            }
        } else if self.taskbar_hidden {
            crate::sys::taskbar::set_hidden(false);
            self.taskbar_hidden = false;
        }
    }

    fn set_top_bar_mode(&mut self, mode: TopBarMode) {
        let changed = self.cfg.top_bar_mode != mode || !self.cfg.top_bar;
        if !changed {
            return;
        }
        self.cfg.top_bar_mode = mode;
        self.cfg.top_bar = true;
        self.status_slide = 0.0;
        self.mark_dirty();
        self.sync_status_bar();
        self.apply_dock_z();
        self.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        self.force_render = true;
        if let Some(g) = self.gpu.as_ref() {
            g.request();
        }
    }

    // -- Dock hover preview ------------------------------------------------

    /// Begins the preview's fade-out; `tick_popup_fades` destroys it.
    fn close_dock_preview(&mut self) {
        self.preview_capture.active.store(false, Ordering::Relaxed);
        self.preview_dirty = false;
        self.preview_hover = None;
        self.preview_away_at = None;
        if let Some(p) = self.dock_hover_preview.as_mut() {
            p.closing = true;
        }
        self.invalidate_dock_ui();
    }

    fn destroy_dock_preview(&mut self) {
        self.preview_capture.active.store(false, Ordering::Relaxed);
        self.preview_dirty = false;
        self.preview_hover = None;
        self.preview_away_at = None;
        if let Some(p) = self.dock_hover_preview.take() {
            let hwnd = p.win.hwnd;
            unsafe {
                win::hide_window(hwnd);
                drop(p);
                let _ = DestroyWindow(hwnd);
            }
        }
        self.invalidate_dock_ui();
    }

    /// Hides the preview window without destroying it so the next hovered app
    /// can reuse the same layered window instantly (no recreate / fade flash).
    fn park_dock_preview(&mut self) {
        self.preview_capture.active.store(false, Ordering::Relaxed);
        self.preview_dirty = false;
        self.preview_hover = None;
        self.preview_away_at = None;
        if let Some(p) = self.dock_hover_preview.as_mut() {
            if !p.parked {
                win::hide_window(p.win.hwnd);
            }
            p.parked = true;
            p.closing = false;
        }
        self.invalidate_dock_ui();
    }

    fn build_preview_data(&mut self, item_idx: usize) -> dock_preview::DockPreviewData {
        let en = !self.tr.zh;
        let item = self.dock_display_items.get(item_idx).cloned();
        let app_name = item
            .as_ref()
            .map(|it| dock::item_name(&self.tr, it))
            .unwrap_or_default();
        let app_icon = item
            .as_ref()
            .and_then(|it| self.dock_icons.get(&it.target))
            .and_then(|ic| ic.best_for(64.0).cloned())
            .map(Arc::new);
        let wins = self
            .dock_windows
            .get(item_idx)
            .cloned()
            .unwrap_or_default();
        let cache = self
            .preview_capture
            .cache
            .lock()
            .map(|c| {
                c.iter()
                    .map(|(&h, (_, p))| (h, Arc::new(p.clone())))
                    .collect::<HashMap<isize, Arc<Pixmap>>>()
            })
            .unwrap_or_default();
        let windows = wins
            .into_iter()
            .take(4)
            .map(|w| {
                let title = if w.title.trim().is_empty() {
                    w.exe_name.clone()
                } else {
                    w.title.clone()
                };
                let mut subtitle = w.exe_name.clone();
                if w.minimized {
                    subtitle.push_str(if en { " · Minimized" } else { " · 已最小化" });
                }
                let thumbnail = cache.get(&w.hwnd).cloned();
                dock_preview::PreviewWindowItem {
                    title,
                    subtitle,
                    thumbnail,
                    minimized: w.minimized,
                }
            })
            .collect();
        dock_preview::DockPreviewData {
            app_name,
            app_icon,
            windows,
            english: en,
        }
    }

    fn open_dock_preview(&mut self, item_idx: usize, _now: Instant, reuse: bool) {
        let wins = self
            .dock_windows
            .get(item_idx)
            .cloned()
            .unwrap_or_default();
        if wins.is_empty() {
            if reuse {
                self.close_dock_preview();
            }
            return;
        }
        if reuse
            && self
                .dock_hover_preview
                .as_ref()
                .is_some_and(|p| p.parked || !p.closing)
        {
            // Refresh the card in place (window list / thumbnail update or a
            // parked card reappearing for the next icon): destroying and
            // recreating the layered window here made the preview flash back
            // to opacity 0 every time the list changed or hover moved.
            let was_parked = self
                .dock_hover_preview
                .as_ref()
                .is_some_and(|p| p.parked);
            let data = self.build_preview_data(item_idx);
            let (lw, lh, _) = dock_preview::layout(&data);
            let scale = self.scale.max(0.1);
            let pw = (lw * scale).round().max(32.0) as u32;
            let ph = (lh * scale).round().max(32.0) as u32;
            let hwnds: Vec<isize> = wins.iter().take(4).map(|w| w.hwnd).collect();
            if let Ok(mut w) = self.preview_capture.windows.lock() {
                *w = hwnds;
            }
            self.preview_capture.token.fetch_add(1, Ordering::Relaxed);
            self.preview_capture.active.store(true, Ordering::Relaxed);
            let (px, py) = self.dock_preview_position(item_idx, pw, ph, scale);
            if let Some(p) = self.dock_hover_preview.as_mut() {
                if p.win.size != (pw, ph) {
                    let _ = p.win.resize(pw, ph);
                }
                let hwnd = p.win.hwnd;
                p.win.pos = (px, py);
                win::resize_window(hwnd, px, py, pw as i32, ph as i32, Some(Z_TOPMOST));
                p.item = item_idx;
                p.rows.clear();
                p.seen_version = 0;
                p.hover = None;
                p.closing = false;
                p.parked = false;
                p.win.surface.opacity = 1.0;
                p.fade = 1.0;
            }
            self.render_dock_preview_now();
            if was_parked {
                if let Some(p) = self.dock_hover_preview.as_ref() {
                    win::show_no_activate(p.win.hwnd);
                }
            }
            self.invalidate_dock_ui();
            return;
        }
        self.destroy_dock_preview();
        let hwnds: Vec<isize> = wins.iter().take(4).map(|w| w.hwnd).collect();
        if let Ok(mut w) = self.preview_capture.windows.lock() {
            *w = hwnds;
        }
        self.preview_capture.token.fetch_add(1, Ordering::Relaxed);
        self.preview_capture.active.store(true, Ordering::Relaxed);
        let data = self.build_preview_data(item_idx);
        let (lw, lh, _) = dock_preview::layout(&data);
        let scale = self.scale.max(0.1);
        let pw = (lw * scale).round().max(32.0) as u32;
        let ph = (lh * scale).round().max(32.0) as u32;
        let title = crate::sys::to_wide("Glass Home Dock Preview");
        // Taskbar-style hover previews float above the app window they
        // describe, even when the Dock itself sits on the desktop layer.
        let ptr: *mut App = self;
        let Some(hwnd) = win::create_layered_window(
            PREVIEW_CLASS,
            PCWSTR(title.as_ptr()),
            WS_EX_TOPMOST,
            pw as i32,
            ph as i32,
            ptr.cast(),
        ) else {
            self.preview_capture.active.store(false, Ordering::Relaxed);
            return;
        };
        let Some(mut win) = Win::attach(hwnd, pw, ph) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            self.preview_capture.active.store(false, Ordering::Relaxed);
            return;
        };
        let (px, py) = self.dock_preview_position(item_idx, pw, ph, scale);
        win.pos = (px, py);
        win::resize_window(hwnd, px, py, pw as i32, ph as i32, Some(Z_TOPMOST));
        self.dock_hover_preview = Some(DockPreviewState {
            win,
            item: item_idx,
            rows: Vec::new(),
            seen_version: 0,
            hover: None,
            last_render: Instant::now() - Duration::from_secs(1),
            fade: 0.0,
            closing: false,
            parked: false,
        });
        self.render_dock_preview_now();
        if let Some(p) = self.dock_hover_preview.as_mut() {
            p.win.set_opacity(0.0);
        }
        win::show_no_activate(hwnd);
        self.invalidate_dock_ui();
    }

    /// Top-left of the hover card for `item_idx`, floating above the icon
    /// with a visible gap over the capsule (clamped into the work area).
    fn dock_preview_position(
        &self,
        item_idx: usize,
        pw: u32,
        ph: u32,
        scale: f32,
    ) -> (i32, i32) {
        if let Some((bx, by, _, _)) = self.dock_body_rect() {
            let n = self.dock_len();
            let pinned_n = self.dock_pinned_len().min(n);
            let icon_cx = bx
                + dock::item_cx_pinned(item_idx, n, pinned_n, self.dock_fit_icon) * scale;
            let (vx, vy, vw, vh) = crate::glass::capture::virtual_screen();
            let wa = work_area_near(vx + vw / 2, vy + vh / 2);
            let x = (icon_cx - pw as f32 * 0.5)
                .round()
                .min((wa.right - 4 - pw as i32) as f32)
                .max((wa.left + 4) as f32) as i32;
            let gap = (14.0 * scale).round() as i32;
            let y = (by.round() as i32 - ph as i32 - gap).max(wa.top + 4);
            (x, y)
        } else {
            (self.cursor.0, self.cursor.1)
        }
    }

    fn render_dock_preview_now(&mut self) {
        let Some(state) = self.dock_hover_preview.as_ref() else {
            return;
        };
        let item_idx = state.item;
        let hover = state.hover;
        let scale = self.scale.max(0.1);
        let theme = self.theme.theme.clone();
        let data = self.build_preview_data(item_idx);
        let hwnds: Vec<isize> = self
            .dock_windows
            .get(item_idx)
            .map(|w| w.iter().take(4).map(|x| x.hwnd).collect())
            .unwrap_or_default();
        let Some(state) = self.dock_hover_preview.as_mut() else {
            return;
        };
        let mut pix = std::mem::replace(&mut state.win.pix, Pixmap::new(1, 1).unwrap());
        let rows = dock_preview::paint_dock_preview(
            &mut pix,
            &data,
            &theme,
            &mut self.text,
            scale,
            hover,
        );
        state.win.pix = pix;
        state.rows = hwnds.into_iter().zip(rows).collect();
        state.seen_version = self.preview_capture.version.load(Ordering::Relaxed);
        state.last_render = Instant::now();
        let pos = state.win.pos;
        let _ = state.win.surface.present(&state.win.pix, pos.0, pos.1, false);
    }

    fn sync_dock_preview(&mut self, now: Instant) {
        let hovered = if self.menu.is_some() {
            None
        } else {
            self.dock
                .as_ref()
                .and_then(|d| {
                    if d.closing || d.anims.hide.value > 0.9 {
                        None
                    } else {
                        d.hover_idx
                    }
                })
            .filter(|&i| {
                self.dock_windows
                    .get(i)
                    .is_some_and(|w| !w.is_empty())
                    && self.dragging.is_none()
                    && self
                        .dock
                        .as_ref()
                        .is_none_or(|d| d.drag.is_none())
            })
        };
        let over_preview = self
            .dock_hover_preview
            .as_ref()
            .filter(|p| !p.closing)
            .is_some_and(|p| {
                let (cx, cy) = self.cursor;
                cx >= p.win.pos.0
                    && cy >= p.win.pos.1
                    && cx < p.win.pos.0 + p.win.size.0 as i32
                    && cy < p.win.pos.1 + p.win.size.1 as i32
            });
        let current = self
            .dock_hover_preview
            .as_ref()
            .filter(|p| !p.closing && !p.parked)
            .map(|p| p.item);
        if over_preview && current.is_some() {
            // Pointer is on the card itself: keep it alive and still.
            self.preview_hover = None;
            self.preview_away_at = None;
        } else if let Some(i) = hovered {
            self.preview_away_at = None;
            // If a previous card was fading out after we left the Dock, park
            // it hidden right away so it can be reused instead of flashing
            // through a fade-in again.
            if self
                .dock_hover_preview
                .as_ref()
                .is_some_and(|p| p.closing)
            {
                self.park_dock_preview();
            }
            // Only open or switch a preview after the pointer settles on one
            // icon: sweeping across the Dock used to create, destroy and fade
            // the card for every intermediate icon, which flashed above it.
            let since = match self.preview_hover {
                Some((idx, at)) if idx == i => at,
                _ => now,
            };
            self.preview_hover = Some((i, since));
            let shown = current == Some(i);
            if !shown && now.duration_since(since) >= DOCK_PREVIEW_DWELL {
                // Prefer the existing window: a parked card reappears at full
                // opacity and a card already showing another app swaps its
                // content in place (no destroy, no fade-from-zero flicker).
                let reuse = self.dock_hover_preview.as_ref().is_some_and(|p| {
                    p.parked || !p.closing
                });
                self.open_dock_preview(i, now, reuse);
            }
        } else {
            self.preview_hover = None;
            if current.is_some() {
                // Hold the card through brief gaps between icons; fade out
                // only after the pointer really left the Dock icons.
                let away = *self.preview_away_at.get_or_insert(now);
                if now.duration_since(away) >= DOCK_PREVIEW_LEAVE {
                    self.close_dock_preview();
                }
            } else if self
                .dock_hover_preview
                .as_ref()
                .is_some_and(|p| p.parked)
            {
                self.destroy_dock_preview();
            }
        }
        if self.preview_dirty {
            self.preview_dirty = false;
            if let Some(item) = self
                .dock_hover_preview
                .as_ref()
                .filter(|p| !p.closing && !p.parked)
                .map(|p| p.item)
            {
                self.open_dock_preview(item, now, true);
            }
        }
        let Some(state) = self.dock_hover_preview.as_mut() else {
            return;
        };
        let mut need = false;
        let version = self.preview_capture.version.load(Ordering::Relaxed);
        if version != state.seen_version {
            need = true;
        }
        let (cx, cy) = self.cursor;
        let hover = if cx >= state.win.pos.0
            && cy >= state.win.pos.1
            && cx < state.win.pos.0 + state.win.size.0 as i32
            && cy < state.win.pos.1 + state.win.size.1 as i32
        {
            let lx = (cx - state.win.pos.0) as f32 / self.scale.max(0.1);
            let ly = (cy - state.win.pos.1) as f32 / self.scale.max(0.1);
            let rects: Vec<[f32; 4]> = state.rows.iter().map(|(_, r)| *r).collect();
            dock_preview::hit_row(&rects, lx, ly)
        } else {
            None
        };
        if hover != state.hover {
            state.hover = hover;
            need = true;
        }
        if need {
            self.render_dock_preview_now();
        }
    }

    fn on_preview_mouse(&mut self, msg: u32, lp: LPARAM) {
        let x = (lp.0 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
        let scale = self.scale.max(0.1);
        match msg {
            WM_LBUTTONUP => {
                let lx = x as f32 / scale;
                let ly = y as f32 / scale;
                let hwnd = self.dock_hover_preview.as_ref().and_then(|p| {
                    let rects: Vec<[f32; 4]> = p.rows.iter().map(|(_, r)| *r).collect();
                    dock_preview::hit_row(&rects, lx, ly)
                        .and_then(|i| p.rows.get(i).map(|(h, _)| *h))
                });
                if let Some(h) = hwnd {
                    window_list::activate_window(h);
                    self.refresh_windows_now();
                }
                self.close_dock_preview();
            }
            WM_RBUTTONUP | WM_RBUTTONDOWN => self.close_dock_preview(),
            _ => {}
        }
    }

    fn tick_shell(&mut self, now: Instant, dt: f32) {
        self.poll_window_snapshot(now);
        self.tick_win_taskbar(now);
        // Re-fit the Dock when pinned widgets / snap side change its reserved
        // screen width (keeps side bubbles on screen and scaled with the Dock).
        if self.cfg.dock
            && self.dock.is_some()
            && now.duration_since(self.dock_fit_poll_at) >= Duration::from_millis(250)
        {
            self.dock_fit_poll_at = now;
            let n = self.dock_len();
            let pinned_n = self.dock_pinned_len().min(n);
            let icon = self.compute_dock_icon(n, pinned_n);
            if (icon - self.dock_fit_icon).abs() > 0.05 {
                self.relayout_dock();
            }
        }
        if now.duration_since(self.activity_poll_at) >= Duration::from_millis(700) {
            self.activity_poll_at = now;
            self.refresh_dock_activity();
            self.refresh_status_tasks(now);
        }
        // Retry app icons that weren't extractable yet (e.g. very early
        // autostart before the shell finished initialising).
        if now.duration_since(self.dock_icon_retry_at) >= Duration::from_secs(2) {
            let missing = self
                .cfg
                .dock_items
                .iter()
                .any(|it| !self.dock_icons.contains_key(&it.target));
            if missing {
                self.dock_icon_retry_at = now;
                self.refresh_missing_dock_icons();
            }
        }
        if let Some(at) = self.desk_restack_at {
            if now >= at && (self.desk.is_empty() || !self.gpu_full()) {
                self.desk_restack_at = None;
                self.restack_desktop_widgets();
            }
        }
        let fs_show = self.status_fullscreen_overlay();
        if self.cfg.top_bar && (self.cfg.top_bar_mode == TopBarMode::AutoHide || fs_show || self.status_fs_edge_hide()) {
            let (px, py) = self.cursor;
            let metrics = self.status_work_metrics();
            let trigger = self.cfg.top_bar_trigger;
            let corner = (28.0 * self.scale.max(0.1)).round() as i32;
            // Hot zone: legacy whole top row, or one/both top corners. Corner
            // triggers require a short dwell so clicking browser tabs / close
            // buttons never summons the bar by accident.
            let hot = metrics.is_some_and(|(x, y, w, _, _, _)| {
                crate::sys::fullscreen::monitor_rect_at(x + w as i32 / 2, y).is_some_and(
                    |(ml, mt, mr, _)| match trigger {
                        TopBarTrigger::Edge => px >= ml && px < mr && py <= mt,
                        TopBarTrigger::Left => {
                            px >= ml && px < ml + corner && py >= mt && py < mt + corner
                        }
                        TopBarTrigger::Right => {
                            px >= mr - corner && px < mr && py >= mt && py < mt + corner
                        }
                        TopBarTrigger::Both => {
                            (px >= ml && px < ml + corner || px >= mr - corner && px < mr)
                                && py >= mt
                                && py < mt + corner
                        }
                    },
                )
            });
            // Fixed top strip covering the monitor-top edge down to the
            // revealed bar's bottom (including any gap above the bar). A latch
            // keeps the bar open while the pointer moves within this strip.
            let in_top_zone = metrics.is_some_and(|(x, y, w, h, _, _)| {
                crate::sys::fullscreen::monitor_rect_at(x + w as i32 / 2, y).is_some_and(
                    |(ml, mt, mr, _)| {
                        px >= ml
                            && px < mr
                            && px >= x
                            && px < x + w as i32
                            && py >= mt
                            && py < y + h as i32
                    },
                )
            });
            let instant = trigger == TopBarTrigger::Edge;
            if hot && instant {
                self.status_edge_open = true;
                self.status_hot_at = None;
            } else if hot {
                let since = *self.status_hot_at.get_or_insert_with(Instant::now);
                if now.duration_since(since) >= Duration::from_millis(180) {
                    self.status_edge_open = true;
                    self.status_hot_at = None;
                }
            } else {
                self.status_hot_at = None;
            }
            // The pointer can rest in the hot corner (often outside the bar's
            // inset capsule): keep the latch open there as well as on the bar.
            if self.status_edge_open && !in_top_zone && !hot {
                self.status_edge_open = false;
                self.status_hot_at = None;
            }
            let keep_open = self.status_edge_open && (in_top_zone || hot);
            let target = if fs_show
                || keep_open
                || self.top_panel.is_some()
                || self.control_center.is_some()
                || self.menu.is_some()
                || self.start_menu.is_some()
            {
                0.0
            } else {
                1.0
            };
            let k = (dt * 12.0).clamp(0.0, 1.0);
            self.status_slide += (target - self.status_slide) * k;
            if (target - self.status_slide).abs() < 0.002 {
                self.status_slide = target;
            }
        } else {
            self.status_slide = 0.0;
            self.status_edge_open = false;
            self.status_hot_at = None;
        }
        self.sync_status_bar();
        self.sync_status_reservation();
        if self.top_panel.is_some() {
            let (px, py) = self.cursor;
            let clear_hover = self.top_panel.as_ref().is_some_and(|p| {
                p.hover != PanelHit::None
                    && (px < p.win.pos.0
                        || py < p.win.pos.1
                        || px >= p.win.pos.0 + p.win.size.0 as i32
                        || py >= p.win.pos.1 + p.win.size.1 as i32)
            });
            if clear_hover {
                if let Some(p) = self.top_panel.as_mut() {
                    p.hover = PanelHit::None;
                }
                self.render_top_panel_now();
            }
            let due = self
                .top_panel
                .as_ref()
                .and_then(|p| p.last_sec)
                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(900));
            if due {
                self.refresh_top_panel();
            }
        }
        if self.control_center.is_some() {
            let (px, py) = self.cursor;
            let clear_hover = self.control_center.as_ref().is_some_and(|c| {
                c.hover != ControlHit::None
                    && c.active_slider.is_none()
                    && (px < c.win.pos.0
                        || py < c.win.pos.1
                        || px >= c.win.pos.0 + c.win.size.0 as i32
                        || py >= c.win.pos.1 + c.win.size.1 as i32)
            });
            if clear_hover {
                if let Some(c) = self.control_center.as_mut() {
                    c.hover = ControlHit::None;
                }
                self.render_control_center_now();
            }
            let due = self.control_center.as_ref().is_some_and(|c| {
                c.active_slider.is_none()
                    && c.last_sec
                        .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(700))
            });
            if due {
                self.refresh_control_center();
            }
        }
        if self.status_bar.is_some() {
            let sec_due = self
                .status_last_sec
                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(1000));
            if sec_due {
                self.status_last_sec = Some(now);
                if self.desk.is_empty() && self.dock_pins.is_empty() || !self.gpu_full() {
                    self.desk_refresh_world();
                }
                self.build_status_data();
                self.status_dirty = true;
            }
            if let Some(sb) = &self.status_bar {
                let (px, py) = self.cursor;
                let inside = px >= sb.pos.0
                    && py >= sb.pos.1
                    && px < sb.pos.0 + sb.size.0 as i32
                    && py < sb.pos.1 + sb.size.1 as i32;
                if inside {
                    if self.status_cursor != (px, py) || self.status_dirty {
                        let lx = (px - sb.pos.0) as f32 / self.scale.max(0.1);
                        let ly = (py - sb.pos.1) as f32 / self.scale.max(0.1);
                        let w = self.status_width_logical;
                        let hit = status_bar::hit_test(
                            &self.status_data,
                            w,
                            lx,
                            ly,
                            &mut self.text,
                        );
                        self.status_cursor = (px, py);
                        if hit != self.status_hover {
                            self.status_hover = hit;
                            self.status_dirty = true;
                        }
                    }
                } else if self.status_hover != TopBarHit::None {
                    self.status_hover = TopBarHit::None;
                    self.status_dirty = true;
                }
            }
            if self.status_dirty || !self.theme.settled() {
                self.render_status_bar();
            }
        }
        self.sync_dock_preview(now);
    }
}


/// Replaces the pixels covered by the foreground window with the nearest
/// Replaces every area overlapped by an application window with wallpaper
/// pixels taken just outside the union of those rectangles. One linear pass
/// over the small top-bar strip — no diffusion, so the bar never hitches.
/// Blends a freshly painted glass pixmap toward the captured desktop by the
/// user's opacity slider while keeping the layered surface's alpha at the
/// stable glass alpha (0.8). This gives the same look as lowering the window
/// alpha, but avoids baking a tiny alpha into the premultiplied surface (which
/// turned the vertical sheen into horizontal scanlines at low opacity).
///
/// `out_new = op * out_glass + (1 - op) * alpha * desktop`, alpha unchanged;
/// composited over the live desktop this yields `mix(desktop, glass, op)`.
fn mask_rects_in_plane(
    plane: &mut Plane,
    rects: &[(i32, i32, i32, i32)],
    rect: (i32, i32, i32, i32),
) {
    let (w, h) = (plane.w, plane.h);
    if w == 0 || h == 0 || rects.is_empty() {
        return;
    }
    let mut mask = vec![false; w * h];
    let mut any = false;
    for &(l, t, r, b) in rects {
        let x0 = (l.max(rect.0) - rect.0).clamp(0, w as i32) as usize;
        let y0 = (t.max(rect.1) - rect.1).clamp(0, h as i32) as usize;
        let x1 = (r.min(rect.0 + rect.2) - rect.0).clamp(0, w as i32) as usize;
        let y1 = (b.min(rect.1 + rect.3) - rect.1).clamp(0, h as i32) as usize;
        for y in y0..y1 {
            let row = y * w;
            for x in x0..x1 {
                mask[row + x] = true;
            }
            any = true;
        }
    }
    if !any {
        return;
    }
    let src = plane.px.clone();
    let mut out = src.clone();
    for y in 0..h {
        let row = y * w;
        let mut x = 0;
        while x < w {
            if !mask[row + x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < w && mask[row + x] {
                x += 1;
            }
            let end = x;
            let left = if start > 0 {
                Some(src[row + start - 1])
            } else {
                None
            };
            let right = if end < w { Some(src[row + end]) } else { None };
            let fill = match (left, right) {
                (Some(a), Some(b)) => {
                    if start <= w - end {
                        a
                    } else {
                        b
                    }
                }
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => 0x001A1F29,
            };
            for k in start..end {
                out[row + k] = fill;
            }
        }
    }
    // Rows completely covered by app windows copy from the nearest row that
    // still has a wallpaper sample.
    for y in 0..h {
        let row = y * w;
        if (0..w).all(|x| mask[row + x]) {
            let up = (0..y).rev().find(|&yy| (0..w).any(|x| !mask[yy * w + x]));
            let down = (y + 1..h).find(|&yy| (0..w).any(|x| !mask[yy * w + x]));
            if let Some(sy) = up.or(down) {
                let src_row = sy * w;
                for x in 0..w {
                    out[row + x] = out[src_row + x];
                }
            }
        }
    }
    plane.px = out;
}

/// Cheap sampled comparison of two captured planes: used to skip glass
/// repaints when a screen grab is visually unchanged (e.g. a moving window was
/// masked out of the top-bar backdrop).
fn planes_visually_same(a: &Plane, b: &Plane) -> bool {
    if a.w != b.w || a.h != b.h || a.x != b.x || a.y != b.y || a.px.len() != b.px.len() {
        return false;
    }
    if a.px.is_empty() {
        return true;
    }
    let step = (a.px.len() / 2048).max(1);
    let mut sum = 0u64;
    let mut n = 0u64;
    let mut i = 0usize;
    while i < a.px.len() {
        let x = a.px[i];
        let y = b.px[i];
        sum += ((x >> 16) & 0xFF).abs_diff((y >> 16) & 0xFF) as u64
            + ((x >> 8) & 0xFF).abs_diff((y >> 8) & 0xFF) as u64
            + (x & 0xFF).abs_diff(y & 0xFF) as u64;
        n += 3;
        i += step;
    }
    (sum as f32 / (n.max(1) as f32 * 255.0)) < 0.012
}

/// Chooses adaptive glass ink polarity from the backdrop behind the top bar:
/// 1 = dark glass with light ink, 0 = bright glass with dark ink.
fn plane_ink_polarity(p: &Plane) -> f32 {
    if p.px.is_empty() {
        return 0.0;
    }
    let step = (p.px.len() / 2048).max(1);
    let mut sum = 0.0f32;
    let mut n = 0u32;
    for &v in p.px.iter().step_by(step) {
        let r = ((v >> 16) & 0xFF) as f32 / 255.0;
        let g = ((v >> 8) & 0xFF) as f32 / 255.0;
        let b = (v & 0xFF) as f32 / 255.0;
        sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
        n += 1;
    }
    let luma = sum / n.max(1) as f32;
    ((0.58 - luma) / 0.22).clamp(0.0, 1.0)
}

/// Parses the last `NN%` value (0..=100) from a window title.
fn title_percent(title: &str) -> Option<u32> {
    let chars: Vec<char> = title.chars().collect();
    for idx in (0..chars.len()).rev() {
        if chars[idx] != '%' {
            continue;
        }
        let mut end = idx;
        while end > 0 && chars[end - 1].is_whitespace() {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && chars[start - 1].is_ascii_digit() {
            start -= 1;
        }
        if start < end {
            let s: String = chars[start..end].iter().collect();
            if let Ok(v) = s.parse::<u32>() {
                if v <= 100 {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// Friendly, compact app name for status-bar task lines.
fn task_app_name(exe_name: &str, title: &str) -> String {
    let stem = exe_name
        .strip_suffix(".exe")
        .unwrap_or(exe_name)
        .trim()
        .to_lowercase();
    let mapped = match stem.as_str() {
        "msedge" => "Edge",
        "chrome" => "Chrome",
        "firefox" => "Firefox",
        "explorer" => "Explorer",
        "7zfm" | "7zg" => "7-Zip",
        "winrar" => "WinRAR",
        "code" => "VS Code",
        "steam" => "Steam",
        "wechat" | "weixin" => "WeChat",
        "thunder" => "Thunder",
        "idman" => "IDM",
        "qbittorrent" => "qBittorrent",
        "motrix" => "Motrix",
        "cursor" => "Cursor",
        "zcode" => "ZCode",
        "workbuddy" | "workbuddy ai" => "WorkBuddy",
        _ => "",
    };
    if !mapped.is_empty() {
        return mapped.to_string();
    }
    let mut name = String::new();
    for (i, word) in stem
        .split(|c: char| c == '_' || c == '-' || c == '.' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .enumerate()
    {
        if i > 0 {
            name.push(' ');
        }
        let mut cs = word.chars();
        if let Some(c) = cs.next() {
            name.extend(c.to_uppercase());
            name.push_str(cs.as_str());
        }
    }
    if name.is_empty() {
        name = title.trim().chars().take(18).collect();
    }
    name
}

/// Localised action label for a task title (download / upload / install /
/// update / copy / archive / transfer / generic), in progress or completed.
fn task_action_label(low: &str, done: bool, en: bool) -> &'static str {
    let has = |ks: &[&str]| ks.iter().any(|k| low.contains(k));
    let kind = if has(&["下载", "downloading", "download"]) {
        0
    } else if has(&["上传", "uploading", "upload"]) {
        1
    } else if has(&["安装", "installing", "install"]) {
        2
    } else if has(&["更新", "updating", "update"]) {
        3
    } else if has(&["复制", "copying", "copy"]) {
        4
    } else if has(&["压缩", "compressing", "compress"]) {
        5
    } else if has(&["解压", "extracting", "extract"]) {
        6
    } else if has(&["传输", "transferring", "transfer"]) {
        7
    } else {
        8
    };
    match (kind, done, en) {
        (0, false, false) => "下载中",
        (0, true, false) => "下载完成",
        (0, false, true) => "Downloading",
        (0, true, true) => "Downloaded",
        (1, false, false) => "上传中",
        (1, true, false) => "上传完成",
        (1, false, true) => "Uploading",
        (1, true, true) => "Uploaded",
        (2, false, false) => "安装中",
        (2, true, false) => "安装完成",
        (2, false, true) => "Installing",
        (2, true, true) => "Installed",
        (3, false, false) => "更新中",
        (3, true, false) => "更新完成",
        (3, false, true) => "Updating",
        (3, true, true) => "Updated",
        (4, false, false) => "复制中",
        (4, true, false) => "复制完成",
        (4, false, true) => "Copying",
        (4, true, true) => "Copied",
        (5, false, false) => "压缩中",
        (5, true, false) => "压缩完成",
        (5, false, true) => "Compressing",
        (5, true, true) => "Compressed",
        (6, false, false) => "解压中",
        (6, true, false) => "解压完成",
        (6, false, true) => "Extracting",
        (6, true, true) => "Extracted",
        (7, false, false) => "传输中",
        (7, true, false) => "传输完成",
        (7, false, true) => "Transferring",
        (7, true, true) => "Transferred",
        (_, false, false) => "任务进行中",
        (_, true, false) => "任务完成",
        (_, false, true) => "Working",
        (_, true, true) => "Task complete",
    }
}

/// Best badge kind from a window title: 1 = progress task, 2 = finished task.
fn window_title_badge(title: &str) -> u8 {
    let t = title.trim();
    if t.is_empty() {
        return 0;
    }
    let low = t.to_ascii_lowercase();
    if let Some(p) = title_percent(&low) {
        if p >= 100 {
            return 2;
        }
        if p > 0 {
            return 1;
        }
    }
    const PROGRESS: [&str; 29] = [
        "正在下载",
        "下载中",
        "正在上传",
        "上传中",
        "正在安装",
        "安装中",
        "正在更新",
        "更新中",
        "正在复制",
        "复制中",
        "正在压缩",
        "压缩中",
        "正在解压",
        "解压中",
        "正在传输",
        "传输中",
        "下载进度",
        "上传进度",
        "安装进度",
        "任务进度",
        "处理中",
        "downloading",
        "uploading",
        "installing",
        "updating",
        "copying",
        "compressing",
        "extracting",
        "in progress",
    ];
    if PROGRESS.iter().any(|k| low.contains(k)) {
        return 1;
    }
    let negated = low.contains("未完成")
        || low.contains("未成功")
        || low.contains("not complete")
        || low.contains("incomplete");
    const DONE: [&str; 20] = [
        "下载完成",
        "上传完成",
        "安装完成",
        "更新完成",
        "复制完成",
        "压缩完成",
        "解压完成",
        "任务完成",
        "已完成",
        "下载成功",
        "安装成功",
        "更新成功",
        "复制成功",
        "完成",
        "completed",
        "download complete",
        "finished",
        "success",
        "100%",
        "成功",
    ];
    if !negated && DONE.iter().any(|k| low.contains(k)) {
        return 2;
    }
    0
}

/// Badge for a Dock slot with one or more windows: any ongoing progress wins,
/// otherwise any completed task, otherwise a visible child progress bar.
fn dock_activity_for_windows(windows: &[WindowInfo]) -> u8 {
    let mut done = false;
    for w in windows {
        match window_title_badge(&w.title) {
            1 => return 1,
            2 => done = true,
            _ => {}
        }
    }
    if done {
        return 2;
    }
    for w in windows {
        if let Some(p) = window_list::progress_bar_percent(w.hwnd) {
            if p >= 100 {
                done = true;
            } else {
                return 1;
            }
        }
    }
    if done { 2 } else { 0 }
}

/// Whether `hwnd` belongs to this process.
fn desk_window_is_ours(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid == unsafe { windows::Win32::System::Threading::GetCurrentProcessId() }
}

/// Makes `hwnd` the foreground window, attaching to the current foreground
/// thread's input queue first when needed (Atrium's `ForegroundAttach`).
unsafe fn desk_set_foreground_attached(hwnd: HWND) -> bool {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::System::Threading::AttachThreadInput;
    let fg = GetForegroundWindow();
    let mut fg_tid = 0u32;
    if !fg.0.is_null() {
        GetWindowThreadProcessId(fg, Some(&mut fg_tid));
    }
    let cur = GetCurrentThreadId();
    let attached = fg_tid != 0 && fg_tid != cur && AttachThreadInput(cur, fg_tid, true).as_bool();
    let ok = SetForegroundWindow(hwnd).as_bool();
    if attached {
        let _ = AttachThreadInput(cur, fg_tid, false);
    }
    if ok && GetForegroundWindow().0 == hwnd.0 {
        return true;
    }
    SwitchToThisWindow(hwnd, true);
    GetForegroundWindow().0 == hwnd.0
}

/// Window proc of the invisible edit host: keyboard messages go to the widget
/// being edited.
unsafe extern "system" fn desk_edit_host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_KEYDOWN => {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            if let Some(wh) = app.desk_editing_widget() {
                app.desk_keydown(wh, (wp.0 & 0xFFFF) as u16, shift, ctrl);
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(wh) = app.desk_editing_widget() {
                app.desk_wm_char(wh, (wp.0 & 0xFFFF) as u16);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            let editing: Vec<usize> = app
                .desk
                .iter()
                .enumerate()
                .filter(|(_, d)| d.content.editing)
                .map(|(i, _)| i)
                .collect();
            for i in editing {
                app.desk_end_edit_idx(i);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Window proc of a desktop widget.
unsafe extern "system" fn desk_widget_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
        | WM_MOUSEWHEEL | WM_CAPTURECHANGED => {
            if let Some(idx) = app.dock_pins.iter().position(|d| d.win.hwnd == hwnd) {
                app.on_pin_mouse(idx, msg, wp, lp);
            } else {
                app.on_desk_mouse(hwnd, msg, wp, lp);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(idx) = app.dock_pins.iter().position(|d| d.win.hwnd == hwnd) {
                app.on_pin_mouse(idx, msg, wp, lp);
            } else {
                app.on_desk_mouse(hwnd, msg, wp, lp);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            app.desk_keydown(hwnd, (wp.0 & 0xFFFF) as u16, shift, ctrl);
            LRESULT(0)
        }
        WM_CHAR => {
            let unit = (wp.0 & 0xFFFF) as u16;
            app.desk_wm_char(hwnd, unit);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            app.desk_kill_focus(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Window proc of the invisible helper windows (z-sentinel, topmost floor).
unsafe extern "system" fn stack_helper_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

/// Copies a previously rendered frame into `dst`, rescaling it if the window
/// changed size, so a missing capture plane never exposes the bare fallback.
fn blit_last_frame(dst: &mut Pixmap, base: &Pixmap) -> bool {
    if dst.width() == base.width() && dst.height() == base.height() {
        dst.data_mut().copy_from_slice(base.data());
        return true;
    }
    match crate::gfx::resample::resample_premul(base, dst.width(), dst.height()) {
        Some(scaled) => {
            dst.data_mut().copy_from_slice(scaled.data());
            true
        }
        None => false,
    }
}

/// Returns the accent-tinted brand mark (cached), falling back to the classic
/// one when tinting is unavailable.
fn accent_brand<'a>(
    brand: Option<&'a BrandMark>,
    cache: &'a mut Option<(usize, bool, Option<BrandMark>)>,
    accent: Accent,
    dark: bool,
) -> Option<&'a BrandMark> {
    let key = (accent.index(), dark);
    let fresh = matches!(cache, Some((a, d, _)) if (*a, *d) == key);
    if !fresh {
        let c = crate::theme::accent_colors(accent, dark);
        let tinted = brand
            .and_then(|b| b.tinted(c.from, c.to))
            .map(BrandMark::from_pixmap);
        *cache = Some((key.0, key.1, tinted));
    }
    match cache {
        Some((_, _, Some(b))) => Some(b),
        _ => brand,
    }
}

/// Launcher frame cost accumulators (only filled when RG_PROFILE is set).
static LAUNCHER_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LAUNCHER_PAINT_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static LAUNCHER_PRESENT_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Card frame pacing (RG_PROFILE only): frame count, summed gap (µs), worst
/// gap (µs) and how many gaps exceeded 25 ms.
static CARD_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CARD_GAP_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CARD_GAP_MAX_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CARD_SLOW_FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Per-section tick timings (ns) collected only when RG_PROFILE is set.
static TICK_PARTS: [std::sync::atomic::AtomicU64; 9] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

fn profile_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RG_PROFILE").is_some())
}

/// How light the card text should be (0 = dark ink, 1 = white ink): sampled
/// from the backdrop under the text column, blended toward the theme when the
/// glass material itself is dense.
#[allow(clippy::too_many_arguments)]
fn card_text_light(
    plane: Option<&Plane>,
    blurred: Option<&[u32]>,
    bw: usize,
    bh: usize,
    bk: f32,
    pos: (i32, i32),
    size: (u32, u32),
    scale: f32,
    zoom: f32,
    tint_a: f32,
    tint_luma: f32,
) -> (f32, f32) {
    let Some((p, b)) = plane.zip(blurred) else {
        return (0.0, 0.0);
    };
    if bw == 0 || bh == 0 || b.len() != bw * bh {
        return (0.0, 0.0);
    }
    let u = scale * zoom;
    let ox = (size.0 as f32 - CARD_W * u) * 0.5;
    let oy = (size.1 as f32 - CARD_H * u) * 0.5;
    let to_b = |q: f32| (q + 0.5) * bk - 0.5;
    // For each row, compare how well dark ink and white ink hold up across
    // the whole text band (geometric-mean contrast), instead of trusting the
    // mean luminance: a card over a busy wallpaper (dark blue beside a bright
    // streak) averages to mid-grey but only one ink stays legible on it.
    let band = |y0: f32, y1: f32| -> f32 {
        let sx0 = pos.0 as f32 + ox + 80.0 * u;
        let sx1 = pos.0 as f32 + ox + 212.0 * u;
        let sy0 = pos.1 as f32 + oy + y0 * u;
        let sy1 = pos.1 as f32 + oy + y1 * u;
        let steps = 6;
        let (mut sd, mut sw, mut n) = (0.0f32, 0.0f32, 0.0f32);
        for iy in 0..=steps {
            for ix in 0..=steps {
                let sx = sx0 + (sx1 - sx0) * ix as f32 / steps as f32;
                let sy = sy0 + (sy1 - sy0) * iy as f32 / steps as f32;
                let c = crate::glass::blur::sample_bilinear(
                    b,
                    bw,
                    bh,
                    to_b(sx - p.x as f32),
                    to_b(sy - p.y as f32),
                );
                let raw = c[0] * 0.299 + c[1] * 0.587 + c[2] * 0.114;
                let glass = (raw * (1.0 - tint_a) + tint_luma * tint_a).clamp(0.0, 1.0);
                // Work in relative luminance so the comparison is perceptual.
                let y = glass.powf(2.2);
                let y_dark = 0.018f32; // #17202E ink on glass
                let y_white = (glass * 0.16 + 0.84).powf(2.2); // 84% white ink on glass
                let cd = ((y + 0.05) / (y_dark + 0.05)).ln();
                let cw = ((y_white + 0.05) / (y + 0.05)).ln();
                sd += cd;
                sw += cw;
                n += 1.0;
            }
        }
        let ld = sd / n.max(1.0);
        let lw = sw / n.max(1.0);
        // Decisive switch: whichever ink holds up better across the band wins
        // outright (only a tiny blend band), so text never lands on a muddy
        // mid-grey.
        (0.5 + (lw - ld) / 0.06 * 0.5).clamp(0.0, 1.0)
    };
    // Title row and count row are sampled separately: a card straddling a
    // window edge can have a bright top half and a dark bottom half.
    (band(16.5, 45.5), band(49.5, 70.5))
}

fn valid_plane(p: Option<&Plane>, rect: (i32, i32, i32, i32)) -> Option<&Plane> {
    let p = p?;
    if p.x == rect.0 && p.y == rect.1 && p.w == rect.2 as usize && p.h == rect.3 as usize {
        Some(p)
    } else {
        None
    }
}

fn work_area_rect_for(hwnd: HWND) -> RECT {
    win::work_area_rect(hwnd)
}

fn window_under_cursor_is(hwnd: HWND) -> bool {
    // `WindowFromPoint` walks the desktop window tree and costs ~1.5 ms on a
    // busy desktop — far too much to call on every 15 ms tick while the
    // pointer rests on a widget. Cache the answer for a short moment; it is
    // re-evaluated as soon as the pointer moves or after 80 ms (so a window
    // raised over the widget still ends its hover promptly).
    const TTL: Duration = Duration::from_millis(80);
    type HitCache = Option<(isize, i32, i32, Instant, bool)>;
    static CACHE: Mutex<HitCache> = Mutex::new(None);
    let (x, y) = win::cursor_pos();
    let key = hwnd.0 as isize;
    if let Ok(c) = CACHE.lock() {
        if let Some((h, cx, cy, at, res)) = *c {
            if h == key && cx == x && cy == y && at.elapsed() < TTL {
                return res;
            }
        }
    }
    let res = unsafe { WindowFromPoint(POINT { x, y }) == hwnd };
    if let Ok(mut c) = CACHE.lock() {
        *c = Some((key, x, y, Instant::now(), res));
    }
    res
}

fn system_dpi() -> u32 {
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

/// Reads `AppsUseLightTheme` from the registry (0 = dark).
fn system_prefers_dark() -> bool {
    use windows::Win32::System::Registry::*;
    let path =
        crate::sys::to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let mut key = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path.as_ptr()),
            0,
            KEY_READ,
            &mut key,
        )
    };
    if rc != ERROR_SUCCESS {
        return false;
    }
    let name = crate::sys::to_wide("AppsUseLightTheme");
    let mut val: u32 = 1;
    let mut size = 4u32;
    let rc = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            None,
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut size),
        )
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    rc == ERROR_SUCCESS && val == 0
}

/// Cache of the Start-Menu scan. Filled by a background thread at startup;
/// `open_launcher` falls back to a synchronous scan if it is not ready yet.
static START_MENU_CACHE: Mutex<Option<Vec<(String, String)>>> = Mutex::new(None);

fn start_menu_cached() -> Vec<(String, String)> {
    if let Ok(g) = START_MENU_CACHE.lock() {
        if let Some(v) = g.as_ref() {
            return v.clone();
        }
    }
    let v = appicon::start_menu_apps();
    if let Ok(mut g) = START_MENU_CACHE.lock() {
        *g = Some(v.clone());
    }
    v
}

/// Refreshes the dock's running-app flags in the background (cheap 1.4 s poll;
/// never blocks the UI thread).
fn spawn_dock_proc_watcher(targets: Arc<Mutex<Vec<String>>>, running: Arc<Mutex<Vec<bool>>>) {
    std::thread::Builder::new()
        .name("rg-procs".into())
        .spawn(move || loop {
            let ts = targets.lock().map(|v| v.clone()).unwrap_or_default();
            if !ts.is_empty() {
                let exes = appicon::running_exe_paths();
                let flags: Vec<bool> = ts
                    .iter()
                    .map(|t| {
                        if t.is_empty() {
                            return false;
                        }
                        let base = t.rsplit('\\').next().unwrap_or("");
                        // System components (e.g. notepad.exe on current Windows)
                        // are re-routed to packaged apps with a different image
                        // path: fall back to the process file name there.
                        let sys = t.starts_with("c:////windows////");
                        exes.iter().any(|e| {
                            e == t || (sys && e.rsplit('\\').next() == Some(base))
                        })
                    })
                    .collect();
                if let Ok(mut r) = running.lock() {
                    *r = flags;
                }
            }
            std::thread::sleep(Duration::from_millis(1400));
        })
        .ok();
}

/// Filesystem path of a dock target (file itself or a shortcut), for
/// "open file location".
fn dock_item_path(target: &str) -> Option<String> {
    let t = target.trim();
    if t.is_empty() || t.starts_with("shell:") || t.starts_with("rg:") || t.starts_with("::{") {
        return None;
    }
    let p = std::path::Path::new(t);
    p.is_file().then(|| t.to_string())
}

fn spawn_bin_watcher(tx: Sender<Event>, hwnd: HWND, fast: Arc<AtomicBool>) {
    let hwnd_raw = hwnd.0 as isize;
    std::thread::Builder::new()
        .name("rg-bin".into())
        .spawn(move || {
            let dirs = shell::bin_dirs();
            let mut last: Option<(u64, u64)> = None;
            let mut stamp = u64::MAX;
            loop {
                let now_stamp = shell::bin_stamp(&dirs);
                if now_stamp != stamp || last.is_none() {
                    stamp = now_stamp;
                    if let Some((c, s)) = shell::query_in(&dirs) {
                        if last != Some((c, s)) {
                            last = Some((c, s));
                            let _ = tx.send(Event::Bin { count: c, size: s });
                            win::post(HWND(hwnd_raw as *mut std::ffi::c_void), WM_APP_EVENT, 0, 0);
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(if fast.load(Ordering::Relaxed) {
                    90
                } else {
                    450
                }));
            }
        })
        .ok();
}

// ---------------------------------------------------------------------------
// Window procedures
// ---------------------------------------------------------------------------

unsafe fn app_from_hwnd(hwnd: HWND) -> *mut App {
    GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App
}

/// Background PrintWindow thumbnail worker for the Dock hover preview.
fn spawn_preview_worker(shared: Arc<PreviewCapture>) {
    std::thread::Builder::new()
        .name("rg-win-thumbs".into())
        .spawn(move || {
            let mut seen = 0u64;
            let mut last = Instant::now() - Duration::from_secs(1);
            loop {
                if !shared.active.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
                let token = shared.token.load(Ordering::Relaxed);
                if token != seen || last.elapsed() >= Duration::from_millis(650) {
                    seen = token;
                    last = Instant::now();
                    let hwnds = shared
                        .windows
                        .lock()
                        .map(|v| v.clone())
                        .unwrap_or_default();
                    let mut changed = false;
                    for h in hwnds {
                        if let Some(pix) = window_list::capture_window(h, 360, 200) {
                            if let Ok(mut c) = shared.cache.lock() {
                                c.insert(h, (Instant::now(), pix));
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        shared.version.fetch_add(1, Ordering::Relaxed);
                    }
                }
                std::thread::sleep(Duration::from_millis(120));
            }
        })
        .ok();
}

unsafe extern "system" fn status_bar_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            app.on_status_bar_mouse(msg, lp);
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn control_center_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED => {
            app.on_control_center_mouse(msg, lp);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn start_menu_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_ACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE
                && IsWindowVisible(hwnd).as_bool()
                && app.start_menu.as_ref().is_some_and(|s| !s.closing)
            {
                let next = HWND(lp.0 as *mut std::ffi::c_void);
                let to_edit = app.start_menu.as_ref().is_some_and(|s| next == s.edit);
                if !to_edit {
                    app.close_start_menu();
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if ((wp.0 >> 16) & 0xFFFF) as u32 == EN_CHANGE {
                app.start_on_text();
            }
            LRESULT(0)
        }
        WM_APP_LAUNCHER => {
            app.on_start_cmd(wp.0 as i32);
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSEWHEEL | WM_CAPTURECHANGED => {
            app.on_start_mouse(msg, lp, wp);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match wp.0 as u32 {
                vk if vk == VK_ESCAPE.0 as u32 => {
                    app.close_start_menu();
                }
                vk if vk == VK_RETURN.0 as u32 => app.on_start_cmd(2),
                _ => {}
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn tray_panel_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_MOUSEMOVE
        | WM_LBUTTONDOWN
        | WM_LBUTTONUP
        | WM_RBUTTONDOWN
        | WM_RBUTTONUP
        | WM_CAPTURECHANGED => {
            app.on_tray_panel_mouse(msg, lp);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn top_panel_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONUP => {
            app.on_top_panel_mouse(msg, lp);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            app.on_top_panel_wheel(wp);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn switcher_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wp.0 as u16;
            let right = VK_RIGHT.0;
            let left = VK_LEFT.0;
            let down = VK_DOWN.0;
            let up = VK_UP.0;
            if vk == right || vk == down {
                app.switcher_cycle(1);
            } else if vk == left || vk == up {
                app.switcher_cycle(-1);
            } else if vk == VK_RETURN.0 {
                app.activate_switcher_selected();
            } else if vk == VK_ESCAPE.0 {
                app.close_switcher(true);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                app.close_switcher(false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONUP => {
            app.on_switcher_mouse(msg, lp);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn preview_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
            app.on_preview_mouse(msg, lp);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Window proc of the click-through snap-target hint popup: never activates
/// and passes every pointer message through to whatever is underneath.
unsafe extern "system" fn hint_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn card_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let (lx, ly) = app.card_logical(app.cursor.0, app.cursor.1);
            let on_body = if app.card_snapped() {
                let r = app.bin_bubble_logical() * 0.5;
                (lx - r).powi(2) + (ly - r).powi(2) <= r * r
            } else {
                card::layout().card.contains(lx, ly)
            };
            if app.dragging.is_some() || on_body {
                LRESULT(HTCLIENT as isize)
            } else {
                LRESULT(HTTRANSPARENT as isize)
            }
        }
        WM_APP_TICK => {
            app.tick();
            TICK_POSTED.store(false, Ordering::Release);
            LRESULT(0)
        }
        WM_TIMER => {
            if wp.0 == TIMER_TICK {
                app.tick();
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wp.0 as i32 == HOTKEY_SWITCHER {
                app.on_switcher_hotkey();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_CAPTURECHANGED => {
            app.on_card_mouse(msg, lp);
            LRESULT(0)
        }
        WM_APP_EVENT => {
            app.force_render = true;
            LRESULT(0)
        }
        m if m == WM_PLANES_READY => {
            app.on_planes_ready(wp.0.checked_sub(1));
            LRESULT(0)
        }
        m if m == WM_GRAB_READY => {
            app.gpu_on_grabbed(wp.0);
            LRESULT(0)
        }
        m if m == dnd::WM_DND_UPDATE => {
            app.on_dnd_update();
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            app.check_system_theme();
            // Wallpaper / work-area / DPI settings may have changed: refresh
            // the status-bar backdrop with a clean (bar-hidden) capture.
            app.status_plane_stale = true;
            app.status_dirty = true;
            LRESULT(0)
        }
        WM_CLOSE => {
            app.request_exit();
            LRESULT(0)
        }
        WM_DESTROY => {
            app.shutdown();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn console_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        // Returning without DefWindowProc skips the default caption storage;
        // set it explicitly so the window is recognised as an app window
        // (Dock tile, taskbar button and preview title).
        if !cs.lpszName.is_null() {
            let _ = SetWindowTextW(hwnd, cs.lpszName);
        }
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let Some(c) = &app.console else {
                return LRESULT(HTCLIENT as isize);
            };
            let (px, py) = win::cursor_pos();
            let (lx, ly) = console::logical_point(
                (px - c.win.pos.0) as f32,
                (py - c.win.pos.1) as f32,
                c.win.size.0 as f32,
                c.win.size.1 as f32,
                app.scale,
            );
            // Top strip drags the window natively; the caption buttons stay clickable.
            let l = console::layout(app.cfg.dock_items.len());
            let on_buttons = ly <= console::CAPTION_H
                && (lx >= l.min.0 - 2.0 && lx <= l.close.0 + l.close.2 + 6.0);
            if (0.0..=console::CAPTION_H).contains(&ly)
                && (0.0..=console::CONSOLE_W).contains(&lx)
                && !on_buttons
            {
                LRESULT(HTCAPTION as isize)
            } else if lx >= 0.0 && ly >= 0.0 && lx <= console::CONSOLE_W && ly <= console::CONSOLE_H {
                LRESULT(HTCLIENT as isize)
            } else {
                LRESULT(HTTRANSPARENT as isize)
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED => {
            app.on_console_mouse(msg, lp);
            LRESULT(0)
        }
        WM_MOVE => {
            app.on_console_moved();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 == VK_ESCAPE.0 as usize {
                app.hide_console();
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            app.hide_console();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn dock_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let (px, py) = win::cursor_pos();
            let icon = app.dock_fit_icon;
            let n = app.dock_len();
            let pinned_n = app.dock_pinned_len().min(n);
            let shift = app
                .dock
                .as_ref()
                .map(|d| app.dock_shift(icon, d.anims.hide.value))
                .unwrap_or(0.0);
            match app.dock_logical(px, py) {
                Some((lx, ly))
                    if dock::inside_body_pinned(
                        lx,
                        ly,
                        n,
                        pinned_n,
                        icon,
                        shift,
                        &app.cfg.dock_widgets,
                    ) =>
                {
                    LRESULT(HTCLIENT as isize)
                }
                _ => LRESULT(HTTRANSPARENT as isize),
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_CAPTURECHANGED
        | WM_MOUSEWHEEL => {
            app.on_dock_mouse(msg, lp, wp);
            LRESULT(0)
        }
        m if m == dnd::WM_DND_UPDATE => {
            app.on_dock_dnd();
            LRESULT(0)
        }
        WM_RBUTTONDOWN => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn menu_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
        | WM_CAPTURECHANGED => {
            app.on_menu_mouse(msg, lp);
            LRESULT(0)
        }
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

static EDIT_OLD_PROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static EDIT_BRUSH: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static EDIT_BG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static EDIT_FG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static EDIT_CUE_COLOR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static EDIT_OWNER: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// True while the EDIT overlays a category chip for inline rename: arrow keys
/// stay with the EDIT (caret movement) instead of navigating the tile grid.
static EDIT_RENAME: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Wide string (NUL-terminated) of the placeholder drawn while the search box
/// is empty; stored as a leaked Vec<u16> pointer for the EDIT subclass.
static EDIT_CUE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// Private message posted by the EDIT subclass to itself after a click, so
/// keyboard focus returns to the field once activation has settled.
const WM_APP_REFOCUS_EDIT: u32 = WM_APP + 16;

/// Subclass of the native search EDIT: flat colours, and Enter / Esc / arrow
/// keys forwarded to the launcher window.
unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let old = EDIT_OLD_PROC.load(Ordering::Relaxed);
    let owner = EDIT_OWNER.load(Ordering::Relaxed);
    match msg {
        WM_MOUSEACTIVATE => {
            // Keep keyboard focus on the search EDIT when it is clicked; the
            // owned WS_POPUP EDIT otherwise activates its owner panel and the
            // panel takes focus away from the text field.
            let _ = SetFocus(hwnd);
            return LRESULT(MA_ACTIVATE as isize);
        }
        WM_LBUTTONDOWN if owner != 0 => {
            let _ = SetFocus(hwnd);
            let _ = PostMessageW(hwnd, WM_APP_REFOCUS_EDIT, WPARAM(0), LPARAM(0));
        }
        WM_APP_REFOCUS_EDIT => {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(hwnd);
            return LRESULT(0);
        }
        WM_KEYDOWN if owner != 0 => {
            let vk = wp.0 as u32;
            let post = |cmd: i32| {
                let _ = PostMessageW(HWND(owner as *mut std::ffi::c_void), WM_APP_LAUNCHER, WPARAM(cmd as usize), LPARAM(0));
            };
            if vk == VK_ESCAPE.0 as u32 {
                post(1);
                return LRESULT(0);
            } else if vk == VK_RETURN.0 as u32 {
                post(2);
                return LRESULT(0);
            } else if EDIT_RENAME.load(Ordering::Relaxed) {
                // Inline category rename: let the EDIT handle editing keys.
            } else if vk == VK_DOWN.0 as u32 {
                post(1000 + 50 + launcher::COLS as i32);
                return LRESULT(0);
            } else if vk == VK_UP.0 as u32 {
                post(1000 + 50 - launcher::COLS as i32);
                return LRESULT(0);
            } else if vk == VK_LEFT.0 as u32 {
                post(1000 + 50 - 1);
                return LRESULT(0);
            } else if vk == VK_RIGHT.0 as u32 {
                post(1000 + 50 + 1);
                return LRESULT(0);
            }
        }
        WM_MOUSEWHEEL if owner != 0 => {
            // The focused EDIT receives the wheel: forward it to the panel as
            // a scroll command (the panel may be under the cursor while the
            // EDIT keeps keyboard focus).
            let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as i32;
            let notches = (delta as f32 / 120.0).round() as i32;
            let _ = PostMessageW(
                HWND(owner as *mut std::ffi::c_void),
                WM_APP_LAUNCHER,
                WPARAM((2000 + 100 + notches) as usize),
                LPARAM(0),
            );
            return LRESULT(0);
        }
        WM_CTLCOLOREDIT => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wp.0 as *mut std::ffi::c_void);
            let _ = SetBkColor(hdc, COLORREF(EDIT_BG.load(Ordering::Relaxed)));
            let _ = SetTextColor(hdc, COLORREF(EDIT_FG.load(Ordering::Relaxed)));
            return LRESULT(EDIT_BRUSH.load(Ordering::Relaxed));
        }
        WM_PAINT => {
            if old != 0 {
                let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
                    std::mem::transmute(old);
                let r = f(hwnd, msg, wp, lp);
                let cue = EDIT_CUE.load(Ordering::Relaxed) as *const u16;
                if cue.is_null() || GetWindowTextLengthW(hwnd) != 0 {
                    return r;
                }
                // Empty search box: draw the placeholder over the EDIT itself
                // (works without a comctl32 v6 manifest, unlike EM_SETCUEBANNER).
                let hdc = windows::Win32::Graphics::Gdi::GetDC(hwnd);
                if !hdc.is_invalid() {
                    let mut rc = windows::Win32::Foundation::RECT::default();
                    let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
                    rc.left += 2;
                    let font = SendMessageW(hwnd, WM_GETFONT, WPARAM(0), LPARAM(0));
                    if font.0 != 0 {
                        let _ = windows::Win32::Graphics::Gdi::SelectObject(
                            hdc,
                            windows::Win32::Graphics::Gdi::HGDIOBJ(font.0 as *mut std::ffi::c_void),
                        );
                    }
                    let _ = windows::Win32::Graphics::Gdi::SetBkMode(
                        hdc,
                        windows::Win32::Graphics::Gdi::TRANSPARENT,
                    );
                    let _ = SetTextColor(hdc, COLORREF(EDIT_CUE_COLOR.load(Ordering::Relaxed)));
                    let mut buf = [0u16; 64];
                    let mut n = 0usize;
                    while n + 1 < buf.len() {
                        let ch = *cue.add(n);
                        if ch == 0 {
                            break;
                        }
                        buf[n] = ch;
                        n += 1;
                    }
                    let _ = windows::Win32::Graphics::Gdi::DrawTextW(
                        hdc,
                        &mut buf[..n],
                        &mut rc,
                        windows::Win32::Graphics::Gdi::DT_LEFT
                            | windows::Win32::Graphics::Gdi::DT_VCENTER
                            | windows::Win32::Graphics::Gdi::DT_SINGLELINE
                            | windows::Win32::Graphics::Gdi::DT_NOPREFIX,
                    );
                    let _ = windows::Win32::Graphics::Gdi::ReleaseDC(hwnd, hdc);
                }
                return r;
            }
        }
        WM_NCDESTROY if old != 0 => {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, old);
        }
        _ => {}
    }
    if old != 0 {
        let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT =
            std::mem::transmute(old);
        return f(hwnd, msg, wp, lp);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe extern "system" fn launcher_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let app = &mut *ptr;
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_ACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                // Focus moving to our own search EDIT keeps the panel open;
                // activating any other window closes it.
                let next = HWND(lp.0 as *mut std::ffi::c_void);
                let to_edit = app.launcher.as_ref().is_some_and(|l| next == l.edit);
                if !to_edit && app.launcher.as_ref().map(|l| l.active_once).unwrap_or(false) {
                    app.close_launcher();
                }
            } else if let Some(l) = &mut app.launcher {
                l.active_once = true;
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            if ((wp.0 >> 16) & 0xFFFF) as u32 == EN_CHANGE {
                app.launcher_on_text();
            }
            LRESULT(0)
        }
        WM_APP_LAUNCHER => {
            app.on_launcher_cmd(wp.0 as i32);
            LRESULT(0)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_MOUSEWHEEL
        | WM_CAPTURECHANGED => {
            app.on_launcher_mouse(msg, lp, wp);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            // While the panel window itself owns focus (during the entrance
            // animation, before the EDIT is revealed, or after clicking the
            // card) keyboard navigation still works.
            let vk = wp.0 as u32;
            let cmd = if vk == VK_ESCAPE.0 as u32 {
                Some(1)
            } else if vk == VK_RETURN.0 as u32 {
                Some(2)
            } else if vk == VK_DOWN.0 as u32 {
                Some(1000 + 50 + launcher::COLS as i32)
            } else if vk == VK_UP.0 as u32 {
                Some(1000 + 50 - launcher::COLS as i32)
            } else if vk == VK_LEFT.0 as u32 {
                Some(1000 + 50 - 1)
            } else if vk == VK_RIGHT.0 as u32 {
                Some(1000 + 50 + 1)
            } else {
                None
            };
            if let Some(c) = cmd {
                app.on_launcher_cmd(c);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            app.close_launcher();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe extern "system" fn owner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return LRESULT(1);
    }
    let ptr = app_from_hwnd(hwnd);
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if msg == WM_DESK_RESTACK {
        let app = &mut *ptr;
        app.desk_restack_at = Some(Instant::now() + DESK_RESTACK_DELAY);
        return LRESULT(0);
    }
    if msg == WM_TRAY {
        let event = (lp.0 & 0xFFFF) as u32;
        match event {
            WM_LBUTTONUP => {
                let app = &mut *ptr;
                app.toggle_console();
            }
            WM_LBUTTONDBLCLK => shell::open_bin(),
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                let (tr, auto) = {
                    let app = &mut *ptr;
                    (app.tr, app.autostart_actual)
                };
                let cmd = crate::sys::tray::show_menu(hwnd, &tr, auto);
                if cmd != TrayCmd::None {
                    let app = &mut *ptr;
                    app.on_tray_cmd(cmd);
                }
            }
            _ => {}
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
