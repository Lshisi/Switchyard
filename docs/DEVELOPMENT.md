# Switchyard 开发方案

## 1. 产品目标与首期范围定位

Switchyard 面向需要管理多个 AI 编程账号和中转模型来源的个人开发者，首期支持 macOS 和 Windows：

- **Codex（主工作台）**：提供官方账号管理与切换、5 小时/周额度观测、中转站供应商与模型目录管理、默认实例模式切换、多开独立实例运行、服务重启生效、预热调度及导入迁移。
- **Antigravity 桌面端（仅官方切号）**：仅支持 Antigravity 桌面端的官方账号管理、备注、可验证额度查看、一键切号与重启/启动。不覆盖 Gemini CLI、IDE 插件或其他客户端，不接入 Antigravity 中转模型或模型目录编辑。
- **不做本地反代，不做强制 Token 监控**：所有流量均由客户端直连官方服务或用户选定的中转站，不启常驻流量网关；因不拦截请求链路，首期不承诺本地 Token 用量统计，聚焦准确的额度快照与账号状态。

架构与实现重点参考两个成熟开源项目的工程实践：
- [jlcodes99/cockpit-tools](https://github.com/jlcodes99/cockpit-tools)：本地 AES-256-GCM 凭据信封加密、Codex / Antigravity 独立实例目录隔离、Token 刷新并发锁与代际校验、Antigravity 服务进程树精准重载。
- [yetone/magpie](https://github.com/yetone/magpie)：Codex `app-server` 无感重启与 Windows 句柄继承兜底、基于窗口重置与每日开窗时间的幂等预热机制、Antigravity 原生凭据安全交换与对话忙态检测。

---

## 2. 核心行为约定

### 2.1 Codex：默认实例互斥切换 + 多开独立运行

Codex 原生配置（`~/.codex/config.toml`）采用单活跃 `model_provider` 机制。为避免在无反代前提下出现登录态冲突与路由错乱，Switchyard 采用**「默认实例清晰互斥 + 独立实例隔离并行」**的双模式设计：

1. **默认实例（单活跃来源模式）**
   - 同一时间，默认实例（`~/.codex`）只处于一种明确模式：**「官方账号直连模式」** 或 **「单个中转站直连模式」**，不试图在同一配置里同时保留两个活跃上游。
   - **切到官方账号**：将目标账号凭据写入客户端原生位置（默认 `auth.json`，兼容 macOS `cli_auth_credentials_store` 设置），清理中转站相关的 `model_provider`、`openai_base_url`、`forced_login_method = "api"` 等覆盖项，恢复官方直连。Switchyard 内保存的中转站清单与偏好不受影响。
   - **切到指定中转站**：在 `config.toml` 中写入该中转站的 `[model_providers.<id>]`、活跃 `model_provider`、所选默认 `model` 及按用户排序/筛选生成的 `model_catalog_json`（使用 `toml_edit` 无损修改，保留其他未管理字段）。该中转站的 API Key 按 Codex 支持的方式写入当前配置/环境，并在切回官方模式或停用中转站时清理；Switchyard 内保存的官方账号池不受影响。
   - 若某中转站仅支持 Chat Completions 而非 Codex 原生 Responses API（`wire_api = "responses"`），在连通性测试与配置页明确提示协议不兼容，首期不做本地协议转换代理。

2. **独立实例（每个官方账号 / 中转站均可独立运行）**
   - 用户可为任意官方账号或任意中转站创建并启动**独立运行实例**，实现多窗口/多终端并行互不干扰：
     - **目录与环境隔离**：每个实例绑定专属 `CODEX_HOME`（保存独立的 `auth.json`、`config.toml` 和模型清单）与独立的桌面端 `--user-data-dir`（如独立 `codex-app-data` 目录）。
     - **共享非敏感资产**：按需复用或链接用户的共享目录（如 `skills`、`rules`、`AGENTS.md`），避免重复配置。
     - **CLI 快捷入口**：为独立实例生成可复用的启动参数或 `--profile` / `CODEX_HOME` 封装命令，方便在终端直接拉起对应账号或中转站。

### 2.2 Antigravity 桌面端：仅官方账号与切号

- 仅针对 **Antigravity 桌面端**，提供官方账号授权/发现、账号列表、备注、可验证额度查看、切号与启动。
- **安全切号流程**（参考 `magpie/agy_switch.go` 与 `cockpit-tools`）：
  1. **状态预检**：先读取当前原生凭据（读取失败则拒绝切换，不盲目视为空），并检测桌面端是否存在正在写入的活跃对话轮次，避免在生成中途切号损坏上下文。
  2. **凭据预刷新与验证**：必要时使用目标账号的 `refresh_token` 预校验/续期，确认账号有效后再动本机状态。
  3. **备份、原子写入与回读校验**：将当前原生凭据先备份到 `0600` 权限私有文件，再写入目标凭据并立即回读校验身份字段（如账号邮箱/`refresh_token`）；任意一步失败自动回滚。
  4. **生效与重启**：通过精准重载服务进程或按用户设置重启桌面端使新身份生效。
- **独立实例（可选增强）**：保留与 `cockpit-tools` 一致的隔离扩展点（独立 home/`USERPROFILE`、`--user-data-dir` 及文件存储模式环境变量），按阶段验证后启用。

### 2.3 服务重启与生效策略（参考 Magpie 与 Cockpit Tools）

修改 `auth.json`、`config.toml` 或原生凭据后，运行中的客户端进程会在内存中缓存旧登录态或旧模型清单。Switchyard 采用**「优先无感重载后台服务，谨慎兜底重启桌面端，绝不未经确认强杀用户窗口」**的策略：

1. **Codex 桌面端**
   - **前置判断**：若仅切换了官方账号池但当前默认实例正处于第三方 API Key 模式（不依赖 ChatGPT OAuth），则不触发桌面端服务重启。
   - **精准重启 `app-server`（无感保留窗口）**：识别归属于目标 Codex 桌面端安装路径的 `codex app-server` 子进程（严格校验可执行路径和 `app-server` 子命令，排除 `daemon` 及用户终端中的其他 `codex` 进程），优雅结束该 `app-server`，桌面端通常会在 ~1.5 秒内自动拉起新 `app-server` 加载最新凭据与模型列表，窗口本身无需关闭。
   - **Windows 句柄继承兜底**：Windows 下 `app-server` 派生的子进程（如 MCP Server）可能继承其 stdout 句柄，导致旧 `app-server` 退出后桌面端无法感知管道关闭、迟迟不拉起新进程。Switchyard 在结束旧进程后轮询等待新 `app-server` 就绪（如超时 30 秒）：
     - 若用户开启了「自动重启客户端」偏好，则在超时后优雅关闭并重新拉起桌面端（Windows 通过 exe/AUMID 重开，保留线程记录）；
     - 若未开启自动重启（或 macOS 端），不在后台强杀窗口，而是在界面与系统通知中展示明确状态并提供「一键重启 Codex」按钮。
   - **平滑静默生效与按需提示**：正常切号或切换中转站时自动执行服务重载，主界面不常驻冗余的手动重启栏；仅在检测到客户端配置不同步、重载超时或外部修改文件时，才在顶部浮现安静提示条与「立即重载 / 重启」按钮。
   - **Codex CLI 会话**：对用户独立打开的终端会话不做强制侵入，提示“新开或重启 CLI 会话后生效”。

2. **Antigravity 桌面端**
   - **精准服务重载**：通过进程树归属校验（校验父进程链与启动时间，排除集成终端内独立运行的 CLI），仅重载归属于当前默认桌面客户端的 `language_server`（`--standalone` / `--subclient_type=hub` 等），避免误杀其他进程。
   - **桌面端重启兜底**：若服务重载不足以刷新 UI 登录态，或用户触发手动切号且桌面端当前空闲，提供用户确认后的优雅退出并重开（保留安全的启动参数，不覆盖隔离实例的 `--user-data-dir`）；自动后台任务默认不静默重启正在交互中的桌面窗口。

### 2.4 额度观测与自动切换策略

- **额度观测**：
  - Codex 展示可读取的 5 小时窗口、周窗口、重置时间及最后采集时间；Antigravity 按实际可读取的模型/模型组窗口展示配额与重置时间。
  - 无法读取或接口失效的字段明确显示为「未知/不可用」并标注最后成功更新时间，绝不用本地估算值伪装剩余额度。
- **自动轮换 / 耗尽后切中转站（可配置，默认保守）**：
  - 依赖定时额度轮询触发，提供三档动作模式：
    1. **仅预警通知（默认）**：达到阈值时推送通知并推荐下一个可用账号/中转站，由用户一键切换。
    2. **自动切号并无感重载服务**：当主账号达到消耗阈值或耗尽时，按设定顺序自动切到下一个可用官方账号（若全部官方账号不可用，可配置回落到指定中转站），随后仅执行 `app-server` 级无感重启；若检测到活跃对话或重启失败，降级为提示用户手动重启。
    3. **仅面向新会话预切换**：只更新磁盘配置与凭据，不打断当前已运行进程。
  - 所有自动切换策略均不改变「官方请求直连」约定。

---

## 3. 首期功能范围

### Codex
1. 发现并展示本机 Codex 官方账号，支持官方 OAuth 登录新增与从外部工具导入。
2. 展示账号计划类型、5 小时额度、周额度、重置时间与数据更新时间。
3. 支持账号安全备注与 2FA 管理：为账号记录普通备注、登录密码、2FA 秘钥（Base32 / `otpauth://`，内置本地 6 位实时 TOTP 验证码与 30 秒倒计时）、邮件查询网页地址（支持一键打开）、绑定手机号和辅助邮箱；除普通备注外全部进入 AES-256-GCM 加密密库。
4. 支持在默认实例中一键切换官方账号，并按服务重启策略自动重载 `app-server` 或提示重启。
5. 管理中转站供应商（名称、协议、Base URL、API Key、模型列表），在 Switchyard 工作区统一查看官方模型与中转模型，并支持排序、隐藏、收藏、分组与默认项设置。
6. 支持将默认实例在「官方账号直连」与「指定中转站直连」之间一键切换，修改前自动备份并支持回滚。
7. 支持创建与启动独立的 Codex 隔离实例（每个实例可独立绑定某个官方账号或某个中转站，互不冲突）。
8. 提供针对指定账号或中转站的连通性与基础响应测试，测试前明确标示实际请求目标。
9. 支持 Codex 账号预热（按窗口重置、每日固定开窗时间或顺序阈值触发）。

### Antigravity 桌面端
1. 参考 Cockpit Tools 的桌面端交互，支持官方账号授权/发现、账号列表、账号安全备注与 2FA（复用与 Codex 相同的加密备注与实时 TOTP 能力）、可验证的分组额度查看、一键切号和启动。
2. 将 Antigravity 桌面端的路径、凭据位置、进程树识别和版本差异封装在独立适配器中，以本机探测与实测为准。
3. 不包含 Antigravity 中转供应商、模型目录编辑、中转配置应用及自动对话预热。

### 导入迁移
- **从 Magpie 导入**：读取用户指定的 Magpie 配置目录/文件，导入可识别的 Codex 账号资料、中转供应商与模型目录。
- **从 Cockpit Tools 导入**：读取用户指定的 Cockpit Tools 数据目录/导出内容，导入 Codex 与 Antigravity 桌面端账号资料、普通备注以及可解密迁移的账号密码 / 2FA / 邮件地址 / 手机号 / 辅助邮箱；若源数据受独立密钥保护或钥匙串无法直接读取，明确标示缺失项并引导重新授权或手动补充。
- **导入通用原则**：仅读取用户明确指定路径；每次导入先生成预览清单（新增 / 更新 / 跳过 / 无法读取）；基于规范化唯一标识去重，不重复创建账号或供应商；绝不上传任何凭据或本地数据。

### 局域网加密配对与跨机同步（阶段 6）
面向个人双机/多机（如 Mac + Windows）在同一局域网下共享 Switchyard 配置的场景，采用**「端到端加密 + 分层同步 + 主从防冲突护栏」**设计，压低 Token 冲突与平台风控风险：
1. **配对与传输安全**：局域网 mDNS 自动发现（兼容手动填写局域网 IP 与端口）；首次配对使用 6 位一次性配对码交换设备公钥，所有同步消息均经端到端加密（TLS / AES-256-GCM），绝不明文广播凭据。
2. **分层同步（默认零风控项）**：
   - **默认开启**：中转站供应商、模型目录与排序/收藏偏好、账号普通备注以及加密的账号安全备注（密码、2FA 秘钥、邮件地址、手机号、辅助邮箱）。
   - **显式勾选开启（带风险提示）**：Codex 官方账号 OAuth 登录态同步。提示用户确保局域网双机出口 IP 一致，避免短时间跨区跳变。
   - **Antigravity 桌面端保守策略**：默认仅同步账号清单、备注与密码/2FA；目标设备优先借助同步的密码与实时 2FA 验证码在本机完成原生 OAuth 登录，不强行跨系统拷贝原生会话以规避 Google 异机风控。
3. **主从防冲突与令牌交接**：
   - **单主调度锁（Leader Lease）**：多机同时在线时仅由一台「主节点」执行定时额度刷新与 Codex 预热，其余设备作为从节点接收额度快照，彻底杜绝双机并发刷新与重复预热。
   - **账号占用提示与令牌交接**：某账号在设备 A 活跃时，设备 B 明确标记「设备 A 使用中」引导错开选用；若在设备 B 主动切换该账号，先拉取设备 A 最新刷新后的凭据并将 A 置为非活跃，防止 Rotating Refresh Token 互踢掉线。

### UI 设计风格约定（参考 Magpie）
- 采用 **One Quiet Surface** 极简苹果桌面风：居中限宽阅读主轴、48px 磨砂顶栏 + 平滑分段导航（`Codex` / `Antigravity` / `自动化` / `设置`），顶栏仅保留「一键隐私打码（截屏隐藏邮箱与地址）」与「刷新」两个轻量图标。
- 以 **分组列表 + 行内平滑展开抽屉** 为核心信息载体，配合对齐的纤细进度条与等宽数字；石墨中性色为主，仅在在线/异常/低额度圆点上轻点语义色。
- 密码与 2FA 备注归属具体账号行；独立实例入口保持轻量，不打扰单窗口切号用户的默认体验。

---

## 4. 技术架构与模块边界

采用 **Tauri 2 + React + TypeScript + Rust + SQLite**，首期支持 macOS 和 Windows。应用支持**系统托盘常驻**（关闭主窗口可留在托盘维持额度轮询与预热调度）。

```text
React / TypeScript UI
  ├─ Codex 工作台（官方账号、额度、中转供应商、模型目录与排序）
  ├─ 独立实例管理（Codex 隔离实例 / Antigravity 启动）
  ├─ Antigravity 桌面端账号与额度视图
  ├─ Codex 预热计划、自动切换策略与事件日志
  └─ 导入预览与配置备份恢复
          │ Tauri commands / events
Rust 应用核心
  ├─ Codex adapter（账号发现、额度、配置无损编辑、app-server 重载、独立实例）
  ├─ Antigravity adapter（桌面端凭据安全交换、分组额度、服务重载、启动）
  ├─ Provider & model catalog（供应商与模型元数据、用户展示偏好）
  ├─ Vault & Credential service（AES-256-GCM 信封加密 + 原生凭据桥接）
  ├─ Config applicator & Backup manager（原子替换、备份栈与回滚）
  ├─ Scheduler（墙钟调度：额度刷新、Codex 预热状态机、自动切换触发）
  ├─ Importer（Magpie / Cockpit Tools 只读解析与预览差分）
  └─ SQLite（元数据、额度快照、实例配置、备份记录、预热状态）
          │
  官方客户端直连官方服务 / 选定中转站直连对应上游（无本地反代）
```

### 关键工程设计边界

#### 4.1 凭据存储与原生凭据桥接（解决跨平台痛点）
不把大量 OAuth JWT 直接逐条塞进操作系统凭据库（规避 Windows Credential Manager 的 **2560 字节单条上限** 与 macOS Keychain 在更新/批量访问时的**重复授权弹窗**）：
- **Switchyard 本地密库（信封加密，参考 `cockpit-tools/secure_account_storage.rs` 与 `gemini_desktop_notes.rs`）**：
  - 所有账号 OAuth 凭据（`access_token`、`refresh_token`、`id_token`）、账号敏感备注（登录密码、2FA 秘钥、手机号、邮件查询地址、辅助邮箱）与中转站 API Key 均使用 **AES-256-GCM** 加密成 `SecureEnvelope` 存储于本机加密密库；SQLite 与列表索引仅保存非敏感元数据（如普通备注、`has_password`、`has_2fa` 标记）与稳定引用 ID，确保敏感字段绝不泄漏到明文索引。
  - **2FA 本地计算**：支持输入标准 Base32 秘钥或 `otpauth://totp/...` 链接，由本机离线按 RFC 6238 计算 6 位实时验证码与 30 秒倒计时，一键复制后支持可选定时清空剪贴板，不向任何外部服务上传秘钥。
  - **主密钥（32 字节 Master Key）**：仅在 macOS Keychain / Windows Credential Manager 中保存**唯一 1 条** 32 字节主密钥（启动解一次锁，长度远低于 Windows 2560 字节限制）；同时提供可选降级模式（如用户显式关闭系统钥匙串访问时，回退到 `0600` 权限受保护密钥文件）。
- **原生客户端凭据桥接（参考 `magpie/codex_store.go`）**：
  - 仅在发现/切号时读写客户端自身凭据位置（Codex 默认 `auth.json`，macOS 下按需兼容 `Codex Auth` 钥匙串项且优先用 `Stat` 查修改时间 `mdat` 减少弹窗，超时/拒绝清晰报错不卡死；Antigravity 按本机实际存储方式做备份-写入-回读校验）。
- **Token 刷新并发保护（参考 `cockpit-tools/codex_account_runtime_switch.rs`）**：
  - 为每个账号维护独立的异步刷新互斥锁与递增 `token_generation` 版本号，防止后台额度刷新、预热和手动切号并发消费同一个 Rotating Refresh Token 导致互相踢下线。
  - 对当前正在被原生客户端使用的活跃账号，优先只读复用客户端最新 `access_token`，尽量避免与活跃客户端竞争触发 refresh；一旦刷新成功须原子回写密库并按需同步。

#### 4.2 配置应用与原子回滚
- 读写 `config.toml` 一律使用保留注释与格式的 AST 编辑库（如 Rust `toml_edit`），严禁整文件反序列化覆盖导致丢失用户未管理字段。
- 每次修改外部文件前先生成可恢复快照记录，写入采用同目录临时文件 + `fsync` + 原子替换；失败或校验不通过自动还原。

#### 4.3 调度器与休眠恢复
- 定时额度刷新与预热调度基于**系统墙钟时间（Wall Clock）**持久化上次执行点，不依赖内存长 sleep；系统休眠唤醒或应用重启后重新评估状态，**绝不补发过期任务**。
- 多个后台轮询周期对齐节拍唤醒（参考 `magpie/beat.go`），降低托盘常驻时的空闲唤醒能耗。

---

## 5. 数据模型草案

- `Account`：`id`（UUID）、`platform`（`codex` / `antigravity_desktop`）、`canonical_identity`（稳定去重键，如 `platform + subject/email`）、`display_name`、`note`（普通非敏感备注）、`has_password`、`has_2fa`、`has_sensitive_note`（布尔摘要标记，供列表展示）、`plan_type`、`credential_ref`、`secret_note_ref`、`token_generation`、`requires_reauth`、`reauth_reason`、`enabled`、`last_checked_at`。
- `AccountSecretNote`（仅存于 AES-256-GCM 加密密库，由 `Account.secret_note_ref` 引用）：`account_password`、`two_factor_secret`（Base32 或 `otpauth://`）、`mail_url`、`phone_number`、`aux_email`、`updated_at`。
- `Provider`：`id`、`name`、`protocol`（`openai_responses` / `openai_chat` 等）、`base_url`、`credential_ref`、`wire_api`、`extra_headers_ref`、`enabled`。
- `Model`：`id`（内部 UUID，避免同名冲突）、`source_type`（`official` / `provider`）、`source_id`、`model_id`（上游 slug）、`display_name`、`capabilities_json`、`context_window`、`available`。
- `ModelPreference`：`model_uid`（外键指向 `Model.id`，而非原始 `model_id`）、`visible`、`sort_order`、`favorite`、`group_name`、`is_default`。
- `InstanceProfile`：`id`、`platform`、`name`、`is_default`、`bind_mode`（`official_account` / `provider`）、`bind_target_id`、`config_dir`（如 `CODEX_HOME`）、`user_data_dir`、`shared_assets_policy`、`extra_args_json`。
- `QuotaSnapshot`：`id`、`account_id`、`scope`（`account` / 模型组名，兼容 Antigravity 分组配额）、`window_type`（`5h` / `weekly` / `custom`）、`remaining_ratio`、`reset_at`、`source`、`collected_at`。
- `ConfigBackup`：`id`、`platform`、`instance_id`、`target_path`、`backup_path`、`before_sha256`、`reason`、`restored_at`、`created_at`。
- `WarmupPlan`：`id`、`account_id`、`mode`（`on_reset` / `daily_start` / `chained_threshold`）、`daily_times_json`、`chain_order`、`trigger_used_threshold`、`max_daily_runs`、`paused`。
- `WarmupWindowState`：`account_id`、`window_name`、`last_resets_at`、`last_used`、`warmed_at`、`last_daily_key`（`YYYY-MM-DD HH:MM`）、`pending`、`failed_count`、`idle_retries`、`next_retry_at`、`window_absent`。
- `OperationLog`：`id`、`category`（`switch` / `provider_apply` / `restart` / `warmup` / `import` / `backup` / `lan_sync`）、`target_summary`、`trigger_reason`、`result`、`error_message`、`created_at`（严格脱敏，不写入任何 Token/Key）。
- `PairedPeer`（局域网配对设备）：`device_id`、`device_name`、`os`、`public_key`、`last_addr`、`sync_providers`、`sync_secret_notes`、`sync_codex_oauth`、`role`（`leader` / `follower`）、`last_seen_at`。
- `SyncLease`（账号占用与主从租约）：`resource_type`（`scheduler` / `account`）、`resource_id`、`holder_device_id`、`token_generation`、`updated_at`、`expires_at`。

---

## 6. Codex 预热策略（参考 Magpie `codex_warmup.go` 与 `warmup_daily.go`）

Codex 的 5 小时和周额度窗口从**重置后的第一条请求**才开始计时；若重置后长期闲置，下一次重置也会随之延后。预热的目标是向符合条件的账号发送一条极小请求，在可控时机提前点亮窗口计时（**首期仅对 Codex 开放，Antigravity 因风控较严默认不做自动对话预热**）。

### 触发机制（支持按账号组合配置）
1. **重置后自动开窗（On-Reset）**：定时巡检（如每 5 分钟）账号的 5 小时 / 周窗口；当检测到重置时间已过、用量回落，或窗口处于未点亮的空闲状态（`idle`）时，自动发送一次极小请求点亮窗口。
2. **每日定时开窗（Daily Start）**：可为账号配置每日开窗时间点（如 `08:30`）。若一次窗口重置距离下一个每日开窗时间不足一个窗口周期（`heldForDay`），则暂缓重置预热，等到设定时间点再点亮，避免错开主力工作时段。
3. **顺序错峰联动（可选，吸收阶梯需求）**：支持按账号序列配置错峰策略——例如早上先开窗账号 A；当 A 消耗达到设定阈值（如 50%）后再安排预热账号 B，依序推进，绝不并发轰炸全部账号。

### 幂等、防误扣费与风控保护
- **单次重置仅执行一次**：所有窗口状态持久化到 `WarmupWindowState`；应用重启、休眠唤醒不重复发、不补发过期任务。
- **防误花额外计费额度**：发送前检查账号配额状态；若套餐窗口已耗尽且该账号开启了按量 credits / 超额计费，直接跳过预热，避免消耗付费额度。
- **缺失窗口识别**：若某账号套餐本身不包含某类窗口（例如仅有 5h 窗口无周窗口），首次确认后标记 `window_absent`，不再反复触发。
- **有限重试与指数退避**：单次重置发送失败最多重试 3 次（`warmTries = 3`）；若请求成功但后端仍上报窗口未点亮，按指数退避延后复检（如 15 分钟起翻倍，上限 4 小时），避免频繁请求触发风控。
- **透明告知**：执行前在 UI 明确展示目标账号、预热模型、触发规则与「预热将消耗极少额度」提示，且每次触发记录原因、结果与时间。

---

## 7. 安全与隐私边界

- 不拦截、不代理、不记录官方客户端的请求正文与对话内容。
- API Key、OAuth token、refresh token、账号密码、2FA 秘钥、手机号及授权回调绝不进入普通日志、明文索引、报错信息或默认导出文件。
- 界面中密码与 2FA 秘钥默认掩码隐藏，点击眼睛图标才明文显示；复制密码或 2FA 秘钥/验证码后可配置自动清空剪贴板。
- 导出默认排除凭据；如需迁移凭据，必须由用户显式勾选并使用口令保护的 AES-256-GCM 加密包。
- 启用 Codex 中转站时，UI 明确告知将修改的文件路径、目标上游及该中转站 Key 将写入目标实例配置（切回官方模式时自动清理）。
- 额度刷新、连通性测试与预热均明确标示实际使用的账号或供应商，防止误用官方额度或产生意外费用。

---

## 8. 迭代计划

### 阶段 0：外部能力探针（Spike，2～3 天，不写 UI）
在搭建正式抽象和数据库表前，用最小 Rust 命令行脚本实测并锁定核心外部事实：
1. 验证当前版本 Codex（macOS + Windows）的 `auth.json` / 钥匙串存储、`config.toml` 官方与中转模式切换、`app-server` 进程树识别与无感重启、额度查询接口。
2. 验证当前版本 Antigravity 桌面端（macOS + Windows）的凭据存储路径、安全交换与回读、分组额度接口及 `language_server` 重载行为。
3. 抽样确认 Magpie 与 Cockpit Tools 当前版本的数据目录结构，反推敲定最终 SQLite Schema。

### 阶段 1：可运行骨架与基础设施
初始化 Tauri 2 + React/TS + Rust 项目、托盘常驻、SQLite 迁移、AES-256-GCM 信封加密密库（单 Master Key）、`toml_edit` 无损配置读写与 `ConfigBackup` 原子回滚机制、脱敏日志。

### 阶段 2：Codex 官方账号、额度与服务重载
实现 Codex 官方账号发现/登录、Token 并发刷新锁与代际校验、5 小时/周额度展示、默认实例切号，以及 `app-server` 无感重启与 Windows 句柄继承兜底策略。

### 阶段 3：Codex 中转模型与多开独立实例
实现中转供应商管理、统一模型工作区（展示、排序、收藏、筛选）、默认实例在「官方直连 / 单中转直连」间的无损切换与回滚、基础连通性测试，以及 Codex 隔离独立实例（独立 `CODEX_HOME` + `--user-data-dir`）的创建与并行启动。

### 阶段 4：Antigravity 桌面端
实现 Antigravity 桌面端官方账号发现/授权、备注、分组额度查看、6 步安全切号（含对话忙态检测与自动回滚）以及服务进程重载/桌面端启动。

### 阶段 5：Codex 预热、自动切换策略与导入迁移
实现参考 Magpie 的 Codex 窗口预热状态机（On-Reset + Daily Start + 顺序阈值联动 + 退避与防误扣费）、可配置的额度预警/自动切换策略，以及 Magpie / Cockpit Tools 的只读预览导入与去重迁移。

### 阶段 6：局域网加密配对与跨机同步
实现 mDNS / 手动地址发现、6 位一次性配对码端到端加密通道、分层增量同步（默认同步中转站、模型偏好与加密安全备注；可选 Codex OAuth 同步与令牌交接）、单主调度租约及设备占用提醒。

---

## 9. 验收重点

- macOS 和 Windows 均能稳定运行、托盘常驻、正确初始化信封加密密库（无 Windows 凭据超限报错，无 macOS 重复钥匙串弹窗风暴）。
- Codex 默认实例在「官方账号直连」与「单中转站直连」之间切换干净无残留，修改前有备份、失败可一键回滚，且切换时保留 Switchyard 内的另一侧数据。
- Codex 独立实例可为不同官方账号或中转站分别独立运行，彼此配置与登录态互不污染。
- Codex 切号/切中转后优先通过重启 `app-server` 无感生效；Windows 超时能按设置走兜底重启或明确提示，绝不未经确认强杀用户窗口。
- Antigravity 桌面端仅管理官方账号与切号，切换前有忙态检测与备份回读，不误杀终端内其他独立进程，且全程官方直连。
- 额度缺失或过期时显示真实状态与最后采集时间，不虚构剩余额度。
- Codex 预热按窗口重置/定时/阈值规则幂等执行，防重复、防误扣付费 credits，暂停或休眠恢复后不补发过期任务。
- 导入流程提供清晰预览、按规范身份去重，并安全迁移或引导补全缺失凭据。
- 局域网双机配对全程加密，默认只同步零风控项；开启 Codex OAuth 同步时单主调度与占用提示生效，无双机并发刷新互踢。

---

## 10. 外部兼容性与降级原则

Codex 与 Antigravity 桌面端的本地凭据格式、进程命名/命令行参数、额度接口与配置键会随版本迭代变化。所有外部协议均封装在对应适配器内并以本机实测为准；版本变更导致某字段或能力失效时，明确呈现降级状态并停止破坏性写入，不把未验证的内部文件格式作为长期稳定接口。
