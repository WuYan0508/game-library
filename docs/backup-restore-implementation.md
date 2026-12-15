# GameLibrary 自动备份与恢复实施文档（最终版）

> 适用基线：GameLibrary **2.4.0**；建议版本：**v2.5**（版本号变更前需用户确认）
> 本版为最终版：已并入评审意见 —— 快照 API 选型（`VACUUM INTO` 优先）、连接可关闭改造、设置归类、活动会话互斥、恢复前备份不参与轮换、调度判定规则统一。
> 与《导出与导入实施文档》（`docs/export-import-implementation.md`）的关系：本文档做**本机灾难恢复**，导出/导入做**跨机器迁移**，二者独立、不互相替代。建议先交付本文档，再交付导出/导入。
> 以实施时仓库真实代码为准。本文件可直接交给编程 Agent。

---

## 1. 目标与现状

项目使用 Tauri 2、React、TypeScript、Rust、rusqlite 和 SQLite。前端通过 `gameApi.ts` 调用后端命令。当前已核实的真实情况：

- 数据库文件为 `game_library.db`（`src-tauri/src/lib.rs` 的 `DB_FILE_NAME`），位于 Tauri `app_data_dir()`；封面 `covers/`、图标 `icons/` 同目录；日志位于独立的 `app_log_dir()`。
- 数据库访问封装在 `database/`：`Db { conn: Arc<Mutex<Connection>> }`，经 `with_conn` / `with_tx` 取锁（`src-tauri/src/database/mod.rs`）。
- 连接初始化启用 WAL、`foreign_keys = ON`、`busy_timeout`（`database/mod.rs::configure`）。
- **`rusqlite` 目前只启用 `bundled` feature**（`src-tauri/Cargo.toml`），Online Backup API 所在的 `backup` 模块由 `backup` feature 门控，当前不可直接用。
- `SessionManager` 持有 `db: Db` 克隆并在后台线程写会话心跳（`src-tauri/src/tracker/session.rs`）。
- 设置分散在三处：`app_data_dir/settings.json`（关闭按钮行为，`commands/tray_settings.rs`，启动时读入内存 `CloseBehavior`）；数据库 `settings` 表（迁移 0001 创建，**当前无代码读写**）；WebView localStorage（外观、通透模式、手柄开关、排序偏好）。
- 当前没有自动备份。

本阶段实现：

- 每日自动备份（应用运行时调度；关闭期间错过的任务在下次启动补做）。
- 默认保留 14 份成功备份，可选 7 / 14 / 30 份。
- 手动立即备份。
- 数据库完整性检查、资源清单与校验。
- 备份列表、详情、删除。
- 指定备份恢复；恢复前自动备份当前数据。
- 恢复失败回滚，且不影响现有游戏管理、启动和计时功能。

不实现云备份、账号同步、跨设备迁移包，也不备份游戏安装文件。

## 2. 不可违反的工程约束

1. 先审计当前代码和真实目录结构，不得按文档猜测文件路径或 API。
2. 不重写数据库层、游戏 CRUD、启动器、计时器、SessionManager、统计模块。
3. 前端只通过现有 `gameApi.ts` 调用 Tauri 命令。
4. 数据库访问遵循现有 `database/` 抽象，不另建一套业务数据库访问体系。
5. **WAL 模式下不得仅复制主 `.db` 文件作为可靠备份。** 使用 SQLite 支持的一致性快照方案（见 §5.1 选型），不得复制裸文件。
6. 只备份应用自管的数据库及封面、图标等资源；绝不复制、移动或修改原始游戏文件。
7. 恢复覆盖前必须先生成当前状态安全备份。
8. 自动备份失败不得阻止应用启动或日常使用。
9. 路径通过 Tauri API 获取，不硬编码 `%APPDATA%`。
10. 不在日志中记录数据库内容或不必要的个人信息。
11. **快照 API 不假设可用**：默认方案为 `VACUUM INTO`（需 bundled SQLite ≥ 3.27，阶段 A 打印版本确认）；若必须改用 Online Backup API，先在 `Cargo.toml` 为 `rusqlite` 增加 `backup` feature，并在阶段 B 实测 WAL 并发一致性。
12. **当前连接不可关闭**：`Arc<Mutex<Connection>>` 没有「已关闭」状态，Windows 下被打开的文件不能重命名或替换。恢复前必须对 `Db` 做最小改造（如 `Option<Connection>`，以阶段 A 论证为准）；关闭态调用一律返回 `DatabaseError`，不得 panic。
13. **恢复与活动会话互斥**：存在活动会话时拒绝恢复，不得在计时/心跳写入期间切换数据库。
14. **恢复前自动备份不参与轮换**：`kind = "pre_restore"` 的备份不计入 7 / 14 / 30 份保留，也不被自动清理。
15. **界面设置不随恢复改变**：`settings.json` 与 localStorage 不备份、不恢复（见 §4.3）；恢复后关闭行为、主题、排序、手柄开关保持当前机器值。

## 3. 阶段 A：只读审计

只生成 `docs/backup-restore-audit.md`，不改代码。逐项检查并记录：

- **数据库与连接**：实际文件名和目录获取方式（`lib.rs` / `app_data_dir()`）；`Db` 结构、`with_conn` / `with_tx` / `lock` 的加锁与锁中毒处理；WAL、`foreign_keys`、`busy_timeout` 的实际配置（`database/mod.rs::configure`）。
- **快照 API**：打印 rusqlite bundled 的 `sqlite_version()`；确认 `VACUUM INTO` 可用性；确认 `backup` feature 当前未启用；给出选型结论与理由。
- **连接生命周期**：列出所有持有 `Db` 克隆的位置（Tauri State、`SessionManager`、命令内部），评估把 `Connection` 改为可关闭状态（`Option<Connection>`）的最小改动面，以及关闭态下各调用点的返回错误路径。
- **并发写入口**：心跳（约 10 秒）、结算事务、CRUD 命令、统计查询；备份持锁期间对心跳与启动的影响评估。
- **Windows 文件语义**：确认连接打开期间 `.db` 能否被替换（预期不能）；确认并记录 WAL 旁生文件 `game_library.db-wal` / `-shm` 的存在与清理时机。
- **schema 版本**：`rusqlite_migration` 记录的版本值（通常 `PRAGMA user_version`，2.4.0 应为 3 个迁移）；升级与降级规则。
- **资源目录**：`covers/`、`icons/` 的文件命名、引用来源（`games::all_asset_paths`）、路径规范化与回收（`cover_store::gc`）。
- **设置归类**：`settings.json` 实际键；`settings` 表是否确实无代码读写；localStorage 键清单（外观、通透、手柄开关、排序）。
- **活动会话与后台任务**：`SessionManager` 结构、会话表、`get_active_sessions`，以及恢复前必须协调的对象。
- **接入点**：Tauri 命令注册、设置页结构、应用启动生命周期（`setup` / `manage`）、前端刷新钩子与事件机制。

报告必须列出相关文件、职责、真实路径获取方式、并发策略、资源范围、风险和未确认事项。完成后等待人工确认。

## 4. 备份格式与目录

在现有 `app_data_dir()` 下建立独立 `backups/` 子目录；不得移动现有数据。每份备份先写入临时目录，校验通过后再原子重命名为正式目录。

### 4.1 结构

```text
app_data_dir/
  game_library.db
  covers/
  icons/
  settings.json                      ← 界面设置，不备份（§4.3）
  backups/
    2026-12-15T020000Z/              ← 自动 / 手动备份（参与轮换）
      game_library.db
      resources/covers/
      resources/icons/
      manifest.json
    pre-restore/
      2026-12-15T113000Z/            ← 恢复前安全备份（不参与轮换，§5.5）
        game_library.db
        resources/…
        manifest.json
```

- 正式目录名用 UTC 时间（`YYYY-MM-DDTHHmmssZ`），与数据库 UTC 存储一致。

### 4.2 `manifest.json`

包含：

- `format_version`、`app_version`
- `kind`：`auto` / `manual` / `pre_restore`
- `created_at`（UTC）
- `database_schema_version`
- `database_integrity`（必须为 `ok`）
- `foreign_key_check`（`ok` 或问题记录）
- `assets`：相对路径、大小、SHA-256
- `scope`：数据库 / 封面 / 图标
- `verified`：校验结果

字段需与真实迁移机制核对。Manifest 不得包含无关机器隐私（用户名、机器名、设备标识）。

### 4.3 备份内容与设置归类

| 内容 | 是否备份 / 恢复 | 说明 |
|---|---|---|
| `game_library.db` 快照 | 是 | 一致性快照，§5.1 |
| `covers/`、`icons/` 中被引用的资源 | 是 | 只复制数据库实际引用的文件 |
| `settings.json`（关闭按钮行为） | **否** | 避免与内存态 `CloseBehavior`（启动时读入 `RwLock`）不一致；恢复后保持当前设置 |
| WebView localStorage（外观 / 通透 / 手柄开关 / 排序） | **否** | 偏好回退为当前机器值 |
| 数据库 `settings` 表 | 随库一致 | 当前无代码读写，随库快照即可 |
| 日志、缓存、临时文件、游戏安装目录 | 否 | |

## 5. 备份流程

### 5.1 数据库快照

- **首选 `VACUUM INTO`**：在现有连接上、持 DB 锁执行；单语句产出一致性快照，不受 WAL 影响；产物为单文件（无 `-wal` / `-shm`）。要求：目标文件不存在；不在显式事务内执行。
- **备选**：为 `rusqlite` 启用 `backup` feature 后使用 Online Backup API（仅当阶段 A 证明 `VACUUM INTO` 不可用时切换，并在阶段 B 记录）。
- 快照后以只读连接打开该文件，执行 `PRAGMA integrity_check`（必须 `ok`）与 `PRAGMA foreign_key_check`（必须 0 行），结果写入 manifest；失败不得提交备份。
- 持锁时长评估：个人库数据量小（万级会话），预期毫秒到百毫秒级；备份期间心跳可能排队，但不得失败。

### 5.2 资源

- 只复制数据库实际引用且位于应用自管资源目录内的封面和图标。
- 检查路径规范化，拒绝绝对路径、`..` 路径穿越和目录逃逸。
- 缺失或无法复制的资源必须明确警告；默认将备份标为不完整且不可恢复。
- 不复制日志、缓存、临时文件或游戏安装目录。

### 5.3 提交

1. 创建临时备份目录。
2. 生成数据库一致性快照。
3. 复制资源并计算清单。
4. 写入 manifest。
5. 对数据库和资源执行校验。
6. 全部通过后原子提交目录。
7. 失败时清理临时目录，不将其显示为成功备份。

### 5.4 自动调度（判定规则统一）

- **唯一判定条件**：`上次成功备份的本地日期 ≠ 今天（本地）` → 需要备份。
- 启动后约 60 秒检查一次（延迟执行，不阻塞启动与首屏）；运行中每日本地 02:00 再检查同一条件。
- 上次成功时间持久化（文件位置阶段 A 确认）；失败不更新「上次成功」。
- 同一时刻只允许一个备份 / 恢复任务（进程内互斥锁）；恢复优先于自动备份。
- 自动备份失败只记录日志 / 提示，不阻断应用。

### 5.5 保留策略

- 默认 14 份，可选 7 / 14 / 30；只统计 `backups/` 第一层的 `auto` / `manual` 备份。
- 只清理已经验证成功的旧备份，且必须先完成并验证新备份再清理。
- `pre-restore/` 下的备份不计入轮换、不被自动清理，由用户在列表中手动删除。
- 清理失败记录警告，不影响新备份；不删除用户另行导出的文件。

## 6. 恢复流程

恢复属于高风险操作。**前置拒绝条件**（任一成立即拒绝，不触碰数据）：

- **存在活动会话** → 返回 `InvalidArgument`，message：「有游戏正在计时，请先停止计时后再恢复」。
- 备份 manifest、哈希、`integrity_check` 校验失败。
- 备份 `database_schema_version` **大于**当前（不支持未来版本）；**小于**当前时允许恢复，依赖现有 migration 升级，确认框须提示「将升级备份中的旧结构」。

步骤：

1. 用户选择备份（UI 仅展示状态为 verified 的备份）。
2. 后端重新校验 manifest、文件大小与 SHA-256、`integrity_check`、`foreign_key_check`、schema 版本；不信任 UI 缓存状态。
3. 展示恢复确认：备份时间、应用版本、大小、完整性结果、游戏 / 会话 / 资源数量；明确「将替换当前游戏库，主题与关闭行为等界面设置不受影响」。二次确认。
4. 用户确认。
5. 自动创建**恢复前安全备份**（`kind = "pre_restore"`，写入 `backups/pre-restore/<UTC>/`）并校验通过；失败则终止恢复。
6. 获取恢复锁：暂停自动备份调度，拒绝新的 `launch_game` 等写命令（返回明确错误）；因活动会话已拒绝，此时没有心跳写入。
7. 关闭数据库连接：`Db` 进入关闭态（drop 旧 `Connection`，释放文件句柄）；关闭态期间任何 `with_conn` / `with_tx` 返回 `DatabaseError`。
8. 处理当前文件：把当前 `game_library.db` 与 `covers/`、`icons/` 移入暂存区；**删除旧的 `game_library.db-wal` 与 `-shm`**（防止新库读到旧日志）。
9. 放置恢复内容：备份的 `game_library.db` 放入目标位置；按 manifest 将资源复制到 `covers/`、`icons/`（先写临时文件再重命名）。
10. 重新打开连接（走 `Db::open` 的迁移流程，把备份库升级到最新 schema），执行 `integrity_check` 与 `foreign_key_check`。
11. 全部成功：清理暂存区、释放恢复锁、发送前端刷新事件（库列表、统计、时间线重载），返回成功摘要。
12. 任一步骤失败：用步骤 5 的恢复前安全备份回滚数据库与资源，重新打开连接并校验，返回结构化错误，保留现场日志。
13. 释放恢复锁，退出恢复状态。

禁止事项（重申）：

- 禁止在连接仍持有文件句柄时覆盖 / 替换 `.db`；
- 禁止只恢复数据库却遗漏资源，或只恢复资源却遗漏数据库；
- 禁止未经 schema 检查恢复未来版本备份；
- 禁止恢复 `settings.json` 与 localStorage；
- 禁止在活动会话运行时恢复。

## 7. 后端命令建议

- `create_backup`（手动立即备份）
- `list_backups`（含 kind、时间、大小、版本、状态、校验摘要）
- `get_backup_details`
- `restore_backup`
- `delete_backup`
- `get_backup_settings` / `update_backup_settings`（自动开关、保留份数 7 / 14 / 30）
- `open_backup_dir`（可选，复用 `open_log_dir` 的模式）

返回结构化 DTO 和统一错误码（沿用现有 `AppErrorCode`：`InvalidArgument`、`NotFound`、`PermissionDenied`、`DatabaseError` 等，不新增枚举值）；不向前端暴露 Rust 内部错误。建议状态：`creating`、`verified`、`warning`、`failed`、`restoring`。
建议事件：`backup://changed`（列表 / 状态变化）、`data://restored`（前端全量重载）。

## 8. 前端设置页

在现有设置页增加「数据安全 / 备份与恢复」：

- 自动备份开关；保留份数 7 / 14 / 30；最近成功备份时间；下次检查说明（「每日 02:00 检查，启动后若当日未备份会补做」）。
- 「立即备份」按钮与进行中状态。
- 备份列表：时间、类型（自动 / 手动 / 恢复前）、大小、应用版本、状态、完整性；操作：检查、恢复、删除。
- 恢复二次确认：明确将替换当前库；提示有游戏正在计时会拒绝恢复；说明界面设置不受影响。
- 打开备份目录入口。
- 沿用现有 Dialog、Toast、错误映射、加载状态和手柄导航。

## 9. 测试要求

**单元测试：**

- manifest 序列化、格式版本拒绝。
- 7 / 14 / 30 保留策略；`pre_restore` 不参与轮换、不被自动清理。
- 只清理已验证成功备份。
- 路径穿越拦截。
- 资源大小 / 哈希校验。
- 状态转换。
- 调度判定：本地日期比较逻辑（同日不重复、跨日触发）。
- 恢复前置校验：未来 schema 拒绝、活动会话拒绝。

**集成测试：**

- WAL 模式下 `VACUUM INTO` 快照可打开且 `integrity_check = ok`。
- 备份期间并发写入下快照一致（含最近已提交事务）。
- `integrity_check` 失败不提交成功备份。
- 资源缺失、权限不足、磁盘空间不足、文件占用。
- 自动备份不会并发重复执行。
- 关闭连接后可替换 `.db`，且旧 `-wal` / `-shm` 被清理。
- 恢复前安全备份确实生成且不被轮换清理。
- 恢复后游戏、会话、统计、封面和图标一致。
- 恢复中途失败可回滚到恢复前状态。
- 恢复不改动 `settings.json` 与 localStorage。
- 旧 schema 兼容、新 schema 安全拒绝。

**回归：** 游戏 CRUD、启动、进程树计时、会话恢复、统计、时间线、封面图标、托盘、手柄、更新。

## 10. 分阶段实施

- **A 只读审计**：`docs/backup-restore-audit.md`，不改代码。
- **B 设计确认**：`docs/backup-restore-design.md`，确认快照 API（`VACUUM INTO` / `backup` feature）、`Db` 可关闭改造最小方案、目录与轮换、并发与回滚策略。
- **C 后端备份**：快照、资源复制、manifest、校验、保留策略、调度判定。
- **D 恢复能力**：schema 兼容、活动会话拒绝、恢复前备份、关闭 / 切换 / 重开、回滚。
- **E 前端与调度**：设置页 UI、手动备份、列表、自动调度接入。
- **F 回归与文档**：更新 README、architecture、project-overview、测试文档、更新日志；版本号（建议 v2.5，待确认）。

每阶段结束报告改动文件、测试命令、真实结果和未解决风险，等待确认再进入下一阶段。

## 11. 质量门禁与验收

运行项目现有门禁：`cargo fmt --check`、`cargo clippy --all-targets`、`cargo test`、`npx tsc --noEmit`、`npm run build`、`npm run tauri build`。

验收：

- 每日自动备份按规则执行，关闭期间错过后下次启动补做。
- 手动备份可创建并通过校验。
- 保留策略正确；恢复前备份不参与轮换。
- 恢复前必定备份当前状态。
- 存在活动会话时恢复被拒绝且不触碰数据。
- 恢复成功后数据库与资源一致，界面设置保持不变。
- 恢复失败可回滚；不支持的格式 / schema 安全拒绝。
- 不影响原始游戏文件及现有核心功能。报告不夸大测试覆盖。

## 12. Agent 首轮执行指令

**现在只执行阶段 A。** 只读审计并输出 `docs/backup-restore-audit.md`。不得编码、修改 schema、清理或移动用户数据。重点回答：

- rusqlite bundled 的 SQLite 版本，`VACUUM INTO` 与 `backup` feature 的可用性；
- 当前 `Db`（`Arc<Mutex<Connection>>`）如何最小改造为可关闭 / 重开；
- `SessionManager` 持有 `Db` 克隆的影响与活动会话的协调方式；
- WAL 旁生文件与 Windows 文件占用；
- 资源目录与设置三处（`settings.json`、`settings` 表、localStorage）的归类。

完成后等待人工确认。
