//! 实时贴图（Windows）：用 DWM 缩略图把源窗口的实时画面直接画进贴图窗口。
//!
//! 画面由桌面合成器（DWM）每次合成时绘制，不经过本进程：没有逐帧抓取、拷贝和纹理上传，
//! 刷新率与屏幕同步，源窗口被其他窗口挡住时也照常更新（最小化后停在最小化前的画面）。
//! 缩略图盖在贴图窗口客户区的指定矩形上，位于界面框架绘制的内容之上；贴图需要显示界面内容
//! （提示、标注、文字选区）时把它隐藏，露出下面的静态快照。复制、保存、识别要的像素另用
//! [`super::Mirror`] 抓一帧，这里只负责显示。
//!
//! 坐标均为物理像素：`dest` 相对贴图窗口客户区左上角，提交给 DWM 前换算到窗口矩形坐标；
//! 源区域取窗口可见外框（DWM 扩展边界，不含 Windows 10 起看不见的缩放边），与截图时的窗口候选一致。
use windows::{
    core::BOOL,
    Win32::{
        Foundation::{HWND, POINT, RECT},
        Graphics::Gdi::ClientToScreen,
        Graphics::Dwm::{
            DwmGetWindowAttribute, DwmRegisterThumbnail, DwmUnregisterThumbnail,
            DwmUpdateThumbnailProperties, DWMWA_EXTENDED_FRAME_BOUNDS, DWM_THUMBNAIL_PROPERTIES,
            DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
            DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
        },
        UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindow},
    },
};

/// 缩略图在贴图窗口内的显示参数；与上次相同时不重复提交给 DWM。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct View {
    /// 显示区域：相对贴图窗口左上角的物理像素 (x, y, 宽, 高)。
    pub dest: (i32, i32, i32, i32),
    /// 0–255，与贴图的不透明度一致。
    pub opacity: u8,
    pub visible: bool,
}

/// 源窗口当前状态，由贴图定时查询。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceState {
    /// 正常显示；附带可见外框的物理尺寸（宽, 高）。
    Shown(u32, u32),
    /// 已最小化：缩略图停在最小化前的画面。
    Minimized,
    /// 窗口已关闭或句柄失效。
    Closed,
}

/// 一个已注册的 DWM 缩略图。必须在创建它的界面线程上使用和释放；Drop 时注销。
pub struct Thumbnail {
    id: isize,
    /// 贴图窗口：缩略图的目标坐标以它的窗口矩形为准，需换算客户区偏移。
    dest: HWND,
    source: HWND,
    /// 上次提交的显示参数与源区域；未变化时跳过提交。
    applied: Option<(View, RECT)>,
}

impl Thumbnail {
    /// 把 `source`（截图会话识别出的窗口）注册为 `dest`（贴图窗口 HWND）上的缩略图。
    /// 注册后默认不可见，首次 [`Thumbnail::show`] 时才显示。
    pub fn new(dest: isize, source: &super::NativeWindow) -> Result<Self, String> {
        let source = HWND(source.id()? as usize as *mut _);
        if dest == 0 {
            return Err("贴图窗口句柄不可用。".into());
        }
        // SAFETY: 两个句柄都是当前存活的顶层窗口（源窗口刚由 id() 校验过）；失败时 DWM 返回错误，不产生句柄。
        let id = unsafe { DwmRegisterThumbnail(HWND(dest as *mut _), source) }.map_err(|e| e.to_string())?;
        Ok(Self { id, dest: HWND(dest as *mut _), source, applied: None })
    }

    /// 按 `view` 更新显示；源区域每次按窗口当前外框重新计算，窗口缩放后跟着变化。
    pub fn show(&mut self, view: View) -> Result<(), String> {
        let source = self.source_rect().unwrap_or_default();
        // DWM 的目标坐标相对贴图窗口的窗口矩形，而不是客户区；窗口保留了看不见的缩放边时，
        // 客户区会比窗口矩形向右下错开几像素，不补上这段偏移缩略图就会左移、盖住左侧阴影。
        let (offset_x, offset_y) = self.client_offset();
        let (x, y, width, height) = (view.dest.0 + offset_x, view.dest.1 + offset_y, view.dest.2, view.dest.3);
        let shifted = View { dest: (x, y, width, height), ..view };
        if self.applied == Some((shifted, source)) {
            return Ok(());
        }
        log::info!(
            "event=capture.live_thumbnail_placed offset={offset_x},{offset_y} dest={x},{y},{width},{height} source={},{},{},{} visible={}",
            source.left, source.top, source.right, source.bottom, view.visible
        );
        let properties = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: RECT { left: x, top: y, right: x + width.max(1), bottom: y + height.max(1) },
            rcSource: source,
            opacity: view.opacity,
            fVisible: BOOL::from(view.visible && source.right > source.left),
            // 与截图时的窗口画面一致：包含标题栏与边框。
            fSourceClientAreaOnly: BOOL::from(false),
        };
        // SAFETY: id 来自 DwmRegisterThumbnail 且尚未注销；properties 在调用期间有效。
        unsafe { DwmUpdateThumbnailProperties(self.id, &properties) }.map_err(|e| e.to_string())?;
        self.applied = Some((shifted, source));
        Ok(())
    }

    /// 贴图窗口客户区左上角相对窗口矩形左上角的偏移（物理像素）；取不到时为 0。
    fn client_offset(&self) -> (i32, i32) {
        let mut window = RECT::default();
        let mut client = POINT::default();
        // SAFETY: 只查询贴图窗口的位置，输出到本地变量。
        let ok = unsafe { GetWindowRect(self.dest, &mut window).is_ok() && ClientToScreen(self.dest, &mut client).as_bool() };
        if ok {
            (client.x - window.left, client.y - window.top)
        } else {
            (0, 0)
        }
    }

    /// 源窗口的状态与可见外框尺寸。
    pub fn state(&self) -> SourceState {
        // SAFETY: 只查询窗口属性，句柄失效时 IsWindow 返回假。
        if !unsafe { IsWindow(Some(self.source)) }.as_bool() {
            return SourceState::Closed;
        }
        if unsafe { IsIconic(self.source) }.as_bool() {
            return SourceState::Minimized;
        }
        match self.frame() {
            Some(frame) => SourceState::Shown((frame.right - frame.left) as u32, (frame.bottom - frame.top) as u32),
            None => SourceState::Closed,
        }
    }

    /// 窗口可见外框（屏幕物理像素）；取不到扩展边界时退回窗口矩形。
    fn frame(&self) -> Option<RECT> {
        let mut frame = RECT::default();
        // SAFETY: 输出缓冲为一个 RECT，大小与属性要求一致。
        let extended = unsafe {
            DwmGetWindowAttribute(
                self.source,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut frame as *mut RECT as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
        };
        if extended.is_err() {
            unsafe { GetWindowRect(self.source, &mut frame) }.ok()?;
        }
        (frame.right > frame.left && frame.bottom > frame.top).then_some(frame)
    }

    /// 缩略图的源区域：可见外框相对窗口矩形左上角的位置。DWM 的源坐标以窗口矩形为准，
    /// 它比可见外框多出几像素看不见的缩放边，不裁掉的话贴图四周会多一圈透明边。
    fn source_rect(&self) -> Option<RECT> {
        let frame = self.frame()?;
        let mut window = RECT::default();
        // SAFETY: 输出到本地 RECT。
        unsafe { GetWindowRect(self.source, &mut window) }.ok()?;
        Some(RECT {
            left: frame.left - window.left,
            top: frame.top - window.top,
            right: frame.right - window.left,
            bottom: frame.bottom - window.top,
        })
    }
}

impl Drop for Thumbnail {
    fn drop(&mut self) {
        // SAFETY: id 只注销一次；贴图窗口已销毁时 DWM 已自动清理，返回的错误可以忽略。
        let _ = unsafe { DwmUnregisterThumbnail(self.id) };
    }
}
