import { useCallback, useEffect, useRef, useState } from "react";
import type {
  AppConfig,
  AppInfo,
  AsrProviderKind,
  CorrectionRule,
  DaemonStatus,
  DictationDraft,
  DraftAction,
  FailedRecording,
  LearningAppliedEvent,
  PendingUpdateInfo,
  PendingVocabularyWord,
  RemoteReleaseInfo,
  RetryFailedResult,
  SuppressedCorrection,
  SuppressedVocabularyWord,
  UpdateDownloadProgress,
  UserStats,
} from "./types/tosay";
import { api, isTauriRuntime } from "./lib/api";
import { Sidebar, type PageId } from "./components/Sidebar";
import {
  ToastContainer,
  type ToastAction,
  type ToastMessage,
} from "./components/NotionControls";
import { OverviewPage } from "./pages/OverviewPage";
import { ComposePage } from "./pages/ComposePage";
import { HistoryPage } from "./pages/HistoryPage";
import { PromptVocabPage } from "./pages/PromptVocabPage";
import { EnginesPage } from "./pages/EnginesPage";
import { SettingsPage } from "./pages/SettingsPage";

const VALID_PAGES: PageId[] = [
  "overview",
  "history",
  "compose",
  "prompt",
  "engines",
  "settings",
];

function getInitialPage(): PageId {
  if (typeof window === "undefined") return "overview";
  const params = new URLSearchParams(window.location.search);
  const p = params.get("page") as PageId | null;
  if (p && VALID_PAGES.includes(p)) return p;
  return "overview";
}

function formatLearningToast(event: LearningAppliedEvent): {
  title: string;
  detail: string;
  onlyDisabled: boolean;
} {
  const disabled = event.disabled_rules ?? [];
  const rules = event.learned_rules ?? [];
  const candidates = event.candidate_rules ?? [];
  const words = event.added_words ?? [];
  const candidateWords = event.candidate_words ?? [];
  const onlyDisabled =
    disabled.length > 0 &&
    rules.length === 0 &&
    candidates.length === 0 &&
    words.length === 0 &&
    candidateWords.length === 0;

  const title = onlyDisabled
    ? "已自动禁用误纠错"
    : disabled.length > 0
    ? "已禁用误纠错并更新学习"
    : rules.length > 0 && words.length > 0
    ? "已自动学习纠错、新词"
    : rules.length > 0 && (candidates.length > 0 || candidateWords.length > 0)
    ? "已学纠错并暂存候选"
    : rules.length > 0
    ? "已学纠错"
    : words.length > 0
    ? "已记新词"
    : candidates.length > 0 && candidateWords.length > 0
    ? "已暂存候选规则及新词"
    : candidates.length > 0
    ? "已暂存候选纠错"
    : candidateWords.length > 0
    ? "发现待确认新词"
    : "自动学习已更新";

  const parts: string[] = [];
  if (disabled.length > 0) {
    const shown = disabled.slice(0, 3).join("、");
    parts.push(
      disabled.length > 3
        ? `禁用误纠错：${shown} 等 ${disabled.length} 条`
        : `禁用误纠错：${shown}`
    );
  }
  if (rules.length > 0) {
    const shown = rules.slice(0, 3).join("、");
    parts.push(
      rules.length > 3 ? `纠错：${shown} 等 ${rules.length} 条` : `纠错：${shown}`
    );
  }
  if (candidates.length > 0) {
    const shown = candidates.slice(0, 3).join("、");
    parts.push(
      candidates.length > 3
        ? `待二次确认：${shown} 等 ${candidates.length} 条`
        : `待二次确认：${shown}`
    );
  }
  if (words.length > 0) {
    const shown = words.slice(0, 4).join("、");
    parts.push(
      words.length > 4 ? `新词：${shown} 等 ${words.length} 个` : `新词：${shown}`
    );
  }
  if (candidateWords.length > 0) {
    const shown = candidateWords.slice(0, 4).join("、");
    parts.push(
      candidateWords.length > 4
        ? `待确认新词：${shown} 等 ${candidateWords.length} 个`
        : `待确认新词：${shown}`
    );
  }

  const detail =
    parts.length > 0
      ? parts.join(" · ")
      : event.summary?.trim() ||
        `+${event.rules_added} 条纠错 · +${event.words_added} 个新词`;

  return { title, detail, onlyDisabled };
}

export function App() {
  const [activePage, setActivePage] = useState<PageId>(getInitialPage);
  const [showFirstTry, setShowFirstTry] = useState(false);
  const [status, setStatus] = useState<DaemonStatus | null>(null);
  const [appInfo, setAppInfo] = useState<AppInfo | null>(null);
  const [config, setConfig] = useState<AppConfig | null>(null);
  const [stats, setStats] = useState<UserStats | null>(null);
  const [loading, setLoading] = useState(true);

  const [historyRefreshToken, setHistoryRefreshToken] = useState(0);
  const [inboxCount, setInboxCount] = useState(0);
  const [historyOpen, setHistoryOpen] = useState(0);
  const [draft, setDraft] = useState<DictationDraft | null>(null);
  const [draftError, setDraftError] = useState("");
  const viewingHistory = activePage === "history";
  const [promptRefreshToken, setPromptRefreshToken] = useState(0);
  const [liveCorrections, setLiveCorrections] = useState<CorrectionRule[] | null>(
    null
  );
  const [liveSuppressed, setLiveSuppressed] = useState<
    SuppressedCorrection[] | null
  >(null);
  const [liveVocabulary, setLiveVocabulary] = useState<string[] | null>(null);
  const [livePendingVocab, setLivePendingVocab] = useState<
    PendingVocabularyWord[] | null
  >(null);
  const [liveSuppressedVocab, setLiveSuppressedVocab] = useState<
    SuppressedVocabularyWord[] | null
  >(null);
  const [failedRecordings, setFailedRecordings] = useState<FailedRecording[]>(
    []
  );
  const [retryingFailedId, setRetryingFailedId] = useState<string | null>(null);
  const [pendingUpdate, setPendingUpdate] = useState<PendingUpdateInfo | null>(
    null
  );
  const [remoteRelease, setRemoteRelease] = useState<RemoteReleaseInfo | null>(
    null
  );
  const [remoteUpdateError, setRemoteUpdateError] = useState<string | null>(
    null
  );
  const [downloadingUpdate, setDownloadingUpdate] = useState(false);
  const [downloadProgress, setDownloadProgress] =
    useState<UpdateDownloadProgress | null>(null);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [applyingUpdate, setApplyingUpdate] = useState(false);
  const [toasts, setToasts] = useState<ToastMessage[]>([]);

  const toastSeqRef = useRef(0);
  const mainScrollRef = useRef<HTMLElement>(null);
  const notifiedUpdateVersionRef = useRef<string | null>(null);
  const lastFocusCheckAtRef = useRef<number>(0);
  const previewMock = !isTauriRuntime();

  const dismissToast = useCallback((id: number) => {
    setToasts((prev) => prev.filter((t) => t.id !== id));
  }, []);

  const notify = useCallback(
    (
      kind: "success" | "error" | "info",
      text: string,
      options?: {
        detail?: string;
        action?: ToastAction;
        durationMs?: number;
      }
    ) => {
      const id = ++toastSeqRef.current;
      const duration = options?.durationMs ?? (options?.action ? 9000 : 2800);
      setToasts((prev) => [
        ...prev.slice(-2),
        { id, kind, text, detail: options?.detail, action: options?.action },
      ]);
      setTimeout(() => {
        setToasts((prev) => prev.filter((t) => t.id !== id));
      }, duration);
      return id;
    },
    []
  );

  const receiveDraft = useCallback((next: DictationDraft) => {
    setDraft((prev) => !prev || next.revision > prev.revision ? next : prev);
    setDraftError("");
  }, []);

  const refreshDraft = useCallback(() => {
    void api.getDraft().then(receiveDraft, (err) => setDraftError(String(err)));
  }, [receiveDraft]);

  const handleDraftAction = useCallback(async (action: DraftAction) => {
    try {
      receiveDraft(await api.draftAction(action));
    } catch (err) {
      notify("error", String(err));
      throw err;
    }
  }, [notify, receiveDraft]);

  useEffect(() => {
    // HistoryPage already reads the inbox and reports the count while mounted.
    if (viewingHistory) return;
    let active = true;
    void api.getInbox().then((items) => {
      if (active) setInboxCount(items.length);
    }).catch(() => {});
    return () => { active = false; };
  }, [viewingHistory, historyRefreshToken]);

  const loadCoreData = useCallback(async () => {
    try {
      const [st, info, cfg, userStats, failed] = await Promise.all([
        api.getDaemonStatus(),
        api.getAppInfo(),
        api.getConfig(),
        api.getStats(),
        api.getFailedRecordings().catch(() => []),
      ]);
      setStatus(st);
      if (!st.asr_ready) setActivePage("engines");
      setAppInfo(info);
      setConfig(cfg);
      setStats(userStats);
      setFailedRecordings(failed);
    } catch (err) {
      notify("error", `初始化数据失败：${String(err)}`);
    } finally {
      setLoading(false);
    }
  }, [notify]);

  const notifyNewUpdate = useCallback(
    (info: PendingUpdateInfo) => {
      notify("info", `发现本地新版本 v${info.version}`, {
        detail: "随时可在侧边栏或设置页点击「立即更新」，不会打断当前使用",
        durationMs: 6000,
      });
    },
    [notify]
  );

  const checkUpdate = useCallback(
    async (mode: "initial" | "manual" | "focus" = "initial") => {
      const manual = mode === "manual";
      if (manual) {
        setCheckingUpdate(true);
        setRemoteUpdateError(null);
      }
      try {
        if (manual) {
          const result = await api.checkRemoteUpdate();
          const localInfo = result.local_pending;
          setPendingUpdate(localInfo);
          notifiedUpdateVersionRef.current = localInfo ? localInfo.version : null;

          const remote = result.remote_release;
          const showRemote =
            remote && (!localInfo || remote.version !== localInfo.version)
              ? remote
              : null;
          setRemoteRelease(showRemote);
          setRemoteUpdateError(result.remote_error);

          if (localInfo && !showRemote) {
            notify("info", `本地已就绪新版本 v${localInfo.version}，可点击立即更新`);
          } else if (showRemote) {
            notify("info", `发现 GitHub 新版本 v${showRemote.version}`, {
              detail: "点击「下载更新」将自动校验 SHA256 并准备静默升级",
              durationMs: 5000,
            });
          } else if (result.remote_error) {
            notify("error", result.remote_error, { durationMs: 4500 });
          } else {
            notify("info", `当前已是最新版本 v${result.current_version}`);
          }
          return;
        }

        const info = await api.checkPendingUpdate();
        setPendingUpdate(info);
        const prevNotified = notifiedUpdateVersionRef.current;
        notifiedUpdateVersionRef.current = info ? info.version : null;

        if (mode === "focus" && info && prevNotified !== info.version) {
          notifyNewUpdate(info);
        }
      } catch (err) {
        if (manual) {
          const msg = `检查更新失败：${String(err)}`;
          setRemoteUpdateError(msg);
          notify("error", msg);
        }
      } finally {
        if (manual) setCheckingUpdate(false);
      }
    },
    [notify, notifyNewUpdate]
  );

  const handleDownloadRemoteUpdate = useCallback(async () => {
    if (!remoteRelease || downloadingUpdate || applyingUpdate) return;
    setDownloadingUpdate(true);
    setRemoteUpdateError(null);
    setDownloadProgress({
      version: remoteRelease.version,
      downloaded_bytes: 0,
      total_bytes:
        remoteRelease.installer_size > 0 ? remoteRelease.installer_size : null,
      percent: 0,
      stage: "downloading",
    });
    try {
      const staged = await api.downloadRemoteUpdate(remoteRelease);
      setPendingUpdate(staged);
      setRemoteRelease(null);
      notifiedUpdateVersionRef.current = staged.version;
      notify("success", `v${staged.version} 已下载并通过 SHA256 校验`, {
        detail: "点击「立即更新并重启」即可静默完成升级",
        durationMs: 5000,
      });
    } catch (err) {
      const msg = String(err);
      setRemoteUpdateError(msg);
      notify("error", `下载更新失败：${msg}`, { durationMs: 5500 });
    } finally {
      setDownloadingUpdate(false);
      setDownloadProgress(null);
    }
  }, [remoteRelease, downloadingUpdate, applyingUpdate, notify]);

  const handleApplyUpdate = useCallback(async () => {
    if (!pendingUpdate || applyingUpdate) return;
    setApplyingUpdate(true);
    try {
      notify("info", `正在更新到 v${pendingUpdate.version}，即将重启…`);
      await api.applyPendingUpdate();
    } catch (err) {
      setApplyingUpdate(false);
      notify("error", `启动更新失败：${String(err)}`);
    }
  }, [pendingUpdate, applyingUpdate, notify]);

  useEffect(() => {
    lastFocusCheckAtRef.current = Date.now();
    void loadCoreData();
    void checkUpdate("initial");
  }, [loadCoreData, checkUpdate]);

  // Throttled silent recheck when window regains focus or becomes visible
  useEffect(() => {
    const triggerFocusRecheck = () => {
      const now = Date.now();
      if (now - lastFocusCheckAtRef.current < 3000) return;
      lastFocusCheckAtRef.current = now;
      void checkUpdate("focus");
      refreshDraft();
      setHistoryRefreshToken((n) => n + 1);
      void api.getFailedRecordings().then(setFailedRecordings).catch(() => {});
    };

    const onVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        triggerFocusRecheck();
      }
    };

    window.addEventListener("focus", triggerFocusRecheck);
    document.addEventListener("visibilitychange", onVisibilityChange);
    return () => {
      window.removeEventListener("focus", triggerFocusRecheck);
      document.removeEventListener("visibilitychange", onVisibilityChange);
    };
  }, [checkUpdate, refreshDraft]);

  // Live Tauri event bridge from daemon Named Pipe
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;

    void api
      .subscribeEvents({
        onStatusChanged: (nextStatus) => {
          if (!disposed) setStatus(nextStatus);
        },
        onDraftChanged: (next) => {
          if (!disposed) receiveDraft(next);
        },
        onHistoryAdded: ({ entry, pasted }) => {
          if (disposed) return;
          if (pasted && entry.delivery !== "draft") setShowFirstTry(false);
          setHistoryRefreshToken((n) => n + 1);
        },
        onStatsUpdated: (nextStats) => {
          if (!disposed) setStats(nextStats);
        },
        onCorrectionsUpdated: (rules) => {
          if (!disposed) setLiveCorrections(rules);
        },
        onSuppressedCorrectionsUpdated: (items) => {
          if (!disposed) setLiveSuppressed(items);
        },
        onVocabularyUpdated: (words) => {
          if (!disposed) setLiveVocabulary(words);
        },
        onPendingVocabularyUpdated: (items) => {
          if (!disposed) setLivePendingVocab(items);
        },
        onSuppressedVocabularyUpdated: (items) => {
          if (!disposed) setLiveSuppressedVocab(items);
        },
        onLearningApplied: (event) => {
          if (disposed) return;
          const { title, detail, onlyDisabled } = formatLearningToast(event);
          let toastId = 0;
          const action: ToastAction | undefined = event.batch_id
            ? {
                label: "撤销",
                onClick: async () => {
                  try {
                    const undone = await api.undoLearning(event.batch_id);
                    dismissToast(toastId);
                    if (undone) {
                      const [
                        latestRules,
                        latestSuppressed,
                        latestWords,
                        latestPendingVocab,
                        latestSuppressedVocab,
                      ] = await Promise.all([
                        api.getCorrections(),
                        api.getSuppressedCorrections(),
                        api.getVocabulary(),
                        api.getPendingVocabulary(),
                        api.getSuppressedVocabulary(),
                      ]);
                      if (!disposed) {
                        setLiveCorrections(latestRules);
                        setLiveSuppressed(latestSuppressed);
                        setLiveVocabulary(latestWords);
                        setLivePendingVocab(latestPendingVocab);
                        setLiveSuppressedVocab(latestSuppressedVocab);
                      }
                      notify(
                        "info",
                        onlyDisabled
                          ? "已撤销禁用，纠错规则已重新启用"
                          : "已撤销本次自动学习（已加入抑制黑名单）",
                        { detail }
                      );
                    } else {
                      notify("info", "该批次已撤销或已过期");
                    }
                  } catch (err) {
                    notify("error", `撤销失败：${String(err)}`);
                  }
                },
              }
            : undefined;

          toastId = notify("success", title, {
            detail,
            action,
            durationMs: action ? 9000 : 3500,
          });
        },
        onConfigReloaded: () => {
          if (!disposed) {
            void api.getConfig().then(setConfig).catch(() => {});
            void api.getDaemonStatus().then(setStatus).catch(() => {});
            setPromptRefreshToken((n) => n + 1);
          }
        },
        onFailedRecordingsUpdated: (items) => {
          if (!disposed) setFailedRecordings(items);
        },
        onUpdateAvailable: (nextUpdate) => {
          if (disposed) return;
          setPendingUpdate(nextUpdate);
          if (nextUpdate) {
            setRemoteRelease((prev) =>
              prev && prev.version === nextUpdate.version ? null : prev
            );
            if (notifiedUpdateVersionRef.current !== nextUpdate.version) {
              notifiedUpdateVersionRef.current = nextUpdate.version;
              notifyNewUpdate(nextUpdate);
            }
          } else {
            notifiedUpdateVersionRef.current = null;
          }
        },
        onUpdateDownloadProgress: (progress) => {
          if (!disposed) setDownloadProgress(progress);
        },
      })
      .then((fn) => {
        if (disposed) fn();
        else {
          unlisten = fn;
          refreshDraft();
        }
      });

    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [notify, notifyNewUpdate, dismissToast, receiveDraft, refreshDraft]);

  const handleSelectPage = (page: PageId) => {
    if (page === "history" && viewingHistory && inboxCount > 0) {
      setHistoryOpen((n) => n + 1);
    }
    if (page === "compose") refreshDraft();
    setActivePage(page);
    if (mainScrollRef.current) {
      mainScrollRef.current.scrollTop = 0;
    }
  };

  const handleSaveConfig = useCallback(
    async (next: AppConfig): Promise<AppConfig> => {
      const saved = await api.saveConfig(next);
      setConfig(saved);
      const refreshedStatus = await api.getDaemonStatus();
      setStatus(refreshedStatus);
      if (activePage === "engines" && !status?.asr_ready && refreshedStatus.asr_ready) {
        setShowFirstTry(true);
        mainScrollRef.current?.scrollTo(0, 0);
      }
      return saved;
    },
    [activePage, status?.asr_ready]
  );

  const handleRetryFailedRecording = useCallback(
    async (
      id: string,
      provider?: AsrProviderKind | null
    ): Promise<RetryFailedResult | null> => {
      if (retryingFailedId) return null;
      setRetryingFailedId(id);
      try {
        const res = await api.retryFailedRecording(id, provider);
        const [latestFailed, latestStats] = await Promise.all([
          api.getFailedRecordings().catch(() => null),
          api.getStats().catch(() => null),
        ]);
        if (latestFailed) setFailedRecordings(latestFailed);
        else setFailedRecordings((prev) => prev.filter((f) => f.id !== id));
        if (latestStats) setStats(latestStats);
        setHistoryRefreshToken((n) => n + 1);
        notify(
          "success",
          res.entry.delivery === "draft"
            ? "已加入多段合稿"
            : res.pasted
            ? "已发送粘贴指令并写入历史"
            : "重新识别成功，结果已复制到剪贴板并写入历史",
          {
            detail:
              res.entry.final_text.length > 60
                ? `${res.entry.final_text.slice(0, 60)}…`
                : res.entry.final_text,
            durationMs: 4500,
          }
        );
        return res;
      } catch (err) {
        const latestFailed = await api.getFailedRecordings().catch(() => null);
        if (latestFailed) setFailedRecordings(latestFailed);
        notify("error", `录音补救失败：${String(err)}`, { durationMs: 4500 });
        return null;
      } finally {
        setRetryingFailedId(null);
      }
    },
    [retryingFailedId, notify]
  );

  const handleDeleteFailedRecording = useCallback(
    async (id: string) => {
      try {
        const ok = await api.deleteFailedRecording(id);
        if (ok) {
          setFailedRecordings((prev) => prev.filter((f) => f.id !== id));
          notify("info", "已删除该条失败录音");
        }
      } catch (err) {
        notify("error", `删除失败录音出错：${String(err)}`);
      }
    },
    [notify]
  );

  const handleClearFailedRecordings = useCallback(async () => {
    try {
      const count = await api.clearFailedRecordings();
      setFailedRecordings([]);
      if (count > 0) {
        notify("info", `已清空 ${count} 条待补救录音`);
      }
    } catch (err) {
      notify("error", `清空失败录音出错：${String(err)}`);
    }
  }, [notify]);

  const handleToggleLaunchAtStartup = useCallback(
    async (enabled: boolean): Promise<boolean> => {
      const actual = await api.setLaunchAtStartup(enabled);
      setConfig((prev) =>
        prev
          ? {
              ...prev,
              general: { ...prev.general, launch_at_startup: actual },
            }
          : prev
      );
      notify(
        "success",
        actual
          ? "已开启开机自动启动，登录 Windows 时将自动在后台运行"
          : "已关闭开机自动启动"
      );
      return actual;
    },
    [notify]
  );

  const handleTogglePolish = useCallback(
    async (enabled: boolean) => {
      try {
        const nextStatus = await api.setPolishEnabled(enabled);
        setStatus(nextStatus);
        setConfig((prev) =>
          prev ? { ...prev, llm: { ...prev.llm, enabled } } : prev
        );
        notify(
          "info",
          enabled ? "已开启 AI 去 Slop 润色" : "已关闭润色，将直出云端 ASR 原文"
        );
      } catch (err) {
        notify("error", `切换润色开关失败：${String(err)}`);
      }
    },
    [notify]
  );

  return (
    <div className="h-screen w-screen overflow-hidden flex bg-notion-bg text-notion-ink">
      <Sidebar
        activePage={activePage}
        onSelectPage={handleSelectPage}
        status={status}
        primaryHotkey={config?.hotkey.primary ?? "Ctrl+Space"}
        isPreviewMock={previewMock}
        failedCount={failedRecordings.length}
        inboxCount={inboxCount}
        collecting={draft?.active ?? false}
        segmentCount={draft?.segments.length ?? 0}
        pendingUpdate={pendingUpdate}
        applyingUpdate={applyingUpdate}
        onApplyUpdate={handleApplyUpdate}
      />

      <main
        ref={mainScrollRef}
        className="flex-1 min-w-0 overflow-y-auto bg-notion-bg"
      >
        <div className="max-w-[920px] mx-auto px-8 lg:px-10 py-8">
          {loading || !config ? (
            <div className="py-24 text-center text-[14px] text-notion-muted">
              正在加载 ToSay 工作区…
            </div>
          ) : (
            <>
              {activePage === "overview" && (
                <OverviewPage
                  status={status}
                  stats={stats}
                  config={config}
                  failedRecordings={failedRecordings}
                  retryingFailedId={retryingFailedId}
                  onRetryFailed={handleRetryFailedRecording}
                  onOpenHistory={() => handleSelectPage("history")}
                  onTogglePolish={handleTogglePolish}
                />
              )}
              {activePage === "compose" && (
                draft ? (
                  <ComposePage
                    draft={draft}
                    onAction={handleDraftAction}
                    onNotify={notify}
                    hotkey={config.hotkey.primary}
                  />
                ) : (
                  <div className="py-24 text-center text-[14px] text-notion-muted">
                    {draftError ? `加载合稿失败：${draftError}` : "正在加载合稿…"}
                  </div>
                )
              )}
              {activePage === "history" && (
                <HistoryPage
                  key={historyOpen}
                  initialInbox={inboxCount > 0}
                  onInboxCount={setInboxCount}
                  refreshToken={historyRefreshToken}
                  failedRecordings={failedRecordings}
                  retryingFailedId={retryingFailedId}
                  onRetryFailed={handleRetryFailedRecording}
                  onDeleteFailed={handleDeleteFailedRecording}
                  onClearFailed={handleClearFailedRecordings}
                  onNotify={notify}
                />
              )}
              {activePage === "prompt" && (
                <PromptVocabPage
                  refreshToken={promptRefreshToken}
                  liveCorrections={liveCorrections}
                  liveSuppressed={liveSuppressed}
                  liveVocabulary={liveVocabulary}
                  livePendingVocabulary={livePendingVocab}
                  liveSuppressedVocabulary={liveSuppressedVocab}
                  vocabularyHits={stats?.vocabulary_hits ?? {}}
                  onNotify={notify}
                />
              )}
              {activePage === "engines" && (
                <EnginesPage
                  config={config}
                  showFirstTry={showFirstTry}
                  status={status}
                  onSaveConfig={handleSaveConfig}
                  onStatsRecalculated={setStats}
                  onNotify={notify}
                />
              )}
              {activePage === "settings" && (
                <SettingsPage
                  stats={stats}
                  config={config}
                  appInfo={appInfo}
                  pendingUpdate={pendingUpdate}
                  remoteRelease={remoteRelease}
                  remoteUpdateError={remoteUpdateError}
                  checkingUpdate={checkingUpdate}
                  downloadingUpdate={downloadingUpdate}
                  downloadProgress={downloadProgress}
                  applyingUpdate={applyingUpdate}
                  onCheckUpdate={() => void checkUpdate("manual")}
                  onDownloadRemoteUpdate={handleDownloadRemoteUpdate}
                  onApplyUpdate={handleApplyUpdate}
                  onToggleLaunchAtStartup={handleToggleLaunchAtStartup}
                  onSaveConfig={handleSaveConfig}
                  onNotify={notify}
                />
              )}
            </>
          )}
        </div>
      </main>

      <ToastContainer toasts={toasts} onDismiss={dismissToast} />
    </div>
  );
}

export default App;
