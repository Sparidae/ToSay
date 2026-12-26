import { Eye, EyeOff, Check, AlertCircle, Info, RotateCcw, X } from "lucide-react";
import { useState } from "react";

// ---------------------------------------------------------------------------
// Notion Toggle Switch
// ---------------------------------------------------------------------------

interface ToggleSwitchProps {
  checked: boolean;
  onChange: (next: boolean) => void;
  disabled?: boolean;
  label?: string;
  size?: "sm" | "md";
}

export function ToggleSwitch({
  checked,
  onChange,
  disabled = false,
  label,
  size = "md",
}: ToggleSwitchProps) {
  const trackSize = size === "sm" ? "w-8 h-[18px]" : "w-9 h-5";
  const thumbSize = size === "sm" ? "w-3.5 h-3.5" : "w-4 h-4";
  const translateOn = size === "sm" ? "translate-x-3.5" : "translate-x-4";

  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex shrink-0 items-center rounded-full p-[2px] transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-notion-blue/40 ${trackSize} ${
        checked ? "bg-notion-blue" : "bg-[#D3D1CB]"
      } ${disabled ? "opacity-50 cursor-not-allowed" : "cursor-pointer"}`}
    >
      <span
        className={`inline-block rounded-full bg-white shadow-sm transition-transform duration-150 ${thumbSize} ${
          checked ? translateOn : "translate-x-0"
        }`}
      />
    </button>
  );
}

// ---------------------------------------------------------------------------
// Connected Notion Segmented Control
// ---------------------------------------------------------------------------

export interface SegmentOption<T extends string> {
  value: T;
  label: string;
}

interface SegmentedControlProps<T extends string> {
  value: T;
  options: SegmentOption<T>[];
  onChange: (value: T) => void;
  size?: "sm" | "md";
  ariaLabel?: string;
}

export function SegmentedControl<T extends string>({
  value,
  options,
  onChange,
  size = "md",
  ariaLabel,
}: SegmentedControlProps<T>) {
  const pad = size === "sm" ? "px-2.5 py-1 text-[13px]" : "px-3 py-1.5 text-[13px]";

  return (
    <div
      role="radiogroup"
      aria-label={ariaLabel}
      className="inline-flex items-center rounded-md bg-notion-sidebar p-0.5 border border-notion-border"
    >
      {options.map((opt) => {
        const active = opt.value === value;
        return (
          <button
            key={opt.value}
            type="button"
            role="radio"
            aria-checked={active}
            onClick={() => onChange(opt.value)}
            className={`rounded-[5px] font-medium transition-colors duration-150 whitespace-nowrap ${pad} ${
              active
                ? "bg-white text-notion-ink shadow-[0_1px_2px_rgba(15,15,15,0.06)]"
                : "text-notion-muted hover:text-notion-ink"
            }`}
          >
            {opt.label}
          </button>
        );
      })}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Masked API Key Input with Reveal Toggle
// ---------------------------------------------------------------------------

interface SecretInputProps {
  value: string;
  onChange: (next: string) => void;
  placeholder?: string;
  id?: string;
}

export function SecretInput({
  value,
  onChange,
  placeholder = "sk-...",
  id,
}: SecretInputProps) {
  const [revealed, setRevealed] = useState(false);

  return (
    <div className="relative flex items-center">
      <input
        id={id}
        type={revealed ? "text" : "password"}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        autoComplete="off"
        spellCheck={false}
        className="w-full rounded-md border border-notion-border bg-white pl-3 pr-9 py-1.5 font-mono text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15 transition-colors duration-150"
      />
      <button
        type="button"
        onClick={() => setRevealed((r) => !r)}
        title={revealed ? "隐藏密钥" : "显示密钥"}
        aria-label={revealed ? "隐藏密钥" : "显示密钥"}
        className="absolute right-2 p-1 rounded text-notion-muted hover:text-notion-ink hover:bg-notion-hover transition-colors duration-150"
      >
        {revealed ? <EyeOff className="w-3.5 h-3.5" /> : <Eye className="w-3.5 h-3.5" />}
      </button>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Minimal Floating Toast Notification
// ---------------------------------------------------------------------------

export interface ToastAction {
  label: string;
  onClick: () => Promise<void> | void;
}

export interface ToastMessage {
  id: number;
  kind: "success" | "error" | "info";
  text: string;
  detail?: string;
  action?: ToastAction;
}

export function ToastContainer({
  toasts,
  onDismiss,
}: {
  toasts: ToastMessage[];
  onDismiss?: (id: number) => void;
}) {
  if (toasts.length === 0) return null;

  return (
    <div
      aria-live="polite"
      className="fixed bottom-5 right-6 z-50 flex flex-col items-end gap-2 pointer-events-none"
    >
      {toasts.map((t) => (
        <ToastItem key={t.id} toast={t} onDismiss={onDismiss} />
      ))}
    </div>
  );
}

function ToastItem({
  toast,
  onDismiss,
}: {
  toast: ToastMessage;
  onDismiss?: (id: number) => void;
}) {
  const [busy, setBusy] = useState(false);

  const icon =
    toast.kind === "success" ? (
      <Check className="w-3.5 h-3.5 text-[#4AC2A8] shrink-0 mt-0.5" />
    ) : toast.kind === "error" ? (
      <AlertCircle className="w-3.5 h-3.5 text-[#F07171] shrink-0 mt-0.5" />
    ) : (
      <Info className="w-3.5 h-3.5 text-[#6EB5FF] shrink-0 mt-0.5" />
    );

  const handleAction = async () => {
    if (!toast.action || busy) return;
    setBusy(true);
    try {
      await toast.action.onClick();
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="pointer-events-auto max-w-[460px] flex items-center gap-3 rounded-md bg-notion-ink px-3.5 py-2.5 text-[13px] text-white shadow-[0_4px_14px_rgba(15,15,15,0.18)]">
      <div className="flex items-start gap-2 min-w-0">
        {icon}
        <div className="min-w-0 space-y-0.5">
          <div className="leading-snug">{toast.text}</div>
          {toast.detail && (
            <div className="font-mono text-[12px] text-white/80 leading-snug break-words">
              {toast.detail}
            </div>
          )}
        </div>
      </div>

      {toast.action && (
        <div className="flex items-center gap-1 shrink-0 pl-1">
          <button
            type="button"
            disabled={busy}
            onClick={() => void handleAction()}
            className="inline-flex items-center gap-1 rounded bg-white/15 hover:bg-white/25 disabled:opacity-50 border border-white/20 px-2.5 py-1 text-[12px] font-medium text-white transition-colors duration-150 cursor-pointer"
          >
            <RotateCcw className="w-3 h-3" />
            <span>{busy ? "撤销中…" : toast.action.label}</span>
          </button>
          {onDismiss && (
            <button
              type="button"
              onClick={() => onDismiss(toast.id)}
              aria-label="关闭通知"
              className="p-1 rounded text-white/60 hover:text-white hover:bg-white/10 transition-colors duration-150"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          )}
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------
// Notion Underline Tab Button
// ---------------------------------------------------------------------------

export function NotionTabButton({
  active,
  onClick,
  label,
  suffix,
  suffixTone = "muted",
}: {
  active: boolean;
  onClick: () => void;
  label: string;
  suffix?: string;
  suffixTone?: "muted" | "amber" | "blue";
}) {
  const suffixColor =
    suffixTone === "amber"
      ? "text-notion-amber"
      : suffixTone === "blue"
      ? "text-notion-blue"
      : "text-notion-subtle";

  return (
    <button
      type="button"
      role="tab"
      aria-selected={active}
      onClick={onClick}
      className={`relative pb-2.5 text-[14px] inline-flex items-center gap-1.5 transition-colors duration-150 whitespace-nowrap ${
        active
          ? "text-notion-ink font-medium"
          : "text-notion-muted hover:text-notion-ink"
      }`}
    >
      <span>{label}</span>
      {suffix !== undefined && (
        <span className={`font-mono tabular-nums text-[12px] ${suffixColor}`}>
          {suffix}
        </span>
      )}
      {active && (
        <span className="absolute left-0 right-0 bottom-0 h-[2px] bg-notion-ink rounded-full" />
      )}
    </button>
  );
}
