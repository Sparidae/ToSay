import {
  AlertCircle,
  ArrowDown,
  ArrowUp,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Loader2,
  RefreshCw,
  Save,
  ShieldCheck,
  X,
  Zap,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import type {
  AppConfig,
  AsrPriceRule,
  AsrProviderKind,
  ConnectionTestResult,
  DaemonStatus,
  PricingLedgerSnapshot,
  UserStats,
} from "../types/tosay";
import { api } from "../lib/api";
import {
  DEEPSEEK_LLM_BASE_URL,
  DEEPSEEK_LLM_MODELS,
  formatDualCost,
} from "../lib/format";
import {
  NotionTabButton,
  SecretInput,
  SegmentedControl,
  ToggleSwitch,
} from "../components/NotionControls";

type EngineTab = "asr" | "llm" | "learning" | "pricing";

interface EnginesPageProps {
  config: AppConfig;
  showFirstTry: boolean;
  status: DaemonStatus | null;
  onSaveConfig: (next: AppConfig) => Promise<AppConfig>;
  onStatsRecalculated: (stats: UserStats) => void;
  onNotify: (kind: "success" | "error" | "info", text: string) => void;
}

interface AsrProviderCardDef {
  kind: AsrProviderKind;
  title: string;
  subtitle: string;
  modelHint: string;
}

const ASR_PROVIDERS: AsrProviderCardDef[] = [
  {
    kind: "aliyun_realtime",
    title: "阿里云百炼 · 实时流式",
    subtitle: "WebSocket 边录边传，松手约 400ms 出字（推荐）",
    modelHint: "Qwen-Audio 4 / 3.1 · Qwen3 · Fun-ASR",
  },
  {
    kind: "aliyun_batch",
    title: "阿里云百炼 · 批式识别",
    subtitle: "录音结束后整段 HTTP 提交，网络波动更稳",
    modelHint: "Qwen-Audio 4 · 3.1 Flash · Qwen3 Flash",
  },
  {
    kind: "deepseek_asr",
    title: "DeepSeek ASR",
    subtitle: "原生对接 /v1/tools/asr，单次上限 120s 且 ≤ 8 MiB",
    modelHint: "deepseek-asr",
  },
  {
    kind: "openai_compat",
    title: "OpenAI 兼容接口",
    subtitle: "标准 /audio/transcriptions（Groq / 硅基流动 / 自建）",
    modelHint: "whisper-1",
  },
  {
    kind: "tinyasr",
    title: "TinyASR · 本地中文（测试）",
    subtitle: "录音结束后在本机识别，无需密钥和识别费用",
    modelHint: "tinyasr-zh-Hans",
  },
];

const ALIYUN_REALTIME_MODELS = [
  "qwen-audio-4-asr-streaming",
  "qwen-audio-3.1-asr-flash-message",
  "qwen-audio-3.1-asr-flash-streaming",
  "qwen3-asr-flash-realtime",
  "fun-asr-realtime",
];
const ALIYUN_BATCH_MODELS = ["qwen-audio-4-asr", "qwen-audio-3.1-asr-flash", "qwen3-asr-flash"];

function formatAsrRate(rule: AsrPriceRule) {
  return "input_per_1m_cny" in rule
    ? `每百万 Token 输入 ¥${formatRate(rule.input_per_1m_cny)} / 输出 ¥${formatRate(rule.output_per_1m_cny)}`
    : `¥${formatRate(rule.cny_per_hour)}/小时 · ¥${formatSecondRate(rule.cny_per_second)}/秒`;
}

const FALLBACK_CANDIDATES: Array<{
  kind: AsrProviderKind;
  label: string;
  hint: string;
}> = [
  {
    kind: "aliyun_batch",
    label: "阿里云百炼 · 批式",
    hint: "无 120s 限制，适合长录音及通用兜底",
  },
  {
    kind: "deepseek_asr",
    label: "DeepSeek ASR",
    hint: "单次 ≤ 120s，可复用 DeepSeek 润色密钥",
  },
  {
    kind: "openai_compat",
    label: "OpenAI 兼容接口",
    hint: "Groq / 硅基流动 / 本地 Whisper 服务",
  },
];

function isDraftFallbackReady(
  cfg: AppConfig,
  kind: AsrProviderKind
): { ready: boolean; label: string } {
  if (kind === "aliyun_batch" || kind === "aliyun_realtime") {
    return cfg.asr.aliyun.api_key.trim()
      ? { ready: true, label: "已配密钥" }
      : { ready: false, label: "环境变量或未填" };
  }
  if (kind === "deepseek_asr") {
    if (cfg.asr.deepseek.api_key.trim()) {
      return { ready: true, label: "已配密钥" };
    }
    if (
      cfg.llm.provider_preset === "deepseek" &&
      cfg.llm.api_key.trim()
    ) {
      return { ready: true, label: "复用润色密钥" };
    }
    return { ready: false, label: "环境变量或未填" };
  }
  if (cfg.asr.openai_compat.api_key.trim()) {
    return { ready: true, label: "已配密钥" };
  }
  if (
    /:\/\/(localhost|127\.0\.0\.1|\[::1\])/i.test(
      cfg.asr.openai_compat.base_url.trim()
    )
  ) {
    return { ready: true, label: "本地端点" };
  }
  return { ready: false, label: "未配置密钥" };
}

export function EnginesPage({
  config,
  showFirstTry,
  status,
  onSaveConfig,
  onStatsRecalculated,
  onNotify,
}: EnginesPageProps) {
  const [activeTab, setActiveTab] = useState<EngineTab>("asr");
  const [draft, setDraft] = useState<AppConfig>(() => structuredClone(config));
  const [saving, setSaving] = useState(false);

  const [testingAsr, setTestingAsr] = useState(false);
  const [asrTestResult, setAsrTestResult] =
    useState<ConnectionTestResult | null>(null);

  const isTinyAsr = draft.asr.active_provider === "tinyasr";
  const isRealtime = draft.asr.active_provider === "aliyun_realtime";
  const modelField = isRealtime ? "realtime_model" : "batch_model";
  const setAliyunModel = (model: string) => {
    setAsrTestResult(null);
    setDraft((prev) => ({
      ...prev,
      asr: { ...prev.asr, aliyun: { ...prev.asr.aliyun, [modelField]: model } },
    }));
  };

  const [customWait, setCustomWait] = useState(false);
  const firstWait = draft.llm.first_text_timeout_ms ?? 3000;
  const useCustomWait = customWait || ![0, 1500, 3000].includes(firstWait);
  const setFirstWait = (ms: number) =>
    setDraft((prev) => ({
      ...prev,
      llm: { ...prev.llm, first_text_timeout_ms: ms },
    }));

  const [testingLlm, setTestingLlm] = useState(false);
  const [llmTestResult, setLlmTestResult] =
    useState<ConnectionTestResult | null>(null);

  const [ledger, setLedger] = useState<PricingLedgerSnapshot | null>(null);
  const [recalculating, setRecalculating] = useState(false);
  const [showTimeline, setShowTimeline] = useState(false);

  useEffect(() => {
    setDraft(structuredClone(config));
    setCustomWait(false);
  }, [config]);

  useEffect(() => {
    let cancelled = false;
    void api
      .getPricingLedger()
      .then((snap) => {
        if (!cancelled) setLedger(snap);
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, []);

  const isDirty = useMemo(
    () => JSON.stringify(draft) !== JSON.stringify(config),
    [draft, config]
  );

  const handleSave = useCallback(async () => {
    setSaving(true);
    try {
      const saved = await onSaveConfig(draft);
      setDraft(structuredClone(saved));
      onNotify("success", "模型配置已保存");
    } catch (err) {
      onNotify("error", `保存配置失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
  }, [draft, onSaveConfig, onNotify]);

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s" && isDirty) {
        e.preventDefault();
        void handleSave();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [isDirty, handleSave]);

  const ensureSavedBeforeTest = async () => {
    if (isDirty) {
      const saved = await onSaveConfig(draft);
      setDraft(structuredClone(saved));
    }
  };

  const handleTestAsr = async () => {
    setTestingAsr(true);
    setAsrTestResult(null);
    try {
      await ensureSavedBeforeTest();
      const res = await api.testAsrConnection(draft.asr.active_provider);
      setAsrTestResult(res);
    } catch (err) {
      setAsrTestResult({
        ok: false,
        latency_ms: 0,
        message: String(err),
      });
    } finally {
      setTestingAsr(false);
    }
  };

  const handleTestLlm = async () => {
    setTestingLlm(true);
    setLlmTestResult(null);
    try {
      await ensureSavedBeforeTest();
      const res = await api.testLlmConnection();
      setLlmTestResult(res);
    } catch (err) {
      setLlmTestResult({
        ok: false,
        latency_ms: 0,
        message: String(err),
      });
    } finally {
      setTestingLlm(false);
    }
  };

  const handleRecalculateCosts = async () => {
    setRecalculating(true);
    try {
      const updated = await api.recalculateCosts();
      onStatsRecalculated(updated);
      const refreshedLedger = await api.getPricingLedger().catch(() => null);
      if (refreshedLedger) setLedger(refreshedLedger);
      const dual = formatDualCost(
        updated.total_estimated_cost_cny,
        draft.general.usd_to_cny
      );
      onNotify(
        "success",
        `已按内置官方价目重新核算历史花费：${dual.cny} (${dual.usd})`
      );
    } catch (err) {
      onNotify("error", `重新核算历史花费失败：${String(err)}`);
    } finally {
      setRecalculating(false);
    }
  };

  const activeAsrRules = useMemo(
    () => (ledger?.asr_rules ?? []).filter((r) => !r.effective_until),
    [ledger]
  );

  const activeLlmRules = useMemo(
    () => (ledger?.llm_rules ?? []).filter((r) => !r.effective_until),
    [ledger]
  );

  const timelineEntries = useMemo(() => {
    if (!ledger) return [];
    const items: Array<{
      key: string;
      kind: "ASR" | "LLM";
      model: string;
      provider: string;
      fromDate: string;
      untilDate: string;
      summary: string;
      source: string;
    }> = [];

    for (const r of ledger.asr_rules) {
      items.push({
        key: `asr:${r.model}:${r.effective_from}`,
        kind: "ASR",
        model: r.model,
        provider: r.provider_label,
        fromDate: r.effective_from.slice(0, 10),
        untilDate: r.effective_until ? r.effective_until.slice(0, 10) : "至今",
        summary: formatAsrRate(r) + (r.promo_note ? ` · ${r.promo_note}` : ""),
        source: r.source_note,
      });
    }
    for (const r of ledger.llm_rules) {
      const ratio = r.off_peak_ratio;
      const offPeakText =
        ratio != null
          ? ` · 非高峰 ¥${formatRate(r.input_per_1m_cny * ratio)}/${formatRate(
              r.cached_per_1m_cny * ratio
            )}/${formatRate(r.output_per_1m_cny * ratio)}`
          : "";
      items.push({
        key: `llm:${r.model}:${r.effective_from}`,
        kind: "LLM",
        model: r.model,
        provider: r.provider_label,
        fromDate: r.effective_from.slice(0, 10),
        untilDate: r.effective_until ? r.effective_until.slice(0, 10) : "至今",
        summary: `标准 ¥${formatRate(r.input_per_1m_cny)}/${formatRate(
          r.cached_per_1m_cny
        )}/${formatRate(r.output_per_1m_cny)} /1M${offPeakText}`,
        source: r.source_note,
      });
    }

    return items.sort((a, b) => b.fromDate.localeCompare(a.fromDate));
  }, [ledger]);

  let description = "配置语音识别、文本润色、自动学习及官方价目核算";
  if (!status?.asr_ready) {
    description = "先选一个语音识别服务，按需填写密钥或本地地址，再点「保存配置」。润色可以稍后设置。";
  } else if (showFirstTry) {
    const { raw_asr, primary, trigger_mode } = config.hotkey;
    const raw = raw_asr?.trim();
    const key = raw && raw !== primary ? `${raw}（原文直出）` : primary.trim();
    if (!status.running) {
      description = "请先启动 ToSay 后台服务，再试用语音输入。";
    } else if (!key) {
      description = "请先在「设置 → 快捷键」设置录音热键。";
    } else if (trigger_mode === "hold") {
      description = `在记事本里按住 ${key} 说一句话，松开后看看光标处是否出字。`;
    } else if (trigger_mode === "toggle") {
      description = `在记事本里按一下 ${key} 开始说话，再按一次结束，看看光标处是否出字。`;
    } else {
      description = `在记事本里短按 ${key} 开始说话，说完再按一次。也可以长按说话，松开结束。`;
    }
  }

  return (
    <div className="space-y-6">
      {/* Header + Save Action + Clean Notion Tabs */}
      <header className="space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-4">
          <div className="flex-1 min-w-0 space-y-1">
            <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-notion-ink leading-tight">
              模型配置
            </h1>
            <p role="status" className="text-[14px] text-notion-muted">
              {description}
            </p>
          </div>

          <div className="flex items-center gap-2">
            {isDirty && (
              <button
                type="button"
                onClick={() => setDraft(structuredClone(config))}
                className="rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-muted hover:text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
              >
                放弃修改
              </button>
            )}
            <button
              type="button"
              disabled={saving || !isDirty}
              onClick={() => void handleSave()}
              className="inline-flex items-center gap-1.5 rounded-md bg-notion-ink px-3.5 py-1.5 text-[13px] font-medium text-white hover:bg-[#23221E] disabled:opacity-40 transition-colors duration-150"
            >
              <Save className="w-3.5 h-3.5" />
              <span>{saving ? "保存中…" : "保存配置"}</span>
            </button>
          </div>
        </div>

        <div
          role="tablist"
          aria-label="模型配置分区"
          className="flex items-center gap-6 border-b border-notion-border overflow-x-auto"
        >
          <NotionTabButton
            active={activeTab === "asr"}
            onClick={() => setActiveTab("asr")}
            label="语音识别"
          />
          <NotionTabButton
            active={activeTab === "llm"}
            onClick={() => setActiveTab("llm")}
            label="文本润色"
            suffix={draft.llm.enabled ? "已开" : "已关"}
          />
          <NotionTabButton
            active={activeTab === "learning"}
            onClick={() => setActiveTab("learning")}
            label="自动学习"
            suffix={draft.correction.auto_learn_enabled ? "已开" : "已关"}
          />
          <NotionTabButton
            active={activeTab === "pricing"}
            onClick={() => setActiveTab("pricing")}
            label="官方价目"
            suffix={ledger ? `v${ledger.ledger_version}` : undefined}
          />
        </div>
      </header>

      {/* Tab 1: ASR Provider */}
      {activeTab === "asr" && (
      <section className="space-y-4">
        <h2 className="text-[15px] font-semibold text-notion-ink">
          语音识别服务 (ASR)
        </h2>

        <div
          role="radiogroup"
          aria-label="选择语音识别服务"
          className="grid grid-cols-1 sm:grid-cols-2 gap-3"
        >
          {ASR_PROVIDERS.map((card) => {
            const selected = draft.asr.active_provider === card.kind;
            return (
              <button
                key={card.kind}
                type="button"
                role="radio"
                aria-checked={selected}
                onClick={() => {
                  setAsrTestResult(null);
                  setDraft((prev) => ({
                    ...prev,
                    asr: { ...prev.asr, active_provider: card.kind },
                  }));
                }}
                className={`${card.kind === "tinyasr" ? "sm:col-span-2" : ""} text-left rounded-lg border p-3.5 transition-colors duration-150 ${
                  selected
                    ? "border-notion-ink bg-notion-sidebar/70"
                    : "border-notion-border bg-white hover:bg-notion-sidebar/40"
                }`}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="text-[14px] font-medium text-notion-ink">
                    {card.title}
                  </span>
                  <span
                    className={`w-4 h-4 rounded-full border flex items-center justify-center shrink-0 ${
                      selected
                        ? "border-notion-ink bg-notion-ink"
                        : "border-[#CFCFC9] bg-white"
                    }`}
                  >
                    {selected && (
                      <span className="w-1.5 h-1.5 rounded-full bg-white" />
                    )}
                  </span>
                </div>
                <p className="text-[12px] text-notion-muted mt-1 leading-relaxed">
                  {card.subtitle}
                </p>
                <div className="mt-2 font-mono text-[11px] text-notion-subtle">
                  {card.modelHint}
                </div>
              </button>
            );
          })}
        </div>

        {/* Selected ASR Provider Configuration Fields */}
        <div className="rounded-lg border border-notion-border bg-white p-5 space-y-4">
          {(draft.asr.active_provider === "aliyun_realtime" ||
            draft.asr.active_provider === "aliyun_batch") && (
            <>
              <FieldRow
                label="阿里云百炼 API Key"
                hint="留空自动读取环境变量 DASHSCOPE_API_KEY"
              >
                <SecretInput
                  value={draft.asr.aliyun.api_key}
                  onChange={(val) =>
                    setDraft((prev) => ({
                      ...prev,
                      asr: {
                        ...prev.asr,
                        aliyun: { ...prev.asr.aliyun, api_key: val },
                      },
                    }))
                  }
                  placeholder="sk-..."
                />
              </FieldRow>

              <FieldRow
                label={isRealtime ? "实时流式模型" : "批式模型"}
                hint={isRealtime ? "短句口述选 Message，持续转写选 Streaming" : undefined}
              >
                <div className="space-y-2">
                  <input
                    type="text"
                    value={draft.asr.aliyun[modelField]}
                    onChange={(e) => setAliyunModel(e.target.value)}
                    className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                  />
                  <div className="flex flex-wrap gap-1.5">
                    {(isRealtime ? ALIYUN_REALTIME_MODELS : ALIYUN_BATCH_MODELS).map((m) => (
                      <button
                        key={m}
                        type="button"
                        onClick={() => setAliyunModel(m)}
                        className={`rounded px-2 py-0.5 font-mono text-[11px] border transition-colors duration-150 ${
                          draft.asr.aliyun[modelField] === m
                            ? "border-notion-ink bg-notion-sidebar text-notion-ink"
                            : "border-notion-border text-notion-muted hover:text-notion-ink"
                        }`}
                      >
                        {m}
                      </button>
                    ))}
                  </div>
                </div>
              </FieldRow>

              {isRealtime ? (
                <>
                  <FieldRow label="WebSocket 地址">
                    <input
                      type="text"
                      value={draft.asr.aliyun.ws_url}
                      onChange={(e) =>
                        setDraft((prev) => ({
                          ...prev,
                          asr: {
                            ...prev.asr,
                            aliyun: {
                              ...prev.asr.aliyun,
                              ws_url: e.target.value,
                            },
                          },
                        }))
                      }
                      className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                    />
                  </FieldRow>

                  <div className="flex items-center justify-between gap-4 pt-1">
                    <div>
                      <div className="text-[13px] font-medium text-notion-ink">
                        流式异常时自动回退批式 HTTP
                      </div>
                      <div className="text-[12px] text-notion-muted">
                        WebSocket 建连失败时使用内存 PCM 缓存走 {draft.asr.aliyun.batch_model} 补救
                      </div>
                    </div>
                    <ToggleSwitch
                      checked={draft.asr.aliyun.fallback_to_batch}
                      onChange={(next) =>
                        setDraft((prev) => ({
                          ...prev,
                          asr: {
                            ...prev.asr,
                            aliyun: {
                              ...prev.asr.aliyun,
                              fallback_to_batch: next,
                            },
                          },
                        }))
                      }
                      label="流式异常时自动回退批式 HTTP"
                    />
                  </div>
                </>
              ) : (
                <>
                  <FieldRow label="HTTP Base URL">
                    <input
                      type="text"
                      value={draft.asr.aliyun.http_url}
                      onChange={(e) =>
                        setDraft((prev) => ({
                          ...prev,
                          asr: {
                            ...prev.asr,
                            aliyun: {
                              ...prev.asr.aliyun,
                              http_url: e.target.value,
                            },
                          },
                        }))
                      }
                      className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                    />
                  </FieldRow>
                </>
              )}
            </>
          )}

          {draft.asr.active_provider === "deepseek_asr" && (
            <>
              <div className="rounded-md bg-notion-sidebar border border-notion-border px-3.5 py-2.5 text-[13px] text-notion-ink">
                DeepSeek ASR 接口（<code className="font-mono text-[12px]">POST /v1/tools/asr</code>）单次音频硬上限为 <strong>120 秒且不超过 8 MiB</strong>（16kHz 16-bit PCM WAV）。超限时 ToSay 会在本地预检并明确提示，避免白传流量。
              </div>

              <FieldRow
                label="DeepSeek API Key"
                hint="留空自动读取环境变量 DEEPSEEK_API_KEY"
              >
                <SecretInput
                  value={draft.asr.deepseek.api_key}
                  onChange={(val) =>
                    setDraft((prev) => ({
                      ...prev,
                      asr: {
                        ...prev.asr,
                        deepseek: { ...prev.asr.deepseek, api_key: val },
                      },
                    }))
                  }
                />
              </FieldRow>

              <FieldRow label="ASR 端点地址">
                <input
                  type="text"
                  value={draft.asr.deepseek.endpoint}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      asr: {
                        ...prev.asr,
                        deepseek: {
                          ...prev.asr.deepseek,
                          endpoint: e.target.value,
                        },
                      },
                    }))
                  }
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                />
              </FieldRow>

              <FieldRow label="模型名称">
                <input
                  type="text"
                  value={draft.asr.deepseek.model}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      asr: {
                        ...prev.asr,
                        deepseek: {
                          ...prev.asr.deepseek,
                          model: e.target.value,
                        },
                      },
                    }))
                  }
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                />
              </FieldRow>
            </>
          )}

          {draft.asr.active_provider === "openai_compat" && (
            <>
              <FieldRow
                label="API Key"
                hint="留空自动读取环境变量 OPENAI_API_KEY"
              >
                <SecretInput
                  value={draft.asr.openai_compat.api_key}
                  onChange={(val) =>
                    setDraft((prev) => ({
                      ...prev,
                      asr: {
                        ...prev.asr,
                        openai_compat: {
                          ...prev.asr.openai_compat,
                          api_key: val,
                        },
                      },
                    }))
                  }
                />
              </FieldRow>

              <FieldRow
                label="Base URL"
                hint="自动拼接 /audio/transcriptions"
              >
                <input
                  type="text"
                  value={draft.asr.openai_compat.base_url}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      asr: {
                        ...prev.asr,
                        openai_compat: {
                          ...prev.asr.openai_compat,
                          base_url: e.target.value,
                        },
                      },
                    }))
                  }
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                />
              </FieldRow>

              <FieldRow label="模型名称">
                <input
                  type="text"
                  value={draft.asr.openai_compat.model}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      asr: {
                        ...prev.asr,
                        openai_compat: {
                          ...prev.asr.openai_compat,
                          model: e.target.value,
                        },
                      },
                    }))
                  }
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                />
              </FieldRow>
            </>
          )}

          {/* Shared ASR language & timeout + test button */}
          {isTinyAsr ? (
            <p className="text-[13px] text-notion-muted leading-relaxed">
              录音只在本机识别，失败时不会自动转到云端。启用云端润色或自动学习时，文本仍会发送给相应服务。
            </p>
          ) : (
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 pt-3 border-t border-notion-border">
            <FieldRow label="识别主语言">
              <select
                value={draft.asr.language}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    asr: { ...prev.asr, language: e.target.value },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
              >
                <option value="zh">中文（含中英混输 zh）</option>
                <option value="en">英文 (en)</option>
                <option value="auto">自动检测 (auto)</option>
              </select>
            </FieldRow>

            <FieldRow label="ASR 超时时间 (ms)">
              <input
                type="number"
                min={3000}
                max={60000}
                step={500}
                value={draft.asr.timeout_ms}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    asr: {
                      ...prev.asr,
                      timeout_ms: Math.max(
                        1000,
                        Number(e.target.value) || 15000
                      ),
                    },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
              />
            </FieldRow>
          </div>
          )}

          <div className="flex flex-wrap items-center justify-between gap-3 pt-2">
            <TestResultBadge result={asrTestResult} />
            <button
              type="button"
              disabled={testingAsr}
              onClick={() => void handleTestAsr()}
              className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] font-medium text-notion-ink hover:bg-notion-sidebar disabled:opacity-50 transition-colors duration-150"
            >
              {testingAsr ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <Zap className="w-3.5 h-3.5 text-notion-muted" />
              )}
              <span>{testingAsr ? "正在测试…" : isTinyAsr ? "检查本地模型" : "测试 ASR 连接"}</span>
            </button>
          </div>
        </div>

        {/* Layer 1 + 2 + 3 Resilience & Cross-Provider Failover */}
        {!isTinyAsr && (
        <div className="rounded-lg border border-notion-border bg-white p-5 space-y-4">
          <div className="flex flex-wrap items-start justify-between gap-4">
            <div className="space-y-1">
              <div className="inline-flex items-center gap-1.5 text-[14px] font-medium text-notion-ink">
                <ShieldCheck className="w-4 h-4 text-notion-green" />
                <span>故障回退</span>
              </div>
              <p className="text-[12px] text-notion-muted leading-relaxed">
                批式请求遇连接瞬断自动重试 1 次；若主引擎仍失败、限流或超限（如 DeepSeek 超 120 秒），自动用内存音频无感切到备用引擎。仅当所有引擎均失败（如完全断网）时才临时暂存录音，待稍后一键补救并在成功后自动删除音频。
              </p>
            </div>
            <ToggleSwitch
              checked={draft.asr.fallback_enabled}
              onChange={(next) =>
                setDraft((prev) => ({
                  ...prev,
                  asr: { ...prev.asr, fallback_enabled: next },
                }))
              }
              label="启用跨服务商自动回退"
            />
          </div>

          {draft.asr.fallback_enabled && (
            <div className="pt-3 border-t border-notion-border space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="text-[12px] text-notion-muted">
                  {draft.asr.fallback_providers.length === 0 ? (
                    <span>
                      当前为 <strong className="text-notion-ink">自动回退顺序</strong>
                      ：将自动按已配置密钥的备用引擎依次接管（点击下方任意引擎可固定自定义顺序）
                    </span>
                  ) : (
                    <span>
                      当前按以下 <strong className="text-notion-ink">自定义顺序</strong> 依次回退：
                    </span>
                  )}
                </div>
                {draft.asr.fallback_providers.length > 0 && (
                  <button
                    type="button"
                    onClick={() =>
                      setDraft((prev) => ({
                        ...prev,
                        asr: { ...prev.asr, fallback_providers: [] },
                      }))
                    }
                    className="text-[12px] text-notion-muted hover:text-notion-ink underline underline-offset-2"
                  >
                    恢复自动顺序
                  </button>
                )}
              </div>

              {draft.asr.fallback_providers.length > 0 && (
                <div className="space-y-1.5">
                  {draft.asr.fallback_providers.map((kind, idx) => {
                    const meta = FALLBACK_CANDIDATES.find((c) => c.kind === kind);
                    const status = isDraftFallbackReady(draft, kind);
                    return (
                      <div
                        key={kind}
                        className="flex items-center justify-between gap-2 rounded-md border border-notion-border bg-notion-sidebar/50 px-3 py-2 text-[13px]"
                      >
                        <div className="flex items-center gap-2 min-w-0">
                          <span className="w-5 h-5 rounded-full bg-white border border-notion-border flex items-center justify-center font-mono text-[11px] text-notion-ink shrink-0">
                            {idx + 1}
                          </span>
                          <span className="font-medium text-notion-ink truncate">
                            {meta?.label ?? kind}
                          </span>
                          <span
                            className={`rounded px-1.5 py-0.5 text-[11px] shrink-0 ${
                              status.ready
                                ? "bg-[#EDF7F5] text-notion-green"
                                : "bg-notion-hover text-notion-muted"
                            }`}
                          >
                            {status.label}
                          </span>
                        </div>
                        <div className="flex items-center gap-1 shrink-0">
                          <button
                            type="button"
                            disabled={idx === 0}
                            aria-label="上移"
                            onClick={() =>
                              setDraft((prev) => {
                                const list = [...prev.asr.fallback_providers];
                                if (idx <= 0) return prev;
                                [list[idx - 1], list[idx]] = [
                                  list[idx],
                                  list[idx - 1],
                                ];
                                return {
                                  ...prev,
                                  asr: { ...prev.asr, fallback_providers: list },
                                };
                              })
                            }
                            className="p-1 rounded text-notion-muted hover:text-notion-ink hover:bg-white disabled:opacity-30"
                          >
                            <ArrowUp className="w-3.5 h-3.5" />
                          </button>
                          <button
                            type="button"
                            disabled={
                              idx === draft.asr.fallback_providers.length - 1
                            }
                            aria-label="下移"
                            onClick={() =>
                              setDraft((prev) => {
                                const list = [...prev.asr.fallback_providers];
                                if (idx >= list.length - 1) return prev;
                                [list[idx + 1], list[idx]] = [
                                  list[idx],
                                  list[idx + 1],
                                ];
                                return {
                                  ...prev,
                                  asr: { ...prev.asr, fallback_providers: list },
                                };
                              })
                            }
                            className="p-1 rounded text-notion-muted hover:text-notion-ink hover:bg-white disabled:opacity-30"
                          >
                            <ArrowDown className="w-3.5 h-3.5" />
                          </button>
                          <button
                            type="button"
                            aria-label="移除"
                            onClick={() =>
                              setDraft((prev) => ({
                                ...prev,
                                asr: {
                                  ...prev.asr,
                                  fallback_providers:
                                    prev.asr.fallback_providers.filter(
                                      (p) => p !== kind
                                    ),
                                },
                              }))
                            }
                            className="p-1 rounded text-notion-muted hover:text-notion-red hover:bg-[#FCEAEA]/70"
                          >
                            <X className="w-3.5 h-3.5" />
                          </button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}

              <div className="flex flex-wrap gap-2">
                {FALLBACK_CANDIDATES.filter(
                  (c) => !draft.asr.fallback_providers.includes(c.kind)
                ).map((cand) => {
                  const status = isDraftFallbackReady(draft, cand.kind);
                  return (
                    <button
                      key={cand.kind}
                      type="button"
                      onClick={() =>
                        setDraft((prev) => ({
                          ...prev,
                          asr: {
                            ...prev.asr,
                            fallback_providers: [
                              ...prev.asr.fallback_providers,
                              cand.kind,
                            ],
                          },
                        }))
                      }
                      title={cand.hint}
                      className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-white px-2.5 py-1 text-[12px] text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
                    >
                      <span>+ {cand.label}</span>
                      <span
                        className={`rounded px-1.5 py-[1px] text-[10px] ${
                          status.ready
                            ? "bg-[#EDF7F5] text-notion-green"
                            : "bg-notion-hover text-notion-muted"
                        }`}
                      >
                        {status.label}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>
          )}
        </div>
        )}
      </section>
      )}

      {/* Tab 2: LLM Post-Processing (SSE Streaming Deslop) */}
      {activeTab === "llm" && (
      <section className="space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div>
            <h2 className="text-[15px] font-semibold text-notion-ink">
              文本润色 (LLM · SSE 流式)
            </h2>
            <p className="text-[13px] text-notion-muted mt-0.5">
              默认等首字 3 秒，有正文后可继续生成长文本。
            </p>
          </div>

          <label className="inline-flex items-center gap-2.5 text-[13px] font-medium text-notion-ink cursor-pointer">
            <span>启用去 Slop 润色</span>
            <ToggleSwitch
              checked={draft.llm.enabled}
              onChange={(next) =>
                setDraft((prev) => ({
                  ...prev,
                  llm: { ...prev.llm, enabled: next },
                }))
              }
              label="启用去 Slop 润色"
            />
          </label>
        </div>

        <div
          className={`rounded-lg border border-notion-border bg-white p-5 space-y-4 transition-opacity duration-150 ${
            draft.llm.enabled ? "opacity-100" : "opacity-65"
          }`}
        >
          <FieldRow
            label="DeepSeek API Key"
            hint="留空优先复用 DeepSeek ASR 密钥或 DEEPSEEK_API_KEY"
          >
            <SecretInput
              value={draft.llm.api_key}
              onChange={(val) =>
                setDraft((prev) => ({
                  ...prev,
                  llm: { ...prev.llm, provider_preset: "deepseek", api_key: val },
                }))
              }
            />
          </FieldRow>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4">
            <FieldRow label="Base URL" hint="默认 DeepSeek，可按需改 OpenAI 兼容端点">
              <input
                type="text"
                value={draft.llm.base_url}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    llm: { ...prev.llm, base_url: e.target.value },
                  }))
                }
                placeholder={DEEPSEEK_LLM_BASE_URL}
                className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
              />
            </FieldRow>

            <FieldRow label="模型名称">
              <div className="space-y-1.5">
                <input
                  type="text"
                  value={draft.llm.model}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      llm: { ...prev.llm, model: e.target.value },
                    }))
                  }
                  placeholder="deepseek-flash"
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                />
                <div className="flex flex-wrap gap-1.5">
                  {DEEPSEEK_LLM_MODELS.map((m) => (
                    <button
                      key={m}
                      type="button"
                      onClick={() =>
                        setDraft((prev) => ({
                          ...prev,
                          llm: {
                            ...prev.llm,
                            provider_preset: "deepseek",
                            model: m,
                          },
                        }))
                      }
                      className={`rounded px-2 py-0.5 font-mono text-[11px] border transition-colors duration-150 ${
                        draft.llm.model === m
                          ? "border-notion-ink bg-notion-sidebar text-notion-ink"
                          : "border-notion-border text-notion-muted hover:text-notion-ink"
                      }`}
                    >
                      {m}
                    </button>
                  ))}
                </div>
              </div>
            </FieldRow>
          </div>

          {/* Temperature Slider */}
          <div className="space-y-1.5 pt-2 border-t border-notion-border">
            <div className="flex items-center justify-between text-[13px]">
              <label
                htmlFor="llm-temperature"
                className="font-medium text-notion-ink"
              >
                Temperature（采样温度）
              </label>
              <span className="font-mono tabular-nums text-notion-ink font-medium">
                {draft.llm.temperature.toFixed(2)}
              </span>
            </div>
            <input
              id="llm-temperature"
              type="range"
              min={0}
              max={1}
              step={0.05}
              value={draft.llm.temperature}
              onChange={(e) =>
                setDraft((prev) => ({
                  ...prev,
                  llm: { ...prev.llm, temperature: Number(e.target.value) },
                }))
              }
              className="w-full notion-slider"
            />
            <div className="flex justify-between text-[12px] text-notion-subtle">
              <span>0.00（极度忠实）</span>
              <span>推荐 0.20：只清口吃不放飞改写</span>
              <span>1.00（发散）</span>
            </div>
          </div>

          {/* Fine-grained parameters */}
          <div className="grid grid-cols-2 sm:grid-cols-3 gap-4">
            <FieldRow label="Max Tokens">
              <input
                type="number"
                min={64}
                max={16384}
                step={128}
                value={draft.llm.max_tokens}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    llm: {
                      ...prev.llm,
                      max_tokens: Math.max(64, Number(e.target.value) || 2048),
                    },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
              />
            </FieldRow>

            <FieldRow label="Reasoning Effort">
              <select
                value={draft.llm.reasoning_effort ?? ""}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    llm: {
                      ...prev.llm,
                      reasoning_effort: e.target.value || null,
                    },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
              >
                <option value="none">none（最低延迟）</option>
                <option value="minimal">minimal</option>
                <option value="low">low</option>
                <option value="medium">medium</option>
                <option value="">留空不传</option>
              </select>
            </FieldRow>

            <FieldRow label="最短润色字数">
              <input
                type="number"
                min={0}
                max={100}
                value={draft.llm.min_chars}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    llm: {
                      ...prev.llm,
                      min_chars: Math.max(0, Number(e.target.value) || 0),
                    },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
              />
            </FieldRow>
          </div>

          {/* SSE Streaming Timeout Controls */}
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 pt-2 border-t border-notion-border">
            <div className="sm:col-span-2">
              <FieldRow
                label="等待润色首字"
                hint="超时就用识别原文。不限首字时，仍保留空闲和总超时。"
              >
                <div className="flex flex-wrap items-center gap-3">
                  <SegmentedControl
                    size="sm"
                    ariaLabel="等待润色首字"
                    value={useCustomWait ? "custom" : String(firstWait)}
                    options={[
                      { value: "1500", label: "1.5 秒" },
                      { value: "3000", label: "3 秒" },
                      { value: "0", label: "不限首字" },
                      { value: "custom", label: "自定义" },
                    ]}
                    onChange={(value) => {
                      setCustomWait(value === "custom");
                      if (value !== "custom") setFirstWait(Number(value));
                    }}
                  />
                  {useCustomWait && (
                    <label className="inline-flex items-center gap-2 text-[13px] text-notion-muted">
                      <input
                        type="number"
                        min={0}
                        step={100}
                        aria-label="自定义首字等待毫秒数"
                        value={firstWait || ""}
                        placeholder="0"
                        onChange={(e) => setFirstWait(Math.max(0, Math.round(Number(e.target.value))))}
                        className="w-24 rounded-md border border-notion-border bg-white px-2.5 py-1.5 font-mono text-notion-ink focus:border-notion-blue focus:outline-none"
                      />
                      毫秒
                    </label>
                  )}
                </div>
              </FieldRow>
            </div>
            <FieldRow
              label="总超时限制 (ms)"
              hint="0 = 不限总时长（推荐）"
            >
              <input
                type="number"
                min={0}
                max={300000}
                step={1000}
                value={draft.llm.timeout_ms}
                onChange={(e) => {
                  const raw = e.target.value.trim();
                  const parsed = raw === "" ? 0 : Math.max(0, Number(raw) || 0);
                  setDraft((prev) => ({
                    ...prev,
                    llm: {
                      ...prev.llm,
                      timeout_ms: parsed,
                    },
                  }));
                }}
                className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
              />
            </FieldRow>

            <FieldRow
              label="流式空闲超时 (ms)"
              hint="连续无生成进展时回退原文，心跳不计入进展（默认 30000）"
            >
              <input
                type="number"
                min={3000}
                max={120000}
                step={1000}
                value={draft.llm.idle_timeout_ms}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    llm: {
                      ...prev.llm,
                      idle_timeout_ms: Math.max(
                        3000,
                        Number(e.target.value) || 30000
                      ),
                    },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
              />
            </FieldRow>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-notion-border">
            <TestResultBadge result={llmTestResult} />
            <button
              type="button"
              disabled={testingLlm}
              onClick={() => void handleTestLlm()}
              className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] font-medium text-notion-ink hover:bg-notion-sidebar disabled:opacity-50 transition-colors duration-150"
            >
              {testingLlm ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <Zap className="w-3.5 h-3.5 text-notion-muted" />
              )}
              <span>{testingLlm ? "正在测试…" : "测试 LLM 连接"}</span>
            </button>
          </div>
        </div>
      </section>
      )}

      {/* Tab 3: Auto-Learning */}
      {activeTab === "learning" && (
      <section className="space-y-4">
        <div>
          <h2 className="text-[15px] font-semibold text-notion-ink">
            自动学习策略
          </h2>
          <p className="text-[13px] text-notion-muted mt-0.5">
            独立于去 Slop 润色运行，绝不修改 prompt.txt；所有学习调用的 Token 及费用均在概览页透明单列
          </p>
        </div>

        <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border">
          {/* Toggle 1: Apply Correction Rules */}
          <div className="px-5 py-4 flex flex-wrap items-center justify-between gap-4">
            <div className="min-w-[220px] flex-1">
              <div className="text-[14px] font-medium text-notion-ink">
                应用上下文纠错规则 (corrections.json)
              </div>
              <div className="text-[12px] text-notion-muted mt-0.5 leading-relaxed">
                去 Slop 润色时以结构化参考传入已启用规则；即使关闭润色也会执行本地确定性替换
              </div>
            </div>
            <ToggleSwitch
              checked={draft.correction.apply_enabled}
              onChange={(next) =>
                setDraft((prev) => ({
                  ...prev,
                  correction: { ...prev.correction, apply_enabled: next },
                }))
              }
              label="应用上下文纠错规则"
            />
          </div>

          {/* Toggle 2: Auto-Learn Post-Paste Edits */}
          <div className="px-5 py-4 flex flex-wrap items-center justify-between gap-4">
            <div className="min-w-[220px] flex-1">
              <div className="text-[14px] font-medium text-notion-ink">
                粘贴后自动学习
              </div>
              <div className="text-[12px] text-notion-muted mt-0.5 leading-relaxed">
                粘贴上屏后通过 Windows UIA 轻量监听短暂微调，异步分析完整修正词；新词先进入候选池，二次命中或手动点收录后转入热词表
              </div>
            </div>
            <ToggleSwitch
              checked={draft.correction.auto_learn_enabled}
              onChange={(next) =>
                setDraft((prev) => ({
                  ...prev,
                  correction: { ...prev.correction, auto_learn_enabled: next },
                }))
              }
              label="粘贴后自动学习"
            />
          </div>

          {/* Timing & Rule Limit Parameters */}
          <div className="px-5 py-4 grid grid-cols-1 sm:grid-cols-3 gap-4">
            <FieldRow
              label="监听窗口 (ms)"
              hint="默认 20000"
            >
              <input
                type="number"
                min={2000}
                max={60000}
                step={1000}
                disabled={!draft.correction.auto_learn_enabled}
                value={draft.correction.watch_window_ms}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    correction: {
                      ...prev.correction,
                      watch_window_ms: Math.max(
                        2000,
                        Number(e.target.value) || 20000
                      ),
                    },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink disabled:opacity-50 focus:border-notion-blue focus:outline-none"
              />
            </FieldRow>

            <FieldRow
              label="停手判定 (ms)"
              hint="默认 2000"
            >
              <input
                type="number"
                min={500}
                max={10000}
                step={250}
                disabled={!draft.correction.auto_learn_enabled}
                value={draft.correction.learn_settle_ms}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    correction: {
                      ...prev.correction,
                      learn_settle_ms: Math.max(
                        500,
                        Number(e.target.value) || 2000
                      ),
                    },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink disabled:opacity-50 focus:border-notion-blue focus:outline-none"
              />
            </FieldRow>

            <FieldRow
              label="注入规则上限"
              hint="默认 30 条"
            >
              <input
                type="number"
                min={0}
                max={200}
                step={5}
                disabled={!draft.correction.apply_enabled}
                value={draft.correction.max_rules_in_prompt}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    correction: {
                      ...prev.correction,
                      max_rules_in_prompt: Math.max(
                        0,
                        Number(e.target.value) || 0
                      ),
                    },
                  }))
                }
                className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink disabled:opacity-50 focus:border-notion-blue focus:outline-none"
              />
            </FieldRow>
          </div>

          {/* Async Learning Reasoning Effort */}
          <div className="px-5 py-4 flex flex-wrap items-center justify-between gap-4">
            <div className="min-w-[220px] flex-1">
              <div className="text-[14px] font-medium text-notion-ink">
                学习思考强度
              </div>
              <div className="text-[12px] text-notion-muted mt-0.5 leading-relaxed">
                后台异步执行不阻塞上屏；开启轻度思考可显著提升「局部修改还原整词」准确度，减少临时短语误判
              </div>
            </div>
            <SegmentedControl<string>
              size="sm"
              ariaLabel="自动学习思考强度"
              value={draft.correction.reasoning_effort ?? "low"}
              onChange={(val) =>
                setDraft((prev) => ({
                  ...prev,
                  correction: {
                    ...prev.correction,
                    reasoning_effort: val,
                  },
                }))
              }
              options={[
                { value: "none", label: "关闭" },
                { value: "low", label: "轻度（推荐）" },
                { value: "medium", label: "中等" },
              ]}
            />
          </div>

          {/* Independent Model Toggle & Fields */}
          <div className="px-5 py-4 space-y-4">
            <div className="flex flex-wrap items-center justify-between gap-4">
              <div className="min-w-[220px] flex-1">
                <div className="text-[14px] font-medium text-notion-ink">
                  为自动学习指定独立模型
                </div>
                <div className="text-[12px] text-notion-muted mt-0.5 leading-relaxed">
                  {draft.correction.use_independent_model
                    ? "将使用下方独立端点、模型执行粘贴后学习提取"
                    : "关闭时默认复用上方 LLM 端点和密钥，按上方思考强度异步执行（不支持 reasoning_effort 的端点自动降级）"}
                </div>
              </div>
              <ToggleSwitch
                checked={draft.correction.use_independent_model}
                onChange={(next) =>
                  setDraft((prev) => ({
                    ...prev,
                    correction: {
                      ...prev.correction,
                      use_independent_model: next,
                      base_url:
                        next && !prev.correction.base_url.trim()
                          ? DEEPSEEK_LLM_BASE_URL
                          : prev.correction.base_url,
                      model:
                        next && !prev.correction.model.trim()
                          ? "deepseek-flash"
                          : prev.correction.model,
                      api_key_env:
                        next && !prev.correction.api_key_env.trim()
                          ? "DEEPSEEK_API_KEY"
                          : prev.correction.api_key_env,
                    },
                  }))
                }
                label="为自动学习指定独立模型"
              />
            </div>

            {draft.correction.use_independent_model && (
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-4 pt-2 border-t border-notion-border">
                <FieldRow label="独立 Base URL">
                  <input
                    type="text"
                    value={draft.correction.base_url}
                    onChange={(e) =>
                      setDraft((prev) => ({
                        ...prev,
                        correction: {
                          ...prev.correction,
                          base_url: e.target.value,
                        },
                      }))
                    }
                    placeholder={DEEPSEEK_LLM_BASE_URL}
                    className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none"
                  />
                </FieldRow>

                <FieldRow label="独立模型名称">
                  <div className="space-y-1.5">
                    <input
                      type="text"
                      value={draft.correction.model}
                      onChange={(e) =>
                        setDraft((prev) => ({
                          ...prev,
                          correction: {
                            ...prev.correction,
                            model: e.target.value,
                          },
                        }))
                      }
                      placeholder="deepseek-flash"
                      className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none"
                    />
                    <div className="flex flex-wrap gap-1.5">
                      {DEEPSEEK_LLM_MODELS.map((m) => (
                        <button
                          key={m}
                          type="button"
                          onClick={() =>
                            setDraft((prev) => ({
                              ...prev,
                              correction: { ...prev.correction, model: m },
                            }))
                          }
                          className={`rounded px-2 py-0.5 font-mono text-[11px] border transition-colors duration-150 ${
                            draft.correction.model === m
                              ? "border-notion-ink bg-notion-sidebar text-notion-ink"
                              : "border-notion-border text-notion-muted hover:text-notion-ink"
                          }`}
                        >
                          {m}
                        </button>
                      ))}
                    </div>
                  </div>
                </FieldRow>

                <FieldRow
                  label="独立 API Key"
                  hint="留空则读取右侧环境变量"
                >
                  <SecretInput
                    value={draft.correction.api_key}
                    onChange={(val) =>
                      setDraft((prev) => ({
                        ...prev,
                        correction: { ...prev.correction, api_key: val },
                      }))
                    }
                  />
                </FieldRow>

                <FieldRow
                  label="API Key 环境变量名"
                  hint="可选，默认 DEEPSEEK_API_KEY"
                >
                  <input
                    type="text"
                    value={draft.correction.api_key_env}
                    onChange={(e) =>
                      setDraft((prev) => ({
                        ...prev,
                        correction: {
                          ...prev.correction,
                          api_key_env: e.target.value,
                        },
                      }))
                    }
                    placeholder="DEEPSEEK_API_KEY"
                    className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none"
                  />
                </FieldRow>
              </div>
            )}
          </div>
        </div>
      </section>
      )}

      {/* Tab 4: Built-in Official Pricing Timeline Ledger (Read-only) */}
      {activeTab === "pricing" && (
      <section className="space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="text-[15px] font-semibold text-notion-ink">
                内置官方价目账本
              </h2>
              {ledger && (
                <span className="rounded bg-notion-sidebar border border-notion-border px-1.5 py-0.5 font-mono text-[11px] text-notion-muted">
                  v{ledger.ledger_version}
                </span>
              )}
            </div>
            <p className="text-[13px] text-notion-muted mt-0.5">
              千问 4 按服务端计费秒数估算，3.1 按输入和输出 Token 估算。未返回用量的记录不计入总额。
            </p>
          </div>

          <div className="flex flex-wrap items-center gap-2.5 text-[13px]">
            <SegmentedControl
              size="sm"
              ariaLabel="首选显示币种"
              value={draft.general.currency}
              onChange={(cur) =>
                setDraft((prev) => ({
                  ...prev,
                  general: { ...prev.general, currency: cur },
                }))
              }
              options={[
                { value: "CNY", label: "人民币 ¥" },
                { value: "USD", label: "美元 $" },
              ]}
            />
            <label className="inline-flex items-center gap-1.5 text-notion-muted">
              <span>汇率</span>
              <input
                type="number"
                step={0.05}
                min={1}
                value={draft.general.usd_to_cny}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    general: {
                      ...prev.general,
                      usd_to_cny: Math.max(0.1, Number(e.target.value) || 7.25),
                    },
                  }))
                }
                className="w-20 rounded border border-notion-border bg-white px-2 py-1 font-mono tabular-nums text-[12px] text-notion-ink focus:border-notion-blue focus:outline-none"
              />
            </label>
          </div>
        </div>

        <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border overflow-hidden">
          {/* Live Beijing Peak/Off-Peak Status + Recalculate Action */}
          <div className="px-5 py-3.5 bg-notion-sidebar/50 flex flex-wrap items-center justify-between gap-3">
            {ledger ? (
              <div className="flex flex-wrap items-center gap-2.5 text-[13px]">
                <span
                  className={`inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-[12px] font-medium ${
                    ledger.current_beijing_off_peak
                      ? "bg-[#EDF7F5] border-[#CBE7E1] text-notion-green"
                      : "bg-[#FDF3E7] border-[#F3D9B8] text-[#9A4E04]"
                  }`}
                >
                  <span
                    className={`w-1.5 h-1.5 rounded-full ${
                      ledger.current_beijing_off_peak
                        ? "bg-notion-green"
                        : "bg-notion-amber"
                    }`}
                  />
                  <span>{ledger.current_period_label}</span>
                </span>
                <span className="inline-flex items-center gap-1 font-mono tabular-nums text-[12px] text-notion-muted">
                  <Clock className="w-3.5 h-3.5 text-notion-subtle" />
                  <span>北京时间 {ledger.current_beijing_time}</span>
                </span>
              </div>
            ) : (
              <span className="text-[13px] text-notion-muted">
                正在读取内置官方价目表…
              </span>
            )}

            <button
              type="button"
              disabled={recalculating}
              onClick={() => void handleRecalculateCosts()}
              className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] font-medium text-notion-ink hover:bg-notion-sidebar disabled:opacity-50 transition-colors duration-150 shrink-0"
            >
              <RefreshCw
                className={`w-3.5 h-3.5 text-notion-muted ${
                  recalculating ? "animate-spin" : ""
                }`}
              />
              <span>{recalculating ? "核算中…" : "重新核算历史花费"}</span>
            </button>
          </div>

          {/* Active ASR Rates Table */}
          <div className="p-4 space-y-2.5">
            <div className="text-[13px] font-medium text-notion-ink">
              云端 ASR 当前生效单价
            </div>
            <div className="overflow-x-auto">
              <table className="w-full text-left border-collapse text-[12px]">
                <thead>
                  <tr className="border-b border-notion-border text-notion-muted">
                    <th className="py-2 pr-3 font-medium">模型</th>
                    <th className="py-2 px-3 font-medium">单价</th>
                    <th className="py-2 pl-3 font-medium">官方来源</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-notion-border/80">
                  {activeAsrRules.map((rule) => (
                    <tr key={`${rule.model}:${rule.effective_from}`}>
                      <td className="py-2.5 pr-3">
                        <div className="font-mono text-[12px] text-notion-ink font-medium">
                          {rule.model}
                        </div>
                        <div className="text-[11px] text-notion-subtle">
                          {rule.provider_label}
                        </div>
                      </td>
                      <td className="py-2.5 px-3 tabular-nums text-notion-ink">
                        {formatAsrRate(rule)}
                      </td>
                      <td className="py-2.5 pl-3 text-notion-muted">
                        <div className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                          {rule.promo_note && (
                            <span className="rounded bg-[#EDF7F5] px-1.5 py-0.5 text-[11px] text-notion-green font-medium">
                              {rule.promo_note}
                            </span>
                          )}
                          <span className="font-mono text-[11px] text-notion-subtle">
                            {rule.source_note}
                          </span>
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>

          {/* Active DeepSeek LLM Rates Table */}
          <div className="p-4 space-y-2.5">
            <div className="flex flex-wrap items-baseline justify-between gap-2">
              <div className="text-[13px] font-medium text-notion-ink">
                DeepSeek LLM 当前生效单价（¥ / 百万 Token）
              </div>
              <span className="text-[11px] text-notion-subtle">
                周一至周五 09:00-12:00 / 14:00-18:00 标准价，其余时段及周末 5 折
              </span>
            </div>
            <div className="overflow-x-auto">
              <table className="w-full text-left border-collapse text-[12px]">
                <thead>
                  <tr className="border-b border-notion-border text-notion-muted">
                    <th className="py-2 pr-3 font-medium">模型</th>
                    <th className="py-2 px-3 font-medium text-right">
                      标准时段（入 / 缓 / 出）
                    </th>
                    <th className="py-2 px-3 font-medium text-right">
                      非高峰 5 折（入 / 缓 / 出）
                    </th>
                    <th className="py-2 pl-3 font-medium text-right">来源</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-notion-border/80">
                  {activeLlmRules.map((rule) => {
                    const ratio = rule.off_peak_ratio;
                    return (
                      <tr key={`${rule.model}:${rule.effective_from}`}>
                        <td className="py-2.5 pr-3 font-mono text-notion-ink font-medium">
                          {rule.model}
                        </td>
                        <td className="py-2.5 px-3 text-right font-mono tabular-nums text-notion-ink whitespace-nowrap">
                          ¥{formatRate(rule.input_per_1m_cny)} /{" "}
                          {formatRate(rule.cached_per_1m_cny)} /{" "}
                          {formatRate(rule.output_per_1m_cny)}
                        </td>
                        <td className="py-2.5 px-3 text-right font-mono tabular-nums text-notion-green whitespace-nowrap">
                          {ratio != null
                            ? `¥${formatRate(
                                rule.input_per_1m_cny * ratio
                              )} / ${formatRate(
                                rule.cached_per_1m_cny * ratio
                              )} / ${formatRate(rule.output_per_1m_cny * ratio)}`
                            : "同标准价"}
                        </td>
                        <td className="py-2.5 pl-3 text-right font-mono text-[11px] text-notion-subtle whitespace-nowrap">
                          {rule.source_note}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </div>

          {/* Collapsible Historical Effective Timeline */}
          <div className="bg-notion-sidebar/30">
            <button
              type="button"
              aria-expanded={showTimeline}
              onClick={() => setShowTimeline((v) => !v)}
              className="w-full px-5 py-3 flex items-center justify-between text-[13px] text-notion-muted hover:text-notion-ink transition-colors duration-150"
            >
              <span className="inline-flex items-center gap-1.5 font-medium">
                {showTimeline ? (
                  <ChevronDown className="w-4 h-4" />
                ) : (
                  <ChevronRight className="w-4 h-4" />
                )}
                <span>历史生效时间线（共 {timelineEntries.length} 条规则）</span>
              </span>
              <span className="text-[12px] text-notion-subtle">
                {showTimeline ? "收起" : "展开查看生效日期"}
              </span>
            </button>

            {showTimeline && (
              <div className="px-5 pb-4 overflow-x-auto">
                <table className="w-full text-left border-collapse text-[12px]">
                  <thead>
                    <tr className="border-b border-notion-border text-notion-muted">
                      <th className="py-2 pr-3 font-medium">生效区间</th>
                      <th className="py-2 px-2 font-medium">类型</th>
                      <th className="py-2 px-3 font-medium">模型</th>
                      <th className="py-2 px-3 font-medium">价目明细</th>
                      <th className="py-2 pl-3 font-medium text-right">来源</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-notion-border/70">
                    {timelineEntries.map((item) => (
                      <tr key={item.key}>
                        <td className="py-2 pr-3 font-mono tabular-nums text-notion-muted whitespace-nowrap">
                          {item.fromDate} 至 {item.untilDate}
                        </td>
                        <td className="py-2 px-2">
                          <span
                            className={`inline-flex items-center rounded px-1.5 py-0.5 text-[10px] font-mono font-medium ${
                              item.kind === "ASR"
                                ? "bg-[#EDF5FC] text-notion-blue"
                                : "bg-[#EDF7F5] text-notion-green"
                            }`}
                          >
                            {item.kind}
                          </span>
                        </td>
                        <td className="py-2 px-3 font-mono text-notion-ink whitespace-nowrap">
                          {item.model}
                        </td>
                        <td className="py-2 px-3 font-mono text-[11px] text-notion-ink">
                          {item.summary}
                        </td>
                        <td className="py-2 pl-3 text-right font-mono text-[11px] text-notion-subtle whitespace-nowrap">
                          {item.source}
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
          </div>
        </div>
      </section>
      )}
    </div>
  );
}

function formatRate(val: number): string {
  if (Number.isInteger(val)) return val.toFixed(2);
  if (Math.abs(val * 100 - Math.round(val * 100)) < 1e-6) {
    return val.toFixed(2);
  }
  return Number(val.toFixed(4)).toString();
}

function formatSecondRate(val: number): string {
  return Number(val.toFixed(5)).toString();
}

function FieldRow({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string;
  children: React.ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <label className="text-[13px] font-medium text-notion-ink">
          {label}
        </label>
        {hint && <span className="text-[12px] text-notion-subtle">{hint}</span>}
      </div>
      {children}
    </div>
  );
}

function TestResultBadge({ result }: { result: ConnectionTestResult | null }) {
  if (!result) {
    return (
      <span className="text-[12px] text-notion-subtle">
        测试前会自动保存当前表单改动
      </span>
    );
  }
  return (
    <div
      className={`inline-flex items-center gap-1.5 text-[13px] ${
        result.ok ? "text-notion-green" : "text-notion-red"
      }`}
    >
      {result.ok ? (
        <CheckCircle2 className="w-4 h-4 shrink-0" />
      ) : (
        <AlertCircle className="w-4 h-4 shrink-0" />
      )}
      <span className="break-all">
        {result.message}
        {result.latency_ms > 0 ? ` (${result.latency_ms}ms)` : ""}
      </span>
    </div>
  );
}
