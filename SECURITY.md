# Security Policy

## 支持的版本

目前仅对最新的 Release 版本提供安全修复与更新支持。

## 安全设计原则

- **本地数据存储**：API Key 与配置仅存储在本地数据目录（`%APPDATA%\ToSay\config.toml` 或便携模式同目录），也可通过环境变量（`DASHSCOPE_API_KEY`、`DEEPSEEK_API_KEY`）提供。
- **日志脱敏**：运行日志与错误提示会自动擦除 `Bearer` 凭据、`sk-*` 密钥及 URL 查询参数中的 `api_key` / `authorization`。
- **更新完整性校验**：手动检查并下载 GitHub Release 安装包时，客户端仅接受 `https://` 链接并强制验证官方 `SHA256SUMS.txt` 摘要；校验失败会立即删除临时文件并中止安装。

## 报告安全漏洞

如果你发现了安全漏洞（例如凭据泄露、更新校验绕过、提权或注入风险），**请勿在公开 Issue 中披露漏洞细节**。

请通过 GitHub 仓库的 **Security → Advisories → Report a vulnerability** 私密提交报告，我们将尽快确认并发布修复版本。
