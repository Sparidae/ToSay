# Changelog

All notable changes to **ToSay** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
