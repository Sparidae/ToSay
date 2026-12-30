import {
  ArrowUpCircle,
  BarChart3,
  Clock,
  Cpu,
  Files,
  SlidersHorizontal,
  Sparkles,
} from "lucide-react";
import { useState, type ComponentType } from "react";
import {
  APP_VERSION,
  type DaemonStatus,
  type PendingUpdateInfo,
} from "../types/tosay";
import {
  formatInt,
  getAsrProviderShort,
  getPhaseLabel,
} from "../lib/format";

export type PageId = "overview" | "history" | "compose" | "prompt" | "engines" | "settings";

interface NavItem {
  id: PageId;
  label: string;
  icon: ComponentType<{ className?: string }>;
}

const NAV_ITEMS: NavItem[] = [
  { id: "overview", label: "概览", icon: BarChart3 },
  { id: "compose", label: "多段合稿", icon: Files },
  { id: "history", label: "收件箱与历史", icon: Clock },
  { id: "prompt", label: "润色规则", icon: Sparkles },
  { id: "engines", label: "模型配置", icon: Cpu },
  { id: "settings", label: "设置", icon: SlidersHorizontal },
];

interface SidebarProps {
  activePage: PageId;
  onSelectPage: (page: PageId) => void;
  status: DaemonStatus | null;
  primaryHotkey: string;
  isPreviewMock: boolean;
  failedCount: number;
  inboxCount: number;
  collecting: boolean;
  segmentCount: number;
  pendingUpdate: PendingUpdateInfo | null;
  applyingUpdate: boolean;
  onApplyUpdate: () => Promise<void>;
}

export function Sidebar({
  activePage,
  onSelectPage,
  status,
  primaryHotkey,
  isPreviewMock,
  failedCount,
  inboxCount,
  collecting,
  segmentCount,
  pendingUpdate,
  applyingUpdate,
  onApplyUpdate,
}: SidebarProps) {
  const [confirmingUpdate, setConfirmingUpdate] = useState(false);
  const ready = status?.running && status.asr_ready;

  return (
    <aside className="w-[220px] shrink-0 bg-notion-sidebar border-r border-notion-border flex flex-col select-none">
      {/* Brand Header */}
      <div className="px-4 pt-5 pb-4 flex items-center gap-2.5">
        <div className="w-7 h-7 rounded-[7px] bg-white border border-notion-border flex items-center justify-center shrink-0">
          <svg
            viewBox="0 0 24 24"
            className="w-4 h-4 text-notion-blue"
            fill="currentColor"
            aria-hidden="true"
          >
            <rect x="2.5" y="8.5" width="3" height="7" rx="1.5" />
            <rect x="8" y="3.5" width="3" height="17" rx="1.5" />
            <rect x="13.5" y="6" width="3" height="12" rx="1.5" />
            <rect x="19" y="9.5" width="3" height="5" rx="1.5" />
          </svg>
        </div>
        <div className="min-w-0">
          <div className="text-[16px] font-semibold tracking-[-0.02em] text-notion-ink leading-tight">
            ToSay
          </div>
          <div className="text-[12px] text-notion-muted font-mono tabular-nums leading-tight mt-0.5">
            v{status?.version ?? APP_VERSION}
            {isPreviewMock ? " · 预览" : ""}
          </div>
        </div>
      </div>

      {/* Primary Navigation */}
      <nav aria-label="主导航" className="flex-1 px-2.5 space-y-0.5">
        {NAV_ITEMS.map((item) => {
          const Icon = item.icon;
          const active = activePage === item.id;
          return (
            <button
              key={item.id}
              type="button"
              onClick={() => onSelectPage(item.id)}
              aria-current={active ? "page" : undefined}
              className={`w-full flex items-center gap-2.5 px-2.5 py-[7px] rounded-md text-[14px] transition-colors duration-150 ${
                active
                  ? "bg-notion-hover text-notion-ink font-medium"
                  : "text-notion-muted hover:bg-notion-hover/70 hover:text-notion-ink font-normal"
              }`}
            >
              <Icon
                className={`w-4 h-4 shrink-0 ${
                  active ? "text-notion-ink" : "text-notion-muted"
                }`}
              />
              <span className="truncate flex-1 text-left">{item.label}</span>
              {item.id === "compose" && (collecting || segmentCount > 0) && (
                <span
                  className={`shrink-0 text-[11px] tabular-nums ${collecting ? "text-notion-green" : "text-notion-muted"}`}
                >
                  {collecting && "收集中 · "}{segmentCount} 段
                </span>
              )}
              {item.id === "history" && inboxCount > 0 && (
                <span
                  title={`有 ${inboxCount} 条未上屏`}
                  aria-label={`${inboxCount} 条未上屏`}
                  className="shrink-0 rounded-full bg-[#E3F0FC] px-1.5 py-[1px] font-mono text-[11px] font-medium text-[#1D68B8] tabular-nums"
                >
                  {inboxCount}
                </span>
              )}
              {item.id === "history" && failedCount > 0 && (
                <span
                  title={`有 ${failedCount} 条失败录音待重新识别`}
                  aria-label={`${failedCount} 条识别失败`}
                  className="shrink-0 rounded-full bg-[#FCEAEA] border border-[#F3C8C8] px-1.5 py-[1px] font-mono text-[11px] font-medium text-[#B83232] tabular-nums"
                >
                  {failedCount}
                </span>
              )}
            </button>
          );
        })}
      </nav>

      {/* Bottom Compact Daemon Summary */}
      <div className="mx-3 mb-3 pt-3 border-t border-notion-border space-y-2 text-[12px] text-notion-muted">
        <div className="flex items-center justify-between gap-2">
          <span className="inline-flex items-center gap-1.5 min-w-0">
            <span
              className={`w-2 h-2 rounded-full shrink-0 ${
                ready ? "bg-notion-green" : "bg-notion-subtle"
              }`}
            />
            <span className="truncate text-notion-ink font-medium">
              {!status?.running
                ? "后台未连接"
                : ready ? `后台${getPhaseLabel(status.phase)}` : "待配置语音识别"}
            </span>
          </span>
          {status?.last_latency_ms != null && (
            <span className="font-mono tabular-nums text-notion-subtle shrink-0">
              {status.last_latency_ms}ms
            </span>
          )}
        </div>

        <div className="flex items-center justify-between tabular-nums">
          <span>今日输入</span>
          <span className="font-mono text-notion-ink">
            {formatInt(status?.today_chars ?? 0)} 字 ·{" "}
            {formatInt(status?.today_recordings ?? 0)} 次
          </span>
        </div>

        <div className="flex items-center justify-between gap-2">
          <span>当前引擎</span>
          <span className="truncate text-notion-ink">
            {status ? getAsrProviderShort(status.active_asr_provider) : "未加载"}
          </span>
        </div>

        <div className="flex items-center justify-between gap-2 pt-1">
          <span>录音热键</span>
          <kbd className="rounded bg-white border border-notion-border px-1.5 py-0.5 font-mono text-[11px] text-notion-ink">
            {primaryHotkey || "未设"}
          </kbd>
        </div>

        {pendingUpdate && (
          <div className="pt-2 border-t border-notion-border">
            {confirmingUpdate ? (
              <div className="rounded-md border border-[#CFE3F8] bg-[#F2F8FE] p-2 space-y-1.5">
                <div className="text-[12px] font-medium text-[#1D68B8] leading-snug">
                  更新到 v{pendingUpdate.version} 并重启？
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={applyingUpdate}
                    onClick={() => void onApplyUpdate()}
                    className="flex-1 rounded bg-notion-blue px-2 py-1 text-[11px] font-medium text-white hover:bg-[#1B6EC2] disabled:opacity-50 transition-colors duration-150"
                  >
                    {applyingUpdate ? "更新中…" : "确认更新"}
                  </button>
                  <button
                    type="button"
                    disabled={applyingUpdate}
                    onClick={() => setConfirmingUpdate(false)}
                    className="rounded border border-notion-border bg-white px-2 py-1 text-[11px] text-notion-muted hover:text-notion-ink disabled:opacity-50 transition-colors duration-150"
                  >
                    取消
                  </button>
                </div>
              </div>
            ) : (
              <button
                type="button"
                disabled={applyingUpdate}
                onClick={() => setConfirmingUpdate(true)}
                title={
                  pendingUpdate.notes
                    ? `v${pendingUpdate.version}: ${pendingUpdate.notes}`
                    : `点击重启并更新到 v${pendingUpdate.version}`
                }
                className="w-full flex items-center justify-center gap-1.5 rounded-md border border-[#CFE3F8] bg-[#F2F8FE] px-2.5 py-1.5 text-[12px] font-medium text-[#1D68B8] hover:bg-[#E6F1FC] disabled:opacity-50 transition-colors duration-150"
              >
                <ArrowUpCircle className="w-3.5 h-3.5 shrink-0" />
                <span className="truncate">
                  {applyingUpdate
                    ? "正在重启更新…"
                    : `有新版本 v${pendingUpdate.version} · 点击更新`}
                </span>
              </button>
            )}
          </div>
        )}
      </div>
    </aside>
  );
}
