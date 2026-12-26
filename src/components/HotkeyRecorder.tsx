import { Keyboard, RotateCcw, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";

interface HotkeyRecorderProps {
  value: string | null;
  onChange: (next: string | null) => void;
  allowEmpty?: boolean;
  allowEscape?: boolean;
  defaultValue?: string | null;
  placeholder?: string;
}

const MODIFIER_CODE_MAP: Record<string, string> = {
  AltRight: "RightAlt",
  AltLeft: "LeftAlt",
  ControlRight: "RightCtrl",
  ControlLeft: "LeftCtrl",
  ShiftRight: "RightShift",
  ShiftLeft: "LeftShift",
  MetaLeft: "LeftWin",
  MetaRight: "RightWin",
};

function normalizeMainKey(e: KeyboardEvent): string | null {
  const { code, key } = e;
  if (code in MODIFIER_CODE_MAP) return null;

  if (code === "Space" || key === " ") return "Space";
  if (code === "Escape" || key === "Escape") return "Esc";
  if (code === "Enter" || code === "NumpadEnter") return "Enter";
  if (code === "Tab") return "Tab";
  if (code === "Backspace") return "Backspace";
  if (code === "Delete") return "Delete";
  if (code === "Insert") return "Insert";
  if (code === "Home") return "Home";
  if (code === "End") return "End";
  if (code === "PageUp") return "PageUp";
  if (code === "PageDown") return "PageDown";
  if (code === "Backquote") return "`";
  if (code === "Minus") return "-";
  if (code === "Equal") return "=";
  if (code === "BracketLeft") return "[";
  if (code === "BracketRight") return "]";
  if (code === "Backslash") return "\\";
  if (code === "Semicolon") return ";";
  if (code === "Quote") return "'";
  if (code === "Comma") return ",";
  if (code === "Period") return ".";
  if (code === "Slash") return "/";
  if (code === "CapsLock") return "CapsLock";
  if (/^Arrow(Up|Down|Left|Right)$/.test(code)) return code.slice(5);

  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) {
    return code;
  }
  if (/^Key([A-Z])$/.test(code)) {
    return code.slice(3);
  }
  if (/^Digit([0-9])$/.test(code)) {
    return code.slice(5);
  }
  if (/^Numpad([0-9]|Add|Subtract|Decimal|Divide)$/.test(code)) {
    return code;
  }
  return null;
}

function splitKeycaps(combo: string | null): string[] {
  if (!combo || !combo.trim()) return [];
  return combo
    .split("+")
    .map((k) => k.trim())
    .filter(Boolean);
}

export function HotkeyRecorder({
  value,
  onChange,
  allowEmpty = false,
  allowEscape = false,
  defaultValue,
  placeholder = "未设置（点击录制）",
}: HotkeyRecorderProps) {
  const [recording, setRecording] = useState(false);
  const [livePreview, setLivePreview] = useState<string[]>([]);
  const containerRef = useRef<HTMLDivElement>(null);
  const soloModifierRef = useRef<string | null>(null);
  const committedRef = useRef(false);

  useEffect(() => {
    if (!recording) return;

    soloModifierRef.current = null;
    committedRef.current = false;
    setLivePreview([]);

    const handleKeyDown = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();

      if (e.repeat) return;

      // Esc cancels recording unless this slot explicitly records the cancel key
      if (e.code === "Escape" && !allowEscape) {
        setRecording(false);
        setLivePreview([]);
        return;
      }

      const mods: string[] = [];
      if (e.ctrlKey) mods.push("Ctrl");
      if (e.altKey) mods.push("Alt");
      if (e.shiftKey) mods.push("Shift");
      if (e.metaKey) mods.push("Win");

      const mainKey = normalizeMainKey(e);

      if (!mainKey) {
        // Pure modifier pressed: allow solo modifier capture on keyup (e.g. RightAlt)
        const mappedSolo = MODIFIER_CODE_MAP[e.code] ?? null;
        if (mods.length === 1 && mappedSolo) {
          soloModifierRef.current = mappedSolo;
          setLivePreview([mappedSolo]);
        } else {
          soloModifierRef.current = null;
          setLivePreview(mappedSolo ? mods : ["不支持此键，请重新按键"]);
        }
        return;
      }

      // Main key pressed -> commit immediately
      soloModifierRef.current = null;
      committedRef.current = true;
      const combo = [...mods, mainKey].join("+");
      onChange(combo);
      setRecording(false);
      setLivePreview([]);
    };

    const handleKeyUp = (e: KeyboardEvent) => {
      if (!recording || committedRef.current) return;
      e.preventDefault();
      e.stopPropagation();

      const solo = soloModifierRef.current;
      if (solo && MODIFIER_CODE_MAP[e.code] === solo) {
        committedRef.current = true;
        onChange(solo);
        setRecording(false);
        setLivePreview([]);
      }
    };

    const handlePointerDown = (e: MouseEvent) => {
      if (
        containerRef.current &&
        !containerRef.current.contains(e.target as Node)
      ) {
        setRecording(false);
        setLivePreview([]);
      }
    };

    window.addEventListener("keydown", handleKeyDown, true);
    window.addEventListener("keyup", handleKeyUp, true);
    window.addEventListener("mousedown", handlePointerDown, true);

    return () => {
      window.removeEventListener("keydown", handleKeyDown, true);
      window.removeEventListener("keyup", handleKeyUp, true);
      window.removeEventListener("mousedown", handlePointerDown, true);
    };
  }, [recording, allowEscape, onChange]);

  const caps = recording ? livePreview : splitKeycaps(value);
  const showReset =
    defaultValue !== undefined && value !== defaultValue && !recording;

  return (
    <div ref={containerRef} className="flex items-center gap-2">
      <button
        type="button"
        onClick={() => setRecording((prev) => !prev)}
        className={`min-w-[210px] h-9 px-3 rounded-md border text-left flex items-center justify-between gap-2 transition-colors duration-150 ${
          recording
            ? "border-notion-blue bg-[#F2F8FE] ring-2 ring-notion-blue/20"
            : "border-notion-border bg-white hover:bg-notion-sidebar"
        }`}
      >
        <span className="flex items-center gap-1.5 flex-wrap">
          {recording ? (
            caps.length > 0 ? (
              caps.map((cap, i) => (
                <span key={`${cap}-${i}`} className="inline-flex items-center gap-1">
                  {i > 0 && <span className="text-notion-subtle text-[12px]">+</span>}
                  <kbd className="inline-flex items-center rounded bg-white border border-notion-blue/40 border-b-2 px-1.5 py-0.5 font-mono text-[12px] text-notion-blue">
                    {cap}
                  </kbd>
                </span>
              ))
            ) : (
              <span className="text-[13px] text-notion-blue">
                {allowEscape
                  ? "请按下快捷键（支持 Esc）…"
                  : "请按下组合键或单修饰键…"}
              </span>
            )
          ) : caps.length > 0 ? (
            caps.map((cap, i) => (
              <span key={`${cap}-${i}`} className="inline-flex items-center gap-1">
                {i > 0 && <span className="text-notion-subtle text-[12px]">+</span>}
                <kbd className="inline-flex items-center rounded bg-notion-sidebar border border-[#DCDCD8] border-b-2 px-1.5 py-0.5 font-mono text-[12px] font-medium text-notion-ink">
                  {cap}
                </kbd>
              </span>
            ))
          ) : (
            <span className="text-[13px] text-notion-subtle">{placeholder}</span>
          )}
        </span>

        <Keyboard
          className={`w-3.5 h-3.5 shrink-0 ${
            recording ? "text-notion-blue" : "text-notion-subtle"
          }`}
        />
      </button>

      {allowEmpty && value && !recording && (
        <button
          type="button"
          onClick={() => onChange(null)}
          title="清除此快捷键"
          aria-label="清除此快捷键"
          className="h-9 px-2.5 rounded-md border border-notion-border bg-white text-[13px] text-notion-muted hover:text-notion-ink hover:bg-notion-hover transition-colors duration-150 inline-flex items-center gap-1"
        >
          <X className="w-3.5 h-3.5" />
          <span>清除</span>
        </button>
      )}

      {showReset && (
        <button
          type="button"
          onClick={() => onChange(defaultValue ?? null)}
          title="恢复默认"
          aria-label="恢复默认"
          className="h-9 w-9 rounded-md border border-transparent text-notion-muted hover:text-notion-ink hover:bg-notion-hover transition-colors duration-150 inline-flex items-center justify-center"
        >
          <RotateCcw className="w-3.5 h-3.5" />
        </button>
      )}
    </div>
  );
}
