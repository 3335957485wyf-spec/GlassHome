//! Minimal D3D11 plumbing shared by the GPU glass path: one device on the
//! adapter that drives the desktop, a fullscreen-triangle pass helper,
//! render targets with cached views and synchronous readback.
//!
//! Everything except the desktop-duplication thread runs on the UI thread.
//! The immediate context is put under multi-thread protection so the
//! duplication thread can copy frames into the desktop mirror while the UI
//! thread renders.

use std::ffi::{c_void, CString};

use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DInclude, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D::Fxc::{
    D3DCompile, D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory2};

pub const BGRA: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
pub const RGBA16F: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
pub const RGBA32F: DXGI_FORMAT = DXGI_FORMAT_R32G32B32A32_FLOAT;

/// Number of pixel-shader texture slots every draw sets (unused slots are
/// cleared, so no view stays bound between passes).
pub const SRV_SLOTS: usize = 7;

/// Fullscreen triangle from the vertex id: no vertex buffer, no input layout.
const VS_SRC: &str = r#"
struct VsOut { float4 pos : SV_Position; };
VsOut VS(uint id : SV_VertexID) {
    VsOut o;
    float2 uv = float2(float((id << 1) & 2), float(id & 2));
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}
"#;

/// The adapter + output that actually drives the primary desktop.
pub struct DesktopOutput {
    pub adapter: IDXGIAdapter1,
    /// Origin and size in virtual-screen px.
    pub rect: (i32, i32, usize, usize),
    pub name: String,
    /// Desktop outputs attached anywhere in the system (all adapters).
    pub attached: usize,
}

/// Picks the output containing the primary monitor together with the adapter
/// that enumerates it (the adapter a D3D11 device must live on to duplicate
/// the desktop on hybrid-graphics machines).
pub fn pick_desktop_output() -> Result<DesktopOutput, String> {
    unsafe {
        let factory: IDXGIFactory2 =
            CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
        let mut chosen: Option<(IDXGIAdapter1, RECT, String)> = None;
        let mut attached = 0usize;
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
                oi += 1;
                let Ok(desc) = output.GetDesc() else { continue };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                attached += 1;
                let r = desc.DesktopCoordinates;
                let primary = r.left <= 0 && r.top <= 0 && r.right > 0 && r.bottom > 0;
                if chosen.is_none() || primary {
                    chosen = Some((ad.clone(), r, aname.clone()));
                    if primary {
                        break;
                    }
                }
            }
        }
        let (adapter, r, name) =
            chosen.ok_or_else(|| "no attached desktop output".to_string())?;
        Ok(DesktopOutput {
            adapter,
            rect: (
                r.left,
                r.top,
                (r.right - r.left).max(1) as usize,
                (r.bottom - r.top).max(1) as usize,
            ),
            name,
            attached,
        })
    }
}

/// A default-usage texture plus (optionally) its render-target and
/// shader-resource views.
pub struct Rt {
    pub tex: ID3D11Texture2D,
    srv: Option<ID3D11ShaderResourceView>,
    rtv: Option<ID3D11RenderTargetView>,
    pub w: u32,
    pub h: u32,
    pub format: DXGI_FORMAT,
}

impl Rt {
    pub fn new(
        dev: &ID3D11Device,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        rt: bool,
        srv: bool,
    ) -> Result<Self, String> {
        let w = w.max(1);
        let h = h.max(1);
        unsafe {
            let mut bind = 0u32;
            if rt {
                bind |= D3D11_BIND_RENDER_TARGET.0 as u32;
            }
            if srv {
                bind |= D3D11_BIND_SHADER_RESOURCE.0 as u32;
            }
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex: Option<ID3D11Texture2D> = None;
            dev.CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| format!("CreateTexture2D: {e}"))?;
            let tex = tex.ok_or("CreateTexture2D returned nothing")?;
            let rtv = if rt {
                let mut v: Option<ID3D11RenderTargetView> = None;
                dev.CreateRenderTargetView(&tex, None, Some(&mut v))
                    .map_err(|e| format!("CreateRenderTargetView: {e}"))?;
                v
            } else {
                None
            };
            let srv = if srv {
                let mut v: Option<ID3D11ShaderResourceView> = None;
                dev.CreateShaderResourceView(&tex, None, Some(&mut v))
                    .map_err(|e| format!("CreateShaderResourceView: {e}"))?;
                v
            } else {
                None
            };
            Ok(Self {
                tex,
                srv,
                rtv,
                w,
                h,
                format,
            })
        }
    }

    pub fn srv(&self) -> &ID3D11ShaderResourceView {
        self.srv.as_ref().expect("Rt without shader-resource view")
    }

    pub fn rtv(&self) -> &ID3D11RenderTargetView {
        self.rtv.as_ref().expect("Rt without render-target view")
    }

    /// Recreates the texture when the size or format differs.
    pub fn ensure(&mut self, dev: &ID3D11Device, w: u32, h: u32, format: DXGI_FORMAT) -> Result<(), String> {
        if self.w == w.max(1) && self.h == h.max(1) && self.format == format {
            return Ok(());
        }
        let rt = self.rtv.is_some();
        let srv = self.srv.is_some();
        *self = Rt::new(dev, w, h, format, rt, srv)?;
        Ok(())
    }

    /// Uploads tightly packed bytes (one row = `pitch` bytes).
    pub fn upload(&self, ctx: &ID3D11DeviceContext, bytes: &[u8], pitch: usize) {
        unsafe {
            ctx.UpdateSubresource(
                &self.tex,
                0,
                None,
                bytes.as_ptr() as *const c_void,
                pitch as u32,
                0,
            );
        }
    }
}

/// One fullscreen-triangle draw.
pub struct Draw<'a> {
    pub ps: &'a ID3D11PixelShader,
    pub rts: Vec<Option<ID3D11RenderTargetView>>,
    pub srvs: [Option<ID3D11ShaderResourceView>; SRV_SLOTS],
    /// false: point sampling, true: linear sampling.
    pub linear: bool,
    pub cb: Option<&'a ID3D11Buffer>,
    /// true: source-over blending of a premultiplied source.
    pub blend: bool,
    pub w: u32,
    pub h: u32,
    /// Top-left of the viewport inside the render target (sub-rect draws).
    pub vx: f32,
    pub vy: f32,
}

impl<'a> Draw<'a> {
    pub fn new(ps: &'a ID3D11PixelShader, w: u32, h: u32) -> Self {
        Self {
            ps,
            rts: Vec::new(),
            srvs: Default::default(),
            linear: false,
            cb: None,
            blend: false,
            w,
            h,
            vx: 0.0,
            vy: 0.0,
        }
    }

    pub fn at(mut self, vx: f32, vy: f32) -> Self {
        self.vx = vx;
        self.vy = vy;
        self
    }

    pub fn with_cb(mut self, cb: &'a ID3D11Buffer) -> Self {
        self.cb = Some(cb);
        self
    }

    pub fn filtered(mut self, linear: bool) -> Self {
        self.linear = linear;
        self
    }

    pub fn over(mut self, blend: bool) -> Self {
        self.blend = blend;
        self
    }

    pub fn rt(mut self, rtv: &'a ID3D11RenderTargetView) -> Self {
        self.rts.push(Some(rtv.clone()));
        self
    }

    pub fn srv(mut self, slot: usize, srv: &ID3D11ShaderResourceView) -> Self {
        self.srvs[slot] = Some(srv.clone());
        self
    }
}

pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub factory: IDXGIFactory2,
    /// The duplicated output: origin and size in virtual-screen px.
    pub out: (i32, i32, usize, usize),
    /// Desktop outputs attached in the system, this one included.
    pub outputs: usize,
    pub adapter: String,
    pub point: ID3D11SamplerState,
    pub linear: ID3D11SamplerState,
    pub premul: ID3D11BlendState,
    staging: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT)>,
}

impl Gpu {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let desk = pick_desktop_output()?;
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            let levels = [D3D_FEATURE_LEVEL_11_0];
            let ad: windows::Win32::Graphics::Dxgi::IDXGIAdapter = desk
                .adapter
                .cast()
                .map_err(|e| format!("IDXGIAdapter cast: {e}"))?;
            D3D11CreateDevice(
                Some(&ad),
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut D3D_FEATURE_LEVEL::default()),
                Some(&mut ctx),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let device = device.ok_or("D3D11CreateDevice returned no device")?;
            let ctx = ctx.ok_or("D3D11CreateDevice returned no context")?;
            let factory: IDXGIFactory2 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
            let vs = compile(VS_SRC, "VS", "vs_5_0")?;
            let vs_bytes = blob_bytes(&vs);
            let mut vs_obj: Option<ID3D11VertexShader> = None;
            device
                .CreateVertexShader(vs_bytes, None, Some(&mut vs_obj))
                .map_err(|e| format!("CreateVertexShader: {e}"))?;
            let vs = vs_obj.ok_or_else(|| "CreateVertexShader returned nothing".to_string())?;
            let make_sampler = |filter: D3D11_FILTER| -> Result<ID3D11SamplerState, String> {
                let desc = D3D11_SAMPLER_DESC {
                    Filter: filter,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MipLODBias: 0.0,
                    MaxAnisotropy: 1,
                    ComparisonFunc: D3D11_COMPARISON_NEVER,
                    BorderColor: [0.0; 4],
                    MinLOD: 0.0,
                    MaxLOD: 0.0,
                };
                let mut s: Option<ID3D11SamplerState> = None;
                device
                    .CreateSamplerState(&desc, Some(&mut s))
                    .map_err(|e| format!("CreateSamplerState: {e}"))?;
                s.ok_or_else(|| "CreateSamplerState returned nothing".to_string())
            };
            let point = make_sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?;
            let linear = make_sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR)?;
            let target = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let blend = D3D11_BLEND_DESC {
                AlphaToCoverageEnable: false.into(),
                IndependentBlendEnable: false.into(),
                RenderTarget: [target; 8],
            };
            let mut premul: Option<ID3D11BlendState> = None;
            device
                .CreateBlendState(&blend, Some(&mut premul))
                .map_err(|e| format!("CreateBlendState: {e}"))?;
            let premul = premul.ok_or_else(|| "CreateBlendState returned nothing".to_string())?;
            // The context keeps the vertex shader bound from here on.
            ctx.VSSetShader(&vs, None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            Ok(Self {
                device,
                ctx,
                factory,
                out: desk.rect,
                outputs: desk.attached,
                adapter: desk.name,
                point,
                linear,
                premul,
                staging: None,
            })
        }
    }

    pub fn compile_ps(&self, src: &str, entry: &str) -> Result<ID3D11PixelShader, String> {
        unsafe {
            let blob = compile(src, entry, "ps_5_0")?;
            let mut ps: Option<ID3D11PixelShader> = None;
            self.device
                .CreatePixelShader(blob_bytes(&blob), None, Some(&mut ps))
                .map_err(|e| format!("CreatePixelShader({entry}): {e}"))?;
            ps.ok_or_else(|| format!("CreatePixelShader({entry}) returned nothing"))
        }
    }

    pub fn cb<T: Copy>(&self, value: &T) -> Result<ID3D11Buffer, String> {
        let size = std::mem::size_of::<T>().max(16) as u32;
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: (size + 15) & !15,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut buf: Option<ID3D11Buffer> = None;
        unsafe {
            self.device
                .CreateBuffer(&desc, None, Some(&mut buf))
                .map_err(|e| format!("CreateBuffer: {e}"))?;
        }
        let buf = buf.ok_or_else(|| "CreateBuffer returned nothing".to_string())?;
        self.set_cb(&buf, value);
        Ok(buf)
    }

    pub fn set_cb<T: Copy>(&self, buf: &ID3D11Buffer, value: &T) {
        unsafe {
            self.ctx
                .UpdateSubresource(buf, 0, None, value as *const T as *const c_void, 0, 0);
        }
    }

    pub fn draw(&self, d: &Draw) {
        submit(
            &self.ctx,
            &self.premul,
            &self.point,
            &self.linear,
            d,
        );
    }

    pub fn copy(&self, dst: &ID3D11Texture2D, src: &ID3D11Texture2D) {
        unsafe {
            self.ctx.CopyResource(dst, src);
        }
    }

    pub fn clear(&self, rtv: &ID3D11RenderTargetView, rgba: [f32; 4]) {
        unsafe {
            self.ctx.ClearRenderTargetView(rtv, &rgba);
            self.ctx.OMSetRenderTargets(
                Some(&[None::<ID3D11RenderTargetView>]),
                None::<&ID3D11DepthStencilView>,
            );
        }
    }

    fn staging(&mut self, w: u32, h: u32, format: DXGI_FORMAT) -> Result<ID3D11Texture2D, String> {
        if let Some((t, sw, sh, sf)) = &self.staging {
            if *sw == w && *sh == h && *sf == format {
                return Ok(t.clone());
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .map_err(|e| format!("CreateTexture2D(staging): {e}"))?;
        }
        let tex = tex.ok_or_else(|| "staging texture missing".to_string())?;
        self.staging = Some((tex.clone(), w, h, format));
        Ok(tex)
    }

    /// Reads an 8-bit texture back as packed native words (one per pixel).
    /// Blocks until the copy finishes; used by the tests to check GPU results
    /// against CPU references.
    #[cfg(test)]
    pub fn read_words(
        &mut self,
        tex: &ID3D11Texture2D,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
        out: &mut Vec<u32>,
    ) -> Result<(), String> {
        let st = self.staging(w, h, format)?;
        unsafe {
            self.ctx.CopyResource(&st, tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map: {e}"))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u32;
            out.clear();
            out.resize((w * h) as usize, 0);
            for y in 0..h as usize {
                let row = base.add(y * pitch / 4);
                out[y * w as usize..(y + 1) * w as usize]
                    .copy_from_slice(std::slice::from_raw_parts(row, w as usize));
            }
            self.ctx.Unmap(&st, 0);
        }
        Ok(())
    }

    /// Reads an `RGBA32F` texture back as 4 floats per pixel.
    pub fn read_f32(
        &mut self,
        tex: &ID3D11Texture2D,
        w: u32,
        h: u32,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        let st = self.staging(w, h, RGBA32F)?;
        unsafe {
            self.ctx.CopyResource(&st, tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| format!("Map: {e}"))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const f32;
            out.clear();
            out.resize((w * h * 4) as usize, 0.0);
            let row_len = (w * 4) as usize;
            for y in 0..h as usize {
                let row = base.add(y * pitch / 4);
                out[y * row_len..(y + 1) * row_len]
                    .copy_from_slice(std::slice::from_raw_parts(row, row_len));
            }
            self.ctx.Unmap(&st, 0);
        }
        Ok(())
    }
}

/// Issues one fullscreen-triangle draw on the immediate context.
#[allow(clippy::too_many_arguments)]
pub fn submit(
    ctx: &ID3D11DeviceContext,
    premul: &ID3D11BlendState,
    point: &ID3D11SamplerState,
    linear: &ID3D11SamplerState,
    d: &Draw,
) {
    unsafe {
        match d.blend {
            true => ctx.OMSetBlendState(premul, None, 0xFFFF_FFFF),
            false => ctx.OMSetBlendState(None::<&ID3D11BlendState>, None, 0xFFFF_FFFF),
        }
        ctx.OMSetRenderTargets(Some(&d.rts), None::<&ID3D11DepthStencilView>);
        let vp = D3D11_VIEWPORT {
            TopLeftX: d.vx,
            TopLeftY: d.vy,
            Width: d.w as f32,
            Height: d.h as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        ctx.RSSetViewports(Some(&[vp]));
        ctx.PSSetShader(d.ps, None);
        ctx.PSSetShaderResources(0, Some(&d.srvs));
        let samplers = [Some(point.clone()), Some(linear.clone())];
        ctx.PSSetSamplers(0, Some(&samplers));
        match d.cb {
            Some(cb) => ctx.PSSetConstantBuffers(0, Some(&[Some(cb.clone())])),
            None => ctx.PSSetConstantBuffers(0, Some(&[None::<ID3D11Buffer>])),
        }
        ctx.Draw(3, 0);
        // Never leave views bound: the next pass may render into them.
        ctx.OMSetRenderTargets(
            Some(&[None::<ID3D11RenderTargetView>]),
            None::<&ID3D11DepthStencilView>,
        );
    }
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()) }
}

/// Compiles HLSL from a UTF-8 source string.
pub fn compile(src: &str, entry: &str, target: &str) -> Result<ID3DBlob, String> {
    let entry = CString::new(entry).map_err(|_| "shader entry name".to_string())?;
    let target = CString::new(target).map_err(|_| "shader target".to_string())?;
    unsafe {
        let mut code: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
        let hr = D3DCompile(
            src.as_ptr() as *const c_void,
            src.len(),
            PCSTR::null(),
            None,
            None::<&ID3DInclude>,
            PCSTR(entry.as_ptr() as *const u8),
            PCSTR(target.as_ptr() as *const u8),
            D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut err),
        );
        if hr.is_err() {
            let text = err
                .as_ref()
                .map(|e| String::from_utf8_lossy(blob_bytes(e)).into_owned())
                .unwrap_or_default();
            return Err(format!("D3DCompile({}): {text}", entry.to_string_lossy()));
        }
        code.ok_or_else(|| format!("D3DCompile({}) produced no code", entry.to_string_lossy()))
    }
}
