use crate::models::{AsrProviderKind, OverlayConfig, OverlayPosition};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc as tokio_mpsc;

/// Interactive actions emitted by clickable non-activating overlay toasts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayAction {
    UndoLearning { batch_id: String },
    RetryFailedRecording { id: String },
}

#[derive(Debug, Clone)]
pub enum PendingStage {
    Transcribing(&'static str),
    Polishing(Arc<AtomicUsize>),
    Ready,
    Injecting,
}

#[derive(Debug, Clone)]
pub struct PendingCapsule {
    pub id: u64,
    pub started_at: Instant,
    pub stage: PendingStage,
    pub hint: String,
}

/// Visual states rendered by the pure Win32 layered capsule overlay.
#[derive(Debug, Clone)]
pub enum OverlayState {
    Hidden,
    PreparingMic { force_raw: bool },
    Recording { started_at: Instant, force_raw: bool },
    Transcribing {
        started_at: Instant,
        provider_label: String,
    },
    Polishing { started_at: Instant },
    ToastInfo { text: String, duration_ms: u64 },
    ToastSuccess { text: String, duration_ms: u64 },
    ToastLearning {
        batch_id: String,
        text: String,
        duration_ms: u64,
    },
    ToastFailedRecording {
        id: String,
        text: String,
        duration_ms: u64,
    },
    ToastError { text: String, duration_ms: u64 },
}

/// Concise Chinese label shown immediately while cold-starting WASAPI audio capture.
pub fn format_preparing_mic_label(force_raw: bool) -> &'static str {
    if force_raw {
        "纯识别 · 启动麦克风…"
    } else {
        "启动麦克风…"
    }
}

/// Concise Chinese ASR stage label rendered in the pure Win32 overlay capsule during Stage 1.
pub fn asr_provider_overlay_label(provider: AsrProviderKind) -> &'static str {
    match provider {
        AsrProviderKind::DeepseekAsr => "DeepSeek 语音识别",
        AsrProviderKind::AliyunRealtime => "百炼实时识别",
        AsrProviderKind::AliyunBatch => "百炼批式识别",
        AsrProviderKind::OpenaiCompat => "语音识别",
        AsrProviderKind::TinyAsr => "TinyASR 本地识别",
    }
}

/// Formats Stage 1 (ASR recognition) overlay label with its own independent elapsed timer:
/// e.g. `DeepSeek 语音识别 · 0.8s`, `百炼实时识别 · 0.3s`, `百炼批式识别 · 1.1s`, `语音识别 · 0.5s`.
pub fn format_transcribing_label(provider_label: &str, elapsed_secs: f32) -> String {
    let secs = if elapsed_secs.is_finite() {
        elapsed_secs.max(0.0)
    } else {
        0.0
    };
    let label = provider_label.trim();
    if label.is_empty() {
        format!("语音识别 · {secs:.1}s")
    } else {
        format!("{label} · {secs:.1}s")
    }
}

/// Formats Stage 2 (LLM streaming polish) overlay label showing BOTH live token count and
/// independent elapsed time: e.g. `去 Slop 润色 · 0 tok · 0.5s` -> `去 Slop 润色 · 28 tok · 0.4s`.
pub fn format_polishing_label(streamed_tokens: usize, elapsed_secs: f32) -> String {
    let secs = if elapsed_secs.is_finite() {
        elapsed_secs.max(0.0)
    } else {
        0.0
    };
    format!("去 Slop 润色 · {streamed_tokens} tok · {secs:.1}s")
}

/// Truncates overlay status text cleanly on UTF-8 character boundaries.
pub fn truncate_overlay_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push('…');
    out
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::mpsc::{self, Sender};
    use std::thread::{self, JoinHandle};
    use windows::core::{PCWSTR, w};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
        MonitorFromPoint, MonitorFromWindow, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
        MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    use windows::Win32::Graphics::GdiPlus::{
        FillModeAlternate, FontStyleRegular, GdipAddPathArc, GdipClosePathFigure, GdipCreateBitmapFromScan0,
        GdipCreateFont, GdipCreateFontFamilyFromName, GdipCreateFromHDC, GdipCreatePath,
        GdipCreatePen1, GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush,
        GdipDeleteFont, GdipDeleteFontFamily,
        GdipDeleteGraphics, GdipDeletePath, GdipDeletePen, GdipDeleteStringFormat, GdipDisposeImage,
        GdipDrawPath, GdipDrawString, GdipFillEllipse, GdipFillPath, GdipGetImageGraphicsContext,
        GdipGraphicsClear, GdipMeasureString, GdipSetSmoothingMode, GdipSetStringFormatAlign,
        GdipSetStringFormatLineAlign, GdipSetTextRenderingHint, GdiplusShutdown, GdiplusStartup,
        GdiplusStartupInput, GpBitmap, GpBrush, GpFont, GpFontFamily, GpGraphics, GpPath, GpPen,
        GpSolidFill, GpStringFormat, RectF, SmoothingModeAntiAlias, StringAlignmentCenter,
        StringAlignmentNear, TextRenderingHintAntiAliasGridFit, UnitPixel,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetForegroundWindow, GetMessageW, GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW,
        PostQuitMessage, RegisterClassExW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos,
        ShowWindow, TranslateMessage, UnregisterClassW, UpdateLayeredWindow, CS_HREDRAW,
        CS_VREDRAW, GWL_EXSTYLE, HMENU, IDC_ARROW, IDC_HAND, MA_NOACTIVATE, MSG, SWP_FRAMECHANGED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE,
        ULW_ALPHA, WM_APP, WM_DESTROY, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
        WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    /// `PixelFormat32bppPARGB` (premultiplied 32-bit BGRA required by `UpdateLayeredWindow`).
    const PIXEL_FORMAT_32BPP_PARGB: i32 = 0x000E_200B;
    const STRING_FORMAT_FLAGS_NO_WRAP: i32 = 0x1000;
    const WM_MOUSELEAVE: u32 = 0x02A3;

    const WM_OVERLAY_CMD: u32 = WM_APP + 20;
    const WM_OVERLAY_SHUTDOWN: u32 = WM_APP + 21;

    const TIMER_ANIM: usize = 1;
    const TIMER_AUTOHIDE: usize = 2;
    const ANIM_INTERVAL_MS: u32 = 33; // ~30 fps only while actively visible

    const BAR_COUNT: usize = 6;
    const BAR_WEIGHTS: [f32; BAR_COUNT] = [0.52, 0.84, 1.0, 0.90, 0.72, 0.46];

    // Notion minimalist palette (ARGB)
    const COLOR_PILL_BG: u32 = 0xFAFF_FFFF; // Crisp warm-white capsule
    const COLOR_PILL_BORDER: u32 = 0xFFE5_E5E3; // Subtle Notion hairline border
    const COLOR_TEXT_PRIMARY: u32 = 0xFF37_352F; // Notion primary ink
    const COLOR_TEXT_ERROR: u32 = 0xFFC6_3636; // Restrained crimson for error toast
    const COLOR_DOT_RECORDING: u32 = 0xFFE0_3E3E; // Muted crimson
    const COLOR_DOT_RAW: u32 = 0xFF23_83E2; // Soft slate blue
    const COLOR_DOT_TRANSCRIBING: u32 = 0xFFD9_730D; // Warm amber
    const COLOR_DOT_POLISHING: u32 = 0xFF0F_7B6C; // Calm sage green
    const COLOR_DOT_INFO: u32 = 0xFF23_83E2; // Soft slate blue
    const COLOR_BTN_BG: u32 = 0xFFF2_F2F0; // Notion subtle neutral button fill
    const COLOR_BTN_BG_HOVER: u32 = 0xFFE5_E5E1; // Notion subtle hover wash
    const COLOR_BTN_BORDER: u32 = 0xFFDC_DCD8; // Hairline button border

    enum OverlayCommand {
        SetState(OverlayState),
        SetPending(Vec<PendingCapsule>),
        SetCancelKey(String),
        SetDraft { collecting: bool, count: usize, armed: bool },
        UpdateConfig(OverlayConfig),
    }

    struct OverlayRuntime {
        hwnd: HWND,
        config: OverlayConfig,
        state: OverlayState,
        pending: Vec<PendingCapsule>,
        cancel_key: String,
        draft_count: Option<usize>,
        draft_armed: bool,
        raised_at: Option<Instant>,
        audio_level_bits: Arc<AtomicU32>,
        polish_tokens: Arc<AtomicUsize>,
        smoothed_bars: [f32; BAR_COUNT],
        anim_tick: u32,
        cmd_rx: mpsc::Receiver<OverlayCommand>,
        action_tx: tokio_mpsc::UnboundedSender<OverlayAction>,
        /// Cached anchor point when `NearCursor` is active so the pill does not jitter on every frame.
        anchor_cursor: Option<POINT>,
        /// Hit-test rectangle of the inline pill action button (`撤销` / `重试`) in client coords.
        action_btn_rect: Option<RECT>,
        /// Tracks whether `WS_EX_TRANSPARENT` is currently enabled (disabled ONLY for actionable toasts).
        is_click_through: bool,
        is_mouse_tracking: bool,
        hover_action_btn: bool,
    }

    thread_local! {
        static OVERLAY_RT: RefCell<Option<OverlayRuntime>> = const { RefCell::new(None) };
        /// Lock-free / borrow-free mirror of `hover_action_btn` so synchronous re-entrant `WM_SETCURSOR`
        /// messages during `ShowWindow`/`SetWindowPos` NEVER borrow `OVERLAY_RT`.
        static OVERLAY_HOVER_ACTION: Cell<bool> = const { Cell::new(false) };
    }

    fn with_alpha(argb: u32, alpha: u8) -> u32 {
        ((alpha as u32) << 24) | (argb & 0x00FF_FFFF)
    }

    unsafe fn add_rounded_rect_path(path: *mut GpPath, x: f32, y: f32, w: f32, h: f32, radius: f32) {
        let r = radius.min(w * 0.5).min(h * 0.5).max(0.5);
        let d = r * 2.0;
        let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
        let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
        let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
        let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
        let _ = GdipClosePathFigure(path);
    }

    unsafe fn fill_rounded_rect(
        g: *mut GpGraphics,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        radius: f32,
        argb: u32,
    ) {
        let mut path: *mut GpPath = std::ptr::null_mut();
        if GdipCreatePath(FillModeAlternate, &mut path).0 != 0 || path.is_null() {
            return;
        }
        add_rounded_rect_path(path, x, y, w, h, radius);
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(argb, &mut brush).0 == 0 && !brush.is_null() {
            let _ = GdipFillPath(g, brush as *mut GpBrush, path);
            let _ = GdipDeleteBrush(brush as *mut GpBrush);
        }
        let _ = GdipDeletePath(path);
    }

    unsafe fn stroke_rounded_rect(
        g: *mut GpGraphics,
        rect: RectF,
        radius: f32,
        argb: u32,
        stroke_w: f32,
    ) {
        let mut path: *mut GpPath = std::ptr::null_mut();
        if GdipCreatePath(FillModeAlternate, &mut path).0 != 0 || path.is_null() {
            return;
        }
        add_rounded_rect_path(path, rect.X, rect.Y, rect.Width, rect.Height, radius);
        let mut pen: *mut GpPen = std::ptr::null_mut();
        if GdipCreatePen1(argb, stroke_w, UnitPixel, &mut pen).0 == 0 && !pen.is_null() {
            let _ = GdipDrawPath(g, pen, path);
            let _ = GdipDeletePen(pen);
        }
        let _ = GdipDeletePath(path);
    }

    unsafe fn fill_circle(g: *mut GpGraphics, cx: f32, cy: f32, r: f32, argb: u32) {
        let mut brush: *mut GpSolidFill = std::ptr::null_mut();
        if GdipCreateSolidFill(argb, &mut brush).0 == 0 && !brush.is_null() {
            let _ = GdipFillEllipse(g, brush as *mut GpBrush, cx - r, cy - r, r * 2.0, r * 2.0);
            let _ = GdipDeleteBrush(brush as *mut GpBrush);
        }
    }

    unsafe fn create_ui_font(size_px: f32) -> (*mut GpFontFamily, *mut GpFont) {
        let mut family: *mut GpFontFamily = std::ptr::null_mut();
        let candidates = [w!("Microsoft YaHei UI"), w!("Segoe UI"), w!("Arial")];
        for name in candidates {
            if GdipCreateFontFamilyFromName(name, std::ptr::null_mut(), &mut family).0 == 0
                && !family.is_null()
            {
                break;
            }
        }
        if family.is_null() {
            return (std::ptr::null_mut(), std::ptr::null_mut());
        }
        let mut font: *mut GpFont = std::ptr::null_mut();
        let _ = GdipCreateFont(family, size_px, FontStyleRegular.0, UnitPixel, &mut font);
        (family, font)
    }

    unsafe fn measure_text_width(screen_dc: windows::Win32::Graphics::Gdi::HDC, font: *mut GpFont, text_w: &[u16]) -> f32 {
        if font.is_null() || text_w.is_empty() {
            return 80.0;
        }
        let mut g: *mut GpGraphics = std::ptr::null_mut();
        if GdipCreateFromHDC(screen_dc, &mut g).0 != 0 || g.is_null() {
            return 100.0;
        }
        let _ = GdipSetTextRenderingHint(g, TextRenderingHintAntiAliasGridFit);

        let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
        let _ = GdipCreateStringFormat(STRING_FORMAT_FLAGS_NO_WRAP, 0, &mut fmt);
        let layout = RectF {
            X: 0.0,
            Y: 0.0,
            Width: 1000.0,
            Height: 100.0,
        };
        let mut bounds = RectF::default();
        let _ = GdipMeasureString(
            g,
            PCWSTR(text_w.as_ptr()),
            text_w.len() as i32,
            font,
            &layout,
            fmt,
            &mut bounds,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        if !fmt.is_null() {
            let _ = GdipDeleteStringFormat(fmt);
        }
        let _ = GdipDeleteGraphics(g);
        bounds.Width.ceil()
    }

    unsafe fn target_monitor_work_and_dpi(
        position: OverlayPosition,
        anchor_cursor: Option<POINT>,
    ) -> (RECT, f32) {
        let hmon = match position {
            OverlayPosition::NearCursor => {
                let pt = anchor_cursor.unwrap_or_else(|| {
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    p
                });
                MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY)
            }
            OverlayPosition::BottomCenter => {
                let fg = GetForegroundWindow();
                if !fg.0.is_null() {
                    MonitorFromWindow(fg, MONITOR_DEFAULTTOPRIMARY)
                } else {
                    MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
                }
            }
        };

        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(hmon, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            }
        };

        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let scale = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 96
        {
            (dpi_x as f32 / 96.0).clamp(1.0, 3.0)
        } else {
            1.0
        };

        (work, scale)
    }

    impl OverlayRuntime {
        fn set_click_through(&mut self, click_through: bool) {
            if self.is_click_through == click_through {
                return;
            }
            self.is_click_through = click_through;
            unsafe {
                let mut ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
                if click_through {
                    ex |= WS_EX_TRANSPARENT.0 as isize;
                } else {
                    ex &= !(WS_EX_TRANSPARENT.0 as isize);
                }
                let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex);
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }

        fn set_hover_action(&mut self, hovered: bool) {
            self.hover_action_btn = hovered;
            OVERLAY_HOVER_ACTION.with(|c| c.set(hovered));
        }

        fn is_actionable_toast(&self) -> bool {
            matches!(
                self.state,
                OverlayState::ToastLearning { .. } | OverlayState::ToastFailedRecording { .. }
            )
        }

        fn has_foreground_task(&self) -> bool {
            matches!(
                self.state,
                OverlayState::PreparingMic { .. }
                    | OverlayState::Recording { .. }
                    | OverlayState::Transcribing { .. }
                    | OverlayState::Polishing { .. }
            )
        }

        fn apply_state(&mut self, next: OverlayState) {
            let auto_hide = match &next {
                OverlayState::ToastLearning { duration_ms, .. }
                | OverlayState::ToastFailedRecording { duration_ms, .. } => {
                    Some((*duration_ms).clamp(2_000, 15_000))
                }
                OverlayState::ToastInfo { duration_ms, .. }
                | OverlayState::ToastSuccess { duration_ms, .. }
                | OverlayState::ToastError { duration_ms, .. } => {
                    Some((*duration_ms).clamp(800, 8_000))
                }
                _ => None,
            };
            // An older task's notification must never replace the live mic.
            if auto_hide.is_some() && self.has_foreground_task() {
                return;
            }
            if matches!(next, OverlayState::PreparingMic { .. } | OverlayState::Recording { .. })
                && !self.has_foreground_task()
            {
                self.anchor_cursor = None;
                self.raised_at = (!self.pending.is_empty()).then(Instant::now);
            }
            if !matches!(next, OverlayState::Recording { .. }) {
                self.smoothed_bars = [0.0; BAR_COUNT];
            }
            self.state = next;
            self.set_hover_action(false);
            self.is_mouse_tracking = false;
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_AUTOHIDE);
                if let Some(ms) = auto_hide {
                    let _ = SetTimer(self.hwnd, TIMER_AUTOHIDE, ms as u32, None);
                }
            }
        }

        fn show_draft(&self) -> bool {
            self.pending.is_empty() && (self.draft_count.is_some() || self.draft_armed)
        }

        // Refresh only once per command batch. The queue outlives foreground hide / toast expiry.
        fn refresh(&mut self) {
            let animated = self.has_foreground_task() || !self.pending.is_empty();
            if !self.config.enabled
                || (!animated && matches!(self.state, OverlayState::Hidden) && !self.show_draft())
            {
                self.set_click_through(true);
                self.action_btn_rect = None;
                self.anchor_cursor = None;
                self.set_hover_action(false);
                unsafe {
                    let _ = KillTimer(self.hwnd, TIMER_ANIM);
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
                return;
            }
            self.set_click_through(!self.is_actionable_toast());
            if self.anchor_cursor.is_none() {
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                self.anchor_cursor = Some(pt);
            }
            self.render_and_present();
            unsafe {
                if animated {
                    let _ = SetTimer(self.hwnd, TIMER_ANIM, ANIM_INTERVAL_MS, None);
                } else {
                    let _ = KillTimer(self.hwnd, TIMER_ANIM);
                }
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }

        fn point_in_action_button(&self, x: i32, y: i32) -> bool {
            if let Some(r) = self.action_btn_rect {
                x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
            } else {
                false
            }
        }

        fn step_animation(&mut self) {
            self.anim_tick = self.anim_tick.wrapping_add(1);
            let raw_bits = f32::from_bits(self.audio_level_bits.load(Ordering::Relaxed));
            let raw_rms = if raw_bits.is_finite() {
                raw_bits.clamp(0.0, 1.0)
            } else {
                0.0
            };
            // Boost quiet speech curves smoothly so the mini waveform responds naturally.
            let boosted = raw_rms.powf(0.55).clamp(0.0, 1.0);
            let t = self.anim_tick as f32 * 0.24;

            for (idx, bar) in self.smoothed_bars.iter_mut().enumerate() {
                let wave = 0.5 + 0.5 * (t + idx as f32 * 0.95).sin();
                let target = (0.14 + boosted * 0.86) * BAR_WEIGHTS[idx] * (0.68 + 0.32 * wave);
                // Smooth attack/release EMA
                let alpha = if target > *bar { 0.48 } else { 0.24 };
                *bar = *bar + (target - *bar) * alpha;
            }
            self.render_and_present();
        }

        fn render_and_present(&mut self) {
            let foreground = !matches!(self.state, OverlayState::Hidden) || self.show_draft();
            if !self.config.enabled || (!foreground && self.pending.is_empty()) {
                return;
            }

            let (label, dot_color, text_color, show_bars, pulse_dot, action_btn_label) =
                match &self.state {
                    OverlayState::Hidden if self.draft_armed => (
                        "合稿待上屏".to_string(),
                        COLOR_DOT_POLISHING,
                        COLOR_TEXT_PRIMARY,
                        false,
                        false,
                        Some("Ctrl+Alt+Enter 上屏  ·  Esc 取消"),
                    ),
                    OverlayState::Hidden => (
                        format!("合稿 · 已收 {} 段", self.draft_count.unwrap_or_default()),
                        COLOR_DOT_INFO,
                        COLOR_TEXT_PRIMARY,
                        false,
                        false,
                        Some("暂不上屏"),
                    ),
                    OverlayState::PreparingMic { force_raw } => (
                        if self.draft_count.is_some() {
                            "合稿 · 启动麦克风…".to_string()
                        } else {
                            format_preparing_mic_label(*force_raw).to_string()
                        },
                        COLOR_DOT_TRANSCRIBING,
                        COLOR_TEXT_PRIMARY,
                        false,
                        true,
                        None,
                    ),
                    OverlayState::Recording {
                        started_at,
                        force_raw,
                    } => {
                        let secs = started_at.elapsed().as_secs_f32();
                        let label = if self.draft_count.is_some() {
                            format!("合稿 · 录音中 {secs:.1}s")
                        } else if *force_raw {
                            format!("纯识别 {:.1}s", secs)
                        } else {
                            format!("录音中 {:.1}s", secs)
                        };
                        let dot = if *force_raw {
                            COLOR_DOT_RAW
                        } else {
                            COLOR_DOT_RECORDING
                        };
                        (label, dot, COLOR_TEXT_PRIMARY, true, true, None)
                    }
                    OverlayState::Transcribing {
                        started_at,
                        provider_label,
                    } => {
                        let secs = started_at.elapsed().as_secs_f32();
                        (
                            format_transcribing_label(provider_label, secs),
                            COLOR_DOT_TRANSCRIBING,
                            COLOR_TEXT_PRIMARY,
                            false,
                            true,
                            None,
                        )
                    }
                    OverlayState::Polishing { started_at } => {
                        let tokens = self.polish_tokens.load(Ordering::Relaxed);
                        let secs = started_at.elapsed().as_secs_f32();
                        (
                            format_polishing_label(tokens, secs),
                            COLOR_DOT_POLISHING,
                            COLOR_TEXT_PRIMARY,
                            false,
                            true,
                            None,
                        )
                    }
                    OverlayState::ToastInfo { text, .. } => (
                        truncate_overlay_text(text, 34),
                        COLOR_DOT_INFO,
                        COLOR_TEXT_PRIMARY,
                        false,
                        false,
                        None,
                    ),
                    OverlayState::ToastSuccess { text, .. } => (
                        truncate_overlay_text(text, 38),
                        COLOR_DOT_POLISHING,
                        COLOR_TEXT_PRIMARY,
                        false,
                        false,
                        None,
                    ),
                    OverlayState::ToastLearning { text, .. } => (
                        truncate_overlay_text(text, 44),
                        COLOR_DOT_POLISHING,
                        COLOR_TEXT_PRIMARY,
                        false,
                        false,
                        Some("撤销"),
                    ),
                    OverlayState::ToastFailedRecording { text, .. } => (
                        truncate_overlay_text(text, 42),
                        COLOR_DOT_RECORDING,
                        COLOR_TEXT_ERROR,
                        false,
                        false,
                        Some("重试"),
                    ),
                    OverlayState::ToastError { text, .. } => (
                        truncate_overlay_text(text, 34),
                        COLOR_DOT_RECORDING,
                        COLOR_TEXT_ERROR,
                        false,
                        false,
                        None,
                    ),
                };
            let foreground_hint = match &self.state {
                _ if self.cancel_key.is_empty() && self.has_foreground_task() => String::new(),
                OverlayState::PreparingMic { .. }
                | OverlayState::Recording { .. }
                | OverlayState::Transcribing { .. } => format!("{} 取消", self.cancel_key),
                OverlayState::Polishing { .. } => format!("{} 原文", self.cancel_key),
                _ => action_btn_label.unwrap_or("").to_owned(),
            };

            unsafe {
                let (work, scale) =
                    target_monitor_work_and_dpi(self.config.position, self.anchor_cursor);

                let screen_dc = GetDC(None);
                if screen_dc.0.is_null() {
                    return;
                }

                let font_px = 13.0 * scale;
                let (font_family, font) = create_ui_font(font_px);
                let (btn_font_family, btn_font) = create_ui_font(12.0 * scale);
                let btn_gap = 10.0 * scale;
                let btn_pad_x = 9.0 * scale;
                let btn_h = (22.0 * scale).round();
                let pad_left = 14.0 * scale;
                let dot_diam = 8.0 * scale;
                let gap = 9.0 * scale;
                let bar_w = 2.6 * scale;
                let bar_gap = 2.5 * scale;
                let bars_total_w = BAR_COUNT as f32 * bar_w + (BAR_COUNT - 1) as f32 * bar_gap + gap;
                let pill_h = (36.0 * scale).round();
                let stride = (44.0 * scale).round();
                let shadow_pad = (10.0 * scale).round();

                struct Pill {
                    label: Vec<u16>,
                    badge: Vec<u16>,
                    dot: u32,
                    ink: u32,
                    bars: bool,
                    pulse: bool,
                    width: f32,
                    badge_width: f32,
                }

                // Row zero stays pinned; older segments stack away from the active mic.
                let mut pills = Vec::new();
                let mut add = |text: String, dot, ink, bars, pulse, hint: &str| {
                    let label: Vec<u16> = text.encode_utf16().collect();
                    let badge: Vec<u16> = hint.encode_utf16().collect();
                    let badge_width = if badge.is_empty() {
                        0.0
                    } else {
                        let bw = measure_text_width(screen_dc, btn_font, &badge);
                        (bw + btn_pad_x * 2.0).max(42.0 * scale).round()
                    };
                    let text_width = measure_text_width(screen_dc, font, &label);
                    let tail = if badge.is_empty() {
                        15.0 * scale
                    } else {
                        btn_gap + badge_width + 10.0 * scale
                    };
                    let width = pad_left + dot_diam + gap + text_width + tail
                        + if bars { bars_total_w } else { 0.0 };
                    pills.push(Pill {
                        label,
                        badge,
                        dot,
                        ink,
                        bars,
                        pulse,
                        badge_width,
                        width: width.clamp(112.0 * scale, 540.0 * scale).round(),
                    });
                };
                if foreground {
                    add(label, dot_color, text_color, show_bars, pulse_dot, &foreground_hint);
                }
                let mut folded = 0;
                for (i, row) in self.pending.iter().enumerate().rev() {
                    // Keep the oldest, newest and shortcut targets visible on long queues.
                    if self.pending.len() > 4
                        && i != 0
                        && i + 1 < self.pending.len()
                        && row.hint.is_empty()
                    {
                        folded += 1;
                        continue;
                    }
                    if folded > 0 {
                        add(
                            format!("另有 {folded} 段排队中"),
                            COLOR_DOT_INFO,
                            COLOR_TEXT_PRIMARY,
                            false,
                            false,
                            "",
                        );
                        folded = 0;
                    }
                    let secs = row.started_at.elapsed().as_secs_f32();
                    let (status, color) = match &row.stage {
                        PendingStage::Transcribing(provider) => (
                            format_transcribing_label(provider, secs),
                            COLOR_DOT_TRANSCRIBING,
                        ),
                        PendingStage::Polishing(tokens) => (
                            format!("润色中 · {} tok · {secs:.1}s", tokens.load(Ordering::Relaxed)),
                            COLOR_DOT_POLISHING,
                        ),
                        PendingStage::Ready => ("等待上屏".into(), COLOR_DOT_INFO),
                        PendingStage::Injecting => ("正在上屏".into(), COLOR_DOT_POLISHING),
                    };
                    let pulse = matches!(
                        row.stage,
                        PendingStage::Transcribing(_) | PendingStage::Polishing(_)
                    );
                    add(
                        format!("#{}  {status}", row.id),
                        color,
                        COLOR_TEXT_PRIMARY,
                        false,
                        pulse,
                        &row.hint,
                    );
                }
                let width = pills.iter().map(|row| row.width).fold(0.0, f32::max);
                let stack_h = (pills.len() - 1) as f32 * stride;
                let bmp_w = (width + shadow_pad * 2.0) as i32;
                let bmp_h = (pill_h + stack_h + shadow_pad * 2.0) as i32;
                let cursor_y = self.anchor_cursor.map_or(work.bottom, |pt| pt.y) + (20.0 * scale) as i32;
                let stack_down = self.config.position == OverlayPosition::NearCursor
                    && cursor_y - (stack_h as i32) < work.top + 8;
                let slide = self.raised_at.map_or(0.0, |at| {
                    let remaining = (1.0 - at.elapsed().as_secs_f32() / 0.18).max(0.0);
                    (8.0 * scale * remaining.powi(3)).round()
                });

                let mem_dc = CreateCompatibleDC(screen_dc);
                if mem_dc.0.is_null() {
                    if !btn_font.is_null() {
                        let _ = GdipDeleteFont(btn_font);
                    }
                    if !btn_font_family.is_null() {
                        let _ = GdipDeleteFontFamily(btn_font_family);
                    }
                    if !font.is_null() {
                        let _ = GdipDeleteFont(font);
                    }
                    if !font_family.is_null() {
                        let _ = GdipDeleteFontFamily(font_family);
                    }
                    let _ = ReleaseDC(None, screen_dc);
                    return;
                }

                let bmi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: bmp_w,
                        biHeight: -bmp_h, // Top-down DIB so GDI+ y=0 matches top edge
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        biSizeImage: 0,
                        biXPelsPerMeter: 0,
                        biYPelsPerMeter: 0,
                        biClrUsed: 0,
                        biClrImportant: 0,
                    },
                    bmiColors: [Default::default()],
                };

                let mut bits: *mut c_void = std::ptr::null_mut();
                let hbitmap: HBITMAP = match CreateDIBSection(
                    mem_dc,
                    &bmi,
                    DIB_RGB_COLORS,
                    &mut bits,
                    None,
                    0,
                ) {
                    Ok(b) => b,
                    Err(_) => {
                        let _ = DeleteDC(mem_dc);
                        if !btn_font.is_null() {
                            let _ = GdipDeleteFont(btn_font);
                        }
                        if !btn_font_family.is_null() {
                            let _ = GdipDeleteFontFamily(btn_font_family);
                        }
                        if !font.is_null() {
                            let _ = GdipDeleteFont(font);
                        }
                        if !font_family.is_null() {
                            let _ = GdipDeleteFontFamily(font_family);
                        }
                        let _ = ReleaseDC(None, screen_dc);
                        return;
                    }
                };

                let mut computed_action_rect: Option<RECT> = None;

                if !bits.is_null() {
                    let mut gp_bitmap: *mut GpBitmap = std::ptr::null_mut();
                    let status = GdipCreateBitmapFromScan0(
                        bmp_w,
                        bmp_h,
                        bmp_w * 4,
                        PIXEL_FORMAT_32BPP_PARGB,
                        Some(bits as *const u8),
                        &mut gp_bitmap,
                    );
                    if status.0 == 0 && !gp_bitmap.is_null() {
                        let mut g: *mut GpGraphics = std::ptr::null_mut();
                        if GdipGetImageGraphicsContext(gp_bitmap as *mut _, &mut g).0 == 0
                            && !g.is_null()
                        {
                            let _ = GdipGraphicsClear(g, 0x0000_0000);
                            let _ = GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
                            let _ = GdipSetTextRenderingHint(g, TextRenderingHintAntiAliasGridFit);

                            for (index, row) in pills.iter().enumerate().rev() {
                                let pill_w = row.width;
                                let px = ((bmp_w as f32 - pill_w) * 0.5).round();
                                let offset = index as f32 * stride
                                    - if foreground && index > 0 { slide } else { 0.0 };
                                let inset = if index == 0 { 0.0 } else { (2.0 * scale).round() };
                                let py = shadow_pad + inset
                                    + if stack_down { offset } else { stack_h - offset };
                                let pill_h = pill_h - 2.0 * inset;
                                let dot_color = row.dot;
                                let text_color = if index == 0 { row.ink } else { 0xFF5D_5B55 };
                                let show_bars = row.bars;
                                let pulse_dot = row.pulse;
                                let label_w = &row.label;
                                let action_label_w = &row.badge;
                                let show_action_btn = !action_label_w.is_empty();
                                let actionable = index == 0 && self.is_actionable_toast();
                                let btn_w = row.badge_width;
                                let pad_right = if show_action_btn { 10.0 * scale } else { 15.0 * scale };
                                let radius = pill_h * 0.5;

                                // Soft multi-layer Notion drop shadow
                                for (spread, dy, alpha) in [
                                    (3.5 * scale, 3.0 * scale, 10u8),
                                    (2.2 * scale, 2.0 * scale, 14u8),
                                    (1.0 * scale, 1.0 * scale, 18u8),
                                ] {
                                    fill_rounded_rect(
                                        g,
                                        px - spread * 0.5,
                                        py + dy - spread * 0.3,
                                        pill_w + spread,
                                        pill_h + spread * 0.6,
                                        radius + spread * 0.4,
                                        with_alpha(0x000F_0F0F, alpha),
                                    );
                                }

                                // Crisp white capsule + subtle Notion #E5E5E3 border
                                fill_rounded_rect(g, px, py, pill_w, pill_h, radius, COLOR_PILL_BG);
                                stroke_rounded_rect(
                                    g,
                                    RectF {
                                        X: px + 0.5,
                                        Y: py + 0.5,
                                        Width: pill_w - 1.0,
                                        Height: pill_h - 1.0,
                                    },
                                    radius - 0.5,
                                    COLOR_PILL_BORDER,
                                    (1.0 * scale).max(1.0),
                                );

                                let cy = py + pill_h * 0.5;
                                let mut cursor_x = px + pad_left;

                                // Status dot (+ soft breathing halo when active)
                                let dot_cx = cursor_x + dot_diam * 0.5;
                                if pulse_dot {
                                    let pulse =
                                        0.5 + 0.5 * (self.anim_tick as f32 * 0.16).sin();
                                    let halo_r = dot_diam * (0.62 + 0.32 * pulse);
                                    let halo_alpha = (38.0 + 44.0 * pulse) as u8;
                                    fill_circle(g, dot_cx, cy, halo_r, with_alpha(dot_color, halo_alpha));
                                }
                                fill_circle(g, dot_cx, cy, dot_diam * 0.5, dot_color);
                                cursor_x += dot_diam + gap;

                                // 6 smooth animated audio-level capsule bars while recording
                                if show_bars {
                                    let min_h = 3.5 * scale;
                                    let max_h = 16.0 * scale;
                                    let bar_color = with_alpha(dot_color, 210);
                                    for &level in &self.smoothed_bars {
                                        let bh = (min_h + level.clamp(0.0, 1.0) * (max_h - min_h))
                                            .clamp(min_h, max_h);
                                        let by = cy - bh * 0.5;
                                        fill_rounded_rect(
                                            g,
                                            cursor_x,
                                            by,
                                            bar_w,
                                            bh,
                                            bar_w * 0.5,
                                            bar_color,
                                        );
                                        cursor_x += bar_w + bar_gap;
                                    }
                                    cursor_x += gap - bar_gap;
                                }

                                // Crisp anti-aliased Chinese/Latin status label
                                let text_right_edge = if show_action_btn {
                                    px + pill_w - pad_right - btn_w - btn_gap + 4.0 * scale
                                } else {
                                    px + pill_w - pad_right + 4.0 * scale
                                };
                                if !font.is_null() {
                                    let mut fmt: *mut GpStringFormat = std::ptr::null_mut();
                                    let _ = GdipCreateStringFormat(STRING_FORMAT_FLAGS_NO_WRAP, 0, &mut fmt);
                                    if !fmt.is_null() {
                                        let _ = GdipSetStringFormatAlign(fmt, StringAlignmentNear);
                                        let _ = GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);
                                    }
                                    let mut text_brush: *mut GpSolidFill = std::ptr::null_mut();
                                    if GdipCreateSolidFill(text_color, &mut text_brush).0 == 0
                                        && !text_brush.is_null()
                                    {
                                        let text_rect = RectF {
                                            X: cursor_x,
                                            Y: py + 0.5 * scale,
                                            Width: (text_right_edge - cursor_x).max(20.0),
                                            Height: pill_h,
                                        };
                                        let _ = GdipDrawString(
                                            g,
                                            PCWSTR(label_w.as_ptr()),
                                            label_w.len() as i32,
                                            font,
                                            &text_rect,
                                            fmt,
                                            text_brush as *mut GpBrush,
                                        );
                                        let _ = GdipDeleteBrush(text_brush as *mut GpBrush);
                                    }
                                    if !fmt.is_null() {
                                        let _ = GdipDeleteStringFormat(fmt);
                                    }
                                }

                                // Shortcut badges are informational. Only toast actions accept clicks.
                                if show_action_btn {
                                    let bx = (px + pill_w - pad_right - btn_w).round();
                                    let by = (cy - btn_h * 0.5).round();
                                    let br = (6.0 * scale).min(btn_h * 0.5);
                                    let bg = if actionable && self.hover_action_btn {
                                        COLOR_BTN_BG_HOVER
                                    } else {
                                        COLOR_BTN_BG
                                    };
                                    fill_rounded_rect(g, bx, by, btn_w, btn_h, br, bg);
                                    stroke_rounded_rect(
                                        g,
                                        RectF {
                                            X: bx + 0.5,
                                            Y: by + 0.5,
                                            Width: btn_w - 1.0,
                                            Height: btn_h - 1.0,
                                        },
                                        br,
                                        COLOR_BTN_BORDER,
                                        (1.0 * scale).max(1.0),
                                    );

                                    if !btn_font.is_null() {
                                        let mut bfmt: *mut GpStringFormat = std::ptr::null_mut();
                                        let _ = GdipCreateStringFormat(
                                            STRING_FORMAT_FLAGS_NO_WRAP,
                                            0,
                                            &mut bfmt,
                                        );
                                        if !bfmt.is_null() {
                                            let _ = GdipSetStringFormatAlign(bfmt, StringAlignmentCenter);
                                            let _ =
                                                GdipSetStringFormatLineAlign(bfmt, StringAlignmentCenter);
                                        }
                                        let mut bbrush: *mut GpSolidFill = std::ptr::null_mut();
                                        let key_color = if actionable { COLOR_TEXT_PRIMARY } else { 0xFF68_665F };
                                        if GdipCreateSolidFill(key_color, &mut bbrush).0 == 0
                                            && !bbrush.is_null()
                                        {
                                            let brect = RectF {
                                                X: bx,
                                                Y: by + 0.5 * scale,
                                                Width: btn_w,
                                                Height: btn_h,
                                            };
                                            let _ = GdipDrawString(
                                                g,
                                                PCWSTR(action_label_w.as_ptr()),
                                                action_label_w.len() as i32,
                                                btn_font,
                                                &brect,
                                                bfmt,
                                                bbrush as *mut GpBrush,
                                            );
                                            let _ = GdipDeleteBrush(bbrush as *mut GpBrush);
                                        }
                                        if !bfmt.is_null() {
                                            let _ = GdipDeleteStringFormat(bfmt);
                                        }
                                    }

                                    if actionable {
                                        computed_action_rect = Some(RECT {
                                            left: bx.floor() as i32,
                                            top: by.floor() as i32,
                                            right: (bx + btn_w).ceil() as i32,
                                            bottom: (by + btn_h).ceil() as i32,
                                        });
                                    }
                                }
                            }
                            let _ = GdipDeleteGraphics(g);
                        }
                        let _ = GdipDisposeImage(gp_bitmap as *mut _);
                    }
                }

                self.action_btn_rect = computed_action_rect;

                // Compute screen coordinates
                let margin_bottom = (28.0 * scale) as i32;
                let (dst_x, dst_y) = match self.config.position {
                    OverlayPosition::BottomCenter => {
                        let work_w = work.right - work.left;
                        let x = work.left + (work_w - bmp_w) / 2;
                        let y = work.bottom - bmp_h - margin_bottom + shadow_pad as i32;
                        (x, y)
                    }
                    OverlayPosition::NearCursor => {
                        let pt = self.anchor_cursor.unwrap_or(POINT {
                            x: (work.left + work.right) / 2,
                            y: work.bottom - bmp_h - margin_bottom,
                        });
                        let raw_x = pt.x - bmp_w / 2;
                        let raw_y = cursor_y - if stack_down { 0 } else { stack_h as i32 };
                        let min_x = work.left + 8;
                        let max_x = (work.right - bmp_w - 8).max(min_x);
                        let min_y = work.top + 8;
                        let max_y = (work.bottom - bmp_h - 8).max(min_y);
                        (raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y))
                    }
                };

                let old_obj: HGDIOBJ = SelectObject(mem_dc, HGDIOBJ(hbitmap.0));
                let dst_pt = POINT { x: dst_x, y: dst_y };
                let size = SIZE {
                    cx: bmp_w,
                    cy: bmp_h,
                };
                let src_pt = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };

                let _ = UpdateLayeredWindow(
                    self.hwnd,
                    screen_dc,
                    Some(&dst_pt),
                    Some(&size),
                    mem_dc,
                    Some(&src_pt),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );

                let _ = SelectObject(mem_dc, old_obj);
                let _ = DeleteObject(HGDIOBJ(hbitmap.0));
                let _ = DeleteDC(mem_dc);
                if !btn_font.is_null() {
                    let _ = GdipDeleteFont(btn_font);
                }
                if !btn_font_family.is_null() {
                    let _ = GdipDeleteFontFamily(btn_font_family);
                }
                if !font.is_null() {
                    let _ = GdipDeleteFont(font);
                }
                if !font_family.is_null() {
                    let _ = GdipDeleteFontFamily(font_family);
                }
                let _ = ReleaseDC(None, screen_dc);
            }
        }
    }

    unsafe fn overlay_wnd_proc_inner(
        hwnd: HWND,
        msg: u32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_OVERLAY_CMD => {
                OVERLAY_RT.with(|cell| {
                    if let Ok(mut b) = cell.try_borrow_mut() {
                        if let Some(rt) = b.as_mut() {
                            while let Ok(cmd) = rt.cmd_rx.try_recv() {
                                match cmd {
                                    OverlayCommand::SetState(state) => rt.apply_state(state),
                                    OverlayCommand::SetPending(rows) => rt.pending = rows,
                                    OverlayCommand::SetCancelKey(key) => rt.cancel_key = key,
                                    OverlayCommand::SetDraft { collecting, count, armed } => {
                                        rt.draft_count = collecting.then_some(count);
                                        rt.draft_armed = armed;
                                    }
                                    OverlayCommand::UpdateConfig(cfg) => rt.config = cfg,
                                }
                            }
                            rt.refresh();
                        }
                    }
                });
                LRESULT(0)
            }
            WM_OVERLAY_SHUTDOWN => {
                OVERLAY_RT.with(|cell| {
                    if let Ok(mut b) = cell.try_borrow_mut() {
                        if let Some(rt) = b.as_mut() {
                            rt.pending.clear();
                            rt.draft_count = None;
                            rt.draft_armed = false;
                            rt.apply_state(OverlayState::Hidden);
                            rt.refresh();
                        }
                    }
                });
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => {
                // Clicking the inline `撤销` button must NEVER steal keyboard focus from the user's app!
                LRESULT(MA_NOACTIVATE as isize)
            }
            WM_MOUSEMOVE => {
                let x = (l_param.0 & 0xFFFF) as i16 as i32;
                let y = ((l_param.0 >> 16) & 0xFFFF) as i16 as i32;
                OVERLAY_RT.with(|cell| {
                    if let Ok(mut b) = cell.try_borrow_mut() {
                        if let Some(rt) = b.as_mut() {
                            if !rt.is_mouse_tracking {
                                let mut tme = TRACKMOUSEEVENT {
                                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                                    dwFlags: TME_LEAVE,
                                    hwndTrack: hwnd,
                                    dwHoverTime: 0,
                                };
                                if TrackMouseEvent(&mut tme).is_ok() {
                                    rt.is_mouse_tracking = true;
                                }
                                // Pause auto-hide while the cursor hovers over an actionable toast.
                                if rt.is_actionable_toast() {
                                    let _ = KillTimer(hwnd, TIMER_AUTOHIDE);
                                }
                            }
                            let hovered = rt.point_in_action_button(x, y);
                            if hovered != rt.hover_action_btn {
                                rt.set_hover_action(hovered);
                                rt.render_and_present();
                            }
                        }
                    }
                });
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                OVERLAY_RT.with(|cell| {
                    if let Ok(mut b) = cell.try_borrow_mut() {
                        if let Some(rt) = b.as_mut() {
                            rt.is_mouse_tracking = false;
                            if rt.hover_action_btn {
                                rt.set_hover_action(false);
                                rt.render_and_present();
                            }
                            if rt.is_actionable_toast() {
                                let _ = SetTimer(hwnd, TIMER_AUTOHIDE, 2_500, None);
                            }
                        }
                    }
                });
                LRESULT(0)
            }
            WM_SETCURSOR => {
                // Reads borrow-free `Cell<bool>` so synchronous re-entrant WM_SETCURSOR during
                // ShowWindow/SetWindowPos can NEVER trigger a RefCell BorrowError.
                let use_hand = OVERLAY_HOVER_ACTION.with(Cell::get);
                let cursor_id = if use_hand { IDC_HAND } else { IDC_ARROW };
                if let Ok(cursor) = LoadCursorW(None, cursor_id) {
                    let _ = SetCursor(cursor);
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, w_param, l_param)
            }
            WM_LBUTTONDOWN => {
                let x = (l_param.0 & 0xFFFF) as i16 as i32;
                let y = ((l_param.0 >> 16) & 0xFFFF) as i16 as i32;
                OVERLAY_RT.with(|cell| {
                    if let Ok(mut b) = cell.try_borrow_mut() {
                        if let Some(rt) = b.as_mut() {
                            if rt.point_in_action_button(x, y) {
                                let action = match &rt.state {
                                    OverlayState::ToastLearning { batch_id, .. } => {
                                        Some(OverlayAction::UndoLearning {
                                            batch_id: batch_id.clone(),
                                        })
                                    }
                                    OverlayState::ToastFailedRecording { id, .. } => {
                                        Some(OverlayAction::RetryFailedRecording { id: id.clone() })
                                    }
                                    _ => None,
                                };
                                if let Some(act) = action {
                                    let feedback = match &act {
                                        OverlayAction::UndoLearning { .. } => "已撤销",
                                        OverlayAction::RetryFailedRecording { .. } => "正在重新识别…",
                                    };
                                    let _ = rt.action_tx.send(act);
                                    rt.apply_state(OverlayState::ToastInfo {
                                        text: feedback.to_string(),
                                        duration_ms: 1_800,
                                    });
                                    rt.refresh();
                                }
                            }
                        }
                    }
                });
                LRESULT(0)
            }
            WM_TIMER => {
                OVERLAY_RT.with(|cell| {
                    if let Ok(mut b) = cell.try_borrow_mut() {
                        if let Some(rt) = b.as_mut() {
                            match w_param.0 {
                                TIMER_ANIM => rt.step_animation(),
                                TIMER_AUTOHIDE if !rt.has_foreground_task() => {
                                    rt.apply_state(OverlayState::Hidden);
                                    rt.refresh();
                                }
                                _ => {}
                            }
                        }
                    }
                });
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w_param, l_param),
        }
    }

    unsafe extern "system" fn overlay_wnd_proc(
        hwnd: HWND,
        msg: u32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        match catch_unwind(AssertUnwindSafe(|| {
            overlay_wnd_proc_inner(hwnd, msg, w_param, l_param)
        })) {
            Ok(res) => res,
            Err(_) => {
                tracing::error!("Caught unexpected panic inside overlay_wnd_proc (msg=0x{msg:x})");
                DefWindowProcW(hwnd, msg, w_param, l_param)
            }
        }
    }

    /// Thread-safe, non-blocking handle controlling the pure Win32 GDI+ layered overlay window.
    pub struct OverlayHandle {
        hwnd_raw: isize,
        cmd_tx: Sender<OverlayCommand>,
        audio_level_bits: Arc<AtomicU32>,
        polish_tokens: Arc<AtomicUsize>,
        join_handle: Option<JoinHandle<()>>,
    }

    impl OverlayHandle {
        pub fn start(
            initial_config: OverlayConfig,
            action_tx: tokio_mpsc::UnboundedSender<OverlayAction>,
        ) -> Result<Self, String> {
            let audio_level_bits = Arc::new(AtomicU32::new(0.0f32.to_bits()));
            let level_clone = Arc::clone(&audio_level_bits);
            let polish_tokens = Arc::new(AtomicUsize::new(0));
            let polish_tokens_clone = Arc::clone(&polish_tokens);
            let (cmd_tx, cmd_rx) = mpsc::channel::<OverlayCommand>();
            let (ready_tx, ready_rx) = mpsc::channel::<Result<isize, String>>();

            let join_handle = thread::Builder::new()
                .name("tosay-win32-overlay".to_string())
                .spawn(move || unsafe {
                    // Initialize GDI+ on the overlay UI thread.
                    let mut gdip_token: usize = 0;
                    let startup = GdiplusStartupInput {
                        GdiplusVersion: 1,
                        DebugEventCallback: 0,
                        SuppressBackgroundThread: false.into(),
                        SuppressExternalCodecs: false.into(),
                    };
                    if GdiplusStartup(&mut gdip_token, &startup, std::ptr::null_mut()).0 != 0 {
                        let _ = ready_tx.send(Err("GdiplusStartup failed".to_string()));
                        return;
                    }

                    let hinstance = GetModuleHandleW(None).unwrap_or_default();
                    let class_name = w!("ToSayOverlayCapsuleClass");

                    let wc = WNDCLASSEXW {
                        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                        style: CS_HREDRAW | CS_VREDRAW,
                        lpfnWndProc: Some(overlay_wnd_proc),
                        hInstance: hinstance.into(),
                        lpszClassName: class_name,
                        ..Default::default()
                    };
                    let _ = RegisterClassExW(&wc);

                    let ex_style = WS_EX_NOACTIVATE
                        | WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_LAYERED
                        | WS_EX_TRANSPARENT;

                    let hwnd = match CreateWindowExW(
                        ex_style,
                        class_name,
                        w!("ToSayOverlay"),
                        WS_POPUP,
                        0,
                        0,
                        1,
                        1,
                        None,
                        HMENU::default(),
                        hinstance,
                        None,
                    ) {
                        Ok(h) => h,
                        Err(e) => {
                            GdiplusShutdown(gdip_token);
                            let _ = ready_tx.send(Err(format!("CreateWindowExW overlay failed: {e}")));
                            return;
                        }
                    };

                    OVERLAY_RT.with(|cell| {
                        *cell.borrow_mut() = Some(OverlayRuntime {
                            hwnd,
                            config: initial_config,
                            state: OverlayState::Hidden,
                            pending: Vec::new(),
                            cancel_key: "Esc".into(),
                            draft_count: None,
                            draft_armed: false,
                            raised_at: None,
                            audio_level_bits: level_clone,
                            polish_tokens: polish_tokens_clone,
                            smoothed_bars: [0.0; BAR_COUNT],
                            anim_tick: 0,
                            cmd_rx,
                            action_tx,
                            anchor_cursor: None,
                            action_btn_rect: None,
                            is_click_through: true,
                            is_mouse_tracking: false,
                            hover_action_btn: false,
                        });
                    });

                    let _ = ready_tx.send(Ok(hwnd.0 as isize));

                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    OVERLAY_RT.with(|cell| {
                        if let Ok(mut b) = cell.try_borrow_mut() {
                            *b = None;
                        }
                    });
                    OVERLAY_HOVER_ACTION.with(|c| c.set(false));
                    let _ = UnregisterClassW(class_name, hinstance);
                    GdiplusShutdown(gdip_token);
                })
                .map_err(|e| format!("Failed spawning overlay thread: {e}"))?;

            let hwnd_raw = ready_rx
                .recv()
                .map_err(|_| "Overlay thread exited unexpectedly".to_string())??;

            Ok(Self {
                hwnd_raw,
                cmd_tx,
                audio_level_bits,
                polish_tokens,
                join_handle: Some(join_handle),
            })
        }

        /// Returns a lock-free handle for audio callbacks to publish normalized RMS (0.0..=1.0).
        pub fn audio_level_sink(&self) -> Arc<AtomicU32> {
            Arc::clone(&self.audio_level_bits)
        }

        pub fn set_audio_level(&self, rms: f32) {
            self.audio_level_bits
                .store(rms.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }

        /// Returns a lock-free counter for SSE LLM streaming callbacks to publish generated token count.
        pub fn polish_tokens_sink(&self) -> Arc<AtomicUsize> {
            Arc::clone(&self.polish_tokens)
        }

        pub fn set_polish_tokens(&self, count: usize) {
            self.polish_tokens.store(count, Ordering::Relaxed);
        }

        fn send(&self, command: OverlayCommand) {
            let _ = self.cmd_tx.send(command);
            unsafe {
                let _ = PostMessageW(
                    HWND(self.hwnd_raw as *mut c_void),
                    WM_OVERLAY_CMD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }

        pub fn set_state(&self, state: OverlayState) {
            self.send(OverlayCommand::SetState(state));
        }

        pub fn set_pending(&self, rows: Vec<PendingCapsule>) {
            self.send(OverlayCommand::SetPending(rows));
        }

        pub fn set_draft(&self, collecting: bool, count: usize, armed: bool) {
            self.send(OverlayCommand::SetDraft { collecting, count, armed });
        }

        pub fn set_cancel_key(&self, key: String) {
            self.send(OverlayCommand::SetCancelKey(key));
        }

        pub fn hide(&self) {
            self.set_audio_level(0.0);
            self.set_polish_tokens(0);
            self.set_state(OverlayState::Hidden);
        }

        pub fn update_config(&self, config: OverlayConfig) {
            self.send(OverlayCommand::UpdateConfig(config));
        }

        pub fn shutdown(mut self) {
            self.stop_inner();
        }

        fn stop_inner(&mut self) {
            if self.hwnd_raw != 0 {
                unsafe {
                    let _ = PostMessageW(
                        HWND(self.hwnd_raw as *mut c_void),
                        WM_OVERLAY_SHUTDOWN,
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

    impl Drop for OverlayHandle {
        fn drop(&mut self) {
            self.stop_inner();
        }
    }
    #[cfg(test)]
    pub(super) fn run_reentrancy_regression_check() {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (action_tx, _action_rx) = tokio_mpsc::unbounded_channel();
        let _ = cmd_tx;

        OVERLAY_RT.with(|cell| {
            *cell.borrow_mut() = Some(OverlayRuntime {
                hwnd: HWND(std::ptr::null_mut()),
                config: OverlayConfig::default(),
                state: OverlayState::Hidden,
                pending: Vec::new(),
                cancel_key: "Esc".into(),
                draft_count: None,
                draft_armed: false,
                raised_at: None,
                audio_level_bits: Arc::new(AtomicU32::new(0)),
                polish_tokens: Arc::new(AtomicUsize::new(0)),
                smoothed_bars: [0.0; BAR_COUNT],
                anim_tick: 0,
                cmd_rx,
                action_tx,
                anchor_cursor: None,
                action_btn_rect: None,
                is_click_through: true,
                is_mouse_tracking: false,
                hover_action_btn: false,
            });
        });

        // Simulate a synchronous re-entrant WM_SETCURSOR / WM_MOUSEMOVE / WM_TIMER while
        // OVERLAY_RT is already mutably borrowed (e.g. inside ShowWindow / SetWindowPos).
        OVERLAY_RT.with(|cell| {
            let _held_mut = cell.borrow_mut();
            unsafe {
                for msg in [WM_SETCURSOR, WM_MOUSEMOVE, WM_MOUSELEAVE, WM_LBUTTONDOWN, WM_TIMER] {
                    let _ = overlay_wnd_proc(
                        HWND(std::ptr::null_mut()),
                        msg,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });

        OVERLAY_RT.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

#[cfg(windows)]
pub use platform::OverlayHandle;

#[cfg(not(windows))]
pub struct OverlayHandle {
    level: Arc<AtomicU32>,
    polish_tokens: Arc<AtomicUsize>,
}

#[cfg(not(windows))]
impl OverlayHandle {
    pub fn start(
        _initial_config: OverlayConfig,
        _action_tx: tokio_mpsc::UnboundedSender<OverlayAction>,
    ) -> Result<Self, String> {
        Ok(Self {
            level: Arc::new(AtomicU32::new(0)),
            polish_tokens: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn audio_level_sink(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.level)
    }

    pub fn set_audio_level(&self, rms: f32) {
        self.level.store(rms.to_bits(), Ordering::Relaxed);
    }

    pub fn polish_tokens_sink(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.polish_tokens)
    }

    pub fn set_polish_tokens(&self, count: usize) {
        self.polish_tokens.store(count, Ordering::Relaxed);
    }

    pub fn set_state(&self, _state: OverlayState) {}
    pub fn set_pending(&self, _rows: Vec<PendingCapsule>) {}
    pub fn set_draft(&self, _collecting: bool, _count: usize, _armed: bool) {}
    pub fn set_cancel_key(&self, _key: String) {}
    pub fn hide(&self) {}
    pub fn update_config(&self, _config: OverlayConfig) {}
    pub fn shutdown(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_unicode_overlay_labels_safely() {
        assert_eq!(truncate_overlay_text("识别中…", 10), "识别中…");
        assert_eq!(
            truncate_overlay_text("已复制，请手动 Ctrl+V", 28),
            "已复制，请手动 Ctrl+V"
        );
        let long = "网络连接超时请检查你的代理设置或者接口密钥配置是否正确";
        let truncated = truncate_overlay_text(long, 12);
        assert_eq!(truncated.chars().count(), 12);
        assert!(truncated.ends_with('…'));
    }

    #[test]
    fn formats_preparing_mic_labels_cleanly() {
        assert_eq!(format_preparing_mic_label(false), "启动麦克风…");
        assert_eq!(format_preparing_mic_label(true), "纯识别 · 启动麦克风…");
    }

    #[test]
    fn formats_transcribing_labels_with_provider_and_elapsed_time() {
        assert_eq!(
            asr_provider_overlay_label(AsrProviderKind::DeepseekAsr),
            "DeepSeek 语音识别"
        );
        assert_eq!(
            asr_provider_overlay_label(AsrProviderKind::AliyunRealtime),
            "百炼实时识别"
        );
        assert_eq!(
            asr_provider_overlay_label(AsrProviderKind::AliyunBatch),
            "百炼批式识别"
        );
        assert_eq!(
            asr_provider_overlay_label(AsrProviderKind::OpenaiCompat),
            "语音识别"
        );

        assert_eq!(
            format_transcribing_label("DeepSeek 语音识别", 0.0),
            "DeepSeek 语音识别 · 0.0s"
        );
        assert_eq!(
            format_transcribing_label("DeepSeek 语音识别", 0.8),
            "DeepSeek 语音识别 · 0.8s"
        );
        assert_eq!(
            format_transcribing_label("百炼实时识别", 1.4),
            "百炼实时识别 · 1.4s"
        );
        assert_eq!(
            format_transcribing_label("  ", 0.5),
            "语音识别 · 0.5s"
        );
        assert_eq!(
            format_transcribing_label("百炼批式识别", -0.3),
            "百炼批式识别 · 0.0s"
        );
        assert_eq!(
            format_transcribing_label("语音识别", f32::NAN),
            "语音识别 · 0.0s"
        );
    }

    #[test]
    fn formats_streaming_polishing_labels_cleanly() {
        assert_eq!(format_polishing_label(0, 0.0), "去 Slop 润色 · 0 tok · 0.0s");
        assert_eq!(format_polishing_label(0, 0.5), "去 Slop 润色 · 0 tok · 0.5s");
        assert_eq!(format_polishing_label(28, 0.4), "去 Slop 润色 · 28 tok · 0.4s");
        assert_eq!(format_polishing_label(128, 12.4), "去 Slop 润色 · 128 tok · 12.4s");
        assert_eq!(format_polishing_label(5, -0.2), "去 Slop 润色 · 5 tok · 0.0s");
    }

    #[cfg(windows)]
    #[test]
    fn overlay_wnd_proc_survives_reentrant_messages_while_mutably_borrowed() {
        platform::run_reentrancy_regression_check();
    }
}
