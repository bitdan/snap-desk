//! WinRT 运行时守卫：录屏采集与 Windows OCR 在各自工作线程上调用 WinRT 前统一从这里进入 MTA。
use std::{marker::PhantomData, rc::Rc};
use windows::Win32::System::{
    Com::CoIncrementMTAUsage,
    WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};

/// 当前线程的 MTA 初始化，离开作用域时在同一线程释放；`Rc` 标记阻止守卫跨线程移动。
pub(crate) struct Runtime(PhantomData<Rc<()>>);

impl Runtime {
    pub(crate) fn enter() -> windows::core::Result<Self> {
        keep_multithreaded_apartment();
        // SAFETY: 成功后由 Drop 在同一线程配对释放；失败时不构造守卫。
        unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
        Ok(Self(PhantomData))
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: 守卫不能跨线程移动，此处与 enter 的初始化一一对应。
        unsafe { RoUninitialize() };
    }
}

/// windows-rs 在进程级缓存 WinRT 激活工厂；最后一个 MTA 线程 RoUninitialize 后套间被拆除，
/// 缓存的工厂指针随之失效，下一次调用（如另一线程上的 `IsSupported`，或再次识别文字）会访问违例。
/// 带 WebView2 的进程里有线程一直持有 MTA，不会暴露该问题；GPUI 与测试进程没有，
/// 因此首次使用时让 MTA 在进程内常驻（只增加一次引用，不随录屏或识别结束释放）。
fn keep_multithreaded_apartment() {
    static KEEP: std::sync::Once = std::sync::Once::new();
    KEEP.call_once(|| {
        // SAFETY: 只增加进程 MTA 引用计数，返回的 cookie 有意不释放。
        if let Err(e) = unsafe { CoIncrementMTAUsage() } {
            log::warn!("event=winrt.mta_keep_failed module=winrt error={e}");
        }
    });
}
