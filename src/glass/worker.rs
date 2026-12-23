//! Background capture pump.
//!
//! Two threads (one per glass widget: recycle card and dock) grab the screen
//! rectangles of the layered windows and publish them as immutable [`Plane`]s.
//! Rendering, blurring and grading all happen on the UI thread as a pure
//! function of the latest plane, so every slider change is visible on the very
//! next frame without waiting for the capture thread.
//!
//! # Latency model
//!
//! The widgets are part of the screen (they show up in screenshots), so every
//! grab contains our own translucent glass and has to be un-blended against
//! the exact widget frame that produced it.
//!
//! On Windows a GDI `BitBlt` from the screen DC blocks until DWM composes the
//! next desktop frame (it sleeps in the kernel, costing no CPU) and then
//! returns that freshly composed frame. That turns the grab itself into a
//! vsync gate: both capture threads call `BitBlt` together, wake on the same
//! vblank, un-blend in parallel and publish. The UI then renders the next
//! frame right away (`WM_PLANES_READY`) and uploads it for the next vblank:
//!
//! ```text
//! vblank N:   BitBlt returns frame E  -> un-blend -> publish -> post
//! vblank N+ε: UI renders frame E+1, uploads it, DwmFlush, signal_grab
//! vblank N+1: BitBlt returns frame E+1 -> …
//! ```
//!
//! The loop runs at the display refresh rate (60 fps), every grab matches the
//! frame on screen, and nothing is polled: a round only costs a raw pixel
//! compare while the desktop and the widgets are still, so idle CPU stays low
//! while desktop motion behind the widgets is picked up at the very next
//! composed frame.

use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::glass::capture::{Capturer, Plane};
use crate::glass::dxgi::DxgiCapture;
use crate::glass::unblend::{remove_self, SelfLayer, UnblendScratch};

pub const TARGET_CARD: usize = 0;
/// GPU-only target of the top status bar (shares the widget capture/glass
/// pipeline; the CPU fallback still renders it through the layered path).
pub const TARGET_STATUS: usize = 1;
pub const TARGET_DOCK: usize = 2;
pub const TARGET_MEDIA: usize = 3;
/// First id of the desktop widget targets (`TARGET_DESKTOP_BASE + slot`, one
/// slot per `widgets::MAX_WIDGETS`).
pub const TARGET_DESKTOP_BASE: usize = 4;
pub const TARGET_COUNT: usize = TARGET_DESKTOP_BASE + crate::widgets::MAX_WIDGETS;
/// Idle live-backdrop cadence while the user is actively using the machine
/// (input within the last second): ~60 Hz. A GDI screen grab is expensive, so
/// once the user has been idle for a moment the cadence drops to
/// [`IDLE_ROUND_GAP_IDLE`] (~25 Hz): the next real change is still detected
/// within 40 ms and immediately switches the pump into its realtime burst.
const IDLE_ROUND_GAP_ACTIVE: Duration = Duration::from_millis(16);
const IDLE_ROUND_GAP_IDLE: Duration = Duration::from_millis(40);
const INPUT_ACTIVE_MS: u32 = 1200;
/// After the grabbed screen changes, the pump stays realtime for this long so
/// motion behind the glass (a moving window, a video) is followed smoothly
/// instead of at the idle poll rate. It settles back once nothing changes.
const MOTION_BURST: Duration = Duration::from_millis(450);

/// Live-backdrop cadence for the next idle round (input-aware: fast while the
/// user is working, calmer when the machine is unattended).
fn idle_gap() -> Duration {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let ok = unsafe { GetLastInputInfo(&mut lii).as_bool() };
    if ok {
        let age = unsafe { GetTickCount() }.wrapping_sub(lii.dwTime);
        if age < INPUT_ACTIVE_MS {
            return IDLE_ROUND_GAP_ACTIVE;
        }
    }
    IDLE_ROUND_GAP_IDLE
}

/// Message posted to the UI thread whenever fresh planes have been published
/// (or a requested grab finished without changes).
pub const WM_PLANES_READY: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 10;

#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub id: usize,
    /// Plane rectangle in physical screen pixels (already expanded by the
    /// capture margin and clamped to the virtual screen).
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

pub struct WorkerState {
    pub targets: Vec<Target>,
    pub paused: bool,
    pub live: bool,
    pub quit: bool,
    pub capture_visible: bool,
    pub layers: Arc<Vec<SelfLayer>>,
    /// Previous published snapshot (the frame just before `layers_epoch`).
    pub prev_layers: Arc<Vec<SelfLayer>>,
    /// Incremented every time the UI publishes a new set of self layers.
    pub layers_epoch: u64,
    pub prev_epoch: u64,
    /// Epoch of the widget frame known to be composed on screen.
    pub on_screen: u64,
    /// `grab_go` value that produced `on_screen`.
    pub on_screen_go: u64,
    /// Incremented by the UI whenever it uploaded a widget frame and wants the
    /// frame on screen grabbed.
    pub grab_go: u64,
    /// True while the UI is interacting with a widget (hover, animation,
    /// drag): the live backdrop is grabbed at the full grab-limited cadence
    /// instead of the input-aware idle cadence. Purely an efficiency switch —
    /// it never changes what is captured.
    pub busy: bool,
    /// Realtime burst deadline set whenever the grabbed screen changed, so
    /// motion behind the widgets is picked up at the full cadence.
    motion_until: Instant,
    /// Earliest instant the next idle (non-busy, non-forced) round may start.
    next_round_at: Instant,
    /// Bumped by `request_now`: every capture thread performs a round for the
    /// latest value (used for the first frame, target moves, settings changes).
    request: u64,
}

pub struct PlaneSlots {
    pub planes: [Option<Arc<Plane>>; TARGET_COUNT],
    pub gen: u64,
}

impl PlaneSlots {
    pub fn new() -> Self {
        Self {
            planes: std::array::from_fn(|_| None),
            gen: 0,
        }
    }
}

pub struct Worker {
    state: Arc<Mutex<WorkerState>>,
    rcvar: Arc<Condvar>,
    pub slots: Arc<Mutex<PlaneSlots>>,
    joins: Vec<JoinHandle<()>>,
    /// Shared GPU desktop capture (DXGI Desktop Duplication). All capture
    /// threads crop from this one stream; GDI BitBlt is the fallback.
    _dxgi: Option<Arc<DxgiCapture>>,
}

impl Worker {
    /// `shared_dxgi` opens the shared DXGI Desktop Duplication stream. The
    /// full GPU pipeline owns the output's duplication itself, so its worker
    /// runs on GDI only (and idles: it gets no targets).
    pub fn spawn(hwnd: isize, shared_dxgi: bool) -> Self {
        let state = Arc::new(Mutex::new(WorkerState {
            targets: Vec::new(),
            paused: false,
            live: true,
            quit: false,
            capture_visible: false,
            layers: Arc::new(Vec::new()),
            prev_layers: Arc::new(Vec::new()),
            layers_epoch: 0,
            prev_epoch: 0,
            on_screen: 0,
            on_screen_go: 0,
            grab_go: 0,
            busy: false,
            motion_until: Instant::now(),
            next_round_at: Instant::now(),
            request: 0,
        }));
        let rcvar = Arc::new(Condvar::new());
        let slots = Arc::new(Mutex::new(PlaneSlots::new()));
        // Phase 1 GPU capture: one shared DXGI Desktop Duplication stream for
        // every widget; transparently falls back to per-widget GDI BitBlt.
        // The placeholder Worker spawned before the card window exists
        // (hwnd == 0) must not open a duplication: DXGI allows only one
        // duplication per output, and it is dropped right after this one starts.
        let dxgi = if hwnd == 0 || !shared_dxgi {
            None
        } else {
            let d = DxgiCapture::start();
            match &d {
                Some(d) => crate::log_info!(
                    "capture backend: DXGI Desktop Duplication shared stream ({})",
                    d.adapter
                ),
                None => crate::log_info!("capture backend: GDI BitBlt (DXGI unavailable)"),
            }
            d
        };
        let mut joins = Vec::new();
        for (name, id) in [
            ("rg-capture-card", TARGET_CARD),
            ("rg-capture-dock", TARGET_DOCK),
            ("rg-capture-media", TARGET_MEDIA),
        ] {
            let state = Arc::clone(&state);
            let rcvar = Arc::clone(&rcvar);
            let slots = Arc::clone(&slots);
            let dxgi = dxgi.clone();
            if let Ok(j) = std::thread::Builder::new()
                .name(name.into())
                .spawn(move || pump_thread(hwnd, state, rcvar, slots, id, dxgi))
            {
                joins.push(j);
            }
        }
        Self {
            state,
            rcvar,
            slots,
            joins,
            _dxgi: dxgi,
        }
    }

    pub fn update<F: FnOnce(&mut WorkerState)>(&self, f: F) {
        if let Ok(mut st) = self.state.lock() {
            f(&mut st);
            // New targets / live flag: let the waiting threads re-evaluate now.
            st.next_round_at = Instant::now();
        }
        self.rcvar.notify_all();
    }

    /// Tells the pump whether the UI is interacting with a widget. While busy
    /// the live backdrop is grabbed at the full grab-limited cadence; while
    /// idle it is throttled to the input-aware idle cadence.
    pub fn set_busy(&self, busy: bool) {
        let mut wake = false;
        if let Ok(mut st) = self.state.lock() {
            if st.busy != busy {
                st.busy = busy;
                if busy {
                    st.next_round_at = Instant::now();
                }
                wake = true;
            }
        }
        if wake {
            self.rcvar.notify_all();
        }
    }

    /// Asks for a grab even when the live backdrop is off (initial frame,
    /// target moved, settings changed).
    pub fn request_now(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.request = st.request.wrapping_add(1);
            st.next_round_at = Instant::now();
        }
        self.rcvar.notify_all();
    }

    /// Publishes a new widget snapshot. The previous one is kept as
    /// `prev_layers` because a desktop frame composed just before the new
    /// upload can still be grabbed.
    pub fn publish_layers(&self, layers: Arc<Vec<SelfLayer>>, epoch: u64) {
        if let Ok(mut st) = self.state.lock() {
            st.prev_layers = std::mem::replace(&mut st.layers, layers);
            st.prev_epoch = st.layers_epoch;
            st.layers_epoch = epoch;
        }
    }

    /// The UI uploaded a widget frame (already composed on screen): grab it.
    pub fn signal_grab(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.grab_go = st.grab_go.wrapping_add(1);
            st.next_round_at = Instant::now();
        }
        self.rcvar.notify_all();
    }

    pub fn latest(&self) -> [Option<Arc<Plane>>; TARGET_COUNT] {
        let slots = self.slots.lock().unwrap();
        std::array::from_fn(|i| slots.planes[i].clone())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.lock() {
            st.quit = true;
        }
        self.rcvar.notify_all();
        for j in self.joins.drain(..) {
            let _ = j.join();
        }
    }
}

/// Screen-level tolerance: a raw grab only counts as changed when a channel
/// moves by more than this (DWM blending jitter is ±1 level).
const RAW_TOL: i32 = 4;
/// Un-blended plane tolerance. Recovering the desktop divides the 8-bit
/// rounding error of the screen by `1 - alpha` (5× at alpha 0.8), and the
/// widget's own rounding adds another step, so two consecutive recoveries of
/// an unchanged desktop can differ by up to ~10 levels. On screen the glass
/// only lets 20% of that through (≈2 levels), so anything below this
/// threshold is invisible and must not re-trigger a repaint — otherwise the
/// widget would feed its own quantisation noise back into a 60 fps loop.
const PLANE_TOL: i32 = 14;
/// Maximum mean channel-sum error for an opaque-pixel snapshot match.
const MATCH_TOL: i32 = 12;

/// True when every channel of two buffers differs by at most `tol`.
fn planes_similar(a: &[u32], b: &[u32], tol: i32) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (&x, &y) in a.iter().zip(b.iter()) {
        if x == y {
            continue;
        }
        for sh in [0u32, 8, 16] {
            let d = ((x >> sh) & 0xFF) as i32 - ((y >> sh) & 0xFF) as i32;
            if d.abs() > tol {
                return false;
            }
        }
    }
    true
}

/// True when `new` differs from `old` by more than the plane tolerance on
/// enough pixels to count as a real desktop change.
///
/// Un-blending multiplies the screen's 8-bit rounding by `1/(1 − α)` (5× at
/// α = 0.80), so a handful of pixels can swing by 15+ levels from one grab to
/// the next even when nothing on the desktop moved (and whenever the widget
/// re-renders with a slightly different glass frame, e.g. the drifting aurora
/// ribbons). Requiring a minimum number of outlier pixels (≈ 0.07 % of the
/// plane) keeps that noise from feeding itself into a 60 fps repaint loop
/// while any real change behind the glass — a moving window, a hover effect —
/// still covers far more pixels.
fn plane_changed(old: &[u32], new: &[u32], tol: i32) -> bool {
    if old.len() != new.len() {
        return true;
    }
    let limit = (old.len() / 1500).clamp(12, 400);
    let mut bad = 0usize;
    for (&x, &y) in old.iter().zip(new.iter()) {
        if x == y {
            continue;
        }
        for sh in [0u32, 8, 16] {
            let d = ((x >> sh) & 0xFF) as i32 - ((y >> sh) & 0xFF) as i32;
            if d.abs() > tol {
                bad += 1;
                if bad >= limit {
                    return true;
                }
                break;
            }
        }
    }
    false
}

/// Mean absolute channel-sum difference between a grabbed raw region and the
/// opaque pixels of our own layer. At alpha = 1 the composited screen equals
/// the uploaded surface exactly, so the snapshot that produced a frame scores
/// ~0 while any other frame scores far higher. `None` when the layer list has
/// no layer for this widget (nothing to subtract).
fn opaque_match_score(
    layers: &[SelfLayer],
    target: usize,
    x: i32,
    y: i32,
    raw: &[u32],
    w: usize,
    h: usize,
) -> Option<i32> {
    let l = layers
        .iter()
        .find(|l| l.target == target && l.px.len() == l.w * l.h)?;
    let x0 = l.x.max(x);
    let y0 = l.y.max(y);
    let x1 = (l.x + l.w as i32).min(x + w as i32);
    let y1 = (l.y + l.h as i32).min(y + h as i32);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let mut sum = 0i64;
    let mut n = 0i64;
    let mut yy = y0;
    while yy < y1 {
        let mut xx = x0;
        while xx < x1 {
            let sp = l.px[(yy - l.y) as usize * l.w + (xx - l.x) as usize];
            if (sp >> 24) >= 250 {
                let r = raw[(yy - y) as usize * w + (xx - x) as usize];
                sum += (((sp >> 16) & 0xFF) as i32 - ((r >> 16) & 0xFF) as i32).abs() as i64
                    + (((sp >> 8) & 0xFF) as i32 - ((r >> 8) & 0xFF) as i32).abs() as i64
                    + ((sp & 0xFF) as i32 - (r & 0xFF) as i32).abs() as i64;
                n += 1;
            }
            xx += 3;
        }
        yy += 3;
    }
    if n == 0 {
        None
    } else {
        Some((sum / n) as i32)
    }
}

/// Picks the widget snapshot that actually produced the frame the `BitBlt`
/// just returned, by matching our opaque UI pixels against the grab.
///
/// This is immune to compositor timing: whether the newest upload is already
/// on screen or still one vblank away, the snapshot that matches is the one
/// used for un-blending, so the recovered desktop never contains a ghost of
/// our own icons. Returns `(snapshot, matched)`; when neither candidate
/// matches (`matched == false`) the grab is skipped.
fn choose_snapshot(
    state: &Arc<Mutex<WorkerState>>,
    target: usize,
    x: i32,
    y: i32,
    raw: &[u32],
    w: usize,
    h: usize,
) -> (Option<Arc<Vec<SelfLayer>>>, bool, bool) {
    let Ok(mut st) = state.lock() else {
        return (None, false, false);
    };
    // A layer whose pixel buffer does not match its rectangle (e.g. the frame
    // is newer than the last presented surface) cannot be used to un-blend.
    let valid_layer = |ls: &[SelfLayer]| {
        ls.iter()
            .any(|l| l.target == target && l.px.len() == l.w * l.h)
    };
    let cur_has = valid_layer(&st.layers);
    let prev_has = valid_layer(&st.prev_layers);
    if !cur_has && prev_has {
        // The newest snapshot has no usable layer yet: wait one round.
        return (None, false, false);
    }
    let s_cur = opaque_match_score(&st.layers, target, x, y, raw, w, h);
    let s_prev = opaque_match_score(&st.prev_layers, target, x, y, raw, w, h);
    let cur_ok = s_cur.is_none_or(|s| s <= MATCH_TOL);
    let prev_ok = s_prev.is_some_and(|s| s <= MATCH_TOL);
    if cur_ok && (!prev_ok || s_cur.unwrap_or(0) <= s_prev.unwrap_or(i32::MAX)) {
        let layers = st.layers.clone();
        st.on_screen = st.layers_epoch;
        let advanced = st.grab_go != st.on_screen_go;
        if advanced {
            st.on_screen_go = st.grab_go;
        }
        (Some(layers), true, advanced)
    } else if prev_ok {
        // The newest upload is not on screen yet: un-blend with the previous
        // snapshot and leave `grab_go` pending so the next round consumes it.
        let prev = st.prev_layers.clone();
        st.on_screen = st.prev_epoch;
        (Some(prev), true, false)
    } else {
        (None, false, false)
    }
}

/// Checks that `raw` could really have been produced by compositing the
/// widget layer in `layers` over some background: for every pixel the layer
/// covers, `raw = f + bg·(1 − a)` with `bg ∈ [0, 255]`, so `raw − f` must lie
/// in `[0, 255 − a]` (up to rounding).
///
/// Why this is needed: the opaque-pixel score can only tell frames apart when
/// the *opaque* UI differs. Consecutive frames whose opaque icons are
/// identical but whose translucent glass body differs (the backdrop under the
/// widget changed, an animation moved the glass sheen, …) score alike, so the
/// grab can be un-blended against the wrong snapshot. That leaves the
/// difference divided by `1 − a` (×5 at α = 0.8) in the recovered desktop —
/// saturated rainbow noise that then feeds the next frame (a self-sustaining
/// 60 fps noise loop, the "rainbow texture" bug). A wrong snapshot violates
/// the range above on a large share of pixels, so the grab is skipped and the
/// next round (which sees the frame that actually matches the snapshot)
/// recovers a clean plane.
fn unblend_consistent(
    raw: &[u32],
    x: i32,
    y: i32,
    w: usize,
    h: usize,
    layers: &[SelfLayer],
    target: usize,
) -> bool {
    let mut checked = 0u64;
    let mut bad = 0u64;
    for l in layers {
        if l.target != target || l.px.len() != l.w * l.h {
            continue;
        }
        let x0 = l.x.max(x);
        let y0 = l.y.max(y);
        let x1 = (l.x + l.w as i32).min(x + w as i32);
        let y1 = (l.y + l.h as i32).min(y + h as i32);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        for yy in y0..y1 {
            let rrow = (yy - y) as usize * w;
            let lrow = (yy - l.y) as usize * l.w;
            for xx in x0..x1 {
                let sp = l.px[lrow + (xx - l.x) as usize];
                let a = (sp >> 24) & 0xFF;
                if a < 5 {
                    continue;
                }
                let c = raw[rrow + (xx - x) as usize];
                checked += 1;
                let mut hit = false;
                for sh in [0u32, 8, 16] {
                    let f = ((sp >> sh) & 0xFF) as i32;
                    let cv = ((c >> sh) & 0xFF) as i32;
                    let hi = 255 - a as i32 + 3;
                    if cv - f < -3 || cv - f > hi {
                        hit = true;
                        break;
                    }
                }
                if hit {
                    bad += 1;
                }
            }
        }
    }
    checked == 0 || bad * 200 <= checked
}

fn post_ready(hwnd: isize, target: usize) {
    unsafe {
        // WPARAM = target + 1 so the UI knows which widget's grab answered.
        let _ = PostMessageW(
            HWND(hwnd as *mut c_void),
            WM_PLANES_READY,
            WPARAM(target + 1),
            LPARAM(0),
        );
    }
}

fn pump_thread(
    hwnd: isize,
    state: Arc<Mutex<WorkerState>>,
    rcvar: Arc<Condvar>,
    slots: Arc<Mutex<PlaneSlots>>,
    my_id: usize,
    dxgi: Option<Arc<DxgiCapture>>,
) {
    let mut cap = Capturer::new();
    let mut last_request = 0u64;
    let mut last_grab_go = 0u64;
    let mut raw: Vec<u32> = Vec::new();
    let mut last_raw: Vec<u32> = Vec::new();
    let mut has_raw = false;
    let mut unblend = UnblendScratch::default();
    let mut gen = 0u64;
    let mut dxgi_misses = 0u32;
    let prof = std::env::var_os("RG_PROFILE").is_some();
    let (mut p_grab, mut p_unb, mut p_n) = (0f64, 0f64, 0u32);
    let (mut n_pub, mut n_skip) = (0u32, 0u32);
    let tag = match my_id {
        TARGET_CARD => "card",
        TARGET_MEDIA => "media",
        _ => "dock",
    };

    loop {
        // ---- wait until this thread has work ---------------------------------
        // Each capture thread schedules itself: there is no shared round
        // barrier, so the card grab (fast, small rect) never waits for the
        // slower dock grab. A thread runs a round when it has a target and
        //   * the widget is being interacted with (`busy`), or
        //   * someone asked for a round (`request` / `grab_go`), or
        //   * the desktop behind the glass is moving (`motion_until`), or
        //   * its idle slot (`next_round_at`) has come and the live backdrop
        //     is on.
        let (target, capture_visible) = {
            let mut st = match state.lock() {
                Ok(s) => s,
                Err(_) => return,
            };
            loop {
                if st.quit {
                    return;
                }
                let now = Instant::now();
                let my = st
                    .targets
                    .iter()
                    .find(|t| t.id == my_id && t.w > 0 && t.h > 0)
                    .copied();
                let requested = st.request != last_request;
                let grabbing = st.grab_go != last_grab_go;
                let motion = now < st.motion_until;
                let forced = requested || grabbing || motion;
                let work = st.live || forced;
                let allowed = st.busy || forced || now >= st.next_round_at;
                if !st.paused && my.is_some() && work && allowed {
                    last_request = st.request;
                    last_grab_go = st.grab_go;
                    st.next_round_at = now + idle_gap();
                    break (my, st.capture_visible);
                }
                // Sleep until the next idle slot, or until something changes.
                let idle_due = st.live && !st.busy && !forced && !st.paused && my.is_some();
                if idle_due && st.next_round_at > now {
                    let wait = st.next_round_at - now;
                    match rcvar.wait_timeout(st, wait) {
                        Ok((g, _)) => st = g,
                        Err(_) => return,
                    }
                } else {
                    st = match rcvar.wait(st) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
            }
        };

        let mut had_grab = false;
        if let Some(t) = target {
            let tg0 = Instant::now();
            // Prefer cropping from the shared GPU capture stream (one DXGI
            // duplication for the whole app); fall back to GDI BitBlt when the
            // stream is down or the target lies outside the duplicated output.
            let used_dxgi = dxgi
                .as_ref()
                .is_some_and(|d| d.is_alive() && d.grab(t.x, t.y, t.w as usize, t.h as usize, &mut raw));
            let mut grabbed = used_dxgi;
            if !grabbed {
                if let Some(cap) = cap.as_mut() {
                    grabbed = cap.grab(t.x, t.y, t.w as usize, t.h as usize, &mut raw);
                }
            }
            had_grab = true;
            p_grab += tg0.elapsed().as_secs_f64();
            if grabbed {
                // Detect raw desktop change first (independent of the snapshot
                // match): any motion behind the glass switches the pump to its
                // realtime burst for a moment, even if this grab itself has to
                // be skipped.
                let screen_same = has_raw && planes_similar(&last_raw, &raw, RAW_TOL);
                if has_raw && !screen_same {
                    if let Ok(mut st) = state.lock() {
                        st.motion_until = Instant::now() + MOTION_BURST;
                    }
                }
                // The BitBlt returned a freshly composed desktop frame. Pick
                // the snapshot that actually produced it (opaque-pixel match),
                // then un-blend only when something on screen changed.
                let (snap, matched, _adv) = if capture_visible {
                    choose_snapshot(&state, my_id, t.x, t.y, &raw, t.w as usize, t.h as usize)
                } else {
                    (None, true, false)
                };
                if !matched {
                    n_skip += 1;
                    // If the shared DXGI stream never lines up with our layered
                    // windows on this machine, disable it and fall back to GDI.
                    if used_dxgi {
                        dxgi_misses += 1;
                        if dxgi_misses >= 4 {
                            if let Some(d) = dxgi.as_ref() {
                                d.disable();
                                crate::log_info!(
                                    "dxgi stream did not match on-screen widgets; falling back to GDI BitBlt"
                                );
                            }
                        }
                    }
                } else if used_dxgi {
                    dxgi_misses = 0;
                }
                if matched {
                    let missing = slots
                        .lock()
                        .map(|s| s.planes[my_id].is_none())
                        .unwrap_or(true);
                    // Only frames we are about to un-blend pay for the range
                    // check (see `unblend_consistent`); still frames cost
                    // nothing, which keeps the idle pump as cheap as before.
                    let consistent = if !screen_same || missing {
                        match &snap {
                            Some(layers) if !layers.is_empty() => unblend_consistent(
                                &raw,
                                t.x,
                                t.y,
                                t.w as usize,
                                t.h as usize,
                                layers,
                                my_id,
                            ),
                            _ => true,
                        }
                    } else {
                        true
                    };
                    if !consistent {
                        // The grab cannot be explained by this snapshot (the
                        // frame on screen is one composition behind): skip it
                        // instead of publishing an amplified-noise plane.
                        n_skip += 1;
                    } else if !screen_same || missing {
                        last_raw.clear();
                        last_raw.extend_from_slice(&raw);
                        has_raw = true;
                        let mut plane = Plane {
                            w: t.w as usize,
                            h: t.h as usize,
                            x: t.x,
                            y: t.y,
                            px: std::mem::take(&mut raw),
                            gen,
                        };
                        let tu0 = Instant::now();
                        if let Some(layers) = &snap {
                            remove_self(&mut plane, layers, my_id, &mut unblend);
                        }
                        p_unb += tu0.elapsed().as_secs_f64();
                        let unchanged = slots
                            .lock()
                            .ok()
                            .and_then(|s| {
                                s.planes[my_id].as_ref().map(|old| {
                                    old.w == plane.w
                                        && old.h == plane.h
                                        && old.x == plane.x
                                        && old.y == plane.y
                                        && !plane_changed(&old.px, &plane.px, PLANE_TOL)
                                })
                            })
                            .unwrap_or(false);
                        if unchanged {
                            raw = plane.px;
                        } else {
                            gen = gen.wrapping_add(1);
                            plane.gen = gen;
                            if let Ok(mut s) = slots.lock() {
                                s.planes[my_id] = Some(Arc::new(plane));
                                s.gen = gen;
                            }
                            n_pub += 1;
                        }
                    }
                }
            }
        }

        // Always answer the UI after a round for this widget. `WM_PLANES_READY`
        // clears the widget's `grab_pending`, which is what lets it present its
        // next animation frame. Posting only when a plane was published left
        // the UI blocked until the 60 ms safety timeout in `tick` on every
        // skipped or one-frame-late grab (each a visible hitch).
        // Only the card and dock take part in the present/grab handshake;
        // desktop widgets and dock bubbles are refreshed by the UI timer.
        if had_grab && (my_id == TARGET_CARD || my_id == TARGET_DOCK) {
            post_ready(hwnd, my_id);
        }

        p_n += 1;
        if prof && p_n >= 120 {
            crate::log_info!(
                "pump[{tag}]/120 rounds: bitblt={:.1}ms unblend={:.1}ms pub={} skip={}",
                p_grab * 1e3,
                p_unb * 1e3,
                n_pub,
                n_skip
            );
            n_pub = 0;
            n_skip = 0;
            p_grab = 0.0;
            p_unb = 0.0;
            p_n = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_tolerates_capture_rounding() {
        let a = vec![0x102030u32, 0x405060, 0xA0B0C0];
        let b = vec![0x112131u32, 0x3F5161, 0xA0B0C0];
        assert!(planes_similar(&a, &b, RAW_TOL));
        let mut c = b.clone();
        c[1] = 0x405060 + 0x000800;
        assert!(!planes_similar(&a, &c, RAW_TOL));
        assert!(!planes_similar(&a, &a[..2], RAW_TOL));
        // Un-blend noise (up to 5 levels) stays below the plane threshold.
        let mut d = a.clone();
        d[0] = 0x102030 + 0x050505;
        assert!(planes_similar(&a, &d, PLANE_TOL));
        assert!(!planes_similar(&a, &d, RAW_TOL));
    }

    #[test]
    fn plane_changed_ignores_isolated_unblend_noise() {
        let n = 40_000usize;
        let base = vec![0x404040u32; n];
        assert!(!plane_changed(&base, &base, PLANE_TOL));
        // A handful of outlier pixels (un-blend rounding re-rolling) is noise.
        let mut noisy = base.clone();
        for k in 0..8 {
            noisy[k * 977] = 0xA0A0A0;
        }
        assert!(!plane_changed(&base, &noisy, PLANE_TOL));
        // A real change (a patch of the desktop behind the glass) republishes.
        let mut moved = base.clone();
        for y in 100..112 {
            for x in 0..20 {
                moved[y * 200 + x] = 0xE0E0E0;
            }
        }
        assert!(plane_changed(&base, &moved, PLANE_TOL));
        assert!(plane_changed(&base, &base[..n - 1], PLANE_TOL));
    }

    #[test]
    fn unblend_gate_accepts_consistent_frames_and_rejects_wrong_snapshots() {
        let (w, h) = (8usize, 2usize);
        let mk_layer = |r: u32, g: u32, b: u32, target: usize| -> Vec<SelfLayer> {
            // premultiplied surface pixel, alpha 204 (the 0.80 glass body)
            let px = vec![(204u32 << 24) | (r << 16) | (g << 8) | b; w * h];
            vec![SelfLayer {
                target,
                x: 10,
                y: 20,
                w,
                h,
                px: Arc::new(px),
            }]
        };
        // screen = f + bg·(255 − a)/255 with bg = (200, 120, 40), 255 − a = 51
        let screen = |f: (u32, u32, u32), bg: (u32, u32, u32)| -> u32 {
            let c = |fc: u32, b: u32| fc + (b * 51 + 127) / 255;
            (c(f.0, bg.0) << 16) | (c(f.1, bg.1) << 8) | c(f.2, bg.2)
        };
        let f = (100, 80, 60);
        let raw = vec![screen(f, (200, 120, 40)); w * h];
        let good = mk_layer(f.0, f.1, f.2, 0);
        assert!(unblend_consistent(&raw, 10, 20, w, h, &good, 0));
        // A frame rendered from a different glass body (e.g. a newer snapshot
        // that is not on screen yet) cannot explain `raw`: rejected.
        let wrong = mk_layer(180, 30, 240, 0);
        assert!(!unblend_consistent(&raw, 10, 20, w, h, &wrong, 0));
        // Layers of other widgets are ignored.
        let other = mk_layer(180, 30, 240, 2);
        assert!(unblend_consistent(&raw, 10, 20, w, h, &other, 0));
        // Rounding jitter of a few levels is tolerated.
        let mut near = raw.clone();
        near[0] = screen((103, 77, 63), (200, 120, 40));
        assert!(unblend_consistent(&near, 10, 20, w, h, &good, 0));
    }
}
