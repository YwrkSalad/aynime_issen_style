use crate::processing::region::CaptureRegion;
use anyhow::{Context, Result};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter1, IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};

/// DXGI Desktop Duplication based screen capturer.
/// Automatically re-creates the duplication session if it becomes invalid
/// (e.g. after desktop composition changes like fullscreen overlay windows).
pub struct ScreenCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    output_width: u32,
    output_height: u32,
    /// 範囲サイズの staging テクスチャ (幅, 高さ, テクスチャ)。毎フレーム作り直さないためのキャッシュ。
    staging: Option<(u32, u32, ID3D11Texture2D)>,
}

impl ScreenCapturer {
    /// Create a new screen capturer for the primary monitor.
    pub fn new() -> Result<Self> {
        let mut device = None;
        let mut context = None;

        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                7, // D3D11_SDK_VERSION
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .context("Failed to create D3D11 device")?;

        let device = device.context("D3D11 device is None")?;
        let context = context.context("D3D11 device context is None")?;

        let dxgi_device: IDXGIDevice = device.cast().context("Failed to get IDXGIDevice")?;
        let adapter: IDXGIAdapter1 = unsafe { dxgi_device.GetAdapter() }
            .context("Failed to get adapter")?
            .cast()
            .context("Failed to cast to IDXGIAdapter1")?;

        let output: IDXGIOutput = unsafe { adapter.EnumOutputs(0) }
            .context("Failed to enumerate outputs - no monitor found")?;

        let output_desc =
            unsafe { output.GetDesc() }.context("Failed to get output description")?;
        let output_width =
            (output_desc.DesktopCoordinates.right - output_desc.DesktopCoordinates.left) as u32;
        let output_height =
            (output_desc.DesktopCoordinates.bottom - output_desc.DesktopCoordinates.top) as u32;

        log::info!(
            "Screen capture target: {}x{}",
            output_width,
            output_height
        );

        let output1: IDXGIOutput1 = output
            .cast()
            .context("Failed to cast to IDXGIOutput1 - DXGI 1.2+ required")?;

        let duplication = unsafe { output1.DuplicateOutput(&device) }
            .context("Failed to create output duplication. Is another app using it?")?;

        Ok(Self {
            device,
            context,
            duplication,
            output_width,
            output_height,
            staging: None,
        })
    }

    /// Re-create the duplication session using the existing D3D11 device.
    /// Called automatically when ACCESS_LOST is detected.
    fn recreate_duplication(&mut self) -> Result<()> {
        log::info!("Re-creating DXGI output duplication session...");

        // Release old duplication
        let _ = unsafe { self.duplication.ReleaseFrame() };

        let dxgi_device: IDXGIDevice = self.device.cast().context("Failed to get IDXGIDevice")?;
        let adapter: IDXGIAdapter1 = unsafe { dxgi_device.GetAdapter() }
            .context("Failed to get adapter")?
            .cast()
            .context("Failed to cast to IDXGIAdapter1")?;

        let output: IDXGIOutput = unsafe { adapter.EnumOutputs(0) }
            .context("Failed to enumerate outputs")?;

        let output1: IDXGIOutput1 = output
            .cast()
            .context("Failed to cast to IDXGIOutput1")?;

        self.duplication = unsafe { output1.DuplicateOutput(&self.device) }
            .context("Failed to re-create output duplication")?;

        log::info!("DXGI output duplication session re-created");
        Ok(())
    }

    /// 指定範囲だけをキャプチャして RGBA で返す。
    /// 新しいフレームが `timeout_ms` 以内に来なければ `None` (画面が静止している)。
    /// ACCESS_LOST 時はセッションを自動で作り直す。
    ///
    /// GPU 上で範囲だけを staging テクスチャへコピーするので、
    /// 全画面を CPU に転送するより転送量・メモリコピーともに小さい。
    pub fn capture_region(
        &mut self,
        region: &CaptureRegion,
        timeout_ms: u32,
    ) -> Result<Option<(Vec<u8>, u32, u32)>> {
        match self.try_capture_region(region, timeout_ms) {
            Ok(result) => Ok(result),
            Err(e) => {
                let err_str = format!("{:#}", e);
                if err_str.contains("ACCESS_LOST") || err_str.contains("0x887A0026") {
                    log::warn!("DXGI ACCESS_LOST detected, re-creating session...");
                    self.recreate_duplication()?;
                    Ok(None)
                } else {
                    Err(e)
                }
            }
        }
    }

    /// 範囲サイズの staging テクスチャを (サイズが変わった時だけ) 作る
    fn staging_for(&mut self, width: u32, height: u32) -> Result<ID3D11Texture2D> {
        if let Some((w, h, tex)) = &self.staging {
            if *w == width && *h == height {
                return Ok(tex.clone());
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0u32,
        };
        let mut tex = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .context("Failed to create staging texture")?;
        let tex = tex.context("Staging texture is None")?;
        self.staging = Some((width, height, tex.clone()));
        Ok(tex)
    }

    fn try_capture_region(
        &mut self,
        region: &CaptureRegion,
        timeout_ms: u32,
    ) -> Result<Option<(Vec<u8>, u32, u32)>> {
        let region = region.clamp_to_screen(self.output_width, self.output_height);
        if region.width == 0 || region.height == 0 {
            return Ok(None);
        }

        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop_resource: Option<IDXGIResource> = None;

        let result = unsafe {
            self.duplication
                .AcquireNextFrame(timeout_ms, &mut frame_info, &mut desktop_resource)
        };

        match result {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                anyhow::bail!("DXGI_ERROR_ACCESS_LOST");
            }
            Err(e) => return Err(e).context("Failed to acquire next frame"),
            Ok(()) => {}
        }

        // 以降で失敗しても必ず ReleaseFrame する
        let copied = (|| -> Result<ID3D11Texture2D> {
            let desktop_resource = desktop_resource.context("Desktop resource is None")?;
            let desktop_texture: ID3D11Texture2D = desktop_resource
                .cast()
                .context("Failed to cast resource to texture")?;
            let staging = self.staging_for(region.width, region.height)?;
            let src_box = D3D11_BOX {
                left: region.x,
                top: region.y,
                front: 0,
                right: region.x + region.width,
                bottom: region.y + region.height,
                back: 1,
            };
            unsafe {
                self.context.CopySubresourceRegion(
                    &staging,
                    0,
                    0,
                    0,
                    0,
                    &desktop_texture,
                    0,
                    Some(&src_box),
                );
            }
            Ok(staging)
        })();
        unsafe { self.duplication.ReleaseFrame() }.context("Failed to release frame")?;
        let staging = copied?;

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .context("Failed to map staging texture")?;

        let row_pitch = mapped.RowPitch as usize;
        let row_bytes = region.width as usize * 4;
        let height = region.height as usize;
        let mut data = vec![0u8; row_bytes * height];
        let src = mapped.pData as *const u8;
        for (y, dst) in data.chunks_exact_mut(row_bytes).enumerate() {
            let row = unsafe { std::slice::from_raw_parts(src.add(y * row_pitch), row_bytes) };
            dst.copy_from_slice(row);
        }
        unsafe {
            self.context.Unmap(&staging, 0);
        }

        // BGRA -> RGBA (in-place swap はベクトル化されやすい)
        for px in data.chunks_exact_mut(4) {
            px.swap(0, 2);
        }

        Ok(Some((data, region.width, region.height)))
    }

    /// Get the screen dimensions.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.output_width, self.output_height)
    }
}

impl Drop for ScreenCapturer {
    fn drop(&mut self) {
        let _ = unsafe { self.duplication.ReleaseFrame() };
    }
}
