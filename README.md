# Switchyard

跨平台 AI 编程账号、模型与用量工作台（Tauri 2 + React + TypeScript + Rust + SQLite），支持 macOS 与 Windows，集中管理 **Codex** 与 **Antigravity 桌面端**。

## 核心特性

- **官方账号 100% 直连，零反代风控**：Codex 官方 OAuth 账号与 Antigravity 桌面端保持原生登录与直连；Antigravity 额度严格通过官方隔离 `agy usage --json` CLI 查询，Codex 鹈鹕实测官方账号严格通过隔离 `codex exec` CLI 运行。
- **Codex 多中转站轻路由 & 独立多开实例**：
  - 官方账号直连与第三方 API Key 中转聚合清晰分离：仅已启用的第三方中转站通过本机 `127.0.0.1` 轻路由聚合，在一个 Codex 窗口同时使用多家已启用中转站的全部模型，支持拖拽排序与上下文窗口配置；
  - 支持为任意官方账号或中转站创建目录隔离的独立运行实例（支持 WAL 安全备份同步项目与会话）。
- **平滑无感重载 & 自动化预热**：参考 [magpie](https://github.com/yetone/magpie) 与 [cockpit-tools](https://github.com/jlcodes99/cockpit-tools) 的实践，切号或切中转后自动无感重载 `codex app-server` / `language_server`；内置整点节拍自动刷新（活跃账号 5 分钟、池内账号 15 分钟、30 秒防频控冷却）与 Codex 账号预热。
- **本地双端用量与金额统计**：直接增量扫描本机 Codex 与 Antigravity 会话日志，零代理统计 `今日 / 7 天 / 30 天 / 全部` 的 Token 消耗、缓存命中率、每日趋势、模型明细及按公开 API 单价折算的参考金额（支持 `¥ CNY` / `$ USD` 切换）。
- **鹈鹕骑自行车 SVG 实测**：支持多目标同模型对齐与独立思考强度配置，后台持久化执行并在卡片内实时渲染 2D SVG 动画对比画质与生成速度。
- **菜单栏黑白极简托盘浮窗**：左键状态栏图标弹出紧凑的 Codex & Gemini 实时额度卡片，点击 Dock 图标无缝恢复主窗口。
- **AES-256-GCM 加密密库 & 局域网端到端同步**：内置账号密码与离线 2FA TOTP 实时算码、一键隐私打码、Magpie / Cockpit Tools 导入迁移、配置文件修改前自动备份回滚，以及两台局域网设备的 6 位配对码加密同步。
- **应用内版本更新（Magpie 风格）**：启动后台静默检查 GitHub Releases，发现新版在顶栏轻提示；支持应用内流式下载、SHA-256 完整性校验，并在 macOS 上原子替换 `.app` 自动重启（Windows 自动唤起安装程序）。

## 安装方式

### macOS 一键安装（推荐，免浏览器隔离拦截）

```bash
curl -fsSL https://raw.githubusercontent.com/Lshisi/Switchyard/main/scripts/install.sh | sh
```

### 手动下载安装包

前往 [GitHub Releases](https://github.com/Lshisi/Switchyard/releases/latest) 下载对应架构的安装包（macOS `.dmg` / Windows `.exe` / `.msi`）。

> **macOS 首次打开提示说明**：开源个人分发版本暂未购买 Apple 开发者公证证书，通过浏览器直接下载 `.dmg` 安装后如提示「无法验证开发者 / 已损坏」，将 `Switchyard.app` 拖入「应用程序」后在终端执行一次：
> ```bash
> xattr -cr /Applications/Switchyard.app
> ```
> 之后通过 Switchyard 内置更新器升级均无需再次处理。

## 开发与构建

```bash
# 安装前端依赖
pnpm install

# 启动桌面端热重载开发模式
pnpm tauri dev

# 运行 Rust 单元测试与 Clippy 检查
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings

# 构建前端产物与桌面安装包
pnpm build
pnpm tauri build
```

## 设计文档

更多架构与设计说明见 [开发方案](docs/DEVELOPMENT.md)。
