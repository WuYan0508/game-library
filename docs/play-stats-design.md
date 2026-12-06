# 游玩统计与回顾 · 设计文档（v2.4 候选）

> 状态：**设计稿，待评审**（未开始编码）
> 关联文档：`docs/architecture.md`（ADR-01 ~ ADR-19）、`docs/implementation-plan.md`
> 本文新增决策编号从 **ADR-20** 起，评审通过后合并进 `architecture.md` §14。

---

## 1. 背景

三个事实决定了这个需求的形状：

1. **时长数据已经完整存在，但只露了 5%。**
   `play_sessions` 每次会话一行（`started_at` / `ended_at` / `duration_seconds` / `status`），
   而 UI 只在卡片上显示 `games.total_play_seconds` 一个总数。
2. **`games.last_played_at` 一直在写，但排序里没有它。**
   `settle_and_accumulate` 每次结算都会写 `last_played_at`
   （见 `database/sessions.rs`），`GameSort` 枚举却只有 `name` / `playTime` / `createdAt` / `custom`。
3. **时长一旦记错，用户既无法确认也无法修正。**
   会话记录没有任何读取入口；`stop_tracking` 只能停表，不能改数。

因此本轮不是「加一个新功能」，而是**把已采集的数据补上读取路径与修正路径**。

## 2. 目标与非目标

### 2.1 目标

| 目标 | 验收标准 |
|---|---|
| 可看 | 统计页给出本周 / 本月 / 全部三个区间的总览、每日趋势、常玩排行、日历热力图 |
| 可查 | 任一游戏的会话历史可按时间倒序列出，含时段、时长、状态 |
| 可改 | 可补记一次游玩、可删除异常会话、可改写会话时长；累计值同步校正 |
| 顺带 | 库页排序新增「最近游玩」，打开即最近一款 |

### 2.2 非目标（本轮明确不做）

- 标签 / 收藏 / 分组（另行设计）
- 数据库备份、导出导入
- 挂机检测、输入空闲判定
- 任何联网能力（在线封面、成就、云同步）
- 修改会话的**开始时间**（只允许改时长；改起点会让「整段归属某天」的规则失效）

## 3. 决策记录

### ADR-20 统计口径的唯一权威是 `duration_seconds`

`play_sessions` 里有两个时长字段，含义不同，必须区分清楚：

| 字段 | 含义 | 用途 |
|---|---|---|
| `duration_seconds` | 结算时写入的**最终时长**（无偏中断时间） | **统计唯一口径** |
| `tracked_seconds` | 每 10 秒心跳写入的最新快照 | 崩溃恢复依据；`running` 会话的实时展示 |

- 统计、排行、单次最长一律用 `duration_seconds`。
- `status = 'running'` 的会话**不进入历史统计**（尚未结算）；实时数字单独由 tick 提供。

**推论一**：`ended_at - started_at` **不等于** `duration_seconds`。
前者是墙钟跨度，后者不含休眠。会话历史中两者分别展示，差值超过 120 秒时补一行
「期间休眠 / 待机约 X」，否则用户会认为数据算错了。

**推论二**：任何写 `duration_seconds` 的路径都会影响累计值。手动修正必须走 ADR-26 的差值回写。

### ADR-21 聚合在 Rust 侧完成，不依赖 SQLite 时区修饰符

候选方案：

| 方案 | 问题 |
|---|---|
| `SELECT date(started_at, 'localtime') ... GROUP BY 1` | 依赖 SQLite 对 `...Z` 后缀与时区修饰符的解析行为，跨 SQLite 版本有差异；且无法单测 |
| 取出会话行，Rust 侧按本地日期归组 | 数据量可控（见下），逻辑纯函数、可单测 |

**决策**：SQL 只做粗筛（`WHERE started_at >= ?1`），归组、求和、区间裁剪全部在 Rust 完成。

- 聚合函数签名设计为纯函数，**时区偏移由调用方注入**，测试固定 +480 分钟：
  ```rust
  pub fn aggregate(rows: &[SessionRow], tz_offset_minutes: i32, now_local: NaiveDate, range: StatsRange) -> PlayStats
  ```
- 数据量估算：一天 10 次会话、三年 ≈ 1.1 万行；单行约 40 字节，全量内存聚合 < 1 MB，无性能问题。
- 「全部」区间也只取 `duration_seconds`，不扫全表两次。

### ADR-22 跨零点会话整段归属 `started_at` 所在日期

例：22:10 开始、次日 01:02 结束，2h52m。

- **决策**：整段 2h52m 计入 22:10 那一天，不拆分。
- 理由：拆分需要把一次会话拆成两条，破坏「一次会话一行」的模型，也让会话历史出现
  无法解释的碎片；且深夜跨零点的局在感受上属于「那天晚上」。
- 已知影响：某天的日时长可能超过 24 小时（极端情况），UI 不做上限裁剪。

### ADR-23 「本周」以本地周一 00:00 为界

- **本周**：本地时间本周一 00:00:00 起，至现在。不是「最近 7 天」。
- **本月**：本地时间本月 1 日 00:00:00 起，至现在。
- **全部**：不限起点。
- UI 文案必须写清楚：「本周（周一起）」，避免与「近 7 天」混淆。

### ADR-24 「最近游玩」是独立排序值，方向固定降序

- `GameSort` 新增 `LastPlayed`，白名单值 `lastPlayed`，列名 `last_played_at`。
- **方向固定 `desc`**：SQLite 中 `ORDER BY last_played_at DESC` 会把 `NULL` 排在最末，
  正好符合「从未玩过沉底」的直觉。
- **前端在选择「最近游玩」时把方向控件置为不可用并隐藏**，避免用户切到 `asc` 后
  看到「从未玩过」全部涌到最前（语义错误，不是 bug 但会误导）。
- **不覆盖自定义顺序**：`sort_order` 列与 `custom` 枚举完全不动。切到 `lastPlayed` 是一次
  视图切换，切回 `custom` 时拖拽顺序原样保留（列值未被触碰）。
- 兜底：若 API 被直接调用传 `asc`，结果按升序返回属可接受行为，不做特殊处理。

### ADR-25 手动补记使用 `origin = 'manual'`，不伪造进程信息

现状 `play_sessions` 有 `process_id` / `process_start_identity` 两个 `NOT NULL` 字段，
手动补记没有真实进程可填。两种做法：

| 方案 | 评价 |
|---|---|
| 填 `process_id = 0`、identity = `'manual'`，靠魔法值识别 | 隐式约定，日后必然误读 |
| 迁移新增 `origin TEXT NOT NULL DEFAULT 'app' CHECK (origin IN ('app','manual'))` | 显式语义，可统计、可筛选；存量行自动回填 `app` |

**决策**：采用新增列。`process_id = 0`、`process_start_identity = 'manual'` 仅作占位，
文档与代码注释都写明「对 manual 记录无意义」。

### ADR-26 修正 / 删除会话必须同事务回写累计值

`games.total_play_seconds` 是 `SUM(duration_seconds)` 的物化缓存，因此：

```
delta = 新时长 - 旧时长            // 删除时 delta = -旧时长
UPDATE play_sessions ...
UPDATE games SET total_play_seconds = total_play_seconds + delta WHERE id = ?
```

必须在 `Db::with_tx` 内完成，否则会出现「会话改了、累计没改」的漂移。

**约束**：

- 新值夹到 `>= 0`；回写后若 `total_play_seconds + delta < 0`，拒绝操作并返回
  `InvalidArgument`（说明账目已不一致，需先跑一致性校验）。
- 删除会话后，若它是该游戏**最后一次**会话，重算：
  ```sql
  UPDATE games SET last_played_at = (
    SELECT MAX(ended_at) FROM play_sessions WHERE game_id = ?1 AND status != 'running'
  ) WHERE id = ?1
  ```
  否则「最近游玩」会指向一段已被删除的历史。
- 只允许修改 / 删除 `status != 'running'` 的会话；`running` 会话由追踪器持有，
  前端只提供「停止计时」。

### ADR-27 统计页是第三个页面，不是弹窗

- 现状 `App.tsx` 的 `type Page = "library" | "settings"`。
- 统计页改为 `"library" | "stats" | "settings"`，从库页工具条进入，`onBack` 返回。
- 理由：弹窗承载不下「总览 + 趋势 + 排行 + 热力图」，且手柄导航需要稳定的返回层级。
- 会话历史**不独立成页**，放在 `GameDetailDialog` 内做可折叠区块 —— 它是单款游戏的详情，
  与统计页是「总览 → 下钻」关系。

## 4. 数据模型变更

### 4.1 迁移 0003

```sql
-- 会话来源：区分应用计时与手动补记（见 ADR-25）
ALTER TABLE play_sessions
  ADD COLUMN origin TEXT NOT NULL DEFAULT 'app'
  CHECK (origin IN ('app', 'manual'));

-- 统计页按时间区间取数，走 (status, started_at) 比 (game_id, started_at) 更贴合查询
CREATE INDEX idx_sessions_started ON play_sessions (started_at);
```

- `ALTER TABLE ... ADD COLUMN` 带 `DEFAULT` 对存量行安全，SQLite 会回填。
- 索引只服务于「全库按时间取数」；单游戏历史仍走已有的 `idx_sessions_game`。

### 4.2 `models::PlaySession`

新增字段 `origin: String`，并同步 `COLUMNS` 常量与 `from_row`。
`Serialize` 输出 camelCase，前端类型加 `origin: "app" | "manual"`。

### 4.3 不改动的部分

- `games` 表结构不变（`total_play_seconds` / `last_played_at` 已够用）。
- `idx_sessions_single_running` 保持不变；手动补记写入 `status = 'completed'`，不触发该约束。

## 5. 接口契约

### 5.1 新增命令（5 个）

| 命令 | 参数 | 返回 | 说明 |
|---|---|---|---|
| `get_play_stats` | `range: "week" \| "month" \| "all"` | `PlayStats` | 统计页主查询 |
| `list_game_sessions` | `gameId: string, limit?: number` | `GameSessionDto[]` | 默认 20，上限 200 |
| `add_manual_session` | `gameId: string, startedAt: string, durationSeconds: number` | `GameSessionDto` | 手动补记 |
| `update_session_duration` | `sessionId: string, durationSeconds: number` | `GameSessionDto` | 改时长 |
| `delete_session` | `sessionId: string` | `DeleteSessionResult` | 删会话并回写累计 |

### 5.2 扩展命令（1 个）

`list_games` / `search_games` 的 `sort` 参数新增白名单值 `lastPlayed`（见 ADR-24），
其余参数与返回不变。**命令数量与名称不变**。

### 5.3 DTO 定义（Rust → TS 一一对应）

```rust
#[derive(Serialize)] #[serde(rename_all = "camelCase")]
pub struct PlayStats {
    pub range: String,                  // "week" | "month" | "all"
    pub total_seconds: i64,             // 区间内总时长
    pub game_count: i64,                // 区间内有会话的游戏数
    pub session_count: i64,             // 区间内会话数
    pub longest_session_seconds: i64,   // 单次最长
    pub daily: Vec<DailyPoint>,         // 按本地日期升序，无会话的日期补 0
    pub top_games: Vec<TopGame>,        // 最多 5，按时长降序
    pub library_total_seconds: i64,     // 全库累计（"全部"时为总数）
}

pub struct DailyPoint { pub date: String /* YYYY-MM-DD 本地 */, pub seconds: i64, pub sessions: i64 }
pub struct TopGame   { pub game_id: String, pub name: String, pub seconds: i64, pub sessions: i64 }

pub struct GameSessionDto {
    pub id: String, pub game_id: String,
    pub started_at: String, pub ended_at: Option<String>,
    pub duration_seconds: i64,
    pub wall_clock_seconds: i64,        // ended_at - started_at，仅展示（ADR-20）
    pub status: String,                 // completed | interrupted | running
    pub origin: String,                 // app | manual
}
```

- `daily` 的长度由区间决定：`week` = 7 天（周一起），`month` = 当月 1 日至今，
  `all` = 从最早会话到今天的每日（最多截断到最近 365 天，避免极端数据把图拉爆）。
- `wallClockSeconds` 由后端计算，避免前端重复解析时间与时区。

### 5.4 错误契约

沿用现有 `AppErrorCode`，不新增枚举值：

| 场景 | code | message（面向用户） |
|---|---|---|
| 会话不存在 | `NotFound` | 找不到该会话记录 |
| 时长非正 / 超过 24 小时 / 开始时间在未来 | `InvalidArgument` | 补记时长需在 1 分钟到 24 小时之间 |
| 试图改 `running` 会话 | `InvalidArgument` | 该游戏正在计时，请先停止计时 |
| 回写导致累计值为负 | `InvalidArgument` | 累计时长与会话记录不一致，请先运行一致性校验 |
| 数据库写入失败 | `DatabaseError` | 保存会话记录失败 |

### 5.5 前端服务层

`services/gameApi.ts` 追加 5 个方法，保持「组件不直接 invoke」的约定：

```ts
getPlayStats(range: StatsRange): Promise<PlayStats>
listGameSessions(gameId: string, limit?: number): Promise<GameSessionDto[]>
addManualSession(input: ManualSessionInput): Promise<GameSessionDto>
updateSessionDuration(sessionId: string, durationSeconds: number): Promise<GameSessionDto>
deleteSession(sessionId: string): Promise<DeleteSessionResult>
```

## 6. 聚合算法

### 6.1 输入

```sql
SELECT id, game_id, started_at, ended_at, duration_seconds, status, origin
FROM play_sessions
WHERE status != 'running' AND started_at >= ?1
ORDER BY started_at ASC
```

`?1` 为区间起点的 UTC 字符串（`all` 传空串则不加条件）。

### 6.2 步骤

1. 解析每一行 `started_at` 为 `DateTime<Utc>`；解析失败的行**跳过并记 warn**，
   不让一条脏数据打挂整个统计页（对应铁律「单条记录损坏不得崩溃」）。
2. 加固定偏移 `tz_offset_minutes` 得到本地时间，取 `.date()` 作为归属日（ADR-22）。
3. 只保留 `date >= 区间起始日` 的行；`daily` 用连续日期轴补 0（ADR-23）。
4. 累加 `total_seconds` / `session_count`；按 `game_id` 聚合出 `top_games`，
   排序键 `(seconds desc, name asc)`，取前 5。
5. `longest_session_seconds = max(duration_seconds)`，空数据为 0。
6. `game_count = top_games` 的去重计数需另算（Top 5 之外的游戏也要计入），
   因此第四步按全量 `game_id` 聚合后再截断。
7. `library_total_seconds` 单独用 `SELECT COALESCE(SUM(total_play_seconds),0) FROM games`
   取，避免与会话扫描重复。

### 6.3 边界

| 情况 | 行为 |
|---|---|
| 库为空 | `daily` 给出全 0 轴，`top_games` 空，页面走空态 |
| 区间内无会话 | 数值全 0，不报错，不显示「加载失败」 |
| 会话 `duration_seconds = 0`（如心跳前被杀） | 计入 `session_count`，但时长贡献 0；历史中显示「不足 1 分钟」 |
| `ended_at` 为 `NULL` 但 `status != running`（脏数据） | 按 `started_at + duration_seconds` 兜底计算墙钟 |
| 系统时区变更 | 历史日期归属按当前时区重算，可能出现某天数字变化（见 §11） |

## 7. 前端设计

### 7.1 页面结构

```
StatsPage
├─ PageHeader      标题「统计」+ 区间切换（本周 / 本月 / 全部）+ 返回
├─ MetricRow       4 张指标卡：区间时长 / 本区间游戏数 / 最长单次 / 平均每局
├─ TrendRow        左：每日时长柱状图（周视图 7 列，月视图按周聚合，全部按月聚合）
│                  右：常玩排行 Top 5（名字可点 → 打开 GameDetailDialog）
└─ Heatmap         近 60 / 90 天日历热力图，单元格 title 显示「12-05 · 2 小时 44 分」
```

- 图表**不引入图表库**：柱子用 flex + 高度百分比，热力图用 CSS grid（与现有
  `GameCard` / `GameGrid` 的实现风格一致，避免为一张图增加 200 KB 依赖）。
- 颜色只用 `--viz-series-1` 一类主题变量，跟随深浅色主题，不硬编码。

### 7.2 会话历史区块（`GameDetailDialog` 内）

- 位置：详情对话框底部，标题「游玩记录」，默认折叠，展开后显示最近 20 条。
- 每行：`本地日期 周几` · `HH:mm → HH:mm` · `时长` · 状态徽章（正常 / 中断 / 手动补记）。
- 行内操作：`改写时长`、`删除`（二次确认，文案写明「只删记录，不影响游戏文件与累计值以外的数据」）。
- 底部：`＋ 补记一次游玩` → 打开补记对话框（日期 + 时长，默认今天、1 小时）。
- 折叠状态持久化到 `localStorage`，键名 `stats.sessionsExpanded`。

### 7.3 状态与刷新

| 时机 | 动作 |
|---|---|
| 进入统计页 | 拉一次 `get_play_stats(range)` |
| 切换区间 | 重新拉取，展示骨架屏，不保留旧区间的数字 |
| 收到 `session://ended` | 若统计页可见则静默重拉；不可见则置脏标记，下次进入重拉 |
| 修正 / 补记 / 删除成功 | 重新拉取当前游戏的会话列表 + 触发库列表 `reload()`（累计值变了） |

### 7.4 入口与导航

- 库页工具条（搜索框右侧）新增「统计」按钮，图标 + 文字，`aria-label="查看游玩统计"`。
- 统计页顶部左侧返回箭头 → `library`。
- 手柄：`B` 返回；`←/→` 切换区间；`A` 在排行上打开对应游戏详情。提示条文案同步进
  `GamepadHintBar`。

### 7.5 排序 UI

- `SORT_OPTIONS` 插入 `{ value: "lastPlayed", label: "最近游玩" }`，排在「添加时间」之后。
- 选中该项时方向控件禁用（`title="最近游玩固定按由近到远排列"`），`order` 内部强制 `desc`。
- `localStorage` 校验白名单补 `lastPlayed`，否则旧版本存下的值会被静默丢弃。

## 8. 交互与文案细节

| 场景 | 文案 |
|---|---|
| 补记成功 | 「已补记 1 小时 30 分」 |
| 删除会话 | 「已删除该次记录，累计时长已同步减少 2 小时 44 分」 |
| 删除最后一次会话 | 追加「该游戏的最近游玩时间已回退到上一次记录」 |
| 改时长成功 | 「已将本次记录改为 1 小时（原 2 小时 44 分）」 |
| 统计页空态 | 「还没有可统计的游玩记录。启动任意游戏一次，这里就会出现数据。」 |
| 休眠差值提示 | 「期间休眠 / 待机约 1 小时 20 分（不计入时长）」 |

## 9. 测试计划

### 9.1 Rust 单元测试（目标 ≥ 14 条）

| # | 用例 | 断言 |
|---|---|---|
| 1 | 周界：周日 23:59 与周一 00:01 的两条会话 | 只把周一那條算入「本周」 |
| 2 | 跨零点：22:10 → 次日 01:02 | 整段计入开始日，`daily` 不拆分 |
| 3 | 空库 | `daily` 长度符合区间且全 0，无 Err |
| 4 | 脏 `started_at`（`"not-a-date"`） | 跳过该行，其余正常聚合 |
| 5 | `duration_seconds = 0` | 计入会话数，时长 0 |
| 6 | 时区偏移 +480 / -300 同一批数据 | 归属日期随偏移变化，总时长不变 |
| 7 | Top 5 截断 | 6 款游戏时只返回 5，且第 6 款仍计入 `game_count` |
| 8 | `lastPlayed` 排序 | 有值在前（降序），`NULL` 在末 |
| 9 | `lastPlayed` + `asc` | 不 panic，`NULL` 在前（记录为已知行为） |
| 10 | 补记写入 | `origin='manual'`、`status='completed'`、`duration` 正确 |
| 11 | 补记累加 | 事务后 `total_play_seconds` 增加等量 |
| 12 | 改时长 | 会话新值正确，累计值等于旧值 + 差值 |
| 13 | 删除会话 | 会话消失，累计值减去该段，`last_played_at` 回退到上一条 |
| 14 | 改 / 删 `running` 会话 | 返回 `InvalidArgument`，库未被修改 |
| 15 | 回写导致负数 | 返回 `InvalidArgument` 且事务回滚（会话保持原值） |

### 9.2 手工验收

1. 真实库中选一款有 10+ 次会话的游戏，核对：会话时长求和 == `total_play_seconds`。
2. 补记 1 小时 → 卡片总时长 +1 小时、统计页数字 +1 小时、「最近游玩」跳到最前。
3. 启动游戏 2 分钟 → 关闭 → 会话历史出现一条 `completed`，统计页本周 +2 分钟。
4. 强杀应用（任务管理器）→ 重启 → 恢复为 `interrupted` → 会话历史显示「中断」且时长非 0。
5. 切换深浅色主题，统计页与热力图配色跟随，无硬编码颜色残留。
6. 手柄：`B` 从统计页返回库页，不残留焦点。

## 10. 实施阶段

| 阶段 | 内容 | 出口条件 |
|---|---|---|
| **S1 数据层** | 迁移 0003、`models::PlaySession.origin`、`database/stats.rs` 聚合纯函数、`LastPlayed` 排序 | 9.1 的 #1–#9 全绿 |
| **S2 修正链路** | `add_manual_session` / `update_session_duration` / `delete_session`（含事务回写与 `last_played_at` 重算） | 9.1 的 #10–#15 全绿 |
| **S3 统计页** | `StatsPage` + `useStats` + 空态/加载态 + 手柄映射 + 库页入口 | 手工验收 1、2、5、6 通过 |
| **S4 会话历史** | `GameDetailDialog` 区块、补记对话框、删除确认、休眠差值提示 | 手工验收 3、4 通过 |

每阶段结束照例跑六项：`cargo fmt --check`、`cargo clippy --all-targets`（零警告）、
`cargo test`、`npx tsc --noEmit`、`npm run build`、`npm run tauri build`。

## 11. 已知限制

1. **跨零点不拆分**：单日时长可能超过 24 小时（ADR-22）。
2. **时区变更会改历史归属**：出差改系统时区后，旧数据按新时区重新归日，某天数字会变。
   数据本身（总时长）不受影响。
3. **墙钟与计时不一致**：休眠、待机期间墙钟走、计时不走，会话历史需靠差值提示解释。
4. **手动补记无法区分「真的玩了」与「补错」**：无校验依据，只能靠用户自查。
5. **「全部」区间的图表做了 365 天截断**：更早的会话仍计入总时长，只是不画在图上。
6. **不改开始时间**：只允许改时长，避免破坏归日规则。

## 12. 风险与回滚

| 风险 | 说明 | 缓解 |
|---|---|---|
| 累计值漂移 | 回写逻辑写错会让 `total_play_seconds` 与 `SUM(duration_seconds)` 不一致 | 事务内差值回写 + 单测比对两者；后续可加一致性校验入口 |
| 迁移失败 | 加列 + 加索引在 WAL 库上是轻量操作，但仍有失败可能 | 迁移前由用户手动备份 `game_library.db`；失败时 `run_migrations` 报 `DatabaseError`，应用不启动但不损坏原库 |
| 统计页拖慢启动 | 全量扫描会话 | 仅进入页面时查询；`all` 区间加 365 天上限 |
| 与自定义排序冲突 | 用户误以为切换排序会改拖拽顺序 | `sort_order` 列在 `lastPlayed` 路径上完全不写；文档与 UI 提示明确 |

**回滚方式**：新增列与索引不参与既有逻辑，回退只需移除新命令与新页面；
旧版本程序读新库会忽略 `origin` 列，**前后版本可共存于同一数据库**。
