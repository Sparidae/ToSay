import {
  ArrowUpCircle,
  ChevronDown,
  ChevronRight,
  Download,
  ExternalLink,
  FolderOpen,
  Mic,
  RefreshCw,
  Save,
  ShieldCheck,
  Volume2,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  APP_VERSION,
  type AppConfig,
  type AppInfo,
  type AppInputPreference,
  type UserStats,
  type OverlayPosition,
  type PendingUpdateInfo,
  type RemoteReleaseInfo,
  type SoundCue,
  type TriggerMode,
  type UpdateDownloadProgress,
} from "../types/tosay";
import { api } from "../lib/api";
import { formatTimestamp, getAppFriendlyName } from "../lib/format";
import { HotkeyRecorder } from "../components/HotkeyRecorder";
import {
  NotionTabButton,
  SegmentedControl,
  ToggleSwitch,
} from "../components/NotionControls";

type SettingsTab = "general" | "apps" | "hotkey" | "microphone" | "sounds" | "about";

interface SettingsPageProps {
  config: AppConfig;
  stats: UserStats | null;
  appInfo: AppInfo | null;
  pendingUpdate: PendingUpdateInfo | null;
  remoteRelease: RemoteReleaseInfo | null;
  remoteUpdateError: string | null;
  checkingUpdate: boolean;
  downloadingUpdate: boolean;
  downloadProgress: UpdateDownloadProgress | null;
  applyingUpdate: boolean;
  onCheckUpdate: () => void;
  onDownloadRemoteUpdate: () => Promise<void>;
  onApplyUpdate: () => Promise<void>;
  onToggleLaunchAtStartup: (enabled: boolean) => Promise<boolean>;
  onSaveConfig: (next: AppConfig) => Promise<AppConfig>;
  onNotify: (kind: "success" | "error" | "info", text: string) => void;
}

const GITHUB_REPO_URL = "https://github.com/Sparidae/ToSay";
const GITHUB_RELEASES_URL = "https://github.com/Sparidae/ToSay/releases";

function formatFileSize(bytes: number): string {
  if (bytes <= 0) return "";
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(0)} KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

const SOUND_ROWS: Array<{
  cue: SoundCue;
  field: "start_wav" | "stop_wav" | "success_wav" | "error_wav";
  label: string;
  desc: string;
}> = [
  {
    cue: "start",
    field: "start_wav",
    label: "开始录音",
    desc: "按下热键启动采音时的轻提示",
  },
  {
    cue: "stop",
    field: "stop_wav",
    label: "停止提交",
    desc: "结束录音并提交云端识别",
  },
  {
    cue: "success",
    field: "success_wav",
    label: "上屏成功",
    desc: "最终文本已注入当前光标位置",
  },
  {
    cue: "error",
    field: "error_wav",
    label: "错误提示",
    desc: "网络超时、鉴权失败或音频超限",
  },
];

const TRIGGER_MODE_DESC: Record<TriggerMode, string> = {
  single_or_long:
    "短按（小于阈值）开始/结束切换录音，长按（超过阈值）按住说话松手提交，兼顾短指令和长口述。",
  hold: "按住热键期间录音，松开立刻结束并提交识别，适合快速短句输入。",
  toggle: "按一次开始持续录音，再按一次结束提交，适合长段思考和口述。",
};

function stripInstantFields(cfg: AppConfig): AppConfig {
  const cloned = structuredClone(cfg);
  cloned.general.launch_at_startup = false;
  return cloned;
}

export function SettingsPage({
  config,
  stats,
  appInfo,
  pendingUpdate,
  remoteRelease,
  remoteUpdateError,
  checkingUpdate,
  downloadingUpdate,
  downloadProgress,
  applyingUpdate,
  onCheckUpdate,
  onDownloadRemoteUpdate,
  onApplyUpdate,
  onToggleLaunchAtStartup,
  onSaveConfig,
  onNotify,
}: SettingsPageProps) {
  const [activeTab, setActiveTab] = useState<SettingsTab>("general");
  const [draft, setDraft] = useState<AppConfig>(() => structuredClone(config));
  const [saving, setSaving] = useState(false);
  const [togglingAutostart, setTogglingAutostart] = useState(false);

  const [devices, setDevices] = useState<string[]>([]);
  const [loadingDevices, setLoadingDevices] = useState(false);

  // Sync draft when non-autostart config changes externally (e.g. reload)
  const configSignature = useMemo(
    () => JSON.stringify(stripInstantFields(config)),
    [config]
  );

  useEffect(() => {
    setDraft(structuredClone(config));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [configSignature]);

  const loadDevices = useCallback(async () => {
    setLoadingDevices(true);
    try {
      const list = await api.listInputDevices();
      setDevices(list);
    } catch (err) {
      onNotify("error", `枚举麦克风设备失败：${String(err)}`);
    } finally {
      setLoadingDevices(false);
    }
  }, [onNotify]);

  useEffect(() => {
    void loadDevices();
  }, [loadDevices]);

  const isDirty = useMemo(
    () => JSON.stringify(stripInstantFields(draft)) !== configSignature,
    [draft, configSignature]
  );

  const handleToggleAutostart = async (next: boolean) => {
    setTogglingAutostart(true);
    try {
      await onToggleLaunchAtStartup(next);
    } catch (err) {
      onNotify("error", `设置开机自动启动失败：${String(err)}`);
    } finally {
      setTogglingAutostart(false);
    }
  };

  const handleSave = useCallback(async () => {
    setSaving(true);
    try {
      const payload: AppConfig = {
        ...draft,
        general: {
          ...draft.general,
          launch_at_startup: config.general.launch_at_startup,
        },
      };
      const saved = await onSaveConfig(payload);
      setDraft(structuredClone(saved));
      onNotify("success", "设置已保存，后台服务已热重载");
    } catch (err) {
      onNotify("error", `保存设置失败：${String(err)}`);
    } finally {
      setSaving(false);
    }
  }, [draft, config.general.launch_at_startup, onSaveConfig, onNotify]);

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

  const handlePreviewSound = async (cue: SoundCue) => {
    try {
      if (isDirty) {
        const payload: AppConfig = {
          ...draft,
          general: {
            ...draft.general,
            launch_at_startup: config.general.launch_at_startup,
          },
        };
        const saved = await onSaveConfig(payload);
        setDraft(structuredClone(saved));
      }
      await api.previewSound(cue);
    } catch (err) {
      onNotify("error", `试听提示音失败：${String(err)}`);
    }
  };

  const handleOpenDataDir = async () => {
    try {
      await api.openDataDir();
    } catch (err) {
      onNotify("error", `打开目录失败：${String(err)}`);
    }
  };

  const [appName, setAppName] = useState("");
  const [editingApp, setEditingApp] = useState("");
  const preferences = draft.app_preferences ?? {};
  const exe = appName.trim().toLowerCase();
  const appNames = useMemo(
    () => Object.values(stats?.by_app ?? {})
      .filter(({ app }) => app.endsWith(".exe"))
      .sort((a, b) => b.recordings - a.recordings),
    [stats]
  );

  const updatePreference = (name: string, patch: Partial<AppInputPreference>) => {
    setDraft((prev) => {
      const next = { ...prev.app_preferences };
      next[name] = { ...next[name], ...patch };
      return { ...prev, app_preferences: next };
    });
  };

  const addPreference = () => {
    if (!/^[^\\/:*?"<>|]+\.exe$/.test(exe)) {
      onNotify("error", "请输入程序文件名，例如 code.exe");
      return;
    }
    if (!preferences[exe]) {
      updatePreference(exe, {
        polish: null, copy_only: false, disable_learning: false,
        model: "", prompt: "", vocabulary: [],
      });
    }
    setEditingApp(exe);
    setAppName("");
  };

  const volumePct = Math.round(draft.sounds.volume * 100);

  return (
    <div className="space-y-6">
      {/* Header + Clean Notion Underline Tabs */}
      <header className="space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-4">
          <div className="space-y-1">
            <h1 className="text-[24px] font-semibold tracking-[-0.02em] text-notion-ink leading-tight">
              设置
            </h1>
            <p className="text-[14px] text-notion-muted">
              配置常规选项、应用偏好、快捷键、麦克风和提示音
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
              <span>{saving ? "保存中…" : "保存设置"}</span>
            </button>
          </div>
        </div>

        <div
          role="tablist"
          aria-label="设置分区"
          className="flex items-center gap-6 border-b border-notion-border overflow-x-auto"
        >
          <NotionTabButton
            active={activeTab === "general"}
            onClick={() => setActiveTab("general")}
            label="常规"
          />
          <NotionTabButton
            active={activeTab === "apps"}
            onClick={() => setActiveTab("apps")}
            label="应用偏好"
          />
          <NotionTabButton
            active={activeTab === "hotkey"}
            onClick={() => setActiveTab("hotkey")}
            label="快捷键"
          />
          <NotionTabButton
            active={activeTab === "microphone"}
            onClick={() => setActiveTab("microphone")}
            label="麦克风"
          />
          <NotionTabButton
            active={activeTab === "sounds"}
            onClick={() => setActiveTab("sounds")}
            label="提示音"
            suffix={draft.sounds.enabled ? "已开" : "静音"}
          />
          <NotionTabButton
            active={activeTab === "about"}
            onClick={() => setActiveTab("about")}
            label="关于"
            suffix={
              pendingUpdate ? `v${pendingUpdate.version}` : undefined
            }
            suffixTone={pendingUpdate ? "blue" : "muted"}
          />
        </div>
      </header>

      {/* ================================================================ */}
      {/* Tab 1: General (Autostart first & instant, Overlay, Injection)   */}
      {/* ================================================================ */}
      {activeTab === "general" && (
        <div className="space-y-6">
          {/* System Startup */}
          <section className="space-y-3">
            <h2 className="text-[15px] font-semibold text-notion-ink">
              系统启动
            </h2>
            <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border">
              <SettingRow
                title={
                  <span className="inline-flex items-center gap-2">
                    <span>开机自动启动</span>
                    <span className="rounded bg-[#EDF7F5] border border-[#CBE7E1] px-1.5 py-[1px] text-[11px] font-normal text-notion-green">
                      即时生效
                    </span>
                  </span>
                }
                description="登录 Windows 时自动在后台静默运行纯原生托盘服务（零 WebView2 占用）"
              >
                <ToggleSwitch
                  checked={config.general.launch_at_startup}
                  disabled={togglingAutostart}
                  onChange={(next) => void handleToggleAutostart(next)}
                  label="开机自动启动"
                />
              </SettingRow>
            </div>
          </section>

          {/* Status Overlay */}
          <section className="space-y-3">
            <h2 className="text-[15px] font-semibold text-notion-ink">
              状态浮条
            </h2>
            <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border">
              <SettingRow
                title="无焦点状态浮条"
                description="纯 Win32 原生绘制，仅在录音、识别期间显示，空闲时完全隐藏"
              >
                <ToggleSwitch
                  checked={draft.overlay.enabled}
                  onChange={(next) =>
                    setDraft((prev) => ({
                      ...prev,
                      overlay: { ...prev.overlay, enabled: next },
                    }))
                  }
                  label="启用状态浮条"
                />
              </SettingRow>

              <SettingRow
                title="浮条显示位置"
                description="选择状态胶囊弹出时的基准位置"
              >
                <SegmentedControl<OverlayPosition>
                  size="sm"
                  ariaLabel="状态浮条位置"
                  value={draft.overlay.position}
                  onChange={(pos) =>
                    setDraft((prev) => ({
                      ...prev,
                      overlay: { ...prev.overlay, position: pos },
                    }))
                  }
                  options={[
                    { value: "bottom_center", label: "屏幕底部居中" },
                    { value: "near_cursor", label: "跟随鼠标附近" },
                  ]}
                />
              </SettingRow>
            </div>
          </section>

          {/* Text Injection */}
          <section className="space-y-3">
            <h2 className="text-[15px] font-semibold text-notion-ink">
              文本上屏
            </h2>
            <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border">
              <SettingRow
                title="粘贴后恢复原剪贴板"
                description="发送 Ctrl+V 后延迟恢复旧剪贴板（适配 Windows Terminal、微信、IDE）"
              >
                <div className="flex items-center gap-3">
                  <div className="flex items-center gap-1.5 text-[13px]">
                    <span className="text-notion-muted">延迟</span>
                    <input
                      type="number"
                      min={30}
                      max={1500}
                      step={10}
                      disabled={!draft.injection.restore_clipboard}
                      value={draft.injection.clipboard_restore_delay_ms}
                      onChange={(e) =>
                        setDraft((prev) => ({
                          ...prev,
                          injection: {
                            ...prev.injection,
                            clipboard_restore_delay_ms: Math.max(
                              30,
                              Number(e.target.value) || 150
                            ),
                          },
                        }))
                      }
                      className="w-20 rounded-md border border-notion-border bg-white px-2.5 py-1 font-mono tabular-nums text-[13px] text-notion-ink disabled:opacity-50 focus:border-notion-blue focus:outline-none"
                    />
                    <span className="text-notion-muted font-mono text-[12px]">
                      ms
                    </span>
                  </div>
                  <ToggleSwitch
                    checked={draft.injection.restore_clipboard}
                    onChange={(next) =>
                      setDraft((prev) => ({
                        ...prev,
                        injection: {
                          ...prev.injection,
                          restore_clipboard: next,
                        },
                      }))
                    }
                    label="粘贴后恢复原剪贴板"
                  />
                </div>
              </SettingRow>
            </div>
          </section>

          {/* Stats & History Retention */}
          <section className="space-y-3">
            <h2 className="text-[15px] font-semibold text-notion-ink">
              统计记录
            </h2>
            <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border">
              <SettingRow
                title="打字基准速度"
                description="用于估算概览页「节省时间」的个人键盘打字速度"
              >
                <label className="inline-flex items-center gap-1.5 text-[13px]">
                  <input
                    type="number"
                    min={15}
                    max={250}
                    value={draft.general.typing_speed_cpm}
                    onChange={(e) =>
                      setDraft((prev) => ({
                        ...prev,
                        general: {
                          ...prev.general,
                          typing_speed_cpm: Math.max(
                            15,
                            Number(e.target.value) || 60
                          ),
                        },
                      }))
                    }
                    className="w-20 rounded-md border border-notion-border bg-white px-2.5 py-1 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
                  />
                  <span className="text-notion-muted">字/分</span>
                </label>
              </SettingRow>

              <SettingRow
                title="历史保留上限"
                description="历史记录仅保存纯文本，磁盘占用极低"
              >
                <label className="inline-flex items-center gap-1.5 text-[13px]">
                  <input
                    type="number"
                    min={100}
                    max={100000}
                    step={500}
                    value={draft.history.max_entries}
                    onChange={(e) =>
                      setDraft((prev) => ({
                        ...prev,
                        history: {
                          ...prev.history,
                          max_entries: Math.max(
                            100,
                            Number(e.target.value) || 10000
                          ),
                        },
                      }))
                    }
                    className="w-24 rounded-md border border-notion-border bg-white px-2.5 py-1 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
                  />
                  <span className="text-notion-muted">条</span>
                </label>
              </SettingRow>
            </div>
          </section>
        </div>
      )}

      {activeTab === "apps" && (
        <section className="space-y-4">
          <form
            className="flex items-center gap-2"
            onSubmit={(e) => { e.preventDefault(); addPreference(); }}
          >
            <input
              list="known-apps"
              aria-label="程序文件名"
              placeholder="选择常用应用或输入程序名，如 code.exe"
              className="min-w-0 flex-1 rounded-md border border-notion-border bg-white px-3 py-2 text-[13px] focus:border-notion-blue focus:outline-none"
              value={appName}
              onChange={(e) => setAppName(e.target.value)}
            />
            <datalist id="known-apps">
              {appNames.map(({ app }) => (
                <option key={app} value={app} label={getAppFriendlyName(app)} />
              ))}
            </datalist>
            <button
              type="submit"
              disabled={!exe}
              className="rounded-md border border-notion-border bg-white px-3 py-2 text-[13px] font-medium hover:bg-notion-sidebar disabled:opacity-40"
            >
              {preferences[exe] ? "编辑偏好" : "添加应用"}
            </button>
          </form>
          {Object.keys(preferences).length === 0 && (
            <p className="text-[13px] text-notion-muted">所有应用都使用全局设置。</p>
          )}
          {Object.entries(preferences).map(([name, pref]) => {
            const set = (patch: Partial<AppInputPreference>) => updatePreference(name, patch);
            const friendly = getAppFriendlyName(name);
            const isOpen = editingApp === name;
            const policy = pref.polish === null ? "跟随全局" : pref.polish ? "润色" : "原文";
            return (
              <div key={name} className="rounded-lg border border-notion-border bg-white">
                <button
                  type="button"
                  aria-expanded={isOpen}
                  className="flex w-full items-center gap-3 px-4 py-3 text-left text-[13px] hover:bg-notion-sidebar"
                  onClick={() => setEditingApp(isOpen ? "" : name)}
                >
                  {isOpen ? <ChevronDown size={15} /> : <ChevronRight size={15} />}
                  <span className="min-w-0 flex-1 truncate font-medium">{friendly}
                    {friendly !== name && <span className="ml-2 text-notion-muted">{name}</span>}
                  </span>
                  <span className="text-notion-muted">
                    {[policy, pref.copy_only && "仅复制", pref.disable_learning && "不学习"].filter(Boolean).join(" · ")}
                  </span>
                </button>
                {isOpen && (
                  <div className="space-y-4 border-t border-notion-border p-4 text-[13px]">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span>主快捷键</span>
                      <SegmentedControl
                        size="sm"
                        ariaLabel="主快捷键润色偏好"
                        value={pref.polish === null ? "inherit" : String(pref.polish)}
                        onChange={(v) => set({ polish: v === "inherit" ? null : v === "true" })}
                        options={[
                          { value: "inherit", label: "跟随全局" },
                          { value: "true", label: "润色" },
                          { value: "false", label: "原文直出" },
                        ]}
                      />
                    </div>
                    <div className="flex items-center justify-between">
                      仅复制，不自动粘贴
                      <ToggleSwitch checked={pref.copy_only} onChange={(value) => set({ copy_only: value })} label="仅复制" />
                    </div>
                    <div className="flex items-center justify-between">
                      禁用自动学习
                      <ToggleSwitch checked={pref.disable_learning} onChange={(value) => set({ disable_learning: value })} label="禁用自动学习" />
                    </div>
                    <details className="space-y-3">
                      <summary className="cursor-pointer text-notion-muted">
                        模型、提示词和热词{(pref.model || pref.prompt || pref.vocabulary.length > 0) && " · 已自定义"}
                      </summary>
                      <label className="block">
                        当前服务商的润色模型
                        <input
                          className="mt-1.5 w-full rounded-md border border-notion-border px-3 py-2 font-mono focus:border-notion-blue focus:outline-none"
                          value={pref.model}
                          placeholder={draft.llm.model}
                          onChange={(e) => set({ model: e.target.value })}
                        />
                      </label>
                      <label className="block">
                        润色提示词
                        <textarea
                          className="mt-1.5 w-full rounded-md border border-notion-border px-3 py-2 focus:border-notion-blue focus:outline-none"
                          value={pref.prompt}
                          rows={4}
                          placeholder="留空使用全局提示词。用 {{vocabulary}} 插入热词。"
                          onChange={(e) => set({ prompt: e.target.value })}
                        />
                      </label>
                      <label className="block">
                        追加热词
                        <textarea
                          className="mt-1.5 w-full rounded-md border border-notion-border px-3 py-2 focus:border-notion-blue focus:outline-none"
                          value={pref.vocabulary.join("\n")}
                          rows={3}
                          placeholder="每行一个，保留全局热词"
                          onChange={(e) => set({ vocabulary: e.target.value.split("\n") })}
                          onBlur={() => set({ vocabulary: pref.vocabulary.map((w) => w.trim()).filter(Boolean) })}
                        />
                      </label>
                    </details>
                    <button
                      type="button"
                      className="text-red-600 hover:underline"
                      onClick={() => {
                        const next = { ...preferences };
                        delete next[name];
                        setDraft((prev) => ({ ...prev, app_preferences: next }));
                        setEditingApp("");
                      }}
                    >
                      移除此应用偏好
                    </button>
                  </div>
                )}
              </div>
            );
          })}
        </section>
      )}

      {/* ================================================================ */}
      {/* Tab 2: Global Hotkeys                                            */}
      {/* ================================================================ */}
      {activeTab === "hotkey" && (
        <section className="space-y-4">
          <div>
            <h2 className="text-[15px] font-semibold text-notion-ink">
              全局快捷键
            </h2>
            <p className="text-[13px] text-notion-muted mt-0.5">
              点击按键框直接录制任意组合键或单修饰键（如 RightAlt）；底层钩子会自动吞掉 Ctrl+Space 避免触发输入法切换
            </p>
          </div>

          <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border">
            <SettingRow
              title="主录音热键"
              description="遵循当前应用的润色偏好，未设置时跟随全局开关"
            >
              <HotkeyRecorder
                value={draft.hotkey.primary}
                defaultValue="Ctrl+Space"
                onChange={(next) => {
                  if (!next) return;
                  setDraft((prev) => ({
                    ...prev,
                    hotkey: { ...prev.hotkey, primary: next },
                  }));
                }}
              />
            </SettingRow>

            <SettingRow
              title="原文直出热键（可选）"
              description="跳过 LLM 润色直接输出云端 ASR 原文，适合短词秒出"
            >
              <HotkeyRecorder
                value={draft.hotkey.raw_asr}
                allowEmpty
                defaultValue="Ctrl+Shift+Space"
                placeholder="未启用（点击录制）"
                onChange={(next) =>
                  setDraft((prev) => ({
                    ...prev,
                    hotkey: { ...prev.hotkey, raw_asr: next },
                  }))
                }
              />
            </SettingRow>

            <SettingRow
              title="取消热键"
              description="录音或识别时取消本段，润色时改用原文。录下一段时，按 Shift+Esc 跳过最早一段润色。"
            >
              <HotkeyRecorder
                value={draft.hotkey.cancel}
                allowEscape
                defaultValue="Esc"
                onChange={(next) => {
                  if (!next) return;
                  setDraft((prev) => ({
                    ...prev,
                    hotkey: { ...prev.hotkey, cancel: next },
                  }));
                }}
              />
            </SettingRow>

            <div className="px-5 py-4 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div>
                  <div className="text-[14px] font-medium text-notion-ink">
                    触发模式
                  </div>
                  <div className="text-[12px] text-notion-muted mt-0.5">
                    {TRIGGER_MODE_DESC[draft.hotkey.trigger_mode]}
                  </div>
                </div>
                <SegmentedControl<TriggerMode>
                  size="sm"
                  ariaLabel="热键触发模式"
                  value={draft.hotkey.trigger_mode}
                  onChange={(mode) =>
                    setDraft((prev) => ({
                      ...prev,
                      hotkey: { ...prev.hotkey, trigger_mode: mode },
                    }))
                  }
                  options={[
                    { value: "single_or_long", label: "单击 / 长按双模式" },
                    { value: "hold", label: "纯按住说话" },
                    { value: "toggle", label: "纯单击切换" },
                  ]}
                />
              </div>

              {draft.hotkey.trigger_mode === "single_or_long" && (
                <div className="pt-2 space-y-1.5">
                  <div className="flex items-center justify-between text-[13px]">
                    <label
                      htmlFor="hold-threshold"
                      className="text-notion-muted"
                    >
                      长按判定阈值
                    </label>
                    <span className="font-mono tabular-nums text-notion-ink font-medium">
                      {draft.hotkey.hold_threshold_ms}ms
                    </span>
                  </div>
                  <input
                    id="hold-threshold"
                    type="range"
                    min={150}
                    max={600}
                    step={25}
                    value={draft.hotkey.hold_threshold_ms}
                    onChange={(e) =>
                      setDraft((prev) => ({
                        ...prev,
                        hotkey: {
                          ...prev.hotkey,
                          hold_threshold_ms: Number(e.target.value),
                        },
                      }))
                    }
                    className="w-full notion-slider"
                  />
                  <div className="flex justify-between text-[11px] font-mono text-notion-subtle">
                    <span>150ms</span>
                    <span>推荐 300ms</span>
                    <span>600ms</span>
                  </div>
                </div>
              )}
            </div>
          </div>
        </section>
      )}

      {/* ================================================================ */}
      {/* Tab 3: Microphone                                                */}
      {/* ================================================================ */}
      {activeTab === "microphone" && (
        <section className="space-y-4">
          <div>
            <h2 className="text-[15px] font-semibold text-notion-ink">
              麦克风采集
            </h2>
            <p className="text-[13px] text-notion-muted mt-0.5">
              按需通过 WASAPI 采音；支持短时热待机免冷启延迟，空闲超时自动彻底释放句柄
            </p>
          </div>

          <div className="rounded-lg border border-notion-border bg-white divide-y divide-notion-border">
            <SettingRow
              title="输入设备"
              description="推荐跟随系统默认设备，插拔蓝牙或 USB 耳机自动切换"
            >
              <div className="flex items-center gap-2 min-w-[260px]">
                <div className="relative flex-1">
                  <Mic className="w-3.5 h-3.5 text-notion-subtle absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none" />
                  <select
                    aria-label="选择麦克风输入设备"
                    value={draft.audio.input_device ?? ""}
                    onChange={(e) =>
                      setDraft((prev) => ({
                        ...prev,
                        audio: {
                          ...prev.audio,
                          input_device: e.target.value || null,
                        },
                      }))
                    }
                    className="w-full rounded-md border border-notion-border bg-white pl-8 pr-3 py-1.5 text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
                  >
                    <option value="">跟随系统默认设备</option>
                    {draft.audio.input_device &&
                      !devices.includes(draft.audio.input_device) && (
                        <option value={draft.audio.input_device}>
                          {draft.audio.input_device}（当前未接入）
                        </option>
                      )}
                    {devices.map((dev) => (
                      <option key={dev} value={dev}>
                        {dev}
                      </option>
                    ))}
                  </select>
                </div>
                <button
                  type="button"
                  onClick={() => void loadDevices()}
                  title="重新枚举音频设备"
                  aria-label="重新枚举音频设备"
                  className="h-8 w-8 rounded-md border border-notion-border bg-white text-notion-muted hover:text-notion-ink hover:bg-notion-sidebar inline-flex items-center justify-center transition-colors duration-150"
                >
                  <RefreshCw
                    className={`w-3.5 h-3.5 ${
                      loadingDevices ? "animate-spin" : ""
                    }`}
                  />
                </button>
              </div>
            </SettingRow>

            {/* Warm Mic Standby */}
            <div className="px-5 py-4 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-4">
                <div className="min-w-[200px] flex-1">
                  <div className="text-[14px] font-medium text-notion-ink flex items-center gap-2">
                    <span>短时保活（免冷启延迟）</span>
                    {![0, 30, 60, 120].includes(
                      draft.audio.retain_mic_idle_secs
                    ) && (
                      <span className="rounded bg-notion-sidebar border border-notion-border px-1.5 py-0.5 font-mono tabular-nums text-[11px] font-normal text-notion-muted">
                        自定义 {draft.audio.retain_mic_idle_secs}s
                      </span>
                    )}
                  </div>
                  <div className="text-[12px] text-notion-muted mt-0.5 leading-relaxed">
                    录音结束后短暂保持采音流热待机，窗口内再次按热键即刻起音；超时后自动彻底释放
                  </div>
                </div>
                <SegmentedControl<string>
                  size="sm"
                  ariaLabel="麦克风短时保活时长"
                  value={String(draft.audio.retain_mic_idle_secs)}
                  onChange={(val) =>
                    setDraft((prev) => ({
                      ...prev,
                      audio: {
                        ...prev.audio,
                        retain_mic_idle_secs: Number(val),
                      },
                    }))
                  }
                  options={[
                    { value: "0", label: "关闭（立即释放）" },
                    { value: "30", label: "30 秒" },
                    { value: "60", label: "60 秒（推荐）" },
                    { value: "120", label: "120 秒" },
                  ]}
                />
              </div>

              <div className="rounded-md border border-notion-border bg-notion-sidebar/70 px-3.5 py-2.5 text-[12px] text-notion-muted space-y-1 leading-relaxed">
                <div>
                  <span className="font-medium text-notion-green">
                    起音优化：
                  </span>
                  保活窗口内再次按热键仅{" "}
                  <span className="font-mono text-notion-ink">0-15ms</span>{" "}
                  零冷启动，并自动兜住按键前{" "}
                  <span className="font-mono text-notion-ink">
                    {draft.audio.pre_roll_ms ?? 150}ms
                  </span>{" "}
                  预录缓冲；冷启动时自动等待首帧采音到位再弹出胶囊，批式识别补{" "}
                  <span className="font-mono text-notion-ink">
                    {draft.audio.leading_silence_ms ?? 120}ms
                  </span>{" "}
                  头部静音防首字吞音。
                </div>
                <div>
                  <span className="font-medium text-notion-amber">
                    代价说明：
                  </span>
                  保活倒计时期间 Windows 任务栏会短暂显示麦克风占用图标（约{" "}
                  <span className="font-mono text-notion-ink">0.2%-0.5%</span>{" "}
                  CPU），超时后立刻释放回归{" "}
                  <span className="font-mono text-notion-ink">0</span> 占用。
                </div>
              </div>
            </div>

            {/* Misclick / Silence Filter */}
            <div className="px-5 py-4 grid grid-cols-1 sm:grid-cols-2 gap-5">
              <div className="space-y-1.5">
                <div className="flex items-center justify-between text-[13px]">
                  <span className="font-medium text-notion-ink">
                    最短有效录音时长 (ms)
                  </span>
                  <span className="font-mono tabular-nums text-notion-muted">
                    {draft.audio.min_duration_ms}ms
                  </span>
                </div>
                <input
                  type="number"
                  min={50}
                  max={2000}
                  step={50}
                  value={draft.audio.min_duration_ms}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      audio: {
                        ...prev.audio,
                        min_duration_ms: Math.max(
                          50,
                          Number(e.target.value) || 250
                        ),
                      },
                    }))
                  }
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
                />
                <p className="text-[12px] text-notion-subtle">
                  短于此时长的误触直接静默取消，不发送 API 请求
                </p>
              </div>

              <div className="space-y-1.5">
                <div className="flex items-center justify-between text-[13px]">
                  <span className="font-medium text-notion-ink">
                    静音过滤能量阈值 (RMS)
                  </span>
                  <span className="font-mono tabular-nums text-notion-muted">
                    {draft.audio.silence_rms_threshold.toFixed(3)}
                  </span>
                </div>
                <input
                  type="number"
                  min={0}
                  max={0.2}
                  step={0.002}
                  value={draft.audio.silence_rms_threshold}
                  onChange={(e) =>
                    setDraft((prev) => ({
                      ...prev,
                      audio: {
                        ...prev.audio,
                        silence_rms_threshold: Math.max(
                          0,
                          Number(e.target.value) || 0
                        ),
                      },
                    }))
                  }
                  className="w-full rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono tabular-nums text-[13px] text-notion-ink focus:border-notion-blue focus:outline-none"
                />
                <p className="text-[12px] text-notion-subtle">
                  全程低于此音量阈值视为静音跳过，防止识别幻觉
                </p>
              </div>
            </div>

            {/* Soft Voice Boost */}
            <div className="px-5 py-4 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-4">
                <div className="min-w-[200px] flex-1">
                  <div className="text-[14px] font-medium text-notion-ink">
                    轻声增益优化
                  </div>
                  <div className="text-[12px] text-notion-muted mt-0.5 leading-relaxed">
                    自动拉升轻声/低音口述音量（最高 +15.5 dB 柔和防削波），显著改善 DeepSeek ASR 等批式引擎的小声识别准度
                  </div>
                </div>
                <ToggleSwitch
                  checked={draft.audio.soft_voice_boost}
                  onChange={(next) =>
                    setDraft((prev) => ({
                      ...prev,
                      audio: { ...prev.audio, soft_voice_boost: next },
                    }))
                  }
                  label="轻声增益优化"
                />
              </div>

              <div className="rounded-md border border-notion-border bg-notion-sidebar/70 px-3.5 py-2.5 text-[12px] text-notion-muted space-y-1 leading-relaxed">
                <div>
                  <span className="font-medium text-notion-ink">
                    耗时代价：
                  </span>
                  本地内存处理仅增加约{" "}
                  <span className="font-mono text-notion-ink">0.2-1ms</span>{" "}
                  延迟，体感几乎无感（阿里云实时流式自带云端增益，不受影响）。
                </div>
                <div>
                  <span className="font-medium text-notion-green">
                    推荐场景：
                  </span>
                  安静的室内、书房或夜间轻声说话。
                </div>
                <div>
                  <span className="font-medium text-notion-amber">
                    不推荐场景：
                  </span>
                  咖啡馆、通勤、户外或风扇噪音较大的环境（增益会连带放大背景底噪，建议此时关闭）。
                </div>
              </div>
            </div>
          </div>
        </section>
      )}

      {/* ================================================================ */}
      {/* Tab 4: Sound Cues                                                */}
      {/* ================================================================ */}
      {activeTab === "sounds" && (
        <section className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div>
              <h2 className="text-[15px] font-semibold text-notion-ink">
                本地轻提示音
              </h2>
              <p className="text-[13px] text-notion-muted mt-0.5">
                内置柔和短音效，异步内存播放零阻塞；可选填入自定义 .wav 路径覆盖
              </p>
            </div>
            <label className="inline-flex items-center gap-2.5 text-[13px] font-medium text-notion-ink cursor-pointer">
              <span>启用提示音</span>
              <ToggleSwitch
                checked={draft.sounds.enabled}
                onChange={(next) =>
                  setDraft((prev) => ({
                    ...prev,
                    sounds: { ...prev.sounds, enabled: next },
                  }))
                }
                label="启用本地轻提示音"
              />
            </label>
          </div>

          <div
            className={`rounded-lg border border-notion-border bg-white divide-y divide-notion-border transition-opacity duration-150 ${
              draft.sounds.enabled ? "opacity-100" : "opacity-60"
            }`}
          >
            {/* Volume Slider */}
            <div className="px-5 py-4 space-y-2">
              <div className="flex items-center justify-between text-[13px]">
                <label
                  htmlFor="sound-volume"
                  className="font-medium text-notion-ink"
                >
                  提示音量
                </label>
                <span className="font-mono tabular-nums text-notion-ink font-medium">
                  {volumePct}%
                </span>
              </div>
              <input
                id="sound-volume"
                type="range"
                min={0}
                max={100}
                step={5}
                value={volumePct}
                onChange={(e) =>
                  setDraft((prev) => ({
                    ...prev,
                    sounds: {
                      ...prev.sounds,
                      volume: Number(e.target.value) / 100,
                    },
                  }))
                }
                className="w-full notion-slider"
              />
            </div>

            {/* Independent Start Cue Toggle */}
            <SettingRow
              title="开始录音提示音"
              description="笔记本外放场景若觉得开头易触发回声消除（AEC）压低首字音量，可单独关闭开始提示音，保留结束、上屏提示音。"
            >
              <ToggleSwitch
                checked={draft.sounds.play_start_cue}
                disabled={!draft.sounds.enabled}
                onChange={(next) =>
                  setDraft((prev) => ({
                    ...prev,
                    sounds: { ...prev.sounds, play_start_cue: next },
                  }))
                }
                label="开始录音提示音"
              />
            </SettingRow>

            {/* 4 Individual Sound Cue Rows */}
            {SOUND_ROWS.map((row) => {
              const mutedStartRow =
                row.cue === "start" && !draft.sounds.play_start_cue;
              return (
                <div
                  key={row.cue}
                  className={`px-5 py-3 flex flex-wrap items-center gap-3 transition-opacity duration-150 ${
                    mutedStartRow ? "opacity-55" : ""
                  }`}
                >
                  <div className="w-44 shrink-0">
                    <div className="text-[13px] font-medium text-notion-ink flex items-center gap-1.5">
                      <span>{row.label}</span>
                      {mutedStartRow && (
                        <span className="rounded bg-notion-sidebar border border-notion-border px-1.5 py-0.2 text-[10px] font-normal text-notion-subtle">
                          已静音
                        </span>
                      )}
                    </div>
                    <div className="text-[12px] text-notion-subtle">
                      {row.desc}
                    </div>
                  </div>

                  <input
                    type="text"
                    value={draft.sounds[row.field] ?? ""}
                    onChange={(e) =>
                      setDraft((prev) => ({
                        ...prev,
                        sounds: {
                          ...prev.sounds,
                          [row.field]: e.target.value.trim()
                            ? e.target.value
                            : null,
                        },
                      }))
                    }
                    placeholder="留空使用内置轻提示音（可选填自定义 .wav 文件路径）"
                    className="flex-1 min-w-[200px] rounded-md border border-notion-border bg-white px-3 py-1.5 font-mono text-[12px] text-notion-ink placeholder:font-sans placeholder:text-notion-subtle focus:border-notion-blue focus:outline-none"
                  />

                  <button
                    type="button"
                    onClick={() => void handlePreviewSound(row.cue)}
                    className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-notion-sidebar px-3 py-1.5 text-[12px] font-medium text-notion-ink hover:bg-notion-hover transition-colors duration-150 shrink-0"
                  >
                    <Volume2 className="w-3.5 h-3.5 text-notion-muted" />
                    <span>试听</span>
                  </button>
                </div>
              );
            })}
          </div>
        </section>
      )}

      {/* ================================================================ */}
      {/* Tab 5: About (Software Version, Local Update, Data Directory)    */}
      {/* ================================================================ */}
      {activeTab === "about" && (
        <div className="space-y-6">
          <section className="space-y-3">
            <div>
              <h2 className="text-[15px] font-semibold text-notion-ink">
                软件版本
              </h2>
              <p className="text-[13px] text-notion-muted mt-0.5">
                日常零后台静默联网；点击「检查更新」时才会连接 GitHub Releases 比对版本，并支持自动校验 SHA256 后一键静默升级。
              </p>
            </div>

            <div className="rounded-lg border border-notion-border bg-white px-5 py-4 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="space-y-0.5">
                  <div className="text-[14px] font-medium text-notion-ink flex items-center gap-2">
                    <span>当前版本</span>
                    <span className="font-mono text-[13px] text-notion-ink">
                      v{appInfo?.version ?? APP_VERSION}
                    </span>
                    <span className="rounded bg-notion-sidebar border border-notion-border px-1.5 py-0.5 text-[11px] font-normal text-notion-muted">
                      MITNC-1.0
                    </span>
                  </div>
                  <div className="text-[12px] text-notion-muted">
                    {pendingUpdate
                      ? `检测到已就绪的新版本 v${pendingUpdate.version}（点击后自动静默升级并重启）`
                      : remoteRelease
                      ? `GitHub Releases 已发布新版本 v${remoteRelease.version}，可应用内下载校验或前往页面查看`
                      : "不会自动后台联网或重启；随时可手动检查 GitHub Releases 与本地更新目录"}
                  </div>
                </div>

                <div className="flex items-center gap-2 shrink-0">
                  <button
                    type="button"
                    onClick={() =>
                      void api
                        .openExternalUrl(GITHUB_REPO_URL)
                        .catch((err) =>
                          onNotify("error", `打开仓库页面失败：${String(err)}`)
                        )
                    }
                    className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-notion-sidebar px-3 py-1.5 text-[13px] text-notion-ink hover:bg-notion-hover transition-colors duration-150"
                  >
                    <ExternalLink className="w-3.5 h-3.5 text-notion-muted" />
                    <span>GitHub</span>
                  </button>

                  <button
                    type="button"
                    disabled={
                      checkingUpdate || downloadingUpdate || applyingUpdate
                    }
                    onClick={onCheckUpdate}
                    className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-white px-3 py-1.5 text-[13px] text-notion-ink hover:bg-notion-sidebar disabled:opacity-50 transition-colors duration-150"
                  >
                    <RefreshCw
                      className={`w-3.5 h-3.5 text-notion-muted ${
                        checkingUpdate ? "animate-spin" : ""
                      }`}
                    />
                    <span>{checkingUpdate ? "检查中…" : "检查更新"}</span>
                  </button>
                </div>
              </div>

              {remoteUpdateError && (
                <div className="rounded-md border border-[#F3D2CF] bg-[#FDF6F6] px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2 text-[12px] text-[#B43C32]">
                  <span className="break-words">{remoteUpdateError}</span>
                  <button
                    type="button"
                    onClick={() =>
                      void api
                        .openExternalUrl(GITHUB_RELEASES_URL)
                        .catch(() => {})
                    }
                    className="inline-flex items-center gap-1 underline hover:opacity-80 shrink-0"
                  >
                    <span>前往 GitHub Releases</span>
                    <ExternalLink className="w-3 h-3" />
                  </button>
                </div>
              )}

              {remoteRelease && (
                <div className="rounded-md border border-notion-border bg-notion-sidebar/60 px-4 py-3 space-y-3">
                  <div className="flex flex-wrap items-start justify-between gap-3">
                    <div className="min-w-0 flex-1 space-y-1">
                      <div className="flex flex-wrap items-center gap-2 text-[13px]">
                        <span className="font-medium text-notion-ink">
                          发现 GitHub 新版本 v{remoteRelease.version}
                        </span>
                        {remoteRelease.installer_size > 0 && (
                          <span className="font-mono text-[11px] text-notion-muted">
                            {formatFileSize(remoteRelease.installer_size)}
                          </span>
                        )}
                        {remoteRelease.sha256_url && (
                          <span className="inline-flex items-center gap-1 rounded bg-white border border-notion-border px-1.5 py-0.5 text-[11px] text-notion-green">
                            <ShieldCheck className="w-3 h-3" />
                            <span>SHA256 校验</span>
                          </span>
                        )}
                        {remoteRelease.published_at && (
                          <span className="font-mono text-[11px] text-notion-subtle">
                            发布于 {formatTimestamp(remoteRelease.published_at)}
                          </span>
                        )}
                      </div>
                      {remoteRelease.notes && (
                        <p className="text-[12px] text-notion-muted leading-relaxed whitespace-pre-line break-words max-h-28 overflow-y-auto">
                          {remoteRelease.notes}
                        </p>
                      )}
                    </div>

                    <div className="flex items-center gap-2 shrink-0">
                      <button
                        type="button"
                        onClick={() =>
                          void api
                            .openExternalUrl(remoteRelease.html_url)
                            .catch((err) =>
                              onNotify(
                                "error",
                                `打开发布页面失败：${String(err)}`
                              )
                            )
                        }
                        className="inline-flex items-center gap-1 rounded-md border border-notion-border bg-white px-2.5 py-1.5 text-[12px] text-notion-ink hover:bg-notion-hover transition-colors duration-150"
                      >
                        <ExternalLink className="w-3.5 h-3.5 text-notion-muted" />
                        <span>查看说明</span>
                      </button>

                      <button
                        type="button"
                        disabled={downloadingUpdate || applyingUpdate}
                        onClick={() => void onDownloadRemoteUpdate()}
                        className="inline-flex items-center gap-1.5 rounded-md bg-notion-blue px-3.5 py-1.5 text-[13px] font-medium text-white hover:bg-[#1B6EC2] disabled:opacity-50 transition-colors duration-150"
                      >
                        <Download className="w-3.5 h-3.5" />
                        <span>
                          {downloadingUpdate
                            ? downloadProgress?.stage === "verifying"
                              ? "正在校验 SHA256…"
                              : downloadProgress?.stage === "staging"
                              ? "正在准备更新…"
                              : downloadProgress?.percent != null
                              ? `下载中 ${downloadProgress.percent}%`
                              : "正在下载…"
                            : "下载并校验更新"}
                        </span>
                      </button>
                    </div>
                  </div>

                  {downloadingUpdate && downloadProgress && (
                    <div className="space-y-1">
                      <div className="h-1.5 w-full rounded-full bg-notion-border overflow-hidden">
                        <div
                          className="h-full bg-notion-blue transition-all duration-150"
                          style={{
                            width: `${downloadProgress.percent ?? 100}%`,
                          }}
                        />
                      </div>
                      <div className="flex items-center justify-between text-[11px] font-mono text-notion-subtle">
                        <span>
                          {downloadProgress.stage === "verifying"
                            ? "正在核验 SHA-256 摘要…"
                            : downloadProgress.stage === "staging"
                            ? "正在写入本地待更新目录…"
                            : `已下载 ${formatFileSize(
                                downloadProgress.downloaded_bytes
                              )}${
                                downloadProgress.total_bytes
                                  ? ` / ${formatFileSize(
                                      downloadProgress.total_bytes
                                    )}`
                                  : ""
                              }`}
                        </span>
                        {downloadProgress.percent != null && (
                          <span>{downloadProgress.percent}%</span>
                        )}
                      </div>
                    </div>
                  )}
                </div>
              )}

              {pendingUpdate && (
                <div className="rounded-md border border-[#CFE3F8] bg-[#F4F9FE] px-4 py-3 flex flex-wrap items-center justify-between gap-3">
                  <div className="min-w-0 flex-1 space-y-1">
                    <div className="flex flex-wrap items-center gap-2 text-[13px]">
                      <span className="font-medium text-[#1D68B8]">
                        新版本 v{pendingUpdate.version} 已就绪
                      </span>
                      {pendingUpdate.is_installer && (
                        <span className="rounded bg-white border border-[#CFE3F8] px-1.5 py-0.5 text-[11px] text-[#1D68B8]">
                          官方安装程序
                        </span>
                      )}
                      {pendingUpdate.staged_at && (
                        <span className="font-mono text-[11px] text-notion-subtle">
                          暂存于 {formatTimestamp(pendingUpdate.staged_at)}
                        </span>
                      )}
                    </div>
                    {pendingUpdate.notes && (
                      <p className="text-[12px] text-notion-ink leading-relaxed whitespace-pre-line break-words max-h-24 overflow-y-auto">
                        {pendingUpdate.notes}
                      </p>
                    )}
                  </div>

                  <button
                    type="button"
                    disabled={applyingUpdate || downloadingUpdate}
                    onClick={() => void onApplyUpdate()}
                    className="inline-flex items-center gap-1.5 rounded-md bg-notion-blue px-3.5 py-1.5 text-[13px] font-medium text-white hover:bg-[#1B6EC2] disabled:opacity-50 transition-colors duration-150 shrink-0"
                  >
                    <ArrowUpCircle className="w-3.5 h-3.5" />
                    <span>
                      {applyingUpdate
                        ? "正在静默升级并重启…"
                        : "立即更新并重启"}
                    </span>
                  </button>
                </div>
              )}
            </div>
          </section>

          <section className="space-y-3">
            <h2 className="text-[15px] font-semibold text-notion-ink">
              本地数据
            </h2>

            <div className="rounded-lg border border-notion-border bg-notion-sidebar/50 px-5 py-4 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="min-w-0 space-y-1">
                  <div className="flex items-center gap-2 text-[12px] text-notion-muted">
                    <span>
                      {appInfo?.is_portable
                        ? "便携模式（程序同目录）"
                        : "标准目录 (%APPDATA%\\ToSay)"}
                    </span>
                    <span>·</span>
                    <span className="font-mono">
                      v{appInfo?.version ?? APP_VERSION}
                    </span>
                  </div>
                  <div className="font-mono text-[13px] text-notion-ink break-all">
                    {appInfo?.data_dir ?? "正在读取路径…"}
                  </div>
                </div>

                <button
                  type="button"
                  onClick={() => void handleOpenDataDir()}
                  className="inline-flex items-center gap-1.5 rounded-md border border-notion-border bg-white px-3.5 py-1.5 text-[13px] font-medium text-notion-ink hover:bg-notion-hover transition-colors duration-150 shrink-0"
                >
                  <FolderOpen className="w-3.5 h-3.5 text-notion-muted" />
                  <span>打开数据目录</span>
                </button>
              </div>

              <div className="flex flex-wrap gap-x-4 gap-y-1 pt-2 border-t border-notion-border text-[12px] font-mono text-notion-muted">
                <span>config.toml</span>
                <span>prompt.txt</span>
                <span>vocabulary.txt</span>
                <span>pending_vocabulary.json</span>
                <span>suppressed_vocabulary.json</span>
                <span>corrections.json</span>
                <span>suppressed_corrections.json</span>
                <span>history.jsonl</span>
                <span>learning_usage.jsonl</span>
                <span>stats.json</span>
              </div>
            </div>
          </section>
        </div>
      )}
    </div>
  );
}

function SettingRow({
  title,
  description,
  children,
}: {
  title: React.ReactNode;
  description: string;
  children: React.ReactNode;
}) {
  return (
    <div className="px-5 py-4 flex flex-wrap items-center justify-between gap-4">
      <div className="min-w-[200px] flex-1">
        <div className="text-[14px] font-medium text-notion-ink">{title}</div>
        <div className="text-[12px] text-notion-muted mt-0.5 leading-relaxed">
          {description}
        </div>
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}
