//! DirectComposition + D3D11 透明合成表面（复用 MyDock 验证方案）。
//! 将 cpui::Offscreen 的预乘 BGRA 帧直接提交给 DWM 合成。

use cpui::Offscreen;
use windows::Win32::Foundation::HWND as W_HWND;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_SINGLETHREADED, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2,
    IDXGISwapChain1,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::HWND;

pub struct DCompSurface {
    _device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    pub w: u32,
    pub h: u32,
}

impl DCompSurface {
    pub fn new(hwnd: HWND, w: u32, h: u32) -> Result<Self, String> {
        let w = w.max(1);
        let h = h.max(1);
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut ctx: Option<ID3D11DeviceContext> = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED;
            let mut res = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            );
            if res.is_err() {
                res = D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    Default::default(),
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut ctx),
                );
            }
            res.map_err(|e| format!("D3D11CreateDevice 失败: {e}"))?;
            let device = device.ok_or("D3D11Device 为空")?;
            let ctx = ctx.ok_or("D3D11DeviceContext 为空")?;

            let dxgi_device: IDXGIDevice = device
                .cast()
                .map_err(|e| format!("cast IDXGIDevice: {e}"))?;
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| format!("GetAdapter: {e}"))?;
            let factory: IDXGIFactory2 = adapter
                .GetParent()
                .map_err(|e| format!("GetParent IDXGIFactory2: {e}"))?;

            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain = factory
                .CreateSwapChainForComposition(&device, &desc, None)
                .map_err(|e| format!("CreateSwapChainForComposition: {e}"))?;

            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)
                .map_err(|e| format!("DCompositionCreateDevice: {e}"))?;
            let target = dcomp
                .CreateTargetForHwnd(W_HWND(hwnd as _), true)
                .map_err(|e| format!("CreateTargetForHwnd: {e}"))?;
            let visual = dcomp
                .CreateVisual()
                .map_err(|e| format!("CreateVisual: {e}"))?;
            visual
                .SetContent(&swap_chain)
                .map_err(|e| format!("SetContent: {e}"))?;
            target
                .SetRoot(&visual)
                .map_err(|e| format!("SetRoot: {e}"))?;
            dcomp.Commit().map_err(|e| format!("Commit: {e}"))?;

            Ok(Self {
                _device: device,
                ctx,
                swap_chain,
                dcomp,
                _target: target,
                _visual: visual,
                w,
                h,
            })
        }
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        let w = w.max(1);
        let h = h.max(1);
        if self.w == w && self.h == h {
            return;
        }
        unsafe {
            let res = self.swap_chain.ResizeBuffers(
                2,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            );
            if res.is_ok() {
                self.w = w;
                self.h = h;
                let _ = self.dcomp.Commit();
            } else {
                crate::log::warn(format!("SwapChain ResizeBuffers 失败: {res:?}"));
            }
        }
    }

    pub fn present(&mut self, offscreen: &Offscreen) {
        let snap = offscreen.snapshot();
        if snap.width == 0 || snap.height == 0 {
            return;
        }
        // 自动对齐 SwapChain 与 Offscreen 的实际像素尺寸，避免 Win10/Win11 非整数 DPI 舍入相差 1px 导致整帧被静默丢弃
        if snap.width != self.w || snap.height != self.h {
            self.resize(snap.width, snap.height);
        }
        if snap.pixels.len() != (self.w * self.h) as usize {
            crate::log::warn(format!(
                "DCompSurface::present 尺寸不一致: snap={}x{} ({} px) vs surf={}x{}",
                snap.width,
                snap.height,
                snap.pixels.len(),
                self.w,
                self.h
            ));
            return;
        }
        unsafe {
            if let Ok(back) = self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) {
                self.ctx.UpdateSubresource(
                    &back,
                    0,
                    None,
                    snap.pixels.as_ptr() as *const _,
                    self.w * 4,
                    0,
                );
                let _ = self.swap_chain.Present(0, DXGI_PRESENT(0));
            }
        }
    }
}
