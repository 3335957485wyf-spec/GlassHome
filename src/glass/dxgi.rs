//! GPU capture foundation (Phase 1): one shared D3D11 device and a single
//! DXGI Desktop Duplication stream per monitor.
//!
//! Instead of every glass widget opening its own GDI `BitBlt` (each one
//! blocking on the compositor and copying its rectangle separately), one
//! background thread owns the duplication output and publishes the latest full
//! desktop frame. All widget capture threads crop their rectangles from that
//! shared frame (cheap row copies), so capture cost no longer scales with the
//! number of widgets.
//!
//! If D3D11 / DXGI duplication is unavailable (remote desktop, virtual display,
//! driver refusal, access lost) the caller transparently falls back to the
//! existing GDI capturer.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC,
};

/// One immutable full-desktop frame from the shared GPU capture stream.
pub struct Frame {
    /// Top-left of the captured output in virtual-screen pixels.
    pub x: i32,
    pub y: i32,
    pub w: usize,
    pub h: usize,
    /// Opaque `0x00RRGGBB` pixels, tightly packed.
    pub px: Arc<Vec<u32>>,
}

/// A cheap handle to the shared DXGI capture stream.
pub struct DxgiCapture {
    latest: Arc<Mutex<Option<Arc<Frame>>>>,
    quit: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    join: Mutex<Option<JoinHandle<()>>>,
    pub adapter: String,
}

impl DxgiCapture {
    /// Probes the GPU path and starts the single shared duplication thread.
    /// Returns `None` when hardware duplication is unavailable.
    pub fn start() -> Option<Arc<Self>> {
        let (tx, rx) = mpsc::channel::<Option<String>>();
        let latest: Arc<Mutex<Option<Arc<Frame>>>> = Arc::new(Mutex::new(None));
        let quit = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(true));
        let latest_t = Arc::clone(&latest);
        let quit_t = Arc::clone(&quit);
        let alive_t = Arc::clone(&alive);
        let join = std::thread::Builder::new()
            .name("rg-capture-dxgi".into())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    duplication_loop(&latest_t, &quit_t, &alive_t, &tx)
                }));
            })
            .ok()?;
        let adapter = match rx.recv_timeout(Duration::from_millis(2500)) {
            Ok(Some(name)) => name,
            _ => {
                quit.store(true, Ordering::Relaxed);
                alive.store(false, Ordering::Relaxed);
                let _ = join.join();
                return None;
            }
        };
        Some(Arc::new(Self {
            latest,
            quit,
            alive,
            join: Mutex::new(Some(join)),
            adapter,
        }))
    }

    fn current(&self) -> Option<Arc<Frame>> {
        self.latest.lock().ok().and_then(|g| g.clone())
    }

    /// True while the duplication thread is healthy (not access-lost / dead).
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    /// Permanently turns this stream off (e.g. frames that never match the
    /// on-screen snapshot) so every capture thread falls back to GDI BitBlt.
    pub fn disable(&self) {
        self.alive.store(false, Ordering::Relaxed);
        self.quit.store(true, Ordering::Relaxed);
    }

    /// Crops `(x, y, w, h)` from the latest shared frame into `dst`.
    /// Returns `false` if this rectangle is outside the duplicated monitor or
    /// the stream is not available, in which case the caller falls back to GDI.
    pub fn grab(&self, x: i32, y: i32, w: usize, h: usize, dst: &mut Vec<u32>) -> bool {
        if w == 0 || h == 0 {
            return false;
        }
        let Some(frame) = self.current() else {
            return false;
        };
        let dx = x - frame.x;
        let dy = y - frame.y;
        if dx < 0 || dy < 0 || dx as usize + w > frame.w || dy as usize + h > frame.h {
            return false;
        }
        let (dx, dy) = (dx as usize, dy as usize);
        dst.clear();
        dst.reserve(w * h);
        for row in 0..h {
            let start = (dy + row) * frame.w + dx;
            dst.extend_from_slice(&frame.px[start..start + w]);
        }
        true
    }
}

impl Drop for DxgiCapture {
    fn drop(&mut self) {
        self.quit.store(true, Ordering::Relaxed);
        if let Ok(mut g) = self.join.lock() {
            if let Some(j) = g.take() {
                let _ = j.join();
            }
        }
    }
}

struct Duplication {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    rect: (i32, i32, usize, usize),
}

fn create_duplication() -> Result<(Duplication, String), String> {
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
        // Find the adapter + output that actually drives the desktop (primary
        // monitor first). On hybrid laptops only this adapter can duplicate the
        // desktop without returning black frames.
        let mut chosen: Option<(IDXGIAdapter1, u32, DXGI_OUTPUT_DESC, String)> = None;
        let mut ai = 0u32;
        loop {
            let Ok(ad) = factory.EnumAdapters1(ai) else {
                break;
            };
            ai += 1;
            let Ok(adesc) = ad.GetDesc1() else { continue };
            let aname = String::from_utf16_lossy(
                &adesc
                    .Description
                    .iter()
                    .take_while(|&&c| c != 0)
                    .copied()
                    .collect::<Vec<u16>>(),
            );
            let mut oi = 0u32;
            loop {
                let Ok(output) = ad.EnumOutputs(oi) else { break };
                let idx = oi;
                oi += 1;
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let r = desc.DesktopCoordinates;
                let primary = r.left <= 0 && r.top <= 0 && r.right >= 0 && r.bottom >= 0;
                if chosen.is_none() || primary {
                    chosen = Some((ad.clone(), idx, desc, aname.clone()));
                    if primary {
                        break;
                    }
                }
            }
        }
        let (adapter, out_idx, desc, name) =
            chosen.ok_or_else(|| "no attached desktop output".to_string())?;
        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        let levels = [D3D_FEATURE_LEVEL_11_0];
        let mut got = D3D_FEATURE_LEVEL::default();
        let ad_param: windows::Win32::Graphics::Dxgi::IDXGIAdapter = adapter
            .cast()
            .map_err(|e| format!("IDXGIAdapter cast: {e}"))?;
        D3D11CreateDevice(
            Some(&ad_param),
            D3D_DRIVER_TYPE_UNKNOWN,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut got),
            Some(&mut ctx),
        )
        .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        let device = device.ok_or_else(|| "D3D11CreateDevice returned no device".to_string())?;
        let ctx = ctx.ok_or_else(|| "D3D11CreateDevice returned no context".to_string())?;
        let output = adapter
            .EnumOutputs(out_idx)
            .map_err(|e| format!("EnumOutputs: {e}"))?;
        let out1: IDXGIOutput1 = output.cast().map_err(|e| format!("IDXGIOutput1: {e}"))?;
        let dupl = out1
            .DuplicateOutput(&device)
            .map_err(|e| format!("DuplicateOutput: {e}"))?;
        let r = desc.DesktopCoordinates;
        let rect = (
            r.left,
            r.top,
            (r.right - r.left).max(1) as usize,
            (r.bottom - r.top).max(1) as usize,
        );
        Ok((
            Duplication {
                device,
                ctx,
                dupl,
                staging: None,
                rect,
            },
            name,
        ))
    }
}

fn duplication_loop(
    latest: &Arc<Mutex<Option<Arc<Frame>>>>,
    quit: &Arc<AtomicBool>,
    alive: &Arc<AtomicBool>,
    tx: &mpsc::Sender<Option<String>>,
) {
    // Probe first; report the adapter name only once the duplication exists.
    let mut dup = match create_duplication() {
        Ok((d, name)) => {
            let _ = tx.send(Some(name));
            d
        }
        Err(e) => {
            crate::log_info!("dxgi capture unavailable: {e}");
            let _ = tx.send(None);
            alive.store(false, Ordering::Relaxed);
            return;
        }
    };
    let mut scratch: Vec<u32> = Vec::new();
    let mut frame_count = 0u32;
    let mut black_frames = 0u32;
    while !quit.load(Ordering::Relaxed) {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            let acquired = dup.dupl.AcquireNextFrame(16, &mut info, &mut res);
            match acquired {
                Ok(()) => {
                    let tex: Option<ID3D11Texture2D> = res
                        .as_ref()
                        .and_then(|r| r.cast::<ID3D11Texture2D>().ok());
                    if let Some(tex) = tex {
                        let mut desc = D3D11_TEXTURE2D_DESC::default();
                        tex.GetDesc(&mut desc);
                        let (w, h) = (desc.Width as usize, desc.Height as usize);
                        let need_new = match &dup.staging {
                            Some(s) => {
                                let mut sd = D3D11_TEXTURE2D_DESC::default();
                                s.GetDesc(&mut sd);
                                sd.Width != desc.Width
                                    || sd.Height != desc.Height
                                    || sd.Format != desc.Format
                            }
                            None => true,
                        };
                        if need_new {
                            let sdesc = D3D11_TEXTURE2D_DESC {
                                Width: desc.Width,
                                Height: desc.Height,
                                MipLevels: 1,
                                ArraySize: 1,
                                Format: DXGI_FORMAT(desc.Format.0),
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Usage: D3D11_USAGE_STAGING,
                                BindFlags: 0,
                                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                                MiscFlags: 0,
                            };
                            let mut st: Option<ID3D11Texture2D> = None;
                            if dup.device.CreateTexture2D(&sdesc, None, Some(&mut st)).is_ok() {
                                dup.staging = st;
                            }
                        }
                        if let Some(staging) = &dup.staging {
                            dup.ctx.CopyResource(staging, &tex);
                            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                            if dup
                                .ctx
                                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                                .is_ok()
                            {
                                let pitch = mapped.RowPitch as usize;
                                let base = mapped.pData as *const u8;
                                scratch.resize(w * h, 0);
                                for y in 0..h {
                                    let row = base.add(y * pitch) as *const u32;
                                    let dst = &mut scratch[y * w..(y + 1) * w];
                                    std::ptr::copy_nonoverlapping(row, dst.as_mut_ptr(), w);
                                }
                                dup.ctx.Unmap(staging, 0);
                                for p in scratch.iter_mut() {
                                    *p &= 0x00FF_FFFF;
                                }
                                frame_count += 1;
                                let mean = {
                                    let sum: u64 = scratch.iter().step_by(997).map(|&p| {
                                        ((p >> 16) & 0xFF) as u64 + ((p >> 8) & 0xFF) as u64 + (p & 0xFF) as u64
                                    }).sum();
                                    let n = scratch.len().div_ceil(997).max(1) as u64;
                                    sum as f64 / (3 * n) as f64
                                };
                                if frame_count <= 3 {
                                    crate::log_info!(
                                        "dxgi frame#{frame_count} {w}x{h} fmt={} pitch={} mean={mean:.2}",
                                        desc.Format.0,
                                        mapped.RowPitch
                                    );
                                }
                                // Some hybrid-GPU / remote configurations hand back
                                // all-black frames; never poison the pump with them.
                                if mean < 0.01 {
                                    black_frames += 1;
                                    if black_frames >= 30 {
                                        crate::log_info!("dxgi capture produced only black frames; falling back to GDI");
                                        break;
                                    }
                                    let _ = dup.dupl.ReleaseFrame();
                                    continue;
                                }
                                let taken = std::mem::take(&mut scratch);
                                let frame = Arc::new(Frame {
                                    x: dup.rect.0,
                                    y: dup.rect.1,
                                    w,
                                    h,
                                    px: Arc::new(taken),
                                });
                                if let Ok(mut g) = latest.lock() {
                                    *g = Some(frame);
                                }
                            }
                        }
                    }
                    let _ = dup.dupl.ReleaseFrame();
                }
                Err(e) => {
                    if e.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAIT_TIMEOUT {
                        continue;
                    }
                    // Access lost (resolution change, lock screen, driver reset):
                    // rebuild the duplication once; if it keeps failing, die and
                    // let the callers fall back to GDI.
                    let _ = dup.dupl.ReleaseFrame();
                    if let Ok((d, _)) = create_duplication() {
                        dup = d;
                        continue;
                    }
                    break;
                }
            }
        }
    }
    alive.store(false, Ordering::Relaxed);
}
