use crate::models::{
    AsrProviderKind, DaemonPhase, ICON_RES_APP, ICON_RES_TRAY_DARK, ICON_RES_TRAY_LIGHT,
};
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;

/// Selects the pixel-snapped monochrome tray icon resource matching the Windows taskbar theme.
/// Dark taskbar (`is_light_taskbar == false`) -> pure white icon (`32513`).
/// Light taskbar (`is_light_taskbar == true`) -> crisp dark ink icon (`32514`).
pub fn tray_icon_resource_id(is_light_taskbar: bool) -> u16 {
    if is_light_taskbar {
        ICON_RES_TRAY_LIGHT
    } else {
        ICON_RES_TRAY_DARK
    }
}

/// Commands sent from the pure Win32 system tray thread to the daemon controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    OpenUi,
    ApplyPendingUpdate,
    RetryLatestFailed,
    RetryLatestFailedWith(AsrProviderKind),
    DiscardLatestFailed,
    ToggleDraft,
    CopyInbox,
    CopyLastResult,
    CopyLastRaw,
    TogglePolish,
    ToggleAutoLearn,
    SetAsrProvider(AsrProviderKind),
    ToggleSoftVoiceBoost,
    ToggleSounds,
    ToggleLaunchAtStartup,
    OpenDataDir,
    ReloadConfig,
    Exit,
}

/// Live snapshot displayed by the tray tooltip and dynamically built native popup menu.
#[derive(Debug, Clone)]
pub struct TraySnapshot {
    pub phase: DaemonPhase,
    pub asr_ready: bool,
    pub today_chars: u64,
    pub today_recordings: u64,
    pub active_asr_provider: AsrProviderKind,
    pub collecting: bool,
    pub polish_enabled: bool,
    pub auto_learn_enabled: bool,
    pub soft_voice_boost: bool,
    pub sounds_enabled: bool,
    pub launch_at_startup: bool,
    pub pending_update_version: Option<String>,
    pub pending_failed_count: usize,
    pub latest_failed_duration_ms: u64,
}

impl Default for TraySnapshot {
    fn default() -> Self {
        Self {
            phase: DaemonPhase::Idle,
            asr_ready: false,
            today_chars: 0,
            today_recordings: 0,
            active_asr_provider: AsrProviderKind::AliyunRealtime,
            collecting: false,
            polish_enabled: true,
            auto_learn_enabled: true,
            soft_voice_boost: true,
            sounds_enabled: true,
            launch_at_startup: false,
            pending_update_version: None,
            pending_failed_count: 0,
            latest_failed_duration_ms: 0,
        }
    }
}

impl TraySnapshot {
    pub fn header_summary(&self) -> String {
        let engine = match self.active_asr_provider {
            AsrProviderKind::AliyunRealtime => "阿里云实时",
            AsrProviderKind::AliyunBatch => "阿里云批式",
            AsrProviderKind::DeepseekAsr => "DeepSeek ASR",
            AsrProviderKind::OpenaiCompat => "OpenAI 兼容",
            AsrProviderKind::TinyAsr => "TinyASR 本地中文",
        };
        let polish = if self.polish_enabled { "润色开" } else { "润色关" };
        format!(
            "今日 {} 字 · {} 次 · {} · {}",
            self.today_chars, self.today_recordings, engine, polish
        )
    }

    pub fn tooltip_text(&self) -> String {
        let status = match self.phase {
            DaemonPhase::Idle if !self.asr_ready => "待配置语音识别",
            DaemonPhase::Idle => "就绪",
            DaemonPhase::Recording => "录音中…",
            DaemonPhase::Transcribing => "识别中…",
            DaemonPhase::Polishing => "去 Slop 中…",
            DaemonPhase::Injecting => "上屏中…",
            DaemonPhase::Error => "发生错误",
        };
        let base = format!(
            "ToSay ({status}) · 今日 {} 字 / {} 次",
            self.today_chars, self.today_recordings
        );
        let with_failed = if self.pending_failed_count > 0 {
            format!("{base} · {} 条失败录音待重试", self.pending_failed_count)
        } else {
            base
        };
        let full = match self.pending_update_version.as_deref() {
            Some(ver) if !ver.trim().is_empty() => {
                format!("{with_failed} · 有新版本 v{}", ver.trim())
            }
            _ => with_failed,
        };
        if full.encode_utf16().count() <= 127 {
            full
        } else {
            let mut out = String::new();
            let mut units = 0usize;
            for ch in full.chars() {
                let u = ch.len_utf16();
                if units + u > 127 {
                    break;
                }
                out.push(ch);
                units += u;
            }
            out
        }
    }
}

/// Spawns the on-demand Tauri UI process (`ToSay.exe --ui`) detached from the daemon.
/// Propagates `--qa-isolated` automatically when running in isolated QA mode.
pub fn spawn_ui_process() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("Failed resolving exe path: {e}"))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--ui");
    if crate::storage::is_qa_isolated() {
        cmd.arg("--qa-isolated");
    }
    cmd.spawn()
        .map_err(|e| format!("Failed spawning ToSay --ui: {e}"))?;
    Ok(())
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread::{self, JoinHandle};
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HMODULE, HWND, LPARAM, LRESULT,
        POINT, WPARAM,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
        REG_DWORD, REG_VALUE_TYPE,
    };
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::HiDpi::{
        GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi,
    };
    use windows::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
        NOTIFYICONDATAW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu,
        DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, GetSystemMetrics,
        LoadIconW, LoadImageW, PostMessageW, PostQuitMessage, RegisterClassExW,
        RegisterWindowMessageW, SetForegroundWindow, SetMenuDefaultItem, TrackPopupMenuEx,
        TranslateMessage, UnregisterClassW, HICON, HMENU, IDI_APPLICATION, IMAGE_ICON,
        LR_DEFAULTCOLOR, MF_CHECKED, MF_DISABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
        MF_UNCHECKED, MSG, SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CONTEXTMENU, WM_DESTROY, WM_DISPLAYCHANGE,
        WM_DPICHANGED, WM_LBUTTONDBLCLK, WM_NULL, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_THEMECHANGED,
        WNDCLASSEXW, WS_OVERLAPPEDWINDOW,
    };

    const TRAY_ICON_UID: u32 = 1;

    const WM_TRAY_CALLBACK: u32 = WM_APP + 30;
    const WM_TRAY_UPDATE_TIP: u32 = WM_APP + 31;
    const WM_TRAY_SHUTDOWN: u32 = WM_APP + 32;

    const CMD_OPEN_UI: u32 = 1001;
    const CMD_COPY_LAST_RESULT: u32 = 1002;
    const CMD_COPY_LAST_RAW: u32 = 1003;
    const CMD_TOGGLE_POLISH: u32 = 1004;
    const CMD_TOGGLE_AUTO_LEARN: u32 = 1005;
    const CMD_APPLY_UPDATE: u32 = 1006;
    const CMD_TOGGLE_SOFT_VOICE_BOOST: u32 = 1007;
    const CMD_RETRY_LATEST_FAILED: u32 = 1008;
    const CMD_DISCARD_LATEST_FAILED: u32 = 1009;
    const CMD_ASR_ALIYUN_REALTIME: u32 = 1010;
    const CMD_ASR_ALIYUN_BATCH: u32 = 1011;
    const CMD_ASR_DEEPSEEK: u32 = 1012;
    const CMD_ASR_OPENAI: u32 = 1013;
    const CMD_RETRY_FAILED_ALIYUN_BATCH: u32 = 1014;
    const CMD_RETRY_FAILED_DEEPSEEK: u32 = 1015;
    const CMD_RETRY_FAILED_OPENAI: u32 = 1016;
    const CMD_TOGGLE_DRAFT: u32 = 1017;
    const CMD_COPY_INBOX: u32 = 1018;
    const CMD_ASR_TINY: u32 = 1019;
    const CMD_RETRY_FAILED_TINY: u32 = 1024;
    const CMD_TOGGLE_SOUNDS: u32 = 1020;
    const CMD_TOGGLE_AUTOSTART: u32 = 1021;
    const CMD_OPEN_DATA_DIR: u32 = 1022;
    const CMD_RELOAD_CONFIG: u32 = 1023;
    const CMD_EXIT: u32 = 1099;

    /// Named-mutex guard preventing duplicate `ToSay.exe` daemon instances.
    pub struct DaemonSingleInstanceGuard {
        handle: HANDLE,
    }

    impl DaemonSingleInstanceGuard {
        pub fn acquire() -> Option<Self> {
            let mutex_name = to_wide_null(crate::storage::active_daemon_mutex_name());
            unsafe {
                let handle = CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())).ok()?;
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    return None;
                }
                Some(Self { handle })
            }
        }
    }

    impl Drop for DaemonSingleInstanceGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }

    /// Lock-free storage for `RegisterWindowMessageW("TaskbarCreated")` so fallthrough
    /// messages in `tray_wnd_proc` NEVER borrow `TRAY_RT` (prevents modal-menu re-entrancy panics).
    static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

    struct TrayRuntime {
        hwnd: HWND,
        hinstance: HMODULE,
        hicon: HICON,
        owns_icon: bool,
        light_taskbar: bool,
        icon_dpi: u32,
        snapshot: Arc<RwLock<TraySnapshot>>,
        cmd_tx: mpsc::UnboundedSender<TrayCommand>,
    }

    thread_local! {
        static TRAY_RT: RefCell<Option<TrayRuntime>> = const { RefCell::new(None) };
    }

    /// Reads `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\SystemUsesLightTheme`.
    /// Returns `true` for light Windows taskbar (`1`), `false` for dark taskbar (`0` or unreadable).
    unsafe fn detect_light_taskbar() -> bool {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let mut value: u32 = 0;
        let mut value_type = REG_VALUE_TYPE(0);
        let mut size = std::mem::size_of::<u32>() as u32;
        let ok = RegQueryValueExW(
            hkey,
            w!("SystemUsesLightTheme"),
            None,
            Some(&mut value_type),
            Some(&mut value as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        ok && value_type == REG_DWORD && value != 0
    }

    /// Queries the exact effective DPI of the Windows taskbar (`Shell_TrayWnd`) so `LoadImageW`
    /// selects the 1:1 pixel-snapped bitmap (`16/20/24/32/48` px) with zero scaling blur.
    unsafe fn detect_taskbar_dpi() -> u32 {
        if let Ok(tb) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            if !tb.0.is_null() {
                let dpi = GetDpiForWindow(tb);
                if dpi >= 96 {
                    return dpi;
                }
            }
        }
        let sys_dpi = GetDpiForSystem();
        if sys_dpi >= 96 {
            sys_dpi
        } else {
            96
        }
    }

    unsafe fn load_crisp_tray_icon(
        hinstance: HMODULE,
        is_light_taskbar: bool,
        dpi: u32,
    ) -> (HICON, bool) {
        let cx = {
            let v = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
            if v > 0 { v } else { GetSystemMetrics(SM_CXSMICON).max(16) }
        };
        let cy = {
            let v = GetSystemMetricsForDpi(SM_CYSMICON, dpi);
            if v > 0 { v } else { GetSystemMetrics(SM_CYSMICON).max(16) }
        };

        let preferred_id = tray_icon_resource_id(is_light_taskbar);
        for res_id in [preferred_id, ICON_RES_APP] {
            if let Ok(handle) = LoadImageW(
                hinstance,
                PCWSTR(res_id as usize as *const u16),
                IMAGE_ICON,
                cx,
                cy,
                LR_DEFAULTCOLOR,
            ) {
                if !handle.0.is_null() {
                    return (HICON(handle.0), true);
                }
            }
        }

        match LoadIconW(hinstance, PCWSTR(ICON_RES_APP as usize as *const u16)) {
            Ok(icon) if !icon.0.is_null() => (icon, false),
            _ => (LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), false),
        }
    }

    /// Refreshes tray icon when theme or taskbar DPI changes WITHOUT holding any `TRAY_RT`
    /// borrow across Win32 API calls (`Shell_NotifyIconW`, `DestroyIcon`, registry/window queries).
    unsafe fn refresh_tray_icon_non_reentrant(force_modify: bool) {
        let cur = TRAY_RT.with(|cell| {
            cell.try_borrow().ok().and_then(|b| {
                b.as_ref()
                    .map(|rt| (rt.hwnd, rt.hinstance, rt.light_taskbar, rt.icon_dpi))
            })
        });
        let Some((hwnd, hinstance, cur_light, cur_dpi)) = cur else {
            return;
        };

        let light = detect_light_taskbar();
        let dpi = detect_taskbar_dpi();
        if !force_modify && light == cur_light && dpi == cur_dpi {
            return;
        }

        let (new_icon, new_owns) = load_crisp_tray_icon(hinstance, light, dpi);
        let swapped = TRAY_RT.with(|cell| {
            let Ok(mut b) = cell.try_borrow_mut() else {
                return None;
            };
            let rt = b.as_mut()?;
            let old_icon = rt.hicon;
            let old_owns = rt.owns_icon;
            rt.hicon = new_icon;
            rt.owns_icon = new_owns;
            rt.light_taskbar = light;
            rt.icon_dpi = dpi;
            Some((old_icon, old_owns))
        });

        let Some((old_icon, old_owns)) = swapped else {
            if new_owns && !new_icon.0.is_null() {
                let _ = DestroyIcon(new_icon);
            }
            return;
        };

        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_ICON,
            hIcon: new_icon,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);

        if old_owns && !old_icon.0.is_null() {
            let _ = DestroyIcon(old_icon);
        }
        tracing::info!(
            "Refreshed crisp tray icon (light_taskbar={light}, dpi={dpi}, res_id={})",
            tray_icon_resource_id(light)
        );
    }

    unsafe fn handle_taskbar_recreated_non_reentrant() {
        let info = TRAY_RT.with(|cell| {
            cell.try_borrow().ok().and_then(|b| {
                b.as_ref()
                    .map(|rt| (rt.hwnd, rt.hinstance, Arc::clone(&rt.snapshot)))
            })
        });
        let Some((hwnd, hinstance, snapshot)) = info else {
            return;
        };

        let light = detect_light_taskbar();
        let dpi = detect_taskbar_dpi();
        let (new_icon, new_owns) = load_crisp_tray_icon(hinstance, light, dpi);

        let swapped = TRAY_RT.with(|cell| {
            let Ok(mut b) = cell.try_borrow_mut() else {
                return None;
            };
            let rt = b.as_mut()?;
            let old_icon = rt.hicon;
            let old_owns = rt.owns_icon;
            rt.hicon = new_icon;
            rt.owns_icon = new_owns;
            rt.light_taskbar = light;
            rt.icon_dpi = dpi;
            Some((old_icon, old_owns))
        });

        let Some((old_icon, old_owns)) = swapped else {
            if new_owns && !new_icon.0.is_null() {
                let _ = DestroyIcon(new_icon);
            }
            return;
        };

        add_tray_icon_parts(hwnd, new_icon, &snapshot);
        if old_owns && !old_icon.0.is_null() {
            let _ = DestroyIcon(old_icon);
        }
    }

    unsafe fn is_theme_setting_change(l_param: LPARAM) -> bool {
        if l_param.0 == 0 {
            return true;
        }
        let ptr = l_param.0 as *const u16;
        let mut len = 0usize;
        while len < 64 && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let name = String::from_utf16_lossy(slice);
        name.eq_ignore_ascii_case("ImmersiveColorSet")
            || name.eq_ignore_ascii_case("WindowsThemeElement")
    }

    fn write_wide_tip(dst: &mut [u16; 128], text: &str) {
        dst.fill(0);
        for (slot, ch) in dst.iter_mut().take(127).zip(text.encode_utf16()) {
            *slot = ch;
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        v
    }

    unsafe fn build_nid(hwnd: HWND, hicon: HICON, tip: &str) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };
        write_wide_tip(&mut nid.szTip, tip);
        nid
    }

    unsafe fn add_tray_icon_parts(hwnd: HWND, hicon: HICON, snapshot: &Arc<RwLock<TraySnapshot>>) {
        let tip = snapshot
            .read()
            .map(|s| s.tooltip_text())
            .unwrap_or_else(|_| "ToSay".to_string());
        let nid = build_nid(hwnd, hicon, &tip);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }

    unsafe fn update_tray_tip_parts(hwnd: HWND, snapshot: &Arc<RwLock<TraySnapshot>>) {
        let tip = snapshot
            .read()
            .map(|s| s.tooltip_text())
            .unwrap_or_else(|_| "ToSay".to_string());
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        write_wide_tip(&mut nid.szTip, &tip);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }

    unsafe fn remove_tray_icon(hwnd: HWND) {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_UID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }

    /// Displays the native Win32 popup context menu with ZERO `TRAY_RT` borrows held so
    /// re-entrant messages dispatched by `SetForegroundWindow`/`TrackPopupMenuEx` can never panic.
    unsafe fn show_context_menu(
        hwnd: HWND,
        snapshot: &Arc<RwLock<TraySnapshot>>,
        cmd_tx: &mpsc::UnboundedSender<TrayCommand>,
    ) {
        let snap = snapshot
            .read()
            .map(|s| s.clone())
            .unwrap_or_default();

        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };
        let Ok(asr_submenu) = CreatePopupMenu() else {
            let _ = DestroyMenu(hmenu);
            return;
        };

        let check_flag = |b: bool| {
            if b {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING | MF_UNCHECKED
            }
        };

        // ASR provider submenu
        let asr_items = [
            (
                CMD_ASR_ALIYUN_REALTIME,
                "阿里云百炼实时",
                snap.active_asr_provider == AsrProviderKind::AliyunRealtime,
            ),
            (
                CMD_ASR_ALIYUN_BATCH,
                "阿里云百炼批式",
                snap.active_asr_provider == AsrProviderKind::AliyunBatch,
            ),
            (
                CMD_ASR_DEEPSEEK,
                "DeepSeek ASR",
                snap.active_asr_provider == AsrProviderKind::DeepseekAsr,
            ),
            (
                CMD_ASR_OPENAI,
                "OpenAI 兼容",
                snap.active_asr_provider == AsrProviderKind::OpenaiCompat,
            ),
            (
                CMD_ASR_TINY,
                "TinyASR 本地中文（测试）",
                snap.active_asr_provider == AsrProviderKind::TinyAsr,
            ),
        ];
        for (id, label, checked) in asr_items {
            let w = to_wide_null(label);
            let _ = AppendMenuW(asr_submenu, check_flag(checked), id as usize, PCWSTR(w.as_ptr()));
        }

        // Main popup menu
        let header_w = to_wide_null(&snap.header_summary());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING | MF_GRAYED | MF_DISABLED,
            0,
            PCWSTR(header_w.as_ptr()),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        let open_ui_w = to_wide_null("打开主界面");
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_OPEN_UI as usize, PCWSTR(open_ui_w.as_ptr()));
        let _ = SetMenuDefaultItem(hmenu, CMD_OPEN_UI, 0);

        // Zero-polling manual update check strictly on right-click menu open.
        if let Some(pending) = crate::updater::check_pending_update() {
            let update_label = format!("更新到 v{}（点击重启更新）", pending.version);
            let update_w = to_wide_null(&update_label);
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                CMD_APPLY_UPDATE as usize,
                PCWSTR(update_w.as_ptr()),
            );
        }

        // Only shown when an untranscribed failed recording is waiting for recovery.
        if snap.pending_failed_count > 0 {
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let secs = snap.latest_failed_duration_ms as f64 / 1000.0;
            let retry_label = if snap.pending_failed_count > 1 {
                format!(
                    "重试最近失败录音 ({secs:.1}s · 共 {} 条)",
                    snap.pending_failed_count
                )
            } else {
                format!("重试上次失败录音 ({secs:.1}s)")
            };
            let retry_w = to_wide_null(&retry_label);
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                CMD_RETRY_LATEST_FAILED as usize,
                PCWSTR(retry_w.as_ptr()),
            );

            if let Ok(retry_sub) = CreatePopupMenu() {
                for (id, label) in [
                    (CMD_RETRY_FAILED_ALIYUN_BATCH, "阿里云百炼批式"),
                    (CMD_RETRY_FAILED_DEEPSEEK, "DeepSeek ASR"),
                    (CMD_RETRY_FAILED_OPENAI, "OpenAI 兼容"),
                    (CMD_RETRY_FAILED_TINY, "TinyASR 本地中文（测试）"),
                ] {
                    let w = to_wide_null(label);
                    let _ = AppendMenuW(retry_sub, MF_STRING, id as usize, PCWSTR(w.as_ptr()));
                }
                let sub_w = to_wide_null("换引擎重试失败录音");
                let _ = AppendMenuW(
                    hmenu,
                    MF_POPUP | MF_STRING,
                    retry_sub.0 as usize,
                    PCWSTR(sub_w.as_ptr()),
                );
            }

            let discard_w = to_wide_null("丢弃该条失败录音");
            let _ = AppendMenuW(
                hmenu,
                MF_STRING,
                CMD_DISCARD_LATEST_FAILED as usize,
                PCWSTR(discard_w.as_ptr()),
            );
        }

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        let draft_w = to_wide_null(if snap.collecting { "暂停合稿" } else { "开始合稿" });
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            CMD_TOGGLE_DRAFT as usize,
            PCWSTR(draft_w.as_ptr()),
        );
        let inbox_w = to_wide_null("复制全部未上屏");
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            CMD_COPY_INBOX as usize,
            PCWSTR(inbox_w.as_ptr()),
        );
        let copy_res_w = to_wide_null("复制上次结果");
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            CMD_COPY_LAST_RESULT as usize,
            PCWSTR(copy_res_w.as_ptr()),
        );
        let copy_raw_w = to_wide_null("复制上次 ASR 原文");
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            CMD_COPY_LAST_RAW as usize,
            PCWSTR(copy_raw_w.as_ptr()),
        );

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        let polish_w = to_wide_null("AI 去 Slop 润色");
        let _ = AppendMenuW(
            hmenu,
            check_flag(snap.polish_enabled),
            CMD_TOGGLE_POLISH as usize,
            PCWSTR(polish_w.as_ptr()),
        );

        let auto_learn_w = to_wide_null("自动学习纠错");
        let _ = AppendMenuW(
            hmenu,
            check_flag(snap.auto_learn_enabled),
            CMD_TOGGLE_AUTO_LEARN as usize,
            PCWSTR(auto_learn_w.as_ptr()),
        );

        let asr_menu_w = to_wide_null("切换 ASR 引擎");
        let _ = AppendMenuW(
            hmenu,
            MF_POPUP | MF_STRING,
            asr_submenu.0 as usize,
            PCWSTR(asr_menu_w.as_ptr()),
        );

        let soft_voice_w = to_wide_null("轻声增益优化");
        let _ = AppendMenuW(
            hmenu,
            check_flag(snap.soft_voice_boost),
            CMD_TOGGLE_SOFT_VOICE_BOOST as usize,
            PCWSTR(soft_voice_w.as_ptr()),
        );

        let sounds_w = to_wide_null("提示音开关");
        let _ = AppendMenuW(
            hmenu,
            check_flag(snap.sounds_enabled),
            CMD_TOGGLE_SOUNDS as usize,
            PCWSTR(sounds_w.as_ptr()),
        );

        let autostart_w = to_wide_null("开机自启");
        let _ = AppendMenuW(
            hmenu,
            check_flag(snap.launch_at_startup),
            CMD_TOGGLE_AUTOSTART as usize,
            PCWSTR(autostart_w.as_ptr()),
        );

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        let data_dir_w = to_wide_null("打开数据目录");
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            CMD_OPEN_DATA_DIR as usize,
            PCWSTR(data_dir_w.as_ptr()),
        );
        let reload_w = to_wide_null("重新加载配置");
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            CMD_RELOAD_CONFIG as usize,
            PCWSTR(reload_w.as_ptr()),
        );

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        let exit_w = to_wide_null("退出 ToSay");
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_EXIT as usize, PCWSTR(exit_w.as_ptr()));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let selected = TrackPopupMenuEx(
            hmenu,
            (TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD | TPM_NONOTIFY).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        let cmd = match selected.0 as u32 {
            CMD_OPEN_UI => Some(TrayCommand::OpenUi),
            CMD_APPLY_UPDATE => Some(TrayCommand::ApplyPendingUpdate),
            CMD_RETRY_LATEST_FAILED => Some(TrayCommand::RetryLatestFailed),
            CMD_RETRY_FAILED_ALIYUN_BATCH => {
                Some(TrayCommand::RetryLatestFailedWith(AsrProviderKind::AliyunBatch))
            }
            CMD_RETRY_FAILED_DEEPSEEK => {
                Some(TrayCommand::RetryLatestFailedWith(AsrProviderKind::DeepseekAsr))
            }
            CMD_RETRY_FAILED_OPENAI => {
                Some(TrayCommand::RetryLatestFailedWith(AsrProviderKind::OpenaiCompat))
            }
            CMD_RETRY_FAILED_TINY => Some(TrayCommand::RetryLatestFailedWith(AsrProviderKind::TinyAsr)),
            CMD_DISCARD_LATEST_FAILED => Some(TrayCommand::DiscardLatestFailed),
            CMD_TOGGLE_DRAFT => Some(TrayCommand::ToggleDraft),
            CMD_COPY_INBOX => Some(TrayCommand::CopyInbox),
            CMD_COPY_LAST_RESULT => Some(TrayCommand::CopyLastResult),
            CMD_COPY_LAST_RAW => Some(TrayCommand::CopyLastRaw),
            CMD_TOGGLE_POLISH => Some(TrayCommand::TogglePolish),
            CMD_TOGGLE_AUTO_LEARN => Some(TrayCommand::ToggleAutoLearn),
            CMD_ASR_ALIYUN_REALTIME => {
                Some(TrayCommand::SetAsrProvider(AsrProviderKind::AliyunRealtime))
            }
            CMD_ASR_ALIYUN_BATCH => Some(TrayCommand::SetAsrProvider(AsrProviderKind::AliyunBatch)),
            CMD_ASR_DEEPSEEK => Some(TrayCommand::SetAsrProvider(AsrProviderKind::DeepseekAsr)),
            CMD_ASR_OPENAI => Some(TrayCommand::SetAsrProvider(AsrProviderKind::OpenaiCompat)),
            CMD_ASR_TINY => Some(TrayCommand::SetAsrProvider(AsrProviderKind::TinyAsr)),
            CMD_TOGGLE_SOFT_VOICE_BOOST => Some(TrayCommand::ToggleSoftVoiceBoost),
            CMD_TOGGLE_SOUNDS => Some(TrayCommand::ToggleSounds),
            CMD_TOGGLE_AUTOSTART => Some(TrayCommand::ToggleLaunchAtStartup),
            CMD_OPEN_DATA_DIR => Some(TrayCommand::OpenDataDir),
            CMD_RELOAD_CONFIG => Some(TrayCommand::ReloadConfig),
            CMD_EXIT => Some(TrayCommand::Exit),
            _ => None,
        };
        if let Some(c) = cmd {
            let _ = cmd_tx.send(c);
        }
    }

    unsafe fn tray_wnd_proc_inner(
        hwnd: HWND,
        msg: u32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        if msg == WM_TRAY_CALLBACK {
            let mouse_msg = (l_param.0 as u32) & 0xFFFF;
            match mouse_msg {
                WM_LBUTTONDBLCLK => {
                    let tx = TRAY_RT.with(|cell| {
                        cell.try_borrow()
                            .ok()
                            .and_then(|b| b.as_ref().map(|rt| rt.cmd_tx.clone()))
                    });
                    if let Some(tx) = tx {
                        let _ = tx.send(TrayCommand::OpenUi);
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    // Clone handles and DROP the RefCell borrow BEFORE TrackPopupMenuEx enters
                    // its nested modal message loop (prevents RefCell re-entrancy panics!).
                    let menu_args = TRAY_RT.with(|cell| {
                        cell.try_borrow().ok().and_then(|b| {
                            b.as_ref().map(|rt| {
                                (rt.hwnd, Arc::clone(&rt.snapshot), rt.cmd_tx.clone())
                            })
                        })
                    });
                    if let Some((menu_hwnd, snapshot, cmd_tx)) = menu_args {
                        show_context_menu(menu_hwnd, &snapshot, &cmd_tx);
                    }
                }
                _ => {}
            }
            return LRESULT(0);
        }

        if msg == WM_TRAY_UPDATE_TIP {
            let tip_args = TRAY_RT.with(|cell| {
                cell.try_borrow()
                    .ok()
                    .and_then(|b| b.as_ref().map(|rt| (rt.hwnd, Arc::clone(&rt.snapshot))))
            });
            if let Some((tip_hwnd, snapshot)) = tip_args {
                update_tray_tip_parts(tip_hwnd, &snapshot);
            }
            return LRESULT(0);
        }

        if msg == WM_TRAY_SHUTDOWN {
            remove_tray_icon(hwnd);
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }

        if msg == WM_SETTINGCHANGE {
            if is_theme_setting_change(l_param) {
                refresh_tray_icon_non_reentrant(false);
            }
            return LRESULT(0);
        }

        if msg == WM_THEMECHANGED || msg == WM_DISPLAYCHANGE || msg == WM_DPICHANGED {
            refresh_tray_icon_non_reentrant(false);
            return DefWindowProcW(hwnd, msg, w_param, l_param);
        }

        if msg == WM_DESTROY {
            remove_tray_icon(hwnd);
            PostQuitMessage(0);
            return LRESULT(0);
        }

        // Check lock-free atomic FIRST so normal Windows messages (WM_ACTIVATE, WM_ENTERMENULOOP,
        // WM_INITMENUPOPUP, etc.) NEVER touch TRAY_RT at all.
        let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
        if tb_msg != 0 && msg == tb_msg {
            handle_taskbar_recreated_non_reentrant();
            return LRESULT(0);
        }

        DefWindowProcW(hwnd, msg, w_param, l_param)
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: HWND,
        msg: u32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        match catch_unwind(AssertUnwindSafe(|| {
            tray_wnd_proc_inner(hwnd, msg, w_param, l_param)
        })) {
            Ok(res) => res,
            Err(_) => {
                tracing::error!("Caught unexpected panic inside tray_wnd_proc (msg=0x{msg:x})");
                DefWindowProcW(hwnd, msg, w_param, l_param)
            }
        }
    }

    pub struct TrayHandle {
        hwnd_raw: isize,
        snapshot: Arc<RwLock<TraySnapshot>>,
        join_handle: Option<JoinHandle<()>>,
    }

    impl TrayHandle {
        pub fn start(
            initial_snapshot: TraySnapshot,
            cmd_tx: mpsc::UnboundedSender<TrayCommand>,
        ) -> Result<Self, String> {
            let snapshot = Arc::new(RwLock::new(initial_snapshot));
            let snap_clone = Arc::clone(&snapshot);
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<isize, String>>();

            let join_handle = thread::Builder::new()
                .name("tosay-win32-tray".to_string())
                .spawn(move || unsafe {
                    let hinstance = GetModuleHandleW(None).unwrap_or_default();
                    let class_name = w!("ToSayTrayHiddenWindowClass");

                    let wc = WNDCLASSEXW {
                        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                        lpfnWndProc: Some(tray_wnd_proc),
                        hInstance: hinstance.into(),
                        lpszClassName: class_name,
                        ..Default::default()
                    };
                    let _ = RegisterClassExW(&wc);

                    let hwnd = match CreateWindowExW(
                        Default::default(),
                        class_name,
                        w!("ToSayTrayHost"),
                        WS_OVERLAPPEDWINDOW,
                        0,
                        0,
                        0,
                        0,
                        None,
                        HMENU::default(),
                        hinstance,
                        None,
                    ) {
                        Ok(h) => h,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("CreateWindowExW tray failed: {e}")));
                            return;
                        }
                    };

                    let light_taskbar = detect_light_taskbar();
                    let icon_dpi = detect_taskbar_dpi();
                    let (hicon, owns_icon) =
                        load_crisp_tray_icon(hinstance, light_taskbar, icon_dpi);

                    let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
                    TASKBAR_CREATED_MSG.store(taskbar_created_msg, Ordering::Relaxed);

                    add_tray_icon_parts(hwnd, hicon, &snap_clone);

                    let rt = TrayRuntime {
                        hwnd,
                        hinstance,
                        hicon,
                        owns_icon,
                        light_taskbar,
                        icon_dpi,
                        snapshot: snap_clone,
                        cmd_tx,
                    };

                    TRAY_RT.with(|cell| {
                        if let Ok(mut b) = cell.try_borrow_mut() {
                            *b = Some(rt);
                        }
                    });

                    let _ = ready_tx.send(Ok(hwnd.0 as isize));

                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    TRAY_RT.with(|cell| {
                        if let Ok(mut b) = cell.try_borrow_mut() {
                            if let Some(rt) = b.take() {
                                if rt.owns_icon && !rt.hicon.0.is_null() {
                                    let _ = DestroyIcon(rt.hicon);
                                }
                            }
                        }
                    });
                    let _ = UnregisterClassW(class_name, hinstance);
                })
                .map_err(|e| format!("Failed spawning tray thread: {e}"))?;

            let hwnd_raw = ready_rx
                .recv()
                .map_err(|_| "Tray thread exited unexpectedly".to_string())??;

            Ok(Self {
                hwnd_raw,
                snapshot,
                join_handle: Some(join_handle),
            })
        }

        pub fn update_snapshot(&self, next: TraySnapshot) {
            if let Ok(mut guard) = self.snapshot.write() {
                *guard = next;
            }
            if self.hwnd_raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        HWND(self.hwnd_raw as *mut c_void),
                        WM_TRAY_UPDATE_TIP,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }

        pub fn shutdown(mut self) {
            self.stop_inner();
        }

        fn stop_inner(&mut self) {
            if self.hwnd_raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        HWND(self.hwnd_raw as *mut c_void),
                        WM_TRAY_SHUTDOWN,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                self.hwnd_raw = 0;
            }
            if let Some(handle) = self.join_handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for TrayHandle {
        fn drop(&mut self) {
            self.stop_inner();
        }
    }
    #[cfg(test)]
    pub(super) fn run_reentrancy_regression_check() {
        use windows::Win32::UI::WindowsAndMessaging::{
            WM_ACTIVATE, WM_ENTERMENULOOP, WM_EXITMENULOOP, WM_INITMENUPOPUP,
        };

        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let snapshot = Arc::new(RwLock::new(TraySnapshot::default()));
        TASKBAR_CREATED_MSG.store(0xC123, Ordering::Relaxed);

        TRAY_RT.with(|cell| {
            *cell.borrow_mut() = Some(TrayRuntime {
                hwnd: HWND(std::ptr::null_mut()),
                hinstance: HMODULE(std::ptr::null_mut()),
                hicon: HICON(std::ptr::null_mut()),
                owns_icon: false,
                light_taskbar: false,
                icon_dpi: 96,
                snapshot: Arc::clone(&snapshot),
                cmd_tx,
            });
        });

        // Simulate an active outer borrow (exact state that previously triggered BorrowMutError
        // when TrackPopupMenuEx synchronously dispatched WM_ACTIVATE/WM_ENTERMENULOOP).
        TRAY_RT.with(|cell| {
            let _held_borrow = cell.borrow();
            unsafe {
                for msg in [
                    WM_ACTIVATE,
                    WM_ENTERMENULOOP,
                    WM_INITMENUPOPUP,
                    WM_EXITMENULOOP,
                    WM_SETTINGCHANGE,
                    WM_THEMECHANGED,
                    WM_DISPLAYCHANGE,
                    0xC123, // simulated TaskbarCreated
                ] {
                    let _ = tray_wnd_proc(
                        HWND(std::ptr::null_mut()),
                        msg,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });

        TRAY_RT.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

#[cfg(windows)]
pub use platform::{DaemonSingleInstanceGuard, TrayHandle};

#[cfg(not(windows))]
pub struct DaemonSingleInstanceGuard;

#[cfg(not(windows))]
impl DaemonSingleInstanceGuard {
    pub fn acquire() -> Option<Self> {
        Some(Self)
    }
}

#[cfg(not(windows))]
pub struct TrayHandle;

#[cfg(not(windows))]
impl TrayHandle {
    pub fn start(
        _initial_snapshot: TraySnapshot,
        _cmd_tx: mpsc::UnboundedSender<TrayCommand>,
    ) -> Result<Self, String> {
        Ok(Self)
    }

    pub fn update_snapshot(&self, _next: TraySnapshot) {}
    pub fn shutdown(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_header_and_tooltip_concisely() {
        let snap = TraySnapshot {
            phase: DaemonPhase::Idle,
            asr_ready: true,
            today_chars: 1280,
            today_recordings: 24,
            active_asr_provider: AsrProviderKind::AliyunRealtime,
            collecting: false,
            polish_enabled: true,
            auto_learn_enabled: true,
            soft_voice_boost: true,
            sounds_enabled: true,
            launch_at_startup: false,
            pending_update_version: None,
            pending_failed_count: 0,
            latest_failed_duration_ms: 0,
        };
        assert_eq!(
            snap.header_summary(),
            "今日 1280 字 · 24 次 · 阿里云实时 · 润色开"
        );
        assert!(snap.tooltip_text().contains("就绪"));
        assert!(snap.tooltip_text().contains("1280"));
        assert!(!snap.tooltip_text().contains("有新版本"));
        assert!(!snap.tooltip_text().contains("失败录音"));
        assert!(TraySnapshot::default().soft_voice_boost);
        assert_eq!(TraySnapshot::default().pending_update_version, None);
        assert_eq!(tray_icon_resource_id(false), ICON_RES_TRAY_DARK);
        assert_eq!(tray_icon_resource_id(true), ICON_RES_TRAY_LIGHT);

        let failed_snap = TraySnapshot {
            pending_failed_count: 2,
            latest_failed_duration_ms: 14_200,
            ..snap
        };
        assert!(failed_snap.tooltip_text().contains("2 条失败录音待重试"));
    }

    #[test]
    fn tooltip_appends_pending_update_version_and_respects_127_limit() {
        let snap = TraySnapshot {
            pending_update_version: Some("0.1.10".to_string()),
            ..TraySnapshot::default()
        };
        let tip = snap.tooltip_text();
        assert!(tip.contains("有新版本 v0.1.10"), "unexpected tip: {tip}");
        assert!(tip.encode_utf16().count() <= 127);

        let long_snap = TraySnapshot {
            pending_update_version: Some("0.1.10-".to_string() + &"x".repeat(200)),
            ..TraySnapshot::default()
        };
        assert!(long_snap.tooltip_text().encode_utf16().count() <= 127);
    }

    #[cfg(windows)]
    #[test]
    fn tray_wnd_proc_survives_reentrant_menu_and_theme_messages_without_panic() {
        platform::run_reentrancy_regression_check();
    }
}
