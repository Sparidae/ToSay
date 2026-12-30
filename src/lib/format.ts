import type { AsrProviderKind, DaemonPhase, ModelStat } from "../types/tosay";

export function formatInt(value: number): string {
  return Math.round(value).toLocaleString("zh-CN");
}

export function formatDurationCompact(ms: number): string {
  if (ms <= 0) return "0 秒";
  const totalSeconds = Math.round(ms / 1000);
  if (totalSeconds < 60) {
    return `${(ms / 1000).toFixed(1)} 秒`;
  }
  const totalMinutes = Math.floor(totalSeconds / 60);
  if (totalMinutes < 60) {
    const remSec = totalSeconds % 60;
    return remSec > 0 ? `${totalMinutes} 分 ${remSec} 秒` : `${totalMinutes} 分钟`;
  }
  const hours = Math.floor(totalMinutes / 60);
  const remMin = totalMinutes % 60;
  return remMin > 0 ? `${hours} 小时 ${remMin} 分` : `${hours} 小时`;
}

export function formatAudioSeconds(ms: number): string {
  if (ms < 1000) return `${ms}ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

export function formatSavedTime(
  totalChars: number,
  totalAudioMs: number,
  typingSpeedCpm: number
): string {
  const baseline = typingSpeedCpm > 0 ? typingSpeedCpm : 60;
  const typingMinutes = totalChars / baseline;
  const speakingMinutes = totalAudioMs / 60_000;
  const savedMinutes = Math.max(0, typingMinutes - speakingMinutes);

  if (savedMinutes < 1) {
    return "< 1 分钟";
  }
  if (savedMinutes < 60) {
    return `${Math.round(savedMinutes)} 分钟`;
  }
  const hours = Math.floor(savedMinutes / 60);
  const mins = Math.round(savedMinutes % 60);
  if (hours >= 24) {
    return `${(savedMinutes / 60).toFixed(1)} 小时`;
  }
  return mins > 0 ? `${hours} 小时 ${mins} 分` : `${hours} 小时`;
}

export function computeAverageCpm(
  totalChars: number,
  totalAudioMs: number
): number {
  if (totalAudioMs <= 0 || totalChars <= 0) return 0;
  return Math.round((totalChars / totalAudioMs) * 60_000);
}

export function formatCost(
  costCny: number,
  currency: string,
  usdToCny: number
): string {
  const isUsd = currency.toUpperCase() === "USD";
  const rate = usdToCny > 0 ? usdToCny : 7.25;
  const value = isUsd ? costCny / rate : costCny;
  const symbol = isUsd ? "$" : "¥";
  if (value === 0) return `${symbol}0.00`;
  if (value < 0.01) return `${symbol}${value.toFixed(4)}`;
  if (value < 10) return `${symbol}${value.toFixed(3)}`;
  return `${symbol}${value.toFixed(2)}`;
}

export function formatDualCost(costCny: number, usdToCny: number): {
  cny: string;
  usd: string;
} {
  return {
    cny: formatCost(costCny, "CNY", usdToCny),
    usd: formatCost(costCny, "USD", usdToCny),
  };
}

export function computeModelAvgLatency(stat: ModelStat): number {
  if (stat.calls === 0) return 0;
  return Math.round(stat.total_latency_ms / stat.calls);
}

export function computeModelP95Latency(stat: ModelStat): number {
  if (!stat.recent_latencies_ms || stat.recent_latencies_ms.length === 0) {
    return computeModelAvgLatency(stat);
  }
  const sorted = [...stat.recent_latencies_ms].sort((a, b) => a - b);
  const idx = Math.min(
    sorted.length - 1,
    Math.max(0, Math.ceil(sorted.length * 0.95) - 1)
  );
  return Math.round(sorted[idx]);
}

export function formatTokensCompact(count: number): string {
  if (count >= 1_000_000) return `${(count / 1_000_000).toFixed(2)}M`;
  if (count >= 10_000) return `${(count / 1_000).toFixed(1)}k`;
  return count.toLocaleString("zh-CN");
}

export function formatTimestamp(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;

  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  const time = `${pad(date.getHours())}:${pad(date.getMinutes())}`;

  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  if (sameDay) return `今天 ${time}`;

  const yesterday = new Date(now);
  yesterday.setDate(now.getDate() - 1);
  const isYesterday =
    date.getFullYear() === yesterday.getFullYear() &&
    date.getMonth() === yesterday.getMonth() &&
    date.getDate() === yesterday.getDate();
  if (isYesterday) return `昨天 ${time}`;

  if (date.getFullYear() === now.getFullYear()) {
    return `${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${time}`;
  }
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(
    date.getDate()
  )} ${time}`;
}

export function getAsrProviderLabel(provider: AsrProviderKind): string {
  switch (provider) {
    case "aliyun_realtime":
      return "阿里云百炼 · 实时";
    case "aliyun_batch":
      return "阿里云百炼 · 批式";
    case "deepseek_asr":
      return "DeepSeek ASR";
    case "openai_compat":
      return "OpenAI 兼容";
    case "tinyasr":
      return "TinyASR · 本地中文";
  }
}

export function getAsrProviderShort(provider: AsrProviderKind): string {
  switch (provider) {
    case "aliyun_realtime":
      return "百炼实时";
    case "aliyun_batch":
      return "百炼批式";
    case "deepseek_asr":
      return "DeepSeek";
    case "openai_compat":
      return "OpenAI 兼容";
    case "tinyasr":
      return "TinyASR";
  }
}

export function getPhaseLabel(phase: DaemonPhase): string {
  switch (phase) {
    case "idle":
      return "待命";
    case "recording":
      return "录音中";
    case "transcribing":
      return "识别中";
    case "polishing":
      return "去 Slop 中";
    case "injecting":
      return "上屏中";
    case "error":
      return "异常";
  }
}

export function getAppFriendlyName(exeName: string): string {
  const lower = exeName.toLowerCase();
  const map: Record<string, string> = {
    "antigravity.exe": "Antigravity",
    "windowsterminal.exe": "Windows Terminal",
    "weixin.exe": "微信",
    "wechat.exe": "微信",
    "code.exe": "VS Code",
    "cursor.exe": "Cursor",
    "chrome.exe": "Chrome",
    "msedge.exe": "Edge",
    "notion.exe": "Notion",
    "obsidian.exe": "Obsidian",
    "feishu.exe": "飞书",
    "lark.exe": "飞书",
    "slack.exe": "Slack",
    "pwsh.exe": "PowerShell",
  };
  return map[lower] ?? exeName;
}

export function toLocalDateKey(date: Date): string {
  const y = date.getFullYear();
  const m = String(date.getMonth() + 1).padStart(2, "0");
  const d = String(date.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

export const DEEPSEEK_LLM_BASE_URL = "https://api.deepseek.com/v1";

export const DEEPSEEK_LLM_MODELS = [
  "deepseek-flash",
  "deepseek-chat",
  "deepseek-v4-flash",
] as const;
