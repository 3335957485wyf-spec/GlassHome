//! Desktop grab thread of the GPU pipeline.
//!
//! A GDI screen grab blocks for a few milliseconds on HDR desktops (the
//! HDR-to-SDR conversion runs in software), so the UI thread never grabs: this
//! thread reads the plane rectangles of the glass widgets on the pump's
//! cadence and posts [`WM_GRAB_READY`] (once per widget) as fresh pixels
//! land. It touches no GPU object — only the pixel buffers it hands over.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::glass::capture::Capturer;
use crate::glass::worker::{TARGET_COUNT, TARGET_DESKTOP_BASE};

/// Posted to the UI thread for each widget that has a new grab; `wparam` is
/// the target id.
pub const WM_GRAB_READY: u32 = WM_APP + 11;

/// Cadence while something is moving or the user is working (~60 Hz) and
/// while idle (~25 Hz), like the CPU capture pump.
const GAP_ACTIVE: Duration = Duration::from_millis(16);
const GAP_IDLE: Duration = Duration::from_millis(40);
const INPUT_ACTIVE_MS: u32 = 1200;
/// How long one published change keeps the fast cadence.
const MOTION_BURST: Duration = Duration::from_millis(450);

/// One screen rectangle read in a single GDI grab, with the positions (into
/// the valid-spec list) of the targets whose plane rectangles it covers.
#[derive(Debug)]
struct Region {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    members: Vec<usize>,
}

/// Groups plane rectangles into as few GDI reads as reasonable: neighbouring
/// widgets (the usual desktop grid) share one grab of their bounding box,
/// while widgets far apart keep separate grabs so the union box never
/// balloons into a full-desktop read. A rect joins a group only while the
/// extra area read stays within that rect's own area.
fn plan_regions(rects: &[(i32, i32, i32, i32)]) -> Vec<Region> {
    type Box4 = (i32, i32, i32, i32);
    let mut out: Vec<Region> = Vec::new();
    let area = |a: Box4| (a.2 - a.0) as i64 * (a.3 - a.1) as i64;
    for (idx, &(x, y, w, h)) in rects.iter().enumerate() {
        if w <= 0 || h <= 0 {
            continue;
        }
        let (x0, y0, x1, y1) = (x, y, x + w, y + h);
        let own = area((x0, y0, x1, y1));
        let mut best: Option<(usize, Box4, i64)> = None;
        for (i, r) in out.iter().enumerate() {
            let b = (
                r.x.min(x0),
                r.y.min(y0),
                (r.x + r.w).max(x1),
                (r.y + r.h).max(y1),
            );
            let grow = area(b) - area((r.x, r.y, r.x + r.w, r.y + r.h));
            // Up to a quarter of the widget's own area of padding (the grid
            // gap between neighbours) is worth sharing one read for.
            if grow <= own + own / 4 && best.as_ref().is_none_or(|&(_, _, g)| grow < g) {
                best = Some((i, b, grow));
            }
        }
        match best {
            Some((i, b, _)) => {
                let r = &mut out[i];
                r.x = b.0;
                r.y = b.1;
                r.w = b.2 - b.0;
                r.h = b.3 - b.1;
                r.members.push(idx);
            }
            None => out.push(Region {
                x,
                y,
                w,
                h,
                members: vec![idx],
            }),
        }
    }
    out
}

/// Compares the fresh grab sitting in `slot.spare` with the last published
/// one, publishes it when it changed and reports whether the UI must be
/// notified. Only what differs from the last grab goes to the GPU: on a still
/// desktop nothing is uploaded at all (the driver's upload copy is what would
/// cost CPU).
fn finish_grab(slot: &mut GrabSlot, w_: u32, h_: u32) -> bool {
    let n = (w_ * h_) as usize;
    let full = slot.words.len() != n || slot.w != w_ || slot.h != h_;
    let mut changed = full;
    let mut bbox = (w_, h_, 0u32, 0u32);
    if !full {
        let (mut x0, mut y0, mut x1, mut y1) = (w_, h_, 0u32, 0u32);
        for row in 0..h_ as usize {
            let r = row * w_ as usize;
            let new = &slot.spare[r..r + w_ as usize];
            let old = &slot.words[r..r + w_ as usize];
            if new == old {
                continue;
            }
            changed = true;
            if (row as u32) < y0 {
                y0 = row as u32;
            }
            if (row as u32) + 1 > y1 {
                y1 = row as u32 + 1;
            }
            for (col, (a, b)) in new.iter().zip(old.iter()).enumerate() {
                if a != b {
                    if (col as u32) < x0 {
                        x0 = col as u32;
                    }
                    if (col as u32) + 1 > x1 {
                        x1 = col as u32 + 1;
                    }
                }
            }
        }
        if changed {
            bbox = (x0, y0, x1, y1);
        }
    }
    if changed {
        std::mem::swap(&mut slot.words, &mut slot.spare);
        slot.w = w_;
        slot.h = h_;
        slot.dirty = if full { None } else { Some(bbox) };
        slot.seq = slot.seq.wrapping_add(1);
        true
    } else {
        false
    }
}

/// The latest changed grab of one widget: `0xAARRGGBB` words (what
/// `Capturer::grab` produces), the box of pixels that differs from the
/// previous grab (`None` = the whole image), and the sequence number that
/// tells the UI it is new.
#[derive(Default)]
pub struct GrabSlot {
    pub words: Vec<u32>,
    pub w: u32,
    pub h: u32,
    pub seq: u64,
    /// `(x0, y0, x1, y1)` of the changed box; `None` = upload everything.
    pub dirty: Option<(u32, u32, u32, u32)>,
    spare: Vec<u32>,
}

/// Plane rectangles the grab thread should read: `(target, x, y, w, h)`.
pub type GrabSpecs = Vec<(usize, i32, i32, i32, i32)>;

struct Shared {
    specs: Mutex<GrabSpecs>,
    busy: AtomicBool,
    live: AtomicBool,
    /// Temporarily suspends grabbing (e.g. while a widget is dragged and the
    /// drag loop owns the screen reads).
    paused: AtomicBool,
    wake: AtomicU64,
    boost: AtomicBool,
    quit: AtomicBool,
    gate: (Mutex<()>, Condvar),
}

impl Shared {
    fn notify(&self) {
        let (lock, cvar) = &self.gate;
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        cvar.notify_all();
    }
}

pub struct Grabber {
    slots: Arc<Vec<Mutex<GrabSlot>>>,
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

impl Grabber {
    /// Starts the grab thread; it posts [`WM_GRAB_READY`] to `hwnd`.
    pub fn start(hwnd: HWND) -> Self {
        let slots: Arc<Vec<Mutex<GrabSlot>>> = Arc::new(
            (0..TARGET_COUNT)
                .map(|_| Mutex::new(GrabSlot::default()))
                .collect(),
        );
        let shared = Arc::new(Shared {
            specs: Mutex::new(Vec::new()),
            busy: AtomicBool::new(false),
            live: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            wake: AtomicU64::new(0),
            boost: AtomicBool::new(false),
            quit: AtomicBool::new(false),
            gate: (Mutex::new(()), Condvar::new()),
        });
        let hwnd_raw = hwnd.0 as isize;
        let s2 = Arc::clone(&shared);
        let sl2 = Arc::clone(&slots);
        let join = std::thread::Builder::new()
            .name("rg-gpu-grab".into())
            .spawn(move || grab_thread(hwnd_raw, sl2, s2))
            .ok();
        Self {
            slots,
            shared,
            join,
        }
    }

    pub fn slots(&self) -> &Arc<Vec<Mutex<GrabSlot>>> {
        &self.slots
    }

    /// The plane rectangles to grab from now on.
    pub fn set_specs(&self, specs: GrabSpecs) {
        if let Ok(mut s) = self.shared.specs.lock() {
            *s = specs;
        }
        self.wake();
    }

    /// Interaction / animation in progress: fast cadence while it lasts.
    pub fn set_busy(&self, busy: bool) {
        if self.shared.busy.swap(busy, Ordering::Relaxed) != busy {
            self.wake();
        }
    }

    /// With the live backdrop off the thread only grabs on request.
    pub fn set_live(&self, live: bool) {
        if self.shared.live.swap(live, Ordering::Relaxed) != live {
            self.wake();
        }
    }

    /// Suspends / resumes grabbing; a pending request survives the pause and
    /// is served as soon as it ends.
    pub fn set_paused(&self, paused: bool) {
        if self.shared.paused.swap(paused, Ordering::Relaxed) != paused {
            self.wake();
        }
    }

    /// Grab as soon as possible (one round even when the live backdrop is off).
    pub fn request(&self) {
        self.wake();
    }

    /// The desktop behind a widget changed: keep the fast cadence for a moment.
    pub fn boost(&self) {
        self.shared.boost.store(true, Ordering::Release);
        self.wake();
    }

    fn wake(&self) {
        self.shared.wake.fetch_add(1, Ordering::AcqRel);
        self.shared.notify();
    }

    /// Stops and joins the thread (no message is posted after this).
    pub fn stop(&mut self) {
        self.shared.quit.store(true, Ordering::Relaxed);
        self.wake();
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for Grabber {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Live-backdrop cadence: fast while the user is working, calmer when the
/// machine is unattended (the same rule as the CPU capture pump).
fn input_recent() -> bool {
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
            return true;
        }
    }
    false
}

fn post_ready(hwnd: isize, t: usize) {
    unsafe {
        let _ = PostMessageW(HWND(hwnd as *mut c_void), WM_GRAB_READY, WPARAM(t), LPARAM(0));
    }
}

fn grab_thread(hwnd: isize, slots: Arc<Vec<Mutex<GrabSlot>>>, shared: Arc<Shared>) {
    let mut cap = Capturer::new();
    let mut next = Instant::now();
    let mut seen_wake = 0u64;
    let mut burst_until: Option<Instant> = None;
    let mut region_px: Vec<u32> = Vec::new();
    while !shared.quit.load(Ordering::Relaxed) {
        if shared.paused.load(Ordering::Relaxed) {
            let (lock, cvar) = &shared.gate;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let _ = cvar.wait_timeout(guard, Duration::from_millis(40));
            continue;
        }
        let now = Instant::now();
        let w = shared.wake.load(Ordering::Acquire);
        let requested = w != seen_wake;
        if shared.boost.swap(false, Ordering::AcqRel) {
            burst_until = Some(now + MOTION_BURST);
        }
        let bursting = burst_until.is_some_and(|t| now < t);
        let forced = requested || bursting;
        let work = shared.live.load(Ordering::Relaxed) || forced;
        if !work || (now < next && !forced) {
            let wait = if work {
                next.saturating_duration_since(now)
            } else {
                Duration::from_millis(500)
            };
            let (lock, cvar) = &shared.gate;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let _ = cvar.wait_timeout(guard, wait);
            continue;
        }
        seen_wake = w;
        let list: GrabSpecs = shared
            .specs
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default();
        let Some(c) = cap.as_mut() else {
            break;
        };
        // Every target is read every round on the same cadence as the recycle
        // card. The main glass targets are few and small: each is read
        // straight into its slot. Desktop widget targets share screen reads:
        // neighbouring plane rectangles are grouped into one grab and each
        // target's sub-rectangle is cut out locally.
        let mut entries: Vec<(usize, i32, i32, i32, i32)> = Vec::new();
        for (t, x, y, ww, hh) in list {
            if t >= TARGET_COUNT || ww <= 0 || hh <= 0 {
                continue;
            }
            if t < TARGET_DESKTOP_BASE {
                let posted = {
                    let mut guard = match slots[t].lock() {
                        Ok(s) => s,
                        Err(e) => e.into_inner(),
                    };
                    let slot = &mut *guard;
                    c.grab(x, y, ww as usize, hh as usize, &mut slot.spare)
                        && finish_grab(slot, ww as u32, hh as u32)
                };
                if posted {
                    post_ready(hwnd, t);
                }
            } else {
                entries.push((t, x, y, ww, hh));
            }
        }
        if !entries.is_empty() {
            let rects: Vec<(i32, i32, i32, i32)> = entries
                .iter()
                .map(|&(_, x, y, w, h)| (x, y, w, h))
                .collect();
            for r in plan_regions(&rects) {
                if !c.grab(r.x, r.y, r.w as usize, r.h as usize, &mut region_px) {
                    continue;
                }
                let rw = r.w as usize;
                for &m in &r.members {
                    let (t, ex, ey, ew, eh) = entries[m];
                    let dx = (ex - r.x) as usize;
                    let dy = (ey - r.y) as usize;
                    let (ew, eh) = (ew as usize, eh as usize);
                    let posted = {
                        let mut guard = match slots[t].lock() {
                            Ok(s) => s,
                            Err(e) => e.into_inner(),
                        };
                        let slot = &mut *guard;
                        slot.spare.clear();
                        slot.spare.reserve(ew * eh);
                        for row in 0..eh {
                            let s = (dy + row) * rw + dx;
                            slot.spare.extend_from_slice(&region_px[s..s + ew]);
                        }
                        finish_grab(slot, ew as u32, eh as u32)
                    };
                    if posted {
                        post_ready(hwnd, t);
                    }
                }
            }
        }
        let now = Instant::now();
        let fast = shared.busy.load(Ordering::Relaxed)
            || burst_until.is_some_and(|t| now < t)
            || input_recent();
        next = now + if fast { GAP_ACTIVE } else { GAP_IDLE };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_regions_merges_neighbours_and_splits_far_apart() {
        // Two neighbouring medium widgets (with a gap) + one far away.
        let rects = [
            (0, 0, 500, 250),
            (520, 0, 500, 250),
            (3000, 1600, 300, 300),
        ];
        let regions = plan_regions(&rects);
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0].members, vec![0, 1]);
        assert_eq!((regions[0].x, regions[0].y, regions[0].w, regions[0].h), (0, 0, 1020, 250));
        assert_eq!(regions[1].members, vec![2]);
        assert_eq!((regions[1].x, regions[1].y, regions[1].w, regions[1].h), (3000, 1600, 300, 300));
    }

    #[test]
    fn plan_regions_ignores_empty_rects() {
        assert!(plan_regions(&[(0, 0, 0, 10), (0, 0, 10, -1)]).is_empty());
    }
}
