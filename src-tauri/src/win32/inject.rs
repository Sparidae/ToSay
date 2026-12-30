use crate::models::{InjectOutcome, InjectionConfig};

/// Snapshot of the currently active foreground window and its UIPI elevation state.
#[derive(Debug, Clone, Default)]
pub struct TargetWindowInfo {
    pub hwnd: isize,
    pub focus_hwnd: isize,
    pub pid: u32,
    /// Lowercase process executable basename (e.g. `windowsterminal.exe`, `weixin.exe`, `antigravity.exe`).
    pub process_name: String,
    /// True when the target process runs at a higher Mandatory Integrity Level than ToSay
    /// (e.g. elevated Administrator window while ToSay is Medium Integrity), meaning `SendInput`
    /// will be blocked by Windows UIPI.
    pub is_uipi_blocked: bool,
}

impl TargetWindowInfo {
    fn can_paste_to(&self, foreground_hwnd: isize) -> bool {
        self.hwnd != 0 && self.hwnd == foreground_hwnd && !self.is_uipi_blocked
    }
}

#[derive(Debug, Clone)]
pub struct InjectResult {
    pub outcome: InjectOutcome,
    pub target_app: String,
    pub target_hwnd: isize,
}

/// Extracts the normalized executable basename from a full Windows path.
pub fn extract_process_basename(full_path: &str) -> String {
    let trimmed = full_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let name = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed);
    name.to_ascii_lowercase()
}

/// Pure integrity-level comparison helper for unit testing UIPI decisions.
pub fn is_blocked_by_integrity(self_rid: u32, target_rid: u32) -> bool {
    target_rid > self_rid
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::c_void;
    use std::thread;
    use std::time::{Duration, Instant};
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, GlobalFree, ERROR_ACCESS_DENIED, HANDLE, HGLOBAL,
    };
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
        QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
        KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RCONTROL,
        VK_RMENU, VK_RSHIFT, VK_RWIN, VK_V,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, GUITHREADINFO,
    };

    const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;
    const SECURITY_MANDATORY_HIGH_RID: u32 = 0x3000;
    const CLIPBOARD_RETRY_ATTEMPTS: usize = 12;
    const CLIPBOARD_RETRY_DELAY_MS: u64 = 10;

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    unsafe fn query_token_integrity_rid(token: HANDLE) -> Option<u32> {
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed);
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        )
        .is_err()
        {
            return None;
        }
        let tml = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let sid = tml.Label.Sid;
        if sid.0.is_null() {
            return None;
        }
        let count_ptr = GetSidSubAuthorityCount(sid);
        if count_ptr.is_null() {
            return None;
        }
        let count = *count_ptr as u32;
        if count == 0 {
            return None;
        }
        let rid_ptr = GetSidSubAuthority(sid, count - 1);
        if rid_ptr.is_null() {
            return None;
        }
        Some(*rid_ptr)
    }

    unsafe fn current_process_integrity_rid() -> u32 {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return SECURITY_MANDATORY_MEDIUM_RID;
        }
        let _guard = OwnedHandle(token);
        query_token_integrity_rid(token).unwrap_or(SECURITY_MANDATORY_MEDIUM_RID)
    }

    unsafe fn focused_hwnd() -> isize {
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(0, &mut info).is_ok() {
            info.hwndFocus.0 as isize
        } else {
            0
        }
    }

    unsafe fn target_has_focus(target: &TargetWindowInfo) -> bool {
        target.can_paste_to(GetForegroundWindow().0 as isize)
            && (target.focus_hwnd == 0 || target.focus_hwnd == focused_hwnd())
    }

    /// Captures the currently active foreground window, executable basename, and UIPI status.
    pub fn capture_foreground_window() -> TargetWindowInfo {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return TargetWindowInfo::default();
            }

            let focus_hwnd = focused_hwnd();
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return TargetWindowInfo {
                    hwnd: hwnd.0 as isize,
                    focus_hwnd,
                    ..Default::default()
                };
            }

            let self_pid = GetCurrentProcessId();
            let self_rid = current_process_integrity_rid();

            let hproc = match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(h) => OwnedHandle(h),
                Err(_) => {
                    let err = GetLastError();
                    // If we cannot even query limited info due to access denied while at Medium IL,
                    // assume elevated / protected target blocked by UIPI.
                    let blocked =
                        pid != self_pid && err == ERROR_ACCESS_DENIED && self_rid < SECURITY_MANDATORY_HIGH_RID;
                    return TargetWindowInfo {
                        hwnd: hwnd.0 as isize,
                        focus_hwnd,
                        pid,
                        process_name: String::new(),
                        is_uipi_blocked: blocked,
                    };
                }
            };

            let mut name_buf = vec![0u16; 1024];
            let mut len = name_buf.len() as u32;
            let process_name = if QueryFullProcessImageNameW(
                hproc.0,
                PROCESS_NAME_WIN32,
                PWSTR(name_buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok()
                && len > 0
            {
                let valid_len = (len as usize).min(name_buf.len());
                let full = String::from_utf16_lossy(&name_buf[..valid_len]);
                extract_process_basename(&full)
            } else {
                String::new()
            };

            let is_uipi_blocked = if pid == self_pid {
                false
            } else {
                let mut target_token = HANDLE::default();
                if OpenProcessToken(hproc.0, TOKEN_QUERY, &mut target_token).is_ok() {
                    let _tguard = OwnedHandle(target_token);
                    match query_token_integrity_rid(target_token) {
                        Some(target_rid) => is_blocked_by_integrity(self_rid, target_rid),
                        None => false,
                    }
                } else {
                    let err = GetLastError();
                    err == ERROR_ACCESS_DENIED && self_rid < SECURITY_MANDATORY_HIGH_RID
                }
            };

            TargetWindowInfo {
                hwnd: hwnd.0 as isize,
                focus_hwnd,
                pid,
                process_name,
                is_uipi_blocked,
            }
        }
    }

    unsafe fn open_clipboard_with_retry() -> bool {
        for _ in 0..CLIPBOARD_RETRY_ATTEMPTS {
            if OpenClipboard(None).is_ok() {
                return true;
            }
            thread::sleep(Duration::from_millis(CLIPBOARD_RETRY_DELAY_MS));
        }
        false
    }

    /// Reads current UTF-16 text from the Windows clipboard, if `CF_UNICODETEXT` is present.
    pub fn read_clipboard_text() -> Option<String> {
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
                return None;
            }
            if !open_clipboard_with_retry() {
                return None;
            }

            let text = (|| -> Option<String> {
                let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
                let hglobal = HGLOBAL(handle.0);
                let byte_size = GlobalSize(hglobal);
                if byte_size < 2 {
                    return Some(String::new());
                }
                let ptr = GlobalLock(hglobal) as *const u16;
                if ptr.is_null() {
                    return None;
                }
                let max_u16 = byte_size / std::mem::size_of::<u16>();
                let slice = std::slice::from_raw_parts(ptr, max_u16);
                let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                let result = String::from_utf16_lossy(&slice[..nul_pos]);
                let _ = GlobalUnlock(hglobal);
                Some(result)
            })();

            let _ = CloseClipboard();
            text
        }
    }

    /// Writes UTF-16 Unicode text (`CF_UNICODETEXT`) to the Windows clipboard with contention retries.
    pub fn write_clipboard_text(text: &str) -> Result<(), String> {
        write_clipboard_if_current(text, None)
    }

    fn write_clipboard_if_current(text: &str, expected_seq: Option<u32>) -> Result<(), String> {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0);
        let byte_len = wide.len() * std::mem::size_of::<u16>();

        unsafe {
            if !open_clipboard_with_retry() {
                return Err("无法打开系统剪贴板".to_string());
            }

            let res = (|| -> Result<(), String> {
                // Compare after OpenClipboard so another copy cannot race the restore.
                if expected_seq.is_some_and(|seq| seq != GetClipboardSequenceNumber()) {
                    return Ok(());
                }
                EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
                let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                    .map_err(|e| format!("GlobalAlloc failed: {e}"))?;
                let ptr = GlobalLock(hmem) as *mut u16;
                if ptr.is_null() {
                    let _ = GlobalFree(hmem);
                    return Err("GlobalLock failed".to_string());
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(hmem);
                if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.0)) {
                    let _ = GlobalFree(hmem);
                    return Err(format!("SetClipboardData failed: {e}"));
                }
                Ok(())
            })();

            let _ = CloseClipboard();
            res
        }
    }

    fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if key_up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn modifiers_pressed() -> bool {
        [
            VK_LSHIFT,
            VK_RSHIFT,
            VK_LMENU,
            VK_RMENU,
            VK_LWIN,
            VK_RWIN,
            VK_LCONTROL,
            VK_RCONTROL,
        ]
        .iter()
        .any(|vk| unsafe { GetAsyncKeyState(vk.0 as i32) < 0 })
    }

    unsafe fn send_ctrl_v_clean(target: &TargetWindowInfo, seq: u32) -> Result<(), String> {
        let paste_seq = [
            key_input(VK_LCONTROL, false),
            key_input(VK_V, false),
            key_input(VK_V, true),
            key_input(VK_LCONTROL, true),
        ];
        if !target_has_focus(target) || modifiers_pressed() || GetClipboardSequenceNumber() != seq {
            return Err("Focus, modifiers or clipboard changed before paste".into());
        }
        let sent = SendInput(&paste_seq, std::mem::size_of::<INPUT>() as i32);
        if sent != paste_seq.len() as u32 {
            return Err(format!(
                "SendInput sent only {sent}/{} events (possible UIPI block)",
                paste_seq.len()
            ));
        }
        Ok(())
    }

    /// Injects `text` into the currently focused window via lossless clipboard paste.
    ///
    /// - If the target lost focus or is elevated (UIPI blocked), copies text to clipboard and returns
    ///   `InjectOutcome::CopiedElevatedFallback`.
    /// - Otherwise backs up clipboard text, sets `CF_UNICODETEXT`, sends `Ctrl+V`, and restores
    ///   the backed-up clipboard after `clipboard_restore_delay_ms` ONLY if the clipboard sequence
    ///   number has not changed externally.
    pub fn inject_text(
        text: &str,
        config: &InjectionConfig,
        target: TargetWindowInfo,
    ) -> Result<InjectResult, String> {
        if text.is_empty() {
            return Ok(InjectResult {
                outcome: InjectOutcome::SkippedEmpty,
                target_app: target.process_name,
                target_hwnd: target.hwnd,
            });
        }

        // Do not synthesize key-up events for a held recording or cancel shortcut.
        let deadline = Instant::now() + Duration::from_secs(1);
        while modifiers_pressed() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        if modifiers_pressed() || !unsafe { target_has_focus(&target) } {
            write_clipboard_text(text)?;
            tracing::info!(
                "Auto-paste unavailable for {}; copied to clipboard",
                target.process_name
            );
            return Ok(InjectResult {
                outcome: InjectOutcome::CopiedElevatedFallback,
                target_app: target.process_name,
                target_hwnd: target.hwnd,
            });
        }

        let backup_text = if config.restore_clipboard {
            read_clipboard_text()
        } else {
            None
        };

        write_clipboard_text(text)?;
        let seq_after_write = unsafe { GetClipboardSequenceNumber() };

        // Brief settle pause so slow clipboard consumers (Terminal / Electron / WeChat) see fresh data.
        thread::sleep(Duration::from_millis(12));

        unsafe {
            if let Err(err) = send_ctrl_v_clean(&target, seq_after_write) {
                tracing::warn!("Auto-paste skipped or failed ({err}); keeping text in clipboard");
                return Ok(InjectResult {
                    outcome: InjectOutcome::CopiedElevatedFallback,
                    target_app: target.process_name,
                    target_hwnd: target.hwnd,
                });
            }
        }

        // Hold the FIFO slot until the target has had time to consume Ctrl+V,
        // including when there is no clipboard text to restore.
        let delay_ms = config.clipboard_restore_delay_ms.clamp(50, 3_000);
        thread::sleep(Duration::from_millis(delay_ms));
        if let Some(original) = backup_text {
            if let Err(err) = write_clipboard_if_current(&original, Some(seq_after_write)) {
                tracing::debug!("Clipboard restore skipped: {err}");
            }
        }

        Ok(InjectResult {
            outcome: InjectOutcome::Pasted,
            target_app: target.process_name,
            target_hwnd: target.hwnd,
        })
    }
}

#[cfg(windows)]
pub use platform::{
    capture_foreground_window, inject_text, read_clipboard_text, write_clipboard_text,
};

#[cfg(not(windows))]
pub fn capture_foreground_window() -> TargetWindowInfo {
    TargetWindowInfo::default()
}

#[cfg(not(windows))]
pub fn read_clipboard_text() -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn write_clipboard_text(_text: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(not(windows))]
pub fn inject_text(
    text: &str,
    _config: &InjectionConfig,
    _target: TargetWindowInfo,
) -> Result<InjectResult, String> {
    Ok(InjectResult {
        outcome: if text.is_empty() {
            InjectOutcome::SkippedEmpty
        } else {
            InjectOutcome::Pasted
        },
        target_app: String::new(),
        target_hwnd: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_windows_after_recording_prevents_paste() {
        let target = TargetWindowInfo {
            hwnd: 101,
            ..Default::default()
        };
        assert!(!target.can_paste_to(202));
    }

    #[test]
    fn extracts_lowercase_process_basename() {
        assert_eq!(
            extract_process_basename(r"C:\Program Files\WindowsApps\WindowsTerminal.exe"),
            "windowsterminal.exe"
        );
        assert_eq!(
            extract_process_basename(r"D:\Apps\WeChat\Weixin.exe"),
            "weixin.exe"
        );
        assert_eq!(
            extract_process_basename("Antigravity.exe"),
            "antigravity.exe"
        );
        assert_eq!(extract_process_basename("   "), "");
    }

    #[test]
    fn uipi_integrity_level_comparison() {
        const MEDIUM: u32 = 0x2000;
        const HIGH: u32 = 0x3000;
        const SYSTEM: u32 = 0x4000;

        assert!(!is_blocked_by_integrity(MEDIUM, MEDIUM));
        assert!(is_blocked_by_integrity(MEDIUM, HIGH));
        assert!(is_blocked_by_integrity(MEDIUM, SYSTEM));
        assert!(!is_blocked_by_integrity(HIGH, MEDIUM));
        assert!(!is_blocked_by_integrity(HIGH, HIGH));
        assert!(is_blocked_by_integrity(HIGH, SYSTEM));
    }
}
