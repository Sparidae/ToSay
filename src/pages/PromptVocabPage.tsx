import {
  ArrowRight,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  FileText,
  Play,
  Plus,
  RotateCcw,
  Save,
  Search,
  ShieldBan,
  Trash2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type {
  CorrectionApplyMode,
  CorrectionRule,
  PendingVocabularyWord,
  PlaygroundResult,
  SuppressedCorrection,
  SuppressedVocabularyWord,
  VocabHitEntry,
} from "../types/tosay";
import { api } from "../lib/api";
import { formatInt, formatTimestamp } from "../lib/format";
import { DiffView } from "../components/DiffView";
import {
  NotionTabButton,
  SegmentedControl,
  ToggleSwitch,
} from "../components/NotionControls";

interface PromptVocabPageProps {
  refreshToken: number;
  liveCorrections: CorrectionRule[] | null;
  liveSuppressed: SuppressedCorrection[] | null;
  liveVocabulary: string[] | null;
  livePendingVocabulary: PendingVocabularyWord[] | null;
  liveSuppressedVocabulary: SuppressedVocabularyWord[] | null;
  vocabularyHits: Record<string, VocabHitEntry>;
  onNotify: (kind: "success" | "error" | "info", text: string) => void;
}

type PromptTab = "prompt" | "corrections" | "vocabulary";
type CorrectionFilter =
  | "all"
  | "active"
  | "candidate"
  | "soft_hint"
  | "hard_replace";
type VocabSortMode = "hits" | "recent" | "original";

function formatSuppressReason(reason: string): string {
  switch (reason) {
    case "undo":
      return "手动撤销";
    case "auto_disabled":
      return "误伤自动禁用";
    case "user_rejected":
      return "手动忽略";
    case "user_deleted":
      return "手动删除";
    default:
      return reason || "已抑制";
  }
}

function getInitialShowSuppressed(): boolean {
  if (typeof window === "undefined") return false;
  return new URLSearchParams(window.location.search).get("suppressed") === "1";
}

const DEFAULT_PLAYGROUND_SAMPLE =
  "呃那个那个，这个 Rust 的 async 生命周期到底怎么搞啊！我用 tokio::spawn 跑这个闭包……不对，用 tokio::task::spawn_local 跑它还是报错，简直离谱，帮我看一下是不是 Send trait 没满足呀？";

function getInitialTab(): PromptTab {
  if (typeof window === "undefined") return "prompt";
  const tab = new URLSearchParams(window.location.search).get("tab");
  if (tab === "corrections" || tab === "vocabulary" || tab === "prompt") {
    return tab;
  }
  return "prompt";
}

export function PromptVocabPage({
  refreshToken,
  liveCorrections,
  liveSuppressed,
  liveVocabulary,
  livePendingVocabulary,
  liveSuppressedVocabulary,
  vocabularyHits,
  onNotify,
}: PromptVocabPageProps) {
  const [activeTab, setActiveTab] = useState<PromptTab>(getInitialTab);

  // Prompt state
  const [savedPrompt, setSavedPrompt] = useState("");
  const [draftPrompt, setDraftPrompt] = useState("");
  const [loadingPrompt, setLoadingPrompt] = useState(true);
  const [savingPrompt, setSavingPrompt] = useState(false);

  // Playground state
  const [sampleText, setSampleText] = useState(DEFAULT_PLAYGROUND_SAMPLE);
  const [runningPlayground, setRunningPlayground] = useState(false);
  const [playgroundResult, setPlaygroundResult] =
    useState<PlaygroundResult | null>(null);
  const [copiedPlayground, setCopiedPlayground] = useState(false);

  // Corrections state
  const [rules, setRules] = useState<CorrectionRule[]>([]);
  const [suppressed, setSuppressed] = useState<SuppressedCorrection[]>([]);
  const [showSuppressed, setShowSuppressed] = useState<boolean>(
    getInitialShowSuppressed
  );
  const [wrongInput, setWrongInput] = useState("");
  const [correctInput, setCorrectInput] = useState("");
  const [ctxBeforeInput, setCtxBeforeInput] = useState("");
  const [ctxAfterInput, setCtxAfterInput] = useState("");
  const [newRuleMode, setNewRuleMode] =
    useState<CorrectionApplyMode>("hard_replace");
  const [addingRule, setAddingRule] = useState(false);
  const [ruleSearch, setRuleSearch] = useState("");
  const [ruleFilter, setRuleFilter] = useState<CorrectionFilter>("all");

  // Vocabulary state
  const [words, setWords] = useState<string[]>([]);
  const [pendingWords, setPendingWords] = useState<PendingVocabularyWord[]>([]);
  const [suppressedWords, setSuppressedWords] = useState<
    SuppressedVocabularyWord[]
  >([]);
  const [showSuppressedWords, setShowSuppressedWords] = useState(false);
  const [vocabMode, setVocabMode] = useState<"ranked" | "bulk">("ranked");
  const [vocabSort, setVocabSort] = useState<VocabSortMode>("hits");
  const [newWordInput, setNewWordInput] = useState("");
  const [vocabFilter, setVocabFilter] = useState("");
  const [bulkDraft, setBulkDraft] = useState("");
  const [savingVocab, setSavingVocab] = useState(false);

  const promptEditorRef = useRef<HTMLTextAreaElement>(null);

  const loadAll = useCallback(async () => {
    setLoadingPrompt(true);
    try {
      const [p, v, pv, sv, c, s] = await Promise.all([
        api.getPrompt(),
        api.getVocabulary(),
        api.getPendingVocabulary(),
        api.getSuppressedVocabulary(),
        api.getCorrections(),
        api.getSuppressedCorrections(),
      ]);
      setSavedPrompt(p);
      setDraftPrompt(p);
      setWords(v);
      setBulkDraft(v.join("\n"));
      setPendingWords(pv);
      setSuppressedWords(sv);
      setRules(c);
      setSuppressed(s);
    } catch (err) {
      onNotify("error", `加载规则数据失败：${String(err)}`);
    } finally {
      setLoadingPrompt(false);
    }
  }, [onNotify]);

  useEffect(() => {
    void loadAll();
  }, [loadAll, refreshToken]);

  // Apply live IPC updates from daemon without interrupting editing
  useEffect(() => {
    if (liveCorrections) {
      setRules(liveCorrections);
    }
  }, [liveCorrections]);

  useEffect(() => {
    if (liveSuppressed) {
      setSuppressed(liveSuppressed);
    }
  }, [liveSuppressed]);

  useEffect(() => {
    if (liveVocabulary) {
      setWords(liveVocabulary);
      if (vocabMode === "ranked") {
        setBulkDraft(liveVocabulary.join("\n"));
      }
    }
  }, [liveVocabulary, vocabMode]);

  useEffect(() => {
    if (livePendingVocabulary) {
      setPendingWords(livePendingVocabulary);
    }
  }, [livePendingVocabulary]);

  useEffect(() => {
    if (liveSuppressedVocabulary) {
      setSuppressedWords(liveSuppressedVocabulary);
    }
  }, [liveSuppressedVocabulary]);

  const promptDirty = draftPrompt !== savedPrompt;
  const hasVocabPlaceholder = draftPrompt.includes("{{vocabulary}}");
  const enabledRulesCount = useMemo(
    () => rules.filter((r) => r.status === "active" && r.enabled).length,
    [rules]
  );
  const candidateRulesCount = useMemo(
    () => rules.filter((r) => r.status === "candidate").length,
    [rules]
  );

  const handleSavePrompt = useCallback(async () => {
    setSavingPrompt(true);
    try {
      await api.savePrompt(draftPrompt);
      setSavedPrompt(draftPrompt);
      onNotify("success", "prompt.txt 已保存，后台服务已热重载");
    } catch (err) {
      onNotify("error", `保存提示词失败：${String(err)}`);
    } finally {
      setSavingPrompt(false);
    }
  }, [draftPrompt, onNotify]);

  // Ctrl+S shortcut to save prompt
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        if (activeTab === "prompt" && promptDirty) {
          e.preventDefault();
          void handleSavePrompt();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [activeTab, promptDirty, handleSavePrompt]);

  const handleResetPrompt = async () => {
    setSavingPrompt(true);
    try {
      const def = await api.resetDefaultPrompt();
      setSavedPrompt(def);
      setDraftPrompt(def);
      onNotify("info", "已恢复默认「保情绪去 Slop」提示词");
    } catch (err) {
      onNotify("error", `恢复默认提示词失败：${String(err)}`);
    } finally {
      setSavingPrompt(false);
    }
  };

  const handleInsertPlaceholder = () => {
    const el = promptEditorRef.current;
    const token = "{{vocabulary}}";
    if (!el) {
      setDraftPrompt((prev) => `${prev}\n${token}`);
      return;
    }
    const start = el.selectionStart ?? draftPrompt.length;
    const end = el.selectionEnd ?? draftPrompt.length;
    const next = draftPrompt.slice(0, start) + token + draftPrompt.slice(end);
    setDraftPrompt(next);
    requestAnimationFrame(() => {
      el.focus();
      el.setSelectionRange(start + token.length, start + token.length);
    });
  };

  const handleRunPlayground = async () => {
    const trimmed = sampleText.trim();
    if (!trimmed) {
      onNotify("info", "请先输入一句测试语音原文");
      return;
    }
    setRunningPlayground(true);
    try {
      const res = await api.testPolish({
        rawText: trimmed,
        promptOverride: draftPrompt,
      });
      setPlaygroundResult(res);
    } catch (err) {
      onNotify("error", `单句试跑失败：${String(err)}`);
    } finally {
      setRunningPlayground(false);
    }
  };

  const handleCopyPlayground = async () => {
    if (!playgroundResult) return;
    try {
      await api.copyText(playgroundResult.polished_text);
      setCopiedPlayground(true);
      onNotify("success", "已复制试跑输出文本");
      setTimeout(() => setCopiedPlayground(false), 1400);
    } catch (err) {
      onNotify("error", `复制失败：${String(err)}`);
    }
  };

  // --- Corrections Handlers ---

  const handleAddRule = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const wrong = wrongInput.trim();
    const correct = correctInput.trim();
    if (!wrong || !correct) {
      onNotify("info", "请填写原词和纠正词");
      return;
    }
    if (wrong === correct) {
      onNotify("info", "原词和纠正词不能相同");
      return;
    }
    setAddingRule(true);
    try {
      await api.addCorrection({
        wrong,
        correct,
        contextBefore: ctxBeforeInput.trim() || null,
        contextAfter: ctxAfterInput.trim() || null,
        applyMode: newRuleMode,
      });
      const [latestRules, latestSuppressed] = await Promise.all([
        api.getCorrections(),
        api.getSuppressedCorrections(),
      ]);
      setRules(latestRules);
      setSuppressed(latestSuppressed);
      setWrongInput("");
      setCorrectInput("");
      setCtxBeforeInput("");
      setCtxAfterInput("");
      onNotify(
        "success",
        `已保存纠错规则（${newRuleMode === "hard_replace" ? "强制替换" : "语义参考"}）：${wrong} → ${correct}`
      );
    } catch (err) {
      onNotify("error", `添加纠错规则失败：${String(err)}`);
    } finally {
      setAddingRule(false);
    }
  };

  const handleToggleRule = async (rule: CorrectionRule, nextEnabled: boolean) => {
    // Optimistic update
    setRules((prev) =>
      prev.map((r) => (r.id === rule.id ? { ...r, enabled: nextEnabled } : r))
    );
    try {
      const updated = await api.toggleCorrection(rule.id, nextEnabled);
      if (updated) {
        setRules((prev) =>
          prev.map((r) => (r.id === rule.id ? updated : r))
        );
      }
    } catch (err) {
      // Revert on failure
      setRules((prev) =>
        prev.map((r) => (r.id === rule.id ? rule : r))
      );
      onNotify("error", `切换规则状态失败：${String(err)}`);
    }
  };

  const handleToggleRuleMode = async (rule: CorrectionRule) => {
    const nextMode: CorrectionApplyMode =
      rule.apply_mode === "hard_replace" ? "soft_hint" : "hard_replace";
    setRules((prev) =>
      prev.map((r) => (r.id === rule.id ? { ...r, apply_mode: nextMode } : r))
    );
    try {
      const updated = await api.setCorrectionMode(rule.id, nextMode);
      if (updated) {
        setRules((prev) =>
          prev.map((r) => (r.id === rule.id ? updated : r))
        );
      }
      onNotify(
        "info",
        nextMode === "hard_replace"
          ? `已切换为强制替换：${rule.wrong} → ${rule.correct}`
          : `已切换为语义参考：${rule.wrong} → ${rule.correct}`
      );
    } catch (err) {
      setRules((prev) =>
        prev.map((r) => (r.id === rule.id ? rule : r))
      );
      onNotify("error", `切换应用模式失败：${String(err)}`);
    }
  };

  const handlePromoteCandidate = async (rule: CorrectionRule) => {
    try {
      const promoted = await api.promoteCorrectionCandidate(rule.id);
      if (promoted) {
        setRules((prev) =>
          prev.map((r) => (r.id === rule.id ? promoted : r))
        );
        onNotify(
          "success",
          `已转正生效（${promoted.apply_mode === "hard_replace" ? "强制替换" : "语义参考"}）：${rule.wrong} → ${rule.correct}`
        );
      }
    } catch (err) {
      onNotify("error", `启用候选规则失败：${String(err)}`);
    }
  };

  const handleDeleteRule = async (rule: CorrectionRule) => {
    try {
      const ok = await api.deleteCorrection(rule.id);
      if (ok) {
        setRules((prev) => prev.filter((r) => r.id !== rule.id));
        if (rule.source === "auto") {
          const latestSuppressed = await api.getSuppressedCorrections();
          setSuppressed(latestSuppressed);
          onNotify(
            "info",
            `已删除并加入抑制黑名单（后续不再自动重学）：${rule.wrong} → ${rule.correct}`
          );
        } else {
          onNotify("info", `已删除规则：${rule.wrong} → ${rule.correct}`);
        }
      }
    } catch (err) {
      onNotify("error", `删除纠错规则失败：${String(err)}`);
    }
  };

  const handleUnsuppress = async (item: SuppressedCorrection) => {
    try {
      const remaining = await api.removeSuppressedCorrection(
        item.wrong,
        item.correct
      );
      setSuppressed(remaining);
      onNotify("info", `已解除抑制：${item.wrong} → ${item.correct}`);
    } catch (err) {
      onNotify("error", `解除抑制失败：${String(err)}`);
    }
  };

  const handleClearSuppressed = async () => {
    try {
      await api.clearSuppressedCorrections();
      setSuppressed([]);
      onNotify("info", "已清空自动学习抑制黑名单");
    } catch (err) {
      onNotify("error", `清空黑名单失败：${String(err)}`);
    }
  };

  const filteredRules = useMemo(() => {
    const q = ruleSearch.trim().toLowerCase();
    return rules.filter((r) => {
      if (ruleFilter === "active" && r.status !== "active") return false;
      if (ruleFilter === "candidate" && r.status !== "candidate") return false;
      if (ruleFilter === "soft_hint" && r.apply_mode !== "soft_hint") {
        return false;
      }
      if (ruleFilter === "hard_replace" && r.apply_mode !== "hard_replace") {
        return false;
      }
      if (!q) return true;
      return (
        r.wrong.toLowerCase().includes(q) ||
        r.correct.toLowerCase().includes(q) ||
        r.context_before.toLowerCase().includes(q) ||
        r.context_after.toLowerCase().includes(q)
      );
    });
  }, [rules, ruleSearch, ruleFilter]);

  // --- Vocabulary Handlers ---

  const persistVocabulary = async (nextList: string[], silent = false) => {
    setSavingVocab(true);
    try {
      const saved = await api.saveVocabulary(nextList);
      setWords(saved);
      setBulkDraft(saved.join("\n"));
      if (!silent) {
        onNotify("success", `热词表已保存（共 ${saved.length} 个词条）`);
      }
    } catch (err) {
      onNotify("error", `保存词表失败：${String(err)}`);
    } finally {
      setSavingVocab(false);
    }
  };

  const handleAddWords = async () => {
    const parts = newWordInput
      .split(/[\n,，]+/)
      .map((s) => s.trim())
      .filter((s) => s && !s.startsWith("#"));
    if (parts.length === 0) return;
    setNewWordInput("");
    await persistVocabulary([...words, ...parts]);
  };

  const handleRemoveWord = async (word: string) => {
    setSavingVocab(true);
    try {
      const saved = await api.deleteVocabularyWord(word);
      setWords(saved);
      setBulkDraft(saved.join("\n"));
      const sup = await api.getSuppressedVocabulary();
      setSuppressedWords(sup);
      onNotify("info", `已删除「${word}」并加入忽略列表，自动学习不会重复添加`);
    } catch (err) {
      onNotify("error", `删除词条失败：${String(err)}`);
    } finally {
      setSavingVocab(false);
    }
  };

  const handleAcceptPendingWord = async (word: string) => {
    try {
      const saved = await api.acceptPendingVocabularyWord(word);
      setWords(saved);
      setBulkDraft(saved.join("\n"));
      setPendingWords((prev) =>
        prev.filter((i) => i.word.toLowerCase() !== word.toLowerCase())
      );
      onNotify("success", `已收录新词「${word}」到个人热词表`);
    } catch (err) {
      onNotify("error", `收录新词失败：${String(err)}`);
    }
  };

  const handleRejectPendingWord = async (word: string) => {
    try {
      const nextPending = await api.rejectPendingVocabularyWord(word);
      setPendingWords(nextPending);
      const sup = await api.getSuppressedVocabulary();
      setSuppressedWords(sup);
      onNotify("info", `已忽略「${word}」，后续自动学习不再推荐`);
    } catch (err) {
      onNotify("error", `忽略新词失败：${String(err)}`);
    }
  };

  const handleUnsuppressWord = async (word: string) => {
    try {
      const next = await api.removeSuppressedVocabularyWord(word);
      setSuppressedWords(next);
      onNotify("info", `已解除对「${word}」的忽略`);
    } catch (err) {
      onNotify("error", `解除忽略失败：${String(err)}`);
    }
  };

  const handleClearSuppressedWords = async () => {
    try {
      await api.clearSuppressedVocabulary();
      setSuppressedWords([]);
      onNotify("info", "已清空新词忽略列表");
    } catch (err) {
      onNotify("error", `清空忽略列表失败：${String(err)}`);
    }
  };

  const handleSaveBulk = async () => {
    const list = bulkDraft.split(/\r?\n/);
    await persistVocabulary(list);
  };

  const rankedVocabulary = useMemo(() => {
    const items = words.map((word, origIndex) => {
      const key = word.trim().toLowerCase();
      const entry = vocabularyHits[key];
      const hits = entry?.hits ?? 0;
      const lastUsedAt = entry?.last_used_at ?? null;
      const lastUsedTs = lastUsedAt ? Date.parse(lastUsedAt) || 0 : 0;
      return { word, origIndex, hits, lastUsedAt, lastUsedTs };
    });

    const sorted = [...items].sort((a, b) => {
      if (vocabSort === "hits") {
        if (b.hits !== a.hits) return b.hits - a.hits;
        if (b.lastUsedTs !== a.lastUsedTs) return b.lastUsedTs - a.lastUsedTs;
        return a.origIndex - b.origIndex;
      }
      if (vocabSort === "recent") {
        if (b.lastUsedTs !== a.lastUsedTs) return b.lastUsedTs - a.lastUsedTs;
        if (b.hits !== a.hits) return b.hits - a.hits;
        return a.origIndex - b.origIndex;
      }
      return a.origIndex - b.origIndex;
    });

    const maxHits = sorted.reduce((m, item) => Math.max(m, item.hits), 0);
    const totalHits = sorted.reduce((acc, item) => acc + item.hits, 0);
    const usedCount = sorted.filter((item) => item.hits > 0).length;

    const withRank = sorted.map((item, idx) => ({
      ...item,
      rank: idx + 1,
      barPct:
        maxHits > 0 && item.hits > 0
          ? Math.max(6, Math.round((item.hits / maxHits) * 100))
          : 0,
    }));

    const q = vocabFilter.trim().toLowerCase();
    const filtered = q
      ? withRank.filter((item) => item.word.toLowerCase().includes(q))
      : withRank;

    return { items: filtered, totalHits, usedCount };
  }, [words, vocabularyHits, vocabSort, vocabFilter]);

  return (
    <div className="space-y-6">
      {/* Header + Clean Notion Underline Tabs */}
      <header className="space-y-4">
        <div className="space-y-1">
          <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-notion-ink leading-tight">
            润色规则
          </h1>
          <p className="text-[14px] text-notion-muted">
            管理明文提示词、上下文纠错规则及个人常用热词
          </p>
        </div>

        <div
          role="tablist"
          aria-label="润色规则分区"
          className="flex items-center gap-6 border-b border-notion-border"
        >
          <NotionTabButton
            active={activeTab === "prompt"}
            onClick={() => setActiveTab("prompt")}
            label="提示词"
            suffix={promptDirty ? "未保存" : undefined}
            suffixTone="amber"
          />
          <NotionTabButton
            active={activeTab === "corrections"}
            onClick={() => setActiveTab("corrections")}
            label="纠错规则"
            suffix={String(rules.length)}
          />
          <NotionTabButton
            active={activeTab === "vocabulary"}
            onClick={() => setActiveTab("vocabulary")}
            label="个人热词"
            suffix={
              pendingWords.length > 0
                ? `${words.length} (+${pendingWords.length})`
                : String(words.length)
            }
            suffixTone={pendingWords.length > 0 ? "blue" : "muted"}
          />
        </div>
      </header>

      {/* ================================================================ */}
      {/* Tab 1: Plain-Text prompt.txt Editor + Live Playground            */}
      {/* ================================================================ */}
      {activeTab === "prompt" && (
        <div className="space-y-8">
          <div className="flex items-start gap-3 rounded-lg border border-notion-border bg-notion-sidebar px-4 py-3 text-[13px] text-notion-ink">
            <FileText className="w-4 h-4 text-notion-muted shrink-0 mt-0.5" />
            <p className="leading-relaxed">
              ToSay 直接读取并热重载本地{" "}
              <code className="font-mono text-[12px] bg-white border border-notion-border rounded px-1 py-0.5">
                prompt.txt
              </code>
              ，<strong>零隐藏风格改写规则、零 StyleProfile 暗箱习惯学习</strong>。上下文纠错规则独立保存在{" "}
              <code className="font-mono text-[12px] bg-white border border-notion-border rounded px-1 py-0.5">
                corrections.json
              </code>
              ，绝不篡改这里的任何一行。
            </p>
          </div>

          <section className="space-y-3">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div>
                <h2 className="text-[15px] font-semibold text-notion-ink flex items-center gap-2">
                  <span>提示词编辑器 (prompt.txt)</span>
                  {promptDirty && (
                    <span className="text-[12px] font-normal text-notion-amber">
                      未保存
                    </span>
                  )}
                </h2>
                <p className="text-[13px] text-notion-muted mt-0.5">
                  使用{" "}
                  <code className="font-mono text-[12px] text-notion-ink">
                    {"{{vocabulary}}"}
                  </code>{" "}
                  占位符可将个人热词表自动注入提示词
                </p>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {!hasVocabPlaceholder && (
                  <button
                    type="button"
                    onClick={handleInsertPlaceholder}
                    className="rounded-md border border-notion-border bg-white px-2.5 py-1.5 text-[12px] font-mono text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
                  >
                    + 插入 {"{{vocabulary}}"}
                  </button>
                )}

                <button
                  type="button"
                  disabled={savingPrompt}
                  onClick={() => void handleResetPrompt()}
                  className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-muted hover:text-notion-ink hover:bg-notion-sidebar disabled:opacity-50 transition-colors duration-150"
                >
                  <RotateCcw className="w-3.5 h-3.5" />
                  <span>恢复默认</span>
                </button>

                <button
                  type="button"
                  disabled={savingPrompt || !promptDirty}
                  onClick={() => void handleSavePrompt()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-notion-ink px-3.5 py-1.5 text-[13px] font-medium text-white hover:bg-[#23221E] disabled:opacity-40 transition-colors duration-150"
                >
                  <Save className="w-3.5 h-3.5" />
                  <span>{savingPrompt ? "保存中…" : "保存 (Ctrl+S)"}</span>
                </button>
              </div>
            </div>

            <div className="rounded-lg border border-notion-border bg-white overflow-hidden focus-within:border-notion-blue focus-within:ring-2 focus-within:ring-notion-blue/15 transition-colors duration-150">
              <textarea
                ref={promptEditorRef}
                value={loadingPrompt ? "正在读取 prompt.txt…" : draftPrompt}
                disabled={loadingPrompt}
                onChange={(e) => setDraftPrompt(e.target.value)}
                rows={13}
                spellCheck={false}
                aria-label="prompt.txt 明文提示词内容"
                className="w-full resize-y bg-white px-4 py-3 font-mono text-[13px] leading-relaxed text-notion-ink focus:outline-none"
              />
              <div className="flex flex-wrap items-center justify-between gap-2 px-4 py-2 border-t border-notion-border bg-notion-sidebar/60 text-[12px] text-notion-muted font-mono tabular-nums">
                <span>
                  {hasVocabPlaceholder
                    ? `已包含 {{vocabulary}} 占位符（${words.length} 个词条 · ${enabledRulesCount} 条启用纠错）`
                    : "未包含 {{vocabulary}} 占位符（热词仅作用于 ASR 引擎）"}
                </span>
                <span>{draftPrompt.length} 字符</span>
              </div>
            </div>
          </section>

          <section className="space-y-3 pt-2 border-t border-notion-border">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div>
                <h2 className="text-[15px] font-semibold text-notion-ink">
                  单句试跑
                </h2>
                <p className="text-[13px] text-notion-muted mt-0.5">
                  直接使用上方当前内容和已启用纠错规则调用 LLM，即时对比润色差异、延迟及 Token 消耗
                </p>
              </div>

              <button
                type="button"
                disabled={runningPlayground}
                onClick={() => void handleRunPlayground()}
                className="inline-flex items-center gap-1.5 rounded-md bg-notion-blue px-3.5 py-1.5 text-[13px] font-medium text-white hover:bg-[#1B6EC2] disabled:opacity-50 transition-colors duration-150"
              >
                <Play className="w-3.5 h-3.5" />
                <span>{runningPlayground ? "试跑中…" : "用当前提示词试跑"}</span>
              </button>
            </div>

            <textarea
              value={sampleText}
              onChange={(e) => setSampleText(e.target.value)}
              rows={3}
              placeholder="输入一句带卡顿、口癖或情绪的口语转写样例…"
              aria-label="单句试跑输入样例"
              className="w-full rounded-lg border border-notion-border bg-white px-4 py-3 text-[14px] leading-relaxed text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15 transition-colors duration-150"
            />

            {playgroundResult && (
              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <span className="text-[13px] font-medium text-notion-ink">
                    试跑对比结果
                  </span>
                  <button
                    type="button"
                    onClick={() => void handleCopyPlayground()}
                    className="inline-flex items-center gap-1 rounded px-2.5 py-1 text-[12px] border border-notion-border bg-white text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
                  >
                    {copiedPlayground ? (
                      <Check className="w-3.5 h-3.5 text-notion-green" />
                    ) : (
                      <Copy className="w-3.5 h-3.5 text-notion-muted" />
                    )}
                    <span>{copiedPlayground ? "已复制" : "复制输出"}</span>
                  </button>
                </div>
                <DiffView
                  rawText={playgroundResult.raw_text}
                  finalText={playgroundResult.polished_text}
                  polished={!playgroundResult.fallback_reason}
                  fallbackReason={playgroundResult.fallback_reason}
                  llmModel={playgroundResult.model}
                  llmLatencyMs={playgroundResult.latency_ms}
                  llmUsage={playgroundResult.usage}
                />
              </div>
            )}
          </section>
        </div>
      )}

      {/* ================================================================ */}
      {/* Tab 2: Contextual Corrections (`corrections.json`)               */}
      {/* ================================================================ */}
      {activeTab === "corrections" && (
        <div className="space-y-6">
          <div className="flex items-start gap-3 rounded-lg border border-notion-border bg-notion-sidebar px-4 py-3 text-[13px] text-notion-ink">
            <FileText className="w-4 h-4 text-notion-muted shrink-0 mt-0.5" />
            <p className="leading-relaxed">
              独立保存在本地{" "}
              <code className="font-mono text-[12px] bg-white border border-notion-border rounded px-1 py-0.5">
                corrections.json
              </code>
              。自动学到的规则默认作为<strong>语义参考</strong>交由润色模型按上下文判断（原词通顺绝不强改），歧义常见词需二次确认后生效；手动规则或切换为
              <strong>强制替换</strong>的规则会在本地做确定性替换（关闭润色也生效）。
            </p>
          </div>

          {/* Quick Add Correction Form */}
          <form
            onSubmit={(e) => void handleAddRule(e)}
            className="rounded-lg border border-notion-border bg-white p-4 space-y-3"
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="text-[14px] font-medium text-notion-ink">
                新增纠错规则
              </div>
              <SegmentedControl<CorrectionApplyMode>
                size="sm"
                ariaLabel="新规则应用模式"
                value={newRuleMode}
                onChange={setNewRuleMode}
                options={[
                  { value: "hard_replace", label: "强制替换" },
                  { value: "soft_hint", label: "语义参考" },
                ]}
              />
            </div>

            <div className="grid grid-cols-1 md:grid-cols-12 gap-2.5 items-center">
              <div className="md:col-span-3">
                <input
                  type="text"
                  value={wrongInput}
                  onChange={(e) => setWrongInput(e.target.value)}
                  placeholder="易错识别词（如：塔里）"
                  aria-label="原词"
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                />
              </div>

              <div className="hidden md:flex md:col-span-1 justify-center text-notion-subtle">
                <ArrowRight className="w-4 h-4" />
              </div>

              <div className="md:col-span-3">
                <input
                  type="text"
                  value={correctInput}
                  onChange={(e) => setCorrectInput(e.target.value)}
                  placeholder="正确写法（如：Tauri）"
                  aria-label="纠正词"
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15"
                />
              </div>

              <div className="md:col-span-2">
                <input
                  type="text"
                  value={ctxBeforeInput}
                  onChange={(e) => setCtxBeforeInput(e.target.value)}
                  placeholder="前文（可选）"
                  aria-label="前文上下文"
                  className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none"
                />
              </div>

              <div className="md:col-span-2">
                <input
                  type="text"
                  value={ctxAfterInput}
                  onChange={(e) => setCtxAfterInput(e.target.value)}
                  placeholder="后文（可选）"
                  aria-label="后文上下文"
                  className="w-full rounded-md border border-notion-border bg-white px-2.5 py-1.5 text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none"
                />
              </div>

              <div className="md:col-span-1 flex justify-end">
                <button
                  type="submit"
                  disabled={
                    addingRule || !wrongInput.trim() || !correctInput.trim()
                  }
                  className="w-full md:w-auto inline-flex items-center justify-center gap-1 rounded-md bg-notion-ink px-3 py-1.5 text-[13px] font-medium text-white hover:bg-[#23221E] disabled:opacity-40 transition-colors duration-150 whitespace-nowrap"
                >
                  <Plus className="w-3.5 h-3.5" />
                  <span>添加</span>
                </button>
              </div>
            </div>
            <p className="text-[12px] text-notion-subtle">
              {newRuleMode === "hard_replace"
                ? "强制替换：本地确定性字符串替换，原文直出也生效；填写前后文可限定触发语境"
                : "语义参考：仅作为润色模型的同音纠错参考，原词本身通顺时绝不强改；填写前后文可提示适用场景"}
            </p>
          </form>

          {/* Search + Filter Pills Bar */}
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-2 flex-1 min-w-[260px]">
              <div className="relative flex-1 min-w-[180px] max-w-[250px]">
                <Search className="w-3.5 h-3.5 text-notion-subtle absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
                <input
                  type="text"
                  value={ruleSearch}
                  onChange={(e) => setRuleSearch(e.target.value)}
                  placeholder="搜索原词、纠正词或上下文…"
                  className="w-full rounded-md border border-notion-border bg-white pl-8 pr-3 py-1.5 text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none"
                />
              </div>

              <div
                role="radiogroup"
                aria-label="筛选纠错规则"
                className="flex flex-wrap items-center gap-1"
              >
                {(
                  [
                    { value: "all", label: "全部" },
                    { value: "active", label: "已生效" },
                    {
                      value: "candidate",
                      label: "待二次确认",
                      badge: candidateRulesCount,
                    },
                    { value: "soft_hint", label: "语义参考" },
                    { value: "hard_replace", label: "强制替换" },
                  ] as Array<{
                    value: CorrectionFilter;
                    label: string;
                    badge?: number;
                  }>
                ).map((opt) => {
                  const selected = ruleFilter === opt.value;
                  return (
                    <button
                      key={opt.value}
                      type="button"
                      role="radio"
                      aria-checked={selected}
                      onClick={() => setRuleFilter(opt.value)}
                      className={`inline-flex items-center gap-1 rounded-md px-2.5 py-1 text-[12px] font-medium border transition-colors duration-150 whitespace-nowrap ${
                        selected
                          ? "bg-notion-ink text-white border-notion-ink"
                          : "bg-white text-notion-muted border-notion-border hover:bg-notion-sidebar hover:text-notion-ink"
                      }`}
                    >
                      <span>{opt.label}</span>
                      {opt.badge !== undefined && opt.badge > 0 && (
                        <span
                          className={`rounded-full px-1.5 py-0 font-mono tabular-nums text-[10px] ${
                            selected
                              ? "bg-white/20 text-white"
                              : "bg-[#FBF3E7] text-notion-amber"
                          }`}
                        >
                          {opt.badge}
                        </span>
                      )}
                    </button>
                  );
                })}
              </div>
            </div>

            <div className="text-[12px] text-notion-muted tabular-nums shrink-0">
              生效{" "}
              <span className="font-mono text-notion-ink font-medium">
                {enabledRulesCount}
              </span>
              {candidateRulesCount > 0 && (
                <>
                  {" "}
                  · 候选{" "}
                  <span className="font-mono text-notion-amber font-medium">
                    {candidateRulesCount}
                  </span>
                </>
              )}{" "}
              / 共 {rules.length} 条
            </div>
          </div>

          {/* Rules Table */}
          <div className="rounded-lg border border-notion-border bg-white overflow-x-auto">
            {filteredRules.length === 0 ? (
              <div className="py-12 text-center space-y-1">
                <div className="text-[14px] font-medium text-notion-ink">
                  {rules.length === 0
                    ? "还没有上下文纠错规则"
                    : "没有符合条件的纠错规则"}
                </div>
                <div className="text-[13px] text-notion-muted">
                  {rules.length === 0
                    ? "可在上方手动添加，或开启「粘贴后自动学习」，当你微调上屏错字时会自动沉淀到这里"
                    : "尝试清空搜索词或切换上方筛选条件"}
                </div>
              </div>
            ) : (
              <table className="w-full text-left border-collapse text-[13px]">
                <thead>
                  <tr className="border-b border-notion-border bg-notion-sidebar/70 text-notion-muted font-medium">
                    <th className="py-2.5 pl-4 pr-2 font-medium w-[126px]">
                      状态
                    </th>
                    <th className="py-2.5 px-3 font-medium">替换规则</th>
                    <th className="py-2.5 px-3 font-medium w-[96px]">模式</th>
                    <th className="py-2.5 px-3 font-medium">上下文语境</th>
                    <th className="py-2.5 px-3 font-medium w-[92px]">来源</th>
                    <th className="py-2.5 px-3 font-medium text-right w-[104px]">
                      更新
                    </th>
                    <th className="py-2.5 pl-2 pr-4 font-medium w-11" />
                  </tr>
                </thead>
                <tbody className="divide-y divide-notion-border">
                  {filteredRules.map((rule) => {
                    const isCandidate = rule.status === "candidate";
                    const isSoftHint = rule.apply_mode === "soft_hint";
                    const hasContext =
                      Boolean(rule.context_before.trim()) ||
                      Boolean(rule.context_after.trim());
                    return (
                      <tr
                        key={rule.id}
                        className={`transition-colors duration-150 ${
                          isCandidate
                            ? "bg-[#FDFBF7] hover:bg-[#FAF6EE]"
                            : rule.enabled
                            ? "hover:bg-notion-sidebar/40"
                            : "opacity-55 hover:bg-notion-sidebar/40"
                        }`}
                      >
                        <td className="py-3 pl-4 pr-2">
                          {isCandidate ? (
                            <div className="flex flex-col items-start gap-1">
                              <button
                                type="button"
                                onClick={() =>
                                  void handlePromoteCandidate(rule)
                                }
                                title="立即转正并启用此候选规则"
                                className="inline-flex items-center rounded border border-[#CFE3F8] bg-[#F4F9FE] px-2 py-0.5 text-[11px] font-medium text-[#1D68B8] hover:bg-[#E7F2FC] transition-colors duration-150 whitespace-nowrap"
                              >
                                立即启用
                              </button>
                              <span className="font-mono tabular-nums text-[10px] text-notion-amber whitespace-nowrap">
                                待二次确认 ({rule.confirmations}/2)
                              </span>
                            </div>
                          ) : (
                            <ToggleSwitch
                              size="sm"
                              checked={rule.enabled}
                              onChange={(next) =>
                                void handleToggleRule(rule, next)
                              }
                              label={`切换纠错规则 ${rule.wrong} 到 ${rule.correct}`}
                            />
                          )}
                        </td>
                        <td className="py-3 px-3">
                          <div className="inline-flex items-center gap-2 font-mono text-[13px] flex-wrap">
                            <span className="rounded bg-[#FCEAEA] px-1.5 py-0.5 text-[#B83232] line-through decoration-[#D96B6B]">
                              {rule.wrong}
                            </span>
                            <ArrowRight className="w-3.5 h-3.5 text-notion-subtle shrink-0" />
                            <span className="rounded bg-[#E8F5F2] px-1.5 py-0.5 text-notion-green font-medium">
                              {rule.correct}
                            </span>
                          </div>
                        </td>
                        <td className="py-3 px-3">
                          <button
                            type="button"
                            onClick={() => void handleToggleRuleMode(rule)}
                            title={
                              isSoftHint
                                ? "仅作 LLM 语境参考，原词通顺绝不强改；点击切换为强制替换"
                                : "本地确定性字符串替换，原文直出也生效；点击切换为语义参考"
                            }
                            className={`inline-flex items-center rounded px-2 py-0.5 text-[11px] font-medium border transition-colors duration-150 whitespace-nowrap ${
                              isSoftHint
                                ? "bg-[#F4F9FE] text-[#1D68B8] border-[#CFE3F8] hover:bg-[#E7F2FC]"
                                : "bg-[#FBF3E7] text-[#B45B08] border-[#F0D9B5] hover:bg-[#F7E8D0]"
                            }`}
                          >
                            {isSoftHint ? "语义参考" : "强制替换"}
                          </button>
                        </td>
                        <td className="py-3 px-3 text-[12px] text-notion-muted">
                          {hasContext ? (
                            <span className="font-mono">
                              {rule.context_before && (
                                <span>{rule.context_before}</span>
                              )}
                              <span className="mx-1 text-notion-subtle">
                                [词]
                              </span>
                              {rule.context_after && (
                                <span>{rule.context_after}</span>
                              )}
                            </span>
                          ) : (
                            <span className="text-notion-subtle">全局</span>
                          )}
                        </td>
                        <td className="py-3 px-3">
                          <div className="inline-flex items-center gap-1.5 whitespace-nowrap">
                            <span
                              className={`inline-flex items-center rounded px-1.5 py-0.5 text-[11px] font-medium ${
                                rule.source === "auto"
                                  ? "bg-[#EDF7F5] text-notion-green"
                                  : "bg-notion-sidebar text-notion-muted border border-notion-border"
                              }`}
                            >
                              {rule.source === "auto" ? "自动" : "手动"}
                            </span>
                            <span
                              className="font-mono tabular-nums text-[11px] text-notion-subtle"
                              title="累计确认次数"
                            >
                              ×{rule.confirmations}
                            </span>
                          </div>
                        </td>
                        <td className="py-3 px-3 text-right font-mono tabular-nums text-[12px] text-notion-subtle whitespace-nowrap">
                          {formatTimestamp(rule.updated_at)}
                        </td>
                        <td className="py-3 pl-2 pr-4 text-right">
                          <button
                            type="button"
                            onClick={() => void handleDeleteRule(rule)}
                            title={
                              rule.source === "auto"
                                ? "删除并加入抑制黑名单（防止反复重学）"
                                : "删除规则"
                            }
                            aria-label={`删除纠错规则 ${rule.wrong}`}
                            className="p-1.5 rounded text-notion-subtle hover:text-notion-red hover:bg-[#FCEAEA]/70 transition-colors duration-150"
                          >
                            <Trash2 className="w-3.5 h-3.5" />
                          </button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </div>

          {/* Collapsible Suppression Blacklist Drawer */}
          <div className="rounded-lg border border-notion-border bg-white overflow-hidden">
            <div className="px-4 py-2.5 bg-notion-sidebar/50 flex flex-wrap items-center justify-between gap-2">
              <button
                type="button"
                aria-expanded={showSuppressed}
                onClick={() => setShowSuppressed((v) => !v)}
                className="flex items-center gap-2 text-left text-[13px] font-medium text-notion-ink hover:text-notion-blue transition-colors duration-150"
              >
                {showSuppressed ? (
                  <ChevronDown className="w-4 h-4 text-notion-muted shrink-0" />
                ) : (
                  <ChevronRight className="w-4 h-4 text-notion-muted shrink-0" />
                )}
                <ShieldBan className="w-3.5 h-3.5 text-notion-muted shrink-0" />
                <span>已抑制自动学习黑名单</span>
                <span className="rounded-full bg-white border border-notion-border px-1.5 py-0 font-mono tabular-nums text-[11px] font-normal text-notion-muted">
                  {suppressed.length}
                </span>
                <span className="hidden sm:inline text-[12px] font-normal text-notion-subtle">
                  · 撤销、删除或误伤禁用的词对不会再自动重学
                </span>
              </button>

              {suppressed.length > 0 && (
                <button
                  type="button"
                  onClick={() => void handleClearSuppressed()}
                  className="rounded px-2 py-1 text-[12px] text-notion-muted hover:text-notion-red hover:bg-[#FCEAEA]/60 transition-colors duration-150"
                >
                  清空黑名单
                </button>
              )}
            </div>

            {showSuppressed && (
              <div className="border-t border-notion-border">
                {suppressed.length === 0 ? (
                  <div className="px-4 py-6 text-center text-[12px] text-notion-muted">
                    暂无抑制条目。当你撤销自动学习、删除自动规则或触发防误伤自动禁用时，对应词对会记录在此，避免下次再次误学。
                  </div>
                ) : (
                  <ul className="divide-y divide-notion-border">
                    {suppressed.map((item) => (
                      <li
                        key={`${item.wrong}\u0000${item.correct}`}
                        className="px-4 py-2.5 flex flex-wrap items-center justify-between gap-3 text-[13px] hover:bg-notion-sidebar/40 transition-colors duration-150"
                      >
                        <div className="flex flex-wrap items-center gap-2 min-w-0">
                          <span className="font-mono text-[12px] rounded bg-notion-sidebar border border-notion-border px-1.5 py-0.5 text-notion-muted">
                            {item.wrong}
                          </span>
                          <ArrowRight className="w-3 h-3 text-notion-subtle shrink-0" />
                          <span className="font-mono text-[12px] rounded bg-notion-sidebar border border-notion-border px-1.5 py-0.5 text-notion-ink">
                            {item.correct}
                          </span>
                          <span className="rounded bg-[#FCEAEA]/70 px-1.5 py-0.5 text-[11px] text-[#B83232]">
                            {formatSuppressReason(item.reason)}
                          </span>
                        </div>

                        <div className="flex items-center gap-3 shrink-0">
                          <span className="font-mono tabular-nums text-[11px] text-notion-subtle">
                            {formatTimestamp(item.suppressed_at)}
                          </span>
                          <button
                            type="button"
                            onClick={() => void handleUnsuppress(item)}
                            className="rounded-md border border-notion-border bg-white px-2.5 py-1 text-[12px] text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
                          >
                            解除抑制
                          </button>
                        </div>
                      </li>
                    ))}
                  </ul>
                )}
              </div>
            )}
          </div>
        </div>
      )}

      {/* ================================================================ */}
      {/* Tab 3: Personal Vocabulary (`vocabulary.txt`)                    */}
      {/* ================================================================ */}
      {activeTab === "vocabulary" && (
        <section className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div>
              <h2 className="text-[15px] font-semibold text-notion-ink">
                个人热词表 (vocabulary.txt)
              </h2>
              <p className="text-[13px] text-notion-muted tabular-nums mt-0.5">
                共{" "}
                <span className="text-notion-ink font-medium">
                  {words.length}
                </span>{" "}
                个词条 · 已命中{" "}
                <span className="text-notion-ink font-medium">
                  {rankedVocabulary.usedCount}
                </span>{" "}
                个 · 累计{" "}
                <span className="text-notion-ink font-medium">
                  {formatInt(rankedVocabulary.totalHits)}
                </span>{" "}
                次命中 · 高频热词在识别、润色中自动排前
              </p>
            </div>

            <SegmentedControl
              size="sm"
              ariaLabel="词表编辑模式"
              value={vocabMode}
              onChange={(next) => {
                if (next === "bulk") setBulkDraft(words.join("\n"));
                setVocabMode(next);
              }}
              options={[
                { value: "ranked", label: "使用排行" },
                { value: "bulk", label: "批量文本" },
              ]}
            />
          </div>

          {pendingWords.length > 0 && (
            <div className="rounded-lg border border-[#CFE3F8] bg-[#F4F9FE] overflow-hidden">
              <div className="px-4 py-2.5 border-b border-[#DCEBFA] flex flex-wrap items-center justify-between gap-2">
                <div className="text-[13px] font-medium text-[#1D68B8]">
                  待确认新词 ({pendingWords.length})
                </div>
                <div className="text-[12px] text-notion-muted">
                  首次修改发现的专有词先暂存于此，再次独立命中自动转正，或手动一键收录、忽略
                </div>
              </div>
              <ul className="divide-y divide-[#E4EFFA] bg-white">
                {pendingWords.map((item) => (
                  <li
                    key={item.word}
                    className="px-4 py-2.5 flex flex-wrap items-center justify-between gap-3"
                  >
                    <div className="min-w-0 flex-1 space-y-0.5">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="font-mono text-[13px] font-medium text-notion-ink">
                          {item.word}
                        </span>
                        <span className="rounded bg-[#F4F9FE] border border-[#CFE3F8] px-1.5 py-[1px] font-mono text-[11px] text-[#1D68B8]">
                          观察 {item.confirmations}/2
                        </span>
                        <span className="font-mono tabular-nums text-[11px] text-notion-subtle">
                          {formatTimestamp(item.updated_at)}
                        </span>
                      </div>
                      {item.sample_context && (
                        <div className="text-[12px] text-notion-muted truncate">
                          语境：{item.sample_context}
                        </div>
                      )}
                    </div>

                    <div className="flex items-center gap-1.5 shrink-0">
                      <button
                        type="button"
                        onClick={() => void handleAcceptPendingWord(item.word)}
                        className="inline-flex items-center gap-1 rounded-md bg-notion-ink px-2.5 py-1 text-[12px] font-medium text-white hover:bg-[#23221E] transition-colors duration-150"
                      >
                        <Check className="w-3 h-3" />
                        <span>收录</span>
                      </button>
                      <button
                        type="button"
                        onClick={() => void handleRejectPendingWord(item.word)}
                        className="inline-flex items-center gap-1 rounded-md border border-notion-border bg-white px-2.5 py-1 text-[12px] text-notion-muted hover:text-notion-red hover:border-[#F3C8C8] hover:bg-[#FFF8F8] transition-colors duration-150"
                      >
                        <X className="w-3 h-3" />
                        <span>忽略</span>
                      </button>
                    </div>
                  </li>
                ))}
              </ul>
            </div>
          )}

          {vocabMode === "ranked" ? (
            <div className="space-y-3">
              {/* Quick Add Bar */}
              <div className="rounded-lg border border-notion-border bg-white p-3.5 flex flex-wrap items-center gap-2">
                <input
                  type="text"
                  value={newWordInput}
                  onChange={(e) => setNewWordInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") {
                      e.preventDefault();
                      void handleAddWords();
                    }
                  }}
                  placeholder="输入新热词后按回车添加（支持逗号分隔批量添加）"
                  className="flex-1 min-w-[220px] rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15 transition-colors duration-150"
                />
                <button
                  type="button"
                  disabled={savingVocab || !newWordInput.trim()}
                  onClick={() => void handleAddWords()}
                  className="inline-flex items-center gap-1 rounded-md bg-notion-ink px-3.5 py-1.5 text-[13px] font-medium text-white hover:bg-[#23221E] disabled:opacity-40 transition-colors duration-150"
                >
                  <Plus className="w-3.5 h-3.5" />
                  <span>添加热词</span>
                </button>
              </div>

              {/* Sort & Search Controls */}
              <div className="flex flex-wrap items-center justify-between gap-2.5">
                <div className="relative flex-1 min-w-[200px] max-w-[300px]">
                  <Search className="w-3.5 h-3.5 text-notion-subtle absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none" />
                  <input
                    type="text"
                    value={vocabFilter}
                    onChange={(e) => setVocabFilter(e.target.value)}
                    placeholder="过滤热词…"
                    className="w-full rounded-md border border-notion-border bg-white pl-8 pr-7 py-1.5 text-[13px] text-notion-ink placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none transition-colors duration-150"
                  />
                  {vocabFilter && (
                    <button
                      type="button"
                      onClick={() => setVocabFilter("")}
                      aria-label="清空过滤"
                      className="absolute right-2 top-1/2 -translate-y-1/2 p-0.5 rounded text-notion-subtle hover:text-notion-ink hover:bg-notion-hover"
                    >
                      <X className="w-3 h-3" />
                    </button>
                  )}
                </div>

                <SegmentedControl<VocabSortMode>
                  size="sm"
                  ariaLabel="热词排序方式"
                  value={vocabSort}
                  onChange={setVocabSort}
                  options={[
                    { value: "hits", label: "按使用次数" },
                    { value: "recent", label: "最近使用" },
                    { value: "original", label: "原顺序" },
                  ]}
                />
              </div>

              {/* Ranked Vocabulary Table */}
              <div className="rounded-lg border border-notion-border bg-white overflow-x-auto">
                {rankedVocabulary.items.length === 0 ? (
                  <div className="py-10 text-center text-[13px] text-notion-muted">
                    {words.length === 0
                      ? "词表为空，添加你常用的项目名、框架名或人名可显著减少同音错字"
                      : "没有匹配的词条"}
                  </div>
                ) : (
                  <table className="w-full text-left border-collapse text-[13px]">
                    <thead>
                      <tr className="border-b border-notion-border bg-notion-sidebar/70 text-notion-muted font-medium">
                        <th className="py-2.5 pl-4 pr-2 font-medium w-16">
                          排名
                        </th>
                        <th className="py-2.5 px-3 font-medium">词条</th>
                        <th className="py-2.5 px-3 font-medium w-56">
                          使用次数
                        </th>
                        <th className="py-2.5 px-3 font-medium text-right w-32">
                          最近使用
                        </th>
                        <th className="py-2.5 pl-2 pr-4 font-medium w-12" />
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-notion-border">
                      {rankedVocabulary.items.map((item) => {
                        const isTop3 =
                          vocabSort === "hits" &&
                          item.hits > 0 &&
                          item.rank <= 3;
                        return (
                          <tr
                            key={item.word}
                            className="hover:bg-notion-sidebar/40 transition-colors duration-150"
                          >
                            <td className="py-2.5 pl-4 pr-2 font-mono tabular-nums text-[12px]">
                              <span
                                className={
                                  isTop3
                                    ? "inline-flex items-center rounded bg-[#EDF7F5] px-1.5 py-0.5 font-semibold text-notion-green"
                                    : item.hits > 0
                                    ? "text-notion-muted"
                                    : "text-notion-subtle"
                                }
                              >
                                #{item.rank}
                              </span>
                            </td>
                            <td className="py-2.5 px-3 font-mono text-[13px] font-medium text-notion-ink">
                              {item.word}
                            </td>
                            <td className="py-2.5 px-3">
                              {item.hits > 0 ? (
                                <div className="flex items-center gap-3">
                                  <div className="flex-1 h-1.5 rounded-full bg-notion-hover overflow-hidden max-w-[130px]">
                                    <div
                                      className="h-full rounded-full transition-[width] duration-200"
                                      style={{
                                        width: `${item.barPct}%`,
                                        backgroundColor: isTop3
                                          ? "#0F7B6C"
                                          : "#787774",
                                      }}
                                    />
                                  </div>
                                  <span
                                    className={`font-mono tabular-nums text-[12px] shrink-0 ${
                                      isTop3
                                        ? "font-semibold text-notion-green"
                                        : "font-medium text-notion-ink"
                                    }`}
                                  >
                                    ×{formatInt(item.hits)}
                                  </span>
                                </div>
                              ) : (
                                <span className="font-mono tabular-nums text-[12px] text-notion-subtle">
                                  0 次
                                </span>
                              )}
                            </td>
                            <td className="py-2.5 px-3 text-right font-mono tabular-nums text-[12px] text-notion-subtle whitespace-nowrap">
                              {item.lastUsedAt
                                ? formatTimestamp(item.lastUsedAt)
                                : item.hits > 0
                                ? "历史记录"
                                : "未使用"}
                            </td>
                            <td className="py-2.5 pl-2 pr-4 text-right">
                              <button
                                type="button"
                                onClick={() => void handleRemoveWord(item.word)}
                                title={`删除词条 ${item.word}`}
                                aria-label={`删除词条 ${item.word}`}
                                className="p-1.5 rounded text-notion-subtle hover:text-notion-red hover:bg-[#FCEAEA]/70 transition-colors duration-150"
                              >
                                <Trash2 className="w-3.5 h-3.5" />
                              </button>
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                )}
              </div>
            </div>
          ) : (
            <div className="rounded-lg border border-notion-border bg-white p-4 space-y-3">
              <textarea
                value={bulkDraft}
                onChange={(e) => setBulkDraft(e.target.value)}
                rows={12}
                spellCheck={false}
                placeholder="每行一个词条，# 开头为注释，保存时自动去重"
                className="w-full rounded-md border border-notion-border bg-notion-sidebar/40 px-3.5 py-2.5 font-mono text-[13px] leading-relaxed text-notion-ink focus:bg-white focus:border-notion-blue focus:outline-none focus:ring-2 focus:ring-notion-blue/15 transition-colors duration-150"
              />
              <div className="flex items-center justify-between">
                <span className="text-[12px] text-notion-muted">
                  每行一个词条，保存时自动去除空行和重复项
                </span>
                <button
                  type="button"
                  disabled={savingVocab}
                  onClick={() => void handleSaveBulk()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-notion-ink px-3.5 py-1.5 text-[13px] font-medium text-white hover:bg-[#23221E] disabled:opacity-40 transition-colors duration-150"
                >
                  <Save className="w-3.5 h-3.5" />
                  <span>{savingVocab ? "保存中…" : "保存词表"}</span>
                </button>
              </div>
            </div>
          )}

          {/* Collapsible Suppressed Vocabulary Blacklist */}
          <div className="rounded-lg border border-notion-border bg-white overflow-hidden">
            <button
              type="button"
              onClick={() => setShowSuppressedWords((v) => !v)}
              aria-expanded={showSuppressedWords}
              className="w-full px-4 py-3 flex items-center justify-between gap-2 text-[13px] text-notion-ink hover:bg-notion-sidebar/50 transition-colors duration-150"
            >
              <span className="inline-flex items-center gap-2 font-medium">
                {showSuppressedWords ? (
                  <ChevronDown className="w-4 h-4 text-notion-muted" />
                ) : (
                  <ChevronRight className="w-4 h-4 text-notion-muted" />
                )}
                <ShieldBan className="w-3.5 h-3.5 text-notion-muted" />
                <span>已忽略词条</span>
                <span className="font-mono tabular-nums text-[12px] font-normal text-notion-subtle">
                  {suppressedWords.length}
                </span>
              </span>
              <span className="text-[12px] text-notion-subtle">
                手动忽略、删除或撤销的词条，自动学习不再重复推荐
              </span>
            </button>

            {showSuppressedWords && (
              <div className="border-t border-notion-border">
                {suppressedWords.length === 0 ? (
                  <div className="px-4 py-6 text-center text-[13px] text-notion-muted">
                    暂无已忽略词条
                  </div>
                ) : (
                  <div>
                    <div className="px-4 py-2 bg-notion-sidebar/40 border-b border-notion-border flex items-center justify-between text-[12px] text-notion-muted">
                      <span>手动添加同名热词时会自动解除忽略</span>
                      <button
                        type="button"
                        onClick={() => void handleClearSuppressedWords()}
                        className="text-notion-muted hover:text-notion-red transition-colors duration-150"
                      >
                        清空全部
                      </button>
                    </div>
                    <ul className="divide-y divide-notion-border">
                      {suppressedWords.map((item) => (
                        <li
                          key={item.word}
                          className="px-4 py-2.5 flex flex-wrap items-center justify-between gap-2 text-[13px]"
                        >
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="font-mono text-notion-ink">
                              {item.word}
                            </span>
                            <span className="rounded bg-notion-sidebar border border-notion-border px-1.5 py-[1px] text-[11px] text-notion-muted">
                              {formatSuppressReason(item.reason)}
                            </span>
                          </div>
                          <div className="flex items-center gap-3 shrink-0">
                            <span className="font-mono tabular-nums text-[11px] text-notion-subtle">
                              {formatTimestamp(item.suppressed_at)}
                            </span>
                            <button
                              type="button"
                              onClick={() =>
                                void handleUnsuppressWord(item.word)
                              }
                              className="rounded-md border border-notion-border bg-white px-2.5 py-1 text-[12px] text-notion-ink hover:bg-notion-sidebar transition-colors duration-150"
                            >
                              解除忽略
                            </button>
                          </div>
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
              </div>
            )}
          </div>
        </section>
      )}
    </div>
  );
}
