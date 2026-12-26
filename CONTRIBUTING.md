# Contributing to ToSay

感谢你关注并考虑为 **ToSay** 贡献代码、反馈问题或改进文档！

## 提交 Issue

- 提交 Bug 报告前，请先确认正在使用最新的 [GitHub Release](https://github.com/Sparidae/ToSay/releases/latest)。
- 请提供复现步骤、Windows 版本、使用的 ASR / LLM 服务商以及脱敏后的日志片段（日志位于 `%APPDATA%\ToSay\logs\`，上传前请再次确认不含任何个人隐私文本或密钥）。

## 本地开发与验证

1. 克隆仓库并安装依赖：
   ```powershell
   git clone https://github.com/Sparidae/ToSay.git
   cd ToSay
   npm ci
   ```
2. 修改代码后，请确保全部检查通过：
   ```powershell
   npm run typecheck
   npm run build
   cd src-tauri
   cargo clippy --all-targets -- -D warnings
   cargo test
   ```
3. 桌面端测试请优先使用隔离 QA 模式（`--qa-isolated` + `TOSAY_DATA_DIR`），避免污染你的日常配置与历史记录。

## 代码与设计原则

- **保持后台守护模式纯原生**：非 `--ui` 路径绝不引入 WebView2 或 Tauri 窗口初始化，维持极低常驻内存。
- **严禁静默外联或暗箱篡改**：不得在后台无提示发起付费 API 调用，不得修改用户明文 `prompt.txt`。
- **绝不提交密钥与隐私**：提交前请核对 `git diff`，确保不含任何 API Key、本机绝对路径或个人数据。
- **版本号真值源一致**：涉及发版时需同步更新 `package.json`、`package-lock.json`、`src-tauri/Cargo.toml`、`src-tauri/Cargo.lock`、`src-tauri/tauri.conf.json`、`src-tauri/src/models.rs`、`src/types/tosay.ts` 与 `REQUIREMENTS.md`。

## 协议说明

向本仓库提交 Pull Request 即表示你同意你的贡献以本仓库的 [MITNC-1.0](./LICENSE) 协议发布。
