use std::collections::HashMap;
use tokio_util::sync::CancellationToken;

const ANCHOR_CONTEXT_CHARS: usize = 24;
const MAX_WATCHED_PASTED_CHARS: usize = 600;

/// Normalizes Windows `\r\n` / `\r` line endings into `\n` for consistent UIA diffing.
pub fn normalize_newlines(input: &str) -> String {
    if !input.contains('\r') {
        return input.to_string();
    }
    input.replace("\r\n", "\n").replace('\r', "\n")
}

/// Captures the surrounding context of a freshly pasted utterance inside an editor control
/// so subsequent UIA polls extract ONLY the edited utterance rather than the whole document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetAnchor {
    pub original: String,
    pub prefix: String,
    pub suffix: String,
}

impl SnippetAnchor {
    /// Locates `pasted` inside the baseline UIA text right after paste and stores up to
    /// 24 Unicode characters of surrounding prefix/suffix anchor context.
    pub fn locate(baseline: &str, pasted: &str) -> Option<Self> {
        let base_norm = normalize_newlines(baseline);
        let pasted_norm = normalize_newlines(pasted);
        let needle = if base_norm.contains(&pasted_norm) {
            pasted_norm.as_str()
        } else {
            let trimmed = pasted_norm.trim();
            if trimmed.is_empty() || !base_norm.contains(trimmed) {
                return None;
            }
            trimmed
        };

        // Pick the last occurrence (closest to the freshly inserted caret position).
        let start = base_norm.rfind(needle)?;
        let end = start + needle.len();

        let prefix: String = base_norm[..start]
            .chars()
            .rev()
            .take(ANCHOR_CONTEXT_CHARS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let suffix: String = base_norm[end..]
            .chars()
            .take(ANCHOR_CONTEXT_CHARS)
            .collect();

        Some(Self {
            original: needle.to_string(),
            prefix,
            suffix,
        })
    }

    /// Extracts the current edited utterance from a later UIA snapshot using the stored anchors.
    pub fn extract_current(&self, current_text: &str) -> Option<String> {
        let curr = normalize_newlines(current_text);

        // Single-message input box (WeChat / AI chat prompt / search box): entire content is the utterance.
        if self.prefix.is_empty() && self.suffix.is_empty() {
            return Some(curr);
        }

        let start = if self.prefix.is_empty() {
            Some(0)
        } else if self.suffix.is_empty() {
            curr.rfind(&self.prefix).map(|idx| idx + self.prefix.len())
        } else {
            curr.find(&self.prefix).map(|idx| idx + self.prefix.len())
        };

        if let Some(s) = start {
            let end = if self.suffix.is_empty() {
                Some(curr.len())
            } else {
                curr[s..].find(&self.suffix).map(|rel| s + rel)
            };

            if let Some(e) = end {
                if e >= s {
                    return Some(curr[s..e].to_string());
                }
            }
        }

        // Graceful fallback for short single-box controls where the user edited across an anchor edge.
        let orig_chars = self.original.chars().count();
        let curr_chars = curr.chars().count();
        if curr_chars <= orig_chars.saturating_mul(2).saturating_add(40)
            && is_plausible_edit(&self.original, &curr)
        {
            return Some(curr);
        }

        None
    }
}

/// Computes Sørensen–Dice similarity over Unicode character bigrams (0.0..=1.0).
pub fn bigram_dice_similarity(a: &str, b: &str) -> f32 {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.is_empty() || b_chars.is_empty() {
        return 0.0;
    }
    if a_chars == b_chars {
        return 1.0;
    }
    if a_chars.len() < 2 || b_chars.len() < 2 {
        let mut set_a: HashMap<char, usize> = HashMap::new();
        for &c in &a_chars {
            *set_a.entry(c).or_insert(0) += 1;
        }
        let mut inter = 0usize;
        for &c in &b_chars {
            if let Some(cnt) = set_a.get_mut(&c) {
                if *cnt > 0 {
                    *cnt -= 1;
                    inter += 1;
                }
            }
        }
        return (2.0 * inter as f32) / (a_chars.len() + b_chars.len()) as f32;
    }

    let mut bigrams: HashMap<(char, char), usize> = HashMap::with_capacity(a_chars.len());
    for pair in a_chars.windows(2) {
        *bigrams.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    let mut inter = 0usize;
    for pair in b_chars.windows(2) {
        if let Some(cnt) = bigrams.get_mut(&(pair[0], pair[1])) {
            if *cnt > 0 {
                *cnt -= 1;
                inter += 1;
            }
        }
    }
    let total = (a_chars.len() - 1) + (b_chars.len() - 1);
    (2.0 * inter as f32) / total as f32
}

/// Filters out noise, untouched text, massive deletions, or completely unrelated rewrites
/// BEFORE spending any LLM tokens on Sub-pipeline B learning.
pub fn is_plausible_edit(original: &str, edited: &str) -> bool {
    let orig = original.trim();
    let edit = edited.trim();
    if orig == edit {
        return false;
    }
    let orig_len = orig.chars().count();
    let edit_len = edit.chars().count();
    if orig_len < 2 || edit_len < 2 {
        return false;
    }
    if edit_len > orig_len.saturating_mul(2).saturating_add(24) {
        return false;
    }
    if edit_len.saturating_mul(3).saturating_add(8) < orig_len {
        return false;
    }

    // Short standalone term replacement in-place (e.g. "太尔斯凯尔" -> "Tailscale"):
    // allow single-line short replacements because proper-noun homophones share 0 chars!
    if orig_len <= 10 && edit_len <= 24 && !edit.contains('\n') {
        return true;
    }

    // Longer utterances must retain meaningful overlap so cleared-and-rewritten text is ignored.
    let sim = bigram_dice_similarity(orig, edit);
    if sim >= 0.35 {
        return true;
    }

    // Also accept if common prefix + suffix preserve >= 40% of the original utterance.
    let orig_chars: Vec<char> = orig.chars().collect();
    let edit_chars: Vec<char> = edit.chars().collect();
    let common_prefix = orig_chars
        .iter()
        .zip(edit_chars.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let common_suffix = orig_chars[common_prefix..]
        .iter()
        .rev()
        .zip(edit_chars[common_prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let preserved = common_prefix + common_suffix;
    (preserved as f32 / orig_len as f32) >= 0.40
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::thread;
    use std::time::{Duration, Instant};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
        IUIAutomationValuePattern, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
        TextUnit_Character, UIA_TextPatternId, UIA_ValuePatternId,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

    const POLL_INTERVAL_MS: u64 = 250;
    const INITIAL_SETTLE_MS: u64 = 180;
    const BASELINE_RETRY_MS: u64 = 220;

    struct ComGuard(bool);

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    fn sleep_cancellable(duration: Duration, cancel: &CancellationToken) -> bool {
        let start = Instant::now();
        while start.elapsed() < duration {
            if cancel.is_cancelled() {
                return false;
            }
            let remaining = duration.saturating_sub(start.elapsed());
            thread::sleep(remaining.min(Duration::from_millis(40)));
        }
        !cancel.is_cancelled()
    }

    unsafe fn read_element_text(elem: &IUIAutomationElement, approx_pasted_chars: usize) -> Option<String> {
        // 1. Prefer TextPattern (Electron / VS Code / Chromium / Word / modern rich edit).
        if let Ok(text_pat) = elem.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
        {
            // First try a tight local window around the active caret so huge files never truncate our paste.
            if let Ok(selection) = text_pat.GetSelection() {
                if let Ok(len) = selection.Length() {
                    if len > 0 {
                        if let Ok(range) = selection.GetElement(0) {
                            if let Ok(cloned) = range.Clone() {
                                let back = -((approx_pasted_chars.min(800) + 160) as i32);
                                let _ = cloned.MoveEndpointByUnit(
                                    TextPatternRangeEndpoint_Start,
                                    TextUnit_Character,
                                    back,
                                );
                                let _ = cloned.MoveEndpointByUnit(
                                    TextPatternRangeEndpoint_End,
                                    TextUnit_Character,
                                    160,
                                );
                                if let Ok(bstr) = cloned.GetText(2_048) {
                                    let s = bstr.to_string();
                                    if !s.is_empty() {
                                        return Some(s);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if let Ok(doc_range) = text_pat.DocumentRange() {
                if let Ok(bstr) = doc_range.GetText(8_192) {
                    let s = bstr.to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
        }

        // 2. Fallback to ValuePattern (Win32 Edit, WPF/WinForms TextBox, WeChat/browser <input>).
        if let Ok(val_pat) = elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        {
            if let Ok(bstr) = val_pat.CurrentValue() {
                return Some(bstr.to_string());
            }
        }

        None
    }

    fn run_uia_watch_blocking(
        original_pasted: String,
        target_hwnd: isize,
        watch_window_ms: u64,
        learn_settle_ms: u64,
        cancel: CancellationToken,
    ) -> Option<String> {
        if !sleep_cancellable(Duration::from_millis(INITIAL_SETTLE_MS), &cancel) {
            return None;
        }

        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let _com_guard = ComGuard(hr.is_ok());

            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;

            if target_hwnd != 0 && (GetForegroundWindow().0 as isize) != target_hwnd {
                return None;
            }

            let pasted_chars = original_pasted.chars().count();
            let mut focused = automation.GetFocusedElement().ok()?;
            let mut anchor = read_element_text(&focused, pasted_chars)
                .and_then(|t| SnippetAnchor::locate(&t, &original_pasted));

            // One quick retry for slow Electron/chat inputs that render pastes asynchronously.
            if anchor.is_none() {
                if !sleep_cancellable(Duration::from_millis(BASELINE_RETRY_MS), &cancel) {
                    return None;
                }
                if target_hwnd != 0 && (GetForegroundWindow().0 as isize) != target_hwnd {
                    return None;
                }
                if let Ok(elem) = automation.GetFocusedElement() {
                    focused = elem;
                }
                anchor = read_element_text(&focused, pasted_chars)
                    .and_then(|t| SnippetAnchor::locate(&t, &original_pasted));
            }

            let anchor = anchor?;
            let watch_deadline =
                Instant::now() + Duration::from_millis(watch_window_ms.clamp(1_000, 60_000));
            let settle_dur = Duration::from_millis(learn_settle_ms.clamp(500, 15_000));

            let mut last_seen = anchor.original.clone();
            let mut last_change_at = Instant::now();
            let mut last_valid_edit: Option<String> = None;

            while Instant::now() < watch_deadline {
                if !sleep_cancellable(Duration::from_millis(POLL_INTERVAL_MS), &cancel) {
                    return None;
                }

                // If user switched away after already making an edit, emit that edit cleanly;
                // if untouched, exit silently.
                if target_hwnd != 0 && (GetForegroundWindow().0 as isize) != target_hwnd {
                    return last_valid_edit;
                }

                let current_raw = read_element_text(&focused, pasted_chars).or_else(|| {
                    automation
                        .GetFocusedElement()
                        .ok()
                        .and_then(|el| read_element_text(&el, pasted_chars))
                });

                let Some(curr_text) = current_raw else {
                    return last_valid_edit;
                };

                // Chat input box cleared right after user hit Enter to send -> commit observed edit!
                if curr_text.trim().is_empty() {
                    return last_valid_edit;
                }

                let Some(snippet) = anchor.extract_current(&curr_text) else {
                    continue;
                };

                if snippet == last_seen {
                    if last_valid_edit.is_some() && last_change_at.elapsed() >= settle_dur {
                        return last_valid_edit;
                    }
                } else {
                    last_seen = snippet.clone();
                    last_change_at = Instant::now();
                    if snippet.trim() == anchor.original.trim() {
                        last_valid_edit = None;
                    } else if is_plausible_edit(&anchor.original, &snippet)
                        && !crate::llm::looks_like_ime_composition_fragment(
                            &anchor.original,
                            &snippet,
                        )
                    {
                        last_valid_edit = Some(snippet);
                    } else {
                        last_valid_edit = None;
                    }
                }
            }

            last_valid_edit
        }
    }

    /// Watches the focused Windows UIA element after paste for up to `watch_window_ms`.
    /// Returns `Some(edited_snippet)` once user edits settle for `learn_settle_ms` (or on send/blur
    /// after an edit), or `None` if untouched, unsupported, cancelled, or unrelated.
    pub async fn watch_post_paste_edit(
        original_pasted: String,
        target_hwnd: isize,
        watch_window_ms: u64,
        learn_settle_ms: u64,
        cancel: CancellationToken,
    ) -> Option<String> {
        let len = original_pasted.trim().chars().count();
        if !(2..=MAX_WATCHED_PASTED_CHARS).contains(&len) || watch_window_ms < 500 {
            return None;
        }

        let (tx, rx) = tokio::sync::oneshot::channel::<Option<String>>();
        let thread_cancel = cancel.clone();
        let spawn_res = thread::Builder::new()
            .name("tosay-uia-watch".to_string())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_uia_watch_blocking(
                        original_pasted,
                        target_hwnd,
                        watch_window_ms,
                        learn_settle_ms,
                        thread_cancel,
                    )
                }))
                .unwrap_or_else(|_| {
                    tracing::error!("Caught unexpected panic inside UIA post-paste watcher");
                    None
                });
                let _ = tx.send(result);
            });

        if spawn_res.is_err() {
            return None;
        }

        tokio::select! {
            _ = cancel.cancelled() => None,
            res = rx => res.ok().flatten(),
        }
    }
}

#[cfg(windows)]
pub use platform::watch_post_paste_edit;

#[cfg(not(windows))]
pub async fn watch_post_paste_edit(
    _original_pasted: String,
    _target_hwnd: isize,
    _watch_window_ms: u64,
    _learn_settle_ms: u64,
    _cancel: CancellationToken,
) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_and_extracts_anchored_snippet_in_large_document() {
        let baseline = "这是前面的上下文内容。\r\n帮我检查一下太尔斯凯尔的连接状态。\r\n这是后面的结尾段落。";
        let pasted = "帮我检查一下太尔斯凯尔的连接状态。";

        let anchor = SnippetAnchor::locate(baseline, pasted).expect("should locate pasted text");
        assert!(anchor.prefix.ends_with("这是前面的上下文内容。\n"));
        assert!(anchor.suffix.starts_with("\n这是后面的结尾段落。"));

        let edited_doc =
            "这是前面的上下文内容。\r\n帮我检查一下 Tailscale 的连接状态。\r\n这是后面的结尾段落。";
        let extracted = anchor
            .extract_current(edited_doc)
            .expect("should extract edited utterance");
        assert_eq!(extracted, "帮我检查一下 Tailscale 的连接状态。");
    }

    #[test]
    fn single_message_input_box_tracks_edits_cleanly() {
        let pasted = "打开阿提格拉维提看一下";
        let anchor = SnippetAnchor::locate(pasted, pasted).unwrap();
        assert!(anchor.prefix.is_empty());
        assert!(anchor.suffix.is_empty());

        let extracted = anchor.extract_current("打开 Antigravity 看一下").unwrap();
        assert_eq!(extracted, "打开 Antigravity 看一下");
    }

    #[test]
    fn plausible_edit_accepts_real_fixes_and_rejects_unrelated_rewrites() {
        // Real typo/proper-noun fix in a sentence
        assert!(is_plausible_edit(
            "帮我检查一下太尔斯凯尔的连接状态",
            "帮我检查一下 Tailscale 的连接状态"
        ));

        // Short standalone homophone fix in-place
        assert!(is_plausible_edit("太尔斯凯尔", "Tailscale"));

        // Identical text -> rejected
        assert!(!is_plausible_edit("跑一下 cargo test", "跑一下 cargo test"));

        // Completely unrelated rewrite of a longer sentence -> rejected
        assert!(!is_plausible_edit(
            "今天下午三点记得把数据库的迁移脚本跑完再发版",
            "周末打算去海边露营还是去山上徒步比较好呢"
        ));

        // Massive deletion -> rejected
        assert!(!is_plausible_edit(
            "这是一段很长的语音输入内容用来测试用户全选删除后不触发误学习",
            "好的"
        ));
    }
}
