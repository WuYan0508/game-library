# GameLibrary · 导出与导入 · 阶段 B 设计确认（v1 定稿）

> 依据：`docs/export-import-implementation.md`（需求）+ `docs/library-export-import-audit.md`（阶段 A 实测）。
> 本文档为 C / D / E / F 阶段的实施契约。阶段 A 已实测：累计一致性零漂移、`zip 4.6.1` 本地可用、
> `normalize_launch_key` 的失效路径回退已存在 —— 本文档不再重复论证，只写**定案与契约**。

---

## 1. 迁移包格式 —— 定稿

### 1.1 容器

- 扩展名：`.gamelibrary`；实质为 ZIP（`zip 4.6.1`，`features = ["deflate"]`，`default-features = false`）。
- 结构：

```text
<name>.gamelibrary
  manifest.json
  data/games.json
  data/sessions.json
  assets/covers/<原文件名>          ← 包内保留原 UUID 名（只读参考）
  assets/icons/<原文件名>
```

- `data/settings.json` **不生成**（`contents.settings` 恒为 false，字段保留向后兼容）。

### 1.2 Manifest（定稿）

```json
{
  "format": "gamelibrary-export",
  "format_version": 1,
  "app_version": "2.5.0",
  "exported_at": "2026-12-16T12:00:00.000Z",
  "contents": { "games": true, "sessions": true, "settings": false, "assets": true },
  "counts": { "games": 10, "sessions": 120, "assets": 18 },
  "files": [
    { "path": "data/games.json",   "size": 1234, "sha256": "…" },
    { "path": "data/sessions.json","size": 5678, "sha256": "…" }
  ]
}
```

- `files` 只登记 `data/*.json` 与 `manifest.json` 自身；`assets/` 下逐文件哈希记录在 `games.json` 的资源条目中（见 §2.2），避免 manifest 膨胀。
- 导入时逐条校验 `files` 的大小与 SHA-256；manifest 不含机器隐私（用户名 / 设备标识）✓。

## 2. 导出 JSON —— 定稿

### 2.1 `data/games.json`（数组）

```json
[
  {
    "id": "原 UUID（新增导入时重生成）",
    "name": "…", "original_name": "…",
    "source_type": "exe|shortcut",
    "source_path": "源机路径（线索）",
    "launch_path": "源机路径（线索）",
    "launch_args": "原样",
    "working_directory": "可空",
    "cover_file": "c1.png",            // assets/covers/ 内的文件名；无则 null
    "icon_file": "i1.png",             // assets/icons/ 内的文件名；无则 null
    "is_launcher": false,
    "total_play_seconds": 0,           // 重算值 = SUM(该游戏已结算会话 duration_seconds)
    "last_played_at": "可空",
    "created_at": "…", "updated_at": "…",
    "sort_order": 3,
    "sessions_count": 12
  }
]
```

### 2.2 `data/sessions.json`（数组）

```json
[
  {
    "id": "原 UUID（导入时一律重生成）",
    "game_id": "指向 games.json 的 id",
    "started_at": "…", "ended_at": "可空",
    "duration_seconds": 0, "tracked_seconds": 0,
    "status": "completed|interrupted",        // running 一律排除
    "origin": "app|manual"
  }
]
```

**排除字段**：`process_id`、`process_start_identity`、`last_heartbeat_at`（导入占位 `0` / `'export'` / NULL）。
**排除会话**：`status = 'running'`（导出摘要提示「N 款游戏正在计时，本次会话未导出」）。

## 3. 导出流程（阶段 C）—— 定稿

```
用户选目标路径 → export_library(save_path)
  1. 任务互斥（复用 BACKUP_TASK_LOCK 模式，独立 EXPORT_TASK_LOCK）
  2. 目标文件已存在 → 拒绝（前端先用 dialog 确认覆盖）
  3. VACUUM INTO → 临时快照（%TEMP%/gamelibrary-export-<uuid>/snapshot.db）
  4. 从快照只读读取 games / sessions（同一逻辑快照 ✓）；
     running 会话排除；games.total_play_seconds 重算
  5. 资源复制：all_asset_paths ∩ 存在 → 临时 assets/{covers,icons}/<原文件名>
     （缺失 → 记入 warnings，导出继续但摘要标注「部分资源缺失」）
  6. 写 data/*.json + manifest.json（逐文件 SHA-256）
  7. 校验：重开包逐条对 manifest 校验
  8. 提交：临时包 rename → save_path；失败清理临时目录
  9. 返回 ExportResult { games, sessions, assets, warnings, size_bytes }
```

- 导出期间心跳 / 结算照常（VACUUM INTO 持锁毫秒级，实测过）；
- 快照与 JSON 来自同一文件 → 一致性满足 §5「同一逻辑快照」。

## 4. 导入解析与预览（阶段 D）—— 定稿

### 4.1 任务模型

- `inspect_import_package(path)`：解包到 `%TEMP%/gamelibrary-import-<uuid>/`（受控临时目录），
  校验（§6）后返回 `ImportTaskHandle { task_id, summary, games: Vec<PreviewGame> }`；
  进程内 `Mutex<HashMap<task_id, ImportTask>>` 管理；`cancel_library_import(task_id)` 清理临时目录。

### 4.2 解包安全（全部为硬性拒绝）

| 检查 | 上限 / 规则 |
|---|---|
| 条目数 | ≤ 512 |
| 单文件解压大小 | ≤ 256 MB |
| 总解压大小 | ≤ 1 GB |
| 压缩比 | ≤ 200:1（单条目） |
| 路径 | 拒绝绝对路径 / `..` / 盘符 / UNC / 反斜杠 / 符号链接 / 重复条目 / 大小写折叠冲突 |
| 内容 | 只接受 manifest.files 声明的路径 + `assets/covers|icons/` 下符合文件名规则（`[0-9a-f-]{36}\.(png|jpg|jpeg|webp|ico)`）的条目，其余拒绝 |
| 格式 | format = "gamelibrary-export"、format_version = 1，其余拒绝 |

### 4.3 路径状态机（预览，存任务内存，不写 games 表）

```
inspect 时：launch_path 在本机 canonicalize 成功且目标存在
  → matched（并重算 launch_path_key 存任务内）
    失败 → needs_relocation；权限异常 → unverified
用户重定位 / 目录映射成功 → matched（重算 key）
用户选择跳过 → skipped
```

### 4.4 重复匹配（inspect 时 + 重定位后重跑）

1. 本机 `launch_path_key` 精确匹配（含重定位后重算的 key）；
2. 名称相同**不自动合并**（仅提示「同名候选」供用户手动选）；
3. 其余 → 新增候选。

### 4.5 PreviewGame DTO（预览行）

```json
{
  "entry": { …games.json 条目… },
  "path_status": "matched|needs_relocation|unverified",
  "resolved_launch_path": "重定位后的目标路径（可空）",
  "matched_local_game_id": "可空",
  "sessions_count": 12,
  "total_play_seconds": 0,
  "action": "new|merge|skip"        // 用户逐条 / 批量设置；默认 new
}
```

---

## 5. 导入提交（阶段 E）—— 定稿

### 5.1 `commit_library_import(task_id)`

用户在预览中逐条 / 批量设置 `action` 后提交：

1. **资源先行**：把将被引用的包内资源以**新 UUID 文件名**复制到
   `data_dir/covers|icons/.import-tmp-<uuid>/`；任一失败 → 终止（临时目录清理，无正式变更）。
2. **DB 单事务**（`db.with_tx`）：
   - `action = new`：INSERT games（**新 UUID id**，launch_path_key 用最终路径 + 原 args 重算；
     cover/icon 指向 §5.1 落盘的新文件）；
   - `action = merge`：不更新本机游戏字段（第一版：仅合并会话；字段覆盖留后续）；
     会话挂本机 game_id；
   - `action = skip`：跳过；
   - 会话：一律**重新生成 UUID**，重映射 game_id，`process_id = 0`、
     `process_start_identity = 'export'`、`last_heartbeat_at = NULL`；
   - **累计重算**：事务内对本事务涉及的 game_ids 执行
     `UPDATE games SET total_play_seconds = (SELECT COALESCE(SUM(duration_seconds),0)
      FROM play_sessions WHERE game_id = games.id AND status != 'running') WHERE id IN (…)`；
   - `last_played_at` 重算：`MAX(ended_at)`（同重算 SQL）。
3. **资源提交**：`.import-tmp-<uuid>/` 内文件 rename 到正式目录（同卷原子）。
4. 失败回滚：
   - DB 事务失败 → 事务自动回滚 + 删除临时资源目录（无半成品）；
   - 资源提交失败 → 删除已落盘的新 UUID 文件 + **删除本次新增的 games 行**
     （级联清会话；合并场景 DB 无变更，只删新文件）+ 清理临时目录；
5. 成功：清理任务（临时目录 + 内存表）；emit `data://restored`；返回
   `ImportResult { added, merged, skipped, relocated_pending, warnings }`。

### 5.2 「待重新定位」的入库

`needs_relocation` 且用户未重定位的游戏：允许导入（`launch_path` = 包内源路径，
canonicalize 回退生成 key）—— 详情页将提示重新定位；启动时 `CreateProcessW` 会自然失败并报
「启动失败」，不伪造有效路径 ✓（与现有 add_game_from_exe 的失效目标处理一致）。

---

## 6. 后端命令（阶段 C/D/E）—— 定稿

| 命令 | 参数 | 返回 |
|---|---|---|
| `export_library` | `save_path: String` | `ExportResult { games, sessions, assets, warnings, size_bytes }` |
| `inspect_import_package` | `path: String` | `ImportTaskHandle { task_id, manifest_summary, games: Vec<PreviewGame> }` |
| `cancel_library_import` | `task_id: String` | `()` |
| `commit_library_import` | `task_id: String` | `ImportResult` |

- 事件：导入成功 emit `data://restored`（复用备份的恢复事件，三处监听已就位）；
- 错误码沿用 `AppErrorCode`；目标文件已存在 → `InvalidArgument`（前端 dialog 先行确认覆盖）。

---

## 7. 前端向导（阶段 F）—— 定稿

- **导出向导**：设置页「数据安全」旁新增「导出 / 导入」入口（或并入数据安全区块）→
  步骤：说明与数量预估 → 保存位置（`plugin-dialog` save 对话框，过滤器 `.gamelibrary`）→
  进度与结果（含 warnings）→「打开所在目录」。
- **导入向导**（多步对话框）：
  1. 选择文件（open 对话框）；
  2. 校验 + 包摘要（游戏 / 会话 / 资源数、导出版本与时间）；
  3. 预览表（每款：名称 / 路径状态徽章 / 匹配到的本机游戏 / 会话数 / 时长 / 操作选择）；
  4. 重定位交互：单款「重新定位」（file 对话框 → probe 预览确认）与「目录映射」（两个目录输入 + 批量验证）；
  5. 最终计划汇总（新增 X · 合并 Y · 跳过 Z · 待重定位 W）→ 二次确认 → 提交；
  6. 结果 Toast + 列表自动刷新（data://restored）。
- 手柄：向导沿用现有 Dialog 焦点导航模式。

---

## 8. 测试契约（映射实施文档 §11）

| 阶段 | 必测 |
|---|---|
| C | 导出回环（字段一致）、空库导出、资源缺失警告、running 排除、目标已存在拒绝、包内 total == SUM |
| D | 哈希不匹配 / 缺失 manifest / 版本不支持 / 路径穿越 / UNC / 重复条目 / 压缩比超限拒绝；路径状态判定（matched / needs_relocation / unverified） |
| E | 重算 key 匹配（同一 exe 换根目录）、同名不同路径不自动合并、会话 id 重生成、累计不重复、资源新 UUID 落盘、DB 事务失败回滚、取消无残留 |
| F | 全量回归（CRUD / 启动 / 计时 / 补记 / 统计 / 托盘 / 手柄）+ 向导手柄导航 |

## 9. 阶段 B 退出清单

- [x] 迁移包格式与 manifest 定稿（§1）
- [x] 导出 / 导入 JSON DTO 定稿（§2）
- [x] 导出一致性流程定稿（§3，复用 VACUUM INTO 实测结论）
- [x] 路径状态机与重定位契约定稿（§4）
- [x] 合并与累计重算契约定稿（§5）
- [x] 后端命令与前端向导契约定稿（§6–§7）
- [x] 安全上限数值定稿（§4.2）

**等待人工确认后进入阶段 C（导出后端）。**
