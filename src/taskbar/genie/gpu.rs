//! One analytic fold per frame. The dock never waits on the GPU.
use super::{Popup, RectI, SERIAL, source::Image};
use std::sync::{Mutex, atomic::Ordering};
use std::time::Instant;
use windows::core::{Error, Interface, PCSTR, Result, s, w};
use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Fxc::D3DCompile};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice, IDCompositionDevice};
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::*;

struct Engine {
    dev: ID3D11Device,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    constants: ID3D11Buffer,
}

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

pub(super) fn warm() {
    let _ = std::thread::Builder::new().name("dock shader".into()).spawn(|| {
        if let Ok(mut slot) = ENGINE.lock() && slot.is_none() {
            *slot = Engine::new().ok();
        }
    });
}

fn shader(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let source = include_bytes!("fold.hlsl");
    let mut blob = None;
    unsafe {
        D3DCompile(source.as_ptr().cast(), source.len(), None, None, None, entry, target,
                   0, 0, &mut blob, None)?;
        let code = blob.ok_or_else(|| Error::from_hresult(E_FAIL))?;
        Ok(std::slice::from_raw_parts(code.GetBufferPointer().cast(), code.GetBufferSize()).to_vec())
    }
}

impl Engine {
    fn new() -> Result<Self> {
        // An independent immediate context keeps animation work off the UI device.
        let dev = crate::render::device::create_d3d()?;
        let (mut vs, mut ps, mut sampler, mut constants) = (None, None, None, None);
        unsafe {
            dev.CreateVertexShader(&shader(s!("vertex"), s!("vs_4_0"))?, None, Some(&mut vs))?;
            dev.CreatePixelShader(&shader(s!("pixel"), s!("ps_4_0"))?, None, Some(&mut ps))?;
            dev.CreateSamplerState(&D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_ANISOTROPIC,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, MaxAnisotropy: 4,
                ComparisonFunc: D3D11_COMPARISON_NEVER, MaxLOD: f32::MAX, ..Default::default()
            }, Some(&mut sampler))?;
            dev.CreateBuffer(&D3D11_BUFFER_DESC {
                ByteWidth: 48, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default()
            }, None, Some(&mut constants))?;
        }
        let missing = || Error::from_hresult(E_FAIL);
        Ok(Self { dev, vs: vs.ok_or_else(missing)?, ps: ps.ok_or_else(missing)?,
                  sampler: sampler.ok_or_else(missing)?, constants: constants.ok_or_else(missing)? })
    }

    fn texture(&self, ctx: &ID3D11DeviceContext, pic: &Image) -> Result<ID3D11ShaderResourceView> {
        let mut texture = None;
        let mut srv = None;
        unsafe {
            self.dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                Width: pic.w as u32, Height: pic.h as u32, MipLevels: 0, ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
                MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32, ..Default::default()
            }, None, Some(&mut texture))?;
            let tex = texture.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            ctx.UpdateSubresource(&tex, 0, None, pic.px.as_ptr().cast(), (pic.w*4) as u32, 0);
            self.dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            let view = srv.ok_or_else(|| Error::from_hresult(E_FAIL))?;
            ctx.GenerateMips(&view);
            Ok(view)
        }
    }
}

struct Wait(HANDLE);
impl Drop for Wait {
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}

struct Context(ID3D11DeviceContext);
impl Drop for Context {
    fn drop(&mut self) { unsafe { self.0.ClearState(); self.0.Flush(); } }
}

#[cfg(test)]
pub(super) fn animate(pic: Option<&Image>, icon: RectI, end: RectI, opening: bool, pace: f32, id: u64) -> Result<()> {
    present(pic, icon, end, opening, pace, id, &mut || None)
}

pub(super) fn present(pic: Option<&Image>, icon: RectI, end: RectI, opening: bool, pace: f32, id: u64, restore: &mut dyn FnMut() -> Option<isize>) -> Result<()> {
    let mut guard = ENGINE.lock().map_err(|_| Error::from_hresult(E_FAIL))?;
    if SERIAL.load(Ordering::Relaxed) != id { return Ok(()); }
    if guard.as_ref().is_some_and(|e| unsafe { e.dev.GetDeviceRemovedReason() }.is_err()) {
        *guard = None;
    }
    if guard.is_none() { *guard = Some(Engine::new()?); }
    let engine = guard.as_ref().ok_or_else(|| Error::from_hresult(E_FAIL))?;
    let dev = &engine.dev;
    let x = icon.left.min(end.left)-2;
    let y = end.top-2;
    let width = icon.right.max(end.right)-x+2;
    let height = icon.bottom.max(end.bottom)-y+2;
    let flags = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
    unsafe {
        let popup = Popup(CreateWindowExW(flags, w!("STATIC"), w!(""), WS_POPUP,
                         x, y, width, height, None, None, None, None)?);
        let dx: IDXGIDevice = dev.cast()?;
        let factory: IDXGIFactory2 = dx.GetAdapter()?.GetParent()?;
        let chain: IDXGISwapChain2 = factory.CreateSwapChainForComposition(dev, &DXGI_SWAP_CHAIN_DESC1 {
            Width: width as u32, Height: height as u32, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 2, Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32, ..Default::default()
        }, None)?.cast()?;
        chain.SetMaximumFrameLatency(1)?;
        let handle = chain.GetFrameLatencyWaitableObject();
        if handle.is_invalid() { return Err(Error::from_hresult(E_FAIL)); }
        let wait = Wait(handle);
        let comp: IDCompositionDevice = DCompositionCreateDevice(&dx)?;
        let target = comp.CreateTargetForHwnd(popup.0, true)?;
        let visual = comp.CreateVisual()?;
        visual.SetContent(&chain)?;
        target.SetRoot(&visual)?;
        comp.Commit()?;
        let back: ID3D11Texture2D = chain.GetBuffer(0)?;
        let mut rtv = None;
        dev.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
        let context = Context(dev.GetImmediateContext()?);
        let ctx = &context.0;
        let srv = pic.map(|p| engine.texture(ctx, p)).transpose()?;
        ctx.VSSetShader(&engine.vs, None);
        ctx.PSSetShader(&engine.ps, None);
        ctx.PSSetSamplers(0, Some(&[Some(engine.sampler.clone())]));
        ctx.PSSetConstantBuffers(0, Some(&[Some(engine.constants.clone())]));
        ctx.PSSetShaderResources(0, Some(&[srv]));
        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
            Width: width as f32, Height: height as f32, MaxDepth: 1., ..Default::default()
        }]));
        let mut data = [0f32; 12];
        for (dest, r) in data[..8].chunks_exact_mut(4).zip([icon, end]) {
            dest.copy_from_slice(&[(r.left-x) as f32, (r.top-y) as f32, (r.right-x) as f32, (r.bottom-y) as f32]);
        }
        data[9] = if pic.is_none() { 1. } else { 0. };
        data[10] = 1.;
        let duration = if opening { 0.36 } else { 0.29 } * pace;
        let start = Instant::now();
        let mut shown = false;
        let mut started = false;
        let mut target_window = None;
        #[cfg(test)]
        let mut stamps = Vec::new();
        #[cfg(test)]
        let mut checked = false;
        #[cfg(test)]
        static READ: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        loop {
            if WaitForSingleObject(wait.0, 100) != WAIT_OBJECT_0 { return Err(Error::from_hresult(E_FAIL)); }
            if SERIAL.load(Ordering::Relaxed) != id { break; }
            let clock = (start.elapsed().as_secs_f32()/duration).min(1.);
            data[8] = if opening { clock } else { 1.-clock };
            ctx.UpdateSubresource(&engine.constants, 0, None, data.as_ptr().cast(), 0, 0);
            ctx.OMSetRenderTargets(Some(std::slice::from_ref(&rtv)), None);
            ctx.Draw(3, 0);
            #[cfg(test)]
            if pic.is_some() && !checked && clock >= 0.5 && !READ.swap(true, Ordering::Relaxed) {
                check_edge(dev, ctx, &back, width as u32, height as u32)?;
                checked = true;
            }
            chain.Present(1, DXGI_PRESENT(0)).ok()?;
            if !shown { let _ = ShowWindow(popup.0, SW_SHOWNOACTIVATE); shown = true; }
            #[cfg(test)]
            stamps.push(start.elapsed().as_micros());
            // Start Windows underneath the nearly full preview. Keep the
            // swap chain alive until the restored client has reached DWM.
            if opening && pic.is_some() && !started && clock >= 0.94 {
                started = true;
                target_window = restore();
            }
            if clock >= 1. { break; }
        }
        if let Some(raw) = target_window {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::Graphics::Dwm::DwmFlush;
            let hwnd = HWND(raw as *mut _);
            let hold = Instant::now();
            let mut ready = None;
            while hold.elapsed().as_millis() < 260 && SERIAL.load(Ordering::Relaxed) == id {
                if !IsWindow(Some(hwnd)).as_bool() { break; }
                if !IsIconic(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool() {
                    let since = ready.get_or_insert_with(Instant::now);
                    if since.elapsed().as_millis() >= 150 { break; }
                } else if ready.is_some() { break; }
                DwmFlush()?;
            }
            let fade = Instant::now();
            while SERIAL.load(Ordering::Relaxed) == id {
                if WaitForSingleObject(wait.0, 60) != WAIT_OBJECT_0 { break; }
                let p = (fade.elapsed().as_secs_f32() / 0.055).min(1.);
                data[10] = 1. - super::smooth(p);
                ctx.UpdateSubresource(&engine.constants, 0, None, data.as_ptr().cast(), 0, 0);
                ctx.OMSetRenderTargets(Some(std::slice::from_ref(&rtv)), None);
                ctx.Draw(3, 0);
                chain.Present(1, DXGI_PRESENT(0)).ok()?;
                if p >= 1. { break; }
            }
        }
        #[cfg(test)]
        println!("GPU {} frames in {} us, max interval {} us", stamps.len(), start.elapsed().as_micros(),
            stamps.windows(2).map(|a| a[1]-a[0]).max().unwrap_or(0));
    }
    Ok(())
}

// Read back only the generated test pattern. Confirm actual subpixel edge
// coverage and a narrow foot rather than relying on successful API calls.
#[cfg(test)]
fn check_edge(dev: &ID3D11Device, ctx: &ID3D11DeviceContext, back: &ID3D11Texture2D, w: u32, h: u32) -> Result<()> {
    unsafe {
        let mut copy = None;
        dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
            Width: w, Height: h, MipLevels: 1, ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM, Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
        }, None, Some(&mut copy))?;
        let copy = copy.ok_or_else(|| Error::from_hresult(E_FAIL))?;
        ctx.CopyResource(&copy, back);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let mut partial = 0;
        let mut widths = Vec::new();
        for row in 0..h {
            let bytes = mapped.pData.cast::<u8>().add((row*mapped.RowPitch) as usize);
            let pixels = std::slice::from_raw_parts(bytes, w as usize*4);
            let mut solid = 0;
            for px in pixels.chunks_exact(4) {
                if px[3] == 255 { solid += 1; }
                else if px[3] > 0 { partial += 1; }
            }
            if solid > 0 { widths.push(solid); }
        }
        ctx.Unmap(&copy, 0);
        assert!(partial > 100 && widths.len() > 10);
        let shoulder = widths[widths.len()/8];
        let foot = widths[widths.len()*7/8];
        println!("GPU partial-alpha pixels {partial}, shoulder {shoulder}px, foot {foot}px");
        assert!(shoulder > 3*foot);
    }
    Ok(())
}
