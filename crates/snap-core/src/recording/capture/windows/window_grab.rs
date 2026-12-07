//! 画中画的 WGC 抓图，两种来源：
//! - 单个窗口：PrintWindow 对硬件加速的全屏画面（视频播放器、游戏、UWP 等）常常只给黑图，
//!   这时改用 Windows Graphics Capture 取窗口在桌面合成后的画面；
//! - 屏幕区域：采集区域所在的整块显示器，复制时只取区域那一块（区域画中画逐帧取）。
//!   贴图窗口自己设为不进入采集（WDA_EXCLUDEFROMCAPTURE），否则会把自己一层层套进画面里。
//!
//! 会话可以长期保留，也可以只取一帧；不录光标，调用方需要时自己画。
use super::{capture_item, error, keep_multithreaded_apartment, NativeSource, Runtime};
use image::RgbaImage;
use std::time::{Duration, Instant};
use windows::{
    core::Interface,
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HMODULE, POINT, RECT},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, IDXGIDevice},
            Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONULL},
        },
        System::WinRT::Direct3D11::*,
    },
};

/// 一个窗口的抓图会话。WGC 只在画面变化时送新帧，没有新帧时沿用上一帧。
pub struct WindowGrabber {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    direct: IDirect3DDevice,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    staging: Option<(ID3D11Texture2D, (u32, u32))>,
    last: Option<RgbaImage>,
    /// 屏幕区域来源：区域在显示器画面里的位置与尺寸（物理像素）；窗口来源为 None，取整个可见部分。
    crop: Option<(u32, u32, u32, u32)>,
}

// SAFETY: 帧池为自由线程模式，WGC 对象均为 agile；D3D11 设备本身线程安全，
// 立即上下文只在 `&mut self` 的方法里使用，同一时刻只有一个线程访问。
unsafe impl Send for WindowGrabber {}

impl WindowGrabber {
    pub fn new(id: u32, pid: u32) -> Result<Self, String> {
        let _dpi = crate::capture::PhysicalDpi::enter()?;
        Self::start(NativeSource::Window { id, pid }, None)
    }

    /// 屏幕区域（全局物理像素）。区域必须整个落在一块显示器内：WGC 一次只采集一块显示器。
    pub fn region(x: i32, y: i32, width: u32, height: u32) -> Result<Self, String> {
        let _dpi = crate::capture::PhysicalDpi::enter()?;
        if width < 2 || height < 2 {
            return Err("画中画区域太小。".into());
        }
        let monitor = monitor_rect(x, y)?;
        let (right, bottom) = (i64::from(x) + i64::from(width), i64::from(y) + i64::from(height));
        if right > i64::from(monitor.right) || bottom > i64::from(monitor.bottom) {
            return Err("画中画区域不能跨显示器。".into());
        }
        let crop = ((x - monitor.left) as u32, (y - monitor.top) as u32, width, height);
        Self::start(NativeSource::Monitor { x, y }, Some(crop))
    }

    fn start(source: NativeSource, crop: Option<(u32, u32, u32, u32)>) -> Result<Self, String> {
        keep_multithreaded_apartment();
        let _runtime = Runtime::new()?;
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(error)?;
            let device: ID3D11Device = device.ok_or("无法创建 D3D11 设备。")?;
            let context = context.ok_or("无法创建 D3D11 上下文。")?;
            let dxgi: IDXGIDevice = device.cast().map_err(error)?;
            let direct: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).map_err(error)?.cast().map_err(error)?;
            let item = capture_item(source)?;
            let pool_size = item.Size().map_err(error)?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&direct, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, pool_size)
                .map_err(error)?;
            let session = pool.CreateCaptureSession(&item).map_err(error)?;
            let _ = session.SetIsCursorCaptureEnabled(false);
            // Windows 11 起可以去掉黄色采集边框；Windows 10 没有这个属性，忽略失败。
            let _ = session.SetIsBorderRequired(false);
            session.StartCapture().map_err(error)?;
            Ok(Self { device, context, direct, item, pool, session, pool_size, staging: None, last: None, crop })
        }
    }

    /// 取最新画面（窗口可见部分，RGBA 不透明）。首帧最多等 `wait`；之后没有新帧时返回上一帧。
    pub fn frame(&mut self, wait: Duration) -> Result<RgbaImage, String> {
        let _runtime = Runtime::new()?;
        let deadline = Instant::now() + wait;
        loop {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    let copied = self.copy(&frame);
                    let _ = frame.Close();
                    let image = copied?;
                    self.last = Some(image.clone());
                    return Ok(image);
                }
                // 空帧（S_OK 的空对象）：画面暂未变化。
                Err(e) if e.code().0 == 0 => {}
                Err(e) => return Err(error(e)),
            }
            if let Some(last) = &self.last {
                return Ok(last.clone());
            }
            if Instant::now() >= deadline {
                return Err("窗口画面读取超时，请使用区域截图。".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn copy(&mut self, frame: &Direct3D11CaptureFrame) -> Result<RgbaImage, String> {
        // 窗口尺寸变了：按新尺寸重建帧池，下一帧起就是完整画面。
        let size = self.item.Size().map_err(error)?;
        if size != self.pool_size {
            self.pool.Recreate(&self.direct, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size).map_err(error)?;
            self.pool_size = size;
        }
        let content = frame.ContentSize().map_err(error)?;
        let surface = frame.Surface().map_err(error)?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(error)?;
        unsafe {
            let texture: ID3D11Texture2D = access.GetInterface().map_err(error)?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let full = ((content.Width.max(0) as u32).min(desc.Width), (content.Height.max(0) as u32).min(desc.Height));
            // 区域来源只复制区域那一块；显示器分辨率变小后区域超出画面时收进画面内。
            let (left, top, width, height) = match self.crop {
                Some((x, y, w, h)) => {
                    let (x, y) = (x.min(full.0), y.min(full.1));
                    (x, y, w.min(full.0 - x), h.min(full.1 - y))
                }
                None => (0, 0, full.0, full.1),
            };
            if width < 2 || height < 2 {
                return Err("窗口画面尺寸无效。".into());
            }
            if self.staging.as_ref().map(|(_, s)| *s) != Some((width, height)) {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    ..Default::default()
                };
                let mut staging = None;
                self.device.CreateTexture2D(&desc, None, Some(&mut staging)).map_err(error)?;
                self.staging = Some((staging.ok_or("无法创建窗口画面缓冲。")?, (width, height)));
            }
            let (staging, _) = self.staging.as_ref().expect("staging");
            let region = D3D11_BOX { left, top, front: 0, right: left + width, bottom: top + height, back: 1 };
            self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(error)?;
            let mut image = RgbaImage::new(width, height);
            for (y, row) in image.chunks_exact_mut(width as usize * 4).enumerate() {
                let source = std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), width as usize * 4);
                for (to, from) in row.chunks_exact_mut(4).zip(source.chunks_exact(4)) {
                    to.copy_from_slice(&[from[2], from[1], from[0], 255]);
                }
            }
            self.context.Unmap(staging, 0);
            crate::recording::stats::COPIES.gpu_readback(image.len());
            Ok(image)
        }
    }
}

impl Drop for WindowGrabber {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// 包含 (x, y) 的显示器在虚拟桌面上的物理像素矩形（调用方已进入物理 DPI 模式）。
fn monitor_rect(x: i32, y: i32) -> Result<RECT, String> {
    // SAFETY: 只查询显示器信息；MONITORINFO 按要求先填好 cbSize。
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
        if monitor.0.is_null() {
            return Err("画中画区域所在的显示器已移除。".into());
        }
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return Err("无法读取显示器信息。".into());
        }
        Ok(info.rcMonitor)
    }
}
