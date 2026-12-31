<div align="center">

# ToSay

**极轻、极快、100% 透明可控的 Windows 编程语音输入工具**  
*只清口吃与改口，绝不阉割语气与情绪。*

[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-0078D6?style=flat-square)](#快速开始)
[![Stack](https://img.shields.io/badge/Built%20with-Rust%20%2B%20Win32%20%2B%20Tauri%20v2-F74C00?style=flat-square)](#架构设计)
[![Release](https://img.shields.io/github/v/release/Sparidae/ToSay?style=flat-square&label=Release)](https://github.com/Sparidae/ToSay/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/Sparidae/ToSay/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Sparidae/ToSay/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/License-MITNC--1.0-444444?style=flat-square)](./LICENSE)

[下载安装](#快速开始) · [核心特性](#核心特性) · [架构设计](#架构设计) · [云端引擎支持](#支持的语音识别与润色后端) · [从源码构建](#从源码构建) · [产品规格](./REQUIREMENTS.md)

</div>

---

## 为什么做 ToSay？

很多桌面语音输入工具即使纯走云端 API，也常常伴随几个让人抓狂的问题：常驻七八个 WebView2 进程吃掉数百 MB 内存、黑盒提示词把自然口语洗成冷冰冰的书面语、暗箱“风格学习”把感叹号和情绪全抹平、后台偷偷调付费 API 跑 Token。

**ToSay** 针对 Windows 中文 / 中英混输与编程场景从零打造，坚持四条原则：

| 指标 | ToSay 表现 |
| :--- | :--- |
| **可执行形态** | 单 `.exe` 双模式架构，附带 TinyASR 中文模型和语音检测文件 |
| **常驻后台内存** | 未加载本地模型时约 9–15 MB 私有内存，关闭界面后无常驻 WebView2 进程 |
| **关闭界面回收** | 关闭管理界面后 WebView2 进程 **100% 退出释放** |
| **后台隐形调用** | **0 次**（仅在主动录音、测试连接或手动点击「检查更新」时发起请求） |
| **数据与提示词** | 全部纯文本 JSON / TOML / TXT 本地保存，`prompt.txt` 100% 明文可见且程序绝不篡改 |

---

## 核心特性

### 1. 单 `.exe` 双模式，极低资源占用
- **后台守护模式（`ToSay.exe`）**：100% 纯原生 Rust + Win32（不初始化 Tauri / WebView2），承担全局低级键盘钩子（`WH_KEYBOARD_LL`）、WASAPI 按需采音与热待机、原生 Win32 托盘与分层抗锯齿迷你浮条、无损剪贴板注入与 Named Pipe IPC。
- **按需管理界面（`ToSay.exe --ui`）**：双击托盘按需启动（Tauri v2 + React + TypeScript + Tailwind CSS，Notion 浅色极简风格），关闭窗口立即完全退出。

### 2. 零延迟录音与三层 ASR 容错
- **麦克风热待机与预录缓冲**：支持可配置短时热待机（默认 60s 无录音自动释放句柄）、150ms 预录环形缓冲与轻声增益归一化，避免吞首字与漏句尾。
- **三层防丢机制**：
  1. **同引擎瞬时自愈**：脏连接 / 5xx 自动重建连接重试；
  2. **跨服务商无感回退**：主引擎失败或超限时，直接复用内存 16kHz PCM 自动切换备用 ASR；
  3. **全断网临时暂存与补救**：仅在所有引擎都失败时将音频暂存至 `failed_audio/`（上限 5 条 / 20 MB / 48h，补救成功即删），支持试听与换引擎重试。
- **Prompt Echo 防护**：自动识别并拦截 ASR 词表提示复读幻觉，必要时自动无语料重识别自愈。

### 3. 保情绪去 Slop + 透明自动纠错学习
- **SSE 流式润色（无总时长硬超时）**：仅在流连续空闲超时（默认 30s）时中止并回退 ASR 原文；浮条实时显示 Token 计数与阶段耗时。
- **只清口吃与改口，保留语气与情绪**：`prompt.txt` 明文热重载，支持 `{{vocabulary}}` 占位符与内置单句试跑。
- **粘贴后编辑自动学习（独立开关、独立核算）**：通过 Windows UI Automation 观察上屏后的手工修正，配合拼音/跨语种读音门控、候选池二次确认、误纠错自动禁用与屏蔽黑名单，沉淀个性化 `corrections.json` 与 `vocabulary.txt`，每次学习均支持一键撤销。

### 4. 安全上屏、费用账本与手动 SHA-256 升级
- **可靠注入**：发送 `Ctrl+V` 前再次校验前台窗口与 UIPI 提权状态，切窗或遇管理员窗口自动降级为“仅复制并提示”，避免贴错窗口。
- **时间版本化官方价目账本**：内置按生效区间及 DeepSeek 北京时间峰谷折扣核算的本地费用统计，无需手动填单价。
- **千问 3.1 ASR** 按[北京区单价](https://help.aliyun.com/zh/model-studio/model-pricing)分别计算输入与输出 Token。实时识别取任务结束时的累计值，批式取响应中的用量。估算只统计保存到历史的识别结果，未返回用量时标记缺失。
- **千问 4 ASR** 使用服务端返回的计费秒数。北京区流式每秒 ¥0.00025，去除末尾静音。批式每秒 ¥0.0002，包含静音。录音时长和计费秒数分开显示。
- **安全手动更新**：日常零后台联网；在「设置 → 关于」点击「检查更新」时查询 GitHub Releases，下载安装包强制核验 `SHA256SUMS.txt` 后写入本地待更新目录，点击「立即更新并重启」通过官方 NSIS 安装程序静默原子升级。

---

## 快速开始

### 1. 安装
1. 前往 [GitHub Releases](https://github.com/Sparidae/ToSay/releases/latest) 下载最新的 Windows 安装包 `ToSay_<version>_x64-setup.exe`（可对照同页 `SHA256SUMS.txt` 校验）。
2. 双击运行安装程序（免 UAC 管理员提权，默认安装到 `%LOCALAPPDATA%\ToSay\`，卸载时不会删除 `%APPDATA%\ToSay\` 里的个人配置和历史）。
3. **便携模式**：在 `ToSay.exe` 同目录放置空文件 `portable` 或 `config.toml`，程序会自动将全部数据保存在程序同目录。

### 2. 选择识别引擎
首次打开主界面会自动引导至 **「模型配置」**：
- 在「模型配置 → 语音识别」选择 **TinyASR · 本地中文（测试）**，点击「保存配置」即可使用，无需密钥。录音只在本机识别，首次使用加载模型，之后由后台进程缓存。想让文本也留在本地，请关闭云端润色和自动学习。
- 也可以选择阿里云百炼、DeepSeek ASR 或 OpenAI 兼容端点，配置密钥后保存。
- 如需开启 AI 去 Slop 润色，可在「文本润色」标签页配置 DeepSeek 或兼容 OpenAI 格式的大模型 API。

### 3. 默认快捷键
| 快捷键 | 功能 | 说明 |
| :--- | :--- | :--- |
| `Ctrl + Space` | 主录音热键 | 默认支持短按切换 / 长按松手提交，遵循全局润色开关 |
| `Ctrl + Shift + Space` | 原文直出热键 | 强制跳过 LLM 润色，纯 ASR 秒出 |
| `Esc` | 取消录音或使用原文 | 优先取消当前录音。没有录音时，跳过最早一段润色，只有识别任务时取消对应识别 |
| `Shift+Esc` | 跳过后台润色 | 录下一段时也能让上一段改用原文。长按组合键已占用 Shift 时，加按另一侧 Shift |

所有快捷键和触发模式（`短按或长按` / `纯按住` / `纯切换`）均可在 **「设置 → 快捷键」** 中可视化自定义。

---

## 多段合稿与未上屏收件箱

- 在「多段合稿」或托盘点击「开始合稿」或「开始收集」。用平常的录音键说几段内容，收集期间不自动粘贴。
- 「按序拼接」直接分行合并。「智能合稿」会将这组片段提交给你配置的模型，结合后面的明确改口生成预览。先核对，再复制或选择「准备上屏」。回到目标输入框按 Ctrl+Alt+Enter 填入一次，Esc 取消准备。
- 「收件箱与历史」保留新版中仅复制、未能粘贴的记录。勾选多条可按口述先后合并复制。标记已处理后，原记录仍在全部历史里。
- 在「设置 → 应用偏好」按程序名配置输入方式和额外热词。「模型配置 → 文本润色」中可以调整普通口述等待首字的上限，默认 3 秒。

## 支持的语音识别与润色后端

| 类型 | 后端 | 说明 |
| :--- | :--- | :--- |
| **本地 ASR** | [Telegram TinyASR](https://github.com/dkaraush/tinyasr)（测试） | 简体中文，松手后 CPU 整段转写，支持热词，不自动回退云端 |
| **云端 ASR** | 阿里云百炼实时流式 | `qwen-audio-4-asr-streaming`、`qwen-audio-3.1-asr-flash-message`（短句）、`qwen-audio-3.1-asr-flash-streaming`（连续转写）、`qwen3-asr-flash-realtime`、`fun-asr-realtime`，可自动回退批式 HTTP |
| **云端 ASR** | 阿里云百炼批式 HTTP | `qwen-audio-4-asr`、`qwen-audio-3.1-asr-flash`、`qwen3-asr-flash` |
| **云端 ASR** | DeepSeek ASR | 原生对接 `/v1/tools/asr`，内置 120s / 8 MiB 前置校验与跨商回退 |
| **云端 ASR** | OpenAI 兼容通用 ASR | 支持标准 `POST {base_url}/audio/transcriptions`（如 Whisper / Groq / 本地自建服务） |
| **文本润色 & 学习** | DeepSeek / OpenAI 兼容 LLM | SSE 流式输出，支持自定义 `base_url`、`model`、`temperature` 与 `reasoning_effort` |

---

## 架构设计

```text
                    +------------------------------------------+
                    |         ToSay.exe (单二进制双模式)         |
                    +---------------------+--------------------+
                                          |
          +-------------------------------+-------------------------------+
          | 默认无参数：后台守护模式                                       | --ui：按需管理界面
          v                                                               v
+-----------------------------------+                           +------------------------+
| 纯原生 Rust + Win32（0 WebView2）  | <--- Windows Named Pipe ->| Tauri v2 + React + TS  |
| - WH_KEYBOARD_LL 全局热键         |   \\.\pipe\ToSayDaemonIpc | - 概览 / 历史 / 规则    |
| - WASAPI 采音与热待机             |                           | - 模型配置 / 系统设置   |
| - 原生托盘 & 分层抗锯齿浮条        |                           | - 关闭窗口即 100% 退出  |
| - 云端 ASR / SSE LLM / UIA 学习   |                           +------------------------+
| - UIPI 检测 & 剪贴板安全注入       |
+-----------------+-----------------+
                  |
                  v
    %APPDATA%\ToSay\（或便携同目录）
    ├── config.toml                  # 全量配置
    ├── prompt.txt                   # 100% 透明明文润色提示词（支持热重载）
    ├── vocabulary.txt               # 个人热词表
    ├── corrections.json             # 上下文纠错规则
    ├── history.jsonl                # 纯文本历史记录（正常录音零音频落盘）
    ├── learning_usage.jsonl         # 自动学习用量账本
    ├── stats.json                   # 本地统计与费用核算
    └── logs/                        # 脱敏滚动日志（≤ 5 MB）
```

---

## 从源码构建

### 环境要求
- Windows 10 / 11 (x64)
- [Rust](https://www.rust-lang.org/) stable（带 MSVC 工具链）
- [Node.js](https://nodejs.org/) 20+
- [WebView2 Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/)（Windows 11 已预装）

### 常用命令
```powershell
# 1. 安装前端依赖
npm ci

# 2. 类型检查与前端构建
npm run typecheck
npm run build

# 3. 运行 Rust 单元测试与 Clippy 严格检查
cd src-tauri
cargo test
cargo clippy --all-targets -- -D warnings
cd ..

# 4. 构建 Windows NSIS 安装包（输出至 src-tauri/target/release/bundle/nsis/）
npm run tauri build -- --bundles nsis
```

首次运行 Tauri 构建或开发命令时，会从 [Telegram 官方仓库](https://huggingface.co/TelegramMessenger/TinyASR)下载中文模型与 Silero VAD，校验 SHA-256 后放到 `src-tauri/tinyasr/`。安装版自带这些文件，使用时无需下载。

如需复现本地中文识别测试，将 [Sherpa-ONNX 公开样例](https://huggingface.co/csukuangfj/sherpa-onnx-paraformer-zh-2024-03-09/tree/906992d326ebf0c5171cde675aa0902be9e5bc6c/test_wavs) 中的 `0.wav`、`1.wav` 和 `2-zh-en.wav` 放到 `src-tauri/target/tinyasr-eval/`。模型准备好后，在 `src-tauri` 下运行 `cargo test --release --lib tinyasr_local_dictation -- --ignored --nocapture`。

### 隔离 QA 模式
开发调试时可避免影响日常正在运行的 ToSay 后台实例：
```powershell
$env:TOSAY_QA_ISOLATED = "1"
$env:TOSAY_DATA_DIR = "$env:TEMP\tosay-qa-data"
.\src-tauri\target\release\ToSay.exe --qa-isolated
```

---

## 隐私与安全

- **无遥测、无账号、无云端同步**：ToSay 不收集任何使用统计、录音或文本；你的音频与文本仅直接发送到你自己配置的 ASR / LLM API 端点。
- **日志严格脱敏**：所有错误提示与本地滚动日志都会自动擦除 `Bearer` Token、`sk-*` 密钥及 `api_key=` 查询参数。
- **更新校验**：客户端从不后台静默检查更新；手动下载 GitHub Release 安装包时会强制比对官方 `SHA256SUMS.txt`，校验失败自动删除临时文件并中止。

更多安全细节请参阅 [SECURITY.md](./SECURITY.md)。

---

## 开源协议

本项目基于 **MIT + NO CLAUDE License (`MITNC-1.0`)** 发布，完整条款见 [LICENSE](./LICENSE)。

- 独立开发者、研究者、开源项目与普通企业均可按 MIT 风格自由使用、修改、分发和商用；
- 依据协议第 2 条，Anthropic, PBC 及其关联实体、爬虫、模型与训练管线被明确排除在授权范围之外。
