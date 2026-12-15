# GameLibrary · 备份与恢复 · 阶段 B 设计确认（v1 定稿）

> 依据：`docs/backup-restore-implementation.md`（需求）+ `docs/backup-restore-audit.md`（阶段 A 实测）。
> 本文档为 C / D / E 阶段的实施契约。**本文所有决策已用真实实验或编译验证落地，非纸面推断。**
> 阶段 B 验证记录见 §1.3 与 §2.3。

---

## 1. 快照 API —— 定案：`VACUUM INTO`

### 1.1 结论

采用 **`VACUUM INTO`**，不启用 `rusqlite` 的 `backup` feature。备份执行环境：

```rust
// 在 Db 现有连接上执行（持 DB Mutex）；目标文件必须不存在；不在显式事务内执行
conn.execute("VACUUM INTO ?1", params![snapshot_path.to_string_lossy().as_bytes()])?;
```

注意：`VACUUM INTO` 的参数绑定支持字符串路径；快照文件名由调用方保证唯一（UTC 目录 + 临时名）。

### 1.2 实验记录（2026-12-15，全部真实执行）

| 实验 | 结果 |
|---|---|
| 真实库副本（22 游戏 / 237 会话）`integrity_check` | `ok` |
| 真实库 `VACUUM INTO` 耗时 | **8.2 ms**，产物单文件、无旁生文件 |
| 万级合成库（10_000 行，WAL）+ 3 并发写线程（每 10ms 一次 INSERT+COMMIT）下连续 5 次 `VACUUM INTO` | 耗时 6.2–16.9 ms；**5 次快照全部 `integrity_check = ok`**；快照行数 10073→10081 单调递增，均为某个已提交时刻的准确值，无撕裂 |
| 并发写线程报错 | **零报错**（busy_timeout 10s 下无竞争失败） |

### 1.3 定案依据

- 快照行数为**已提交时刻的准确值**（无撕裂）—— 一致性要求满足；
- 持锁时长毫秒级，心跳排队不可感知 —— 满足「备份期间心跳不得失败」；
- 单文件产物 —— 简化校验 / 复制 / 清单；
- `backup` feature 不需要启用，依赖面不变。

---

## 2. `Db` 可关闭改造 —— 定案：`Arc<Mutex<Option<Connection>>>`

### 2.1 已实现的 API（阶段 B 编译验证通过：clippy 零告警 / 183 tests 全绿）

```rust
pub struct Db { conn: Arc<Mutex<Option<Connection>>> }

impl Db {
    pub fn close(&self);                    // 置 None，drop 释放文件句柄（SQLite 自动 checkpoint 并清理 -wal/-shm）
    pub fn reopen(&self, path: &Path) -> AppResult<()>;  // 走 open 的完整流程（configure + 迁移）
}
```

- `with_conn` / `with_tx`：关闭态（`None`）返回 `AppError::database("数据库正在备份或恢复中，请稍后重试")`；
- 所有持有者（Tauri state、`SessionManager.db`、追踪线程上下文）共享同一 `Arc`，**关闭态自动传导**；
- 改造面实测：仅 `database/mod.rs` + `session_history.rs` 测试中 2 处 `db.lock()` 调用点，其余 183 个测试**零改动全绿**。

### 2.2 恢复流程使用契约（阶段 D 遵守）

1. 活动会话拒绝（前置）→ 2. 恢复前安全备份 → 3. `db.close()` → 4. 移动当前文件 + 删除 `-wal`/`-shm` → 5. 放置恢复内容 → 6. `db.reopen(path)`（自动迁移 + 校验）→ 7. 失败则用恢复前备份回滚（再走一遍 4-6）。

### 2.3 关闭态语义

- 关闭态窗口期内，任何 `with_conn` / `with_tx` 返回 `DatabaseError`（不 panic）——
  前端在恢复流程中本就不应发起其他写操作（恢复锁拒绝 `launch_game` 等）。

---

## 3. 目录与轮换 —— 定案

```
app_data_dir/
  backups/
    <YYYY-MM-DDTHHmmssZ>/        ← auto / manual（参与轮换）
      game_library.db
      resources/covers/…
      resources/icons/…
      manifest.json
    pre-restore/
      <YYYY-MM-DDTHHmmssZ>/      ← 恢复前安全备份（不参与轮换）
```

- 正式目录先写 `backups/.tmp-<UTC>/`，校验通过后**原子重命名**提交；失败清理临时目录。
- 保留策略：只统计第一层 `auto` / `manual`（读 manifest 确认 kind），默认 14，可选 7 / 14 / 30；
  超额时从最旧开始删，只删 `verified` 状态；`pre_restore` 永不自动清理。
- 资源复制范围 = `games::all_asset_paths`（DB 引用清单）∩ 存在于 `covers/` / `icons/` 的文件；
  恢复侧对 manifest 路径逐一断言规范化后前缀为 `covers/` 或 `icons/`（防穿越）。
- 上次成功备份时间持久化：`backups/last-success.json`（字段 `last_success_utc`），失败不更新。

---

## 4. 并发与回滚 —— 定案

### 4.1 互斥模型

- **DB Mutex**（现有）：备份的 `VACUUM INTO` 在锁内执行，与心跳 / 结算 / CRUD 天然互斥（实测毫秒级排队）。
- **备份任务锁**（新增，进程内）：`AtomicBool` / Mutex 保证同一时刻只有一个备份或恢复任务；恢复优先于自动备份。
- **恢复锁**（新增）：恢复期间暂停自动备份调度、拒绝 `launch_game`（活动会话前置拒绝已覆盖心跳源头）。

### 4.2 调度判定（统一规则）

- 唯一判定：`上次成功备份的本地日期 ≠ 今天（本地）` → 需要备份。
- 触发点：应用启动后 60 秒（`std::thread` + sleep，不阻塞首屏）；运行中每日本地 02:00 再检查。
- 失败只记日志 / Toast，不更新「上次成功」，不阻断应用。

### 4.3 回滚

- 恢复任一步失败：使用 `pre-restore` 备份回滚数据库与资源（重走「关闭 → 移动 → 放置 → 重开」），
  回滚后再校验 `integrity_check`；回滚失败 = 极端情况（磁盘故障），保留现场日志并提示用户手动恢复。

---

## 5. 实施契约要点（C / D / E 遵守）

| 项 | 定案 |
|---|---|
| 命令 | `create_backup` / `list_backups` / `get_backup_details` / `restore_backup` / `delete_backup` / `get_backup_settings` / `update_backup_settings` / `open_backup_dir` |
| DTO | `BackupInfo`（id=目录名、kind、created_at、app_version、schema_version、status、size、integrity）、`BackupDetails`（+ manifest 全量 + assets 清单）、`SessionPage` 式结构不复用（备份独立） |
| 事件 | `backup://changed`（列表/状态）、`data://restored`（恢复成功后前端全量重载） |
| 设置持久化 | `backups/settings.json`（`auto_enabled: bool`、`keep_count: 7|14|30`）—— 放 `backups/` 下避免与 `settings.json`（关闭行为）混淆 |
| 状态机 | `creating → verified / warning / failed`；`restoring` 仅在恢复流程中 |
| 错误码 | 沿用现有 `AppErrorCode`，不新增枚举值 |
| UI | 设置页新增「数据安全」分区：开关 + 保留份数 + 立即备份 + 备份列表（时间/类型/大小/版本/状态 + 恢复/删除）+ 打开备份目录；恢复二次确认（列出备份时间/版本/完整性 + 「界面设置不受影响」+ 活动会话提示） |
| 手柄 | 备份列表沿用现有 Dialog 焦点导航模式 |

---

## 6. 阶段 B 退出清单

- [x] `VACUUM INTO` 并发一致性实测通过（5/5 快照 ok，无撕裂）
- [x] 持锁时长实测（6.2–16.9 ms，心跳无感知）
- [x] `Option<Connection>` 改造编译验证通过（clippy 零告警 / 183 tests 全绿 / fmt ✓）
- [x] 目录与轮换策略定稿
- [x] 并发与回滚策略定稿
- [x] C / D / E 实施契约定稿（本文档 §5）

**等待人工确认后进入阶段 C（后端备份）。**
