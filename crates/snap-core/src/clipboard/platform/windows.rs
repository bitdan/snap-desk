//! HWND 只在创建线程销毁。Drop 投递 WM_CLOSE 并 join，确保暂停后不再接收系统通知。
use super::super::{model::ClipboardSettings, reader::Snapshot};
use std::{
    cell::RefCell,
    sync::mpsc::{self, SyncSender},
    thread::JoinHandle,
};
use windows::{
    core::w,
    Win32::{
        Foundation::{HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::*,
            LibraryLoader::GetModuleHandleW,
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        },
        UI::WindowsAndMessaging::*,
    },
};
thread_local! { static SENDER: RefCell<Option<SyncSender<()>>> = const { RefCell::new(None) }; }
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            SENDER.with(|s| {
                if let Some(tx) = s.borrow().as_ref() {
                    let _ = tx.try_send(());
                }
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = RemoveClipboardFormatListener(hwnd);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
pub struct Watcher {
    hwnd: usize,
    worker: Option<JoinHandle<()>>,
}
impl Watcher {
    pub fn start(tx: SyncSender<()>) -> Result<Self, String> {
        let (ready, rx) = mpsc::sync_channel(1);
        let worker = std::thread::Builder::new()
            .name("clipboard-messages".into())
            .spawn(move || unsafe {
                let instance = match GetModuleHandleW(None) {
                    Ok(v) => HINSTANCE(v.0),
                    Err(_) => {
                        let _ = ready.send(Err("剪贴板监听初始化失败。".to_string()));
                        return;
                    }
                };
                let class = w!("SnapDeskClipboardHistory");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: instance,
                    lpszClassName: class,
                    ..Default::default()
                };
                if RegisterClassW(&wc) == 0 {
                    let _ = ready.send(Err("无法注册剪贴板消息窗口。".into()));
                    return;
                }
                let window = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    class,
                    w!(""),
                    WINDOW_STYLE::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(instance),
                    None,
                );
                if let Ok(hwnd) = window {
                    if AddClipboardFormatListener(hwnd).is_ok() {
                        SENDER.with(|s| *s.borrow_mut() = Some(tx));
                        let _ = ready.send(Ok(hwnd.0 as usize));
                        let mut msg = MSG::default();
                        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        let _ = RemoveClipboardFormatListener(hwnd);
                        SENDER.with(|s| *s.borrow_mut() = None);
                    } else {
                        let _ = ready.send(Err("无法监听系统剪贴板，可在历史页重试。".into()));
                    }
                    if IsWindow(Some(hwnd)).as_bool() {
                        let _ = DestroyWindow(hwnd);
                    }
                } else {
                    let _ = ready.send(Err("无法创建剪贴板消息窗口。".into()));
                }
                let _ = UnregisterClassW(class, Some(instance));
            })
            .map_err(|_| "无法启动剪贴板消息线程。")?;
        match rx.recv() {
            Ok(Ok(hwnd)) => Ok(Self {
                hwnd,
                worker: Some(worker),
            }),
            result => {
                let _ = worker.join();
                Err(result
                    .err()
                    .map(|_| "剪贴板消息线程提前结束。".into())
                    .unwrap_or_else(|| "剪贴板监听初始化失败。".into()))
            }
        }
    }
}
impl Drop for Watcher {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            );
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// 在插件分配内存前检查原生存储大小，并跳过密码管理器常用的保密标记。
pub fn snapshot(settings: &ClipboardSettings) -> Result<Option<Snapshot>, String> {
    let _guard = clipboard_win::Clipboard::new().map_err(|_| "剪贴板正在被占用，请稍后重试。")?;
    unsafe {
        for name in [
            w!("ExcludeClipboardContentFromMonitorProcessing"),
            w!("Clipboard Viewer Ignore"),
        ] {
            let format = RegisterClipboardFormatW(name);
            if format != 0 && IsClipboardFormatAvailable(format).is_ok() {
                return Ok(None);
            }
        }
        // 系统约定的“不进入剪贴板历史”标记：格式存在且值为 0 时跳过。
        let history = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
        if history != 0 && IsClipboardFormatAvailable(history).is_ok() {
            if let Ok(handle) = GetClipboardData(history) {
                let global = HGLOBAL(handle.0);
                if GlobalSize(global) >= 4 {
                    let ptr = GlobalLock(global);
                    if !ptr.is_null() {
                        let allowed = std::ptr::read_unaligned(ptr as *const u32) != 0;
                        let _ = GlobalUnlock(global);
                        if !allowed {
                            return Ok(None);
                        }
                    }
                }
            }
        }
        // 名单为空时不查询进程；有名单时按写入剪贴板的程序判断，取不到所有者则看前台窗口。
        if !settings.excluded_apps.is_empty() {
            let owner = GetClipboardOwner()
                .ok()
                .filter(|hwnd| !hwnd.0.is_null())
                .unwrap_or_else(|| GetForegroundWindow());
            if process_name(owner).is_some_and(|name| settings.excludes(&name)) {
                return Ok(None);
            }
        }
        let png = RegisterClipboardFormatW(w!("PNG"));
        // 资源管理器复制图片文件时也可能附带其他格式；CF_HDROP 优先保留文件语义。
        // 本应用附带文件的截图例外，仍记成图片。
        let own_capture = super::super::windows_image::has_capture_with_file();
        for format in [15, png, 17, 8, 13] {
            if format == 15 && own_capture {
                continue;
            }
            if format == 0 || IsClipboardFormatAvailable(format).is_err() {
                continue;
            }
            let files = format == 15;
            let image = format != 13 && !files;
            if files && !settings.save_copied_files {
                return Ok(None);
            }
            if image && !settings.save_copied_images {
                return Ok(None);
            }
            if format == 13 && !settings.save_copied_text {
                return Ok(None);
            }
            let handle = GetClipboardData(format).map_err(|_| "剪贴板格式暂不可读。")?;
            let size = GlobalSize(windows::Win32::Foundation::HGLOBAL(handle.0));
            let limit = if files {
                super::super::files::MAX_BYTES
            } else if image {
                64 * 1024 * 1024
            } else {
                (settings.max_text_bytes as usize) * 2 + 2
            };
            if size > limit {
                return Err("剪贴板内容超过单项大小限制，未记录。".into());
            }
            let global = HGLOBAL(handle.0);
            let ptr = GlobalLock(global);
            if ptr.is_null() {
                return Err("剪贴板内存不可读。".into());
            }
            if image {
                // 先查看固定长度的 PNG/DIB 头，再让插件解码；压缩文件小不代表像素少。
                let header = std::slice::from_raw_parts(ptr as *const u8, size.min(40));
                let dimensions = image_dimensions(header, format == png);
                let (width, height) = match dimensions {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = GlobalUnlock(global);
                        return Err(e);
                    }
                };
                if width == 0
                    || height == 0
                    || u64::from(width) * u64::from(height) > u64::from(settings.max_image_pixels)
                {
                    let _ = GlobalUnlock(global);
                    return Err("图片超过历史像素限制，未记录。".into());
                }
            }
            let bytes = std::slice::from_raw_parts(ptr as *const u8, size).to_vec();
            let _ = GlobalUnlock(global);
            return Ok(Some(if files {
                Snapshot::Files(bytes)
            } else if !image {
                Snapshot::Text(bytes)
            } else if format == png {
                Snapshot::Png(bytes)
            } else {
                Snapshot::Dib(bytes)
            }));
        }
    }
    Ok(None)
}

/// 窗口所属进程的可执行文件名（不含目录）；无权限或窗口已销毁时返回 None。
fn process_name(hwnd: HWND) -> Option<String> {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
    };
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        // 缓冲区按 UTF-16 码元计；len 传入容量，返回实际长度（不含结尾 0）。
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        result.ok()?;
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        path.rsplit(['\\', '/']).next().map(str::to_string)
    }
}

/// 唤出剪贴板窗口前的前台窗口；属于本程序（主窗口、贴图等）或没有前台窗口时返回 0。
/// HWND 转为纯数值保存，使用前由 `activate` 重新确认窗口仍然存在。
pub fn foreground_window() -> usize {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return 0;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return 0;
        }
        hwnd.0 as usize
    }
}

/// 把焦点交还原窗口。此时本程序仍是前台进程，系统允许它指定下一个前台窗口。
pub fn activate(target: usize) -> Result<(), String> {
    let hwnd = HWND(target as *mut _);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err("原窗口已关闭，内容已复制，可手动粘贴。".into());
        }
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(())
}

/// 确认原窗口已在前台且触发按键已松开，再发送 Ctrl+V；任何一步不满足都不注入按键。
pub fn send_paste(target: usize) -> Result<(), String> {
    use std::time::{Duration, Instant};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let front = unsafe { GetForegroundWindow().0 as usize == target };
        // 回车若仍按着会在原窗口触发自动重复；Shift/Alt/Win 会把 Ctrl+V 变成别的组合键。
        // Ctrl 允许按着：Ctrl+数字触发时用户的 Ctrl 与注入的 Ctrl 效果相同。
        let held = [VK_RETURN, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_V]
            .iter()
            .any(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) < 0 });
        if front && !held {
            break;
        }
        if Instant::now() >= deadline {
            return Err(if front {
                "请松开按键后重试，内容已复制，可手动粘贴。".into()
            } else {
                "未能回到原窗口，内容已复制，可手动粘贴。".into()
            });
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let key = |code, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: code,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [
        key(VK_CONTROL, KEYBD_EVENT_FLAGS::default()),
        key(VK_V, KEYBD_EVENT_FLAGS::default()),
        key(VK_V, KEYEVENTF_KEYUP),
        key(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        if sent > 0 {
            // 部分注入也必须释放已按下的 Ctrl/V，避免影响用户后续输入。
            unsafe {
                SendInput(&inputs[2..], std::mem::size_of::<INPUT>() as i32);
            }
        }
        return Err("无法粘贴到原窗口，内容已复制，可手动粘贴。".into());
    }
    Ok(())
}

/// 恢复为复制文件的 CF_HDROP 数据，不继承原剪切操作，避免粘贴时移动源文件。
/// 检查存在性在打开剪贴板之前完成；删除历史只删引用，不触碰这些源路径。
pub fn write_files(paths: &[String]) -> Result<(), String> {
    super::super::files::validate(paths)?;
    for path in paths {
        if std::fs::metadata(path).is_err() {
            return Err(format!("原文件已移动、删除或不可访问，无法复制：{path}"));
        }
    }
    let _guard =
        clipboard_win::Clipboard::new_attempts(10).map_err(|_| "剪贴板正在被占用，请稍后重试。")?;
    clipboard_win::raw::set_file_list_with(paths, clipboard_win::options::DoClear)
        .map_err(|_| "复制文件引用失败，请重试。".into())
}

/// 只读取已验证长度的头部；DIB 的负高度表示从上到下，不改变像素配额。
fn image_dimensions(bytes: &[u8], png: bool) -> Result<(u32, u32), String> {
    if png && bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR"
    {
        return Ok((
            u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
            u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
        ));
    }
    if !png && bytes.len() >= 40 && u32::from_le_bytes(bytes[..4].try_into().unwrap()) >= 40 {
        let width = i32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let height = i32::from_le_bytes(bytes[8..12].try_into().unwrap());
        if width > 0 {
            return Ok((width as u32, height.unsigned_abs()));
        }
    }
    Err("剪贴板图片头无效，未记录。".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headers_reject_truncation_and_preserve_top_down_dimensions() {
        assert!(image_dimensions(b"PNG", true).is_err());
        let mut dib = [0u8; 40];
        dib[..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&4000i32.to_le_bytes());
        dib[8..12].copy_from_slice(&(-3000i32).to_le_bytes());
        assert_eq!(image_dimensions(&dib, false).unwrap(), (4000, 3000));
    }
}
