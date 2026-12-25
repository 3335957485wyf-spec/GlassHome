//! Continuous live-glass renderer for the popup panels (Start menu, tray,
//! control center).
//!
//! The glass body of a popup is expensive to compute on the UI thread every
//! frame, so a small worker thread owns the whole backdrop pipeline:
//!
//! 1. grab the panel rectangle from the screen (GDI BitBlt),
//! 2. subtract our own presented layer (the panel's `Win::snap`) so the grab
//!    is clean even while the panel is on screen,
//! 3. blur it with the shared `BlurCache` (4× prefilter + Gaussian passes),
//! 4. run `paint_glass` for every glass shape of the panel,
//! 5. hand the finished glass layer to the UI thread, which only composites
//!    the (cheap) text/icons on top.
//!
//! Only when the backdrop's block averages actually change is the glass
//! re-rendered; a static desktop costs one tiny grab per tick. The panel
//! therefore shows a real-time blurred desktop at ~20 fps with low latency,
//! while hover/scroll input only repaints the cached glass layer + content at
//! full frame rate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tiny_skia::Pixmap;

use crate::color::Rgba;
use crate::config::GlassStyle;
use crate::glass::blur::boxes_for_gauss;
use crate::glass::capture::{Capturer, Plane};
use crate::glass::unblend::{remove_self, SelfLayer, UnblendScratch};
use crate::render::glass_fx::{paint_glass, GlassSpec, Shape};
use crate::render::{blur_sigma, BlurCache};
use crate::theme::Theme;

/// How often the worker samples the desktop. 55 ms ≈ 18 fps keeps latency
/// under ~70 ms while staying light on CPU even with the un-blend pass.
const SAMPLE_INTERVAL: Duration = Duration::from_millis(55);

#[derive(Clone)]
pub struct LiveGlassConfig {
    pub pos: (i32, i32),
    pub size: (u32, u32),
    /// `(shape, composite)` in paint order. The first shape normally has
    /// `composite = false` (it clears the pixmap), later ones blend on top.
    pub shapes: Vec<(Shape, bool)>,
    pub scale: f32,
    pub theme: Theme,
    pub style: GlassStyle,
    pub material: f32,
    pub refraction: f32,
    pub surface_alpha: f32,
    pub frost_boost: f32,
    pub time: f32,
    pub blur: f32,
    pub target: usize,
}

pub struct LiveGlassFrame {
    pub pix: Pixmap,
    /// Documented adaptive-ink polarity of the backdrop (1 = dark glass /
    /// light ink, 0 = bright glass / dark ink), same measure the status bar
    /// uses.
    pub ink: f32,
}

fn plane_ink(px: &[u32]) -> f32 {
    if px.is_empty() {
        return 0.0;
    }
    let step = (px.len() / 2048).max(1);
    let mut sum = 0.0f32;
    let mut n = 0u32;
    for &v in px.iter().step_by(step) {
        let r = ((v >> 16) & 0xFF) as f32 / 255.0;
        let g = ((v >> 8) & 0xFF) as f32 / 255.0;
        let b = (v & 0xFF) as f32 / 255.0;
        sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
        n += 1;
    }
    let luma = sum / n.max(1) as f32;
    ((0.58 - luma) / 0.22).clamp(0.0, 1.0)
}

struct Shared {
    stop: AtomicBool,
    snapshot: Mutex<Option<Arc<Vec<u32>>>>,
}

pub struct LiveGlass {
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
    rx: Receiver<LiveGlassFrame>,
}

impl LiveGlass {
    pub fn start(cfg: LiveGlassConfig) -> Option<Self> {
        if cfg.size.0 == 0 || cfg.size.1 == 0 {
            return None;
        }
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            snapshot: Mutex::new(None),
        });
        let (tx, rx) = channel::<LiveGlassFrame>();
        let th_shared = Arc::clone(&shared);
        let join = std::thread::Builder::new()
            .name("glasshome-live-glass".into())
            .spawn(move || run_worker(cfg, th_shared, tx))
            .ok()?;
        Some(Self {
            shared,
            join: Some(join),
            rx,
        })
    }

    /// Latest presented panel pixels (`Win::present` snapshot) so the worker
    /// can un-blend the panel out of its own grabs.
    pub fn set_snapshot(&self, snap: Arc<Vec<u32>>) {
        if let Ok(mut g) = self.shared.snapshot.lock() {
            *g = Some(snap);
        }
    }

    /// Non-blocking poll of the newest finished glass frame. Intermediate
    /// frames are dropped; only the freshest one is returned.
    pub fn try_recv(&mut self) -> Option<LiveGlassFrame> {
        let mut latest = None;
        while let Ok(f) = self.rx.try_recv() {
            latest = Some(f);
        }
        latest
    }
}

impl Drop for LiveGlass {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Coarse block signature: average RGB of 16×16 blocks. Our own text/icons
/// change single pixels; a real backdrop change moves whole blocks. Returns
/// `(signature, changed)`.
fn block_signature(px: &[u32], w: usize, h: usize) -> (Vec<[u8; 3]>, bool) {
    if w == 0 || h == 0 {
        return (Vec::new(), false);
    }
    const B: usize = 16;
    let bw = w.div_ceil(B);
    let bh = h.div_ceil(B);
    let mut out = Vec::with_capacity(bw * bh);
    for by in 0..bh {
        for bx in 0..bw {
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut n = 0u32;
            for y in (by * B)..((by + 1) * B).min(h) {
                let row = y * w;
                for x in (bx * B)..((bx + 1) * B).min(w) {
                    let c = px[row + x];
                    sr += (c >> 16) & 0xFF;
                    sg += (c >> 8) & 0xFF;
                    sb += c & 0xFF;
                    n += 1;
                }
            }
            let n = n.max(1);
            out.push([(sr / n) as u8, (sg / n) as u8, (sb / n) as u8]);
        }
    }
    (out, true)
}

fn blocks_differ(a: &[[u8; 3]], b: &[[u8; 3]]) -> bool {
    blocks_differ_with(a, b, 18, 3)
}

fn blocks_differ_with(a: &[[u8; 3]], b: &[[u8; 3]], thresh: u32, min_changed: usize) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return true;
    }
    let mut changed = 0usize;
    for (p, q) in a.iter().zip(b.iter()) {
        let d = (p[0].abs_diff(q[0]) as u32)
            + (p[1].abs_diff(q[1]) as u32)
            + (p[2].abs_diff(q[2]) as u32);
        if d > thresh {
            changed += 1;
        }
    }
    // One moving window/edge changes a handful of blocks; require a little
    // more than noise so hover text never triggers a glass re-render.
    changed >= min_changed
}

fn run_worker(cfg: LiveGlassConfig, shared: Arc<Shared>, tx: Sender<LiveGlassFrame>) {
    let mut cap = match Capturer::new() {
        Some(c) => c,
        None => return,
    };
    let mut cache = BlurCache::default();
    let mut scratch = UnblendScratch::default();
    let mut px: Vec<u32> = Vec::new();
    let mut last_raw_blocks: Vec<[u8; 3]> = Vec::new();
    let mut last_blocks: Vec<[u8; 3]> = Vec::new();
    let (w, h) = (cfg.size.0 as usize, cfg.size.1 as usize);
    let sigma = blur_sigma(cfg.blur, cfg.style, cfg.scale);
    let sharp = boxes_for_gauss(sigma) == [0, 0, 0];
    let dbg = std::env::var_os("GH_LIVE_DEBUG").is_some();
    let mut grabs = 0u32;
    let mut renders = 0u32;
    let mut render_ms = 0.0f64;
    while !shared.stop.load(Ordering::Acquire) {
        let t0 = Instant::now();
        grabs += 1;
        if cap.grab(cfg.pos.0, cfg.pos.1, w, h, &mut px) {
            let pixels = std::mem::take(&mut px);
            let mut plane = Plane {
                w,
                h,
                x: cfg.pos.0,
                y: cfg.pos.1,
                px: pixels,
                gen: 0,
            };
            // Cheap gate before the expensive un-blend pass: the raw grab
            // contains our own panel too. If even the raw grab did not change
            // in coarse blocks, neither the panel nor the desktop behind it
            // moved, so the cached glass layer is still valid.
            let (raw_blocks, _) = block_signature(&plane.px, w, h);
            // The raw grab already has our own 0.80-alpha layer blended over
            // the desktop, so real backdrop changes are attenuated to ~20%;
            // use a proportionally lower threshold for this cheap gate.
            if last_raw_blocks.is_empty()
                || blocks_differ_with(&last_raw_blocks, &raw_blocks, 8, 2)
            {
                last_raw_blocks = raw_blocks;
            if let Some(snap) = shared.snapshot.lock().ok().and_then(|g| g.clone()) {
                remove_self(
                    &mut plane,
                    &[SelfLayer {
                        target: cfg.target,
                        x: cfg.pos.0,
                        y: cfg.pos.1,
                        w,
                        h,
                        px: snap,
                    }],
                    cfg.target,
                    &mut scratch,
                );
            }
            let (blocks, _) = block_signature(&plane.px, w, h);
            let changed = last_blocks.is_empty() || blocks_differ(&last_blocks, &blocks);
            if changed {
                last_blocks = blocks;
                let tr = Instant::now();
                renders += 1;
                let (blurred, (bw, bh), bk) = cache.get(&plane, sigma);
                if let Some(mut out) = Pixmap::new(cfg.size.0, cfg.size.1) {
                    for (i, (shape, composite)) in cfg.shapes.iter().enumerate() {
                        let spec = GlassSpec {
                            win_x: cfg.pos.0,
                            win_y: cfg.pos.1,
                            shape: *shape,
                            plane: Some(&plane),
                            blurred: Some(blurred),
                            blur_w: bw,
                            blur_h: bh,
                            blur_k: bk,
                            scale: cfg.scale,
                            dark: cfg.theme.dark_mix,
                            pal: &cfg.theme.pal,
                            accent_from: cfg.theme.accent.from,
                            accent_to: cfg.theme.accent.to,
                            style: cfg.style,
                            material: cfg.material,
                            refraction: cfg.refraction,
                            time: cfg.time,
                            surface_alpha: cfg.surface_alpha,
                            frost_boost: cfg.frost_boost,
                            glow: Rgba::new(0.0, 0.0, 0.0, 0.0),
                            shadow: 0.0,
                            hover: 0.0,
                            composite: *composite || i > 0,
                            sharp_backdrop: sharp,
                        };
                        paint_glass(&mut out, &spec);
                    }
                    let ink = plane_ink(&plane.px);
                    render_ms += tr.elapsed().as_secs_f64() * 1e3;
                    if dbg && renders % 20 == 1 {
                        eprintln!(
                            "[live target={} size={}x{}] grabs={} renders={} avg_render={:.1}ms last_grab_total={:.1}ms",
                            cfg.target,
                            cfg.size.0,
                            cfg.size.1,
                            grabs,
                            renders,
                            render_ms / renders as f64,
                            t0.elapsed().as_secs_f64() * 1e3
                        );
                    }
                    if tx.send(LiveGlassFrame { pix: out, ink }).is_err() {
                        break;
                    }
                }
            } else if dbg && grabs.is_multiple_of(100) {
                eprintln!(
                    "[live target={} size={}x{}] grabs={} renders={} (backdrop unchanged)",
                    cfg.target, cfg.size.0, cfg.size.1, grabs, renders
                );
            }
            } else if dbg && grabs.is_multiple_of(100) {
                eprintln!(
                    "[live target={} size={}x{}] grabs={} renders={} (raw unchanged)",
                    cfg.target, cfg.size.0, cfg.size.1, grabs, renders
                );
            }
        }
        // Sleep the rest of the interval in small steps so stop joins fast.
        while t0.elapsed() < SAMPLE_INTERVAL && !shared.stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(4));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_signature_ignores_small_text_noise_but_sees_backdrop_moves() {
        let (w, h) = (64usize, 64usize);
        let mut a = vec![0xFF20_4060u32; w * h];
        for y in 10..30 {
            for x in 10..30 {
                a[y * w + x] = 0xFF60_80A0;
            }
        }
        let (sa, _) = block_signature(&a, w, h);
        // Paint a few bright text-like pixels in an existing block.
        let mut b = a.clone();
        for x in 32..36 {
            b[32 * w + x] = 0xFFFFFFFF;
        }
        let (sb, _) = block_signature(&b, w, h);
        assert!(!blocks_differ(&sa, &sb), "text-sized noise must not re-render");
        // Move the big bright rectangle into another area: blocks change.
        let mut c = vec![0xFF20_4060u32; w * h];
        for y in 40..60 {
            for x in 40..60 {
                c[y * w + x] = 0xFFE0_F0FF;
            }
        }
        let (sc, _) = block_signature(&c, w, h);
        assert!(blocks_differ(&sa, &sc), "a moved window must re-render");
    }
}
