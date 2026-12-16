# GameLibrary · 导出与导入 · 阶段 A 只读审计报告

> 基线：v2.4.0；审计时间：2026-12-16。
> 本报告为只读审计产物，未改动任何代码与用户数据（真实库一致性检查使用 `mode=ro` 只读 URI 连接）。
> 结论先行：**累计一致性实测零漂移（22 款游戏）**；`zip 4.6.1` 已在本地 cargo registry（引入即可用）；
> `launch_path_key` 必须导入端重算（`canonicalize` 机器相关，已有回退路径支持「稍后处理」的失效路径入库）；
> 活动会话策略 = 导出时排除 `running`（当前真实库 running = 0）。

---

## 1. 真实 schema（迁移 0001 + 0002 + 0003）

### 1.1 `games`（可迁移字段 / 需重新生成 / 不可迁移）

| 列 | 类型与约束 | 迁移策略 |
|---|---|---|
| id | TEXT PK（UUID v4） | 保留原 id（无冲突时）；冲突见合并规则 |
| name / original_name | TEXT NOT NULL | ✓ 迁移 |
| source_type | CHECK IN ('exe', 'shortcut') | ✓ 原样迁移（值域相同） |
| source_path | TEXT NOT NULL（源机路径） | ✓ 迁移，**仅作线索** |
| launch_path | TEXT NOT NULL（源机路径） | ✓ 迁移，**仅作线索**；导入预览按 §6 状态处理 |
| launch_args | TEXT NOT NULL DEFAULT '' | ✓ **原样**迁移（不分词） |
| working_directory | TEXT 可空 | ✓ 迁移；重定位到新 EXE 后按现有规则重推导（EXE 所在目录） |
| cover_path / icon_path | TEXT 可空（相对路径） | 迁移映射：导入端以**新 UUID** 落盘后重写 |
| launch_path_key | TEXT NOT NULL，UNIQUE（idx_games_dedupe） | **不迁移，导入端重算** |
| is_launcher | INTEGER 0/1 | ✓ 迁移 |
| total_play_seconds | ≥ 0 | **导出端重算 + 导入端重算**（双保险，不信任包内值） |
| last_played_at | 可空 | ✓ 迁移 |
| created_at / updated_at | NOT NULL | ✓ 迁移 |
| sort_order | 0002 迁移（rowid 回填） | ✓ 迁移（自定义排序保留） |

### 1.2 `play_sessions`

| 列 | 迁移策略 |
|---|---|
| id | 冲突时重新生成 UUID（设计文档 §7.3 允许） |
| game_id | 重映射到目标 game_id |
| started_at / ended_at / duration_seconds / tracked_seconds / status / origin | ✓ 原样迁移 |
| last_heartbeat_at | **不迁移**（置 NULL） |
| process_id | **不迁移**（置 0，对历史会话无意义） |
| process_start_identity | **不迁移**（占位 'export'） |
| 约束 | `duration_seconds >= 0`、`status IN ('running','completed','interrupted')`、单游戏唯一 running（部分索引） |

### 1.3 `settings` 表

迁移 0001 创建（key/value/updated_at），**全代码无读写**（grep 核实），真实库为空表 → 无可迁移内容，忽略。

### 1.4 索引与外键

- `idx_games_dedupe` UNIQUE(launch_path_key) —— 导入端重算 key 后唯一索引兜底防重；
- `play_sessions.game_id REFERENCES games(id) ON DELETE CASCADE` —— 合并语义注意：**不删除本机游戏**（只把导入会话挂到本机 game_id），级联不会误伤；
- `idx_sessions_single_running` 部分唯一索引 —— 导入会话全部非 running，不触发。

## 2. origin / status 允许值（实测分布）

- `origin`：CHECK ('app', 'manual')（0003）；实测全库 240 条全为 app。
- `status`：CHECK ('running', 'completed', 'interrupted')；实测 completed 236 / interrupted 4 / **running 0**。
- 导入会话的 status 值域与源一致，且导入流程不产生 running ✓ 不触唯一部分索引。

## 3. 累计时长一致性 —— **实测零漂移**

只读查询（`file:…?mode=ro` URI）实测真实库：

- 22 款游戏，`games.total_play_seconds` 与 `SUM(play_sessions.duration_seconds WHERE status != 'running')` **全部一致（0 漂移）**；
- `running` 会话 0 条（其 `duration_seconds` 恒为 0，不参与累计）；
- 维护机制已核实：结算（`settle_and_accumulate` 事务）、补记 / 改删（`session_history::apply_total_delta` 差值回写 + 负值拒绝）保证不变式。

结论：导出端重算（`SUM` 口径）与库内值当前一致，但**仍按文档要求双端重算**（防未来漂移），包内 `total_play_seconds` 仅作校验参考。

## 4. `launch_path_key` 与现有去重流程

算法（`games.rs:27` `normalize_launch_key`）：

1. `std::fs::canonicalize(launch_path)` —— **机器相关**（解析真实路径、含盘符大小写）；失败时回退原字符串（**这使「路径已失效」的游戏也能入库并获得稳定 key**，与「稍后处理」策略兼容）；
2. `/` → `\`、去尾部 `\`、转小写；
3. `launch_args` 非空时以 `\u{1f}` 连接（含 args 小写）。

现有去重流程：`add_game_from_exe` → `normalize_launch_key` → `find_by_key` → 命中报 `AppError::duplicate("该游戏已在库中")`；UNIQUE 索引兜底。

导入端要点（设计文档约束 #37 已定案）：

- 用户确认重定位 / 目录映射后，**以最终路径 + 原 `launch_args` 重算 key**；
- 路径无效（未重定位）→ canonicalize 失败回退包内源路径串 → key 仍可生成且跨机器稳定（不依赖目标机器盘符）；
- 同名不同 key 不合并（doc §7.1）；名称不作合并依据。

## 5. 资源路径 / 校验 / 回收

- 相对路径格式 `covers/{uuid}.{ext}` / `icons/{uuid}.{ext}`（`cover_store::import` / `icon_store::extract_and_store`）；
- 引用清单：`games::all_asset_paths`（备份功能已复用，导出直接复用）；
- 校验工具已存在：`validate_asset_relative_path`（穿越防护）与 `verify_assets_against_manifest`（SHA-256 逐项，`backup.rs`）—— 导出 / 导入可复用；
- 落盘：导入端**生成新 UUID 文件名**（复用 `cover_store` 的写入模式），不使用包内文件名。

## 6. 现有导入 / 探测 / 快捷方式能力（重定位复用点）

- `probe_exe`（`commands/import.rs:41`）：EXE 探测（名称 / 图标提取）；
- `probe_shortcut`（`:64`）：`.lnk` 解析（目标 / 参数 / 工作目录，STA 线程）；
- `add_game_from_exe`（`:49`）：入库（含去重）；
- `discovery::import_discovered_games`（`discovery.rs:151`）：批量导入先例（预览 → 确认 → 入库模式可参考）；
- 重定位实现建议：导入向导选中新 EXE / `.lnk` 后调用现有 probe 取得目标与工作目录，再以最终路径重算 key ✓ 全部复用现有命令，不新写探测逻辑。

## 7. 手动补记 / 删除会话 / 统计口径（导出内容的正确性来源）

- 补记（`session_history::add_manual`）：`origin = 'manual'`，`tracked_seconds = duration_seconds` ✓ 可原样导出；
- 删除会话：级联 + 差值回写 ✓；
- 统计口径：`status != 'running'` 的 `duration_seconds` 合计 —— 导出 / 导入重算使用同一口径 ✓。

## 8. 活动会话处理

- 现有约束：单游戏唯一 running（DB 级）；
- 导出策略（doc §4.2 已定案）：**排除 `running` 会话**并在导出摘要提示「1 款游戏正在计时，其本次会话未导出」；running 会话 `duration_seconds = 0`，排除不影响累计重算 ✓；
- 实测当前 running = 0，不影响本次导出测试。

## 9. 设置归类（实测，与备份功能审计一致）

| 存储 | 内容 | 迁移 |
|---|---|---|
| `settings.json` | `{ close_to_tray }`（关闭按钮行为，启动时读入内存） | **不导出不导入** |
| localStorage | 5 键：appearance / translucent / gamepadControl / librarySort / libraryOrder | **不导出不导入** |
| DB `settings` 表 | 空表 | 随忽略 |
| `backups/` 目录 | 本机备份 | 不打包 |

## 10. ZIP 依赖

- `zip 4.6.1` **已存在于本地 cargo registry**（其他项目缓存），`Cargo.toml` 增加 `zip = { version = "4", default-features = false, features = ["deflate"] }` 即可用，无需网络；
- 阶段 C 注意：zip 4.x 的条目 API 为 `ZipArchive::by_index` 流式读取 ✓ 天然支持流式解压；上限校验（条目数 / 单文件 / 总量 / 压缩比）在解包前逐条实现。

## 11. 风险与未确认事项

| # | 事项 | 状态 | 归属 |
|---|---|---|---|
| 1 | zip 4.6.1 API 与上限校验的具体写法 | registry 已有源码，C 阶段实测 | C |
| 2 | 合并时「逐字段选择」UI 复杂度 | 第一版按 doc §7.3 建议：路径精确匹配才提供直接合并，其余用户手动确认 | F |
| 3 | 导入会话挂到本机游戏时 `created_at`（会话记录创建时间）保留原值 ✓ | 已定案 | C/D |
| 4 | 大包（万级会话）导出耗时 | 预期秒级（JSON + 少量资源），C 阶段实测 | C |
| 5 | 目标路径在另一盘符时 canonicalize 结果大小写 / 短路径差异 | 重算 key 天然一致（同一目标机 canonicalize） | — |

## 12. 结论

设计文档与真实代码 **完全吻合，无需修订**；所有「需复用」的能力（all_asset_paths、normalize_launch_key、probe 系列、cover_store、session_history 口径）均已存在且有测试覆盖。可迁移 / 需重生成 / 不可迁移字段清单见 §1。**建议按原阶段顺序推进：B（格式设计定稿）→ C（导出后端）→ D（解析预览）→ E（导入提交）→ F（前端向导与回归）。**
