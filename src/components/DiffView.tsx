import { AlertTriangle, RotateCcw } from "lucide-react";
import { useMemo } from "react";
import type { LlmUsage } from "../types/tosay";
import { computeTextDiff, summarizeDiffStats } from "../lib/diff";
import { formatTokensCompact } from "../lib/format";

interface DiffViewProps {
  rawText: string;
  finalText: string;
  polished?: boolean;
  fallbackReason?: string | null;
  asrFallbackNote?: string | null;
  llmModel?: string | null;
  llmLatencyMs?: number | null;
  llmUsage?: LlmUsage | null;
  compact?: boolean;
}

export function DiffView({
  rawText,
  finalText,
  polished = true,
  fallbackReason = null,
  asrFallbackNote = null,
  llmModel = null,
  llmLatencyMs = null,
  llmUsage = null,
  compact = false,
}: DiffViewProps) {
  const segments = useMemo(
    () => computeTextDiff(rawText, finalText),
    [rawText, finalText]
  );
  const stats = useMemo(() => summarizeDiffStats(segments), [segments]);

  return (
    <div
      className={`rounded-md border border-notion-border bg-notion-sidebar/60 ${
        compact ? "p-3" : "p-4"
      } space-y-3`}
    >
      {asrFallbackNote && (
        <div className="flex items-start gap-2 rounded-md bg-[#F2F8FE] border border-[#CFE3F8] px-3 py-2 text-[13px] text-[#1D68B8]">
          <RotateCcw className="w-4 h-4 shrink-0 mt-0.5 text-notion-blue" />
          <span>{asrFallbackNote}</span>
        </div>
      )}

      {fallbackReason && (
        <div className="flex items-start gap-2 rounded-md bg-[#FDF3E7] border border-[#F3D9B8] px-3 py-2 text-[13px] text-[#9A4E04]">
          <AlertTriangle className="w-4 h-4 shrink-0 mt-0.5 text-notion-amber" />
          <span>{fallbackReason}</span>
        </div>
      )}

      {/* Unified inline char/word diff */}
      <div className="space-y-1.5">
        <div className="flex flex-wrap items-center justify-between gap-2 text-[13px] text-notion-muted">
          <span className="font-medium text-notion-ink">
            润色前后对照
          </span>
          <div className="flex items-center gap-3 tabular-nums text-[12px]">
            {stats.changed ? (
              <>
                {stats.removedChars > 0 && (
                  <span className="text-[#B83232]">
                    删减 {stats.removedChars} 字
                  </span>
                )}
                {stats.addedChars > 0 && (
                  <span className="text-notion-green">
                    调整 {stats.addedChars} 字
                  </span>
                )}
              </>
            ) : (
              <span>
                {polished ? "原文已干净，无需改写" : "未经 LLM 润色（原文直出）"}
              </span>
            )}
          </div>
        </div>

        <div className="rounded-md border border-notion-border bg-white px-3.5 py-2.5 text-[14px] leading-relaxed text-notion-ink break-words">
          {segments.length === 0 ? (
            <span className="text-notion-subtle">（空文本）</span>
          ) : (
            segments.map((seg, idx) => {
              if (seg.op === "delete") {
                return (
                  <del
                    key={idx}
                    className="mx-[1px] rounded-[3px] bg-[#FCEAEA] px-1 py-[1px] text-[#B83232] line-through decoration-[#D96B6B]"
                  >
                    {seg.text}
                  </del>
                );
              }
              if (seg.op === "insert") {
                return (
                  <ins
                    key={idx}
                    className="mx-[1px] rounded-[3px] bg-[#E8F5F2] px-1 py-[1px] text-notion-green no-underline font-medium"
                  >
                    {seg.text}
                  </ins>
                );
              }
              return <span key={idx}>{seg.text}</span>;
            })
          )}
        </div>
      </div>

      {/* Side-by-side raw text reference when text changed */}
      {stats.changed && (
        <div className="grid grid-cols-1 md:grid-cols-2 gap-3 text-[13px]">
          <div className="space-y-1">
            <div className="text-notion-muted">ASR 原文</div>
            <div className="rounded-md bg-white/80 border border-notion-border px-3 py-2 text-notion-muted leading-relaxed break-words">
              {rawText}
            </div>
          </div>
          <div className="space-y-1">
            <div className="text-notion-muted">最终上屏文本</div>
            <div className="rounded-md bg-white border border-notion-border px-3 py-2 text-notion-ink leading-relaxed break-words">
              {finalText}
            </div>
          </div>
        </div>
      )}

      {/* Token usage & latency bar */}
      {(llmModel || llmUsage || llmLatencyMs !== null) && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 pt-1 border-t border-notion-border/80 text-[12px] text-notion-muted font-mono tabular-nums">
          {llmModel && <span>模型: {llmModel}</span>}
          {llmLatencyMs !== null && <span>耗时: {llmLatencyMs}ms</span>}
          {llmUsage && (
            <>
              <span>输入 {formatTokensCompact(llmUsage.input)}</span>
              {llmUsage.cached > 0 && (
                <span className="text-notion-green">
                  缓存命中 {formatTokensCompact(llmUsage.cached)}
                </span>
              )}
              <span>输出 {formatTokensCompact(llmUsage.output)}</span>
              {llmUsage.reasoning > 0 && (
                <span>推理 {formatTokensCompact(llmUsage.reasoning)}</span>
              )}
            </>
          )}
        </div>
      )}
    </div>
  );
}
