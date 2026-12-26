# Changelog

All notable changes to **ToSay** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.1] - 2026-12-27

### Added
- **冷启动麦克风即时跟手反馈**：麦克风从冷态启动 Windows WASAPI 时，按下热键 **0ms 立即弹出胶囊显示「启动麦克风…」**（暖琥珀呼吸灯，暂不播开始提示音），后台异步非阻塞等待硬件首帧就绪后平滑切换为「录音中」声波胶囊并播放开始提示音；热待机状态仍保持 0ms 直接进入录音无闪烁；冷启动期间随时支持 `Esc` 或松手即时取消。

### Fixed
- **修复默认润色后置完整性守卫的过度误拦（「润色可能丢失否定、参数或术语」）**：
  - 放行合理的英文词合并/拆分与格式规范（如 `read me → README`、`git hub → GitHub`、`GPT 4 → GPT-4`、`150 毫秒 → 150ms`、`30 秒 → 30s`）；
  - 支持短英文前缀后的中文数字读法归一（如 `S 一 → S1`、`S 二 → S2`），同时避免将量词/短语误拼（如 `PR 一下`、`API 一个`）；
  - 放行常见中文口语自修复/口吃清理（如 `S 一 V 就是 S 一 → S1`、`不要不要重启 → 不要重启`）及合法读音/热词拼写纠错（如 `ESR → ASR`、`slope → slop`）；
  - 排除「特别 / 识别 / 区别 / 别人 / 不得不」等非否定常用词对否定守卫的误触发，同时继续严格拦截真实的丢否定词、改变否定作用域、篡改/编造数值参数及无关服务名替换，并细化回退原因提示。

## [0.2.0] - 2026-12-26

首个公开开源版本（采用 `MITNC-1.0` 协议），面向 Windows 10/11 (x64) 提供单 `.exe` 双模式极轻语音输入体验。

### Added
- **GitHub Releases 应用内手动更新与 SHA-256 强制校验**：在「设置 → 关于」点击「检查更新」时连接 GitHub Releases API 比对最新版本，支持流式下载 NSIS 安装包、自动核验 `SHA256SUMS.txt`、实时显示下载/校验进度并写入本地待更新目录后一键静默升级（仍保持零后台静默联网）。
- **开源工程与自动化发版流水线**：新增 GitHub Actions CI（`tsc`、`vite build`、`cargo clippy`、`cargo test`）与 Tag 驱动的 Release 工作流（自动编译 Windows x64 NSIS 安装包并附带 `SHA256SUMS.txt` 发布至 GitHub Releases）。
- **完整核心语音输入能力**：
  - 单 `.exe` 双模式架构（纯原生 Rust + Win32 后台守护进程 + 按需 Tauri v2 / React 管理界面）；
  - 全局低级键盘钩子（`WH_KEYBOARD_LL`），支持短按/长按、纯按住、纯切换及原文直出双热键；
  - WASAPI 零延迟麦克风热待机、150ms 预录缓冲、轻声增益归一化与句尾短静音保护；
  - 多后端云端 ASR（阿里云百炼实时/批式、DeepSeek ASR、OpenAI 兼容）及三层容错（瞬时重试、跨商回退、失败音频临时暂存补救）与 Prompt Echo 幻觉防护；
  - SSE 流式「保情绪去 Slop」润色，100% 透明 `prompt.txt` 与热词表；
  - 基于 Windows UI Automation 的粘贴后编辑智能自动学习（软提示/硬替换分离、拼音与跨语种读音门控、候选池二次确认、误纠错自动禁用、抑制黑名单与一键撤销）；
  - 发送 `Ctrl+V` 前窗口与 UIPI 提权复核，切窗降级为仅复制并正确区分上屏与仅复制统计；
  - 内置时间版本化官方价目账本与历史费用回算。

### Fixed
- **待更新目录旧安装包残留清理**：跨版本升级或启动清理时，自动扫描并移除 `pending-update` 目录中所有版本号不高于当前版本的历史 `ToSay_*_x64-setup.exe` 安装包与未完成的 `.part` 临时文件。
