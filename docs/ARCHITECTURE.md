# 架构

本文只讲仓库的分层、依赖方向与目录职责，用于回答「这段逻辑应该写在哪一层」。
产品功能见 [README.md](../README.md)，构建与发布命令见 [DEVELOPMENT.md](DEVELOPMENT.md)，
内置会话悬浮窗的模块约束见 [companion.md](companion.md)，工程约定与验证入口见
[AGENTS.md](../AGENTS.md)。

## 三宿主与依赖方向

同一份 `wb-shift-core` 被三种宿主复用：宿主只做协议适配，不含业务规则。

| 宿主 | 目录 | 入口 | 调用链 |
| --- | --- | --- | --- |
| 桌面 App（Tauri 2） | `src-tauri/` | `src-tauri/src/lib.rs` 的 `run()` | 前端 `invoke` → Tauri command → core |
| WebUI（本地 HTTP） | `crates/wb-shift-server/` | `src/main.rs` 的 `serve()` | 浏览器 `fetch` → axum 路由 → core |
| CLI | 同上（同一个二进制） | `src/main.rs` 的 `main()` | 终端参数 → core |

```
src-tauri/src/commands/（按业务域拆分的 Tauri command） ─┐
                                                       ├─► wb-shift-core（纯 Rust）
wb-shift-server/src/api/handlers/（按业务域拆分的 axum handler）┘
```

`wb-shift-core` 只依赖通用库（reqwest / rusqlite / tokio 等），不依赖 tauri、axum，
也不依赖前端 `dist/`。

- `wb-shift-core` 是唯一业务层：`crates/wb-shift-core/src/lib.rs` 只导出 `modules`，
  具体能力按业务域放在 `crates/wb-shift-core/src/modules/`。
- 两个宿主只做「参数解析 + 结果/错误字符串化」，且保持同源：
  `src-tauri/src/commands/`（Tauri IPC）与 `crates/wb-shift-server/src/api/handlers/`（REST）
  按业务域一一对应，覆盖同一批能力。新增能力时三处一起改：core 实现、两个宿主包装、
  前端路由表；`node scripts/check-command-routes.mjs` 在 CI 里校验三方名字/路径一致。
- 宿主内部结构：`commands/mod.rs` 与 `api/mod.rs` 只做模块声明与 re-export，
  `commands/<域>.rs` / `api/handlers/<域>.rs` 放薄包装；router 只在
  `api/router.rs` 装配一次。命令名、HTTP 路径与返回契约保持不变。
- 请求体是宿主层的协议契约：高风险接口在 `api/dto.rs` 定义明确类型（`#[serde(rename_all =
  "camelCase")]`，字段名与 Tauri command 参数逐字一致），失败统一成 400 + `{ok:false,error}`。
  仍是 `Json<Value>` 的 handler 登记在 `scripts/api-contract-baseline.json` 并写明理由，
  `node scripts/check-api-contract.mjs` 校验「DTO ↔ Tauri 参数」并拒绝未登记的新弱类型边界。
  响应体不需要两份定义：两个宿主都直接返回 core 的 `serde_json::Value`，形状天然同源。
- 前端不共享 Rust 类型：契约在 `src/lib/types/`，双通道适配在 `src/lib/api/`。
- 长任务状态归任务所有：`POST /api/switch` 的运行标记由 `spawn_blocking` 内部守卫清除，
  请求 future 被取消（浏览器断开）不会遗留「永久运行中」，后台仍在写数据时也不会放行第二次
  切换（见 `crates/wb-shift-server/src/api/state.rs` 的 `SwitchState` / `SwitchRunGuard`）。

## 六个 crate

Workspace 成员与共享依赖版本见根 [`Cargo.toml`](../Cargo.toml)。

| crate | 产物 | 职责 | 入口 |
| --- | --- | --- | --- |
| `wb-shift-core` | 库 | 全部业务逻辑（账号 / 会话 / 统计 / 限额 / 更新等） | `src/lib.rs`、`src/modules/mod.rs` |
| `wb-shift-server` | 二进制 `workbuddy-shift` | WebUI：axum API + `rust-embed` 嵌入 `dist/`；同时是 npm 安装形态的 CLI | `src/main.rs`、`src/api/` |
| `workbuddy-shift-desktop`（`src-tauri`） | 桌面 App（lib `wb_shift_lib`） | Tauri 宿主：commands、托盘、更新、单实例锁、悬浮窗宿主边界 | `src/lib.rs` |
| `companion-core` | 库 | 悬浮窗的会话监控与状态归一化（各客户端 hook / 日志解析） | `src/lib.rs`、`src/adapters/` |
| `companion-runtime` | 二进制 `companion-runtime` | 悬浮窗本地监控服务与 hook 客户端，作为 Tauri `externalBin` 打包 | `src/main.rs` |
| `companion-desktop` | Tauri 插件库 | 悬浮栏 / 设置窗口、命中测试、位置持久化 | `src/lib.rs` |

要点：

- `wb-shift-core` 不依赖 Tauri 也不依赖 Axum；这两个重依赖只出现在宿主 crate。
- `companion-*` 三件套与 `wb-shift-core` 互不依赖，只通过 `src-tauri` 装配进来
  （`src-tauri/src/companion.rs` 给插件传资源根与运行时路径）。
- `companion-desktop` 的 `links = "tauri-plugin-companion"` 决定 Tauri 权限命名空间，
  改名时要同步 capability 与前端 `plugin:companion|` 前缀，见 [companion.md](companion.md)。
- 宿主与 companion 也已按职责目录化：`src-tauri/src/tray/`（`menu`/`icons`/`platform`/`actions`）、
  `src-tauri/src/update_service/`（`state`/`download`/`install`/`tray_bridge`）、
  `companion-desktop/src/plugin/`、`companion-desktop/src/rail_settings/autostart/`（三平台子模块）、
  `companion-core/src/adapters/{workbuddy,codeg/{events,child}}/`、`companion-core/src/custom/engine/`；
  入口文件只做装配，事件/命令/持久化契约未变。

### wb-shift-core 模块地图

> 口径：本表**穷举** `crates/wb-shift-core/src/modules` 下的全部模块（含单文件模块与仅做 re-export 的目录入口），新增模块必须在此登记；宿主层（`src-tauri` / `wb-shift-server`）与前端按域另述，不在本表。
>
> **穷举由人工保证，门禁只能兜底一半**：`scripts/check-structure.mjs` 的提示判据是「模块名在本文件里一次都没出现」，所以它能挡住「新增模块完全没露面」，但**挡不住**「正文提过、地图漏登记」——本文件里 53 个模块名每个都至少出现 2 次（地图 + 正文），删掉地图里一行不会触发任何警告。新增模块时**不要**依赖门禁替你把这一行补上。

| 主题 | 模块（`src/modules/` 下） |
| --- | --- |
| WorkBuddy 原生项目 | `workbuddy_projects/` 通过 WorkBuddy 项目服务读写项目，分离专家与技能资源、预览比较、配对基线、执行进度和本地会话归属。 |
| 账号与切换 | `account/`（`store` 账号库读写、`display` 展示名与头像口径、`identity` 同一账号跨来源归并、`credential_presence` 凭据存在性（AT/RT 是否任一非空，供 credits / checkin / travel 在发请求前短路）、`source` 凭据来源 `credentialSource`＝`oauth`/`local`/`import`，决定 live 里的加密信封该照常刷新还是跳过）、`auth_file/`（`read` 读官方认证文件、`sync` 回写）、`at_rest/`（`envelope` 信封格式、`key` 口令派生、`live` 按需解密本机 live 凭据，读写各自开关）、`switch/`（`plan` 切换计划、`execute` 执行；跨客户端切换的唯一入口）、`variant.rs`（档位单一来源）、`oauth.rs`、`relogin.rs`（原位重登：OAuth 结果写回既有账号，UID / 档位不一致拒写）、`credential_owner/`（`store` 本机 role/owner/inflight marker/gate-events 四文件的持久化与跨进程锁；`gate` 唯一 RT 闸门、owner 迁移、安全交接与宿主读模型；`handoff` 客户端登录态快照：切走原样保存 `account`+`auth`、切回四道校验后原样写回、有快照时禁止收回所有权）、`export_import/`（`export` 导出记录装配、`import` 合并语义与导入前的只读探活（Q25：只发一次请求、绝不刷新、401 = 失效 / 403 与网络失败 = 未知、只标记不拦截）、`crypto` 口令派生 + AES-256-GCM 信封、`encrypted` 加密导出的文件桥接与口令策略）、`credential_events/`（凭据事件 JSONL：五固定字段 + 可选 `count`、同键 60s 节流内累加 `count` 而不动 `ts`、坏行原样保留）、`settings_sync/`（`merge` 冲突规则、`apply` 落盘：只同步账号目录下的 `preferences.json`，`expert.json` / `skill-picker.json` 不碰）、`automation_sync.rs`（切号时的定时任务：只读提示 + 可选同步，默认关闭）、`process/`（`mod.rs` 公共入口 + `version.rs` 客户端版本的全仓唯一实现 + `windows/`（进程/注册表/解析）+ `win_close.rs`（Windows 可见窗口 `SC_CLOSE` 投递与窗口标题探测，当前由 `vscode_ext` 使用，二期接入其余客户端）+ `windows/self_guard.rs`（关进程前的自我保护：进程内 Toolhelp32 快照取祖先链 + `IsProcessInJob` 探测、fail-closed 判定与拒绝文案）+ `macos.rs` + `linux_proc.rs`（Linux 纯决策：`/proc/<pid>/exe` 真实文件名精确等值、`(pid,starttime)` 复核、从自身起算的祖先链；禁止 `pkill -f` / 命令行子串匹配）+ `linux_proc_io.rs`（`/proc` 采集与精确 PID 信号）+ `linux_proc_close.rs`（关闭编排：预检、逐个复核、失败后复核兜底）） |
| 会话复制 / 同步 / 恢复 | `session/mod.rs`（公共入口与共享口径）、`session/paths.rs`（存储/数据根与命名空间）、`session/query.rs`（会话列表、DB 探测与会话行存活索引 `LiveSessionRows`）、`session/copy/{mod,entry,body,db,db_spaces,plan,plan_prepare,plan_execute,repair,same_content,preview,migrate,stream}.rs`（issue #59：`preview` 三档分类、`migrate` 用户主动迁移）、`session/copy/memory.rs`（issue #209：把工作记忆 `MEMORY.md` 同步到目标账号）、`session/copy/pinned.rs`（issue #205：把 `conversations.json` 的 `pinned` 数组同步到目标账号）、`session/archive_claimed/`（issue #61：认领后可选补齐归档，只对本次新认领的会话对生效）、`session/exec/{mod,backup,write,write_replay}.rs`、`session/sync/{mod,preview,liveness,plan,wait}.rs`、`session/sync/expert_binding.rs`（复制前的专家绑定只读判定：自建专家在目标账号会悬空）、`session/recovery.rs`、`session/discard.rs`（手动结束卡住的同步记录）、`session/preflight.rs`（ISS-04 第一步：大文件传输预检纯函数，阈值/确认/警示三档 + 磁盘内存差额判定）、`session/run.rs`、`session/tests/`、`rewrite.rs`（正文 JSONL 的会话 id 改写：逐行精确等值 + `_meta` 子树子串，两条通道五条写入路径共用一份实现）、`session_backup/`（`backup` 建备份、`lifecycle` 保留期与轮转、`cleanup` 清理过期备份）、`session_groups/`（`view` 列表/详情、`liveness` 插件/IDE 的组级存活汇总与清理拒绝原因、`sync` 配对、`sync_all` 跨组安全批量（一次确认同步所有可安全快进的副本，分歧组整组跳过、编辑器只关/开一次）、`members` 成员操作、`graph` 统一批次、`maintenance` 失效组清理、`jetbrains_guard` 切换前的组一致性守卫、`legacy_import` 旧版关联导入的宿主门面（WorkBuddy 专用：`legacy_import_{status,preview,apply,dismiss}`） |
| 会话关联存储与判定 | `session_link.rs`（模块声明与 re-export）与其子模块 `session_link/{content,content_repair,link_store,operation_log,preview,sync_decision}.rs`、`session_link/link_store/{baseline,store,sanitize}.rs`（`baseline` 配对基线、`store` 模型与主表读写、`sanitize` 失效基线的分级自愈与只读审计）、`session_link/legacy_import/`（`detect` 只读识别旧版目录与旧摘要算法 / `preview` 四类分类与计划装配 / `recover` 单个配对基线的正文证明与重算 / `apply` 两阶段提交与中断恢复）、`session_link/tests/` |
| 其它客户端 | `codebuddy_cli/`（`state`/`settings`/`helper`/`switch`）、`codebuddy_ide/`、`codebuddy_cn_ide/`（`switch` + `switch_probe` 切号前令牌探活/陈旧先刷新 + `switch_watch` 切号后 180 秒观测与自愈 + `session_link`）、`codebuddy_ide_session/`、`codebuddy_ide_session_sync/`、`vscode_ext/`、`vscode_session/`（`list` 旧目录树会话枚举、`workspace_names` 从客户端 `workspaceStorage/<id>/workspace.json` 反查 `history/<md5(路径)>` 的真实目录名，未命中则不下发名字）、`vscode_session_sync/`（`index` 工作区索引四态/定位/会话目录证据、`liveness` 会话存活判定（三处消费方共用）、`register` 复制后登记、`preview` 预览、`plan`/`exec` 同步、`backup` 回滚）、`vscode_session_link/`、`vscode_cn_inject/`（`inject`/`write`/`safestorage`：往 VS Code 中文版注入账号状态，带回滚；`handoff`：CodeBuddy 国内/国际版 IDE 登录态快照——切走前原样保存 `state.vscdb` 的 secret、切回时四道校验后原样写回，避免旧 token 重放触发 12153，含 `renewalRestoredFromSnapshot` 标记）、`jetbrains/`（`mod/status/switch/detect/...`，`diagnose` 输出切换前诊断与阻断原因）、`launcher/`（`mod`/`platform`：打开/聚焦客户端，**不杀进程、不强制新开实例**，区别于切换用的 `launch_*`） |
| 存储查看与清理 | `storage/`（`catalog` 分类聚合、`catalog_client` 客户端根的顶层目录分类、`snapshot` 单次遍历快照（总览/会话/回收站共用）、`protected` 受保护目录判定与延迟计量、`reveal` 文件管理器定位（`scope=storage` 白名单 / `scope=cwd` 只读任意绝对目录）、`roots.rs` 白名单根与破坏性路径校验 + `roots/index.rs` 单根的只读用量归集、`sessions` 会话资产包（正文 / 附属目录 / 四类索引与快照）、`sessions_scan` `projects/` 索引与按扩展名的 id 集合扫描（`sessions` 的只读输入，链接一律不计入）、`redundancy` 冗余副本判定（同关联组、同 uid、同 variant 的存活副本 > 1，跨账号合法副本不算冗余）、`revalidate` 外部删除后的重校验（只接受 `session:`/`category:`/`trash:` 标识，不接受任意路径）、`clean/{db,paths,plan,redundant}` 清理（先出计划、dry-run 只回计划、执行逐项进回收站；校验失败零写入、会话类要求客户端退出、删行前整库备份 + 整行快照）、`trash/{mod,move_}` 回收站（同卷 `rename` / 跨卷「复制 → 校验 → 删源」，manifest 存整行快照，恢复按原 id 重插；破坏性动作不静默永久删除）） |
| 限额 | `limits/`（`scan` 日志扫描、`parse/{mod,workbuddy,ide_cli}` 解析分类、`ledger/{mod,cache,payload}` 台账与缓存、`payload` 输出、`session_owner` 「会话归属兜底」的唯一启用判定与查询（批量/逐事件两条调用路径共用）、`vscode_ext` VS Code 插件日志能力探测（只诊断，不产出限额条目））、`rate_limit_events/`（`state`/`parse`/`watch`）、`rate_limit_hook/`（`install`/`uninstall`/`status`） |
| 统计与自动化 | `credits/`（`http` 取数、`resources` 投影、`credentials` 凭据缺失的前置判定：一个 token 都没有时请求根本不发）、`credit_usage/`（`collect`/`project`）、`credit_ledger/`（把官方窗口抓到的逐请求明细落 SQLite，`request_id` 主键去重，补官方只给 30 天窗口的历史）、`official_usage/`（`fetch`/`parse`/`aggregate`、`probe` 窗口天数探测（单账号一次，判断服务端到底接受多少天））、`token_stats/`（`jsonl` 解码、`ide` 数据源、`projection` 聚合、`cache` 文件缓存、`attribution` 单次扫描内的共享上下文（归属索引 + 存活键）、`codebuddy_lib` 新版 CodeBuddy 会话库 `~/.codebuddy` 的归因管道、`history` 历史库写入侧、`history_merge` 历史库读取侧（把已删除会话拼回实时响应）、`history_settings` 「已删除会话的统计」设置面）、`usage_origin/`（`index`/`backfill`：复制/同步后「历史消耗归来源账号」的分段继承记录）、`checkin/`（`status`、`window` 时间段、`cycle` 轮次、`logs`）、`daily_activity/`（`protocol/{mod,acp,console}` 五步流程、`transport` HTTP 抽象、`dns` 沙箱域名 DoH 兜底、`state` 同账号同日去重：国际版没有签到，改跑每日活跃会话）、`travel/`（`status`/`cycle`/`config`）、`rotate/`（`decision`/`cycle`/`logs`）、`refresh.rs`、`refresh_audit.rs`（固定字段的 500 行环形刷新审计）、`refresh_activity.rs`（R14 T01：审计 → 每账号「最近一次手动 / 后台续期」的只读聚合，只读不写、缺失/损坏降级为空） |
| 基础设施 | `config/`（`paths` 路径与环境变量、`store` 原子写/通用 JSON、`http` 请求与错误归一化 + 共享 `is_unauthorized`/`parse_number`、`failure` 传输层失败分类器（四档判据与提升规则）、`configs/{mod,checkin,travel,automation,bundle,credential,token_history}` 业务配置与设置包导出导入）、`notifications.rs`、`backup.rs`（备份目录的唯一命名，三套通道共用）、`error_log.rs`、`export_file.rs`（文本导出落盘：只允许 `.csv`、16 MiB 上限、原子写）、`diagnostics/`（`facts` 事实投影（读账号 / 令牌的唯一入口）、`redact` 脱敏纯函数、`report` 报告装配与 `.txt` 落盘）、`update.rs`、`linux_keyring.rs`（仅 Linux）、`locks.rs`（进程内锁获取 helper：中毒返回错误或显式恢复）、`failure/`（ISS-05 失败契约映射：`{code,message,hint,detail}` 纯函数分类、分模块关键词映射表、`SHIFT-UNKNOWN` 兜底；不接线）、`runtime_marker/`（ISS-06 运行标记：`runtime/active-operation.json` 开始写/结束删/启动消费，异常退出横幅数据 + 高风险确认文案常量） |

> `session` / `session_link` 已拆成目录模块（文件即子边界）；对外仍从 `session::` /
> `session_link::` 的 re-export 使用，调用方不需要跟着改路径。

会话关联的**旧版导入**（issue #58）单独说清四件事，避免下次误改：

1. 旧主表与当前主表**都写 `version = 1`**，但正文归一化规则不同（会话 id 占位符与总摘要
   域前缀都换了，具体字符串只在 `legacy_import/detect.rs` 的两个常量里出现一次），
   因此旧基线**不能**直接当新格式读；
   导入必须先用旧算法校验旧基线自洽，再用成员正文作证据（旧摘要是有序前缀）重算新摘要；
2. 只导 WorkBuddy 命名空间；旧版为 VS Code 插件 / CodeBuddy IDE 各存的一份只做只读识别，
   在预览里标注「属于其它宿主，本轮不导入」；
3. 落盘顺序固定为「中间态标记 → 基线 → 主表」。中断时会出现「有基线、没主表」，
   `link_store::store::has_unfinished_traces` 只在该标记存在时豁免这类现场（否则主文件一旦
   缺失就整库不可写，用户只能手工删掉自己刚导入的进度）。重跑同一份导入幂等：已提交的组
   归入「已存在」，计数不叠加。
4. 预览把每组判成**四类**之一（`LegacyGroupClass`，serde 值与前端 `src/lib/types/legacy-import.ts`
   逐字一致）：`importable`（旧基线自洽且成员正文能证明它）/ `exists`（新版已有等价内容，
   幂等跳过）/ `conflict`（与新版已有数据冲突，整组跳过并保留现有数据）/
   `baselineUnrecoverable`（关联可以保留，但历史同步进度无法证明）。分类与「这组会不会被
   写入」是同一份判据（`preview` 出计划、`apply` 只执行计划），不要在执行侧另写一遍。

会话**副本预览与主动迁移**（issue #59）与上一段是两条独立的路，不要混：

1. 预览只读：`session/copy/preview.rs` 把「源会话 ↔ 目标账号」判成三档（可直接复制 /
   目标已有同内容未关联会话（可认领）/ 目标已有同内容且已关联），并下发预览凭据；
   判定结论与 `copy_sessions_cross` 的内容级去重（`same_content.rs`）必须同源，
   分开维护就会出现「预览说会认领、执行却另写一份副本」；
2. 迁移是**用户主动**动作且默认关闭：`session/copy/migrate.rs` 只在调用方显式传
   `migrateSessionIds` 时执行，且必须持有预览凭据；未勾选时行为与旧版本逐字一致；
3. 迁移中断留下的操作记录**不豁免**：只有 `session-links/legacy-import-pending.json`
   存在时 `has_unfinished_traces` 才放行，迁移现场仍走既有的「未完成操作」拦截与补完路径。

会话**批量同步的失败语义**（issue #62）也是同一份判据的两面，改一处要连带看另外两处：

- **失败作用域**只有两档（`session_groups/sync.rs` 的 `PairSyncFailure` / `SyncFailureScope`）：
  **Target** = 这个副本自己的写盘或复核失败，换下一个副本继续；**Batch** = 存储不可用、
  客户端操作锁抢不到、宿主运行态档位能力不成立这类**共享**前置条件不成立，再试还是同一个
  失败，立刻停止。分档只为一件事故：单个副本失败不得中断整批。
- **`notAttempted` 不是失败**：Batch 级失败后剩余目标进 `notAttempted`（`reasonCode:
  "batchAborted"`），它们**没执行**、一个字节都没碰。回执的槽位因此不可互换——
  `errors`（试了、没做成）/ `skipped`（判定为不该动）/ `notAttempted`（没轮到），
  把「没轮到」并进 `errors`，用户会以为又多失败了 N 个；反过来让它们凭空消失，
  「成功 N + 失败 M」的差额就没人解释。
- **`noBehind` 与 `unverifiable` 是两件事**（`session_groups/sync_all.rs`）：
  `noBehind` 表示组内每个副本的状态都是**确定**的（已最新 / 已失效 / 已被替代 / 正文不存在），
  即「确实没有待同步的副本」；`unverifiable` 表示组内有副本**判不了先后**（`unknown`，
  例如缺可验证的配对基线），本次没判、也不替用户判。后者整组跳过时给 `unverifiable` 原因码；
  **混合组**里 `behind` 的照常进 `targets`，判不了的成员逐条进 `skipped`（同一个原因码、
  同一句 `UNVERIFIABLE_MESSAGE`，只有一处文案），绝不让它们静默消失——否则「成功 N +
  失败 M」会凭空少几个副本。判据没有放宽：这两类都既不会被选成目标、也不会被写入。

会话**恢复报告**里有两个不可互换的口径（`session_link/operation_log.rs` 的 `RecoveryReport`）：

- `is_clean()` = 「没有任何异常项」，**可重试的也算异常**。这是**复制准入闸门**的口径
  （`session/copy/plan.rs` 的 `unusable`）：现场没收敛就不许再写第二个副本。它**没有**被
  下面两个访问器取代，两个口径都要留；
- `blocking_issues()`（`retryable == false`）与 `retryable_issues()`（`retryable == true`）
  按项分开，两者之和恒等于 `needs_recovery.len()`。报告口径只把前者算进 `needsRecovery`，
  后者单独给一个 `retryableRecovery` 条数（装配在 `session/run.rs` 的
  `recovery_report_fields`，同档与跨档两个入口由构造保证一致）：可重试项是瞬时 IO
  （映射库 / 文件暂不可用），下次同步会自动重试，报成「需要恢复」只会让用户白等一条
  永远自愈的假警报；
- `retryable: true` 是**既有宿主契约**（允许账号切换与 App 启动），不只是「故障可重试」；
  同步尚未恢复一致时必须为 `false`。另外 `unfinished_after > 0`（操作记录还在）一律算
  需要恢复，不分是否可重试——记录还在就是没写完。

会话「存活」判定有两套依据，按客户端分派，互不串用：

| 客户端 | 判定依据 | 实现 |
| --- | --- | --- |
| WorkBuddy | `workbuddy.db` 的 `sessions` 行（按成员档位读库） | `session::group_any_alive` |
| VS Code 插件 / CodeBuddy IDE | 工作区索引 `index.json` 条目**或**会话目录 `history/<workspaceHash>/<conversationId>/` | `vscode_session_sync::liveness`（`LivenessJudge` / `SessionLiveness`） |

插件侧的判定优先级是「索引命中 → 目录存在 → 两者都没有时看四态」：目录比索引条目更可靠，
`index.json` 损坏 / 半截写入 / 条目被改归属时条目会缺失，会话目录却还在。目录集合与定位表
来自**同一次**遍历（`conversation_index_scan` 进每个工作区目录时顺手 `read_dir`），
**不得**为每个待判定的会话单独 `is_dir()`。链接（符号链接 / junction）指向的目录同样算证据：
普通目录项走 `DirEntry::file_type()`，链接项补一次跟随判定。判定结果按 `(spec, root, uid)`
缓存，一个请求内一个账号只扫一遍盘；预览 / 管理页 / 批量清理三处共用同一份结论
（`session_groups::liveness` 做组级汇总与拒绝原因），所以**管理页隐藏的组 ≡ 清理能删的组**。

四态只回答一个问题——「不在索引里」能不能当作会话已消失：

| 状态 | 含义 | 索引与目录都没命中时 |
| --- | --- | --- |
| `Absent` | 历史目录不存在（账号从未用过 / 数据根不对） | `Unknown`：读路径不过滤，写路径拒绝整次清理 |
| `Unavailable` | 目录在，但一份 `index.json` 都没解析成功 | 同上 |
| `Partial` | 有索引文件的工作区里只有一部分解析成功：`ids` 只是**可读分片**的并集 | 同上（`Partial` 下命中可读分片即 `Alive`） |
| `Available` | 每一份索引都解析成功 | `Gone`：读路径过滤，写路径可删组 |

分母只数**含 `index.json` 的工作区目录**：目录在却没有索引文件通常是客户端正常状态
（空工作区 / 尚未写入），把它算进分母会让「有一个空工作区」就永远 `Partial`，该客户端的
清理被永久拒绝；那种现场若会话真的存在，目录证据会兜底。

`Partial` 是关键的一格：只读分片里没命中**不能**证明会话已消失（损坏的那份里可能正装着
它），所以两侧都向「不删 / 不隐藏」的方向取舍。读路径在非 `Available` 时 **fail-open**，写路径
在非 `Available` 时 **fail-closed**（`Partial` 的落点是「找到就活、找不到就判不了」）——破坏性
操作绝不「读不到就当全死」，但也不会因为一处损坏就永久挡住全部清理（会话目录存在即可正常
处理，这是 2026-11 那一轮的收益）。定位表、四态与目录证据来自同一次目录遍历
（`conversation_index_scan`），不要新增第二份扫描逻辑。

管理页按客户端分派：`Workbuddy` 用 `sessions` 行，插件 / IDE 用上面的组合判定；插件 / IDE
的数据根解析不到时 **fail-open** 全部展示（读路径不因缺依据而隐藏）。

`list` 载荷的清理入口状态有两个键（**都始终存在**）：`deadGroupCount`（被隐藏的失效组数）
与 `pruneBlocked`（清理会被拒绝的原因，无阻塞时是 `null` 而不是省略）。两者由
`view::list_payload` **一处**装配（`list_at_with_index_root` 与用例共用），并且与批量清理
**同一趟判定**产出：

- 主表可读：`blocked` 非空 ⇔ `prune_dead_groups` 会拒绝，文案逐字相同；
- 主表损坏（`Unavailable`）：`prune` 返回 `Err`，所以 `pruneBlocked` 是同一句
  「会话关联组暂不可用：…」（`store_unavailable_reason` 是唯一来源，`detail` / `members` /
  `sync` 的错误也共用它）；
- 主表不存在（`Missing`，首次使用）：`prune` 返回 0 组而**不是**拒绝，`pruneBlocked`
  必须保持 `null`。

因此前端可以把「可点但必失败」的入口改成「禁用 + 展示原因」，不会出现前后端判定不一致。
`list_at` 只替换关联存储路径（数据根按客户端解析），`list_at_with_index_root` 连插件 / IDE
的数据根一起注入：用例因此能覆盖 `Ready` 分支从扫描结论到载荷的最后一跳（数据根解析不到
即是阻塞），而卡片正文无法注入、只用「主表里没有组」的现场跑通，全程不读真实客户端数据。

## 前端分层

`src/` 是主界面（React 19 + Vite + Tailwind + shadcn/Radix），`companion-ui/` 是悬浮窗的
独立 Vite 工程，两者不共享代码。

| 目录 | 职责 |
| --- | --- |
| `src/main.tsx`、`src/App.tsx` | 挂载、全局错误处理、侧栏布局与 5 条懒加载路由；footer/更新中心在 `components/app-shell/` |
| `src/pages/` | 页面；页面目录内按区块拆文件：`sessions/hooks/{use-session-groups,use-session-detail,use-session-actions}.ts`、`accounts/hooks/use-accounts-page.ts`、`accounts/components/`、`settings/hooks/use-config-autosave.ts` 等 |
| `src/components/` | 跨页面组件；`ui/` 是 shadcn 基础件；`account-card/` 账号卡片区块；`client-switch-account-*` 两个客户端共享切号弹窗；`app-shell/` 是侧栏 footer 与更新中心；`message-preview.tsx` 是会话详情预览的渲染层（表格/代码/列表/段落，只认 token 不写死颜色） |
| `src/hooks/` | `use-*` 轮询/可见性/更新状态/悬浮窗开关；`use-visible-interval` 是可见性轮询的唯一实现 |
| `src/lib/` | 纯逻辑与契约：`api/`（双通道）、`types/`（按域拆分）、`screenshot-demo/`（按域 fixtures + 分发）、`persisted-preference.ts`（localStorage 偏好唯一实现）、`credit-bar-palette.ts`（积分条三态配色的唯一来源，默认主题蓝）、`in-flight.ts`（列表刷新的「同一时刻最多一个请求」守卫，`force` 排队重拉）、`message-preview.ts`（会话详情预览的 Markdown 分块解析）、主题/格式化等 |
| `src/stores/` | zustand 状态；`accounts.ts`（账号库、状态快照、轮询去重）与 `credit-loading-holders.ts`（积分加载态的**非静默持有计数**：批次点亮、最后一个持有者熄灭，避免重叠批次互相熄灯，也避免静默请求抢占后灯没人关） |

### API 双通道

`src/lib/api/` 按业务域拆文件，统一从 `src/lib/api/index.ts` 再导出；页面只
`import * as api from "@/lib/api"`。核心适配在 `src/lib/api/core.ts`：

- 桌面 App：`invoke(cmd, args)` 调 Tauri command。
- WebUI：按 `ROUTES` 表把同一个 `cmd` 映射成 HTTP 方法与路径，`fetch` 同源服务
  （端口 / SSH 转发都跟随页面来源，不写死 `127.0.0.1:57910`）。
- 运行形态判定：`isWebui()`（无 `__TAURI_INTERNALS__`）、`isDesktop()`、`isDemoMode()`。
- 新增能力时，Tauri command 名必须与 `ROUTES` 的键一致，否则 WebUI 会报
  「webui 模式暂不支持该操作」。`node scripts/check-command-routes.mjs` 校验
  Tauri 注册、command 定义、ROUTES、axum 路由四方一致；`node scripts/check-api-contract.mjs`
  校验请求体 DTO 与 Tauri 参数一致；`node scripts/check-companion-contract.mjs`
  校验悬浮窗演示桥的 postMessage channel 两端一致；`node scripts/check-structure.mjs`
  校验长文件豁免表、core 依赖方向、旧名称与 capability 最小化。
- **结构化失败**：`src/lib/api/failure.ts` 里的 `ApiFailure`（`extends Error`）负责把
  `{ code, message, failureKind, httpStatus }` 从两端还原出来——webui 取非 2xx 响应体，
  桌面端对 `invoke` 的 `Err(String)` 做 `JSON.parse`（`failure_response` 的序列化结果本身就是
  JSON）。**协议只有这四个字段**：「下一步动作」是界面决策，由前端 `ACTION_BY_KIND` 映射
  （`login_expired→relogin`、`gateway_html→check_proxy`、`malformed→copy_diagnostic`、
  `upstream→无`），不往传输层加字段。`asError()` 的返回值**逐字未变**（仍读 `message`），
  新增的 `asFailure()` 只服务需要动作的新代码；Tauri 侧只有真正解析出结构时才替换抛出值。
  注意：切号（本地文件操作，不经过 `http_request`）与 OAuth 的 `fail_oauth` 都**不产生四档**，
  那些界面上动作行只在真有 `failureKind` 时出现，否则整块不渲染。
- **积分链路走「结果字段」而不是「异常」**：`get_credit_expiry` 返回 `Value`（不是 `Result`），
  失败也是一个正常 resolve 的 `{ ok:false, error, failureKind?, httpStatus? }`。
  档位由 core 的 `credits::credit_failure_result`（`resources.rs`）从上游响应原样透传
  （没有就**不写这个键**，`error` 文案一字不改），前端由
  `src/pages/credit-stats/credit-failure.ts` 的 `findCreditFailure` 从 `creditMap` 里挑出来，
  交给 `failureFromResponse()` 还原成 `ApiFailure` 再渲染动作行。**这条路径不能用
  `asFailure()`**——那读的是 reject 值，这里没有 reject。
- `get_credit_expiry` 结果里的 `failureKind` / `httpStatus` 目前是**预留字段**（前端
  `CreditExpiry` 不消费，动作画面已改由 `officialUsage.errors[]` 承载），由
  `credits/tests/failure.rs` 守护形状。**不要因为「没人用」就删**——那是契约的加法式扩展，
  删掉以后想再用还得再改一次协议面。

### Demo Mode

只读演示跑的是同一份前端代码，数据由 `src/lib/screenshot-demo/`（按域 fixtures + 薄分发）
提供：

| 开关 | 作用 |
| --- | --- |
| `VITE_DEMO_MODE=1` | 只读演示：`demoModeEnabled` 生效，写操作统一抛「演示模式下不可操作」 |
| `VITE_SCREENSHOT_DEMO=1` | README 截图 / 演示构建，同样只读 |
| `VITE_PAGES_DEMO=1` | GitHub Pages 部署：改用 `HashRouter`、Vite `base=/workbuddy-shift/` |

`call()` 在演示模式下只放行 `DEMO_READ_COMMANDS` 白名单里的读命令，其余直接拒绝；
`pnpm run build:demo` 产出 Pages 用的静态站点（见 `.github/workflows/pages.yml`）。
`src/lib/demo-contract.test.ts` 校验白名单与演示分发不漂移；悬浮窗演示的 postMessage
channel 由 `scripts/check-companion-contract.mjs` 校验。

### 内置悬浮窗前端

`companion-ui/` 由 `scripts/build-companion.mjs` 驱动：嵌入包输出到
`public/companion/`（`desktop.html` + `desktop-settings.html`），运行时二进制输出到
`src-tauri/binaries/companion-runtime-<target>`。构建时机与目录细节见
[companion.md](companion.md)。

## 数据存储

工具自己的数据在 `~/.workbuddy-shift/`；开发构建把家目录整体重定向到 `~/.wb-shift-dev`，
存储根随之变成 `~/.wb-shift-dev/.workbuddy-shift/`（见下文「沙箱」）。客户端数据只读写
各自产品目录；路径常量集中在
`crates/wb-shift-core/src/modules/config/paths.rs` 与 `variant.rs`。

### 工具存储根（`~/.workbuddy-shift`）

| 文件 / 目录 | 内容 |
| --- | --- |
| `accounts.json` | 账号库（含凭据字段；原子写） |
| `backups/` | 切换前登录态备份 + 会话操作备份（见「备份与恢复」） |
| `backups/settings/<uid>/<YYYYMMDD-HHMMSS>[-序号]/` | 设置同步前的目标文件副本 + `manifest.json`（含毫秒 `createdAt`）。序号只在同一秒撞名时追加（`-1` 起、不定宽、最多 8 次尝试），列表按 `createdAt` 排序；旧的 15 位目录仍可列举、可还原 |
| `auto_checkin_config.json`、`auto_checkin_logs.json`、`auto_travel_config.json`、`travel_cache.json` | 自动签到 / 自动旅行；保活策略版本 4 将 `keepalive_max_idle_hours` 默认从 12 抬到 72 小时（范围 1–720；保守迁移只抬「等于旧默认 12 或缺字段」的值，显式选过的其它值保留），版本 2 或更高的 `keepalive_days: 0` 保持用户显式关闭；Q1/Q20 再新增四个**增量**字段：`keepalive_only_when_due`（仅临期才续期，默认 false）、`keepalive_shard_days`（分摊天数，默认 7，范围 1–30）、`keepalive_jitter_min_ms` / `keepalive_jitter_max_ms`（账号间抖动区间，默认 500 / 3000，范围 0–10000，写反时交换）。四个字段都进设置包白名单，老包缺字段时按默认值补齐。Q5 另增 `keepalive_excluded_account_ids`（保活**独立**排除名单，TextList，默认空数组）：与签到的 `excluded_account_ids` 刻意不共用一份，进设置包白名单且缺字段豁免（老包导入后名单为空），命中该名单的账号在后台轮次与手动「立即保活」里都是 `skipped: excluded`、0 请求（账号卡片上的单账号「立即续期」不受它限制） |
| `keepalive-state.json` | 后台保活轮次的跨进程状态（Q6）：`{ version: 1, lastCycle: { startedAt, finishedAt, processed, elapsedMs }, retries: { "<variant>:<accountId>": { renewedAt, retryAt, attempts } } }`。用途只有两条：① 桌面端与 WebUI server 之间「上一轮刚跑过」的窗口（扫描间隔 × 0.8 = 12 分钟，参照点取 `startedAt`/`finishedAt` 较早者，避免长轮次白丢下一 tick）；② 失败账号的下一次重试时刻（`retryAt` = 本轮 + 一个扫描间隔，**不做退避阶梯**；条目上限 200，超出按 `retryAt` 最早淘汰，删号条目由轮次清理）。**它不是事实源**：文件缺失、JSON 损坏、版本高于本实现、权限不足一律降级为空状态照常扫描，坏文件由下一轮整份覆盖；`atomic_write` 写入 |
| `auto_rotate_config.json`、`auto_rotate_logs.json`、`auto_rotate_notify.json` | CodeBuddy CLI 自动轮换 |
| `rate_limit_config.json`、`rate_limit_state.json`、`hook-events.jsonl` | 限额配置、入账状态、hook 事件追加文件 |
| `hook.sh`、`hook-backups/` | 限额 hook 脚本；安装前把客户端原配置备份到这里 |
| `credit_usage_snapshots.json`、`official_usage_cache.json` | 积分 / 官方用量缓存 |
| `workbuddy_exe.json`、`codebuddy_cn_app.json`、`codebuddy_ide_app.json` | 各客户端安装路径缓存 |
| `desktop_preferences.json` | 桌面端本机偏好：`closeToTray`（默认 `false` = 关闭窗口即退出应用；开启后 ✕ 收进托盘常驻后台）。仅本机、不进设置包、不上云，WebUI 无对应业务 |
| `codebuddy_ide.json`、`codebuddy_cn_ide.json`、`vscode_ext.json`、`jetbrains.json` | 各客户端当前账号 / 切换状态 |
| `github_config.json`、`notifications.json`、`error.log` | 更新代理配置、提示存档（后台保活提醒按不可逆账号键去重）、前端错误日志 |
| `renewal-role.json` | 本机设备角色（`primary` / `readonly`）。**不进设置包**；文件缺失按 `primary` 读；`readonly` 时所有 RT 入口在 core 闸门处 0 请求，且禁止切号/安全交接等凭据写向客户端的动作 |
| `credential-owner.json` | 每账号凭据所有权与代次：`{schemaVersion, accounts:{<accountId>:{owner,generation,fingerprint,updatedAt,updatedBy,reason,rtJtiPrefix}}}`。**本机私有，永不进导出 / 备份 / 设置包**；owner ∈ `shift` / `official_client` / `handoff_pending` / `unknown` / `response_unknown` / `revoked`（`revoked` 粘性，只有一次新的 OAuth 重登可清除）；fingerprint 是 RT 明文的 sha256 前 16 位，仅用于代次对账 |
| `inflight/<sha256(accountId)[..16]>.json` | 单次 RT 消费 marker：发 HTTP 前 `create_new` 原子创建（`attemptId` 标识），结果持久化后才按 id 删除。残留 marker ≤5 分钟视为「另一个刷新进行中」，更老视为结果未知 => 阻断该账号旧代重试；旧单文件 `refresh-inflight.json` 首次读取时迁移为 marker 并改名 `.migrated` |
| `refresh-gate-events.jsonl` | 500 行闸门事件环：`ts / account / trigger / decision / reason / owner / role / generation` 八个固定字段。`blocked` 行是「入口被调用且被闸门拦下」的验收证据；`allowed` 只表示闸门放行，是否真的发出 HTTP 仍以 refresh-audit 的 refreshed/temporary/revoked 行为准 |
| `refresh-audit.jsonl` | 500 行刷新审计，只含账号序号、受控触发/结果、HTTP 状态、耗时和 RT jti 前缀；401 请求阶段记在 error.log。**只读消费方**：总览页「最近手动/后台续期」（`GET /api/refresh-activity`）与账号列表的 `lastCheckedAt`（信封 / 已吊销账号没有 `expiresAt`、`refreshedAt` 也不推进，卡片靠它显示「最近检查：N 小时前」）。两者都只做 `read_to_string`，不触发环形裁剪 |
| `session_links.json`、`session-links/` | WorkBuddy 关联组、基线、操作日志、预览凭据；`session-links/legacy-import-pending.json`（旧版导入的中间态标记）、`session-links/legacy-import-notice.json`（「稍后再看」） |
| `vscode_session_links.json`、`vscode-session-links/` | VS Code 插件同构存储 |
| `codebuddy_ide_session_links.json`、`codebuddy-ide-session-links/` | CodeBuddy IDE 同构存储 |
| `locks/` | 跨进程锁：`session-ops-{variant}.lock` / `session-links.lock`（会话操作，顺序见 `session_link.rs` 文件头）、`credentials.lock`（凭据写入：切号写回 ↔ 令牌刷新回写同一把锁，见 `auth_file/sync.rs` 文件头）、`keepalive.lock`（桌面端与 WebUI server 的保活轮次互斥）、`refresh-audit.lock`（审计环形写入互斥）、`credential-owner.lock`（`renewal-role.json` / `credential-owner.json` / `refresh-inflight.json` 读改写互斥）、`refresh-gate-events.lock`（闸门事件环写入互斥）、`notifications.lock`（提示存档读改写互斥）、`error-log.lock`（双宿主错误日志互斥） |

续期审计为每次上游请求记录 `ts / account / trigger / outcome / httpStatus / prevRtJti / newRtJti / elapsedMs`。RT jti 只存前 8 位供配对，无法还原完整 jti 或令牌。账号序号按当时账号库快照计算，名单变动时需留意序号变化。同账号 5 分钟内两条 `refreshed` 的非空 `prevRtJti` 相同，提示疑似复用重放。一次 `refreshed` 后 30 分钟内出现 `revoked`，提示疑似高频轮换触发吊销。两种模式都需要上游证据才能归因。

桌面端与 server 在启动后检查一次，之后按 `config::KEEPALIVE_SCAN_INTERVAL`（15 分钟，**唯一取值来源**，两个宿主与 core 的重复轮次窗口都引用它）检查。轮次锁先于账号快照和 `credentials.lock`。未取到轮次锁的轮次静默跳过（不扫库、不发请求、空轮不写 `error.log`）。跨进程「上一轮刚跑过」由 `keepalive-state.json` 判定：窗口内整轮跳过并回 `skipped: {recent_cycle: 1}`，形状与正常轮次一致。首次续期可立即发出，后续账号请求之间保留抖动（区间来自 `keepalive_jitter_min_ms` / `keepalive_jitter_max_ms`，出厂 500–3000ms，`0/0` = 不等待）。凭据锁忙、网络暂时失败或落盘失败的账号写进 `retries`，`retryAt` 到点的下一轮优先复查（跨进程、跨重启有效）。账号的续期时间已经更新时，按新的时间重新判定。`POST /api/keepalive/run` 和桌面命令 `run_keepalive_now` 复用同一轮次，手动入口绕过后台时间策略、**不读也不写** `keepalive-state.json`，且排除需重登账号。确认为上游吊销的账号需 OAuth 重登，旧原因不明确的标记仍可按既有冷却复核。

桌面逾期告警阈值为闲置配置的两倍，最低 6 小时。通知历史沿用原文件，24 小时去重时间以哈希账号键持久化，独立于可清空的历史列表。账号页和桌面托盘在续期成功后重新读取状态。

三个关联命名空间互不可见：文件名 / 目录名不同，避免 WorkBuddy、VS Code 插件、
CodeBuddy IDE 的关联关系互相污染（见 `session/paths.rs` 的 `LinkNamespace`）。

R13 的旧版导入（issue #58）只在 `session-links/` 下**新增**两份文件：中间态标记
`legacy-import-pending.json` 与提示条的「稍后再看」记录 `legacy-import-notice.json`。
**没有任何既有文件 / 目录被改名**——`session/paths.rs` 本轮只多出这两个访问器（
`legacy_import_pending_file()` / `legacy_import_notice_file()`），旧名字全部原样保留，
所以升级不需要迁移步骤（改名 = 用户数据看起来「丢了」，见 `AGENTS.md` 第 3 节的持久化契约）。

### 账号原位重登（`relogin.rs`，R13 T1.4）

账号卡片上的「重新登录」走与「添加账号」**完全相同**的 OAuth 扫码 / 轮询（`oauth.rs`
的 `oauth_start_relogin` 与 `oauth_start` 共用 `begin_login`），差别只在写回目标：

- 发起时把目标账号 id 记进轮询上下文（`OAuthInfo.relogin`，只在进程内存里）；
- 轮询拿到 uid 后调 `relogin::apply_relogin`：**在 `credentials.lock` 内**重读
  `accounts.json` → 校验 → 原子写回同一条记录。锁只覆盖这几毫秒，**不覆盖扫码等待**
  （用户扫码可能几分钟，全程持锁会把切号与令牌刷新一起挡在门外）；
- 校验是拒写条件，不是提示：`uid` 必须逐字相等（任一侧缺失也拒写）、档位必须相等。
  不成立就返回可读错误、账号库一个字节都不写（`relogin/tests.rs` 用写入前后
  **逐字节比较**钉住这一点）；
- 写回成功后清 `needs_relogin*`、`refresh_failed_at` / `refresh_failed_reason`、
  `needs_relogin_checked_at`，并丢掉该账号的进程内待落盘凭据（`refresh::discard_pending_credentials`）；
  本地字段（`LOCAL_ACCOUNT_FIELDS`）与 `id` / `uid` / `createdAt` 一律不动；
- **不碰官方客户端**：不关进程、不重启、不写认证文件；用户下次切到该账号时由既有切号路径写认证文件。

`AccountMeta` 同时新增**可选**键 `refreshFailureReason`（取自账号库既有的
`refresh_failed_reason`）：**只在有值时出现**，缺省即「一切正常」，旧消费方忽略即可，
历史账号库零迁移。

### 诊断包（排障用的一次性导出）

`crates/wb-shift-core/src/modules/diagnostics/` 把「作者必问的那几项」装配成一段脱敏文本
（版本 / OS-arch / 宿主形态 / 语言 / `error.log` 最近 20 条 / 设置项**键名 + 值类型** /
账号数量区间 / 各客户端装没装 / 工具数据目录状态（只读判断，不写盘）/ 限额 hook 安装状态），**不落任何自有
文件**：桌面端写到用户选的 `.txt`（`export_diagnostics`，非 ROUTES 路由），网页版由前端
复制或浏览器下载（`GET /api/diagnostics` 只返回文本）。

「会话分歧摘要」沿用组详情的 `summaryStatus`。两个活跃副本之间的分歧也会逐组列出，能识别
共同旧版和独立更新时再附上条数。摘要只含脱敏组标识和计数。

两条结构性约束（不是注释，是编译期事实）：

1. 模块树里**没有** `account` / `auth_file` / `oauth` / `session` 的 `use`——账号条数由宿主层
   以 `usize` 传入（只做区间分桶），客户端探测结果同理；因此「不小心把 `accounts.json` 的
   字段带出来」在类型层面就做不到；
2. 脱敏在 `redact.rs` 里是一组**纯函数**（`<path>` / `<url>` / `<email>` / `<token>` /
   `<uuid>` / `<num>` / `<user>` 七种占位符，风格与既有的 `limits::vscode_ext::redact` 对齐；
   URL 保留 `scheme://host` 便于判断是哪家网关，路径与 query 抹成 `<url>`），单测直接喂含
   真实令牌与邮箱的日志样本，断言输出里一个原文片段都不出现；另有顺序断言守住
   「UUID / 令牌先于长数字」（否则 `550e8400-…-446655440000` 会被数字规则拆碎）。

脱敏的三条边界（**不是 bug，别反复改**）：

- **`Bearer` 之后的短令牌一定抹**：长度规则只认 ≥32 字符，`Authorization: Bearer
  sk-secret-123` 里 13 字符的令牌靠「前一个词是 `Bearer`」的上下文规则认出来，抹成
  `<token>`；刻意**不**扩展到 `token=` / `access_token=` / `password=` 这类键值形态——
  那会把正常文案（`password=见文档`）一起吃掉。
- **`KEY=长令牌` 会连键名一起吞**：`GH_TOKEN=ghp_…` 整词变 `<token>`（`=` 是词字符）。
  这是「宁可比必要的更狠」的有意取舍（少一个键名只让作者少一个线索，反向漏一个令牌是事故）。
  同理，**含空格的路径**只保证「不留路径残片」：`/Users/a/Library/Application Support/WB/`
  会变成 `<path> <path>`（前一个词判成路径后，后续仍含 `/` 且长度 > 3 的片段继续抹），
  但路径之后**不含 `/` 的普通词**不会被抹——那是正常英文，抹掉只会让报告读不懂。
- **「工具数据目录可写」是疑似不是事实**：探针改成纯只读判断（`metadata` + `read_dir`，
  任何情况下都不创建 / 不修改 / 不删除文件，避免进程中途被杀留下垃圾文件）。POSIX 的
  mode 位判不了 root 与 ACL，Windows 上目录的 readonly 属性基本无意义，所以报告文案保留
  「可能」，不要改成断言句。

### 各客户端数据

| 客户端 | 读写的本机数据 |
| --- | --- |
| WorkBuddy 国内版 / 国际版 | 登录态：国内版优先 `~/.workbuddy/auth/workbuddy-desktop.info`（客户端 5.13.0 起迁移到此，迁移标记 `<name>.migrated`；新位置不存在时回落旧位置 `…/CodeBuddyExtension/Data/Public/auth/workbuddy-desktop.info`），国际版**未适配**、恒用旧位置 `…/workbuddy-desktop-ai.info`；数据根 `~/.workbuddy` / `~/.workbuddy-ai`（会话正文 `projects/**/*.jsonl`、`workbuddy.db`、云端映射 `edge-sync-mapping*.db`、`logs/`） |
| CodeBuddy CLI | `~/.codebuddy/settings.json`、会话与日志目录；轮换状态 `~/.codebuddy-rotate/state.json` |
| CodeBuddy IDE（国内 / 国际） | 用户数据目录 `.../CodeBuddy CN` 或 `.../CodeBuddy` 下的 `User/globalStorage/state.vscdb`（Safe Storage secret），只读写登录态行 |
| VS Code（官方版） | `User/globalStorage/state.vscdb` 中 CodeBuddy 扩展的 secret；写入前要求 VS Code 退出 |
| JetBrains（16 个产品：IDEA / PyCharm / WebStorm / GoLand / CLion / PhpStorm / Rider / RustRover / RubyMine / DataSpell / DataGrip / Aqua / MPS / Writerside / Android Studio / AppCode（已停更）） | 双配置根：`.../JetBrains/<产品><版本>/` 与 `.../Google/<产品><版本>/`（Android Studio 落在后者）下的 `options/secret-storage.xml` 与已安装的 `plugins/coding-copilot*`；产品清单由 `jetbrains/products.rs` 单一来源派生 |

WorkBuddy 的会话复制需要「正文 + `workbuddy.db` sessions 表」同时可用；数据根不具备该
结构时按不支持处理（`session::session_copy_supported_at`），不硬编码按档位放行。

### WorkBuddy 原生项目

- WorkBuddy 项目服务分配原生项目 ID。Shift 使用指定账号的凭据访问相应档位服务，并通过 `sessions.project_id` 识别绑定的本机会话。项目工作目录随本机会话保留。
- 项目列表按调用方传入的账号凭据读取：切号弹窗传当前登录账号（源），独立「项目同步」对话框传用户选中的来源/目标账号；不按「当前登录」兜底，否则目标账号的下拉会列成源账号的项目。
- 资源同步顺序是「先更新公共资源、上传新增自建包，最后删除目标多余自建资源」；上传/导入失败时目标已有专家/技能不会被提前删除。自建资源以 WorkBuddy 定义包导入，导入结果以目标项目回读为准。
- 绑定项目会话时同时清空 `space_id`：项目归属由 `project_id` 表示，普通分组由 `space_id` 表示，两者不能同时存在（复用旧副本时尤其重要）。
- 关联会话主列表的 `projectLabel` 优先用原生项目名：`session_groups` 按账号读 `storage/user-<uid>[-personal]/scoped/*/conversation-list.json` 的 `projectlist:v1`（30s TTL），再用 `workbuddy-projects/state.json` 的配对基线补缺；项目 id 缺失或无映射时回退 `spaces.name` / `cwd`。组级标签优先取原生项目成员，避免同组旧普通副本的 space 名挤掉项目名。
- `workbuddy-projects/state.json` 保存关联、双向比较所用的配置基线，以及尚未核验完成的操作。未能确认创建结果时，用户可选定 WorkBuddy 中已存在的目标项目继续。普通关联仍使用 `session_links.json`。旧版会话列表按需增加 `projectId` 和 `projectTransport`。
- 项目操作锁跨宿主互斥。网络操作发生在会话锁之外，SQLite 归属写入使用现有档位锁和一致性快照。确认前备份目标配置和要解除绑定的自建定义。部分写入后项目 ID 保留供下一次预览复用。
- 每次执行的配置与自建资源备份在 `workbuddy-projects/operations/<operationId>/`；不自动清理（Windows 删除必须走系统回收站），需要时由用户手动清理。

### 备份与恢复

- **登录态**：切换前把客户端登录态文件复制到
  `backups/workbuddy-desktop[-ai].<时间>-<纳秒>-<序号>.info`。
  时间戳的秒级前缀仍是 `YYYY-MM-DDTHH-MM-SSZ`（旧备份逐字同前缀，**旧文件仍可读**），
  后缀用来保证同一秒内连做两次切换不会互相覆盖；`backups/` 下按文件名排序即写入顺序。
- **会话复制**：在操作专属目录 `backups/session-transactions/<variant>/<operationId>/`
  逐文件复制 `workbuddy.db`（含 `-wal` / `-shm`）并校验大小；备份不可信就不写业务数据。
- **会话同步**：同一目录布局下用 rusqlite 在线备份 API 生成数据库一致性快照，逐文件备份
  目标正文并记录摘要，写 `manifest.json` 记录覆盖前正文 / 目标行 / 恢复方法；备份不可信时零写入。
- **生命周期**：维护记录 `session-links/backup-lifecycle/` 标记 `allocating → protected →
  cleanupPending`；备份不完整时零写入，中断的操作由 `session/recovery.rs` 按同一份清单
  补完或回滚，可靠完成后再清理临时目录（`session_backup.rs`）。
- **手动结束**：自动恢复拒绝的现场（目标被其它程序改写、备份清单损坏、目标行归属异常）
  会一直挡住同一条会话之后的同步。`session/discard.rs` 提供唯一的出口，语义只有一条：
  **把记录置为放弃**，不碰正文、不碰会话行。是否保留备份由现场决定——正文仍是写入前的
  样子（`PreSync`，或状态同步在 `prepared` 阶段的 `Ours`）时备份没有保留价值，交回维护
  入口回收；正文已不存在或已被改写时保留备份并明说「可能不是同步后的状态」。正文正好是
  本次写入的完整内容（`Ours` 且已推进到写正文）时不提供放弃：那一步自动恢复能补完。
  不提供「复制」的中断记录——复制牵涉新建的会话行与映射，结束会留下孤儿行。
- **写入范围**：复制 / 同步只写目标正文与 `workbuddy.db` 的 sessions 行；
  `edge-sync-mapping-*.db` 的云端映射行由客户端 edge-sync 扩展在下次启动时自行写入，
  本工具不预写（预写会让客户端判定「已迁移」从而跳过上传）。
- **主动迁移（issue #59，默认关闭）**：`copy_sessions*` 的 `migrateSessionIds` 只装**用户逐条
  勾选**的会话；不传时请求体里没有这个字段，行为与改造前逐字一致（全部按复制处理）。
  - **语义**：迁移改的是**同一条会话行的归属**（`sessions.user_id` 源 → 目标），会话 id、
    正文文件、消息数与附件（`blobs/<2hex>/<sha256>` 按内容寻址）、`session_usage` /
    `session_turn_interruptions`（以 `session_id` 为键）全部原地不动，因此源账号的列表里
    不再出现它、目标账号里以**原 id** 出现。这也是它与复制的唯一差别（复制写新 id 的副本，
    源那份留着）。
  - **范围**：只有**同档**（源与目标同一数据根）才允许。跨档两侧数据根不同，正文与附件
    无法「原地保留」，逐条禁用并给原因码 `cross_variant_unsupported`。
  - **资格（逐条证明，缺一即禁用并给原因码，不静默跳过）**：行仍归源账号且未删除；
    `sessions.transport` **列存在且值为 `local`**（缺列的老库 = 无法证明本地属性，禁用）；
    正文严格可读；空间不被其它账号共享；没有未完成的同源操作；目标账号没有以同一 id 挂在
    别的组里。
  - **原子性**：唯一业务写入是**一个** SQLite 事务（`IMMEDIATE`，写连接上确认
    `synchronous ≥ FULL`）：`UPDATE sessions SET user_id/space_id/updated_at ... WHERE id AND
    user_id = 源`，受影响行数必须恰好 1，否则整体回滚。事务提交前后各有一份可识别阶段
    （`Prepared` / `DbWritten`），备份与维护记录沿用复制/同步同一套 `session_backup` 约定。
  - **恢复**：`session/recovery.rs` 按 `kind = migrate` 分派，只看**实际归属**不重放——
    仍归源账号 ⇒ 事务没提交，标 `Abandoned`（回到迁移前）；已归目标账号 ⇒ 只补关联组改写
    与收尾（幂等）；归第三个账号或行消失 ⇒ 上报 `needsRecovery`，不猜。
  - **预览**：`preview_session_copy`（`POST /api/sessions/copy-preview`，只读）逐条给出
    `reuse` / `expected_new` / `needs_review` 与迁移资格（`migration.allowed` + 原因码）。
    `reuse` 的两个来源（组内有效成员、同内容未关联副本）与执行路径是**同一个函数**，因此
    「预览说复用 ⇒ 执行新增 0 份」；证据不足一律进 `needs_review`，不为了好看猜成复用。
- **正文 id 改写**（`modules/rewrite.rs` 是唯一实现，两条通道五条写入路径共用：IDE 的真复制 /
  覆盖 / 快进，WorkBuddy 会话的复制 / 同步）：
  只重写「字符串值**恰好等于**来源会话 id」的 JSON 字段；未命中的行**不重新序列化**
  （键序、空格、转义、数字写法保持原字节），解析不出来的行原样保留。**禁止**改回整串文本
  替换：用户消息里贴过的会话 id 字面量（「见会话 `<id>`-backup」这类包含但不等于的串）
  会被静默改写，而 `session_link` 的摘要把 id 归一成占位符，写后自检抓不到这类破坏。
  `codebuddy_ide_session` 与 `session` 都只是调用方，不得各自留一份实现。
  组内比较对本副本和同组其他副本的 UUID 使用相同边界。正文里原样保留的 `<id>-backup`
  参与比较，`_meta` 字符串里的嵌入 ID 则与写入规则对齐。该规则只作用于比较摘要，老配对
  基线和写后校验继续使用原有摘要。列表磁盘缓存随比较规则更新失效（issue #75）。
  - **例外：`_meta` 子树内的子串改写**（issue #46 / R10-01a，按 `AGENTS.md` 第 9 节登记）。
    1. **理由**：客户端每条记录都带 `$._meta.baggage`（W3C 遥测串），里面以**子串**形式写着
       `codebuddy.session_id=<本会话 id>`（41.2 MB / 17,393 行真实样本里占 97.4% 的行）。只做
       精确等值改写时它被漏掉，副本残留来源 id；而读侧 `session_link` 只遮蔽**本副本自己**的
       id 的所有子串，于是副本与来源的逐行摘要永久不同——所有关联会话都被判「双方都有更新」，
       覆盖同步也不收敛。`_meta` 装的是 traceparent / baggage / incompleteNormalized 这类工具
       与客户端元数据，样本已核实不含用户内容，改写它不动用户可见的正文。实测把「复制后与
       来源同摘要的行占比」从 **2.52%** 提到 **99.17%**（残留 0.83% 全是用户正文里提到了该
       id，归比较口径处理，见 R10-01b）。
    2. **影响**：仅 `_meta` 子树（任意层级，含其中的数组与嵌套对象）；`$.content[].text`、
       `$.providerData.*` 等正文与工具输出仍走精确等值判据。两条规则在**同一趟递归**里判定，
       不叠加两次（先整值再拿结果跑子串，会把新 id 里含旧 id 的情况改第二次）。定点替换只改
       「作为 JSON 值」出现的字面量（紧跟 `:` 的键名不动），长字面量优先；替换后重新解析核对，
       结果必须恰好等于「`_meta` 路径 = 原值.replace、非 `_meta` 路径逐字不变」，核对不过
       **整行不改**且**不**退回整行重排。最坏情况：`_meta` 里出现用户内容会被一并改写；或某行
       因为同一字面量也出现在用户正文里而放弃改写（残留会在同步预览里显示出来）。
    3. **后续计划**：若客户端开始把用户内容塞进 `_meta`，收窄到具体键名（`baggage` 里
       `codebuddy.session_id=` 的值）。**存量老副本**（0.7.1 / 0.7.2 复制、`_meta` 仍带源 id）
       不由本规则自愈——写侧只影响新副本，存量靠 R10-01b 的比较口径（同级 id 全遮蔽）收敛。
    4. **登记位置**：`crates/wb-shift-core/src/modules/rewrite.rs` 的文件头 +
       `rewrite_ids_in_line` / `plan_line_rewrite` / `remap_strings` / `replace_value_literal`
       的注释 + 本节。
- **VS Code / CodeBuddy IDE 会话**：复制 / 同步前把索引与正文备份到
  `backups/{vscode-sessions,jetbrains-sessions,codebuddy-ide-sessions,codebuddy-ide-db,codebuddy-ide-body}/<YYYY-MM-DDTHH-MM-SSZ>-<纳秒>-<序号>/`。
  末级目录**每次操作唯一**（`modules/backup.rs` 的 `new_backup_dir`）：秒级时间戳只做
  人眼可读的排序前缀，唯一性靠纳秒 + 进程内序号，撞名换名重试、绝不删除已有备份。
  **旧目录（形如 `<kind>/<YYYY-MM-DDTHH-MM-SSZ>/`）仍然可读**，只是新操作不再写进这种名字；
  同一工作区 / 会话的备份在各自目录下互不覆盖，回滚时按时间挑最近的正确那一份。
- **hook 配置**：安装限额 hook 前把三处客户端 `settings.json` 备份到 `hook-backups/`，
  卸载时在「除本工具条目外没有其它改动」的前提下逐字节还原。
- **hook 脚本归属**：安装 / 卸载只动「本工具生成的正文」——`Current`（当前模板）与
  `Outdated`（`$HOME` 形态的最早一版，以及**骨架一致、只有事件文件路径不同**的同代模板，
  例如上一代数据目录留下的那一份）；骨架认不出的一律按「用户改过」保留。历史注册条目
  （旧 `hook.cmd`、上一代数据目录里的同名脚本）在安装 / 卸载时按**具体绝对路径**认领并替换，
  不用宽泛片段认领第三方命令（旧名称例外登记见 `AGENTS.md` 第 7 节）。

### 加密（只描述现状）

- 工具**不加密**自己的 `accounts.json`；凭据字段来自客户端，WorkBuddy 5.6 的
  `$wbEncrypted` 加密信封原样保存、由客户端自行解密，本工具不降级成空串。
- 切到 CodeBuddy 系客户端时，按 Chromium / Electron Safe Storage 的既有模型写入目标
  自己的加密存储：macOS Keychain → PBKDF2-SHA1 → AES-128-CBC `v10`；Windows Local State
  + DPAPI → AES-256-GCM `v10`；Linux Secret Service → AES-128-CBC `v11`（无密钥环时退回
  peanuts 固定密钥）。实现集中在 `vscode_cn_inject.rs`，Linux 密钥环读取见
  `linux_keyring.rs`；工具不落盘明文主密码。
- 只读写目标客户端自己的数据库 / XML 字段，不做全库解密，也不导出解密后的凭据。

### 沙箱

`WB_SHIFT_HOME` 覆盖「家目录」，账号库、客户端数据、备份、hook 事件全部随之重定向。
开发构建（`tauri dev`）在未显式设置时默认指向 `~/.wb-shift-dev`，位置可用
`WB_DEV_SANDBOX` 指定；`WB_DEV_REAL_HOME=1` 才回到真实数据。实现见
`src-tauri/src/lib.rs` 的 `sandbox_dev_home()` 与 `config/paths.rs` 的 `dev_home_dir()`，使用说明见
[`scripts/README.md`](../scripts/README.md)。

## Tauri 2 权限与安全边界

权限按**实际窗口**最小化，capability 文件在 `src-tauri/capabilities/`：

| 窗口 | capability | 权限（最小集） | 依据 |
| --- | --- | --- | --- |
| `main` | `default.json` | `core:event:default`；`core:window:allow-is-visible`；`core:window:allow-start-dragging`；`core:window:allow-internal-toggle-maximize`；`opener:default`；`dialog:allow-save`；`dialog:allow-open` | 前端只监听事件、调 `isVisible()`、用 `data-tauri-drag-region`、`plugin-opener`/`plugin-dialog`；`dialog:allow-open` 只服务加密备份的「选文件导入」（需要绝对路径，`allow-save` 只管保存），读文件在 Rust 侧、不涉及 fs/shell/process；更新/通知由 Rust 内部完成，不需要前端 capability |
| `companion-rail`、`companion-settings` | `companion.json` | `core:event:default`；`core:window:allow-start-dragging`；`notification:allow-is-permission-granted`；`notification:allow-request-permission`；`companion:default` | companion-ui 只 listen 事件、调 `plugin:companion|` 命令、请求通知权限、拖动悬浮栏 |

- 不新增 fs / shell / process 等宽泛 capability；Rust 需要的能力（opener、autostart、单实例、更新）
  由 Rust API 直接调用，不暴露给前端。
- `app.security.csp` 是生产 CSP：`default-src 'self'`、`script-src 'self'`、允许内联样式、
  只放行 `ipc:` / `http://ipc.localhost` 连接、禁止 object/base/form 外发。
  `app.security.devCsp` 仅供 `tauri dev`（Vite HMR/React preamble），生产 CSP 不放宽。
  `dangerousDisableAssetCspModification: ["style-src"]` 只关闭 style-src 的 nonce/hash 注入
  （React 运行时设置 style 属性需要），其余指令仍由 Tauri 注入。
- companion 的窗口 label、capability identifier、插件名、invoke 前缀、事件名必须成组修改，
  见 [companion.md](companion.md) 的「运行时标识」表。
- WebUI（本地 HTTP）安全边界：只绑定 127.0.0.1；Host 校验防 DNS rebinding；Origin 校验防
  跨站 simple request（CSRF）；请求体上限 2 MiB；静态资源来自 `rust-embed` 编译期表
  （无磁盘路径、带 `X-Content-Type-Options: nosniff`）；未知 `/api/*` 返回 404 而不是
  SPA 回退。上述行为都有 `crates/wb-shift-server/src/api/tests.rs` 覆盖。

## 长文件与拆分计划

阈值（[AGENTS.md](../AGENTS.md)）：手写源码以 ~300 行为目标，超过 500 行必须拆分，或在本文登记理由与后续计划。

本轮（Round 3）已完成的拆分：

- `wb-shift-core` 的生产模块全部目录化：`session/`、`session_link/`（含 `tests/`）、`process/{windows/}`、`config/{paths,store,http,configs/}`、`limits/{scan,parse/,ledger/,payload}`、`rate_limit_events/`、`rate_limit_hook/`、`credits/`、`token_stats/`、`checkin/`、`session_groups/`、`session_backup/`、`travel/`、`account/`、`official_usage/`、`credit_usage/`、`rotate/`、`export_import/`、`auth_file/`、`switch/`、`codebuddy_cli/`、`codebuddy_ide/`、`codebuddy_cn_ide/`、`codebuddy_ide_session{,_sync}/`、`vscode_session{,_sync,_link}/`、`vscode_ext/`、`vscode_cn_inject/`、`jetbrains/`、`storage/`、`at_rest/`、`diagnostics/`、`credential_events/`、`credit_ledger/`、`usage_origin/`、`daily_activity/`、`settings_sync/`、`launcher/`；仅 `variant.rs`、`oauth.rs`、`refresh.rs`、`relogin.rs`、`notifications.rs`、`error_log.rs`、`update.rs`、`backup.rs`（备份目录唯一命名的唯一实现，三套通道共用）、`automation_sync.rs`、`export_file.rs`、`locks.rs`、`rewrite.rs`、`linux_keyring.rs`、`session/link` 的少量入口文件保持单文件。
- 宿主：`src-tauri/src/commands/`、`src-tauri/src/tray/`、`src-tauri/src/update_service/`、`crates/wb-shift-server/src/api/{handlers/,router,host_guard,response,state,static_assets}`。
- Companion：`companion-desktop/src/{plugin/,rail_settings/autostart/,rail_position/,session/}`、`companion-core/src/adapters/{workbuddy/,codeg/{events,child}}/`、`companion-core/src/custom/engine/`、`companion-runtime/src/serve.rs`、`companion-core/tests/lifecycle/`。
- 前端：`pages/sessions`、`pages/accounts`、`settings/auto-*`、`screenshot-demo/`、`App.tsx`、`switch-account-dialog/`、`client-switch-account-*`、`app-shell/`、`persisted-preference` 等；主界面 `src/` 已无 >500 行手写文件，`companion-ui/` 只剩 `desktop/rail-controller.ts`（见表）。
- 去重：`is_unauthorized`/`parse_number`（`config/http.rs`）、`count_items`（`config/store.rs`）、`auth_file_path` 转发 shim 删除（统一 `WbVariant::auth_file_path()`）；`preview helper` 共享因触及同步凭据路径、风险大而暂缓（见下）。

### 仍未拆分的 >500 行文件（逐项登记）

行数口径：`wc -l` 的**总行数**（含空行与注释）。核对时请用同一口径；只看非空行会得到更小的
数字（例如 `rail-controller.ts` 非空 671 行 / 总 734 行），容易误判为「文档过时」。

| 文件 | 行数 | 类别 | 理由 | 后续计划 |
| --- | ---: | --- | --- | --- |
| `crates/wb-shift-core/src/modules/codebuddy_ide/switch.rs` | 520 | 国际版 IDE 切换 + owner 前置闸 | 与国内版同构：关闭前 `precheck_ide_switch`（revoked / 无快照 official_client / handoff_pending 中止）；关闭后按 `ide_switch_gate` 分流（快照恢复 / 明文重建 + 锁内重读校验 / 当前 live 空操作）；写回前 `note_switch_outcome(target, previous_live, captured)` 与 `note_handoff_snapshot(previous)`。闸门、写回、owner 迁移必须同序，拆开会让「拦截后仍写回」或「写回成功但 owner 未落」回来。 | 下一轮与国内版共用 `credential_owner/ide_gate.rs`（gate/precheck/outgoing 解析），本文件只留国际版进程编排。 |
| `crates/wb-shift-core/src/modules/codebuddy_cn_ide/tests/switch.rs` | 691 | 测试 | 切换决策与安全边界用例（`session_json` 真实时效、`ide_switch_gate` 判定表、`precheck` revoked 拦截、`outgoing_account_from_secret`、`verify_plaintext_snapshot_current`）共用一套账号夹具与沙箱 owner 状态，属同一组安全用例，拆开会丢对「拦截 → 不写回」顺序的覆盖。 | 用例超过 ~600 行时按「gate 判定」「写回保护」「切号编排」三组拆文件。 |
| `crates/wb-shift-core/src/modules/vscode_cn_inject/handoff.rs` | 1014 | CodeBuddy IDE 登录态快照 + live 对账判定 | CodeBuddy CN / 国际版 IDE 的登录态在 `state.vscdb` secret 行（Electron `v10|` 密文），与 WorkBuddy 桌面端 `auth_file` 是两套存储。切走前采集当前 secret 明文快照、切回时四道校验后原样写回（免 OAuth）、恢复成功即消费删除；同时提供 `is_available`（切换前置闸）与 `ide_adopt_decision`（保活期零请求 live 轮换对账的纯判定）。采集 / 校验 / 写回 / 判定四件事共享同一份快照 schema 与 uid / flavor / 有效期口径，拆开会让「校验通过却写回另一代」或「快照残留被重复恢复」重新把 12153 带回来。 | 快照目录 `credential-owner-handoffs/` 与 `cnide-` 前缀，本机私有、不进导出；测试在本文件 `#[cfg(test)]`，用显式 `store_root` / `now` 不碰真实 store。进一步膨胀时按「快照存储与校验」和「live 对账判定」拆成 `handoff/{snapshot,adopt}.rs`。 |
| `crates/wb-shift-core/src/modules/codebuddy_cn_ide/switch_watch.rs` | 514 | 切号后 180s 观测 + 自愈（含自愈守卫） | 切号成功后起后台线程扫描 IDE 新日志里的登出标记（`401 code logout` / `session expired logout triggered` / `Logout started`），命中后按账号 RT 走唯一刷新闸门并持锁重注 secret；自愈守卫（`heal_guard`：必须仍是当前激活账号、IDE secret 未被别的 uid 接手）与观测偏移读取、窗口判定、吊销标记共用同一份「只救自己目标账号」的约束：拆开会让「旧观测线程回头覆盖新账号 secret」的判定与执行分处两文件。 | 超过 ~700 行时把日志增量扫描（`scan_new_logs_for_logout`/`read_new_log_text`）抽到 `switch_watch/logs.rs`，守卫与自愈编排留在本文件。 |
| `crates/wb-shift-core/src/modules/codebuddy_cn_ide/switch.rs` | 789 | CN IDE 切换 + owner 前置闸 | 关闭 / 启动 CodeBuddy CN、切换前置校验、注入 secret 是一条有序链；本轮把 IDE 当成「官方客户端」接进 `credential_owner` 体系：`ide_switch_gate`（纯函数，可单测）判定 revoked / official_client 无快照 / handoff_pending 无快照一律中止，有快照走快照原样恢复、shift 走明文注入、当前 live 空操作；国际版 `codebuddy_ide/switch.rs` 复用同一 gate。写回成功后 `note_switch_outcome` 落 owner。gate 决策与写回时序必须同文件，拆开会让「闸门放行却写回旧代」或「写回成功但 owner 未落」把 12153 带回来。切号前的令牌探活 / 过旧先刷新（`switch_probe`，仅 Plaintext 且 `restart=true`）与切号后 180 秒观测自愈（`switch_watch`）分别在关闭 IDE 前、启动 IDE 后各接一处，必须与本文件的关闭 / 启动顺序同文件可见，拆开会让「拦截必须在关 IDE 之前」「观测必须在启动之后」这两个顺序约束丢失。 | 下一轮把探活/刷新预处理抽到 `codebuddy_cn_ide/pre_switch.rs`，把 `ide_switch_gate` / `current_owner_state` 抽到 `credential_owner/ide_gate.rs`，两条 switch 路径共用；注入与进程编排留本文件。 |
| `crates/wb-shift-core/src/modules/process/windows/processes.rs` | 574 | 进程探测与关闭 | 运行判定（`running_process` 三级降级：Toolhelp 快照 → 完整路径校验 → 命令行兜底）、关进程的「等 PID 退出 → 可见窗口收尾」、按档位的映像名白名单三者共用同一份 `WindowsProcessRow` 与错误文案；T15 把快照枚举接进来后，判定与关闭仍要保证「看到的 PID 就是关掉的 PID」，拆开会让两处口径分叉。ISS-01 修正候选过滤（按映像名**主体**匹配，不再把扩展名当主体）并补两条真实 Win32 用例。 | 下一轮把「关进程 + 等待退出」抽到 `processes/close.rs`，枚举与判定留本文件。 |
| `crates/wb-shift-core/src/modules/process/windows/self_guard.rs` | 676 | 关进程前自检 | 「证明不了安全就拒绝」的全部判据在同一份契约里：祖先链推演（链尾/环/深度）、目标命中、宿主家族（WorkBuddy / CodeBuddy 系）命中、自身 Job 成员、fail-closed 的 `Unknown`，以及三种拒绝文案与日志字段。判定与文案必须同文件：拆开就会出现「判定说安全、文案说危险」这种自相矛盾的现场，而这正是 11-23 / 11-29 / 12-06 三次「两个应用一起消失」的复盘对象。 | 下一轮把「宿主家族 + Job 成员枚举」抽到 `self_guard/host.rs`，祖先链推演与文案留本文件。 |
| `crates/wb-shift-core/src/modules/process/windows/tests/self_guard.rs` | 603 | 测试 | 纯函数边界（链尾 / 自指环 / 双向环 / 深度上限）、`fail-closed` 矩阵、宿主家族正向与**负向**映像名（`workbuddy-shift*`、`companion-runtime` 必须不命中）、真实快照只读用例共用同一套夹具；负向白名单一旦复制到第二个文件，两边就会各自漂移，而它们守的正是「别把自己判成宿主，否则永远切不了号」。 | 测试继续膨胀时按「祖先链推演」「宿主/Job」「文案」三组拆。 |
| `crates/wb-shift-core/src/modules/config/configs/client_paths.rs` | 578 | 客户端路径配置 | 四类客户端手动路径的落盘、读取、纯函数校验与解析链回退状态（`manualState`）共用同一份 schema：校验口径、错误文案与「写入后镜像到 IDE 缓存」必须同文件才能保证保存即生效；拆开会让「校验说过、解析说不过」。 | 下一轮把校验纯函数（`classify_client_path` 及其输入归一）抽到 `configs/client_paths/validate.rs`，落盘与解析链留本文件。 |
| `crates/wb-shift-core/src/modules/process/windows/shortcuts.rs` | 537 | 进程探测（快捷方式） | MS-SHLLINK 解析要同时处理 LinkInfo 的 ANSI/Unicode 两形态、EnvironmentVariableDataBlock 展开、WORKING_DIR + RELATIVE_PATH 兜底与有界递归收集；任一支路偏移读错都会返回错误路径，而调用方只能看到「没找到」，必须把解析与收集放在一处逐段验。 | 下一轮把 `.lnk` 二进制解析抽到 `shortcuts/lnk.rs`，目录收集与去留判据留在本文件。 |
| `src/pages/overview/overview-model.test.ts` | 634 | 总览模型测试 | 30 种状态的逐条断言共用一套账号夹具与固定 `now`：夹具拆开就会让「同一状态两种构造」漂移，而本轮验收正是逐条对照规格表；测试集中在一处才能一眼看出覆盖缺口。 | 下一轮按 A–F 六组状态拆成 `overview-model/{a-renewal,b-credential,…}.test.ts`，共享夹具进 `fixtures.ts`。 |
| `crates/wb-shift-core/src/modules/notifications.rs` | 626 | 通知中心 | 托盘 / 系统通知的唯一写入口：分类、同账号去重窗口与容量裁剪共用同一份 notifications.json 读写与去重键。本轮新增「续期逾期」与「网关拒绝」两类通知，去重键与既有保活通知共用同一套 sha256 身份摘要（落盘不含账号 ID / 邮箱 / 令牌），实现与去重用例同文件才能对上键口径。 | 下一轮把去重键与容量裁剪抽到 notifications/dedupe.rs，写入与分类留本文件。 |
| `crates/wb-shift-core/src/modules/credential_owner/gate.rs` | 2068 | 刷新所有权闸门 + owner 迁移 | 唯一 RT 闸门（role/owner/指纹/inflight 对账）、owner 状态迁移（OAuth/切号/导入/吊销/结果未知）、安全交接与宿主读模型共用同一份 `credential-owner.json` 语义：判定与迁移拆开就会出现「闸门放行、状态没迁移」的现场，而这正是旧版把 RT 重放出去的路径。 | R13 续：`note_live_rotated`（信封 live 已轮换 → 改判 official_client，阻止拿死票去刷）与 `claim_back_ownership`（切号遗留的 handoff_pending 在客户端已换人后收回）也留本文件，因为它们与闸门判定共用同一份 owner 迁移语义。0.10.3 再补「切回交接时那一代」：`note_switch_outcome` 对已验证交接的 previous 登记 adopt 后的指纹，`claim_back_for_switch` 只在 `official_client` + 指纹一致时收回（`handoff_pending` 仍拒绝，避免把未验证的旧 RT 写回）。0.10.4 补「登录态快照」：`note_handoff_snapshot` 把已存快照的 `handoff_pending` 改判 `official_client`，`switch_precondition_with_handoff` 放行快照切回；`claim_back_ownership` 对有可用快照的账号一律拒绝收回（旧明文副本不能再被拿去刷新）。随后补「RT 指纹（`rt_jti_prefix`）随切号/交接快照更新」：`note_switch_outcome` 的 target/previous 与 `note_handoff_snapshot` 均取实际账号库的 jti 前缀落盘，不透明 RT 缺 jti 时不覆盖旧值，避免旧指纹让「切回交接」误判为可安全交接。重登后同步 IDE 写回成功用 `note_ide_relogin_synced` 迁 `official_client` + `holder=codebuddy_ide`（否则 Shift 与 IDE 同刷一个 family 互踢），快照条目带 `variant` 供前端顶部续期条按当前档位计数。下一轮把「宿主读模型（角色默认值 / ownership 快照 / 安全交接）」抽到 `credential_owner/view.rs`，判定与迁移留本文件。 |
| `crates/wb-shift-core/src/modules/credential_owner/handoff.rs` | 633 | 客户端登录态快照交接 | 切走时原样保存 live 的 `account` + `auth` 子树（信封不解密），切回时按 uid / refresh 到期 / 退出标记 / 信封 keyId 四道校验后原样写回：采集、校验、合并写盘、消费删除必须同一文件，任何一道拆开都会让「校验通过但写回另一代」或「快照残留被重复恢复」重新出现，而这两件事都会把 12153 带回来。 | 快照目录 `credential-owner-handoffs/` 与 `credential-owner.json` 同级、本机私有；测试在本文件 `#[cfg(test)]`，用显式 `store_root` / `targets` 不碰真实账号。进一步膨胀时按「存储与校验」「写回与合并」拆成目录模块。 |
| `crates/wb-shift-core/src/modules/switch/execute.rs` | 609 | 切号执行 | 关客户端、恢复会话写入、复制/同步/归档、写认证、拉起客户端是一条有序链：任一步的失败语义（阻断/回滚/继续）与「是否已改认证文件」必须同文件才能保证「报错说的话和盘上的状态一致」。0.10.4 在写回前插入「登录态快照采集」、写回时插入「快照恢复（失败必须中止，不得回退明文写回）」，顺序本身就是安全边界。 | 下一轮把「会话写入编排」与「凭据写回编排」拆成两个函数模块，`execute.rs` 只留状态机与错误文案。 |
| `crates/wb-shift-core/src/modules/credential_owner/store.rs` | 1180 | 四文件持久化 / 锁序 / 迁移 | `renewal-role.json`、`credential-owner.json`、per-account inflight marker、`refresh-gate-events.jsonl` 的原子写、跨进程锁、三态读取（缺失/损坏/已加载）与旧格式迁移必须共用同一套序列化与锁口径；拆开会让「读不懂的文件」在不同路径上被当成空表（丢证据）或被覆盖。 | 下一轮把角色与 owner 拆成 `store/{role,owner}.rs`，inflight marker 与事件环留在本文件/`events.rs`。 |
| `crates/wb-shift-core/src/modules/limits/scan.rs` | 655 | 来源枚举 | 六个来源的**候选文件收窗**共用同一套判据（按文件 mtime 而非目录名收窗、字节级 BMH 粗筛、`MERGE_WINDOW_MS` 去重），这四件事互为前提：改任一处口径都会让「同一次 429」在另一个来源里重复或消失。第六轮加入「插件宿主多日志根 union + 插件目录过滤」后越过阈值。 | 下一轮把「插件宿主 agent 日志」（`agent_log_roots` / `agent_log_files` / `is_codebuddy_extension_dir` / `walk_agent_logs`）整体抽到 `limits/scan/agent.rs`，公共收窗与去重留在本文件。 |
| `crates/wb-shift-core/src/modules/rate_limit_events/parse.rs` | 521 | hook 事件解析与归因 | hook payload → 限额事件的三条结构性判据（限额句子位置、消息长度、requestId 可解码）与「来源判定 / 账号归因」必须在一处：ISS-12 把 requestId 提成入账前置条件后，判据一旦分叉，「什么算真实 429」就会出现第二份定义（引用句被记成限流正是这么来的）；归因侧的 CLI 进程快照与 WorkBuddy 登录态兜底共用同一份 `QuotaEvent`。 | 下一轮把 CLI 归因（`attribute_cli`）抽到 `rate_limit_events/attribution/cli.rs`，本文件只留解析与 WorkBuddy 归因。 |
| `crates/wb-shift-core/src/modules/session/tests/copy.rs` | 4095 | 测试 | 本轮拆分后的测试分组（原 session/tests.rs 6696 行按主题拆分），不属于生产逻辑；再按行数机械切只增加跳转成本。R11 新增分组补全（主目录 / 排序 / 活跃时间 / 目录行 / 查重 / `-1` 哨兵）用例后越过阈值。R13 重构轮（p12）把 19 处 `insert_session_copy` 调用点从位置参数改成 `CopyRowInput` 字段字面量：字面量把「一个属性一行」的 10 行摊开，但不再需要 `insert_session_copy(` / `)` 两层包裹与 10 个尾部逗号，净行数不变（3887 → 3887），断言未动（逐行 grep 比对 `assert` 行完全一致）。 | 测试文件继续显著膨胀时，按用例主题再拆；当前保留。 |
| `crates/wb-shift-core/src/modules/limits/tests.rs` | 2642 | 测试 | 限额模块测试整体随模块搬迁，测试名与基线一致；第六轮加入「无模型条目按同账号同 resetAt 归并」「多日志根 union」「插件目录过滤」三组用例后超过原登记值。2329→2417 是「429 归因兜底收窄」补的两条：`state.json` 不存在时启用兜底（且三个未归因事件只发**一次**批量查询）、`state.json` 存在但没覆盖该事件时刻时丢弃且一次库都不开——它们必须直接调 `resolve_by_uid_with` 才能用计数桩断言「查了几次库」，与既有归因用例共用 `event_without_uid` / `temp_dir` 造数。 | 同上，保留；继续膨胀时按「时间戳/归因」「页载荷聚合」「来源枚举」三组拆文件。 |
| `crates/wb-shift-core/src/modules/session/tests/recovery.rs` | 1614 | 测试 | 会话恢复主题测试分组。 | 同上，保留。 |
| `crates/wb-shift-core/src/modules/vscode_cn_inject/tests/inject.rs` | 542 | 测试 | state.vscdb 锁冲突与重试用例（busy_timeout / 失败分类 / 重试循环）共用同一套 `hold_exclusive` + `insert_row` 夹具，拆开会让「同一把库、同一把锁、唯一变量是 attempts」的对照失效。 | 测试继续膨胀时把「锁冲突与重试」用例组拆到 `tests/inject_lock.rs`。 |
| `crates/wb-shift-core/src/modules/diagnostics/redact.rs` | 540 | 脱敏纯函数 + 逐规则单测 | 占位符规则与「看前一个词」的两条上下文规则（`Bearer` 短令牌、含空格路径的后续片段）互相抢匹配，顺序本身就是契约，单测必须与实现同文件才能一眼对上顺序；测试约占 40%。 | 规则集稳定后把测试移到 `diagnostics/redact/tests.rs`（需要把文件改成目录模块）。 |
| `crates/wb-shift-core/src/modules/diagnostics/facts.rs` | 1270 | 事实投影 | R6-03/09 新增：把宿主持有的原始数据（账号 JSON、设置包、认证文件、客户端探测、凭据事件、会话关联、统计）投影成枚举 / 布尔 / 数字 / 短文本，是所有「读账号 / 令牌」的唯一入口，装配层只消费投影产物。各类事实的投影规则（token 形态、到期状态、来源推断、设置跳过规则）必须与对应单测同文件才能一眼对上；测试约占 25%。R7 在凭据事件投影上新增可选 `count`（缺省 1、`outcome_counts` 求和），与 JSONL 契约同源。R13 把 `outcome_counts` 的计数名改成直接取 `credential_events::ACTION_*` 常量：旧实现手写的 `temporarily_failed` / `failed` 与事件里真正写入的 `refresh_failed` 对不上，这两项在报告里恒为 0（「吊销了 3 个账号」渲染成 `failed=0`）；同一处新增 `persist_failed` 一档（续期成功但没落盘，issue #202）。A16 新增客户端 `workbuddy.db-wal` 体积只读探测（阈值 512 MiB，超限提示重启客户端 checkpoint，不写客户端目录）。 | 下一轮把「账号事实」与「WorkBuddy / 关联 / 统计事实」拆成 `diagnostics/facts/` 目录模块（account.rs + workbuddy.rs + infra.rs）。 |
| `crates/wb-shift-core/src/modules/diagnostics/report.rs` | 1330 | 装配 + 并行探测 | R6-04/09/10：分段装配、本地时间格式化、日志按 `(kind,message)` 聚合、`probe_clients` 并行探测与超时、`.txt` 落盘校验集中一处；分段顺序本身是契约（便于 diff），单测需与装配同文件逐段断言。R7 把推断来源改成中文后缀（`来源=local（推断）`），事件行在 `count>=2` 时追加 `×N`。0.7.5 在 `[刷新与保活]` 段区分「后台保活已关闭」与「很久没跑」（`ReportFacts::keepalive_days`），只改那一行、不改其它字段。R13 在 `persist_failed > 0` 时多出一行「账号库写入失败: N 次（…已从成功计数中排除…）」——计数行只有数字，而磁盘/权限这类成因与下一步动作必须写清楚；零值时不加行，原报告逐行不变。A16 在 `ReportFacts` 并入 `wal_size_bytes`，仅超阈值时在 `[WorkBuddy]` 段补一行 WAL 提示。 | 下一轮把 `probe_clients` + `ProbeSpec` / `ProbeStatus` 抽到 `diagnostics/probe.rs`，格式化与装配留在本文件。 |
| `crates/wb-shift-core/src/modules/diagnostics/tests.rs` | 1029 | 测试 | R6-04/09/10 的报告级用例（分段顺序、快照不泄漏、日志聚合与窗口、4 MiB 截断、失败降级、`probe_clients` 快/慢/panic）共用同一套 `temp_log` + `base_sources` + `input()` 夹具；拆开要复制夹具，且「分段顺序」与「快照」必须一起读才看得出契约。R7 增加「显式 / 推断来源」与「事件计数 ×N / outcome 求和」用例；0.7.5 增加「关闭保活 vs 很久没跑」的渲染区分用例。R13 增加「`persist_failed` 单独计数且不计入 `refreshed`」「零值不加说明行」「outcome 计数名必须是真实 action」三条用例，与既有报告级用例共用同一套 `temp_log` + `base_sources` 夹具。 | 用例继续膨胀时按「分段装配」「日志段」「探测段」拆成 `diagnostics/tests/{report,log,probe}.rs`。 |
| `crates/wb-shift-core/src/modules/credential_events/mod.rs` | 711 | 事件日志契约 + 节流计数 | 凭据事件 JSONL 的唯一读写口：五固定字段 + 可选 `count`、同键 60s 节流内累加计数（`ts` 不动）、写锁内读改写 + 原子落盘、坏行原样保留、200 行上限。契约注释与实现/单测必须同文件，否则「节流但不丢次数」的窗口锚点容易被后续改动破坏；测试约占 40%；刷新链路用例同时校验 60 秒内凭据事件合并计数、refresh-audit 保留两条真实请求。R13 新增 action `persist_failed` 与 reason `account_write_failed`（续期成功但没落盘，issue #202）：白名单是写入的唯一闸门，新增取值必须同时改 `ACTIONS` / `REASONS` 与 `actions_cover_refresh_outcomes` 用例，否则 `record_at` 会静默丢弃。 | 下一轮把 `tests` 移到 `credential_events/tests.rs`（需改成目录模块），实现与契约注释留本文件。 |
| `crates/wb-shift-core/src/modules/config/tests.rs` | 1908 | 测试 | 配置模块测试整体随模块搬迁。0.7.5 补「保活政策迁移只改内存」「保存盖版本号」两组用例，以及 401 多段 `WWW-Authenticate` 与「空正文 + `Bearer invalid_token` → 登录失效」的边界用例；它们与既有 failure 用例共用 `APISIX_401_HTML` / `assert_no_markup` 等同一批断言口径。R13 补 issue #56 的「JSON 内嵌网页 + 401 Bearer」五个用例与 `norm_ts` 占位值口径，判据与 `failure_response_with_auth` 的既有用例是**同一套**（拆文件会把同一份判据的两种正文形态分到两个文件，正是本次缺陷的成因）。 | 同上，保留。 |
| `crates/wb-shift-core/src/modules/config/failure.rs` | 503 | 传输层失败分类器 | 四档判据（`classify_body` / `promote_login_expired` / `sanitize_error_payload` / `user_message_for_body`）与模块文档里的判据表必须同处一文件：issue #56 的缺陷正是「两种正文形态各走一份提升判据」——非 JSON 分支带了 `WWW-Authenticate`、JSON 内嵌网页分支漏了。把 `sanitize_*` 或 `promote_*` 拆出去，下一次改判据仍会只改一侧。**影响**：本文件不含测试（用例在 `config/tests.rs`），超出阈值 3 行；拆分只影响本模块内部可见性（`sanitize_error_payload` 是 `pub`，宿主可直接调用，拆文件要同步 re-export）。 | 下次改动本文件时把「模块文档表格 + `FailureKind` 枚举与其文案」抽到 `config/failure/kind.rs`（纯展示与机读取值，不含判据），判据留在 `mod.rs` 即可回落到 500 行内；判据本身不再拆。 |
| `crates/wb-shift-core/src/modules/session/tests/sync.rs` | 1839 | 测试 | 会话同步主题测试分组（含「末条 incomplete 归一后不得永久分歧」的四条收敛用例，以及走真实复制链路 + 组载荷装配（`detail_at`）断言 `summaryStatus` 的三成员组场景，见 issue #3 最后一条）。「三成员组不得被末条归一误判为分歧」这条另带反假绿锚点（成员正文必须真读到：三个成员 `contentState == "ready"` 且 `recordCount > 0`），避免断言在空载荷上假绿。R6-08 另加「同步前后两侧账本逐字段不变」的用例；R6-07 补「同步给目标写归属交接」的用例（先删掉复制阶段的索引，剩下的条目只可能来自同步路径）。 | 同上，保留。 |
| `crates/wb-shift-core/src/modules/session/tests/exec.rs` | 1417 | 测试 | 会话执行/恢复主题测试分组（本轮加入「同步侧把未来时间戳夹到本次写入时刻」的用例，以及「目标侧既有未来值不得被夹小」的对照用例；另把正文写入失败用例改为只读目标文件，覆盖 FastForward 直接 append 的路径）。 | 同上，保留。 |
| `crates/wb-shift-core/src/modules/session/tests/run.rs` | 1274 | 测试 | 会话编排主题测试分组。R13 先补 4 条恢复口径用例（可重试 vs 必须人工处理分离，1072），再补「同步报告 recoveryKind 分档」的 5 条用例（+103），两处都只能直接构造 `RecoveryReport` / 调用 `recovery_report_fields`，因为要造的现场（只有可重试项、只有本轮新产生的未完成记录）在真实链路里极难稳定复现。 | 同上，保留。 |
| `companion-ui/src/desktop/rail-controller.ts` | 734 | 单一状态所有者 | 悬浮栏的唯一状态所有者（文件头已声明设计意图），拆分会让同一份布局/动画状态跨文件。 | 保持单文件；如继续增长，先抽纯函数（布局计算），状态仍留在 controller。 |
| `crates/companion-core/tests/lifecycle/codex.rs` | 726 | 测试 | Codex 生命周期集成测试分组（原 lifecycle.rs 拆出）。 | 保留；测试文件继续膨胀时按场景再拆。 |
| `crates/wb-shift-core/src/modules/process/windows/toolhelp.rs` | 556 | 进程身份探测原语 | ISS-09 把「进程身份」的四个原语收进同一文件：Toolhelp 快照枚举、`process_creation_time`（`OpenProcess` + `GetProcessTimes`，供 PID 复用过滤）、`process_command_line`（`NtQueryInformationProcess` → PEB → `ProcessParameters` 偏移 → `ReadProcessMemory` 读 UTF-16）与映像名匹配表。四者共享同一套「读不到就返回 `None`、由调用方 fail-closed」的契约：拆开会让「快照说存在、命令行读不到」落到不同的降级分支，而 CLI 关闭路径正是据此拒绝而不是按映像名硬关。ISS-01 把 x64 参数块里的 `CommandLine` 偏移从 `0x58` 修正为 `0x70`（`buffer` 用 `offset_of!`），并补一条真实进程的命令行回归用例。 | 下一轮把 PEB/命令行读取抽到 `toolhelp/peb.rs`，快照枚举与创建时间留在本文件。 |
| `src-tauri/src/lib.rs` | 559 | 桌面宿主装配 | 启动顺序本身就是契约：单实例锁 → 托盘/窗口 → `pending_switch::resume_if_pending`（ISS-03 自动脱离的续跑，<2 分钟窗口 + requestId 幂等）→ 运行标记 `take_unclean`（ISS-06 启动横幅）→ 环境自检与后台循环。任何一步提前/推后都会让「上次自动重启的切号」或「上次异常退出的横幅」错过窗口；装配层只做编排、不含业务判定，所以必须保持一处可读。 | 下一轮把启动期任务（pending-switch 续跑、运行标记、环境自检）抽到 `lib/startup.rs`，`lib.rs` 只留 builder 与插件注册。 |
| `src/components/switch-account-dialog.tsx` | 651 | 切号弹窗状态所有者 | 目标账号、关联会话三档（可同步 / 分歧 / 无来源）、ISS-11 的「只拦一次」确认拦截、按目标账号记忆的勾选恢复、ISS-04 的大文件确认，全部围绕同一份「本次切号请求」状态机；拆开会让「拦截判定」与「实际提交的勾选」看到两份不同的状态，正是「忘了同步会话」与「重复弹窗」两类缺陷的入口。 | 下一轮把「同步区状态 + 拦截判定」抽到 `switch-account-dialog/use-sync-selection.ts`，外壳与提交路径留本组件。 |
| `crates/wb-shift-core/src/modules/process/macos.rs` | 714 | 平台代码 | macOS 进程枚举/关闭/启动与 app 路径探测集中在单文件，整模块 cfg(macos) 门控；本机 Windows 无法编译验证，先不二次拆。 | macOS CI 覆盖后按「进程控制」「app 路径解析」再拆。 |
| `crates/wb-shift-core/src/modules/session/copy/db_spaces.rs` | 651 | 会话复制 | 目标账号空间匹配、新建与回滚共用同一份路径归一（`space_path_key`）与列探测结果：拆开会让「匹配口径」与「建行口径」分叉，而两者必须对同一目录给出同一结论。R11 补全分组列（主目录 / 排序 / 活跃时间 / 目录行）后越过阈值，且「一份 `SpaceFolderRow` 同时供匹配与绑定」正是这条不变量。 | 下一轮按「查找（`find_target_space_id`/`SpaceLookup`）」与「新建/回滚（`insert_target_space`）」拆成 `copy/space_lookup.rs` 与 `copy/space_create.rs`；拆分前先补两者共用的路径键单测。 |
| `crates/wb-shift-core/src/modules/session/copy/db.rs` | 679 | 会话复制 | 复制写库是**一次事务**：读源行、按目标表列取交集、映射项目归属（`space_id`）、搬账本、写后校验都在同一个事务与同一次列交集结果上完成，拆开就得把这些上下文跨文件传递。R13 两笔改动叠在同一文件：① `insert_session_copy` 上方补写第 9 节四项登记注释（`too_many_arguments` 的理由/影响/后续计划/登记位置）；② 状态归一判定改走 `session::status_matches`（大小写与前后空格不敏感，真实库列默认值是大写 `Completed` 而实测数据是小写），净减 3 行。R13 重构轮（p12）③ 又按第 ① 条写下的「后续计划」把 10 个平铺参数收成 `CopyRowInput<'a>`（`source_*` 只读 / `target_*` 只写，方向由字段名承载），`too_many_arguments` 豁免删除；21 处调用点（生产 2 + 用例 19）全部改为按字段名构造，总数不变。| 下一轮把账本搬运（`SessionAux` / `read_session_aux` / `write_session_aux` / `AUX_WRITE_FAILED_PREFIX`）整体抽到 `copy/db_aux.rs`，sessions 行写入、列交集与时间列归一留在本文件。 |
| `crates/wb-shift-core/src/modules/session/copy/plan_execute.rs` | 646 | 复制执行 | 「源快照已确认 → 写正文 → 写库 → 登记映射 → 提交关联与基线」是同一条不可分割的执行序列，`advance_operation` 的阶段推进必须与写入点严格同序（阶段只前进不回退，恢复重放据此判定从哪继续）。R13 在 `finish_copy_from_body` 上方补写第 9 节四项登记注释后 497→518：新增的 21 行全是注释，无逻辑改动，其中 18 行是四项登记（理由/影响/后续计划/登记位置）。ISS-01 大文件流式两遍：大文件分流到临时文件两遍写入（写 tmp → 摘要落盘 → rename），阶段推进序列保持同序，净增至 548。ISS-04 第二步：复制预检在正文读取/分配缓冲前调用（内存/磁盘差额拒绝、≥1GB 未确认回传五要素），`confirm_large_sessions` 沿请求参数贯通到本入口，净增至 570。 本轮复核修复：save_operation / 改名失败时当场删除流式临时文件，净增至 646。 | 下一轮把「正文写入 + 活跃时间归一」（`copy_body` / `write_copy_body` / `body_latest_at` 那段）抽到 `copy/body_write.rs`，阶段推进与关联提交留在本文件，届时可整体回落到 500 行内。 |
| `crates/wb-shift-core/src/modules/session/recovery.rs` | 534 | 恢复编排 | 复制与同步的中断恢复共用同一套「阶段只前进、已越过只核验不重放」的框架与 `RecoverOutcome` 汇报口径；拆开会让「阶段判定」与「是否需要人工处理」的结论在两份实现里分叉。本轮为复制补写活跃时间多带了一个正文时间戳分支后越过阈值；issue #59 又加了两行「按 kind 分派到迁移恢复」的分支（迁移的现场判定只看会话行归属，不能套用复制的正文阶段检查）。ISS-01 复制零副作用兜底：`copy_body` 失败时按「阶段 < BodyWritten + 目标正文缺失 + 行未创建」判定放弃，不返回 needs，判据不依赖错误串，净增至 534。 | 下一轮按操作类型把 `recover_copy_operation` 与同步恢复拆成 `recovery/copy.rs` + `recovery/sync.rs`，共享的阶段枚举与汇报结构留在本文件。 |
| `crates/wb-shift-core/src/modules/session/exec/backup.rs` | 744 | 同步备份 | Q1 的备份清单（`original_len` / `original_raw_digest` / `expected_len` / `pre_sync_len`）与流式备份、`expected-normalized.json`、append 尾段备份必须在同一文件：恢复侧要靠同一组字段判断「完整旧版 / 完整新版 / 半截尾段」，拆开会让清单字段与恢复判据各写一份。影响是旧清单（缺字段）仍须走整写恢复，不能因拆文件漏掉 `serde(default)` 的兼容分支。 | 下一轮把流式复制与哈希 helper 抽到 `session/exec/backup/stream.rs`，`SyncBackupManifest` 与恢复入口留在本文件。 |
| `crates/wb-shift-core/src/modules/session/exec/write.rs` | 729 | 同步写入 | `classify_sync_body` 的三态（Ours / PreSync / PartialAppend）与 `apply_sync_body` 的 append/整写分支、`restore_sync_backup_body` 的截断恢复必须共用同一组长度与摘要判据：判成 PartialAppend 后写错位置就是半截正文，拆开会让「分类」与「写入」对同一现场给出不同答案。Q1 还在本文件挂了 `#[cfg(test)] q1_crash_pause` 三个注入点，测试与生产判据必须同文件才能证明注入点就在真实写入序列上。 | 下一轮把 `append_sync_tail` / `durable_copy_from_backup` 抽到 `session/exec/write/apply.rs`，`classify_sync_body` 与恢复入口留在本文件。 |
| `crates/wb-shift-core/src/modules/session/tests/q1.rs` | 593 | 测试（大文件/崩溃注入） | Q1 的 1.98 GB P0/P1 基准、父进程拉起子进程的三点真实 kill（`before-seek` / `mid-tail` / `after-sync-all`）与逐行改写 parity 共用同一套 `Env` / 夹具造数与 `WB_SHIFT_Q1_*` 环境变量；拆开会让「基准用的写入路径」与「崩溃注入用的写入路径」分叉，而本轮正是靠两者同文件才发现 `tail_hasher` 未启动。影响仅测试，不改变生产行为。 | 下一轮按「parity / crash / bench」三组拆到 `session/tests/q1/{parity,crash,bench}.rs`，共享夹具先抽 `session/tests/q1/support.rs`。 |
| `crates/wb-shift-core/src/modules/checkin/tests/window.rs` | 702 | 测试 | 签到的时间窗口、到点口径（跨日补签 / 只看今日 / 窗口外限量补签）与周期延迟三组规则互为前提，用例集中放置便于对照口径差异。 | 测试继续膨胀时按「窗口解析」「到点判定」「周期延迟」三组拆文件。 |
| `crates/wb-shift-core/src/modules/variant.rs` | 1067 | 单一来源 | 档位（国内/国际）规则与路径的单一来源，刻意集中；拆开会让同一规则出现多个入口。issue #232 后「`domain` 能否判定档位」也在这里收口：`workbuddy.ai` 与 `codebuddy.ai` 的 apex / 子域都算国际版（导入第三方号池时 `domain` 是唯一线索），判据与用例必须同处一个文件才不会被复制成两份口径。R7-01 把「运行名」与「安装名」拆成两套口径（切号只认运行名、安装探测只认安装名）后 768→826；R13 T1.4 把**面向用户的档位中文标签**也收口成 `label()`（`oauth` 与 `relogin` 原先各写一份 match，同一句话可能在 Tauri 与 WebUI 里叫法不同）后 826→839，`as_str()`（持久化/接口取值）与 `label()`（给人看的话）分工写在方法注释里。issue #82 增加 `linux_process_exe_name()`（`workbuddy` / `workbuddy-ai` 精确可执行文件名）后 839→853，原 `linux_process_pattern()` 子串匹配降为遗留、不再进入进程识别路径。本轮为国内版 5.13 登录态迁移补上「旧位置 / 新位置（`<data_root>/auth`）/ 写回候选集」三组判据与四个用例（853→990）。合并后复核收紧写回判据：迁移判据改为「新文件 / `.migrated` 标记 / 新目录」三条任一成立，并删掉「两份都不存在就两份都写」的分支——那条分支会在旧版客户端机器上建出新目录，使下一次切号被误判为已迁移、只写新位置，老版本从第二次起静默失效；同时不把「同名目录存在」当迁移判据，避免误判（990→1066）。 | 保持单文件；新增档位时只在这里扩展。 |
| `crates/wb-shift-core/src/modules/session_link/tests/sync_decision.rs` | 755 | 测试 | 同步判定测试分组（含「只差末条归一签名算一致」的五条纯函数用例）。 | 保留。 |
| `crates/companion-core/tests/custom.rs` | 541 | 测试 | 自定义集成集成测试，整体随上游迁移。 | 保留。 |
| `crates/wb-shift-core/src/modules/session/copy/migrate.rs` | 659 | 会话迁移 | issue #59 的主动迁移：资格判定（同档 / `transport=local` 逐字可读 / 行仍归源账号 / 正文严格可读 / 空间不与他人共享 / 无未完成同源操作）、单事务改归属（`UPDATE ... WHERE id AND user_id`，受影响行数必须为 1）、关联组改写（源成员 supersede、目标成员 active）与中断恢复共用同一批常量与判定函数。判定与执行必须读同一份代码，否则会出现「预览说能迁、执行却拒绝」；恢复口径（只看会话行归属）也只能与写入口径同文件对照。文件头部有完整的不变量说明（正文/附件/账本原地不动，唯一写入是一个 SQLite 事务）。 | 下一轮把「资格判定 + 原因码」（`MigrationCheck` / `transport_of` / `space_shared_with_others` / 各 `MIGRATE_*` 常量）抽到 `copy/migrate_check.rs`，本文件只留执行、关联改写与恢复。 |
| `crates/wb-shift-core/src/modules/session/copy/entry.rs` | 619 | 复制/迁移入口 | 复制、跨档复制、迁移勾选集与预览四个公开入口都在这里做同一件事：解析档位/身份 → 组装 `CopySide` → 透传 `CopyOptions`。四个入口的「缺省值保持一致」（缺省=复制、迁移集合缺省为空、预览只读）是**兼容契约**，分散到多个文件后最容易漂移的就是这一层；内部可注入版本（`*_at_with_options*`）也在这里，单测只替换路径与探针。557→603 的 46 行是 `session_copy_preview_at` 上补写的第 9 节四项登记注释（`too_many_arguments` 的理由/影响/后续计划/登记位置），无逻辑改动。ISS-04 第二步：`CopyOptions` 增 `confirm_large_sessions`（缺省 false，core 不读 env 决定用户行为），净增至 619。 | 下一轮把「预览入口」（`session_copy_preview*` 与 `session_copy_preview_at`）整体搬到 `copy/preview.rs`，本文件只留复制/迁移的执行入口。 |
| `crates/wb-shift-core/src/modules/session/tests/copy_preview_migrate.rs` | 557 | 测试 | issue #59 的验收用例分组：预览四态（首次 / 再次 / 返回 / 第三账号 / 同内容未关联 / 已分歧 / 成员失效）、迁移 happy path（原 id + 正文逐字 + 源不再显示 + 组关系）、两种中断注入（事务前 / 提交后）与恢复收敛、以及禁用原因码（老库无 `transport` 列 / 云端行）。这些用例共用 `tests/mod.rs` 的 `Env` 夹具与 `migratable_env`，拆开就要把 `CopyContext` 构造与注入点复制到每个文件。 | 测试继续膨胀时按「预览四态」「迁移执行」「迁移恢复」拆三组；当前保留。 |
| `crates/wb-shift-server/src/api/tests.rs` | 794 | 测试 | api 层边界测试集中在一个文件（SPA 回退 / Host 边界与 `WB_SHIFT_ALLOWED_HOSTS` 白名单 / Origin 口径选择 `origin_policy` / 请求体 DTO 契约 / 切换运行标记 / 清理接口的破坏性默认 / 批量删除的空批语义），共享 `router_request`、`post_json`、`router_status` 三个 helper，按域拆文件会把它们复制到每个子文件。 | 保留；边界层测试再显著膨胀时，先把三个 helper 抽到 `api/tests/support.rs` 再按域拆。 |
| `crates/wb-shift-core/src/modules/auth_file/tests/sync.rs` | 508 | 测试 | 凭据写入互斥（issue #202：抢锁失败零写入、磁盘更新时放弃写回且文件逐字节不变）、`lastLogin` 归一与多目标写回三组用例共用同一套 `TempCredentialDir` / `account_record` 夹具；拆开要复制夹具，而「放弃写回时一个字节都不许动」这类断言必须与写回实现同文件对照。 | 测试继续膨胀时按「锁与新鲜度」「lastLogin 归一」「多目标写回」三组拆。 |
| `crates/wb-shift-core/src/modules/credential_owner/tests.rs` | 1854 | 测试 | 闸门矩阵（role/owner/指纹/inflight）、切号种子串号、已验证交接的指纹登记与 `claim_back_for_switch` 收回、0.10.4 的 `note_handoff_snapshot` 放行/吊销粘性、以及 `rt_jti_prefix` 随切号/交接快照更新的覆盖共用同一套 `Sandbox` / `seed` 夹具：这些断言守的正是「谁能发 RT、哪一代能写回」，夹具拆开就会让两处各自算指纹。 | 测试继续膨胀时按「闸门矩阵」「owner 迁移（切号/导入/吊销/接回）」两组拆。 |
| `crates/wb-shift-core/src/modules/session_groups/tests/plugin_liveness.rs` | 987 | 测试 | 插件 / IDE 的存活判定主题测试组（会话目录证据、空工作区分母、`Partial` 判不了时清理入口的 `pruneBlocked`、隐藏集合 ≡ 清理集合、客户端与档位隔离、**新版会话库的三态存活判定**），共用 `tests/editor.rs` 的 `TempStore` 造数夹具；按主题分组而非按行数拆分。**新版会话库的三态存活判定**用例在审计 F5 修掉「正文瞬时读不到被交回旧索引 → 纯新库会话必然缺席 → 判成 `Gone`」后补齐（库里该行 + 正文半截 → `Unknown`、行在 → `Alive`、行不在 → 仍按索引判 `Gone`），它们必须与另外几条「隐藏集合 ≡ 清理集合」的用例同文件，才能一眼对上「哪些态会阻塞清理」。 | 继续膨胀时把 `pruneBlocked` 相关用例拆到 `tests/prune_blocked.rs`，新库三态用例拆到 `tests/db_liveness.rs`。 |
| `crates/wb-shift-core/src/modules/session_groups/view.rs` | 2708 | 视图装配 | 列表/详情/卡片载荷共用一份成员快照与判定矩阵；拆开会让「同一份摘要口径」跨文件传递，先保持单文件。列表的存活过滤按客户端分派（WorkBuddy 读库、插件/IDE 走 `liveness`），与清理共用同一份组级汇总。本轮为「组徽标能不能被测试」抽出 `detail_at`（显式注入关联存储根 + 成员路径解析器 `PayloadContext`）：判定、聚合与徽标合成必须仍与生产同一份实现，否则「纯函数测到了、真实载荷没接上」的缺口会重演。跨组批量同步需要的 `behindMemberCount` 也从同一份判定矩阵派生（issue #231：前端据此显示「同步 N 个待同步组」并汇总副本数），不再单独数一遍成员状态。R11-B 的列表性能改造也落在这一层：成员正文路径改用一次扫描的 `session::ProjectIndex`（替代逐成员遍历 `projects/` 及其所有工作区），组矩阵的基线读取改走 `session_link::BaselineMemo`（同一份基线在一次装配里只读一次）。两者都只是「同一份口径换一种取法」，判定与遮蔽口径未变，因此仍保持单文件。 | 继续增长时把卡片载荷装配（`group_payload`）与共用口径（`member_snapshot`/`summary_text`）按职责再拆；`detail`/`detail_at` 的转发关系保持单文件。 |
| `crates/wb-shift-core/src/modules/vscode_session_sync/tests/sync.rs` | 684 | 测试 | 插件侧同步/预览主题测试分组（含代表成员与存活过滤用例）。本轮 625→684：新增「同一秒内连做两次快进同步，两份索引备份都留下且各自是各自操作前的原件」（备份目录唯一命名的回归锁），它必须与既有的快进/幂等用例同文件，才能共用 `sync_fast_forward` 与 `copy_and_register` 这套造数-登记-预览-同步链路。 | 保留；测试继续膨胀时按「复制登记」「预览」「同步执行」再拆。 |
| `crates/wb-shift-core/src/modules/session_groups/tests/maintenance.rs` | 1285 | 测试 | 失效组清理与列表过滤的判定/备份/拒绝语义共用一套造数夹具（临时工具存储根、`sessions` 表、插件工作区索引）；补齐插件与 IDE 的清理、索引部分损坏（`Partial`）的拒绝与放行、无失效组时不重写主表、两客户端互不串用等用例后超过阈值，属测试分组而非生产逻辑。T8 复验补了「修复同步记录在干净存储上必须零写盘、零 revision、零备份」一条（#54 第 6 条幂等性），因此 1243 → 1285。 | 继续膨胀时按「WorkBuddy（`sessions` 表）」与「插件 / IDE（工作区索引）」两个主题拆成 `maintenance.rs` + `plugin_prune.rs`。 |
| `crates/wb-shift-core/src/modules/session_groups/tests/editor.rs` | 578 | 测试 | 管理页/客户端作用域/目标兼容性测试与共享夹具 `TempStore`（临时工具存储根、`sessions` 表、插件工作区索引造数）集中在一个文件；夹具被同模块多个 `include!` 的测试共用，按行数拆开只会把同一份造数逻辑复制多份。 | 夹具继续增长时抽到 `tests/support.rs`（与 `vscode_session_sync/tests/fixtures.rs` 同构）。 |
| `scripts/smoke/assert-update-log.py` | 728 | 脚本（断言库） | `--smoke-self-update` 日志的断言入口：`phase` 词表必须与 `src-tauri/src/update_service/smoke.rs` 的 `PHASES` 逐字对照，所以词表、读取、分组、判定、CLI 刻意放同一个文件（拆开会出现第二份词表）；行数的六成是「为什么这样断言」的文档与 `--selftest` 内联的 3 份 JSONL 夹具（正常 / 缺阶段 / 含 error），`--selftest` 必须能在无网络、无 CI 环境的机器上一条命令跑完。 | 词表与断言口径稳定后，把 3 份夹具移到 `scripts/smoke/fixtures/update-log/` 下的 `.jsonl` 文件，正文可降到 500 行以内。 |
| `scripts/smoke/common.py` | 945 | 脚本（结果契约唯一真源） | `artifacts/release-smoke/<form>.json` 的**所有**字段名 / 白名单 / 校验 / 读写都只在这里定义：`common.sh` / `common.ps1` / 5 个平台驱动 / `render-conclusion.py` 全部经它（import 或 CLI）取值。拆成「常量 + 校验 + 读写 + CLI」四份文件会让同一份白名单出现多个入口，而契约分叉的症状是「某平台的格子在 Gate 里静默变 ❓」——正是本文件头注释里记录的两次事故。文档（字段命名口径、两个层级 `upgradeMode` 的口径、`selftest` 的坏数据回归表）也占了不少篇幅，它们是这个契约能被正确使用的原因。 | 只有在契约要加第二个版本号（`schemaVersion=2` 双读）时才拆：届时按「v1 只读适配器 / v2 契约 / 公共工具」三份拆，白名单与 `validate_*` 仍留一份。 |
| `scripts/smoke/preflight.py` | 895 | 脚本（预检） | 「能不能验」的判定全在一处：tag↔版本一致性、Release 是否正式版、资产清单（8 份 `latest*.json` 清单 + 5 个参与自动更新的包及其 `.sig` + 2 个 dmg）、上一版 tag（`git tag --sort=-v:refname`）、`isLatest`、GHCR manifests。六项都是「缺一项就该整条 run 跳过」的同级前置条件，且共用同一份 `--network on/off` 与 gh 探测封装；按检查项拆文件会把这份探测封装复制 6 份，而它的「失败也返回结构化结果、绝不抛异常」纪律正是预检能被 Gate 读懂的前提。 | 接入新的发布物形态（例如再出 arm64 dmg）时，先把「资产清单」抽成 `preflight/assets.py` 的数据表 + 断言函数，其余留在原文件。 |
| `scripts/smoke/render-conclusion.py` | 925 | 脚本（Gate + 矩阵） | 两个阶段的**判定口径必须同一套**：`--gate`（每个验收 job 的最后一步）与 `--matrix`（triage 的结论）共用 `verdict_of` / `STATUS_MARKS` / `aggregate_cells`，矩阵的行列与结论首行又要与 `common.py` 的白名单对照。拆开会让「job 绿了但矩阵红」或反之（D2/D4 两个回归锁就是为此加的）。另外约 1/5 是自测：判定口径、符号表、跨文件版本一致性、坏文件与好文件同批。 | 只有当矩阵要支持「按形态自定义列」时才拆：那时把 `MATRIX_COLUMNS` + `aggregate_cells` + `render_matrix_cell` 抽成 `render/matrix.py`，`--gate` 留在原文件。 |
| `scripts/smoke/classify.py` | 973 | 脚本（A–J 归类） | 归类是「结果 → 处置计划」的**唯一**决策点（不执行任何 gh 命令，因此归类错了也不会有副作用）。A–J 映射、关键词兜底、`issue_title()`（issue 去重的唯一真源，`dispose.py` 也 import 它）、计划项的字段顺序、两类「读不到 vs 契约非法」的路由（DEF-4）都在这里；dispose / issue / render 三个下游都读同一份 `triage-plan.json`。拆开会让「什么算 A 类」出现第二份定义，而 A 类会触发自动重跑。 | 类别表稳定后按「类别判定（A–J 映射 + 推断）/ 计划构造（含 `issueTitle`）/ CLI + 自测」三份拆，`issue_title()` 与 `CATEGORY_ACTIONS` 必须留在同一份。 |
| `scripts/smoke/dispose.py` | 818 | 脚本（处置闸门） | 整条链里**唯一**会改变仓库外部状态的一步，所以四道闸门（单 run ≤3 / 每类每版本 ≤1 / `attempt>=2` 不重跑 / 白名单动作）与「怎么拼 gh 命令」写在同一处：把它们分开就等于让「闸门」与「执行」之间出现可绕过的一层。约 1/4 是自测（优先级、上限、attempt 闸门、dry_run 零调用、rejected、命令形态）。 | 若将来引入新的处置动作（例如 `dispatch-build`），先把白名单 + `build_command` + 闸门抽成 `dispose/policy.py`，CLI 与报告渲染留在原文件。 |
| `crates/wb-shift-core/src/modules/jetbrains/detect.rs` | 783 | 客户端识别 | WorkBuddy / CodeBuddy IDE / CLI / VS Code / JetBrains 五类客户端的安装路径、进程、插件目录与版本探测共用一组平台分支（同一路径要判多个客户端）；拆开会把同一份平台判断复制成多份。第三轮新增 JetBrains 诊断入口、第五轮（R5-19）加入双配置根与 16 产品识别后超过阈值；产品表已抽到 `jetbrains/products.rs`，本文件只剩安装根解析、配置目录映射与进程枚举。 | 下一轮改识别逻辑时按客户端抽 `jetbrains/detect/{workbuddy,codebuddy,jetbrains}.rs`，共用平台分支留在 `mod.rs`。 |
| `crates/wb-shift-core/src/modules/jetbrains/tests/switch.rs` | 809 | 测试 | 切换流程用例（账号数据、IDE 状态、失败回滚、诊断输出）共用一套造数夹具，属测试分组而非生产逻辑。R5-19 的产品表 / 双配置根用例另放 `tests/products.rs`，本文件不再膨胀。 | 继续膨胀时按「正常切换」「失败回滚」「诊断」三组拆文件。 |
| `crates/wb-shift-core/src/modules/session_groups/graph.rs` | 1725 | 批次编排 | 统一批次（复制/同步/登记/回滚）刚越过阈值；计划与实际执行共享同一份批次状态，拆开要跨文件传递可变状态。本轮把组级 N 路识别（`common_base_branches`）的摘要换成与 `decide_sync` 同一套比较口径（`comparable_line_digests`），它必须与两两判定同处一组判据里，否则「组徽标 diverge、两两 behind」会自相矛盾。 本轮复核修复：列表读取对 ≥64 MB 走流式摘要 + 有界事实计算（不再整份读正文），净增至 1725。 | 新增客户端类型时先把批次计划抽到 `session_groups/graph/plan.rs`，执行留在原文件；N 路识别与聚合判定保持同文件（同一份比较口径）。 |
| `crates/wb-shift-core/src/modules/session/query.rs` | 820 | 会话查询与只读缓存 | A9 的只读连接缓存、A5 的列表缓存与 A17 的存活行过滤共用同一份 `DbStamp`（路径 + mtime + size）与 `with_read_db_mode` 读模式：连接何时可复用、列表何时失效、写操作何时释放连接，三件事必须读同一个指纹，拆开会让「写后缓存没失效」「Windows 上库文件被连接挡住」两类事故重新出现。连接缓存还负责在插入新连接时 `retain` 释放过期句柄，这段与查询入口同文件才能保证每个入口都走同一套释放。 | 下一轮把 `read_conn_cache` + `DbStamp` + `close_read_conn` 抽到 `session/query/read_conn.rs`，列表缓存与存活行过滤留在本文件（它们与查询结果形状绑定）。 |
| `crates/wb-shift-core/src/modules/session/sync/plan.rs` | 1441 | 同步写入计划 | Q1 在计划层加入 `IncomingBody`（Inline / Spool）、`AppendPlan`、尾段 spool 与预检入口：FastForward 是否只追加、尾段摘要如何与目标前缀合并，必须与 `write` / `backup` 两个执行口读同一份计划，拆开会让「计划说可追加、执行却整写」或「尾段摘要与写入字节不是同一份」重新出现。ISS-04 第二步：旧的 2 GB 硬拒 / 1–2 GB env 确认判定换成统一预检纯函数（64MB–1GB 内存磁盘差额拒绝、≥1GB 未确认回传五要素、>2GB 额外警示、不硬拒），`confirm_large_sessions` 沿请求参数贯通到计划入口；预检用例与三档/差额/追加整写磁盘口径用例随本文件落地，净增至 1441。 | 下一轮把尾段 spool（`SpoolWriter` / `spool_tail_after_records` / `spool_rewritten_body`）抽到 `session/sync/plan/spool.rs`，判定、`IncomingBody` 与 `AppendPlan` 留在本文件。 | A6 把同步计划拆成 `SyncSideFacts` + `incoming_text`，状态模式（`statusOnly`）不复制正文的判定就落在计划构造处：哪些字段只在「写正文」时需要、状态模式如何复用原文件，必须与 `write` / `backup` 两个执行口读同一份计划，拆开会让状态模式重新走回「先读整份正文再丢弃」的峰值内存路径。 | 下一轮把「两侧事实」抽到 `session/sync/plan/facts.rs`，计划与状态模式判定留在本文件。 |
| `crates/wb-shift-core/src/modules/session/run.rs` | 548 | 同步编排 | 同步结果在编排层逐项归类（Validated 执行 / Skipped 跳过 / Rejected 拒绝 / ISS-04 新增的 NeedsConfirm 待确认），与恢复报告字段、置顶传导、未完成操作清单在同一次遍历里装配；把归类分支拆到别处会让「预检待确认」与「执行失败」在报告里落到不同桶。ISS-04 第二步：预检 `NeedsConfirm` 五要素进入独立报告桶 `needsConfirm`，与既有 `synced` / `skipped` / `errors` 同口径装配。 | 下一轮若预检确认态需要跨轮次恢复，再把待确认队列从同步报告装配里拆出；当前保留单文件。 |
| `crates/wb-shift-core/src/modules/codebuddy_ide_session/conversations.rs` | 588 | 会话库读写 | 新版会话库的会话行读取、uid 解析与「切号迁移」事务在一处：迁移必须用**更新前**的 uid 作为归属边界来源（R10-02b），而 uid 解析、备份与 `UPDATE user_id` 又在同一个事务里，拆开会让这条口径跨文件传递、容易被复制成第二份。 | 迁移相关（备份 → 事务 → 边界写入）抽到 `codebuddy_ide_session/conversations/migrate.rs`，读写与解析留在本文件。 |
| `crates/wb-shift-core/src/modules/codebuddy_ide_session/tests/content.rs` | 660 | 测试 | 复制链路用例组：接线级「带 `_meta.baggage` 的正文走完整复制后 `decide_sync` 判 Identical」、`content[].text` 逐字保留的负向用例、校验失败整行不改、以及 41.2 MB 真实样本的差异率用例（R10-01a）。它们必须共用同一份造数（`body_with_meta`）与同一条复制链路，拆开就会重演「只测纯函数、没测链路」的缺口。 | 保留；测试继续膨胀时按「复制链路」「负向保留」「真实样本探针」三组拆文件。 |
| `crates/wb-shift-core/src/modules/codebuddy_ide_session/tests/conversations.rs` | 839 | 测试 | 迁移与归属边界用例组（R10-02b）：复制/迁移前后各账号归属的数值对比、索引不可写时复制仍成功、GC 作用域（根缺失保留 / 根存在回收）。这些用例共用同一套沙箱造数（生产 schema 的 `conversations` 表 + 会话正文），拆开会把造数复制多份。 | 继续膨胀时把「GC 作用域」用例拆到 `tests/gc_scope.rs`。 |
| `crates/wb-shift-core/src/modules/session_groups/tests/perf_r10.rs` | 688 | 测试 | 大组耗时验收用例（#49 规模：1170 成员 / 293 组）：冷启动 ≤1.5× 基线、热启动不快于基线、命中数 0/1170 → 1170/1170。性能验收必须与「造 1170 份真实正文 + 建组 + 计时」的同一套夹具同文件，否则数字口径会漂。 | 保留；仅当性能阈值变化时更新本文件，不随功能拆分。 |
| `crates/wb-shift-core/src/modules/session_link/tests/comparable_mask.rs` | 632 | 测试 | 比较口径用例组（#46 / #49）：同级 id 全遮蔽、历史成员（stale/superseded）进集合、`_meta.baggage` 键值归一兜底、手抄副本不得 unknown、非成员残留与正文同串的负向用例、缓存指纹随成员状态变化。全部围绕「同一份遮蔽口径」，拆开会出现两套 id 集合来源。 | 保留；口径若再扩展（如新增客户端），在本文件追加分组。 |
| `crates/wb-shift-core/src/modules/usage_origin/tests.rs` | 527 | 测试 | 归属索引用例组：边界写入（复制/同步/迁移）、`gc_scoped` 的三种命名空间状态（已扫描/未扫描/未知）、`namespace_of_key` 的整段前缀匹配、索引损坏时退化空表。它们必须与 `OriginIndex` 的落盘格式同文件，才能一眼对上「写入的形状」。 | 保留；继续膨胀时把 GC 相关用例拆到 `tests/gc.rs`。 |
| `crates/wb-shift-core/src/modules/session_groups/tests/graph.rs` | 737 | 测试 | 摘要口径（注入块剥离、包装标签拆解、工具载荷过滤、按项目分组的时间/摘要装配）的回归用例集中在同一份造数夹具上，`TempStore` 与 `view.rs` 的沙箱同源；按行数再拆只会把「同一份正文造数」复制成两份。R13 增加一条不变式用例（正文读不出的副本 ⇒ 没有安全来源 ⇒ 组摘要落 `unknown` 而非 `latest`，issue #62 的「组徽标会不会说谎」），它必须与 `aggregate_group_state` 的其它聚合用例同文件才看得出互斥关系（626 → 686）。 本轮复核补一条「流式事实与整份读取等价」用例，净增至 737。 | 继续膨胀时把「excerpt 文本清理」的纯函数用例拆到 `tests/excerpt.rs`。 |
| `crates/wb-shift-core/src/modules/session_groups/members.rs` | 712 | 成员操作 | 成员增删与组一致性校验共用同一份成员快照（`member_snapshot`），拆开会让校验与写入读到不同版本。R11 加入批量删除（`delete_groups` / `DeleteGroupsOutcome`）：它必须与单个 `delete_group` 共用同一个 `delete_group_in` 与同一套「不存在」语义，否则两个入口会给出不同结论。 | 下次改成员语义时把「校验」与「落盘」按职责拆开；批量入口膨胀时拆成 `members/batch.rs`，`delete_group_in` 留在原位。 |
| `crates/wb-shift-core/src/modules/session_groups/sync_all.rs` | 549 | 跨组批量 | 跨组安全批量同步的「计划 + 编排 + 回执」共用同一份成功/失败/未执行语义：`plan_from_detail`（谁能进批量）、`prepare_target`（写前复核）、`run_prepared_with`（目标级/批次级失败分档）与 `push_entry`（回执槽位）拆开会让「哪一类问题进 `skipped` / `errors` / `notAttempted`」跨文件传递。R13 加了两处（issue #62 可见性）：`unverifiable` 原因码（组内无 `behind` 但有判不了先后的副本，判据不变）与 `Ready.unverifiable`（混合组里判不了的成员逐条进 `skipped`，不再静默消失），因此越过阈值（468 → 533）。 | 下一轮把「组计划」与「回执口径」抽到 `session_groups/sync_all/{plan,report}.rs`，执行编排留在 `sync_all.rs`。 |
| `crates/wb-shift-core/src/modules/session_groups/sync.rs` | 808 | 配对 | 配对算法与失败回滚共用同一事务状态；第三轮加入 JetBrains 一致性守卫后超过阈值。R13 两笔改动叠在同一文件：① `sync_pair` 上方补写第 9 节四项登记注释（8 个参数是 Tauri/HTTP 两个宿主逐字段对齐的请求面）；② 新增失败作用域 `PairSyncFailure` / `SyncFailureScope`，把「单目标失败」与「批次级失败」分开——写入路径只能有一份，作用域与写入必须同文件，否则两套判据会分叉（issue #62 的单目标失败中断整批就出在这条边界上）。R13 再补一笔：`recoveryKind` 在聚合层只做**原样透传**（`pair_sync_report` / `carry_recovery_kind`），`blocking` 优先的合并规则与单对报告的字段重整必须与 `run_pair_sync` 同文件——判定只在 `session::run::recovery_report_fields` 一处，聚合层重算就会分叉出第二套口径。| 下一轮把「配对判定」抽成纯函数文件，回滚与作用域保持原位。 |
| `crates/wb-shift-core/src/modules/session_groups/tests/jetbrains.rs` | 839 | 测试 | JetBrains 组同步/守卫用例，共用 `tests/editor.rs` 的造数夹具。 | 继续膨胀时按「守卫拒绝」「同步执行」拆两组。 |
| `crates/wb-shift-core/src/modules/token_stats/ide.rs` | 564 | 流式解码 | IDE 三个客户端共用同一套扫描/分组/去重流水线，`OriginView` 注入与跨来源指纹共享都要在同一遍遍历里完成；拆开会让两条路径的归属口径分叉。 | 下一轮把「按客户端收窄扫描根」抽到 `token_stats/ide_roots.rs`。 |
| `crates/wb-shift-core/src/modules/token_stats/jsonl.rs` | 697 | 流式解码 | JSONL 解码与 per-account 聚合在同一遍流式解析里完成；拆开要么二次读盘，要么跨文件持有游标与累加器。 | 下一轮把 `SourceCollector` 的累加逻辑抽到 `token_stats/collector.rs`，解码留原位。 |
| `crates/wb-shift-core/src/modules/token_stats/projection.rs` | 573 | 投影聚合 | 维度/账号/会话三套累加器共享同一份投影上下文，拆开会让口径分叉（第三轮刚补齐「全局 = 各账号之和」）。 | 保持单文件；新增维度时先抽 `projection/dims.rs`。 |
| `crates/wb-shift-core/src/modules/update.rs` | 872 | 更新清单与状态 | 清单 URL 优先级、semver 比较、检查缓存键与失败退避共享同一组常量与状态；第三轮加入代理/并发/负缓存，第四轮加入 `notes` 截断与 `autoCheck` 配置后超过阈值。 | 下一轮把清单获取与解析抽 `update/manifest.rs`（`fetch_manifest`/`manifest_urls`/`manifest_notes`），状态机与配置留在 `update.rs`。 |
| `src-tauri/src/update_service/mod.rs` | 711 | 更新状态机 | 检查（single-flight + 20s 预算）、阶段流转入口与单测共用同一份进程级状态（快照 / BUSY / 上次检查结果）；测试必须与状态机同文件才能复用 `TEST_LOCK` 串行化，拆开会引入跨文件竞态。第五轮 R5-03 在 `check()` 里加了「发现新版本」系统通知（前台判定 + 版本去重，判定逻辑在 `state.rs`，投递在 `tray_bridge.rs`），四组新单测也落在本文件；发版后验收新增 `mod smoke`（2 行）。0.3.1 为唯一漏锁的 `snapshot_serializes_camel_case_contract` 补上 `lock()`，并在 `TEST_LOCK` 上写明「会写全局状态的函数」完整清单防复发（含 `PACKAGE` 的三个写入口，+20 行）。 | 下一轮把检查编排抽 `update_service/check.rs`，测试随之迁移。 |
| `src/pages/accounts/hooks/use-accounts-page.ts` | 686 | 页面装配 | 账号库、档位、四路信号 hooks 与二十余个动作集中在这里，页面与网格/弹窗各自消费同一份控制器；拆开会让「某个动作之后该刷新哪些信号」分散到多个文件，而这正是历史上多次漏刷新的来源。本轮加入「可切换档位 / 生效档位」派生（跟随支持工具开关）与客户端打开状态后越过阈值。R13 T1.4 又加了一份 `reloginTarget` 状态：「重新登录」与「添加账号」共用 `OAuthLoginDialog`，差别只在是否带 `reloginAccountId`，所以两个弹窗必须是**两个独立实例**（`oauthOpen` 管添加、`reloginTarget` 管重登，后者为 `null` 即关闭）——合并成一个布尔会让「点重登却走成新增」的事故重新出现。 | 下一轮把「切换账号动作组」（四个目标的打开与完成回调）抽到 `hooks/use-switch-targets.ts`，档位与信号留本文件。 |
| `src/pages/sessions/hooks/use-session-actions.ts` | 543 | 页面动作 | 关联会话的六个写动作（统一、批量同步、添加副本、取消关联、删除单组、删除所选）共用同一份 `actionBusy`、确认框状态与「失败保留确认框可重试」的口径；拆开会让「哪个动作结束后该刷新什么」分散到多个文件，而历史上漏刷新正是这条链的主要缺陷来源。批量删除的编排（一次请求 → 乐观移除 → 只刷新一次）已抽到 `pages/sessions/batch-delete.ts`（纯函数 + 单测），本文件只剩 toast 与确认框状态，R11 越过阈值。R13 的批量同步入口多了一句「另有 N 个组无法判定先后」（issue #62：判不了的组不进候选，但必须数出来让用户去开），与确认框状态同源，因此 530 → 536。 本轮复核：批量/跨组同步失败改走结构化提示，净增至 543。 | 再加写动作时把「确认框状态」（`deleteTarget` / `deleteBatchTarget` / `pruneTarget` / `syncAllTarget` / `restartPrompt`）抽到 `hooks/use-session-dialogs.ts`，动作本身留本文件。 |
| `src/pages/settings/settings-sync-card.tsx` | 853 | 页面卡片 | 设置同步的预览/二次确认/备份还原/未登录账号出口共用同一份 `plan` 与 `config` 状态；拆成多个子组件会把「当前选中备份」「待确认计划」跨文件传递。第四轮补 3 个 P0 与还原入口后超过阈值；并入「切号与同步」合并卡后改为只导出内容组件，外层 `SettingsGroup` 移除（855→852）。 本轮复核：设置同步异常改走结构化提示，净增至 853。 | 下一轮把「备份列表 + 还原对话框」抽到 `settings/settings-backup-section.tsx`，主卡片只保留状态与动作。 |
| `src/pages/settings/sections.ts` | 727 | 设置节注册表 | 目录顺序、搜索命中与环境可见性共用同一份静态表；`id` 是已发布深链契约（`/settings#settings-keepalive`），拆成多文件会让「渲染哪张卡」与「搜索命中哪张卡」各持一份，正是 Q3 里 14 处索引漂移的土壤。Q2 拆出「保活与续期」节、Q3 把 14 处 `rows` 追平真实渲染文案并把按钮词移进 `keywords`，新增的每一行都带「为什么这么写」的注释，越过 500 行的部分是注释与词表，不是逻辑。 | 下一轮把「rows / keywords 词表」抽到 `sections-registry.ts`（纯数据，无副作用），本文件只保留类型、`sectionMatches` 与环境可见性判定，可回落到 500 行内；抽的时候防漂移用例一起搬。
| `src/pages/settings/auto-checkin-card.tsx` | 579 | 页面卡片 | 签到与保活两张卡共用同一份 `CheckinConfigScope`（Q2 把 autosave 控制器提到两卡共同祖先，避免两实例互相整份覆盖），账号开关列表抽成 `AccountToggleList` 后被签到与保活两份名单复用（Q5）。拆开会让「哪张卡改了哪些字段」与「恢复默认按卡分工」跨文件传递。 | 下一轮把「账号开关列表 + 恢复默认行」抽到 `settings/checkin-shared.tsx`，两张卡只保留各自字段，可回落到 500 行内。 |
| `src/lib/types/stats.ts` | 565 | 前端契约类型 | 统计/自动化相关的 `Config` 形状集中在一处，Q1/Q5 新增 `keepalive_only_when_due` / `keepalive_shard_days` / `keepalive_excluded_account_ids` 三个字段后越过阈值；类型声明不可按域随意拆分——后端 `apply_checkin_config` 的白名单与这里逐字段对应，拆开就会出现「某份配置有字段、另一份没有」。 | 等统计域与配置域类型出现真实分歧时按 `types/{stats,checkin}.ts` 拆；拆分前先把 `checkin` 配置形状整块搬走。 |
| `crates/wb-shift-core/src/modules/account/tests/store.rs` | 586 | 账号库测试 | 本地字段白名单（`LOCAL_ACCOUNT_FIELDS`）的三条不变量用例（全字段进出、吊销标记不被继承复活、导出合并保留）共用同一份夹具与逐字段比对逻辑；Q24 把 `needs_relogin*` 纳入白名单后夹具随字段增长。用例拆开会让「哪些键必须保留」分裂成三份清单，而这正是 Q24 反复被绕过的地方。 | 夹具改成表驱动（字段名 + 样例值一张表）后可回落到 500 行内；不拆文件。 |
| `src-tauri/src/tray/actions.rs` | 569 | 托盘动作 | 托盘菜单构造与「逾期提醒去重 / 计数变化才通知」共用同一份 `overdueAccounts` 快照与去重键；Q9 把判据改成到期并在计数变化时加一条可观测日志（`criterion/level/remainingHours/expired`），这段必须与菜单构造同处一文件，否则「卡片不报托盘还报」的排查又得跨文件拼。Q2 把忙态退出从「拒绝 + 查看进度」改成「仍要退出 / 取消」二次确认，并新增始终可用的「强制退出」菜单项与共用确认框（`confirm_exit_dialog`），退出路径判定与菜单动作同处一文件。 | 把「提醒去重 + 日志」抽到 `tray/overdue_notice.rs`，动作与菜单留本文件，可回落到 500 行内。 |

| `crates/wb-shift-core/src/modules/limits/vscode_ext.rs` | 542 | 探针 | VS Code 插件日志的增量采样（偏移/大小/mtime、强信号、脱敏样本）与四个单测共用同一组信号判定；拆开会让「什么算限额」出现第二份定义。 | 保持单文件；若接入正式 ScanSource，把解析抽到 limits/parse/vscode.rs。 |
| `crates/wb-shift-core/src/modules/process/mod.rs` | 836 | 平台代码 | Windows 关闭路径的「等待集合」与「允许强杀集合」必须同源判定（`close_wait_targets` / `force_kill_targets`），拆开会让两条判据在窗口状态变化时分叉，正是丢未保存内容的入口。R6 新增 `mod version`（客户端版本读取唯一实现）后行数 563→566；R7-01 再补 `is_workbuddy_running` 的 PowerShell 兜底接线（判定本体与用例在 `windows/processes.rs`）后 566→574；三条 CodeBuddy 关闭路径接入 `self_guard` 判定后 574→582（只增重导出与说明，`WindowsProcessRow` 仍在 cfg 之外参与非 Windows 解析单测）；issue #82 把 Linux 关闭路径改为按 `/proc/<pid>/exe` 核实身份并按 `(pid, starttime)` 复核后 582→657（新增 Linux 分支接线与跨平台纯函数出口）。 | 下一轮把 `cfg(windows)` 助手与其单测迁到 `process/win_close.rs`，`mod.rs` 只留公共出口。 |
| `src/pages/sessions/add-linked-session-dialog.tsx` | 851 | 页面编排 | 来源 / 会话 / 目标三段选择与两种确认流程（跳过坏行、忽略账本）共用同一份选择状态机；确认框与文案已抽到 `skip-damaged-line-dialog.tsx` / `damaged-line-confirm.ts`，再拆需要把选择状态机整体搬走。 本轮复核：复制异常改走结构化提示（带下一步与错误码），净增至 843。 | issue #59 增加「这次会怎样」预览区与逐条迁移勾选（§ 预览分类 + 迁移入口）后 515→654，渲染与状态仍集中在同一份选择状态机里。R13 修「勾了迁移但主按钮仍叫复制」时把提交文案（摘要 / 主按钮 / 遮罩 / 短提示）抽到 `add-linked-copy-labels.ts`（纯函数 + 单测），本文件只剩接线：654→664。ISS-08 多目标前端循环（复选列表 / 全选反选清空 / 逐目标回执 / 失败单独重试）的选择与分类纯函数抽到 `add-linked-targets.ts`（纯函数 + 单测），本文件保留循环编排：664→811。ISS-04 隐藏国际版账号后把 `hasWorkbuddyAiAccount` 传给目标提示（避免无国际版账号时误报）：850→851。下一轮把「来源+目标选择」抽到 `add-linked-source-picker.tsx`、「预览 + 迁移勾选」抽到 `copy-preview-section.tsx`，主对话框只保留确认编排。 |
| `src/pages/storage/use-storage-page.ts` | 529 | 页面状态编排 | 扫描缓存、会话列表、选择集、写请求的乐观更新与「写返回即解锁 + 后台静默刷新」两态共用同一组 ref 与失效标记；拆开会让「静默刷新不得覆盖用户刚做的选择」这条不变量跨文件传递。R7-06 把 `refreshing` / `busy` 拆两态并加 `silent` 参数后越过阈值。 | 下一轮把缓存读写抽 `storage-cache.ts`、把选择集抽 `use-storage-selection.ts`，本文件只留页面编排。 |
| `crates/wb-shift-core/src/modules/codebuddy_cli/switch.rs` | 663 | 账号与切换 | 关闭 → 切号 → 落盘 → 记录最后使用是一条不可分割的成功链，拆开会让「已在成功后记录」的判据与错误返回点分离。接入 `self_guard` 判定后 510→540；issue #82 增加 `CloseOutcome` 三态（None / Closed(实际数) / Refused）与 `process_snapshot`（dry-run 计数之外的进程快照）后 540→596；2026-12-10 ISS-09 把 Windows 侧 CLI 识别从 WMI 改成「Toolhelp 快照 + PEB 命令行」（`CLI_FAMILY_IMAGES` / `CliProbe` / `unknown_identity_refusal` 按平台收窄，非 Windows 构建不再带这三个只有 Windows 才用的定义）后 596→663。 | 下一轮把进程终止段（含 `force_kill_targets` 与自我保护判定）拆到 `codebuddy_cli/terminate.rs`。 |
| `crates/wb-shift-core/src/modules/account/tests/display.rs` | 578 | 测试 | 展示对象、本机字段继承与「最近切换」三组用例共用同一套账号夹具；拆开要复制夹具。 | 测试继续膨胀时按「展示字段」「本机字段继承」「最近切换」拆。 |
| `crates/wb-shift-core/src/modules/export_import/tests/import.rs` | 1486 | 测试 | 导入合并的不变量用例（本机字段保留、备份字段采信、旧备份兼容）互为前提，分开后容易只测一个方向；issue #232 的第三方号池兼容用例（camelCase 别名归一化、`{accounts:[]}` 包装、`enc:v1:` 密文）与合并语义共用同一份 `record` / 断言口径，因此同文件分组。QA 复核轮补的边界用例（真实号池形态的字段保真、别名回退的 null/数字/普通对象、顶层标量拒绝、`enc:v2:` 不误判、密文不覆盖本地同 uid 账号、`domain` 决定档位的端到端口径）与同一批断言口径共用 `preview_accounts` / `merge_import_records`，拆开会让「预览说有凭据」与「真的能入库」这对断言分裂。Q25 的 9 条探活用例（401/200/403/网络失败映射、信封不发请求、跳过探活、0 次刷新事件、逐账号条目顺序）与合并语义共用同一份沙箱家目录与 `record` 造数口径，因此仍同文件（1046 → 1384）。 | 同上，保留；第三方格式再增加（例如别的号池工具的字段命名）时按「本工具格式」与「第三方格式」拆两组；探活用例继续膨胀时拆到 `tests/probe.rs`。 |
| `src/pages/accounts/ordering.test.ts` | 642 | 测试 | 九种排序维度共用同一组账号样本与「默认口径不变」的对照断言，拆开会让默认排序的回归保护分裂；第六轮补了一条 `lastUsedAt: 0` 的口径用例，2026-12-11 又补了「某个账号永远取不到积分时其余账号仍排序」与「加载中才保持后端顺序」两组就绪判据用例，行数随之上升。 | 超过 700 行时按「默认排序」「最后使用」「创建时间」拆。 |
| `crates/wb-shift-core/src/modules/export_import/import.rs` | 693 | 导入 | 解析归一化、合并语义与「写回账号库」三步共用同一份记录形状（`normalize_import_record` 补出来的规范键既是预览口径、也是合并口径，拆开就会出现「预览说有凭据、合并却跳过」）。Q25 的只读探活（`import_accounts_probed` / `probe_record` / `classify_probe`）必须与合并同文件：它要在**写库之前**跑完并只把结论挂到同一个 `ImportResult` 上，拆出去就得把「探完再合并」的先后顺序交给两个模块约定，而顺序反了就是「先写库、后探活」，正是 Q25 要治的病（218 → 558）。 | 探活部分整体抽到 `export_import/probe.rs`（纯 HTTP + 状态码映射，不碰账号库），`import.rs` 只保留合并语义；抽的时候 `classify_probe` 的用例一起搬。 |
| `crates/wb-shift-server/src/api/handlers/accounts.rs` | 539 | 宿主 handler | 账号域的导入/导出/加密备份/权限入口共用同一份 `parse_body` + `json_ok/json_err` 错误信封口径，拆开会让「同一个 400 文案」在两个文件里各写一遍；Q25 只是给 `api_import` 补一次探活转发（497 → 508），不构成新的职责。 | 账号域 handler 再增加入口时按「导入导出」「权限与系统」拆成 `handlers/accounts/{import,permissions}.rs`。 |
| `crates/wb-shift-core/src/modules/settings_sync/apply.rs` | 789 | 同步执行 | 预览/应用/二次确认/备份/还原共用同一份 merge 结果与备份命名（stamp 含同秒撞名的序号后缀）；拆开会让「预览承诺」与「实际写入」跨文件传递。 | 下一轮把备份列表与还原抽到 settings_sync/backup.rs。 |
| `crates/wb-shift-core/src/modules/settings_sync/tests.rs` | 876 | 测试 | 三个 P0（自动同步写状态、纯 revision 过滤、工作区配置计数）与还原/二次确认用例共用同一套临时目录夹具。 | 保留；继续膨胀时按「预览」「应用」「还原」拆三组。 |
| `crates/wb-shift-core/src/modules/token_stats/tests/ide_roots.rs` | 615 | 测试 | IDE 目录布局（含按客户端拆 source）与副本并集去重用例共用造数函数。 | 保留；膨胀时按「客户端拆分」「副本并集」拆两组。 |
| `crates/wb-shift-core/src/modules/vscode_session/copy.rs` | 604 | 复制 | JetBrains 复制要同时处理 projectKey / bucket / 会话 id 三层路径，且与 VS Code 分支共享同一套索引重写；拆开会让两条路径的校验分叉。601→604 是备份根改成「每次操作唯一目录」时多出的三行注释（说明为什么不能再用秒级 `utc_iso()` 当末级目录）。 | 下一轮把 JetBrains 路径解析抽到 vscode_session/jetbrains_paths.rs。 |
| `crates/wb-shift-core/src/modules/vscode_session/tests/copy.rs` | 534 | 测试 | 复制内核的回归用例（索引备份、逐条失败隔离、id 重映射、`current` 兜底、归属交接）共用 `Fixture` + `seed_source` / `seed_target_index` 这套造数与断言口径。本轮新增「同一秒内连做两次复制，两份索引备份都留下且各自是各自操作前的原件」，它与「备份写到备份根」「空工作区写 `current`」必须共用同一份造数才看得出差异；按行数再拆只会把造数复制成两份。 | 继续膨胀时把「备份与回滚」相关用例拆到 `tests/backup.rs`。 |
| `crates/wb-shift-core/src/modules/storage/tests/scan_bench.rs` | 622 | 测试（手动基准） | 13k / 190k / 1M 三档合成文件树共用同一套「构建夹具 → 改前/改后同机同盘测量 → 计数与字节断言」流程；`#[ignore]` + `WB_SHIFT_SCAN_BENCH=1` 才运行，构建与测量必须同文件才能保证三档的目录结构、稀疏文件与 marker 口径一致。2026-12-08 增加冷启动首扫（`coldScanMs`、`coldProtectedPending`）与最终完整 `scanMs` 分口径后 603→622。 | 若新增 P1 进度/取消基准，按「扫描基准」「取消基准」拆两文件。 |
| `crates/wb-shift-core/src/modules/token_stats/tests/origin.rs` | 578 | 测试 | R6-07 归属测试（segments/链式/反向同步/共享指纹/回填）需要同一批造数函数与临时 home。 | 保留；继续膨胀时按「读取侧」「写入侧」拆两组。 |
| `crates/wb-shift-core/src/modules/usage_origin/mod.rs` | 662 | 归属索引 | 索引的读写、段合并/截断、复制与同步交接、GC、回填一次性标记共享同一份不变量（段按 untilMs 升序、相邻同 uid 合并、尾部回退文件 uid）；拆开会让「合并」与「查询」的边界条件在两处漂移。 | 下一轮把回填（已在 `backfill.rs`）与 `record_handoff` 之外的纯查询抽到 `query.rs`。 |
| `crates/wb-shift-core/src/modules/at_rest/mod.rs` | 692 | 解密通道 | 平台闸门、双开关求值、密钥/临时副本缓存与 `usable_account` 唯一入口共享同一份「谁能用这份凭据」的判断；拆开会让「开关关闭」与「平台未启用」的短路顺序在两处漂移（顺序错就等于把解密能力漏给写操作）。R9-05 的「保存 + 可选探测」组合函数（`save_switches_and_probe`）也必须与闸门同处一文件：它的顺序约束（save → probe → reload）就是闸门对 `credential.json` 的读写顺序，拆开就会出现两份「谁先谁后」。 | 下一轮把平台探测与 `credential.json` 读写抽到 `at_rest/gate.rs`。 |
| `crates/wb-shift-core/src/modules/at_rest/tests.rs` | 931 | 测试 | AAD 金标准向量、信封容错表、密钥缓存、临时副本不落库、开关矩阵、平台回退共用同一套假 exe / 临时 home 造数。 | 保留；继续膨胀时按「纯函数（AAD/信封）」「IO（密钥/缓存/闸门）」拆两组。 |
| `crates/wb-shift-core/src/modules/travel/cycle.rs` | 504 | 旅行编排 | 旅行轮次在同一函数里串起「选账号 → 惰性刷新 → 解密副本（R6-06）→ 请求 → 结果归一」，拆开要把本次运行上下文跨文件传递；刚越过阈值 4 行。 | 下一轮把「结果归一/汇报」抽到 `travel/report.rs`，即可回到 500 以下。 |
| `src/components/account-card/status-chips.tsx` | 711 | 账号卡片 | 所有 chip 的判定顺序（阻断 > 信封 > 临期 > 正常）必须在一处，顺序错会让凭据 chip 被「需重新登录」盖住；R6-02 新增 chip 后越过阈值，R9-07 把凭据两态的判定抽到 `credential-state.ts`（本文件只按结果渲染）后仍因其余 chip 留在阈值上。R13 T1.4 的「续期未保存」chip 同样只在这里排序（`STATUS_PRIORITY.refreshFailed`，排在「建议优先使用」之前），判定与文案抽到 `refresh-failure-chip.ts`（`refreshFailureChip()` 纯函数，label / hint 只有一份）。续期逾期的计算与文案在 `keepalive-overdue-chip.ts`，这里按同一优先级表渲染逾期和信封账号的覆盖提示。ISS-11 起限额徽标改为**图标 + 文字**（紧凑卡只给「限额至 <时刻>」，常规卡带模型短名），`rateLimitInfo` 同时改成「自有记录优先于 `borrowed` 兜底」。 | 下一轮把剩余 chip 判定同样抽成纯函数（`status-chips/model.ts`），组件只负责渲染。 |
| `crates/wb-shift-core/src/modules/automation_sync.rs` | 1409 | 定时任务同步 | 只读统计、备份、复制、暂停与设置读写共用同一份 `automations` 列清单与判定函数，拆开会让「跳过的任务」与「复制的列」口径分叉；其中约 300 行为单测。 | 下一轮把 `tests` 段拆到 `automation_sync_tests.rs` 即可回落到 500 行内。 |
| `crates/wb-shift-core/src/modules/oauth.rs` | 565 | 账号与切换 | 扫码登录是**一个**状态机：申请 state、按发起档位拼域名、轮询换 token、拉账号资料、域名/档位一致性校验，然后写回（首次添加按 uid 合并 / 原位重登写回既有记录）。轮询记录（`OAUTH_STATES`）与写回分支必须同处一文件——拆开就要把「这次登录是不是重登、目标是谁」跨文件传递，而这份上下文一旦传丢，最坏结果是「重登失败后回退成新增一条账号」，正是 R13 T1.4 要防的事故。R13 T1.4 加 `oauth_start_relogin` / `validate_relogin_target` 与写回分支后 399→529（错误文案里的档位标签同时收敛到 `WbVariant::label`，两处 match 合成一份）。 | 下一轮把「轮询状态的读写与过期清理」抽到 `oauth/state.rs`（纯内存状态机、不碰 HTTP），`begin_login` / `oauth_poll` 两个入口留在本文件；写回分支保持原位（它是两个入口唯一的差别）。 |
| `crates/wb-shift-core/src/modules/refresh.rs` | 9752 | 认证刷新 | 失败分级、标记自愈、单飞与退避共用同一份账号库读写与 `accounts.json` 语义；拆开会让「写标记」与「清标记」读到不同版本。T01 加入 live 认证文件的 adopt / skip 判定（`decide_live_action`），它必须在 `credentials.lock` 内与抢锁、重读、写回同处一个临界区，与刷新主路径分开就会把「锁外读到的旧新鲜度」放回来。保活调度已抽到 `refresh/keepalive.rs`，政策、分片与逾期判定集中在 `refresh/keepalive/policy.rs`，轮次把同一个 `now` 传给策略。现有刷新与保活的沙箱测试仍共用本文件里的凭据夹具。R13（T1，issue #202 家族）加入「成功 = 新凭据已落盘」的有界重试（`persist_account_bounded`）、写回前的凭据代次核对（`credential_fingerprint` / `persist_refresh_result`）、进程内待落盘凭据（`PENDING_CREDENTIALS`）与 `code == -1` 的本地对账（`reconcile_transport_unknown`）：四者共享同一个临界区与同一份「哪一代凭据」的判断，与主路径分开就会出现两份代次口径。R13 的 QA 复核又在此文件补了 2 条 `PENDING_CREDENTIALS` 生命周期用例（不跨重登生效、20 次失败后仍只有 1 条）；随后测试卫生轮在「故意不删缓存」的两条路径（`LiveAction::Adopt`、缺 RT 按吊销）补写了为什么不能删的注释，并新增 1 条「删号清缓存」用例——三处都只是注释与用例，刷新主路径逻辑未动。Q23/Q24（2026-12-05）加入客户端激活态判定（`active_client`，自动续期一律跳过）与「已确认吊销」的确定性判定（`is_deterministic_relogin`：吊销前缀 + 缺少 refresh token），两者都必须和刷新主路径、保活结论、复核闸门、401 重试链共用同一个判据入口，拆文件会让「跳过」与「刷新」读到不同的账号快照。Q1/Q6/Q20 在本文件只留两处痕：① 抖动调用点改传 `cfg`（区间来自配置，见 `keepalive/policy.rs`）；② 新增一条集成用例「跨进程状态文件挡住重复轮次 → 坏文件降级后照常扫描」，轮次逻辑本身在 `refresh/keepalive/`。 | R13 续：新增 `try_adopt_live_only`（每轮保活先跑的零请求 live 对账）与 `live_rotated_since`（只读证据），两者都必须与刷新主路径共用同一份 live 解析口径与 `credentials.lock` 顺序。下一轮把 `verify_*` 复核调度抽到 `refresh/verify.rs`；adopt 判定与刷新主路径保持同文件（同一把锁、同一个临界区）；进程内待落盘凭据与落盘重试可整体抽到 `refresh/persist.rs`（纯「写账号库」职责，不涉及判定）。 |
| `crates/wb-shift-core/src/modules/refresh/keepalive.rs` | 1063 | 保活轮次 | 逐账号轮次（`run_keepalive_cycle` / `run_keepalive_now` / `run_keepalive_cycle_at`）的取候选快照、跳过判据、抖动等待、跨进程状态读写、结论投影与「有请求才写 error.log」六件事共用同一份 `now` / `cfg` / `KeepaliveReport`：拆开会让「跳过原因」与「是否真的发过请求」各持一份计数，而 Q1（空轮不写日志）与 Q6（`recent_cycle` 整轮跳过）都建立在这一点上。Q1 把扫描间隔改成引用 `config::KEEPALIVE_SCAN_INTERVAL`（旧名 `KEEPALIVE_INTERVAL` 保留为同值别名，供 `refresh.rs` 的 `pub use` 过渡），Q6 加入 `KeepaliveState` 的读 → 判窗口 → 写盘三段，Q19 加入作用范围 `variant` 过滤（过滤发生在取快照时，计数口径只有一套）。 | 下一轮把 `KeepaliveReport` 与 `Conclusion` 的投影（`record` / `finish` / `legacy_result`）抽到 `keepalive/report.rs`；候选快照与轮次循环留在本文件（同一个 `now` 与同一份 cfg 是「判据一致」的前提）。 |
| `crates/wb-shift-core/src/modules/refresh/keepalive/policy.rs` | 951 | 保活策略（纯函数） | 阈值、分片、抖动、逾期分级四类**纯函数**共用同一份 `last_renewed_at` / `keepalive_account_threshold_ms` / `cfg` 读取约定，并且共用「寿命 25% 比例兜底」这一条：Q9 要求账号卡片、桌面托盘与续期判据对同一账号结论一致，三者一旦各算一次剩余时间就必然漂移（这是改造前误报的来源）。Q1 加入 `keepalive_only_when_due`（关掉闲置维度、只留到期维度）与 `overdue_from_expiry`（`Overdue` 结构，供 Q9 直接复用）；Q20 把账号间抖动从硬编码常量改成配置驱动（`keepalive_jitter_bounds`：两侧 clamp 0–10000、写反交换、`0/0` = 不等待）。测试约占四成，全部是可注入 `now` 的边界断言。 | 下一轮把抖动三件套（`jitter_delay_ms` / `keepalive_jitter_bounds` / `keepalive_wait`）抽到 `keepalive/jitter.rs`；阈值与分片留在本文件；`overdue_from_expiry` 必须留在这里（它是 Q9 的唯一入口，搬走会让卡片与托盘重新各持一份判据）。 |
| `crates/wb-shift-core/src/modules/refresh/keepalive/retry.rs` | 726 | 跨进程状态 | `keepalive-state.json` 的形状、原子写、损坏/缺失/高版本降级、重试条目上限与「上一轮刚跑过」的窗口判据是一个整体：窗口参照点（`startedAt` / `finishedAt` 取较早者，防长轮次白丢 tick）、上限淘汰顺序（`retryAt` 最早）、`LOCAL_LAST_FINISHED_AT` 的「本进程放行」互相依赖，拆开就会出现两套时间口径。文件**不是事实源**：任何读取失败都降级为空状态照常扫描。测试约占六成：窗口边界（11:59 / 12:00）、长轮次、时钟领先、文件缺失/半截 JSON/非对象/高版本、200 条裁剪、`retryAt` 闸门、`renewedAt` 失效、删号清理。 | 长期保留。真要拆时把窗口判据（`cycle_is_recent` / `recent_cycle_window_ms` / `scan_interval_ms`）留在这里，「重试表 + 上限淘汰」抽到 `keepalive/retry/ledger.rs`。 |
| `crates/wb-shift-core/src/modules/config/configs/bundle.rs` | 1168 | 设置包 | 导出/导入四份配置的白名单、整体拒绝语义、导入前备份与「键名 → 文件」映射共用一份 `SETTINGS_BUNDLE_KEYS`；拆开会让白名单与写入路径各持一份，出现「校验过的键」与「写下去的键」不一致。0.7.5 起 `pick_config` 只按白名单**构造**输出对象（不再「在默认值对象上覆盖」）：保活政策版本这类内部字段一旦被导出，导入侧会当成未知字段整包拒掉，而把它们加进白名单又会让老设置包「缺字段」。同一轮把包版本提到 2：`checkin.keepalive_days` 的 `0` 从「每轮全量轮换」变成「关闭后台保活」，导入按包版本（1 / 2）迁移，判据与读配置路径共用 `rewrite_legacy_keepalive_days`，且**迁移边界是独立常量** `KEEPALIVE_BUNDLE_SEMANTICS_VERSION`（不与「包形状版本」`SETTINGS_BUNDLE_VERSION` 混用：将来形状版本涨到 3 时，v2 包里的 `0` 仍是显式关闭）；三个版本迁移用例与既有拒绝用例共用同一套 `temp_paths` / `checkin_payload` 夹具，测试约占四成半；旧设置包缺少新增闲置阈值时默认为 72 小时。Q1/Q20 把四个 checkin 字段（`keepalive_shard_days` / `keepalive_only_when_due` / `keepalive_jitter_min_ms` / `keepalive_jitter_max_ms`）登记进 `CHECKIN` 白名单，并在 `field_is_optional` 里给「老包缺字段」开豁免口子：不豁免会让所有存量设置包导入失败，豁免后缺字段按出厂值补齐（出厂值与改造前行为等价），因此包版本仍保持 2。 | 配置项增加时先抽「键表 + 校验」，读写流程留在本文件；`ACCEPTED_BUNDLE_VERSIONS` 再增长时把「版本 = 迁移动作」抽成表驱动的 `bundle/migrate.rs`。 |
| `crates/wb-shift-server/src/api/dto.rs` | 894 | 请求体 DTO | 宿主层所有 `#[serde(rename_all = "camelCase")]` 请求体集中在一处，字段名必须与 Tauri command 参数逐字一致（`check-api-contract.mjs` 逐条比对）；按域拆文件会让「一份 DTO 一个文件」，但契约校验要与命令表整表对照，拆开反而要维护映射。issue #58 新增两个旧版导入请求体（`LegacyLinkImportScopeRequest` / `LegacyLinkImportApplyRequest`）后 604→625；issue #61 给 `SwitchRequest` 加可选 `archiveClaimed`（缺省 / `null` / `false` 都等于不改目标账号会话状态）后 625→631；issue #59 再加 `PreviewSessionCopyRequest` 与 `CopySessionsRequest` 的可选 `migrateSessionIds` 后 631→650。R13 又把 `oauth/start` 的请求体从 `VariantRequest` 换成 `OAuthStartRequest`（原有 `variant` + 新增可选 `reloginAccountId`，支持原位重登）后 650→665，`import-local` 仍用 `VariantRequest`。Q25 给 `ImportAccountsRequest` 加可选 `skipProbe`（缺省 = 探活，`true` = 离线导入）后 665→671。Q19 新增 `KeepaliveRunRequest { variant: Option<String> }`（缺省 / 空串 = 全量，与 Tauri 命令 `run_keepalive_now` 的 `variant: Option<String>` 逐字一致；handler 用 `Option<Json<..>>` 兼容「改造前无请求体」的老调用方）后 671→684。五处都是「加一个请求体 / 加一个字段」，与别名和默认值的既有写法逐字对齐才不会被 `check-api-contract.mjs` 判为不同源。 | 域继续增多时按业务域拆 `dto/{settings,sessions,accounts}.rs`，`mod.rs` 只做重导出。 |
| `crates/wb-shift-core/src/modules/session/sync/preview.rs` | 1212 | 同步预览 | 判定、指纹缓存、预览凭据绑定三者共享同一份内容身份（`ContentStamp`），拆开会让缓存键与判定前提分叉。R13 给三个 `too_many_arguments` 出口（`live_preview_binding` / `fingerprint_preview_binding` / `build_binding`）补写第 9 节四项登记注释，1144→1207 全是注释，无逻辑改动。 R13 重构轮（p12）已按「后续计划」收口：`live_preview_binding` / `fingerprint_preview_binding` / `build_binding` 三处统一接受 `PreviewInput<'_, T>`（含 `Side<'a, T>` 二元组，`T` 取 `ContentState` 或 `FingerprintedContent`），三条 `too_many_arguments` 豁免随之删除，「指纹口径与正文口径逐位同形」由两份手写签名变成同一个泛型签名（1207 → 1201）。 本轮复核修复：≥64 MB 的成员探测改走流式摘要（预览不再整份读正文），净增至 1212。 | 下一轮把 `PreviewDecision*` 缓存段抽到 `preview/cache.rs`；`Side` / `PreviewInput` 留在本文件（判定与凭据绑定共用同一份现场，拆开会让两条路各持一份）。 |
| `crates/wb-shift-core/src/modules/session_link/content.rs` | 2396 | 正文解析 | 严格校验、容错修复、指纹与摘要必须读同一份规范化后的记录序列，拆开会让「预览的摘要」与「执行的正文」不是同一份。本轮加入「比较口径」`comparable_line_digests`（把复制/同步写目标时的末条归一签名折算成确定性形式），它必须与存储口径（`line_digests`/`total_digest`）在读同一行的同一个循环里算出，两套口径分开维护正是不拆的理由。Q1 又加入 ≥64 MB 的流式摘要（`StreamAccumulator` / `stream_line_facts` / `stream_digests_masking` / `hash_file_stream` / `hash_file_prefix`）：它必须与整读路径给出逐位相同的行摘要、总摘要与行数，否则大文件同步会在预览与执行之间分叉。ISS-01 去大文件短路（写路径必须无条件整份读取）+ 新增 `inspect_stream_source` / `normalize_line_incomplete` 流式两遍辅助，净增至 2366。 本轮复核：新增 is_streamed_large 统一分流口径、指纹长度取内容戳真实字节数、非法 UTF-8 报行号，净增至 2396。 | 下一轮把指纹/缓存段抽到 `content/fingerprint.rs`；流式累加器抽到 `content/stream.rs`，整读与比较口径留在本文件。 |
| `crates/wb-shift-core/src/modules/session_link/content_repair.rs` | 563 | 正文容错修复 | 「粘连拆行 / 末行截断 / NUL 填充 / 跨行合并 / 显式跳过」五类判据共用同一份切行与流式解析逻辑（`split_parts` / `classify_*` / `try_rejoin`），它们必须对「同一行算不算可修」给出同一答案；拆开会让修复策略出现第二份口径。 | R8 起按「无损（合并 / 拆行 / 剥 NUL）」与「有损（末行截断 / 跳过）」分组注释；再增长时按这两组拆子模块。 |
| `crates/wb-shift-core/src/modules/session_link/tests/content.rs` | 587 | 测试 | 正文主题测试分组（校验/修复/指纹/缓存）。 | 测试文件继续膨胀时按用例主题再拆。 |
| `src/pages/credit-stats/data.ts` | 701 | 纯逻辑 | 档位过滤、客户端筛选（明细重算）、账本形状转换三套口径都在这里收敛，页面只调用；拆开会让同一口径出现多份实现。 | 下一轮把账本转换抽到 credit-stats/ledger-view.ts。 |
| `src/pages/credit-stats/index.tsx` | 1123 | 页面编排 | 范围/档位/客户端三个筛选维度与导出、渐进刷新共享同一份 stats 快照；拆成子组件要跨文件传递 8 个以上状态。失败动作从 `officialUsage.errors[]` 的档位派生（数据通道：桌面端取数失败也是正常 resolve，`catch` 不执行），文案仍走 `asError()`。本轮补「档位 / 客户端筛选 / 折叠区展开状态」的持久化偏好（`PersistedPreferenceOptions` 与各自的 `parse` 校验，含折叠区只认三个已知区块），并新增 `src/pages/credit-stats/memory.test.ts`；客户端的**取值解析与派生**（`resolveClientView` / `parseClientViewPreference`）与折叠列表净化（`parseSectionList` / `sanitizeSectionList`）抽到 `src/pages/credit-stats/view-preferences.ts`：这几条是「派生展示值绝不写存储」的唯一口径，必须能在 node 环境单测。「当前数据更新于」的三级时间口径同样抽到 `src/pages/credit-stats/updated-at.ts`（主来源 = 官方采集 / 账号余额最近一次成功采集取较晚者，两者都缺才回退投影时刻 `generatedAt`，非法值一律当缺失），页面只做接线，不在 JSX 里拼优先级。本轮另加「静默轮询后要认账」：账号侧采集会写后端快照，而 `stores/accounts.ts` 只在 `force && !silent` 失效统计缓存，静默轮询不失效，于是 `load(false)` 命中旧缓存；页面用**独立快照** `statsAsOfRef`（每个 `setStats` 写入点同步推进，命中缓存时取 `readCreditStatisticsCacheAt()`）与 `creditUpdatedAtMap` 比较，命中则失效缓存后 `load(false)` 重新投影。判据 `shouldReprojectForAccountRefresh` / `latestAccountCreditAt` 在 `updated-at.ts`；**基线刻意不用 `resolveUpdatedAt` 的返回值**——它已含账号侧时间，拿它比是自比较、恒为 false（PR #67 实证）。页头小字折叠：静态口径、月份退化说明与三段取数耗时收进 `src/components/info-hint.tsx` 的 `InfoHint` 浮层，页面只留一行动态口径 + 图标入口（1093 → 1123 行，纯呈现改动）。 | 下一轮把 header（三个筛选 + 导出）抽到 credit-stats/header.tsx，档位偏好常量随 header 迁走（客户端的已不在本文件）。 |
| `crates/wb-shift-core/src/modules/credits/http.rs` | 614 | HTTP 请求编排 | 本文件共用 endpoint 回落、鉴权刷新和单账号一次 401 重试；拆开会让并行资源请求各持一份刷新守卫。影响是重复轮换可能使本地 RT 过期，且响应阶段审计不一致。另含切号前探活请求构造 `probe_request`（与积分 summary 同端点、同一套鉴权头，只构造不发送）。下次增加第四类资源端点或改路径回落时，将 endpoint runners 拆到 `credits/endpoints.rs`，共享鉴权和一次刷新守卫留在本文件。四项豁免说明见文件头。 | 下次新增资源端点或更改回落策略时执行拆分并补端到端路径测试。 |
| `crates/wb-shift-core/src/modules/credits/resources.rs` | 641 | 资源解析与投影 | 个人版资源包与企业配额共用同一套取值与时间戳解析（`first_number` / `first_value` / `parse_timestamp_ms`）以及 `credit_result` 投影：企业配额以单条资源呈现，必须与个人版保持同一份字段口径（如 `expireAt` 纯日期按 23:59:59），拆开会出现第二份口径。为资源包补充可选 `startAt`（`parse_timestamp_at` + `resolve_start_at`，按 `CycleStartTime → DeductionStartTime → CreateTime` 取值，纯日期按本地零点）后越过阈值；该次只做积分明细筛选，不在收尾里搬迁文件。本次新增 `credit_failure_result`（把上游 `failureKind` / `httpStatus` 透传给前端，供错误条给下一步动作），只是同一份投影的失败分支，仍不建议单独搬迁。 | 下次改企业配额时把 `parse_enterprise_usage` / `enterprise_credit_result` / `enterprise_id_from_accounts` / `credit_error_result` 与 `EnterpriseUsage` 抽到 `credits/enterprise.rs`，共用取值与时间戳解析留在本文件。 |

| `src/pages/accounts/renewal-ownership.ts` | 601 | 续期所有权读模型 | 账号页横幅、账号卡徽标与工具栏门控共用同一份 owner 计数与 `renewalActionQueue` 的 actionable：ISS-03 在 `renewalBannerModel` 内按 `migration` / `clientHeld` / `actionable` 分流标题与正文，这三种计数如果拆到另一个文件，就会和 `cardRenewalBadge` / `variantRenewalGate` 各持一份「谁需要动手」的判定；本次净增 74 行越过阈值。ISS-03 补丁再加「`blocked > 0` 兜底（`handoff_pending` 不得落进就绪）」与「队列为空时正文不再指路」两段，净增 21 行。2026-12-22 顶部续期条按当前档位计数（`renewalBannerModel` 收 `variant`，旧后端无 `variant` 时退回全档位），净增 19 行。 | 下一轮把 `renewalBannerModel`（含 `RenewalBannerModel` 类型）整体抽到 `accounts/renewal-banner-model.ts`，本文件只留 `cardRenewalBadge` / `renewalActionQueue` / `variantRenewalGate`，可回落到 500 行内；搬的时候既有 banner 用例一起搬。 |
| `src/pages/accounts/renewal-ownership.test.ts` | 585 | 测试 | 账号卡徽标与恢复动作的逐状态用例（owner 六态 / holder 维度 / 安全交接与可切回 / 手工动作队列）共用同一套 `entry()` 夹具；新增 `holder=codebuddy_ide` 不给「尝试安全交接」的用例与既有 owner 用例同文件，避免两处口径漂移。 | 超过 ~700 行时按「owner 状态」「handoff 可交接性」「队列与门控」三组拆文件。 |
| `crates/wb-shift-core/src/modules/credit_ledger/mod.rs` | 573 | 本地账本 | 建表/去重写入/官方修正回写/日-模型-客户端-账号四组聚合/降级策略共用同一份 schema 与 SQL，拆开会让「账本口径」出现多份定义。 | 下一轮把只读聚合抽到 `credit_ledger/query.rs`，写入与 schema 留在 `mod.rs`。 |
| `src/components/client-switch-account-dialog.tsx` | 553 | 客户端切号弹窗（VS Code / CodeBuddy IDE 共用） | 两个客户端同形：关联会话 / 复制会话两个 tab、底部摘要与结果反馈一致，差异集中在 precheck 预检、登录页引导按钮、数据源与切换命令分流；弹窗状态（busy / error / loginPreparing / 未同步守卫 / 大文件确认）与预检按钮必须同文件，拆开会让「预检拦截文案」与「确认按钮禁用/引导」口径漂移。 | 后续把「登录页引导 + 预检告警」抽成独立 `client-switch-login-guard.tsx`，本文件只留 tab 与提交编排。 |

> 该表由 `node scripts/check-structure.mjs` **双向校验**：未登记的 >500 行文件、行数与实际不符、
> 已缩小到 500 行以内但条目未删，都会让 CI 失败。新增文件必须先拆分，或按同一格式登记理由与计划。

### 已知 lint 抑制（类级登记，2026-11）

`#[allow(unused_imports)]` 从 **180 降到 91**（2026-11-16 第一轮按模块清理，已清零 89 处）。

第一轮已清零的模块（每个都通过 `cargo check --all-targets` + 模块单测）：
`auth_file`、`account`、`travel`、`official_usage`、`rotate`、`rate_limit_hook`、
`export_import`、`credit_usage`、`switch`、`vscode_session_link`、
`codebuddy_ide_session`、`codebuddy_ide_session_sync`。

剩余 91 处按成因分三类：

| 类别 | 数量 | 为什么不能直接删 |
| --- | ---: | --- |
| 测试可见性（`use super::*` + `include!`） | 22 | 删 allow 后 lib 目标报未使用，但测试目标靠它取符号 |
| `pub(crate) use` 重导出 | 17 | 同样只被测试通过 `use super::*` 使用 |
| 兄弟模块互引 / 平台 cfg | 52 | `copy ↔ paths`、`status ↔ switch` 这类环，且部分符号只在 macOS / Linux 分支使用 |

- **理由**：模块按职责拆分后，子文件用 glob 复用兄弟模块符号；测试模块再通过
  `use super::*` 复用这些导入。部分符号只在 `cfg(target_os = ...)` 分支使用，
  在 Windows 上不可见，单一开发机无法验证删除后的跨平台影响。
- **影响**：可能掩盖真正的冗余导入（第一轮已清掉 89 处）；不影响运行时代码与产物。
- **后续计划**：按模块继续（下一批：`limits`、`session`、`config`、`vscode_session`、
  `codebuddy_cn_ide`、`codebuddy_ide`、`jetbrains`、`vscode_ext`、`session_backup`、
  `vscode_cn_inject`）。每个模块的验收标准：`cargo check --all-targets` 无 warning、
  该模块单测通过、该模块 allow 归零；清完一批下调 `check-structure.mjs` 的基线，
  归零后删除本条登记。
- **登记位置**：本条 + `scripts/check-structure.mjs` 的 `ALLOW_UNUSED_IMPORTS_BASELINE`
  （棘轮：新增即失败）。

### 下一轮候选（已识别，未在本轮执行）

- 未迁移的 `Json<Value>` handler 见 `scripts/api-contract-baseline.json`：客户端切号 8 个（共用
  `copySessions` / `syncSelections` 嵌套类型）、签到 2 个、只读统计 1 个、通知 1 个、token 刷新 1 个、
  配置保存 5 个（配置 schema 在 core）。迁移顺序建议：客户端切号 → 签到 → 只读查询；每迁完一个就从
  baseline 删掉对应条目（脚本会拒绝过期登记）。
- `preview helper` 共享：`session/sync/preview.rs` 与 `vscode_session_sync/preview.rs` 的 4 个 helper 逐字相同、`live_preview_binding` 仅差 archive 字段；需要允许调整 `session_link::preview` 可见性并清理 `session/mod.rs` 导入面后一次完成，完成后必须跑同步凭据相关测试。
- `session/tests`、`limits/tests`、`config/tests`、`companion-core/tests` 继续膨胀时按用例主题再拆。
- `process/macos.rs` 等平台文件在 macOS CI 稳定后按平台职责再拆。
## 构建与发布入口

| 入口 | 命令 | 产物 |
| --- | --- | --- |
| 前端开发 | `pnpm run dev` | Vite dev server（浏览器预览，配合 WebUI） |
| 桌面开发 | `pnpm run tauri dev`（`beforeDevCommand: pnpm run dev:desktop`） | 桌面 App + 嵌入悬浮窗资源 |
| 前端生产构建 | `pnpm run build` | `dist/`（Tauri 与 WebUI 共用） |
| 桌面打包 | `pnpm run tauri build`（`beforeBuildCommand: pnpm run build:desktop`） | 安装包；签名更新包 |
| WebUI / npm 包 | `cargo build -p wb-shift-server --release` | `workbuddy-shift` 二进制，由 `npm/` 平台分包分发 |
| 公开演示 | `pnpm run build:demo` | GitHub Pages 静态站点（`dist/`） |
| 悬浮窗资源 | `node scripts/build-companion.mjs dev\|build\|demo-dev\|demo-build\|clean` | `public/companion/`、`src-tauri/binaries/` |

### 为什么 `crates/wb-shift-server/build.rs` 存在

`api/static_assets.rs` 用 `#[derive(RustEmbed)] #[folder = "../../dist/"]` 把前端产物**编译期**
嵌进二进制，而 `dist/` 不在 cargo 的输入里（cargo 只看本 crate 的源码与依赖）。于是这条链会
静默带出旧前端：`pnpm run build` 之后直接 `cargo build -p wb-shift-server`，cargo 判定「无需
重编」，内嵌的还是上一版 `dist/`——单文件分发形态下前端就在二进制里，后果是发出去的包带着
上一版界面，且**没有任何编译告警**（2026-12-03 实测踩到，当时要靠 `touch
src/api/static_assets.rs` 强制重编）。

`build.rs` 只做一件事：`cargo:rerun-if-changed=../../dist`。目录级依赖，`dist/` 下任何增删改
都让本 crate 重编；`dist/` 缺失时（CI 的 rust-tests / msrv job 会先建空目录）只是退化成
「始终重编」，不报错。**不要**改成按文件列表声明：RustEmbed 收集的是整棵目录，漏一个文件
就退回上面那条静默链路。

Tauri 配置在 [`src-tauri/tauri.conf.json`](../src-tauri/tauri.conf.json)：`frontendDist` 指向
`../dist`，`externalBin` 打包 `companion-runtime`，更新公钥与 release 端点也在那里。

### CI

| workflow | 触发 | 内容 |
| --- | --- | --- |
| `.github/workflows/test.yml` | push / PR / 手动 | 三平台 `cargo test -p wb-shift-core` + `companion-core/runtime` 测试 + Linux/Windows clippy（Linux 含 companion-core/runtime）；macOS lint job（`pnpm install --frozen-lockfile` + `pnpm run build`、`cargo fmt --all`、clippy 含 companion 三 crate、server / desktop / companion-desktop 测试、companion-ui typecheck + build:embed、6 个仓库检查脚本 versions / command-routes / api-contract / rust-locks / structure / companion-contract）；前端 `pnpm run lint` + `pnpm run typecheck` + `pnpm test`；msrv job（`cargo +1.95 check` 四个非 Tauri crate） |
| `.github/workflows/build.yml` | `v*` tag / 手动 | 四平台桌面矩阵 + `npm-linux-arm64` job（arm64 runner 原生编译 CLI，不参与桌面发布）：前端构建、server 二进制、npm 平台分包与主包发布、GitHub Packages scoped 镜像（`publish-github-packages` job，备用渠道）、桌面安装包、更新清单、GitHub Release |
| `.github/workflows/github-packages.yml` | 手动（输入 `version`） | 回填：把 npmjs 上已发布的版本镜像到 GitHub Packages（脚本幂等，已存在则跳过） |
| `.github/workflows/pages.yml` | push `main` / 手动 | `pnpm run build:demo` → GitHub Pages |
| `.github/workflows/release-smoke.yml` | `release` published / 手动（`tag` + `dry_run`） | **发版后验收**，与发版流程解耦（不产出发布物、不改源码 / tag、失败不阻断发布）：`preflight`（tag↔版本一致性 + Release 正式版 + 必需资产 + 上一版 tag + `isLatest` + GHCR manifests，`scripts/smoke/preflight.py`）→ 5 个并行验收 job（Windows 真·应用内升级 / macOS `/Applications` 覆盖 / Linux deb + AppImage / npm 全局升级 / docker run+healthy，结果各写一份同构 JSON）→ `triage`（`classify.py` 归类 A–J → `dispose.py` 次数受限的处置 ≤3 → `render-conclusion.py --matrix` → `update-release-note.sh` 写回 Release 正文标记区块 → `issue.sh` 开 issue）。7 个 job 全部已接线；`triage` 的 `if` 是 `always()`，业务步骤要求 `preflight` 通过 |

发版细节与签名密钥位置见 [DEVELOPMENT.md](DEVELOPMENT.md)。

### 发版后验收的隐藏启动参数（`--smoke-self-update`，**仅 CI 使用**）

`release-smoke.yml` 的 Windows 格要验「0.2.4 的用户点更新 → 下载 → 签名校验 → 安装 → 0.2.5」
这条真实链路，桌面壳没有对应入口，因此 `src-tauri/src/update_service/smoke.rs` 提供了一个
**隐藏参数**，走真实的 `update_service` 链路（`check` → `start_download` → 轮询到
`ReadyToRestart` → `restart`），过程写进 JSON Lines 供 CI 断言。**它不进任何用户文档**
（桌面端没有 `--help`，也不写 `README.md` / `docs/cli.md` / `FAQ.md`），只在本节登记。

- **三重闸门**（任一不满足即在产生任何副作用之前 `return`，默认启动零行为变化）：
  ① `std::env::args()` 中存在**整参相等**的 `--smoke-self-update`（禁止子串匹配，与
  `tray::is_silent_startup` 同口径，`--smoke-self-update-x` 不触发）；② `WB_SHIFT_SMOKE_SELF_UPDATE=1`；
  ③ 非截图演示模式（`WB_SHIFT_SCREENSHOT_DEMO`）。
- **日志**：`WB_SHIFT_SMOKE_LOG` 优先，否则 `<store_dir>/smoke-self-update.jsonl`；JSONL 一行一个
  对象，字段 `ts / seq / phase / version / currentVersion / url / error / detail / pid`，每行 flush。
- **`phase` 词表（固定，新增必须同步 `scripts/smoke/assert-update-log.py` 与本表）**：
  `start` · `check` · `check_ok` · `up_to_date` · `download_start` · `download_progress` ·
  `download_done` · `install_start` · `install_ok` · `relaunch` · `done` · `error` · `abort`。
- **退出码**：`0` 走完 / `10` 已是最新 / `11` 检查失败 / `12` 下载或签名失败 / `13` 安装失败 /
  `14` 环境不可用（日志不可写）/ `20` 平台不支持。CI **不用退出码判通过**（Windows 上 NSIS 会让
  进程以不确定码退出），只用它做失败归类。
- **不写持久化状态**：不读写 `github_config.json` 的开关、不落「已升级」标记、不注册到 autostart
  参数；唯一的落盘是那份追加式日志。重启后的新进程若发现日志已有 `install_ok` / `done` 就跳过
  （否则继承的参数与环境变量会让它重复跑一遍、污染 CI 的序列断言）。

