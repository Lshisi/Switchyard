<div align="center">
  <img src="src-tauri/icons/128x128@2x.png" width="84" height="84" alt="Switchyard Logo" />

  <h1>Switchyard</h1>

  <p>
    <b>简体中文</b> · <a href="README_EN.md">English</a>
  </p>

  <p>
    <strong>面向重度 AI 编程开发者的桌面工作台 —— 官方号 100% 零反代直连，多中转一站聚合，Codex &amp; Antigravity 额度与用量一屏掌控。</strong>
  </p>

  <p>
    终结「切号反复重启、反代封号焦虑、多中转来回改配置、Token 花费算不清」四大痛点。<br />
    基于 <b>Rust + Tauri 2 + React</b> 原生构建，极致轻量，支持 <b>macOS（Apple Silicon / Intel）</b> 与 <b>Windows</b>。
  </p>

  <p>
    <a href="https://github.com/Lshisi/Switchyard/releases/latest">
      <img src="https://img.shields.io/github/v/release/Lshisi/Switchyard?style=flat-square&color=111827&label=Release" alt="Latest Release" />
    </a>
    <img src="https://img.shields.io/badge/Platform-macOS%20%7C%20Windows-374151?style=flat-square" alt="Platform" />
    <img src="https://img.shields.io/badge/Official%20Accounts-100%25%20Direct%20(Zero%20Proxy)-059669?style=flat-square" alt="Zero Proxy" />
    <img src="https://img.shields.io/badge/Stack-Tauri%202%20%C2%B7%20Rust%20%C2%B7%20React-4b5563?style=flat-square" alt="Tech Stack" />
    <a href="https://github.com/Lshisi/Switchyard/stargazers">
      <img src="https://img.shields.io/github/stars/Lshisi/Switchyard?style=flat-square&color=111827" alt="GitHub Stars" />
    </a>
  </p>

  <p>
    <a href="#为什么选择-switchyard">核心优势</a> ·
    <a href="#界面与功能一览">界面预览</a> ·
    <a href="#30-秒快速安装">一键安装</a> ·
    <a href="#安全与风控承诺">安全承诺</a> ·
    <a href="#开发与构建">源码构建</a>
  </p>

  <br />

  <img src="assets/screenshots/codex-accounts.png" width="760" alt="Switchyard Codex 账号池与实时额度主界面" />
</div>

---

## 为什么选择 Switchyard？

如果你同时在使用 **Codex（官方 Plus / Team / Pro 账号 + 第三方中转站）** 与 **Antigravity 桌面端（Gemini / Claude）**，你一定遇到过这些折磨人的日常：

| 常见痛点 | 传统反代工具 / 手动折腾 | Switchyard 的解法 |
| :--- | :--- | :--- |
| **官方号风控焦虑** | 接管全部流量走本地反代，官方请求带代理指纹易触发风控 | **官方号 100% 纯直连，零反代**：切号只做官方标准凭据切换，查额度与测模型均严格走原生 CLI |
| **切号打断思路** | 手动覆盖 `auth.json`、退出客户端再重启，工作流频频中断 | **一键切号 + 无感重载**：自动平滑重载 `codex app-server`，Antigravity 桌面端自动安全重启拉起 |
| **多中转站来回改配置** | 每次换中转站都要手动改 `config.toml`，一次只能用一家 | **多中转轻路由聚合**：仅对已启用的第三方 API 中转站做本机 `127.0.0.1` 轻聚合，**一个 Codex 窗口同时选遍多家模型** |
| **单开不够用** | 多个项目或主副号只能串行切换，上下文互相打架 | **目录隔离独立多开实例**：任意官方号或中转站一键开独立窗口，支持 WAL 安全同步项目会话与共享 `skills / rules` |
| **Token 与花费一笔糊涂账** | 不知道这周到底用了多少 Token、缓存命中率高不高、订阅值不回本 | **零代理本地双端用量看板**：增量扫描本机 Codex + Antigravity 日志，直接展示每日趋势、模型明细与等效 API 金额 |
| **中转站有没有偷偷「降智」** | 感觉回答变笨却没法直观验证，换模型对比麻烦 | **内置「鹈鹕骑自行车 SVG」同屏实测**：官方号与多家中转一键对齐同模型，实时对比 2D SVG 画质、TTFT 与 `tok/s` |
| **看额度要反复点进软件** | 每次切窗口手动点刷新，一不小心把 5h / 周额度打空 | **黑白极简菜单栏浮窗 + 自动节拍刷新**：抬眼即看 Codex & Gemini 剩余额度，后台按节拍自动同步、防频控 |

---

## 界面与功能一览

### 1. 菜单栏黑白极简浮窗 —— 抬眼即看双端剩余额度

<table>
  <tr>
    <td width="270" align="center" valign="middle">
      <img src="assets/screenshots/tray-popover.png" width="248" alt="Switchyard 菜单栏额度浮窗" />
    </td>
    <td valign="middle">
      <ul>
        <li><b>原生黑白极简视觉</b>：专为 macOS / Windows 菜单栏打造的紧凑浮窗，绝不喧宾夺主。</li>
        <li><b>双端额度一屏直达</b>：同时展示当前活跃的 <b>Codex</b>（5h / 周）与 <b>Antigravity Gemini</b>（5h / 周）剩余百分比及重置倒计时。</li>
        <li><b>无感后台自动刷新</b>：参考 Magpie 节拍策略 —— 启动自动预取、活跃账号每 5 分钟、池内账号每 15 分钟、窗口重置后自动补刷，内置 30 秒防频控冷却。</li>
        <li><b>顺滑的桌面交互</b>：关窗默认常驻托盘，点击 Dock 图标或托盘入口即刻唤回主窗口。</li>
      </ul>
    </td>
  </tr>
</table>

---

### 2. Codex & Antigravity 账号池 —— 原生直连，密码与 2FA 随手可查

<div align="center">
  <img src="assets/screenshots/antigravity-accounts.png" width="760" alt="Antigravity 桌面端官方账号管理与双族额度展示" />
</div>

- **Codex 官方账号**：支持「一键导入本机已登录账号」与「官方 OAuth 浏览器登录」，实时展示 **5h / 周 / Spark 额度** 与重置倒计时；支持独立禁用/启用（保留登录态但不参与自动刷新与预热）。
- **Antigravity 桌面端**：原生读取本机桌面端状态，通过官方隔离 `agy usage --json` CLI 安全查询 **Gemini 与 Claude 双族 5h / 周额度**；一键切号后自动安全关闭并拉起 Antigravity 桌面端，全程免手动重启、零系统权限弹窗。
- **内置加密账号备忘与离线 2FA**：每个账号均可安全存放备注、登录密码、辅助邮箱与 **2FA TOTP 密钥**，弹窗内实时算码一键复制并自动倒计时清空剪贴板；顶栏支持**一键全局隐私打码**，截屏录屏演示不怕泄露邮箱。

---

### 3. 多中转站轻路由 & 模型目录拖拽排序 —— 一个窗口用遍全网模型

<div align="center">
  <img src="assets/screenshots/codex-relays.png" width="760" alt="Codex 多中转站管理与模型目录拖拽排序" />
</div>

- **官方直连与中转聚合彻底解耦**：官方账号永远纯直连；仅当你勾选启用多个第三方 Responses API 中转站（如 OpenRouter、DeepSeek 等）并点击「切换为中转」时，由本机 `127.0.0.1` 轻路由按模型归属精准分发，**在一个 Codex 窗口即可自由切换所有已启用中转站的全部模型**。
- **所见即所得的模型目录**：支持一键拉取官方模型与各中转站模型列表、自定义每个模型的上下文窗口（如 `128K / 272K / 400K`）、勾选显隐、**拖拽调整模型顺序**，并一键同步回 Codex 客户端下拉列表。

---

### 4. 双端本地用量与等效花费看板 —— 每一分订阅都看得清清楚楚

<div align="center">
  <img src="assets/screenshots/usage-dashboard.png" width="760" alt="Codex 与 Antigravity 双端本地用量与等效花费看板" />
</div>

- **零代理、零入侵的增量扫描**：直接读取本机 Codex 与 Antigravity 会话日志，带文件 `mtime` 缓存，毫秒级刷新，绝不拦截任何网络请求。
- **多维度深度复盘**：支持 `今日 / 7 天 / 30 天 / 全部` 与 `全部 / Codex / Gemini` 筛选，一目了然掌握 **参考金额（支持 `¥ CNY` / `$ USD` 切换）、总 Token、Prompt 缓存命中率、每日双端堆叠趋势、按模型与来源明细排行**。

---

### 5. 鹈鹕骑自行车 SVG 同模型实测 —— 画质、真伪与速度一测便知

<div align="center">
  <img src="assets/screenshots/pelican-benchmark.png" width="760" alt="鹈鹕骑自行车 SVG 2D 动画同模型对比实测" />
</div>

- **用经典的「鹈鹕骑自行车」一眼辨别模型实力**：支持同时勾选多个官方账号与第三方中转站，**一键对齐相同模型**，并可为每个目标独立设置思考强度（低 / 中 / 高）。
- **零风控官方实测 + 后台持久化**：官方账号严格走隔离 `codex exec` CLI 绘制，中转站走标准流式接口；任务在后台持续运行，切换页面也不中断，完成后按模型自动聚合，同屏对比 **2D SVG 渲染效果、首字延迟（TTFT）、总耗时与输出速度（`tok/s`）**，支持放大查看与源码复制。

---

## 更多开箱即用的效率细节

- **独立多开实例**：为任意 Codex 官方号或中转站创建独立隔离目录与用户数据目录，支持一键 WAL 安全同步主工作区的历史项目与会话，以及按需共享 `skills`、`rules`、`AGENTS.md`，CLI 与桌面端均可多开并行。
- **Codex 自动化预热**：支持每日定时唤醒与 5h 窗口重置自动预热，避免开工才开始计算冷却周期；内置余额阈值保护与付费额度跳过策略。
- **局域网端到端加密同步**：公司电脑和家里电脑（支持 macOS ↔ Windows 跨平台）只需在局域网输入 6 位配对码即可建立端到端加密配对，按细粒度策略同步中转站、加密备注或 Codex 登录态，数据全程不出局域网。
- **平滑导入迁移 & 自动备份回滚**：内置 **Magpie** 与 **Cockpit Tools** 数据导入向导（预览差异后再落库）；每次修改本地配置文件前自动快照留档，随时一键回滚。
- **应用内无缝升级**：后台静默检查 GitHub Releases，发现新版在顶栏轻提示；应用内流式下载 + `SHA-256` 校验，macOS 支持原子替换 `.app` 自动重启。

---

## 30 秒快速安装

### 方式一：macOS 终端一键安装（推荐，免浏览器隔离拦截）

自动识别 Apple Silicon (`arm64`) / Intel (`x64`)，自动校验 `SHA-256` 并安装到 `/Applications/Switchyard.app`：

```bash
curl -fsSL https://raw.githubusercontent.com/Lshisi/Switchyard/main/scripts/install.sh | sh
```

### 方式二：手动下载安装包（macOS / Windows）

前往 [**GitHub Releases**](https://github.com/Lshisi/Switchyard/releases/latest) 下载对应系统的安装包：

| 平台 | 架构 | 安装包格式 |
| :--- | :--- | :--- |
| **macOS** | Apple Silicon (M1 / M2 / M3 / M4) | `Switchyard_*_aarch64.dmg` |
| **macOS** | Intel | `Switchyard_*_x64.dmg` |
| **Windows** | x64 (Windows 10 / 11) | `Switchyard_*_x64-setup.exe` / `.msi` |

> **macOS 手动下载 `.dmg` 首次打开提示说明**
> 开源个人分发版本暂未购买 Apple 开发者公证证书，通过浏览器直接下载 `.dmg` 安装后如系统提示「无法验证开发者 / 已损坏」，将 `Switchyard.app` 拖入「应用程序」后在终端执行一次即可：
> ```bash
> xattr -cr /Applications/Switchyard.app
> ```
> 之后使用 Switchyard 内置更新器升级均无需再次处理。

---

## 安全与风控承诺

Switchyard 从第一行代码起就坚持 **Local-First & Zero-Proxy-for-Official** 原则：

- **100% 本地运行，零云端遥测**：所有账号、凭据、中转 Key、用量统计和历史测试记录均只保存在本机，无任何第三方统计或云端服务器。
- **官方账号绝不经过代理**：Codex 官方号与 Antigravity 桌面端始终直连官方服务器，不劫持 TLS、不改写官方请求头、不引入反代指纹。
- **AES-256-GCM 加密密库 & 零弹窗体验**：API Key、账号密码、2FA 密钥与登录凭据均以 AES-256-GCM 加密存储于本地 SQLite 密库；默认使用 `0600` 权限独立主密钥文件（可选切换系统钥匙串），彻底告别 macOS 频繁的钥匙串授权弹窗。
- **写前快照，可随时回滚**：修改 `~/.codex/config.toml`、`auth.json` 或 Antigravity 数据库前均自动生成带哈希校验的备份快照。

---

## 开发与构建

环境要求：Node.js 20+、`pnpm`、Rust stable 工具链。

```bash
# 1. 安装前端依赖
pnpm install

# 2. 启动桌面端热重载开发模式
pnpm tauri dev

# 3. 运行 Rust 单元测试与 Clippy 严格检查
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings

# 4. 构建生产版本安装包
pnpm build
pnpm tauri build
```

---

## 致谢与社区

Switchyard 在无感重载、自动化预热、极简交互与账号备忘等方面受到了以下优秀开源项目的启发，特此致谢：

- [yetone/magpie](https://github.com/yetone/magpie)
- [jlcodes99/cockpit-tools](https://github.com/jlcodes99/cockpit-tools)

<div align="center">
  <br />
  <sub>如果 Switchyard 帮你省下了切号、配中转和算额度的麻烦，欢迎点个 ⭐️ <b>Star</b> 支持一下！</sub>
</div>
