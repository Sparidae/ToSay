import { AlertCircle, ArrowRight, Loader2, RotateCcw } from "lucide-react";
import { useMemo, useState } from "react";
import type {
  AppConfig,
  AsrProviderKind,
  DaemonStatus,
  FailedRecording,
  ModelStat,
  RetryFailedResult,
  UserStats,
} from "../types/tosay";
import {
  computeAverageCpm,
  computeModelAvgLatency,
  computeModelP95Latency,
  formatAudioSeconds,
  formatCost,
  formatDualCost,
  formatDurationCompact,
  formatInt,
  formatSavedTime,
  formatTimestamp,
  formatTokensCompact,
  getAppFriendlyName,
  getAsrProviderShort,
  getPhaseLabel,
  toLocalDateKey,
} from "../lib/format";
import { SegmentedControl, ToggleSwitch } from "../components/NotionControls";

interface OverviewPageProps {
  status: DaemonStatus | null;
  stats: UserStats | null;
  config: AppConfig | null;
  failedRecordings: FailedRecording[];
  retryingFailedId: string | null;
  onRetryFailed: (
    id: string,
    provider?: AsrProviderKind | null
  ) => Promise<RetryFailedResult | null>;
  onOpenHistory: () => void;
  onTogglePolish: (enabled: boolean) => Promise<void>;
}

interface HeatmapCell {
  date: string;
  chars: number;
  recordings: number;
  audioDurationMs: number;
  level: 0 | 1 | 2 | 3 | 4;
  col: number;
  row: number;
  isFuture: boolean;
}

const HEATMAP_COLORS = [
  "#EFEFED",
  "#D3EAE5",
  "#9AD0C5",
  "#4EA697",
  "#0F7B6C",
] as const;

export function OverviewPage({
  status,
  stats,
  config,
  failedRecordings,
  retryingFailedId,
  onRetryFailed,
  onOpenHistory,
  onTogglePolish,
}: OverviewPageProps) {
  const [trendRange, setTrendRange] = useState<"14" | "30">("14");
  const [hoveredHeatCell, setHoveredHeatCell] = useState<HeatmapCell | null>(
    null
  );
  const [hoveredBarDate, setHoveredBarDate] = useState<string | null>(null);
  const [togglingPolish, setTogglingPolish] = useState(false);

  const typingBaseline = config?.general.typing_speed_cpm ?? 60;
  const currency = config?.general.currency ?? "CNY";
  const usdToCny = config?.general.usd_to_cny ?? 7.25;

  const avgCpm = useMemo(
    () =>
      stats
        ? computeAverageCpm(stats.total_chars, stats.total_audio_duration_ms)
        : 0,
    [stats]
  );

  const savedTimeText = useMemo(
    () =>
      stats
        ? formatSavedTime(
            stats.total_chars,
            stats.total_audio_duration_ms,
            typingBaseline
          )
        : "0 分钟",
    [stats, typingBaseline]
  );

  const dualTotalCost = useMemo(
    () => formatDualCost(stats?.total_estimated_cost_cny ?? 0, usdToCny),
    [stats, usdToCny]
  );

  // Build 20-week (Mon..Sun) contribution heatmap aligned to current week
  const { heatmapCells, monthLabels, weekCount } = useMemo(() => {
    const weeks = 20;
    const today = new Date();
    today.setHours(12, 0, 0, 0);
    const todayKey = toLocalDateKey(today);

    // Monday = 0 .. Sunday = 6
    const todayMonIdx = (today.getDay() + 6) % 7;
    const endSunday = new Date(today);
    endSunday.setDate(today.getDate() + (6 - todayMonIdx));

    const startMonday = new Date(endSunday);
    startMonday.setDate(endSunday.getDate() - weeks * 7 + 1);

    const dailyMap = stats?.daily ?? {};
    const nonZeroChars: number[] = [];
    const rawCells: Array<{
      date: string;
      chars: number;
      recordings: number;
      audioDurationMs: number;
      col: number;
      row: number;
      isFuture: boolean;
      month: number;
      dayOfMonth: number;
    }> = [];

    for (let col = 0; col < weeks; col++) {
      for (let row = 0; row < 7; row++) {
        const d = new Date(startMonday);
        d.setDate(startMonday.getDate() + col * 7 + row);
        const key = toLocalDateKey(d);
        const isFuture = key > todayKey;
        const entry = !isFuture ? dailyMap[key] : undefined;
        const chars = entry?.chars ?? 0;
        if (chars > 0) nonZeroChars.push(chars);
        rawCells.push({
          date: key,
          chars,
          recordings: entry?.recordings ?? 0,
          audioDurationMs: entry?.audio_duration_ms ?? 0,
          col,
          row,
          isFuture,
          month: d.getMonth() + 1,
          dayOfMonth: d.getDate(),
        });
      }
    }

    nonZeroChars.sort((a, b) => a - b);
    const q = (p: number) =>
      nonZeroChars.length === 0
        ? 1
        : nonZeroChars[Math.min(nonZeroChars.length - 1, Math.floor(nonZeroChars.length * p))];
    const t1 = q(0.25);
    const t2 = q(0.5);
    const t3 = q(0.75);

    const cells: HeatmapCell[] = rawCells.map((c) => {
      let level: 0 | 1 | 2 | 3 | 4 = 0;
      if (c.chars > 0) {
        if (c.chars <= t1) level = 1;
        else if (c.chars <= t2) level = 2;
        else if (c.chars <= t3) level = 3;
        else level = 4;
      }
      return {
        date: c.date,
        chars: c.chars,
        recordings: c.recordings,
        audioDurationMs: c.audioDurationMs,
        level,
        col: c.col,
        row: c.row,
        isFuture: c.isFuture,
      };
    });

    const labels: Array<{ col: number; label: string }> = [];
    let lastMonth = -1;
    for (let col = 0; col < weeks; col++) {
      const topCell = rawCells[col * 7];
      if (!topCell) continue;
      if (topCell.month !== lastMonth) {
        if (col === 0 || topCell.dayOfMonth <= 7 || labels.length === 0) {
          labels.push({ col, label: `${topCell.month}月` });
          lastMonth = topCell.month;
        }
      }
    }

    return { heatmapCells: cells, monthLabels: labels, weekCount: weeks };
  }, [stats]);

  // Daily trend series (14 or 30 days)
  const trendData = useMemo(() => {
    const days = trendRange === "14" ? 14 : 30;
    const today = new Date();
    today.setHours(12, 0, 0, 0);
    const dailyMap = stats?.daily ?? {};

    const points: Array<{
      date: string;
      shortDate: string;
      chars: number;
      recordings: number;
      isToday: boolean;
    }> = [];

    for (let offset = days - 1; offset >= 0; offset--) {
      const d = new Date(today);
      d.setDate(today.getDate() - offset);
      const key = toLocalDateKey(d);
      const item = dailyMap[key];
      points.push({
        date: key,
        shortDate: `${d.getMonth() + 1}/${d.getDate()}`,
        chars: item?.chars ?? 0,
        recordings: item?.recordings ?? 0,
        isToday: offset === 0,
      });
    }

    const maxChars = Math.max(100, ...points.map((p) => p.chars));
    const totalChars = points.reduce((acc, p) => acc + p.chars, 0);
    const avgChars = Math.round(totalChars / days);
    return { points, maxChars, totalChars, avgChars };
  }, [stats, trendRange]);

  const hoveredBarPoint = useMemo(
    () => trendData.points.find((p) => p.date === hoveredBarDate) ?? null,
    [trendData, hoveredBarDate]
  );

  // Top target apps
  const topApps = useMemo(() => {
    const entries = Object.values(stats?.by_app ?? {});
    const sorted = [...entries].sort((a, b) => b.chars - a.chars).slice(0, 6);
    const totalAppChars = entries.reduce((acc, a) => acc + a.chars, 0) || 1;
    const maxAppChars = sorted[0]?.chars || 1;
    return sorted.map((a) => ({
      ...a,
      sharePct: Math.round((a.chars / totalAppChars) * 100),
      barPct: Math.max(4, Math.round((a.chars / maxAppChars) * 100)),
    }));
  }, [stats]);

  // Model performance rows (ASR -> LLM -> Learning)
  const modelRows = useMemo(() => {
    const order = (k: string) => (k === "asr" ? 0 : k === "llm" ? 1 : 2);
    const entries = Object.values(stats?.by_model ?? {});
    return [...entries].sort((a, b) => {
      const diff = order(a.kind) - order(b.kind);
      if (diff !== 0) return diff;
      return b.calls - a.calls;
    });
  }, [stats]);

  const learningDualCost = useMemo(
    () => formatDualCost(stats?.learning_estimated_cost_cny ?? 0, usdToCny),
    [stats, usdToCny]
  );

  const handleTogglePolish = async (next: boolean) => {
    setTogglingPolish(true);
    try {
      await onTogglePolish(next);
    } finally {
      setTogglingPolish(false);
    }
  };

  const cellSize = 15;
  const cellGap = 4;
  const leftLabelW = 24;
  const topLabelH = 20;
  const svgW = leftLabelW + weekCount * (cellSize + cellGap);
  const svgH = topLabelH + 7 * (cellSize + cellGap);

  const heatmapSummary = useMemo(() => {
    const activeCells = heatmapCells.filter((c) => !c.isFuture && c.chars > 0);
    const activeDays = activeCells.length;
    const peakCell = activeCells.reduce<HeatmapCell | null>(
      (best, curr) => (!best || curr.chars > best.chars ? curr : best),
      null
    );
    const totalWindowChars = activeCells.reduce((acc, c) => acc + c.chars, 0);
    return { activeDays, peakCell, totalWindowChars };
  }, [heatmapCells]);

  const chartW = 460;
  const chartH = 176;
  const padLeft = 38;
  const padRight = 8;
  const padTop = 12;
  const padBottom = 24;
  const plotW = chartW - padLeft - padRight;
  const plotH = chartH - padTop - padBottom;
  const ready = status?.running && status.asr_ready;

  return (
    <div className="space-y-8">
      {/* Page Header */}
      <header className="flex flex-wrap items-start justify-between gap-4 pb-5 border-b border-notion-border">
        <div className="space-y-1">
          <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-notion-ink leading-tight">
            概览
          </h1>
          <p className="text-[14px] text-notion-muted">
            语音输入速率、使用趋势及模型消耗总览
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-3">
          {/* Live daemon status pill */}
          <div
            className={`inline-flex items-center gap-2 rounded-md border px-3 py-1.5 text-[13px] ${
              ready
                ? "bg-[#EDF7F5] border-[#CBE7E1] text-notion-green"
                : "bg-notion-sidebar border-notion-border text-notion-muted"
            }`}
          >
            <span
              className={`w-2 h-2 rounded-full ${
                ready ? "bg-notion-green" : "bg-notion-subtle"
              }`}
            />
            <span className="font-medium">
              {!status?.running
                ? "后台服务未启动"
                : ready ? `后台运行中 (${getPhaseLabel(status.phase)})` : "待配置语音识别"}
            </span>
            {status && (
              <span className="text-[12px] font-mono tabular-nums opacity-85">
                · {getAsrProviderShort(status.active_asr_provider)}
                {status.last_latency_ms != null ? ` ${status.last_latency_ms}ms` : ""}
              </span>
            )}
          </div>

          {/* Quick AI polish toggle */}
          <label className="inline-flex items-center gap-2.5 rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-ink cursor-pointer select-none hover:bg-notion-sidebar transition-colors duration-150">
            <span className="font-medium">AI 去 Slop 润色</span>
            <ToggleSwitch
              size="sm"
              checked={status?.polish_enabled ?? config?.llm.enabled ?? true}
              disabled={togglingPolish}
              onChange={handleTogglePolish}
              label="切换 AI 去 Slop 润色"
            />
          </label>
        </div>
      </header>

      {/* Only rendered when unhandled failed recordings exist (e.g. offline outage) */}
      {failedRecordings.length > 0 && (
        <section className="rounded-lg border border-[#F3C8C8] bg-[#FFF8F8] px-4 py-3.5 flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-start gap-2.5 min-w-0">
            <AlertCircle className="w-4 h-4 text-[#C63636] shrink-0 mt-0.5" />
            <div className="min-w-0 space-y-0.5">
              <div className="text-[13px] font-medium text-notion-ink">
                {failedRecordings.length === 1
                  ? `上一条录音识别失败（${formatTimestamp(
                      failedRecordings[0].timestamp
                    )} · ${formatAudioSeconds(
                      failedRecordings[0].audio_duration_ms
                    )}），已为你暂存`
                  : `有 ${failedRecordings.length} 条录音未能识别（最新：${formatTimestamp(
                      failedRecordings[0].timestamp
                    )} · ${formatAudioSeconds(
                      failedRecordings[0].audio_duration_ms
                    )}），已为你暂存`}
              </div>
              <div className="text-[12px] text-notion-muted truncate">
                {failedRecordings[0].error_message}
              </div>
            </div>
          </div>

          <div className="flex items-center gap-2 shrink-0">
            <button
              type="button"
              disabled={retryingFailedId !== null}
              onClick={() => void onRetryFailed(failedRecordings[0].id)}
              className="inline-flex items-center gap-1.5 rounded-md bg-notion-ink px-3 py-1.5 text-[12px] font-medium text-white hover:bg-[#23221E] disabled:opacity-50 transition-colors duration-150"
            >
              {retryingFailedId === failedRecordings[0].id ? (
                <Loader2 className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <RotateCcw className="w-3.5 h-3.5" />
              )}
              <span>
                {retryingFailedId === failedRecordings[0].id
                  ? "识别中…"
                  : "重新识别"}
              </span>
            </button>
            <button
              type="button"
              onClick={onOpenHistory}
              className="inline-flex items-center gap-1 rounded-md border border-notion-border bg-white px-2.5 py-1.5 text-[12px] text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
            >
              <span>去历史页处理</span>
              <ArrowRight className="w-3 h-3" />
            </button>
          </div>
        </section>
      )}

      {/* Primary Metric Grid */}
      <section aria-label="核心指标">
        <div className="grid grid-cols-2 lg:grid-cols-3 border border-notion-border rounded-lg overflow-hidden bg-white">
          <MetricCell
            label="累计输入字数"
            value={formatInt(stats?.total_chars ?? 0)}
            unit="字"
            sub={`今日 +${formatInt(status?.today_chars ?? 0)} 字`}
            className="border-b border-r border-notion-border"
          />
          <MetricCell
            label="累计录音次数"
            value={formatInt(stats?.total_recordings ?? 0)}
            unit="次"
            sub={`累计录音 ${formatDurationCompact(
              stats?.total_audio_duration_ms ?? 0
            )}`}
            className="border-b lg:border-r border-notion-border"
          />
          <MetricCell
            label="平均语速"
            value={formatInt(avgCpm)}
            unit="字/分"
            sub="实际说话转文字速率 (CPM)"
            className="border-b border-r lg:border-r-0 border-notion-border"
          />
          <MetricCell
            label="估算节省时间"
            value={savedTimeText}
            sub={`按 ${typingBaseline} 字/分打字速度估算`}
            className="border-b lg:border-b-0 lg:border-r border-notion-border"
          />
          <MetricCell
            label="连续使用记录"
            value={`${stats?.current_daily_streak ?? 0}`}
            unit="天"
            sub={`连续 ${stats?.current_weekly_streak ?? 0} 周 · 最长 ${
              stats?.longest_daily_streak ?? 0
            } 天`}
            className="border-r border-notion-border"
          />
          <MetricCell
            label="估算总花费"
            value={formatCost(
              stats?.total_estimated_cost_cny ?? 0,
              currency,
              usdToCny
            )}
            sub={
              currency.toUpperCase() === "USD"
                ? `约 ${dualTotalCost.cny} · 内置官方价目核算`
                : `约 ${dualTotalCost.usd} · 内置官方价目核算`
            }
          />
        </div>
      </section>

      {/* SVG Contribution Heatmap */}
      <section className="space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="text-[15px] font-semibold text-notion-ink">
              近 20 周输入热力图
            </h2>
            <p className="text-[13px] text-notion-muted tabular-nums mt-0.5 min-h-[20px]">
              {hoveredHeatCell ? (
                <>
                  <span className="font-mono text-notion-ink">
                    {hoveredHeatCell.date}
                  </span>
                  {" · "}
                  <span className="text-notion-ink font-medium">
                    {formatInt(hoveredHeatCell.chars)} 字
                  </span>
                  {" · "}
                  {formatInt(hoveredHeatCell.recordings)} 次录音
                  {hoveredHeatCell.audioDurationMs > 0
                    ? ` · ${formatDurationCompact(hoveredHeatCell.audioDurationMs)}`
                    : ""}
                </>
              ) : (
                "悬停任意日期方块查看当日输入详情"
              )}
            </p>
          </div>

          <div className="flex items-center gap-1.5 text-[12px] text-notion-muted">
            <span>少</span>
            {HEATMAP_COLORS.map((hex, idx) => (
              <span
                key={idx}
                className="w-3 h-3 rounded-[2.5px] inline-block"
                style={{ backgroundColor: hex }}
              />
            ))}
            <span>多</span>
          </div>
        </div>

        <div className="rounded-lg border border-notion-border bg-white p-5 flex flex-col lg:flex-row lg:items-center justify-between gap-6">
          <div className="overflow-x-auto">
            <svg
              width={svgW}
              height={svgH}
              viewBox={`0 0 ${svgW} ${svgH}`}
              className="block max-w-full h-auto"
              role="img"
              aria-label="近 20 周每日输入贡献热力图"
            >
              {/* Month Labels */}
              {monthLabels.map((m) => (
                <text
                  key={`${m.col}-${m.label}`}
                  x={leftLabelW + m.col * (cellSize + cellGap)}
                  y={12}
                  fill="#787774"
                  fontSize="11"
                >
                  {m.label}
                </text>
              ))}

              {/* Weekday labels (Mon, Wed, Fri) */}
              {[
                { row: 0, text: "一" },
                { row: 2, text: "三" },
                { row: 4, text: "五" },
              ].map((w) => (
                <text
                  key={w.row}
                  x={0}
                  y={topLabelH + w.row * (cellSize + cellGap) + 11.5}
                  fill="#9B9A97"
                  fontSize="11"
                >
                  {w.text}
                </text>
              ))}

              {/* Day Squares */}
              {heatmapCells.map((cell) => {
                if (cell.isFuture) return null;
                const x = leftLabelW + cell.col * (cellSize + cellGap);
                const y = topLabelH + cell.row * (cellSize + cellGap);
                const isHovered = hoveredHeatCell?.date === cell.date;
                return (
                  <rect
                    key={cell.date}
                    x={x}
                    y={y}
                    width={cellSize}
                    height={cellSize}
                    rx={3}
                    fill={HEATMAP_COLORS[cell.level]}
                    stroke={isHovered ? "#37352F" : "transparent"}
                    strokeWidth={isHovered ? 1.4 : 0}
                    className="cursor-pointer transition-opacity duration-150"
                    onMouseEnter={() => setHoveredHeatCell(cell)}
                    onMouseLeave={() => setHoveredHeatCell(null)}
                  >
                    <title>
                      {cell.date}: {formatInt(cell.chars)} 字 /{" "}
                      {cell.recordings} 次
                    </title>
                  </rect>
                );
              })}
            </svg>
          </div>

          <div className="lg:w-[210px] shrink-0 lg:border-l border-t lg:border-t-0 border-notion-border lg:pl-5 pt-4 lg:pt-0 grid grid-cols-3 lg:grid-cols-1 gap-3 text-[13px]">
            <div>
              <div className="text-[12px] text-notion-muted">近 20 周活跃天数</div>
              <div className="font-mono tabular-nums text-[16px] font-semibold text-notion-ink mt-0.5">
                {heatmapSummary.activeDays} 天
              </div>
            </div>
            <div>
              <div className="text-[12px] text-notion-muted">期间累计输入</div>
              <div className="font-mono tabular-nums text-[16px] font-semibold text-notion-ink mt-0.5">
                {formatInt(heatmapSummary.totalWindowChars)} 字
              </div>
            </div>
            <div>
              <div className="text-[12px] text-notion-muted">单日最高记录</div>
              <div className="font-mono tabular-nums text-[15px] font-semibold text-notion-ink mt-0.5">
                {heatmapSummary.peakCell
                  ? `${formatInt(heatmapSummary.peakCell.chars)} 字`
                  : "0 字"}
              </div>
              {heatmapSummary.peakCell && (
                <div className="font-mono text-[11px] text-notion-subtle">
                  {heatmapSummary.peakCell.date}
                </div>
              )}
            </div>
          </div>
        </div>
      </section>

      {/* Trend Chart + Top Target Apps */}
      <section className="grid grid-cols-1 lg:grid-cols-12 gap-8">
        {/* Daily Words Bar Chart */}
        <div className="lg:col-span-7 space-y-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 className="text-[15px] font-semibold text-notion-ink">
                每日字数趋势
              </h2>
              <p className="text-[13px] text-notion-muted tabular-nums mt-0.5">
                {hoveredBarPoint ? (
                  <>
                    <span className="font-mono text-notion-ink">
                      {hoveredBarPoint.date}
                    </span>
                    {" · "}
                    <span className="text-notion-ink font-medium">
                      {formatInt(hoveredBarPoint.chars)} 字
                    </span>
                    {" · "}
                    {hoveredBarPoint.recordings} 次录音
                  </>
                ) : (
                  <>
                    期间共{" "}
                    <span className="text-notion-ink font-medium">
                      {formatInt(trendData.totalChars)}
                    </span>{" "}
                    字 · 日均 {formatInt(trendData.avgChars)} 字
                  </>
                )}
              </p>
            </div>

            <SegmentedControl
              size="sm"
              ariaLabel="趋势时间范围"
              value={trendRange}
              onChange={setTrendRange}
              options={[
                { value: "14", label: "近 14 天" },
                { value: "30", label: "近 30 天" },
              ]}
            />
          </div>

          <div className="rounded-lg border border-notion-border bg-white p-4">
            <svg
              viewBox={`0 0 ${chartW} ${chartH}`}
              className="w-full h-auto block"
              role="img"
              aria-label="每日字数趋势柱状图"
            >
              {/* Horizontal grid lines */}
              {[0, 0.5, 1].map((ratio) => {
                const y = padTop + plotH * (1 - ratio);
                const val = Math.round(trendData.maxChars * ratio);
                return (
                  <g key={ratio}>
                    <line
                      x1={padLeft}
                      y1={y}
                      x2={chartW - padRight}
                      y2={y}
                      stroke="#EFEFED"
                      strokeDasharray={ratio === 0 ? undefined : "3 3"}
                    />
                    <text
                      x={padLeft - 6}
                      y={y + 3.5}
                      textAnchor="end"
                      fill="#9B9A97"
                      fontSize="10"
                    >
                      {val >= 1000 ? `${(val / 1000).toFixed(1)}k` : val}
                    </text>
                  </g>
                );
              })}

              {/* Bars */}
              {trendData.points.map((pt, idx) => {
                const slotW = plotW / trendData.points.length;
                const barW = Math.max(
                  5,
                  Math.min(20, slotW * (trendRange === "14" ? 0.56 : 0.62))
                );
                const x = padLeft + idx * slotW + (slotW - barW) / 2;
                const h =
                  pt.chars > 0
                    ? Math.max(3, (pt.chars / trendData.maxChars) * plotH)
                    : 1;
                const y = padTop + plotH - h;
                const isHovered = hoveredBarDate === pt.date;
                const fill = isHovered
                  ? "#2383E2"
                  : pt.isToday
                  ? "#0F7B6C"
                  : pt.chars > 0
                  ? "#C7D8E8"
                  : "#EFEFED";

                const showXLabel =
                  trendRange === "14"
                    ? idx === 0 || idx === 3 || idx === 6 || idx === 9 || idx === 13
                    : idx === 0 || idx === 7 || idx === 14 || idx === 21 || idx === 29;

                return (
                  <g
                    key={pt.date}
                    onMouseEnter={() => setHoveredBarDate(pt.date)}
                    onMouseLeave={() => setHoveredBarDate(null)}
                    className="cursor-pointer"
                  >
                    {/* Transparent hover hit target */}
                    <rect
                      x={padLeft + idx * slotW}
                      y={padTop}
                      width={slotW}
                      height={plotH}
                      fill="transparent"
                    />
                    <rect
                      x={x}
                      y={y}
                      width={barW}
                      height={h}
                      rx={2}
                      fill={fill}
                      className="transition-colors duration-150"
                    />
                    {showXLabel && (
                      <text
                        x={padLeft + idx * slotW + slotW / 2}
                        y={chartH - 6}
                        textAnchor="middle"
                        fill="#787774"
                        fontSize="10"
                      >
                        {pt.shortDate}
                      </text>
                    )}
                  </g>
                );
              })}
            </svg>
          </div>
        </div>

        {/* Top Target Apps Breakdown */}
        <div className="lg:col-span-5 space-y-3">
          <div className="flex items-center justify-between">
            <div>
              <h2 className="text-[15px] font-semibold text-notion-ink">
                常用目标应用
              </h2>
              <p className="text-[13px] text-notion-muted mt-0.5">
                按上屏字数排序（Top 6）
              </p>
            </div>
          </div>

          <div className="rounded-lg border border-notion-border bg-white p-4">
            {topApps.length === 0 ? (
              <div className="py-10 text-center text-[13px] text-notion-muted">
                暂无应用分布数据，完成一次语音输入后自动统计
              </div>
            ) : (
              <div className="space-y-3.5">
                {topApps.map((item, idx) => (
                  <div key={item.app} className="space-y-1.5">
                    <div className="flex items-baseline justify-between gap-2 text-[13px]">
                      <div className="min-w-0 flex items-baseline gap-1.5" title={item.app}>
                        <span className="font-medium text-notion-ink shrink-0">
                          {getAppFriendlyName(item.app)}
                        </span>
                        {getAppFriendlyName(item.app).toLowerCase() !==
                          item.app.toLowerCase() && (
                          <span className="font-mono text-[11px] text-notion-subtle truncate">
                            {item.app}
                          </span>
                        )}
                      </div>
                      <span className="font-mono tabular-nums text-[12px] text-notion-muted shrink-0">
                        {formatInt(item.chars)} 字 · {item.sharePct}%
                      </span>
                    </div>
                    <div className="h-1.5 w-full rounded-full bg-notion-hover overflow-hidden">
                      <div
                        className="h-full rounded-full transition-[width] duration-200"
                        style={{
                          width: `${item.barPct}%`,
                          backgroundColor:
                            idx === 0
                              ? "#37352F"
                              : idx === 1
                              ? "#5C5A54"
                              : "#A5A39E",
                        }}
                      />
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        </div>
      </section>

      {/* Engine Performance & Cost Breakdown Table */}
      <section className="space-y-3">
        <div>
          <h2 className="text-[15px] font-semibold text-notion-ink">
            模型消耗明细
          </h2>
          <p className="text-[13px] text-notion-muted mt-0.5">
            按模型统计平均延迟、P95 延迟、Token 缓存命中及本地估算费用
          </p>
        </div>

        {(stats?.learning_calls ?? 0) > 0 && stats && (
          <div className="rounded-lg border border-notion-border bg-notion-sidebar/60 px-4 py-3 flex flex-wrap items-center justify-between gap-3 text-[13px]">
            <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
              <span className="inline-flex items-center gap-1.5 font-medium text-notion-ink">
                <span className="rounded px-1.5 py-0.5 text-[11px] font-medium bg-[#FDF3E7] text-[#B45B07]">
                  学习
                </span>
                <span>粘贴后自动学习独立消耗</span>
              </span>
              <span className="font-mono tabular-nums text-[12px] text-notion-muted">
                调用 {formatInt(stats.learning_calls)} 次 · 沉淀{" "}
                <span className="text-notion-ink">
                  {formatInt(stats.learning_rules_learned)}
                </span>{" "}
                条纠错 /{" "}
                <span className="text-notion-ink">
                  {formatInt(stats.learning_words_learned)}
                </span>{" "}
                个新词
              </span>
            </div>

            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono tabular-nums text-[12px] text-notion-muted">
              <span>入 {formatTokensCompact(stats.learning_input_tokens)}</span>
              {stats.learning_cached_tokens > 0 && (
                <span className="text-notion-green">
                  缓 {formatTokensCompact(stats.learning_cached_tokens)}
                </span>
              )}
              <span>出 {formatTokensCompact(stats.learning_output_tokens)}</span>
              <span className="text-notion-ink font-medium">
                {learningDualCost.cny} ({learningDualCost.usd})
              </span>
            </div>
          </div>
        )}

        <div className="rounded-lg border border-notion-border bg-white overflow-x-auto">
          {modelRows.length === 0 ? (
            <div className="py-10 text-center text-[13px] text-notion-muted">
              暂无模型调用记录
            </div>
          ) : (
            <table className="w-full text-left border-collapse text-[13px]">
              <thead>
                <tr className="border-b border-notion-border bg-notion-sidebar/70 text-notion-muted font-medium">
                  <th className="py-2.5 px-4 font-medium">模型</th>
                  <th className="py-2.5 px-3 font-medium">类型</th>
                  <th className="py-2.5 px-3 font-medium text-right">调用</th>
                  <th className="py-2.5 px-3 font-medium text-right">平均延迟</th>
                  <th className="py-2.5 px-3 font-medium text-right">P95 延迟</th>
                  <th className="py-2.5 px-3 font-medium">用量明细</th>
                  <th className="py-2.5 px-4 font-medium text-right">估算花费</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-notion-border">
                {modelRows.map((m) => (
                  <ModelPerfRow
                    key={`${m.kind}:${m.provider}:${m.model}`}
                    stat={m}
                    usdToCny={usdToCny}
                  />
                ))}
              </tbody>
            </table>
          )}
        </div>
      </section>
    </div>
  );
}

function MetricCell({
  label,
  value,
  unit,
  sub,
  className = "",
}: {
  label: string;
  value: string;
  unit?: string;
  sub: string;
  className?: string;
}) {
  return (
    <div className={`px-5 py-4 space-y-1 ${className}`}>
      <div className="text-[13px] text-notion-muted">{label}</div>
      <div className="flex items-baseline gap-1 tabular-nums">
        <span className="text-[22px] font-semibold tracking-[-0.02em] text-notion-ink leading-tight">
          {value}
        </span>
        {unit && (
          <span className="text-[13px] text-notion-muted font-normal">
            {unit}
          </span>
        )}
      </div>
      <div className="text-[12px] text-notion-subtle tabular-nums">{sub}</div>
    </div>
  );
}

function ModelPerfRow({
  stat,
  usdToCny,
}: {
  stat: ModelStat;
  usdToCny: number;
}) {
  const avgMs = computeModelAvgLatency(stat);
  const p95Ms = computeModelP95Latency(stat);
  const cost = formatDualCost(stat.estimated_cost_cny, usdToCny);
  const isAsr = stat.kind === "asr";
  const isLearning = stat.kind === "learning";

  const kindClass = isAsr
    ? "bg-[#EDF5FC] text-notion-blue"
    : isLearning
    ? "bg-[#FDF3E7] text-[#B45B07]"
    : "bg-[#EDF7F5] text-notion-green";
  const kindLabel = isAsr ? "ASR" : isLearning ? "学习" : "LLM";

  return (
    <tr className="hover:bg-notion-sidebar/50 transition-colors duration-150">
      <td className="py-3 px-4">
        <div className="font-mono text-[13px] text-notion-ink font-medium">
          {stat.model}
        </div>
        <div className="text-[12px] text-notion-subtle">{stat.provider}</div>
      </td>
      <td className="py-3 px-3">
        <span
          className={`inline-flex items-center rounded px-1.5 py-0.5 text-[11px] font-mono font-medium ${kindClass}`}
        >
          {kindLabel}
        </span>
      </td>
      <td className="py-3 px-3 text-right font-mono tabular-nums text-notion-ink">
        {formatInt(stat.calls)}
      </td>
      <td className="py-3 px-3 text-right font-mono tabular-nums text-notion-ink">
        {avgMs}ms
      </td>
      <td className="py-3 px-3 text-right font-mono tabular-nums text-notion-muted">
        {p95Ms}ms
      </td>
      <td className="py-3 px-3 text-[12px] font-mono tabular-nums text-notion-muted">
        {isAsr && <div>音频 {formatDurationCompact(stat.audio_duration_ms)}</div>}
        {isAsr && stat.asr_billed_seconds != null && (
          <div>计费 {formatInt(stat.asr_billed_seconds)} 秒</div>
        )}
        {(!isAsr || stat.input_tokens > 0 || stat.output_tokens > 0) && (
          <div className="flex flex-wrap gap-x-2.5 gap-y-0.5">
            <span>入 {formatTokensCompact(stat.input_tokens)}</span>
            {stat.cached_tokens > 0 && (
              <span className="text-notion-green">
                缓 {formatTokensCompact(stat.cached_tokens)}
              </span>
            )}
            <span>出 {formatTokensCompact(stat.output_tokens)}</span>
            {stat.reasoning_tokens > 0 && (
              <span>推 {formatTokensCompact(stat.reasoning_tokens)}</span>
            )}
          </div>
        )}
        {!!stat.missing_asr_usage && (
          <div className="text-notion-amber">{stat.missing_asr_usage} 次未返回用量</div>
        )}
      </td>
      <td className="py-3 px-4 text-right font-mono tabular-nums">
        {stat.missing_asr_usage && stat.missing_asr_usage === stat.calls ? "未计入" : (
          <>
            <div className="text-notion-ink font-medium">{cost.cny}</div>
            <div className="text-[11px] text-notion-subtle">{cost.usd}</div>
          </>
        )}
      </td>
    </tr>
  );
}
