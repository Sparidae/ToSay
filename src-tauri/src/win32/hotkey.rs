use crate::models::{DaemonPhase, HotkeyConfig, TriggerMode};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::mpsc;

/// Encodes `DaemonPhase` into a lock-free `u8` for the low-level keyboard hook thread.
pub fn phase_to_u8(phase: DaemonPhase) -> u8 {
    match phase {
        DaemonPhase::Idle => 0,
        DaemonPhase::Recording => 1,
        DaemonPhase::Transcribing => 2,
        DaemonPhase::Polishing => 3,
        DaemonPhase::Injecting => 4,
        DaemonPhase::Error => 5,
    }
}

/// Decodes a `u8` back into `DaemonPhase`.
pub fn u8_to_phase(value: u8) -> DaemonPhase {
    match value {
        1 => DaemonPhase::Recording,
        2 => DaemonPhase::Transcribing,
        3 => DaemonPhase::Polishing,
        4 => DaemonPhase::Injecting,
        5 => DaemonPhase::Error,
        _ => DaemonPhase::Idle,
    }
}

/// Semantic action emitted by the global keyboard hook to the daemon state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    /// Start recording. `force_raw == true` when triggered by the Raw-ASR hotkey.
    StartRecording { force_raw: bool },
    /// Stop recording and submit audio for transcription.
    StopRecording,
    /// Cancel the foreground recording or recognition.
    CancelSession,
    /// Only cancel the transcription selected when the key was pressed.
    CancelTranscription { session_id: u64 },
    /// Stop polishing the indicated utterance, retaining its place in the queue.
    UseRaw { session_id: u64 },
    PasteDraft,
    DisarmDraft,
}

// Virtual key constants (identical to Win32 VK_* values so tests run platform-independently).
pub const VK_BACK: u32 = 0x08;
pub const VK_TAB: u32 = 0x09;
pub const VK_RETURN: u32 = 0x0D;
pub const VK_PAUSE: u32 = 0x13;
pub const VK_CAPITAL: u32 = 0x14;
pub const VK_ESCAPE: u32 = 0x1B;
pub const VK_SPACE: u32 = 0x20;
pub const VK_PRIOR: u32 = 0x21;
pub const VK_NEXT: u32 = 0x22;
pub const VK_END: u32 = 0x23;
pub const VK_HOME: u32 = 0x24;
pub const VK_LEFT: u32 = 0x25;
pub const VK_UP: u32 = 0x26;
pub const VK_RIGHT: u32 = 0x27;
pub const VK_DOWN: u32 = 0x28;
pub const VK_SNAPSHOT: u32 = 0x2C;
pub const VK_INSERT: u32 = 0x2D;
pub const VK_DELETE: u32 = 0x2E;
pub const VK_LWIN: u32 = 0x5B;
pub const VK_RWIN: u32 = 0x5C;
pub const VK_NUMPAD0: u32 = 0x60;
pub const VK_MULTIPLY: u32 = 0x6A;
pub const VK_ADD: u32 = 0x6B;
pub const VK_SUBTRACT: u32 = 0x6D;
pub const VK_DECIMAL: u32 = 0x6E;
pub const VK_DIVIDE: u32 = 0x6F;
pub const VK_F1: u32 = 0x70;
pub const VK_NUMLOCK: u32 = 0x90;
pub const VK_SCROLL: u32 = 0x91;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;
pub const VK_OEM_1: u32 = 0xBA; // ;:
pub const VK_OEM_PLUS: u32 = 0xBB; // =+
pub const VK_OEM_COMMA: u32 = 0xBC; // ,<
pub const VK_OEM_MINUS: u32 = 0xBD; // -_
pub const VK_OEM_PERIOD: u32 = 0xBE; // .>
pub const VK_OEM_2: u32 = 0xBF; // /?
pub const VK_OEM_3: u32 = 0xC0; // `~
pub const VK_OEM_4: u32 = 0xDB; // [{
pub const VK_OEM_5: u32 = 0xDC; // \|
pub const VK_OEM_6: u32 = 0xDD; // ]}
pub const VK_OEM_7: u32 = 0xDE; // '"

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierSide {
    Any,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModifierKind {
    Ctrl,
    Alt,
    Shift,
    Win,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModifierMask {
    pub ctrl: Option<ModifierSide>,
    pub alt: Option<ModifierSide>,
    pub shift: Option<ModifierSide>,
    pub win: Option<ModifierSide>,
}

impl ModifierMask {
    fn set(&mut self, kind: ModifierKind, side: ModifierSide) {
        match kind {
            ModifierKind::Ctrl => self.ctrl = Some(side),
            ModifierKind::Alt => self.alt = Some(side),
            ModifierKind::Shift => self.shift = Some(side),
            ModifierKind::Win => self.win = Some(side),
        }
    }

    pub fn count(&self) -> u8 {
        self.ctrl.is_some() as u8
            + self.alt.is_some() as u8
            + self.shift.is_some() as u8
            + self.win.is_some() as u8
    }

    pub fn uses_alt_or_win(&self) -> bool {
        self.alt.is_some() || self.win.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKey {
    ExactVk(u32),
    GenericModifier(ModifierKind),
}

impl TriggerKey {
    fn matches_vk(self, vk: u32) -> bool {
        match self {
            TriggerKey::ExactVk(expected) => vk == expected,
            TriggerKey::GenericModifier(ModifierKind::Ctrl) => {
                vk == VK_LCONTROL || vk == VK_RCONTROL
            }
            TriggerKey::GenericModifier(ModifierKind::Alt) => vk == VK_LMENU || vk == VK_RMENU,
            TriggerKey::GenericModifier(ModifierKind::Shift) => vk == VK_LSHIFT || vk == VK_RSHIFT,
            TriggerKey::GenericModifier(ModifierKind::Win) => vk == VK_LWIN || vk == VK_RWIN,
        }
    }

    fn is_modifier_vk(vk: u32) -> bool {
        matches!(
            vk,
            VK_LCONTROL
                | VK_RCONTROL
                | VK_LMENU
                | VK_RMENU
                | VK_LSHIFT
                | VK_RSHIFT
                | VK_LWIN
                | VK_RWIN
        )
    }
}

/// Bitflags representing physically held left/right modifier keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModifierState {
    pub lctrl: bool,
    pub rctrl: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub lshift: bool,
    pub rshift: bool,
    pub lwin: bool,
    pub rwin: bool,
}

impl ModifierState {
    pub fn set_vk(&mut self, vk: u32, down: bool) {
        match vk {
            VK_LCONTROL => self.lctrl = down,
            VK_RCONTROL => self.rctrl = down,
            VK_LMENU => self.lalt = down,
            VK_RMENU => self.ralt = down,
            VK_LSHIFT => self.lshift = down,
            VK_RSHIFT => self.rshift = down,
            VK_LWIN => self.lwin = down,
            VK_RWIN => self.rwin = down,
            _ => {}
        }
    }

    pub fn without_vk(mut self, vk: u32) -> Self {
        self.set_vk(vk, false);
        self
    }

    fn matches_family(req: Option<ModifierSide>, left: bool, right: bool) -> bool {
        match req {
            None => !left && !right,
            Some(ModifierSide::Any) => left || right,
            Some(ModifierSide::Left) => left,
            Some(ModifierSide::Right) => right,
        }
    }

    pub fn matches_mask(&self, mask: &ModifierMask) -> bool {
        Self::matches_family(mask.ctrl, self.lctrl, self.rctrl)
            && Self::matches_family(mask.alt, self.lalt, self.ralt)
            && Self::matches_family(mask.shift, self.lshift, self.rshift)
            && Self::matches_family(mask.win, self.lwin, self.rwin)
    }
}

/// A parsed global key combination (e.g. `Ctrl+Space`, `Ctrl+Shift+Space`, `RightAlt`, `Alt+Z`, `F8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: ModifierMask,
    pub trigger: TriggerKey,
}

impl ParsedHotkey {
    pub fn matches(&self, vk: u32, current_mods: ModifierState) -> bool {
        if !self.trigger.matches_vk(vk) {
            return false;
        }
        // Exclude the trigger key itself when evaluating required/forbidden modifiers
        // (essential for standalone modifier hotkeys like `RightAlt` or `LeftCtrl+RightAlt`).
        let other_mods = current_mods.without_vk(vk);
        other_mods.matches_mask(&self.modifiers)
    }

    pub fn specificity(&self) -> u8 {
        self.modifiers.count()
    }
}

fn parse_modifier_token(token: &str) -> Option<(ModifierKind, ModifierSide)> {
    match token.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some((ModifierKind::Ctrl, ModifierSide::Any)),
        "lctrl" | "leftctrl" | "leftcontrol" | "controlleft" | "lcontrol" => {
            Some((ModifierKind::Ctrl, ModifierSide::Left))
        }
        "rctrl" | "rightctrl" | "rightcontrol" | "controlright" | "rcontrol" => {
            Some((ModifierKind::Ctrl, ModifierSide::Right))
        }
        "alt" | "option" | "menu" => Some((ModifierKind::Alt, ModifierSide::Any)),
        "lalt" | "leftalt" | "altleft" | "lmenu" => Some((ModifierKind::Alt, ModifierSide::Left)),
        "ralt" | "rightalt" | "altright" | "altgr" | "rmenu" => {
            Some((ModifierKind::Alt, ModifierSide::Right))
        }
        "shift" => Some((ModifierKind::Shift, ModifierSide::Any)),
        "lshift" | "leftshift" | "shiftleft" => Some((ModifierKind::Shift, ModifierSide::Left)),
        "rshift" | "rightshift" | "shiftright" => Some((ModifierKind::Shift, ModifierSide::Right)),
        "win" | "meta" | "super" | "cmd" | "command" | "os" => {
            Some((ModifierKind::Win, ModifierSide::Any))
        }
        "lwin" | "leftwin" | "leftmeta" | "metaleft" | "osleft" => {
            Some((ModifierKind::Win, ModifierSide::Left))
        }
        "rwin" | "rightwin" | "rightmeta" | "metaright" | "osright" => {
            Some((ModifierKind::Win, ModifierSide::Right))
        }
        _ => None,
    }
}

fn modifier_to_trigger(kind: ModifierKind, side: ModifierSide) -> TriggerKey {
    match (kind, side) {
        (ModifierKind::Ctrl, ModifierSide::Left) => TriggerKey::ExactVk(VK_LCONTROL),
        (ModifierKind::Ctrl, ModifierSide::Right) => TriggerKey::ExactVk(VK_RCONTROL),
        (ModifierKind::Alt, ModifierSide::Left) => TriggerKey::ExactVk(VK_LMENU),
        (ModifierKind::Alt, ModifierSide::Right) => TriggerKey::ExactVk(VK_RMENU),
        (ModifierKind::Shift, ModifierSide::Left) => TriggerKey::ExactVk(VK_LSHIFT),
        (ModifierKind::Shift, ModifierSide::Right) => TriggerKey::ExactVk(VK_RSHIFT),
        (ModifierKind::Win, ModifierSide::Left) => TriggerKey::ExactVk(VK_LWIN),
        (ModifierKind::Win, ModifierSide::Right) => TriggerKey::ExactVk(VK_RWIN),
        (k, ModifierSide::Any) => TriggerKey::GenericModifier(k),
    }
}

fn parse_key_token(token: &str) -> Option<u32> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();

    // Single ASCII letter A-Z
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            return Some(b.to_ascii_uppercase() as u32);
        }
        if b.is_ascii_digit() {
            return Some(b as u32);
        }
        return match b {
            b'`' | b'~' => Some(VK_OEM_3),
            b'-' | b'_' => Some(VK_OEM_MINUS),
            b'=' | b'+' => Some(VK_OEM_PLUS),
            b'[' | b'{' => Some(VK_OEM_4),
            b']' | b'}' => Some(VK_OEM_6),
            b'\\' | b'|' => Some(VK_OEM_5),
            b';' | b':' => Some(VK_OEM_1),
            b'\'' | b'"' => Some(VK_OEM_7),
            b',' | b'<' => Some(VK_OEM_COMMA),
            b'.' | b'>' => Some(VK_OEM_PERIOD),
            b'/' | b'?' => Some(VK_OEM_2),
            b'*' => Some(VK_MULTIPLY),
            _ => None,
        };
    }

    // Browser KeyboardEvent.code formats: KeyA..KeyZ, Digit0..Digit9
    if let Some(rest) = lower.strip_prefix("key") {
        if rest.len() == 1 && rest.as_bytes()[0].is_ascii_alphabetic() {
            return Some(rest.as_bytes()[0].to_ascii_uppercase() as u32);
        }
    }
    if let Some(rest) = lower.strip_prefix("digit") {
        if rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit() {
            return Some(rest.as_bytes()[0] as u32);
        }
    }

    // Function keys F1..F24
    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(num) = rest.parse::<u32>() {
            if (1..=24).contains(&num) {
                return Some(VK_F1 + (num - 1));
            }
        }
    }

    // Numpad digits Numpad0..Numpad9
    if let Some(rest) = lower.strip_prefix("numpad") {
        if rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit() {
            return Some(VK_NUMPAD0 + (rest.as_bytes()[0] - b'0') as u32);
        }
    }

    match lower.as_str() {
        "space" | "spacebar" => Some(VK_SPACE),
        "esc" | "escape" => Some(VK_ESCAPE),
        "enter" | "return" => Some(VK_RETURN),
        "tab" => Some(VK_TAB),
        "backspace" | "back" => Some(VK_BACK),
        "delete" | "del" => Some(VK_DELETE),
        "insert" | "ins" => Some(VK_INSERT),
        "home" => Some(VK_HOME),
        "end" => Some(VK_END),
        "pageup" | "pgup" => Some(VK_PRIOR),
        "pagedown" | "pgdn" => Some(VK_NEXT),
        "up" | "arrowup" => Some(VK_UP),
        "down" | "arrowdown" => Some(VK_DOWN),
        "left" | "arrowleft" => Some(VK_LEFT),
        "right" | "arrowright" => Some(VK_RIGHT),
        "capslock" | "caps" => Some(VK_CAPITAL),
        "scrolllock" => Some(VK_SCROLL),
        "numlock" => Some(VK_NUMLOCK),
        "pause" => Some(VK_PAUSE),
        "printscreen" | "prtsc" => Some(VK_SNAPSHOT),
        "backquote" | "tilde" | "grave" => Some(VK_OEM_3),
        "minus" => Some(VK_OEM_MINUS),
        "equal" | "plus" => Some(VK_OEM_PLUS),
        "bracketleft" => Some(VK_OEM_4),
        "bracketright" => Some(VK_OEM_6),
        "backslash" => Some(VK_OEM_5),
        "semicolon" => Some(VK_OEM_1),
        "quote" | "apostrophe" => Some(VK_OEM_7),
        "comma" => Some(VK_OEM_COMMA),
        "period" => Some(VK_OEM_PERIOD),
        "slash" => Some(VK_OEM_2),
        "numpadadd" => Some(VK_ADD),
        "numpadsubtract" => Some(VK_SUBTRACT),
        "numpadmultiply" => Some(VK_MULTIPLY),
        "numpaddivide" => Some(VK_DIVIDE),
        "numpaddecimal" => Some(VK_DECIMAL),
        _ => None,
    }
}

/// Parses a human-readable hotkey specification such as `"Ctrl+Space"`,
/// `"Ctrl+Shift+Space"`, `"RightAlt"`, `"Alt+Z"`, `"F8"`, or `"Esc"`.
pub fn parse_hotkey(spec: &str) -> Option<ParsedHotkey> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Special case: literal "+" key at the end like "Ctrl++"
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '+' {
            let tok = current.trim();
            if !tok.is_empty() {
                parts.push(tok.to_string());
                current.clear();
            } else if chars.peek().is_none() {
                parts.push("+".to_string());
            }
        } else {
            current.push(ch);
        }
    }
    let tail = current.trim();
    if !tail.is_empty() {
        parts.push(tail.to_string());
    }
    if parts.is_empty() {
        return None;
    }

    let mut modifiers = ModifierMask::default();
    let mut mod_tokens: Vec<(ModifierKind, ModifierSide)> = Vec::new();
    let mut trigger_vk: Option<u32> = None;

    for part in &parts {
        if let Some((kind, side)) = parse_modifier_token(part) {
            mod_tokens.push((kind, side));
        } else {
            let vk = parse_key_token(part)?;
            if trigger_vk.is_some() {
                // Two non-modifier trigger keys in one combo is invalid.
                return None;
            }
            trigger_vk = Some(vk);
        }
    }

    if let Some(vk) = trigger_vk {
        for (kind, side) in mod_tokens {
            modifiers.set(kind, side);
        }
        Some(ParsedHotkey {
            modifiers,
            trigger: TriggerKey::ExactVk(vk),
        })
    } else {
        // Standalone modifier hotkey (e.g. "RightAlt" or "LeftCtrl+RightAlt"):
        // the last modifier acts as the trigger key.
        let (last_kind, last_side) = mod_tokens.pop()?;
        for (kind, side) in mod_tokens {
            modifiers.set(kind, side);
        }
        Some(ParsedHotkey {
            modifiers,
            trigger: modifier_to_trigger(last_kind, last_side),
        })
    }
}

#[derive(Debug, Clone)]
pub struct CompiledHotkeys {
    pub primary: Option<ParsedHotkey>,
    pub raw_asr: Option<ParsedHotkey>,
    pub cancel: Option<ParsedHotkey>,
    pub trigger_mode: TriggerMode,
    pub hold_threshold_ms: u64,
}

pub fn can_use_shift_esc(config: &HotkeyConfig) -> bool {
    CompiledHotkeys::from_config(config).can_use_shift_esc()
}

pub fn can_arm_draft(config: &HotkeyConfig) -> bool {
    let keys = CompiledHotkeys::from_config(config);
    let ctrl_alt = ModifierState {
        lctrl: true,
        rctrl: true,
        lalt: true,
        ralt: true,
        ..Default::default()
    };
    ![keys.primary, keys.raw_asr].into_iter().flatten().any(|key| {
        key.matches(VK_RETURN, ctrl_alt) || key.matches(VK_ESCAPE, ModifierState::default())
    })
}

impl CompiledHotkeys {
    fn can_use_shift_esc(&self) -> bool {
        let shift = ModifierState {
            lshift: true,
            rshift: true,
            ..Default::default()
        };
        ![self.primary, self.raw_asr, self.cancel]
            .into_iter()
            .flatten()
            .any(|key| key.matches(VK_ESCAPE, shift))
    }

    pub fn from_config(config: &HotkeyConfig) -> Self {
        let primary = parse_hotkey(&config.primary);
        let raw_asr = config
            .raw_asr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(parse_hotkey);
        let cancel = if config.cancel.trim().is_empty() {
            None
        } else {
            parse_hotkey(&config.cancel).or_else(|| parse_hotkey("Esc"))
        };
        Self {
            primary,
            raw_asr,
            cancel,
            trigger_mode: config.trigger_mode,
            hold_threshold_ms: config.hold_threshold_ms.clamp(100, 2000),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SwallowedKey {
    vk: u32,
    held_mods: ModifierState,
    pressed_at: Instant,
    started_recording_on_down: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyDecision {
    pub swallow: bool,
    pub action: Option<HotkeyAction>,
    /// True when an Alt/Win non-modifier combo was swallowed so we should emit a harmless
    /// menu-mask keyup (`0xE8`) to prevent Windows menu bar / Start menu activation.
    pub needs_menu_mask: bool,
}

impl KeyDecision {
    const PASS: Self = Self {
        swallow: false,
        action: None,
        needs_menu_mask: false,
    };
}

/// Platform-independent hotkey trigger state machine (unit-tested without OS hooks).
#[derive(Debug)]
pub struct HotkeyStateMachine {
    compiled: CompiledHotkeys,
    mods: ModifierState,
    swallowed: Option<SwallowedKey>,
    // Control key repeats must not act on the next utterance or replace a held record key.
    control_vk: Option<u32>,
    background_id: u64,
    transcribing_id: u64,
    draft_armed: bool,
    /// Optimistically tracks a recording we just asked the daemon to start,
    /// invalidated whenever `daemon_epoch` increments (session finished/cancelled/errored).
    optimistic_recording: bool,
    optimistic_epoch: u64,
}

impl HotkeyStateMachine {
    pub fn new(config: &HotkeyConfig) -> Self {
        Self {
            compiled: CompiledHotkeys::from_config(config),
            mods: ModifierState::default(),
            swallowed: None,
            control_vk: None,
            background_id: 0,
            transcribing_id: 0,
            draft_armed: false,
            optimistic_recording: false,
            optimistic_epoch: 0,
        }
    }

    pub fn update_config(&mut self, config: &HotkeyConfig) {
        self.compiled = CompiledHotkeys::from_config(config);
        // Keep `mods` intact so currently held keys stay synchronized; clear stale swallowed state.
        self.swallowed = None;
    }

    pub fn modifiers_mut(&mut self) -> &mut ModifierState {
        &mut self.mods
    }

    pub fn clear_stale_swallowed_if<F>(&mut self, is_vk_physically_down: F)
    where
        F: Fn(u32) -> bool,
    {
        if self.control_vk.is_some_and(|key| !is_vk_physically_down(key)) {
            self.control_vk = None;
        }
        if let Some(s) = self.swallowed {
            if !is_vk_physically_down(s.vk) {
                self.swallowed = None;
            }
        }
    }

    fn is_cancellable_phase(phase: DaemonPhase) -> bool {
        matches!(
            phase,
            DaemonPhase::Recording | DaemonPhase::Transcribing | DaemonPhase::Polishing
        )
    }

    fn match_record_hotkey(&self, vk: u32) -> Option<(bool, ParsedHotkey)> {
        let primary_hit = self
            .compiled
            .primary
            .filter(|hk| hk.matches(vk, self.mods));
        let raw_hit = self
            .compiled
            .raw_asr
            .filter(|hk| hk.matches(vk, self.mods));

        match (primary_hit, raw_hit) {
            (Some(p), Some(r)) => {
                if r.specificity() > p.specificity() {
                    Some((true, r))
                } else {
                    Some((false, p))
                }
            }
            (Some(p), None) => Some((false, p)),
            (None, Some(r)) => Some((true, r)),
            (None, None) => None,
        }
    }

    pub fn on_key_down(
        &mut self,
        vk: u32,
        now: Instant,
        daemon_phase: DaemonPhase,
        daemon_epoch: u64,
    ) -> KeyDecision {
        if self.control_vk == Some(vk) || self.swallowed.is_some_and(|active| active.vk == vk) {
            return KeyDecision {
                swallow: true,
                ..KeyDecision::PASS
            };
        }

        self.mods.set_vk(vk, true);
        let optimistic_active = self.optimistic_recording && self.optimistic_epoch == daemon_epoch;
        let is_recording = daemon_phase == DaemonPhase::Recording || optimistic_active;
        let record_key = self.match_record_hotkey(vk);
        if self.draft_armed
            && daemon_phase == DaemonPhase::Idle
            && !optimistic_active
            && record_key.is_none()
            && self.control_vk.is_none()
        {
            let action = match vk {
                VK_RETURN if self.mods.matches_mask(&ModifierMask {
                    ctrl: Some(ModifierSide::Any),
                    alt: Some(ModifierSide::Any),
                    ..Default::default()
                }) => Some(HotkeyAction::PasteDraft),
                VK_ESCAPE if self.mods == ModifierState::default() => Some(HotkeyAction::DisarmDraft),
                _ => None,
            };
            if action.is_some() {
                self.control_vk = Some(vk);
                return KeyDecision {
                    swallow: true,
                    action,
                    needs_menu_mask: vk == VK_RETURN,
                };
            }
        }

        // Only extra modifiers count here. Shift already held for Ctrl+Shift+Space
        // must not turn a plain Esc into a request to skip an earlier polish.
        let mut mods = self.mods;
        if let Some(held) = self.swallowed.filter(|s| s.started_recording_on_down) {
            mods.lctrl &= !held.held_mods.lctrl;
            mods.rctrl &= !held.held_mods.rctrl;
            mods.lalt &= !held.held_mods.lalt;
            mods.ralt &= !held.held_mods.ralt;
            mods.lshift &= !held.held_mods.lshift;
            mods.rshift &= !held.held_mods.rshift;
            mods.lwin &= !held.held_mods.lwin;
            mods.rwin &= !held.held_mods.rwin;
        }
        let cancel = (Self::is_cancellable_phase(daemon_phase) || optimistic_active)
            && self.compiled.cancel.is_some_and(|key| {
                key.matches(vk, self.mods) || (record_key.is_none() && key.matches(vk, mods))
            });
        let skip = vk == VK_ESCAPE
            && self.background_id != 0
            && record_key.is_none()
            && mods.matches_mask(&ModifierMask {
                shift: Some(ModifierSide::Any),
                ..Default::default()
            })
            && self.compiled.can_use_shift_esc();
        if cancel || skip {
            self.control_vk = Some(vk);
            let action = if (!cancel || (!is_recording && daemon_phase == DaemonPhase::Polishing))
                && self.background_id != 0
            {
                HotkeyAction::UseRaw {
                    session_id: self.background_id,
                }
            } else if cancel
                && !is_recording
                && daemon_phase == DaemonPhase::Transcribing
                && self.transcribing_id != 0
            {
                HotkeyAction::CancelTranscription {
                    session_id: self.transcribing_id,
                }
            } else {
                self.optimistic_recording = false;
                if let Some(active) = &mut self.swallowed {
                    active.started_recording_on_down = false;
                }
                HotkeyAction::CancelSession
            };
            return KeyDecision {
                swallow: true,
                action: Some(action),
                needs_menu_mask: !TriggerKey::is_modifier_vk(vk)
                    && (self.mods.lalt || self.mods.ralt || self.mods.lwin || self.mods.rwin),
            };
        }

        if let Some((force_raw, hk)) = record_key {
            let needs_menu_mask = !TriggerKey::is_modifier_vk(vk) && hk.modifiers.uses_alt_or_win();
            if is_recording {
                // Pressing hotkey again while recording stops recording (SingleOrLong toggle or Toggle mode).
                self.optimistic_recording = false;
                self.swallowed = Some(SwallowedKey {
                    vk,
                    held_mods: self.mods,
                    pressed_at: now,
                    started_recording_on_down: false,
                });
                return KeyDecision {
                    swallow: true,
                    action: Some(HotkeyAction::StopRecording),
                    needs_menu_mask,
                };
            }

            // Recognition, polishing and ordered output do not occupy the microphone.
            self.optimistic_recording = true;
            self.optimistic_epoch = daemon_epoch;
            self.swallowed = Some(SwallowedKey {
                vk,
                held_mods: self.mods,
                pressed_at: now,
                started_recording_on_down: true,
            });
            return KeyDecision {
                swallow: true,
                action: Some(HotkeyAction::StartRecording { force_raw }),
                needs_menu_mask,
            };
        }

        KeyDecision::PASS
    }

    pub fn on_key_up(
        &mut self,
        vk: u32,
        now: Instant,
        daemon_phase: DaemonPhase,
        daemon_epoch: u64,
    ) -> KeyDecision {
        // Always clear modifier state on keyup so modifiers never get stuck.
        self.mods.set_vk(vk, false);
        if let Some(active) = &mut self.swallowed {
            active.held_mods.set_vk(vk, false);
        }
        if self.control_vk == Some(vk) {
            self.control_vk = None;
            return KeyDecision {
                swallow: true,
                ..KeyDecision::PASS
            };
        }

        if let Some(active) = self.swallowed {
            if active.vk == vk {
                self.swallowed = None;

                let optimistic_active =
                    self.optimistic_recording && self.optimistic_epoch == daemon_epoch;
                let still_recording = daemon_phase == DaemonPhase::Recording || optimistic_active;

                let action = if active.started_recording_on_down && still_recording {
                    match self.compiled.trigger_mode {
                        TriggerMode::Hold => {
                            self.optimistic_recording = false;
                            Some(HotkeyAction::StopRecording)
                        }
                        TriggerMode::Toggle => None,
                        TriggerMode::SingleOrLong => {
                            let held_ms =
                                now.saturating_duration_since(active.pressed_at).as_millis() as u64;
                            if held_ms >= self.compiled.hold_threshold_ms {
                                self.optimistic_recording = false;
                                Some(HotkeyAction::StopRecording)
                            } else {
                                // Short tap (< threshold): remain recording in toggle mode.
                                None
                            }
                        }
                    }
                } else {
                    None
                };

                return KeyDecision {
                    swallow: true,
                    action,
                    needs_menu_mask: false,
                };
            }
        }

        KeyDecision::PASS
    }
}

// ---------------------------------------------------------------------------
// Win32 WH_KEYBOARD_LL Hook Runtime
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod platform {
    use super::*;
    use std::cell::RefCell;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::Mutex;
    use std::thread::{self, JoinHandle};
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
        WH_KEYBOARD_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
    };

    const WM_HOTKEY_RELOAD: u32 = WM_APP + 1;
    const VK_MENU_MASK: u16 = 0xE8; // Unassigned VK used to suppress bare Alt/Win menu activation.

    struct HookRuntime {
        machine: HotkeyStateMachine,
        phase_atomic: Arc<AtomicU8>,
        epoch_atomic: Arc<AtomicU64>,
        background_id: Arc<AtomicU64>,
        transcribing_id: Arc<AtomicU64>,
        draft_armed: Arc<AtomicBool>,
        action_tx: mpsc::UnboundedSender<HotkeyAction>,
        pending_config: Arc<Mutex<Option<HotkeyConfig>>>,
    }

    thread_local! {
        static HOOK_RUNTIME: RefCell<Option<HookRuntime>> = const { RefCell::new(None) };
    }

    fn is_vk_down_async(vk: u32) -> bool {
        unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
    }

    /// Resyncs any modifier bits that might have missed a keyup across UAC / Lock Screen / Sleep.
    fn resync_stale_modifiers(mods: &mut ModifierState, incoming_vk: u32) {
        if mods.lctrl && incoming_vk != VK_LCONTROL && !is_vk_down_async(VK_LCONTROL) {
            mods.lctrl = false;
        }
        if mods.rctrl && incoming_vk != VK_RCONTROL && !is_vk_down_async(VK_RCONTROL) {
            mods.rctrl = false;
        }
        if mods.lalt && incoming_vk != VK_LMENU && !is_vk_down_async(VK_LMENU) {
            mods.lalt = false;
        }
        if mods.ralt && incoming_vk != VK_RMENU && !is_vk_down_async(VK_RMENU) {
            mods.ralt = false;
        }
        if mods.lshift && incoming_vk != VK_LSHIFT && !is_vk_down_async(VK_LSHIFT) {
            mods.lshift = false;
        }
        if mods.rshift && incoming_vk != VK_RSHIFT && !is_vk_down_async(VK_RSHIFT) {
            mods.rshift = false;
        }
        if mods.lwin && incoming_vk != VK_LWIN && !is_vk_down_async(VK_LWIN) {
            mods.lwin = false;
        }
        if mods.rwin && incoming_vk != VK_RWIN && !is_vk_down_async(VK_RWIN) {
            mods.rwin = false;
        }
    }

    fn send_menu_mask_key() {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(VK_MENU_MASK),
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    unsafe fn low_level_keyboard_proc_inner(
        n_code: i32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        if n_code < 0 || l_param.0 == 0 {
            return CallNextHookEx(HHOOK::default(), n_code, w_param, l_param);
        }

        let kb = &*(l_param.0 as *const KBDLLHOOKSTRUCT);

        // Ignore synthetic keystrokes injected by ToSay (`SendInput`) or other automation tools.
        if (kb.flags.0 & LLKHF_INJECTED.0) != 0 {
            return CallNextHookEx(HHOOK::default(), n_code, w_param, l_param);
        }

        let msg = w_param.0 as u32;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if !is_down && !is_up {
            return CallNextHookEx(HHOOK::default(), n_code, w_param, l_param);
        }

        let vk = kb.vkCode;
        let now = Instant::now();

        let decision = HOOK_RUNTIME.with(|cell| {
            let Ok(mut borrow) = cell.try_borrow_mut() else {
                return KeyDecision::PASS;
            };
            let Some(rt) = borrow.as_mut() else {
                return KeyDecision::PASS;
            };

            let phase = u8_to_phase(rt.phase_atomic.load(Ordering::Acquire));
            let epoch = rt.epoch_atomic.load(Ordering::Acquire);

            let dec = if is_down {
                resync_stale_modifiers(rt.machine.modifiers_mut(), vk);
                rt.machine
                    .clear_stale_swallowed_if(|sw_vk| sw_vk == vk || is_vk_down_async(sw_vk));
                rt.machine.background_id = rt.background_id.load(Ordering::Acquire);
                rt.machine.transcribing_id = rt.transcribing_id.load(Ordering::Acquire);
                rt.machine.draft_armed = rt.draft_armed.load(Ordering::Acquire);
                rt.machine.on_key_down(vk, now, phase, epoch)
            } else {
                rt.machine.on_key_up(vk, now, phase, epoch)
            };

            if let Some(action) = dec.action {
                let _ = rt.action_tx.send(action);
            }
            dec
        });

        if decision.needs_menu_mask {
            send_menu_mask_key();
        }

        if decision.swallow {
            LRESULT(1)
        } else {
            CallNextHookEx(HHOOK::default(), n_code, w_param, l_param)
        }
    }

    unsafe extern "system" fn low_level_keyboard_proc(
        n_code: i32,
        w_param: WPARAM,
        l_param: LPARAM,
    ) -> LRESULT {
        match catch_unwind(AssertUnwindSafe(|| {
            low_level_keyboard_proc_inner(n_code, w_param, l_param)
        })) {
            Ok(res) => res,
            Err(_) => {
                tracing::error!("Caught unexpected panic inside low_level_keyboard_proc");
                CallNextHookEx(HHOOK::default(), n_code, w_param, l_param)
            }
        }
    }

    pub struct HotkeyEngine {
        thread_id: u32,
        pending_config: Arc<Mutex<Option<HotkeyConfig>>>,
        join_handle: Option<JoinHandle<()>>,
    }

    impl HotkeyEngine {
        pub fn start(
            initial_config: HotkeyConfig,
            phase_atomic: Arc<AtomicU8>,
            epoch_atomic: Arc<AtomicU64>,
            background_id: Arc<AtomicU64>,
            transcribing_id: Arc<AtomicU64>,
            draft_armed: Arc<AtomicBool>,
            action_tx: mpsc::UnboundedSender<HotkeyAction>,
        ) -> Result<Self, String> {
            let pending_config: Arc<Mutex<Option<HotkeyConfig>>> = Arc::new(Mutex::new(None));
            let pending_clone = Arc::clone(&pending_config);
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<u32, String>>();

            let join_handle = thread::Builder::new()
                .name("tosay-hotkey-hook".to_string())
                .spawn(move || unsafe {
                    let tid = GetCurrentThreadId();
                    let hook = match SetWindowsHookExW(
                        WH_KEYBOARD_LL,
                        Some(low_level_keyboard_proc),
                        None,
                        0,
                    ) {
                        Ok(h) => h,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("SetWindowsHookExW failed: {e}")));
                            return;
                        }
                    };

                    HOOK_RUNTIME.with(|cell| {
                        *cell.borrow_mut() = Some(HookRuntime {
                            machine: HotkeyStateMachine::new(&initial_config),
                            phase_atomic,
                            epoch_atomic,
                            background_id,
                            transcribing_id,
                            draft_armed,
                            action_tx,
                            pending_config: pending_clone,
                        });
                    });

                    let _ = ready_tx.send(Ok(tid));
                    tracing::info!(
                        "Global WH_KEYBOARD_LL hook installed (primary={}, raw_asr={:?}, mode={:?})",
                        initial_config.primary,
                        initial_config.raw_asr,
                        initial_config.trigger_mode
                    );

                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        if msg.message == WM_HOTKEY_RELOAD {
                            HOOK_RUNTIME.with(|cell| {
                                if let Ok(mut b) = cell.try_borrow_mut() {
                                    if let Some(rt) = b.as_mut() {
                                        if let Ok(mut guard) = rt.pending_config.lock() {
                                            if let Some(new_cfg) = guard.take() {
                                                tracing::info!(
                                                    "Hot-reloaded hotkey config (primary={}, raw_asr={:?}, mode={:?})",
                                                    new_cfg.primary,
                                                    new_cfg.raw_asr,
                                                    new_cfg.trigger_mode
                                                );
                                                rt.machine.update_config(&new_cfg);
                                            }
                                        }
                                    }
                                }
                            });
                            continue;
                        }
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    let _ = UnhookWindowsHookEx(hook);
                    HOOK_RUNTIME.with(|cell| {
                        *cell.borrow_mut() = None;
                    });
                    tracing::info!("Global WH_KEYBOARD_LL hook uninstalled cleanly");
                })
                .map_err(|e| format!("Failed spawning hotkey thread: {e}"))?;

            let thread_id = ready_rx
                .recv()
                .map_err(|_| "Hotkey thread exited unexpectedly before startup".to_string())??;

            Ok(Self {
                thread_id,
                pending_config,
                join_handle: Some(join_handle),
            })
        }

        /// Hot-reloads hotkey configuration on the hook thread without restarting the hook.
        pub fn update_config(&self, config: HotkeyConfig) {
            if let Ok(mut guard) = self.pending_config.lock() {
                *guard = Some(config);
            }
            unsafe {
                let _ = PostThreadMessageW(
                    self.thread_id,
                    WM_HOTKEY_RELOAD,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }

        pub fn shutdown(mut self) {
            self.stop_inner();
        }

        fn stop_inner(&mut self) {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            if let Some(handle) = self.join_handle.take() {
                let _ = handle.join();
            }
        }
    }

    impl Drop for HotkeyEngine {
        fn drop(&mut self) {
            self.stop_inner();
        }
    }
}

#[cfg(windows)]
pub use platform::HotkeyEngine;

#[cfg(not(windows))]
pub struct HotkeyEngine;

#[cfg(not(windows))]
impl HotkeyEngine {
    pub fn start(
        _initial_config: HotkeyConfig,
        _phase_atomic: Arc<AtomicU8>,
        _epoch_atomic: Arc<AtomicU64>,
        _background_id: Arc<AtomicU64>,
        _transcribing_id: Arc<AtomicU64>,
        _draft_armed: Arc<AtomicBool>,
        _action_tx: mpsc::UnboundedSender<HotkeyAction>,
    ) -> Result<Self, String> {
        Ok(Self)
    }

    pub fn update_config(&self, _config: HotkeyConfig) {}

    pub fn shutdown(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn parses_various_hotkey_specs() {
        let ctrl_space = parse_hotkey("Ctrl+Space").unwrap();
        assert_eq!(ctrl_space.modifiers.ctrl, Some(ModifierSide::Any));
        assert_eq!(ctrl_space.modifiers.shift, None);
        assert_eq!(ctrl_space.trigger, TriggerKey::ExactVk(VK_SPACE));

        let ctrl_shift_space = parse_hotkey("Ctrl+Shift+Space").unwrap();
        assert_eq!(ctrl_shift_space.modifiers.ctrl, Some(ModifierSide::Any));
        assert_eq!(ctrl_shift_space.modifiers.shift, Some(ModifierSide::Any));
        assert_eq!(ctrl_shift_space.trigger, TriggerKey::ExactVk(VK_SPACE));

        let right_alt = parse_hotkey("RightAlt").unwrap();
        assert_eq!(right_alt.modifiers, ModifierMask::default());
        assert_eq!(right_alt.trigger, TriggerKey::ExactVk(VK_RMENU));

        let alt_z = parse_hotkey("Alt+Z").unwrap();
        assert_eq!(alt_z.modifiers.alt, Some(ModifierSide::Any));
        assert_eq!(alt_z.trigger, TriggerKey::ExactVk(b'Z' as u32));

        let f8 = parse_hotkey("F8").unwrap();
        assert_eq!(f8.modifiers, ModifierMask::default());
        assert_eq!(f8.trigger, TriggerKey::ExactVk(VK_F1 + 7));

        let left_ctrl_k = parse_hotkey("ControlLeft+KeyK").unwrap();
        assert_eq!(left_ctrl_k.modifiers.ctrl, Some(ModifierSide::Left));
        assert_eq!(left_ctrl_k.trigger, TriggerKey::ExactVk(b'K' as u32));

        assert!(parse_hotkey("").is_none());
        assert!(parse_hotkey("Ctrl+UnknownKey123").is_none());
        assert!(parse_hotkey("A+B").is_none());
    }

    #[test]
    fn distinguishes_primary_and_raw_asr_without_collision() {
        let cfg = HotkeyConfig {
            primary: "Ctrl+Space".into(),
            raw_asr: Some("Ctrl+Shift+Space".into()),
            cancel: "Esc".into(),
            trigger_mode: TriggerMode::SingleOrLong,
            hold_threshold_ms: 300,
        };
        let mut sm = HotkeyStateMachine::new(&cfg);
        let t0 = Instant::now();

        // Hold LCtrl + press Space -> Primary (force_raw = false), Space swallowed, Ctrl passed through
        assert!(!sm.on_key_down(VK_LCONTROL, t0, DaemonPhase::Idle, 0).swallow);
        let d = sm.on_key_down(VK_SPACE, t0, DaemonPhase::Idle, 0);
        assert!(d.swallow);
        assert_eq!(d.action, Some(HotkeyAction::StartRecording { force_raw: false }));

        // Release Space quickly (<300ms) -> stays recording (toggle latched), Space keyup swallowed
        let d_up = sm.on_key_up(VK_SPACE, t0 + Duration::from_millis(80), DaemonPhase::Recording, 0);
        assert!(d_up.swallow);
        assert_eq!(d_up.action, None);
        assert!(!sm.on_key_up(VK_LCONTROL, t0 + Duration::from_millis(90), DaemonPhase::Recording, 0).swallow);

        // Press Ctrl+Space again -> StopRecording
        sm.on_key_down(VK_LCONTROL, t0 + Duration::from_millis(500), DaemonPhase::Recording, 0);
        let d_stop = sm.on_key_down(VK_SPACE, t0 + Duration::from_millis(510), DaemonPhase::Recording, 0);
        assert!(d_stop.swallow);
        assert_eq!(d_stop.action, Some(HotkeyAction::StopRecording));
        sm.on_key_up(VK_SPACE, t0 + Duration::from_millis(550), DaemonPhase::Transcribing, 0);
        sm.on_key_up(VK_LCONTROL, t0 + Duration::from_millis(560), DaemonPhase::Transcribing, 0);

        // Now Idle (epoch 1): Hold LCtrl + LShift + Space -> RawAsr (force_raw = true)
        sm.on_key_down(VK_LCONTROL, t0 + Duration::from_secs(2), DaemonPhase::Idle, 1);
        sm.on_key_down(VK_LSHIFT, t0 + Duration::from_secs(2), DaemonPhase::Idle, 1);
        let d_raw = sm.on_key_down(VK_SPACE, t0 + Duration::from_secs(2), DaemonPhase::Idle, 1);
        assert!(d_raw.swallow);
        assert_eq!(d_raw.action, Some(HotkeyAction::StartRecording { force_raw: true }));
    }

    #[test]
    fn single_or_long_hold_stops_on_release_and_ignores_auto_repeat() {
        let cfg = HotkeyConfig::default();
        let mut sm = HotkeyStateMachine::new(&cfg);
        let t0 = Instant::now();

        sm.on_key_down(VK_LCONTROL, t0, DaemonPhase::Idle, 0);
        let d1 = sm.on_key_down(VK_SPACE, t0, DaemonPhase::Idle, 0);
        assert_eq!(d1.action, Some(HotkeyAction::StartRecording { force_raw: false }));

        // OS key auto-repeat while held -> swallowed, no duplicate action
        let rep = sm.on_key_down(VK_SPACE, t0 + Duration::from_millis(200), DaemonPhase::Recording, 0);
        assert!(rep.swallow);
        assert_eq!(rep.action, None);

        // Release Ctrl BEFORE releasing Space -> Space release must STILL stop recording!
        assert!(!sm.on_key_up(VK_LCONTROL, t0 + Duration::from_millis(350), DaemonPhase::Recording, 0).swallow);
        let d_up = sm.on_key_up(VK_SPACE, t0 + Duration::from_millis(400), DaemonPhase::Recording, 0);
        assert!(d_up.swallow);
        assert_eq!(d_up.action, Some(HotkeyAction::StopRecording));
    }

    #[test]
    fn hold_and_toggle_modes_behave_strictly() {
        let t0 = Instant::now();

        // Hold mode: even a 50ms quick tap stops on release
        let hold_cfg = HotkeyConfig {
            primary: "RightAlt".into(),
            raw_asr: None,
            cancel: "Esc".into(),
            trigger_mode: TriggerMode::Hold,
            hold_threshold_ms: 300,
        };
        let mut sm = HotkeyStateMachine::new(&hold_cfg);
        let d1 = sm.on_key_down(VK_RMENU, t0, DaemonPhase::Idle, 0);
        assert!(d1.swallow);
        assert_eq!(d1.action, Some(HotkeyAction::StartRecording { force_raw: false }));
        // LeftAlt must NOT trigger RightAlt
        assert!(!sm.on_key_down(VK_LMENU, t0 + Duration::from_millis(10), DaemonPhase::Idle, 0).swallow);
        let d2 = sm.on_key_up(VK_RMENU, t0 + Duration::from_millis(50), DaemonPhase::Recording, 0);
        assert!(d2.swallow);
        assert_eq!(d2.action, Some(HotkeyAction::StopRecording));

        // Toggle mode: even a 2-second hold does NOT stop on release
        let toggle_cfg = HotkeyConfig {
            primary: "F8".into(),
            raw_asr: None,
            cancel: "Esc".into(),
            trigger_mode: TriggerMode::Toggle,
            hold_threshold_ms: 300,
        };
        let mut sm2 = HotkeyStateMachine::new(&toggle_cfg);
        let s1 = sm2.on_key_down(VK_F1 + 7, t0, DaemonPhase::Idle, 0);
        assert_eq!(s1.action, Some(HotkeyAction::StartRecording { force_raw: false }));
        let s2 = sm2.on_key_up(VK_F1 + 7, t0 + Duration::from_secs(2), DaemonPhase::Recording, 0);
        assert!(s2.swallow);
        assert_eq!(s2.action, None);
        let s3 = sm2.on_key_down(VK_F1 + 7, t0 + Duration::from_secs(3), DaemonPhase::Recording, 0);
        assert_eq!(s3.action, Some(HotkeyAction::StopRecording));
    }

    #[test]
    fn esc_cancel_only_swallows_during_active_session() {
        let cfg = HotkeyConfig::default();
        let mut sm = HotkeyStateMachine::new(&cfg);
        let t0 = Instant::now();

        // Idle: Esc MUST pass through untouched
        let idle_esc = sm.on_key_down(VK_ESCAPE, t0, DaemonPhase::Idle, 0);
        assert!(!idle_esc.swallow);
        assert_eq!(idle_esc.action, None);
        assert!(!sm.on_key_up(VK_ESCAPE, t0 + Duration::from_millis(30), DaemonPhase::Idle, 0).swallow);

        // Recording / Transcribing / Polishing: Esc MUST swallow and emit CancelSession
        for phase in [
            DaemonPhase::Recording,
            DaemonPhase::Transcribing,
            DaemonPhase::Polishing,
        ] {
            let d = sm.on_key_down(VK_ESCAPE, t0, phase, 0);
            assert!(d.swallow, "Esc must swallow in {phase:?}");
            assert_eq!(d.action, Some(HotkeyAction::CancelSession));
            let u = sm.on_key_up(VK_ESCAPE, t0 + Duration::from_millis(20), phase, 0);
            assert!(u.swallow);
        }

        // Injecting / Error: Esc passes through
        assert!(!sm.on_key_down(VK_ESCAPE, t0, DaemonPhase::Injecting, 0).swallow);
        assert!(!sm.on_key_down(VK_ESCAPE, t0, DaemonPhase::Error, 0).swallow);
    }

    #[test]
    fn alt_combo_requests_menu_mask() {
        let cfg = HotkeyConfig {
            primary: "Alt+Z".into(),
            ..Default::default()
        };
        let mut sm = HotkeyStateMachine::new(&cfg);
        let t0 = Instant::now();
        sm.on_key_down(VK_LMENU, t0, DaemonPhase::Idle, 0);
        let d = sm.on_key_down(b'Z' as u32, t0, DaemonPhase::Idle, 0);
        assert!(d.swallow);
        assert!(d.needs_menu_mask);
        assert_eq!(d.action, Some(HotkeyAction::StartRecording { force_raw: false }));
    }
}
