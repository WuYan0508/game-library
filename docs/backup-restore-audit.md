# GameLibrary · 备份与恢复 · 阶段 A 只读审计报告

> 基线：v2.4.0（已发布）；审计时间：2026-12-15。
> 本报告为只读审计产物，未改动任何代码与用户数据。所有结论均来自真实代码与真实目录核对。
> 结论先行：**`VACUUM INTO` 默认方案成立**（bundled SQLite 3.53.2 ≫ 3.27 要求）；**`Db` 最小改造为
> `Arc<Mutex<Option<Connection>>>`**，改造面集中在 `database/mod.rs` 一个文件；WAL 旁生文件
> 在真实目录中**实存且达 4 MB**，佐证约束 #5（不得裸复制）。

---

## 1. 数据库与连接

| 项 | 实测 |
|---|---|
| 数据库文件 | `game_library.db`，`lib.rs:37` 定义 `DB_FILE_NAME`，路径来自 `app_data_dir()`（`lib.rs:85` 拼接） |
| 连接封装 | `Db { conn: Arc<Mutex<Connection>> }`（`database/mod.rs`），`with_conn`（只读）、`with_tx`（事务）、`lock`（锁中毒时 `into_inner` 降级继续，不崩溃） |
| 连接参数 | `configure()`：WAL、`foreign_keys = ON`、`busy_timeout = 5s`（`database/mod.rs::configure`） |
| 迁移 | `rusqlite_migration 2.6.0`，迁移 0001~0003（0003 = origin 列 + started_at 索引），`run_migrations` 已含「库比程序新」前置防护（12-06 加入，见 §6） |
| 真实体量 | 主库 164 KB；**`-wal` 4.0 MB**；`-shm` 32 KB；icons/ 22 个文件共 1.44 MB；covers/ 0 个 |

## 2. 快照 API 选型

- 依赖现状：`rusqlite = { version = "0.40.2", features = ["bundled"] }`（`Cargo.toml:36`）—— **仅 bundled，`backup` feature 未启用** ✓ 与文档一致。
- bundled SQLite 版本：`libsqlite3-sys 0.38.2`，其 amalgamation `sqlite3.h` 定义 `SQLITE_VERSION = "3.53.2"`。
- 结论：**`VACUUM INTO` 可用**（要求 ≥ 3.27，3.53.2 远超），默认方案成立，无需启用 `backup` feature。
  - `VACUUM INTO` 在现有连接上执行、单语句一致性快照、产物单文件无 `-wal`/`-shm`，与 §5.1 的要求逐条吻合。
  - 遗留待阶段 B 实测：WAL + 并发心跳写入下快照的一致性表现，以及持锁时长实测（预期毫秒~百毫秒级）。
- `rusqlite_migration 2.6.0` 不受影响（快照文件由备份模块自行打开，不走迁移链；恢复时重开连接走 `Db::open` 迁移到最新）。

## 3. 连接生命周期与「可关闭」改造面

### 3.1 持有者清单（全部共享同一个 `Arc<Mutex<Connection>>`）

| 持有者 | 形式 | 用途 |
|---|---|---|
| Tauri managed state | `app.manage(db)`（`lib.rs:91`） | 所有命令经 `State<'_, Db>` 使用（covers / discovery / games / import / maintenance / sessions / stats 共 7 个命令文件） |
| `SessionManager.db` | `db: Db`（`tracker/session.rs:90`） | 会话写入与结算 |
| 追踪任务上下文 | `db: Db`（`session.rs:328`，`self.db.clone()`） | 后台线程每 ~10s 心跳写库 |

**关键事实**：所有持有者共享同一个 `Arc`，因此把内部改为可关闭状态后，**关闭效果自动传导到全部持有者**，无需逐个通知。

### 3.2 最小改造方案（推荐）

`database/mod.rs` 单文件改动：

```rust
pub struct Db { conn: Arc<Mutex<Option<Connection>>> }
```

- `with_conn` / `with_tx`：取锁后 `Some(conn)` 才执行；`None`（关闭态）返回 `AppError::database("数据库正在备份或恢复中，请稍后重试")`。
- 新增 `close(&self)` / `reopen(&self, path)`：置 `None` / 重开连接放回；恢复流程调用。
- 影响面核查：`SessionManager`、追踪上下文、7 个命令文件的调用点**签名不变**（仍拿 `&Connection`），零改动；测试构造（`open_in_memory`）不受影响。
- 约束 #12 达标：关闭态调用一律 `DatabaseError`，不 panic。

### 3.3 备选方案（不推荐）

独立 `Mutex<BackupState>` + 全局读写锁 —— 需要改动每个命令的取锁路径，违反约束 #2（不重写数据库层）。否决。

## 4. 并发写入口（备份持锁期间的影响评估）

| 入口 | 频率 | 备份持锁期间 |
|---|---|---|
| 心跳 `sessions::heartbeat` | ~10s/次 | 排队等待；单次心跳为单行 UPDATE，排队毫秒级，不会失败（busy_timeout 5s + 持锁预期百 ms 级） |
| 结算 `settle_and_accumulate` | 会话结束时一次 | 事务排队；与快照互斥由 DB 锁天然保证 |
| CRUD（games / import / covers / maintenance / reorder / 托盘设置） | 用户操作 | 排队 |
| 统计 / 时间线查询（`get_play_stats` / `list_sessions`） | 进入页面 | 只读，同样经 Mutex 排队 |

结论：`VACUUM INTO` 在 DB 锁内执行，天然与所有写入互斥；个人库体量（万级行、164 KB）下持锁时长可忽略。**不需要**为备份引入新的并发控制，复用现有 Mutex 即可。

## 5. Windows 文件语义与 WAL 旁生文件

- **旁生文件实存**：真实目录确认存在 `game_library.db-wal`（4.0 MB）与 `-shm`（32 KB）—— WAL 未 checkpoint 时主库反而偏小，**实锤约束 #5**：裸复制主库会丢失最多 4 MB 的已提交数据。
- **文件占用**：Windows 下连接打开期间 `.db` / `-wal` 无法重命名或替换（共享冲突）。恢复流程的「关闭连接 → 移动当前文件」顺序必须严格执行（§6 步骤 7-8）。
- **旁生文件清理时机**：SQLite 在**最后一个连接正常关闭**时删除 `-wal` / `-shm`（checkpoint 后）。恢复步骤 8 中若旧 `-wal` 仍存在，说明旧连接未干净关闭，必须显式删除（设计文档 §6 步骤 8 已覆盖）。
- 快照产物（`VACUUM INTO`）为独立单文件，无旁生文件，可直接校验与复制。

## 6. schema 版本与升级/降级规则

- 当前 `PRAGMA user_version = 3`（实测），对应迁移 0001~0003。
- **升级（恢复旧 schema 备份）**：`Db::open` → `run_migrations` 自动升到 3 ✓（设计文档允许，确认框提示）。
- **降级（打开未来 schema）**：`rusqlite_migration` 源码 `goto()` 明确返回 `DatabaseTooFarAhead` 错误 → 启动失败。12-06 已在 `run_migrations` 加前置防护（明确中文错误 + 写日志），实测：**旧版程序打不开被新版迁移过的库，且日志无痕迹（panic 在日志初始化前）**——恢复功能的 schema 检查（§6 前置拒绝）必须严格实现。

## 7. 资源目录

- 目录：`app_data_dir/covers/`（0 个）与 `app_data_dir/icons/`（22 个，1.44 MB）。
- 相对路径格式：`"covers/{uuid}.{ext}"` / `"icons/{uuid}.{ext}"`（**带目录前缀**，`cover_store.rs` 的 `import` 返回值与 `icon_store::extract_and_store` 一致）；`games.cover_path` / `games.icon_path` 存该相对路径，前端经 `resolveAssetUrl` 解析为 asset URL。
- 引用清单：`games::all_asset_paths`（`games.rs:364`）返回全部被引用的 `cover_path` / `icon_path` —— 备份的**资源清单直接以它为准**（只复制被引用的文件 ✓ 约束 #6）。
- 路径穿越防护：`all_asset_paths` 的输出来自 DB 且由本应用写入，但恢复备份时 manifest 中的 `assets` 来自**外部文件**，必须重新校验（拒绝绝对路径 / `..` / 目录逃逸）—— 设计文档 §5.2 已覆盖，实现时对每条路径断言 `data_dir.join(p)` 规范化后仍以 `covers/` 或 `icons/` 开头。
- 回收：`cover_store::gc(referenced, data_dir)` 已存在（封面回收），备份不需要调用它；恢复后如出现孤儿资源，可复用 `gc` 清理（可选优化，非本期必需）。

## 8. 设置归类（实测）

| 存储 | 内容 | 备份/恢复 | 实测依据 |
|---|---|---|---|
| `settings.json` | 仅 `{ "close_to_tray": true }` 一个键（`tray_settings.rs` 读写，启动时载入内存 `CloseBehavior`） | **否** | 实读文件确认 |
| 数据库 `settings` 表 | 迁移 0001 创建，**全代码无任何读写**（grep 核实） | 随库快照 | grep 核实 |
| localStorage | 实测 5 键：`appearance`（深浅主题）、`translucent`（通透模式）、`gamepadControl`（手柄开关）、`librarySort` / `libraryOrder`（排序偏好）——`theme.ts:13`、`gamepad.ts:21`、LibraryPage | **否** | grep 全量核对 |

与设计文档 §4.3 的归类一致，无偏差。补充：`set_translucent` 命令只改窗口运行时效果，不做服务端持久化 —— 恢复后界面设置不受影响的承诺成立。

## 9. 活动会话与后台任务

- `SessionManager`：`{ db: Db, app: Option<AppHandle>, active: Arc<Mutex<HashMap<String, ActiveSession>>> }`（`session.rs:89`），`#[derive(Clone)]` 经 `app.manage(sessions)` 注入。
- `ActiveSession`（私有）：`session_id` / `pid` / `started_at` / `started_unbiased`（计时基准）/ `stop_requested: Arc<AtomicBool>`。
- 后台任务：启动会话时派生追踪线程（持 `db` 克隆 + `stop_requested`），每 ~10s 心跳；停止走 `stop_requested` 通知 + 结算事务。
- 协调方式（恢复互斥，ADR-13）：恢复前查 `get_active_sessions`（现有命令）非空即拒绝 —— 返回 `InvalidArgument`「有游戏正在计时，请先停止计时后再恢复」；**不需要**强行终止追踪线程（用户先停止计时，线程自然退出）。恢复锁期间拒绝新的 `launch_game`（防新会话再起）。
- 恢复时 `stop_requested` 类后台线程若存在（即有活动会话）已被前置拒绝，不存在悬挂写手。

## 10. 接入点

- **命令注册**：`lib.rs::invoke_handler` 当前约 34 处 `commands::` 引用；备份模块新增命令（`create_backup` / `list_backups` / `get_backup_details` / `restore_backup` / `delete_backup` / `get_backup_settings` / `update_backup_settings` / `open_backup_dir`）按现有模式追加。
- **setup 顺序**（`lib.rs`）：数据目录 → `Db::open` → `manage(db)` → `SessionManager` → `manage(sessions)` → `CloseBehavior` → 托盘 → 窗口。自动备份调度建议在 setup 完成后以 `std::thread` + `AppHandle` 克隆启动（延迟 60s 首查，符合 §5.4）。
- **设置页**：现有分区结构（软件外观 / 手柄控制 / 数据安全（新增） / 注意事项 / 更新日志 / 关于），Dialog / Toast / 错误映射 / 手柄导航全部复用。
- **前端刷新机制**：现有事件（`SESSION_EVENTS.started/tick/ended/recovered`）+ `useSessions` / `useStats` 钩子；恢复成功后的全量重载建议新增 `data://restored` 事件，三个页面监听后各自重拉。

## 11. 风险与未确认事项

| # | 事项 | 状态 | 归属 |
|---|---|---|---|
| 1 | `VACUUM INTO` 在 WAL + 并发心跳下的一致性 | 理论一致（单语句快照），**需阶段 B 实测** | B |
| 2 | 备份持锁时长实测（心跳排队是否可感知） | 预期毫秒~百毫秒级，**需实测** | B/C |
| 3 | `Option<Connection>` 改造后所有调用点的编译影响面 | 静态分析为零签名改动，**需阶段 B 编译验证** | B |
| 4 | 杀毒 / NSIS / 索引服务对 `.db` 替换的瞬时占用 | 未确认；恢复流程已含重试与回滚 | C/D |
| 5 | `covers/` 当前为空、`icons/` 22 个 —— 备份体量极小（<2 MB），保留 30 份亦无压力 | 已确认 | — |
| 6 | 用户可能手动改动 `backups/` 目录内容 | 恢复前全量重校验已覆盖（不信任缓存） | D |
| 7 | 设计文档 §1 的「设置分散三处」描述与实测一致，无偏差 | 已确认 | — |

## 12. 结论

设计文档的选型与约束与本仓库真实代码**完全吻合，无需修订**：

1. 默认方案 `VACUUM INTO` 成立（SQLite 3.53.2）；
2. `Db` 最小改造 = `Arc<Mutex<Option<Connection>>>`，单文件改动、关闭态自动传导全部持有者；
3. 资源清单以 `games::all_asset_paths` 为准，路径格式带目录前缀，穿越防护在恢复侧实现；
4. 设置归类与文档一致（settings.json / settings 表 / localStorage 各归其位）；
5. 活动会话互斥用现有 `get_active_sessions` 前置拒绝即可，无需动追踪线程。

**建议按原文档阶段顺序推进：B（设计确认）→ C（后端备份）→ D（恢复）→ E（前端与调度）→ F（回归与文档）。**
