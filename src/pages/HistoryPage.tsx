import {
  AlertCircle,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  FileDiff,
  Loader2,
  Play,
  RefreshCw,
  RotateCcw,
  Search,
  Trash2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import type {
  AsrProviderKind,
  FailedRecording,
  HistoryEntry,
  HistoryPage as HistoryPageData,
  RetryFailedResult,
} from "../types/tosay";
import { api } from "../lib/api";
import {
  formatAudioSeconds,
  formatTimestamp,
  getAppFriendlyName,
  getAsrProviderShort,
} from "../lib/format";
import { DiffView } from "../components/DiffView";
import { SegmentedControl } from "../components/NotionControls";

interface HistoryPageProps {
  refreshToken: number;
  initialInbox?: boolean;
  onInboxCount?: (count: number) => void;
  failedRecordings: FailedRecording[];
  retryingFailedId: string | null;
  onRetryFailed: (
    id: string,
    provider?: AsrProviderKind | null
  ) => Promise<RetryFailedResult | null>;
  onDeleteFailed: (id: string) => Promise<void>;
  onClearFailed: () => Promise<void>;
  onNotify: (kind: "success" | "error" | "info", text: string) => void;
}

type PolishFilter = "all" | "polished" | "raw";

const PAGE_SIZE = 50;

export function HistoryPage({
  refreshToken,
  initialInbox,
  onInboxCount,
  failedRecordings,
  retryingFailedId,
  onRetryFailed,
  onDeleteFailed,
  onClearFailed,
  onNotify,
}: HistoryPageProps) {
  const [search, setSearch] = useState("");
  const [debouncedSearch, setDebouncedSearch] = useState("");
  const [polishFilter, setPolishFilter] = useState<PolishFilter>("all");
  const [targetApp, setTargetApp] = useState<string>("");
  const [asrProvider, setAsrProvider] = useState<AsrProviderKind | "">("");

  const [data, setData] = useState<HistoryPageData>({
    items: [],
    total: 0,
    apps: [],
  });
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);

  const [expandedIds, setExpandedIds] = useState<Set<string>>(new Set());
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [confirmClearFailed, setConfirmClearFailed] = useState(false);
  const [retryProviderById, setRetryProviderById] = useState<
    Record<string, AsrProviderKind | "">
  >({});
  const [audioPreviewById, setAudioPreviewById] = useState<
    Record<string, string>
  >({});
  const [loadingAudioId, setLoadingAudioId] = useState<string | null>(null);

  const [view, setView] = useState<"inbox" | "all" | null>(
    initialInbox ? "inbox" : null
  );
  const [inboxItems, setInbox] = useState<HistoryEntry[] | null>(null);
  const inbox = inboxItems ?? [];
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [resolving, setResolving] = useState(false);
  const [inboxRefresh, setInboxRefresh] = useState(0);
  const showInbox = view === "inbox";
  const chosen = inbox.filter((entry) => selected.has(entry.id));

  useEffect(() => {
    let active = true;
    api.getInbox().then(
      (items) => {
        if (!active) return;
        setInbox(items);
        setView((prev) => prev ?? (items.length ? "inbox" : "all"));
        onInboxCount?.(items.length);
      },
      (err) => {
        if (!active) return;
        setView("all");
        onNotify("error", `加载未上屏记录失败：${String(err)}`);
      }
    );
    return () => {
      active = false;
    };
  }, [refreshToken, inboxRefresh, onInboxCount, onNotify]);

  const copyEntries = async (entries: HistoryEntry[]) => {
    try {
      const text = entries.map((entry) => entry.final_text).reverse().join("\n");
      await api.copyText(text);
      onNotify("success", `已按口述顺序复制 ${entries.length} 条`);
    } catch (err) {
      onNotify("error", `复制失败：${String(err)}`);
    }
  };

  const markHandled = async (ids: string[]) => {
    setResolving(true);
    try {
      await api.resolveInbox(ids);
      const handled = new Set(ids);
      setInbox((prev) => prev && prev.filter((entry) => !handled.has(entry.id)));
      setSelected((prev) => new Set([...prev].filter((id) => !handled.has(id))));
      setInboxRefresh((n) => n + 1);
      onNotify("success", "已标记处理，历史记录已保留");
    } catch (err) {
      onNotify("error", `标记失败：${String(err)}`);
    } finally {
      setResolving(false);
    }
  };

  // Debounce keyword search
  useEffect(() => {
    const timer = setTimeout(() => setDebouncedSearch(search), 220);
    return () => clearTimeout(timer);
  }, [search]);

  const fetchHistory = useCallback(
    async (offset = 0, append = false) => {
      if (append) setLoadingMore(true);
      else setLoading(true);

      try {
        const res = await api.getHistory({
          search: debouncedSearch || null,
          target_app: targetApp || null,
          polished:
            polishFilter === "all" ? null : polishFilter === "polished",
          asr_provider: asrProvider || null,
          limit: PAGE_SIZE,
          offset,
        });

        setData((prev) =>
          append
            ? {
                items: [...prev.items, ...res.items],
                total: res.total,
                apps: res.apps,
              }
            : res
        );
      } catch (err) {
        onNotify("error", `加载历史记录失败：${String(err)}`);
      } finally {
        setLoading(false);
        setLoadingMore(false);
      }
    },
    [debouncedSearch, targetApp, polishFilter, asrProvider, onNotify]
  );

  useEffect(() => {
    void fetchHistory(0, false);
  }, [fetchHistory, refreshToken]);

  const toggleExpand = (id: string) => {
    setExpandedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const handleCopy = async (
    entryId: string,
    kind: "final" | "raw",
    text: string
  ) => {
    try {
      await api.copyText(text);
      const key = `${entryId}:${kind}`;
      setCopiedKey(key);
      onNotify(
        "success",
        kind === "final" ? "已复制最终结果到剪贴板" : "已复制 ASR 原文到剪贴板"
      );
      setTimeout(() => {
        setCopiedKey((curr) => (curr === key ? null : curr));
      }, 1500);
    } catch (err) {
      onNotify("error", `复制失败：${String(err)}`);
    }
  };

  const handleDelete = async (id: string) => {
    if (confirmDeleteId !== id) {
      setConfirmDeleteId(id);
      return;
    }
    try {
      const ok = await api.deleteHistoryEntry(id);
      if (ok) {
        setData((prev) => ({
          ...prev,
          items: prev.items.filter((e) => e.id !== id),
          total: Math.max(0, prev.total - 1),
        }));
        setConfirmDeleteId(null);
        setInboxRefresh((n) => n + 1);
        onNotify("info", "已删除该条历史记录");
      }
    } catch (err) {
      onNotify("error", `删除失败：${String(err)}`);
    }
  };

  const handleLoadAudioPreview = async (id: string) => {
    if (audioPreviewById[id]) {
      setAudioPreviewById((prev) => {
        const next = { ...prev };
        delete next[id];
        return next;
      });
      return;
    }
    setLoadingAudioId(id);
    try {
      const dataUrl = await api.getFailedRecordingAudio(id);
      if (!dataUrl) {
        onNotify("info", "预览模式暂不支持音频回放");
        return;
      }
      setAudioPreviewById((prev) => ({ ...prev, [id]: dataUrl }));
    } catch (err) {
      onNotify("error", `加载录音试听失败：${String(err)}`);
    } finally {
      setLoadingAudioId(null);
    }
  };

  const hasFilters =
    Boolean(search.trim()) ||
    polishFilter !== "all" ||
    Boolean(targetApp) ||
    Boolean(asrProvider);

  return (
    <div className={showInbox ? "space-y-3" : "space-y-6"}>
      {/* Header */}
      <header className="flex flex-wrap items-center gap-3 pb-4 border-b border-notion-border">
        <h1 className="mr-auto text-[24px] font-semibold tracking-[-0.02em] text-notion-ink leading-tight">
          {showInbox ? "收件箱" : "全部历史"}
        </h1>
        <SegmentedControl<"inbox" | "all">
          ariaLabel="历史视图"
          value={view ?? "all"}
          onChange={(next) => {
            setView(next);
            setExpandedIds(new Set());
          }}
          options={[
            { value: "inbox", label: `未上屏 · ${inbox.length}` },
            {
              value: "all",
              label: failedRecordings.length
                ? `全部历史 · ${failedRecordings.length} 条待补救`
                : "全部历史",
            },
          ]}
        />
        <button
          type="button"
          onClick={() => {
            void fetchHistory(0, false);
            setInboxRefresh((n) => n + 1);
          }}
          className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-muted hover:text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
        >
          <RefreshCw className={`w-3.5 h-3.5 ${loading ? "animate-spin" : ""}`} />
          <span>刷新</span>
        </button>
      </header>

      {/* Pending Failed Recordings Recovery Panel (only rendered when failures exist) */}
      {view === "all" && failedRecordings.length > 0 && (
        <section
          aria-label="待补救的失败录音"
          className="rounded-lg border border-[#F3C8C8] bg-[#FFF8F8] overflow-hidden"
        >
          <div className="px-4 py-3 border-b border-[#F3D7D7] flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-start gap-2 min-w-0">
              <AlertCircle className="w-4 h-4 text-[#C63636] shrink-0 mt-0.5" />
              <div className="min-w-0">
                <div className="text-[13px] font-semibold text-notion-ink">
                  {failedRecordings.length === 1
                    ? "上一条录音识别失败，已为你暂存"
                    : `有 ${failedRecordings.length} 条识别失败的录音待补救`}
                </div>
                <div className="text-[12px] text-notion-muted">
                  网络恢复或切换可用引擎后可随时重新识别，补救成功后会自动复制结果、写入历史并删除临时音频（最多保留 5 条 / 48 小时）
                </div>
              </div>
            </div>

            {failedRecordings.length > 1 &&
              (confirmClearFailed ? (
                <div className="inline-flex items-center gap-1.5 shrink-0">
                  <button
                    type="button"
                    onClick={() => {
                      setConfirmClearFailed(false);
                      void onClearFailed();
                    }}
                    className="rounded px-2.5 py-1 text-[12px] bg-[#FCEAEA] text-notion-red hover:bg-[#F9D6D6] font-medium transition-colors duration-150"
                  >
                    确认清空全部
                  </button>
                  <button
                    type="button"
                    onClick={() => setConfirmClearFailed(false)}
                    className="rounded px-2 py-1 text-[12px] text-notion-muted hover:text-notion-ink"
                  >
                    取消
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  onClick={() => setConfirmClearFailed(true)}
                  className="rounded px-2.5 py-1 text-[12px] text-notion-muted hover:text-notion-red hover:bg-[#FCEAEA]/70 transition-colors duration-150 shrink-0"
                >
                  清空全部
                </button>
              ))}
          </div>

          <div className="divide-y divide-[#F3D7D7] bg-white">
            {failedRecordings.map((item) => {
              const isRetrying = retryingFailedId === item.id;
              const selectedProvider = retryProviderById[item.id] ?? "";
              const previewSrc = audioPreviewById[item.id];
              const isLoadingAudio = loadingAudioId === item.id;
              return (
                <div key={item.id} className="px-4 py-3.5 space-y-2.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-[12px] text-notion-muted tabular-nums">
                      <span className="font-mono text-notion-ink font-medium">
                        {formatTimestamp(item.timestamp)}
                      </span>
                      {item.target_app && (
                        <>
                          <span className="text-notion-border">/</span>
                          <span
                            className="font-mono text-notion-ink"
                            title={item.target_app}
                          >
                            {getAppFriendlyName(item.target_app)}
                          </span>
                        </>
                      )}
                      <span className="text-notion-border">/</span>
                      <span className="font-mono text-notion-ink">
                        {formatAudioSeconds(item.audio_duration_ms)}
                      </span>
                      {item.force_raw && (
                        <span className="rounded bg-notion-hover px-1.5 py-0.5 text-[11px] text-notion-muted">
                          原文直出
                        </span>
                      )}
                      {item.retry_count > 0 && (
                        <span className="rounded bg-[#FDF3E7] px-1.5 py-0.5 text-[11px] text-notion-amber">
                          已重试 {item.retry_count} 次
                        </span>
                      )}
                    </div>

                    <div className="flex flex-wrap items-center gap-1.5">
                      <button
                        type="button"
                        disabled={isLoadingAudio}
                        onClick={() => void handleLoadAudioPreview(item.id)}
                        className="inline-flex items-center gap-1 rounded-md border border-notion-border bg-white px-2.5 py-1 text-[12px] text-notion-muted hover:text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
                      >
                        {isLoadingAudio ? (
                          <Loader2 className="w-3.5 h-3.5 animate-spin" />
                        ) : (
                          <Play className="w-3.5 h-3.5" />
                        )}
                        <span>{previewSrc ? "收起试听" : "试听"}</span>
                      </button>

                      <select
                        aria-label="选择重试引擎"
                        value={selectedProvider}
                        disabled={isRetrying}
                        onChange={(e) =>
                          setRetryProviderById((prev) => ({
                            ...prev,
                            [item.id]: (e.target.value as AsrProviderKind) || "",
                          }))
                        }
                        className="rounded-md border border-notion-border bg-white px-2 py-1 text-[12px] text-notion-ink focus:border-notion-blue focus:outline-none"
                      >
                        <option value="">自动（当前配置+回退）</option>
                        <option value="aliyun_batch">阿里云百炼 · 批式</option>
                        <option value="deepseek_asr">DeepSeek ASR</option>
                        <option value="openai_compat">OpenAI 兼容</option>
                        <option value="tinyasr">TinyASR 本地中文</option>
                      </select>

                      <button
                        type="button"
                        disabled={retryingFailedId !== null}
                        onClick={() =>
                          void onRetryFailed(
                            item.id,
                            selectedProvider || null
                          )
                        }
                        className="inline-flex items-center gap-1.5 rounded-md bg-notion-ink px-3 py-1 text-[12px] font-medium text-white hover:bg-[#23221E] disabled:opacity-50 transition-colors duration-150"
                      >
                        {isRetrying ? (
                          <Loader2 className="w-3.5 h-3.5 animate-spin" />
                        ) : (
                          <RotateCcw className="w-3.5 h-3.5" />
                        )}
                        <span>{isRetrying ? "正在识别…" : "重新识别"}</span>
                      </button>

                      <button
                        type="button"
                        disabled={isRetrying}
                        onClick={() => void onDeleteFailed(item.id)}
                        title="丢弃此失败录音"
                        aria-label="丢弃此失败录音"
                        className="p-1.5 rounded text-notion-subtle hover:text-notion-red hover:bg-[#FCEAEA]/70 disabled:opacity-40 transition-colors duration-150"
                      >
                        <Trash2 className="w-3.5 h-3.5" />
                      </button>
                    </div>
                  </div>

                  <div className="text-[12px] text-[#A23030] bg-[#FFF5F5] border border-[#F6DFDF] rounded px-2.5 py-1.5 break-words">
                    {item.attempted_providers.length > 0 && (
                      <span className="font-mono mr-1.5 text-[#7D2626]">
                        [
                        {item.attempted_providers
                          .map((p) => getAsrProviderShort(p))
                          .join(" → ")}
                        ]
                      </span>
                    )}
                    <span>{item.error_message}</span>
                  </div>

                  {previewSrc && (
                    <div className="pt-0.5">
                      <audio
                        controls
                        src={previewSrc}
                        className="w-full h-8"
                      />
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </section>
      )}

      {showInbox && inbox.length > 0 && (
        <div className="flex flex-wrap items-center gap-2 text-[13px]">
          <label className="inline-flex items-center gap-2 mr-auto pl-5 text-notion-muted cursor-pointer">
            <input
              type="checkbox"
              checked={chosen.length === inbox.length}
              onChange={(e) => setSelected(new Set(e.target.checked ? inbox.map((item) => item.id) : []))}
              className="accent-notion-blue"
            />
            {chosen.length ? `已选 ${chosen.length} 条` : "全选"}
          </label>
          {chosen.length > 0 && (
            <>
              <button
                type="button"
                disabled={resolving}
                onClick={() => void markHandled(chosen.map((item) => item.id))}
                className="rounded-md px-3 py-1.5 text-notion-muted hover:text-notion-ink hover:bg-notion-hover disabled:opacity-50"
              >
                标记已处理
              </button>
              <button
                type="button"
                onClick={() => void copyEntries(chosen)}
                className="rounded-md px-3 py-1.5 bg-notion-blue text-white hover:opacity-90"
              >
                复制所选
              </button>
            </>
          )}
          <button
            type="button"
            onClick={() => void copyEntries(inbox)}
            className="inline-flex items-center gap-1.5 rounded-md border border-notion-border px-3 py-1.5 text-notion-ink hover:bg-notion-sidebar"
          >
            <Copy className="w-3.5 h-3.5" />
            复制全部
          </button>
        </div>
      )}

      {/* Search & Filter Toolbar */}
      <div className={showInbox ? "hidden" : "flex flex-wrap items-center gap-2.5"}>
        <div className="relative flex-1 min-w-[220px]">
          <Search className="w-4 h-4 text-notion-subtle absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
          <input
            type="text"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="搜索历史文本或应用名…"
            className="w-full rounded-md border border-notion-border bg-white pl-9 pr-8 py-1.5 text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15 transition-colors duration-150"
          />
          {search && (
            <button
              type="button"
              onClick={() => setSearch("")}
              aria-label="清空搜索"
              className="absolute right-2 top-1/2 -translate-y-1/2 p-0.5 rounded text-notion-subtle hover:text-notion-ink hover:bg-notion-hover transition-colors duration-150"
            >
              <X className="w-3.5 h-3.5" />
            </button>
          )}
        </div>

        <SegmentedControl
          size="sm"
          ariaLabel="润色状态筛选"
          value={polishFilter}
          onChange={setPolishFilter}
          options={[
            { value: "all", label: "全部" },
            { value: "polished", label: "已润色" },
            { value: "raw", label: "原文直出" },
          ]}
        />

        <select
          aria-label="按目标应用筛选"
          value={targetApp}
          onChange={(e) => setTargetApp(e.target.value)}
          className="max-w-[155px] rounded-md border border-notion-border bg-white px-2.5 py-1.5 text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none transition-colors duration-150"
        >
          <option value="">全部应用</option>
          {data.apps.map((app) => (
            <option key={app} value={app}>
              {getAppFriendlyName(app)} ({app})
            </option>
          ))}
        </select>

        <select
          aria-label="按 ASR 引擎筛选"
          value={asrProvider}
          onChange={(e) =>
            setAsrProvider((e.target.value as AsrProviderKind) || "")
          }
          className="rounded-md border border-notion-border bg-white px-2.5 py-1.5 text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none transition-colors duration-150"
        >
          <option value="">全部 ASR 引擎</option>
          <option value="aliyun_realtime">阿里云百炼 · 实时</option>
          <option value="aliyun_batch">阿里云百炼 · 批式</option>
          <option value="deepseek_asr">DeepSeek ASR</option>
          <option value="openai_compat">OpenAI 兼容</option>
          <option value="tinyasr">TinyASR 本地中文</option>
        </select>

        {hasFilters && (
          <button
            type="button"
            onClick={() => {
              setSearch("");
              setPolishFilter("all");
              setTargetApp("");
              setAsrProvider("");
            }}
            className="text-[13px] text-notion-muted hover:text-notion-ink px-2 py-1 rounded hover:bg-notion-hover transition-colors duration-150"
          >
            重置筛选
          </button>
        )}
      </div>

      {/* History List */}
      <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border">
        {view === null || (showInbox ? !inboxItems : loading && data.items.length === 0) ? (
          <div className="py-16 text-center text-[13px] text-notion-muted">
            正在加载历史记录…
          </div>
        ) : showInbox && inbox.length === 0 ? (
          <div className="py-16 text-center text-[14px] text-notion-muted">
            暂无未上屏记录
          </div>
        ) : !showInbox && data.items.length === 0 ? (
          <div className="py-16 text-center space-y-1.5">
            <div className="text-[14px] font-medium text-notion-ink">
              {hasFilters ? "没有符合筛选条件的记录" : "还没有语音输入记录"}
            </div>
            <div className="text-[13px] text-notion-muted">
              {hasFilters
                ? "尝试放宽搜索关键词或清除筛选条件"
                : "按下全局热键说完一句话后，文本和耗时会自动记录在这里"}
            </div>
          </div>
        ) : (
          (showInbox ? inbox : data.items).map((entry) => (
            <HistoryRow
              key={entry.id}
              entry={entry}
              expanded={expandedIds.has(entry.id)}
              copiedKey={copiedKey}
              confirmingDelete={confirmDeleteId === entry.id}
              onToggleExpand={() => toggleExpand(entry.id)}
              onCopy={handleCopy}
              onDelete={() => void handleDelete(entry.id)}
              onCancelDelete={() => setConfirmDeleteId(null)}
              inboxAction={showInbox ? {
                checked: selected.has(entry.id),
                resolving,
                onToggle: () => setSelected((prev) => {
                  const next = new Set(prev);
                  if (next.has(entry.id)) next.delete(entry.id);
                  else next.add(entry.id);
                  return next;
                }),
                onResolve: () => void markHandled([entry.id]),
              } : undefined}
            />
          ))
        )}
      </div>

      {/* Load More */}
      {!showInbox && data.items.length < data.total && (
        <div className="flex justify-center pt-1">
          <button
            type="button"
            disabled={loadingMore}
            onClick={() => void fetchHistory(data.items.length, true)}
            className="rounded-md border border-notion-border bg-white px-4 py-1.5 text-[13px] text-notion-ink hover:bg-notion-sidebar disabled:opacity-50 transition-colors duration-150"
          >
            {loadingMore
              ? "正在加载…"
              : `加载更多（剩余 ${data.total - data.items.length} 条）`}
          </button>
        </div>
      )}
    </div>
  );
}

function HistoryRow({
  entry,
  expanded,
  copiedKey,
  confirmingDelete,
  onToggleExpand,
  onCopy,
  onDelete,
  onCancelDelete,
  inboxAction,
}: {
  entry: HistoryEntry;
  expanded: boolean;
  copiedKey: string | null;
  confirmingDelete: boolean;
  onToggleExpand: () => void;
  onCopy: (id: string, kind: "final" | "raw", text: string) => void;
  onDelete: () => void;
  onCancelDelete: () => void;
  inboxAction?: {
    checked: boolean;
    resolving: boolean;
    onToggle: () => void;
    onResolve: () => void;
  };
}) {
  const hasDiff = entry.raw_text !== entry.final_text;
  const copiedFinal = copiedKey === `${entry.id}:final`;
  const copiedRaw = copiedKey === `${entry.id}:raw`;

  return (
    <article className={`px-5 hover:bg-notion-sidebar/30 transition-colors duration-150 ${
      inboxAction ? "py-3 space-y-1.5" : "py-4 space-y-2.5"
    }`}>
      {/* Top Meta Strip */}
      <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-notion-muted tabular-nums">
          {inboxAction && (
            <input
              type="checkbox"
              checked={inboxAction.checked}
              aria-label={`选择 ${formatTimestamp(entry.timestamp)} 的记录`}
              onChange={inboxAction.onToggle}
              className="accent-notion-blue cursor-pointer"
            />
          )}
          <span className="font-mono text-notion-ink font-medium">
            {formatTimestamp(entry.timestamp)}
          </span>
          <span className="text-notion-border">/</span>
          <span
            className="font-mono text-notion-ink"
            title={entry.target_app}
          >
            {getAppFriendlyName(entry.target_app)}
          </span>
          {(entry.composed || entry.delivery === "draft") && (
            <span className="rounded bg-[#F2F8FE] px-1.5 py-0.5 text-[11px] text-[#1D68B8] font-medium">
              {entry.composed ? "合稿" : "合稿素材"}
            </span>
          )}
          {inboxAction ? (
            <span className={entry.delivery === "failed" ? "text-notion-amber" : "text-notion-muted"}>
              {entry.delivery === "failed" ? "粘贴失败" : "仅复制"}
            </span>
          ) : (
            <>
              {!entry.composed && (
                <>
                  <span className="text-notion-border">/</span>
                  <span className="font-mono">{formatAudioSeconds(entry.audio_duration_ms)}</span>
                  <span className="font-mono">
                    {getAsrProviderShort(entry.asr_provider)} {entry.asr_latency_ms}ms
                  </span>
                  {entry.asr_usage && (
                    <span className="font-mono" title={entry.asr_model}>
                      {"billed_seconds" in entry.asr_usage
                        ? `计费 ${entry.asr_usage.billed_seconds} 秒`
                        : `入 ${entry.asr_usage.input_tokens} / 出 ${entry.asr_usage.output_tokens} Token`}
                    </span>
                  )}
                </>
              )}
              {entry.polished && entry.llm_latency_ms != null && (
                <span className="font-mono text-notion-green">
                  去 Slop {entry.llm_latency_ms}ms
                </span>
              )}
              {!entry.composed && entry.delivery !== "draft" && !entry.polished && !entry.fallback_reason && (
                <span className="rounded bg-notion-hover px-1.5 py-0.5 text-[11px] text-notion-muted">
                  原文直出
                </span>
              )}
              {entry.fallback_reason && (
                <span className="rounded bg-[#FDF3E7] px-1.5 py-0.5 text-[11px] text-notion-amber font-medium">
                  已回退原文
                </span>
              )}
              {entry.asr_fallback_note && (
                <span
                  title={entry.asr_fallback_note}
                  className="rounded bg-[#F2F8FE] px-1.5 py-0.5 text-[11px] text-[#1D68B8] font-medium"
                >
                  {entry.asr_fallback_note.startsWith("补救")
                    ? "已补救"
                    : "自动回退"}
                </span>
              )}
            </>
          )}
        </div>

        {/* Quick Actions */}
        <div className="flex flex-wrap items-center gap-1">
          <button
            type="button"
            onClick={() => onCopy(entry.id, "final", entry.final_text)}
            className={`inline-flex items-center gap-1 rounded px-2 py-1 text-[12px] font-medium transition-colors duration-150 ${
              inboxAction
                ? "text-white bg-notion-blue hover:opacity-90"
                : "text-notion-ink bg-notion-sidebar hover:bg-notion-hover border border-notion-border"
            }`}
          >
            {copiedFinal ? (
              <Check className="w-3.5 h-3.5" />
            ) : (
              <Copy className="w-3.5 h-3.5" />
            )}
            <span>{copiedFinal ? "已复制" : inboxAction ? "复制" : "复制结果"}</span>
          </button>

          {hasDiff && (!inboxAction || expanded) && (
            <button
              type="button"
              onClick={() => onCopy(entry.id, "raw", entry.raw_text)}
              className="inline-flex items-center gap-1 rounded px-2 py-1 text-[12px] text-notion-muted hover:text-notion-ink hover:bg-notion-hover transition-colors duration-150"
            >
              {copiedRaw ? (
                <Check className="w-3.5 h-3.5 text-notion-green" />
              ) : (
                <Copy className="w-3.5 h-3.5" />
              )}
              <span>复制原文</span>
            </button>
          )}

          {(hasDiff || !inboxAction) && (
            <button
              type="button"
              onClick={onToggleExpand}
              aria-expanded={expanded}
              className={`inline-flex items-center gap-1 rounded px-2 py-1 text-[12px] transition-colors duration-150 ${
                expanded
                  ? "bg-notion-hover text-notion-ink font-medium"
                  : "text-notion-muted hover:text-notion-ink hover:bg-notion-hover"
              }`}
            >
              <FileDiff className="w-3.5 h-3.5" />
              <span>{hasDiff ? "对比" : "详情"}</span>
              {expanded ? (
                <ChevronDown className="w-3 h-3" />
              ) : (
                <ChevronRight className="w-3 h-3" />
              )}
            </button>
          )}

          {inboxAction ? (
            <button
              type="button"
              disabled={inboxAction.resolving}
              onClick={inboxAction.onResolve}
              title="移出未上屏，保留历史记录"
              className="inline-flex items-center gap-1 rounded border border-notion-border px-2 py-1 text-[12px] text-notion-ink hover:bg-notion-hover disabled:opacity-50"
            >
              <Check className="w-3.5 h-3.5" />
              标记已处理
            </button>
          ) : confirmingDelete ? (
            <span className="inline-flex items-center gap-1 ml-1">
              <button
                type="button"
                onClick={onDelete}
                className="rounded px-2 py-1 text-[12px] bg-[#FCEAEA] text-notion-red hover:bg-[#F9D6D6] font-medium transition-colors duration-150"
              >
                确认删除
              </button>
              <button
                type="button"
                onClick={onCancelDelete}
                className="rounded px-1.5 py-1 text-[12px] text-notion-muted hover:text-notion-ink"
              >
                取消
              </button>
            </span>
          ) : (
            <button
              type="button"
              onClick={onDelete}
              title="删除此记录"
              aria-label="删除此记录"
              className="p-1.5 rounded text-notion-subtle hover:text-notion-red hover:bg-[#FCEAEA]/70 transition-colors duration-150"
            >
              <Trash2 className="w-3.5 h-3.5" />
            </button>
          )}
        </div>
      </div>

      {/* Main Text Preview */}
      <p className="whitespace-pre-wrap text-[14px] leading-relaxed text-notion-ink break-words">
        {entry.final_text}
      </p>

      {/* Expandable Inline Diff & Metadata */}
      {expanded && (
        <div className="pt-1">
          <DiffView
            rawText={entry.raw_text}
            finalText={entry.final_text}
            polished={entry.polished}
            fallbackReason={entry.fallback_reason}
            asrFallbackNote={entry.asr_fallback_note}
            llmModel={entry.llm_model}
            llmLatencyMs={entry.llm_latency_ms}
            llmUsage={entry.llm_usage}
            compact
          />
        </div>
      )}
    </article>
  );
}
