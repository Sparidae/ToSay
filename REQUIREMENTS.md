# ToSay 产品与技术需求文档（PRD & Spec）

> **文档状态**：正式版 v1.4（开源发布版）  
> **当前版本**：`0.2.0`<br>
> 首个公开开源版本（MITNC-1.0），新增手动检查 GitHub Releases 更新、下载安装包自动校验 SHA-256 并静默升级，同时自动清理历史跳过的残留安装包，并建立 GitHub Actions CI 与自动发版流。<br>
> `0.1.20` 仅复制的结果保留历史、录音次数、时长及费用，不计入上屏字数或应用排名。补救时若历史保存失败会提示并保留原录音。<br>
> `0.1.19` 后台离线时补救失败录音，若无法复制识别结果，会提示错误并保留原录音供重试。<br>
> `0.1.18` 松开热键时，录音末尾不足 `50ms` 的声音也会计入静音判断，避免漏掉句尾而把整句误判为静音。<br>
> `0.1.17` 个人词库设置 `Claude → Claude Code` 后，已说完整的 `claude Code` 保持原样，单独的 `claude` 仍扩写为 `Claude Code`。`git → Git` 等大小写纠正仍然生效。<br>
> `0.1.16` 修复了默认润色误拦改口、漏检重复否定的问题，并校验最终参数和术语。发送 `Ctrl+V` 前再次核对原窗口，切窗后仅复制并提示。词库删除 `ToSay` 时保留 `tosay`。<br>
> **目标平台**：Windows 10 / 11（x64，无独立 GPU 轻薄本友好）  
> **技术路线**：**单 `.exe` 双模式架构**——默认后台守护模式为 100% 纯原生 Rust + Win32（**零 WebView2、零本地重推理运行时**）；按需管理界面模式 (`ToSay.exe --ui`) 采用 **Tauri v2 + Vite + React + TypeScript + Tailwind CSS（Notion 极简浅色风格）**，关闭窗口即进程退出、100% 释放内存。  
> **核心定位**：极轻、极快、100% 透明可控的个人向 Windows 中文/中英混输编程语音输入工具——**只清口吃与改口，绝不阉割语气与情绪**。

---

## 1. 背景与目标（为什么自建 ToSay）

### 1.1 现有工具的核心痛点
在无独显 Windows 编程场景下，传统常驻 WebView2 语音输入工具存在 5 类硬伤：
1. **资源占用严重失控**：即便纯走云端 API，仍常驻 8 个进程（含 7 个 `msedgewebview2.exe`），占用 ~662 MB 内存、~370 MB 程序体积、>1 GB 历史音频落盘与上百 MB 日志。
2. **去 Slop 提示词黑盒且过度改写**：内置模板把口语强制洗成冷冰冰的书面语，删掉说话人的情绪语气词与口语节奏，且内置 Prompt 在 UI 中完全不可见。
3. **暗箱“习惯学习”反噬体验**：后台 `StyleProfile` 自动统计历史记录并注入隐形规则（如禁止感叹号），且优先级高于基础规则，形成抹平情绪的死循环。
4. **后台隐形消耗 API Token**：即便关闭风格润色，后台仍会悄悄调用付费 LLM API 提取词表，持续偷跑 Token。
5. **功能极度冗余与界面混乱**：捆绑大量个人不需要的模块（本地推理 Worker、语音笔记、截图 OCR、划词翻译、MCP Server、遥测埋点、打字提醒等），核心开关深埋在多层折叠里。

### 1.2 ToSay 的硬性工程指标
| 指标项 | ToSay 目标指标 |
| :--- | :--- |
| **可执行文件形态** | **严格单 `.exe`（`ToSay.exe`）**，体积 **≤ 15 MB**（目标 ≤ 10 MB，LTO + Strip） |
| **常驻守护进程数量** | **1 个原生进程**，**0 个 `msedgewebview2.exe`** |
| **常驻空闲内存** | **≤ 20 MB**（目标 8–15 MB） |
| **关闭 UI 后内存回收** | 关闭 `ToSay.exe --ui` 窗口后，WebView2 与 UI 进程 **100% 退出释放**，后台守护维持 ≤ 20 MB |
| **磁盘数据占用** | **< 10 MB**（仅 6 个干净纯文本/JSON/TOML 文件 + ≤ 5 MB 滚动日志；成功录音零音频落盘，仅全部识别失败时短期暂存待补救音频，补救后即删且硬限 ≤ 5 条 / 20 MB / 48h） |
| **松手出字延迟（纯 ASR）** | **≤ 500 ms**（阿里云百炼实时流式预上传模式） |
| **后台隐形 API 调用** | **0 次**（仅在用户主动录音或点击测试时发请求） |
| **遥测 / 账号 / 订阅** | **完全无遥测、无账号、无云端存储** |

---

## 2. 架构设计：单 `.exe` 双模式（Dual-Mode Single Binary）

### 2.1 模式一：默认后台守护模式（`ToSay.exe`，无 `--ui` 参数）
- 100% 纯 Rust + Win32，**绝不初始化 Tauri 或 WebView2**；
- 通过 Windows 命名互斥量（`Local\ToSayDaemonMutex`）保证单实例运行；
- 承担全部常驻能力：
  - 系统托盘图标与原生 Win32 右键菜单（`Shell_NotifyIconW`）；
  - 全局低级键盘钩子（`WH_KEYBOARD_LL`）；
  - 按需 WASAPI 音频采集（`cpal`）与内存异步轻提示音（`PlaySoundW`）；
  - 云端 ASR（流式/批式）与 LLM 保情绪去 Slop 管线；
  - 无损剪贴板注入与 UIPI 提权窗口检测；
  - 纯 Win32 分层窗口（`UpdateLayeredWindow` + GDI+ 抗锯齿）无焦点迷你状态胶囊浮条；
  - Windows Named Pipe（`\\.\pipe\ToSayDaemonIpc`）本地 IPC 服务端，支持 RPC 与实时事件推送；
  - 配置文件热监听（`notify`），实时重载 `config.toml`、`prompt.txt`、`vocabulary.txt`。

### 2.2 模式二：按需管理界面模式（`ToSay.exe --ui`）
- 点击/双击托盘图标或右键菜单「打开主界面」时由守护进程按需拉起；
- 启动前检查单实例守卫（`Local\ToSayUiMutex`），若主界面已打开则直接将其前置激活并退出新进程；
- 运行 **Tauri v2 + Vite + React + TypeScript + Tailwind CSS**，采用 **Notion 极简浅色美学**（纯白画布 `#FFFFFF`、暖灰侧栏 `#F7F7F5`、细分割线 `#E9E9E7`、克制语义徽章、无重阴影与渐变）；
- 通过 Named Pipe IPC 与后台守护进程实时双向通信（状态同步、即时历史/统计刷新、热重载通知）；
- 用户关闭窗口（`X`）时，`--ui` 进程干净退出，Windows 立即 100% 回收所有 `msedgewebview2.exe` 内存。

### 2.3 数据目录与便携模式自动检测
- **默认数据目录**：`%APPDATA%\ToSay\`；
- **自动便携模式**：若 `ToSay.exe` 同目录下存在 `portable` 标记文件或 `config.toml`，自动切换为程序同目录作为数据目录，方便多机同步与备份；
- **目录内仅维护清晰纯文本/JSON/TOML 数据文件 + 滚动日志目录**：
  1. `config.toml` — 全量配置（热键、音频、提示音、ASR/LLM、自动纠错学习、浮条、注入）
  2. `prompt.txt` — 100% 透明明文去 Slop 提示词（热重载，支持 `{{vocabulary}}` 占位符，程序绝不篡改）
  3. `vocabulary.txt` — 每行一条的个人热词表
  4. `corrections.json` — 结构化上下文纠错规则表（可手动增删改/开关，也可在粘贴后编辑时由独立学习通道自动积累；若规则误触发且用户手动改回原词，0 Token 自动禁用并支持撤销）
  5. `history.jsonl` — 追加写纯文本历史记录（零音频）
  6. `learning_usage.jsonl` — 追加写独立学习调用用量账本（供价目变更时全量回算真实成本）
  7. `stats.json` — 增量更新的本地统计（总览、每日热力图、按应用与模型统计、热词命中统计、按时间版本化官方价目账本核算的真实费用）
  8. `logs/` — 轻量滚动日志（总上限 ≤ 5 MB，强制脱敏 API Key 与 Authorization Header）

### 2.4 明确不做的范围（严格排除）
- 不内置任何第三方语音输入工具的导入按钮或迁移代码；
- 不集成任何本地语音/LLM 推理模型及 GGML/ONNX/Vulkan Worker；
- 不做任何暗箱 `StyleProfile` 习惯学习、自动改写 Prompt 或后台静默提词；
- 正常成功录音绝不落盘任何原始音频（仅当所有重试与跨服务商回退均失败时临时暂存待补救 WAV，补救成功后即删，并受 5 条 / 20 MB / 48h 自动清理上限约束）；
- 不做语音笔记、划词翻译、截图 OCR、音视频批量转写、MCP Server、遥测埋点或打字提醒弹窗。

---

## 3. 功能需求详细规格

### F1. 全局快捷键与录音状态机（P0）
1. **底层热键监听**：基于 Win32 `WH_KEYBOARD_LL` 低级键盘钩子，独立消息循环线程，支持任意用户配置的按键组合（区分左右修饰键及通用 `Ctrl`/`Alt`/`Shift`/`Win`），**吞掉已匹配热键事件**避免 `Ctrl+Space` 误切系统输入法。
2. **三种触发模式**：
   - `single_or_long`（默认）：短按（`< hold_threshold_ms`，默认 `300ms`）单击切换开始/停止；长按（`>= 300ms`）按住说话、松开结束；
   - `hold`：纯按住说话；
   - `toggle`：纯单击切换。
3. **双热键分流**：
   - **主热键（默认 `Ctrl+Space`）**：遵循当前全局 AI 润色开关；
   - **原文直出热键（默认 `Ctrl+Shift+Space`，可在应用内可视化热键录制器自定义或清空）**：强制跳过 LLM，纯 ASR 秒出。
4. **随时取消**：仅在非空闲态（录音/识别/润色中）捕获 **`Esc`** 立即中止本次会话并释放资源；空闲时不吞 `Esc`。
5. **热重载**：修改热键配置后无须重启钩子线程即可原子生效。

### F2. 按需 WASAPI 音频采集与本地轻提示音（P0）
1. **按需采音**：仅在录音开始时打开指定或默认麦克风，停止/取消/异常时立即关闭并释放句柄，免疫系统休眠唤醒与耳机热插拔。
2. **实时重采样与双路缓冲**：采集并重采样为 **16 kHz / 16-bit signed LE / 单声道 PCM**，边采边通过通道推送 PCM 帧（供实时流式 ASR 预上传），同时在内存中暂存缓冲（供批式回退/DeepSeek/OpenAI），识别结束立即释放内存，**零磁盘写入**。
3. **极短/静音保护与轻声增益优化**：自动忽略短于 `min_duration_ms`（默认 `250ms`）或各窗口 RMS 峰值低于静音阈值（默认 `0.008`）的误触；提供可开关的 `soft_voice_boost`（默认开，纯内存 < 1ms 处理，最大 6x 柔和限幅增益），自动拉升轻声口述音量改善 DeepSeek ASR 等批式引擎识别率，界面明确说明适用室内安静场景与嘈杂环境权衡。
   每 `50ms` 计算一次 RMS。录音结束时，若末尾仍有不足一窗的样本，按实际样本数计算 RMS，并与完整窗口一起取最大值。
4. **本地轻提示音**：内置 4 个柔和合成 WAV 提示音（`start`、`stop`、`success`、`error`），支持自定义 `.wav` 路径、全局静音与软件音量缩放（`0%–100%`），异步播放零阻塞，且可在设置页逐项试听。

### F3. 云端 ASR 多后端引擎与三层无感容错（P0）
统一异步 `AsrProvider` / 流式会话抽象，支持托盘与设置页一键切换，并内置**三层递进防丢机制**：
- **第一层（同引擎瞬时自愈）**：批式 ASR 遇半开 keep-alive 脏连接、瞬时断连或 HTTP 5xx 时自动建新连接快速重试 1 次（DNS 断网/鉴权/超限直接跳过，快速进入下一层）；
- **第二层（跨服务商无感回退）**：主引擎失败、限流或超限（如 DeepSeek 超 120s/8 MiB）时，自动复用内存完整 16kHz PCM 按配置的备用顺序（默认自动发现已配密钥的备用引擎，且可无缝复用 DeepSeek 润色密钥）无感切到备用批式引擎完成识别与上屏；
- **第三层（全挂/断网临时暂存与补救）**：仅当全部重试与备用引擎均失败时，将原始 WAV 临时暂存至 `failed_audio/`（硬限最多 5 条 / 20 MiB / 48h 自动清理，**补救成功后立即删除**），通过无焦点浮条 `[重试]`、托盘动态菜单及主界面「待补救录音」面板（支持试听、换引擎重试、删除）随时补救，且校验原前台窗口防误粘贴。
1. **阿里云百炼实时流式（默认主力）**：支持 `qwen3-asr-flash-realtime` 与 `fun-asr-realtime`，WebSocket 边录边推 16kHz PCM，松手发结束帧快速返回最终文本；支持可配置的批式 HTTP 自动回退。
2. **阿里云百炼批式 HTTP**：支持 `qwen3-asr-flash` 等模型。
3. **DeepSeek ASR**：原生对接 `POST https://api.deepseek.com/v1/tools/asr`（16kHz 16-bit PCM WAV），发送前校验 **≤ 120s** 与 **≤ 8 MiB** 硬限制，超限给出清晰中文提示。
4. **OpenAI 兼容通用 ASR**：支持标准 `POST {base_url}/audio/transcriptions` multipart 上传，并传入个人词表作为 `prompt` 提示。

### F4. 两段式独立后处理：流式「保情绪去 Slop」+「自动纠错与新词学习」（P0）
1. **子管线 A — SSE 流式去 Slop（无总时长硬超时）**：
   - **纯明文 `prompt.txt`**：每次加载/热重载直接读取 `prompt.txt`，仅替换显式 `{{vocabulary}}` 占位符，**绝不偷偷篡改 `prompt.txt` 或注入 `StyleProfile`**；
   - **SSE 流式传输 + 仅空闲断流超时**：支持 OpenAI 兼容 `stream: true`，`timeout_ms` 默认 **`0`（不限总时长，长段语音绝不中途误超时）**，新增 `idle_timeout_ms`（默认 `30000ms`，仅在流连续 30 秒零字节卡死时中止并安全回退 ASR 原文）；
   - **浮条实时进度**：流式接收期间浮条实时同步显示输出 Token 计数与已耗时（如 `去 Slop 中 · 28 tok · 1.4s`）；
   - **精细可控参数**：`temperature` 默认 `0.2`、`max_tokens`、`reasoning_effort`（默认 `none`）、`min_chars`（少于 4 字跳过 LLM）；解析 `usage` 记入历史与统计。
2. **子管线 B — 独立自动纠错与新词学习（`corrections.json`，独立开关、独立调用）**：
   - **纠错应用（`correction.apply_enabled`，默认开）**：即使关闭去 Slop，仍可对启用中的上下文纠错规则执行轻量确定性应用；开启去 Slop 时，将高优先级启用规则作为结构化参考传入（不污染 `prompt.txt`）；
   - **粘贴后编辑观察与独立异步学习（`correction.auto_learn_enabled`，默认开）**：注入文本后在可配置观察窗口（默认 `watch_window_ms = 10000ms`）内通过 Windows UI Automation（UIA）轻量监测目标控件中的用户手工修正，静置 `learn_settle_ms`（默认 `2000ms`）后触发**独立异步 LLM 提取调用**（可继承主 LLM 并强制 `reasoning_effort = "none"` / `temperature = 0.1`，或启用独立模型配置），自动提炼上下文纠错规则写入 `corrections.json` 及新增个人热词写入 `vocabulary.txt`，浮条轻提示（`已学纠错：A → B` / `已记新词：X`）；
   - **100% 透明成本核算**：每次独立学习调用的次数、规则/新词产出、Token 与费用全部如实计入 `stats.json`，可在管理界面清晰查看与一键关闭。
3. **开箱默认「保情绪去 Slop」原则**：只清无意义卡顿与明确改口前半句、修正 ASR 错断句与同音编程词；强制保留原始情绪强度、口语助词、感叹号/反问号与原语序；严禁改书面语、严禁擅自拆条列、严禁回答用户问题。

### F5. 可靠文本注入上屏（P0）
1. **前台应用识别**：记录前台目标进程名（如 `windowsterminal.exe`、`weixin.exe`、`antigravity.exe`）。
2. **UIPI 提权检测**：若目标窗口为管理员高完整性级别而 ToSay 为普通权限，自动将文本写入剪贴板并在浮条提示「已复制，请手动 Ctrl+V」。
3. **无损剪贴板粘贴**：带重试地备份原剪贴板文本 → 写入 `CF_UNICODETEXT` → 释放残留修饰键并 `SendInput` 发送 `Ctrl+V` → 延迟可配置时间（默认 `150ms`）后检查剪贴板序列号未变再恢复原内容。

### F6. 纯文本历史记录与本地统计（P0）
1. **`history.jsonl`**：记录 `id`、`timestamp`、`target_app`、`audio_duration_ms`、`asr_provider`、`asr_model`、`asr_latency_ms`、`raw_text`、`polished`、`llm_provider`、`llm_model`、`llm_latency_ms`、`llm_usage`、`final_text`、`fallback_reason`。
2. **`stats.json`**：增量维护累计字数、录音次数、累计时长、平均语速 CPM、估算省时、每日/每周连续使用 Streak、每日热力图明细、按应用分布、按模型平均与 P95 延迟、Token 与费用估算、以及个人热词表命中计数（`vocabulary_hits`，用于按使用频次自动排序热词展示与 ASR/LLM 热词注入优先级）。

### F7. 纯 Win32 迷你浮条、原生托盘与 Notion 风格按需桌面 UI（P0）
1. **Win32 分层抗锯齿浮条**：`WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT`，Notion 浅色纸白胶囊外观，动态音频波形条 + 状态指示灯 + 清晰分阶段的中文状态（ASR 阶段暖琥珀灯显示 `{provider_label} · {secs:.1}s`，LLM 阶段青绿灯重置计时显示 `去 Slop 润色 · {tokens} tok · {secs:.1}s`），空闲时彻底隐藏（0 CPU）。
2. **原生 Win32 托盘图标与菜单（Windows 11 像素对齐矢量风）**：透明底 4 柱圆角声波标志，针对 `16/20/24/32/48/256px` 独立整数像素对齐栅格化，内置深色任务栏纯白图标（资源 ID `32513`）与浅色任务栏深墨图标（资源 ID `32514`），随 Windows 任务栏深浅主题自动切换；右键菜单提供今日摘要、打开主界面（左键双击/默认项）、复制上次结果、复制上次原文、AI 去 Slop 开关、自动学习纠错开关、切换 ASR 引擎子菜单、提示音开关、开机自启开关、打开数据目录、退出 ToSay。
3. **Notion 极简浅色管理界面（5 个核心页面，单概念分区 Tab）**：
   - **概览**：实时后台状态徽章、一键切换润色、核心指标卡、SVG 贡献热力图、14/30 天字数趋势图、Top 目标应用占比、模型消耗明细表；
   - **历史记录**：搜索与多维筛选（目标应用/润色状态/ASR 引擎）、一键复制结果与原文、内联润色前后对照 Diff 视图、待补救失败录音面板；
   - **润色规则**：按「提示词 / 纠错规则 / 个人热词」三大 Tab 清晰分栏，含 100% 透明 `prompt.txt` 编辑器、单句试跑、上下文纠错规则表（`corrections.json`）及按命中频次自动排名的 `vocabulary.txt`；
   - **模型配置**：按「语音识别 / 文本润色 / 自动学习 / 官方价目」四大 Tab 分栏，管理 4 种云端 ASR 引擎与故障回退、LLM 润色参数、自动学习策略与内置时间版本化官方价目账本；
   - **设置**：按「常规 / 快捷键 / 麦克风 / 提示音 / 关于」五大 Tab 分栏；「常规」首位提供即时生效的「开机自动启动」开关（含注册表路径校验与 `StartupApproved` 兼容），其余分栏独立管理热键录制、麦克风采集与保活、轻提示音、软件更新及数据目录。

---

## 4. 安全与稳定性红线

1. **密钥零泄露**：API Key 仅保存在本地 `config.toml`（或环境变量 `DASHSCOPE_API_KEY` / `DEEPSEEK_API_KEY`），所有日志与报错统一脱敏；绝不向仓库、网络第三方或遥测端点上传密钥。
2. **异常绝不卡死**：任何错误或 `Esc` 取消路径必须确保立刻释放麦克风句柄、隐藏浮条、恢复热键状态机至 `Idle`。
3. **版本真值源一致**：`src-tauri/Cargo.toml`、`package.json`、`src-tauri/tauri.conf.json` 与 Rust `APP_VERSION` 常量严格保持一致。
4. **官方 Windows NSIS 安装包、安装程序驱动静默更新与隔离 QA**：
   - 采用 Tauri v2 官方 NSIS Per-User（`currentUser`）安装程序 `ToSay_{version}_x64-setup.exe`（简体中文/英文，免 UAC 提权），原生安装至 `%LOCALAPPDATA%\ToSay\ToSay.exe`，自动生成标准开始菜单快捷方式、桌面快捷方式、Windows「已安装的应用」注册表项与原生 `uninstall.exe`（卸载绝不删除 `%APPDATA%\ToSay\` 用户数据）；
   - 新版本安装包暂存于 `%LOCALAPPDATA%\ToSay\pending-update\`（含 `ToSay_{version}_x64-setup.exe` 与 `meta.json`）；支持在「设置 → 关于」手动点击「检查更新」查询 GitHub Releases、流式下载并强制校验 `SHA256SUMS.txt` 后落盘（绝不后台静默联网）。仅在用户主动点击托盘菜单或设置页「立即更新并重启」时，由轻量自更新助手（`--apply-update --installer ...`）优雅退出旧进程、等待文件锁释放、以 `/S` 静默运行新版官方安装程序完成原子升级、清理暂存包及旧版本残留并拉起新版本，绝不自动打断口述；
   - 支持 `--qa-isolated` / `TOSAY_QA_ISOLATED=1` 与 `TOSAY_DATA_DIR` / `TOSAY_UPDATE_DIR` 隔离模式（独立 Mutex、独立 Named Pipe、独立临时数据目录、跳过全局键盘钩子与托盘），允许在不停止日常守护进程的前提下完整压测新构建。
5. **时间版本化内置官方价目账本与自动历史回算**：
   - 内置带生效时间区间（`effective_from`）及北京时间峰谷折扣（DeepSeek 工作日 09:00–12:00 / 14:00–18:00 正常价，其余时段与周末 5 折）的官方价目账本（`pricing.rs`），不再要求用户手工填写单价；价目版本递增时自动回算 `history.jsonl` + `learning_usage.jsonl` 历史真实花费，并支持界面一键重新核算。
