use std::{fs, io::Write, mem::zeroed, path::PathBuf, ptr::{null, null_mut}, thread, time::Duration};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{DataExchange::*, Memory::*, Ole::*},
    UI::{Input::KeyboardAndMouse::*, Shell::ShellExecuteW, WindowsAndMessaging::*},
};
use promptbox_rust::{GEMINI_APP_URL, GEMINI_WEB_URL, R};
use crate::render::wide;

#[link(name = "kernel32")]
extern "system" {
    fn FileTimeToLocalFileTime(lp_file_time: *const FILETIME, lp_local_file_time: *mut FILETIME) -> i32;
    fn FileTimeToSystemTime(lp_file_time: *const FILETIME, lp_system_time: *mut SYSTEMTIME) -> i32;
}

pub unsafe fn rect(h: HWND) -> RECT {
    let mut r: RECT = zeroed();
    GetWindowRect(h, &mut r);
    r
}

pub unsafe fn cursor() -> POINT {
    let mut q: POINT = zeroed();
    GetCursorPos(&mut q);
    q
}

pub fn contains(r: RECT, q: POINT) -> bool {
    q.x >= r.left && q.x < r.right && q.y >= r.top && q.y < r.bottom
}

pub unsafe fn taskbar() -> RECT {
    rect(FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()))
}

pub unsafe fn screen_at(p: POINT) -> (RECT, RECT) {
    let m = MonitorFromPoint(p, MONITOR_DEFAULTTOPRIMARY);
    let mut i: MONITORINFO = zeroed();
    i.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(m, &mut i);
    (i.rcMonitor, i.rcWork)
}

pub unsafe fn foreground_mode(bounds: RECT, cap: HWND, panel: HWND) -> promptbox_rust::CoverMode {
    let f = GetForegroundWindow();
    if f.is_null() || f == cap || f == panel || f == GetShellWindow() || f == GetDesktopWindow() || f == FindWindowW(wide("Shell_TrayWnd").as_ptr(), null()) {
        return promptbox_rust::CoverMode::Normal;
    }
    let r = rect(f);
    let covers = r.left <= bounds.left && r.top <= bounds.top && r.right >= bounds.right && r.bottom >= bounds.bottom;
    let topmost = (GetWindowLongPtrW(f, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST) != 0;
    promptbox_rust::cover_policy(IsWindowVisible(f) != 0, covers, topmost)
}

pub unsafe fn show_top(h: HWND) {
    ShowWindow(h, SW_SHOWNOACTIVATE);
    SetWindowPos(h, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
}

pub unsafe fn hit_own(h: HWND) -> bool {
    let r = rect(h);
    let at = WindowFromPoint(POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 });
    at == h || GetAncestor(at, GA_ROOT) == h
}

pub unsafe fn track(h: HWND) {
    let mut e = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: h,
        dwHoverTime: 0,
    };
    TrackMouseEvent(&mut e);
}

pub fn coords(lp: LPARAM) -> (i32, i32) {
    ((lp as u16 as i16) as i32, ((lp >> 16) as u16 as i16) as i32)
}

pub unsafe fn shift_down() -> bool {
    (GetKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0
}

pub unsafe fn read_clipboard_text(h: HWND) -> Option<String> {
    for _ in 0..4 {
        if OpenClipboard(h) != 0 {
            let handle = GetClipboardData(CF_UNICODETEXT as u32);
            let mut result = None;
            if !handle.is_null() {
                let ptr = GlobalLock(handle as HGLOBAL) as *const u16;
                if !ptr.is_null() {
                    let mut len = 0usize;
                    let max_len = (GlobalSize(handle as HGLOBAL) / 2).min(262_144);
                    while len < max_len && *ptr.add(len) != 0 {
                        len += 1;
                    }
                    result = Some(String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len)));
                    GlobalUnlock(handle as HGLOBAL);
                }
            }
            CloseClipboard();
            return result;
        }
        thread::sleep(Duration::from_millis(15));
    }
    None
}

pub unsafe fn clipboard(h: HWND, body: &str) -> Result<(), String> {
    for _ in 0..6 {
        if OpenClipboard(h) != 0 {
            let w = wide(&body.replace("\r\n", "\n").replace('\n', "\r\n"));
            let size = w.len() * 2;
            let m = GlobalAlloc(GMEM_MOVEABLE, size);
            if m.is_null() { CloseClipboard(); return Err("内存分配失败".into()); }
            let p = GlobalLock(m) as *mut u16;
            if p.is_null() { GlobalFree(m); CloseClipboard(); return Err("剪贴板内存失败".into()); }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            GlobalUnlock(m);
            if EmptyClipboard() == 0 || SetClipboardData(CF_UNICODETEXT as u32, m).is_null() {
                GlobalFree(m);
                CloseClipboard();
                return Err("剪贴板写入失败".into());
            }
            CloseClipboard();
            return Ok(());
        }
        thread::sleep(Duration::from_millis(25));
    }
    Err("剪贴板占用，请重试".into())
}

pub fn gemini_shortcut_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let p = PathBuf::from(appdata).join(r"Microsoft\Windows\Start Menu\Programs\Gemini.lnk");
    p.is_file().then_some(p)
}

unsafe fn shell_open(target: &str) -> R<()> {
    let op = wide("open");
    let file = wide(target);
    let ret = ShellExecuteW(null_mut(), op.as_ptr(), file.as_ptr(), null(), null(), SW_SHOWNORMAL);
    if (ret as isize) > 32 {
        Ok(())
    } else {
        Err("打开目标失败".into())
    }
}

/// 打开权益链接（已过白名单校验）。返回 `Ok(true)` 表示启动了本地 Gemini 客户端。
pub unsafe fn open_benefit_target(target: &str) -> R<bool> {
    let validated = promptbox_rust::validate_benefit_url(target)?;
    if validated == GEMINI_APP_URL {
        if let Some(lnk) = gemini_shortcut_path() {
            shell_open(&lnk.to_string_lossy())?;
            return Ok(true);
        }
        shell_open(GEMINI_WEB_URL)?;
        return Ok(false);
    }
    shell_open(&validated)?;
    Ok(false)
}

pub fn local_time(unix:u64)->String{
    if unix==0{return "待复核".into()}
    let n=unix.saturating_add(11644473600).saturating_mul(10000000);
    let f=FILETIME{dwLowDateTime:n as u32,dwHighDateTime:(n>>32) as u32};
    unsafe{
        let mut local=zeroed();let mut s:SYSTEMTIME=zeroed();
        if FileTimeToLocalFileTime(&f,&mut local)!=0&&FileTimeToSystemTime(&local,&mut s)!=0{
            return format!("{:02}/{:02} {:02}:{:02}:{:02}",s.wMonth,s.wDay,s.wHour,s.wMinute,s.wSecond)
        }
    }
    "时间未知".into()
}

/// 将 Unix 秒时间戳换算为本地时区的「周X重置」文案
pub fn local_weekday_reset(unix_secs: u64) -> String {
    unsafe {
        // Unix epoch (1970-01-01) -> Windows FILETIME epoch (1601-01-01) 偏移 11644473600 秒
        let ft100ns = (unix_secs.saturating_add(11_644_473_600)).saturating_mul(10_000_000);
        let utc_ft = FILETIME {
            dwLowDateTime: (ft100ns & 0xFFFF_FFFF) as u32,
            dwHighDateTime: (ft100ns >> 32) as u32,
        };
        let mut local_ft: FILETIME = zeroed();
        let mut st: SYSTEMTIME = zeroed();
        if FileTimeToLocalFileTime(&utc_ft, &mut local_ft) != 0 && FileTimeToSystemTime(&local_ft, &mut st) != 0 {
            let day = match st.wDayOfWeek {
                0 => "周日",
                1 => "周一",
                2 => "周二",
                3 => "周三",
                4 => "周四",
                5 => "周五",
                6 => "周六",
                _ => "本周",
            };
            return format!("{day}重置");
        }
    }
    "本周重置".into()
}

pub fn log(event: &str, data: &str) {
    let path = promptbox_rust::root().join("promptbox.log");
    let truncate = fs::metadata(&path).is_ok_and(|m| m.len() > 64 * 1024);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(!truncate).write(true).truncate(truncate).open(path) {
        let _ = writeln!(f, "[{event}] {data}");
    }
}

pub unsafe fn acquire_wake_lock() -> bool {
    use windows_sys::Win32::System::Power::*;
    SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) != 0
}

pub unsafe fn release_wake_lock() -> bool {
    use windows_sys::Win32::System::Power::*;
    let previous = SetThreadExecutionState(ES_CONTINUOUS);
    log("wake-release", &format!("previous_system_required={} api_success={}",
        previous & ES_SYSTEM_REQUIRED != 0, previous != 0));
    previous != 0
}

// Called outside the APP borrow. Native modal loops still dispatch scheduler timers.
pub unsafe fn pick_task(owner: HWND, new_spec: bool) -> R<Option<PathBuf>> {
    use windows_sys::Win32::{System::Com::CoTaskMemFree, UI::{Controls::Dialogs::*, Shell::*}};
    use std::{os::windows::ffi::OsStringExt, ffi::OsString};
    let mut buf = vec![0u16; 32768];
    if new_spec {
        let filter = wide("Markdown 任务文档 (*.md)\0*.md\0");
        let title = wide("预约新任务 · 在临时副桌执行");
        let mut ofn = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: owner, lpstrFile: buf.as_mut_ptr(), nMaxFile: buf.len() as u32,
            lpstrFilter: filter.as_ptr(), lpstrTitle: title.as_ptr(),
            Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER,
            ..zeroed()
        };
        if GetOpenFileNameW(&mut ofn) == 0 {
            return if CommDlgExtendedError() == 0 { Ok(None) } else { Err("无法打开文件选择框".into()) };
        }
    } else {
        let title = wide("选择对话对应的工作目录");
        let info = BROWSEINFOW { hwndOwner: owner, lpszTitle: title.as_ptr(),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX | BIF_NONEWFOLDERBUTTON,
            ..zeroed() };
        let pidl = SHBrowseForFolderW(&info);
        if pidl.is_null() { return Ok(None); }
        let ok = SHGetPathFromIDListW(pidl, buf.as_mut_ptr());
        CoTaskMemFree(pidl.cast());
        if ok == 0 { return Err("无法读取项目路径".into()); }
    }
    let n = buf.iter().position(|&x| x == 0).unwrap_or(buf.len());
    Ok(Some(OsString::from_wide(&buf[..n]).into()))
}
