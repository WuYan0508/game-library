# 游玩统计与排序 · 设计文档（v2.4 候选）

> 状态：**设计稿，待评审**（未开始编码）
> 关联文档：`docs/session-history-design.md`（历史会话与时长修正，ADR-26 ~ ADR-32）、
> `docs/architecture.md`（ADR-01 ~ ADR-19）
> 本文新增决策编号 **ADR-20 ~ ADR-25**，评审通过后与另一文档一并合并进 `architecture.md` §14。
>
> **分工**：本文只负责「统计页的聚合与展示」和「最近游玩排序」。
> 会话记录的读取、分页、补记、改删全部在会话文档里，本文不复述。
> 两文共享同一份数据库变更（迁移 0003），SQL 在本文 §4.1 定义一次。

---

## 1. 背景

两个事实决定了这个需求的形状：

1. **时长数据已经完整存在，但只露了 5%。**
   `play_sessions` 每次会话一行，而 UI 只在卡片上显示 `games.total_play_seconds` 一个总数。
   这周玩了多久、最近是不是比上月少、哪几款吃掉大部分时间 —— 全都答不上来。
2. **`games.last_played_at` 一直在写，但排序里没有它。**
   `settle_and_accumulate` 每次结算都会写 `last_played_at`
   （见 `database/sessions.rs`），`GameSort` 枚举却只有 `name` / `playTime` / `createdAt` / `custom`。

因此本文的工作是**把已采集的时长数据变成可看的视图**，并且顺手补上一个缺了很久的排序值。

## 2. 目标与非目标

### 2.1 目标

| 目标 | 验收标准 |
|---|---|
| 可看 | 统计页给出本周 / 本月 / 全部三个区间的总览、每日趋势、常玩排行、日历热力图 |
| 顺带 | 库页排序新增「最近游玩」，打开即最近一款 |

### 2.2 非目标

- 会话明细列表、补记、删除记录 —— 全部在 `session-history-design.md`。
- 标签 / 收藏 / 分组（另行设计）。
- 数据库备份、导出导入。
- 挂机检测、输入空闲判定。
- 任何联网能力（在线封面、成就、云同步）。

## 3. 决策记录

### ADR-20 统计口径的唯一权威是 `duration_seconds`

`play_sessions` 里有两个时长字段，含义不同，必须区分清楚：

| 字段 | 含义 | 用途 |
|---|---|---|
| `duration_seconds` | 结算时写入的**最终时长**（无偏中断时间） | **统计唯一口径** |
| `tracked_seconds` | 每 10 秒心跳写入的最新快照 | 崩溃恢复依据；`running` 会话的实时展示 |

- 统计、排行、单次最长一律用 `duration_seconds`。
- `status = 'running'` 的会话**不进入任何统计**（尚未结算）；实时数字由 tick 事件提供。

**推论**：`ended_at - started_at` **不等于** `duration_seconds`。前者是墙钟跨度，
后者不含休眠。差值本身不是错误，而是系统有意为之（ADR-05）。

> 会话明细里两个数字都要展示，并在差值超过 120 秒时补一句「期间休眠约 X」——
> 该交互细节见 `session-history-design.md` §7.2。

### ADR-21 聚合在 Rust 侧完成，不依赖 SQLite 时区修饰符

候选方案：

| 方案 | 问题 |
|---|---|
| `SELECT date(started_at, 'localtime') ... GROUP BY 1` | 依赖 SQLite 对 `...Z` 后缀与时区修饰符的解析行为，跨版本有差异；且无法单测 |
| 取出会话行，Rust 侧按本地日期归组 | 数据量可控（见下），逻辑纯函数、可单测 |

**决策**：SQL 只做粗筛（`WHERE started_at >= ?1`），归组、求和、区间裁剪全部在 Rust 完成。

- 聚合函数是纯函数，**时区偏移由调用方注入**，测试固定 +480 分钟：
  ```rust
  pub fn aggregate(
      rows: &[SessionRow],
      tz_offset_minutes: i32,
      now_local: NaiveDate,
      range: StatsRange,
  ) -> PlayStats
  ```
- 数据量估算：一天 10 次会话、三年 ≈ 1.1 万行；单行约 40 字节，全量聚合 < 1 MB。
- 同一个函数也被会话文档的 `dayTotals` 复用，因此**必须保持纯函数**，不读时钟、不读时区。

### ADR-22 跨零点会话整段归属 `started_at` 所在日期

例：22:10 开始、次日 01:02 结束，2h52m。

- **决策**：整段 2h52m 计入 22:10 那一天，不拆分。
- 理由：拆分需要把一次会话变成两条，破坏「一次会话一行」的模型；且深夜跨零点的局
  在感受上属于「那天晚上」。
- 已知影响：某天的日时长可能超过 24 小时（极端情况），UI 不做上限裁剪。
- 该规则同时决定了会话明细的分组方式，两处必须一致。

### ADR-23 「本周」以本地周一 00:00 为界

- **本周**：本地时间本周一 00:00:00 起，至现在。不是「最近 7 天」。
- **本月**：本地时间本月 1 日 00:00:00 起，至现在。
- **全部**：不限起点。
- UI 文案写「本周（周一起）」，避免与「近 7 天」混淆。
- 会话文档的 `list_sessions(range)` 复用同一套区间定义，保证筛选与数字对得上。

### ADR-24 「最近游玩」是独立排序值，方向固定降序

- `GameSort` 新增 `LastPlayed`，白名单值 `lastPlayed`，列名 `last_played_at`。
- **方向固定 `desc`**：SQLite 中 `ORDER BY last_played_at DESC` 会把 `NULL` 排最末，
  正好符合「从未玩过沉底」的直觉。
- **前端选中该项时禁用方向控件**，避免切到 `asc` 后「从未玩过」涌到最前（语义错误）。
- **不覆盖自定义顺序**：`sort_order` 列与 `custom` 枚举完全不动。切到 `lastPlayed`
  只是视图切换，切回 `custom` 时拖拽顺序原样保留。
- 兜底：API 被直接调用传 `asc` 时按升序返回，属可接受行为。

### ADR-25 统计页是第三个页面，不是弹窗

- 现状 `App.tsx` 的 `type Page = "library" | "settings"`。
- 改为 `"library" | "stats" | "sessions" | "settings"`，从库页工具条进入，`onBack` 返回。
- 理由：弹窗承载不下「总览 + 趋势 + 排行 + 热力图」，且手柄导航需要稳定的返回层级。
- 其中 `sessions` 是统计页之上的二级页面（会话文档 ADR-33）：
  `stats → sessions → stats`，不从 `sessions` 直接跳回 `library`。

## 4. 数据模型变更

### 4.1 迁移 0003（两文档共用）

```sql
-- 会话来源：区分应用计时与手动补记（服务于 session-history-design.md ADR-30）
ALTER TABLE play_sessions
  ADD COLUMN origin TEXT NOT NULL DEFAULT 'app'
  CHECK (origin IN ('app', 'manual'));

-- 全库按时间区间取数（统计页与会话时间线都走这条路径）
CREATE INDEX idx_sessions_started ON play_sessions (started_at);
```

- `ALTER TABLE ... ADD COLUMN` 带 `DEFAULT` 对存量行安全，SQLite 会回填 `app`。
- 索引只服务于「全库按时间取数」；单游戏历史仍走已有的
  `idx_sessions_game (game_id, started_at DESC)`。
- 迁移只定义这一次，会话文档引用本节，不重复 SQL。

### 4.2 `models::PlaySession`

新增 `origin: String`，同步 `COLUMNS` 常量与 `from_row`；`Serialize` 输出 camelCase。
统计侧不读这个字段，但模型与前端类型要保持一致。

### 4.3 不改动的部分

- `games` 表结构不变（`total_play_seconds` / `last_played_at` 已够用）。
- `idx_sessions_single_running` 保持不变。

## 5. 接口契约

### 5.1 新增命令（1 个）

| 命令 | 参数 | 返回 | 说明 |
|---|---|---|---|
| `get_play_stats` | `range: "week" \| "month" \| "all"` | `PlayStats` | 统计页主查询 |

一次性返回整页所需数据，不做「卡片一个请求、图表一个请求」的拆分：
区间切换时要同时刷新四处数字，分开请求只会制造中间态不一致。

### 5.2 扩展命令（1 个）

`list_games` / `search_games` 的 `sort` 参数新增白名单值 `lastPlayed`（ADR-24），
其余参数与返回不变。**命令数量与名称不变**。

### 5.3 DTO

```rust
#[derive(Serialize)] #[serde(rename_all = "camelCase")]
pub struct PlayStats {
    pub range: String,                  // "week" | "month" | "all"
    pub total_seconds: i64,             // 区间内总时长
    pub game_count: i64,                // 区间内有会话的游戏数
    pub session_count: i64,             // 区间内会话数
    pub longest_session_seconds: i64,   // 单次最长
    pub average_session_seconds: i64,   // 平均每局 = total / session_count
    pub daily: Vec<DailyPoint>,         // 按本地日期升序，无会话的日期补 0
    pub top_games: Vec<TopGame>,        // 最多 5，按时长降序
    pub library_total_seconds: i64,     // 全库累计
}

pub struct DailyPoint {
    pub date: String,   // YYYY-MM-DD 本地
    pub seconds: i64,
    pub sessions: i64,
}

pub struct TopGame {
    pub game_id: String,
    pub name: String,
    pub icon_path: Option<String>,
    pub cover_path: Option<String>,
    pub seconds: i64,
    pub sessions: i64,
}
```

- `daily` 的长度由区间决定：`week` = 7 天（周一起）、`month` = 当月 1 日至今、
  `all` = 从最早会话到今天（最多截断 365 天，避免极端数据把图拉爆）。
- `averageSessionSeconds` 由后端算，避免前端除零处理分散在组件里。
- `topGames` 带图标 / 封面路径，让排行能直接渲染视觉，不用再按 id 反查。

### 5.4 错误契约

统计只读，错误面很窄：

| 场景 | code | message（面向用户） |
|---|---|---|
| 区间参数非法 | `InvalidArgument` | 不支持的统计区间 |
| 数据库读取失败 | `DatabaseError` | 读取统计数据失败 |

单条脏数据不报错 —— 跳过并记 warn（见 §6.3）。

### 5.5 前端服务层

`services/gameApi.ts` 追加 1 个方法：

```ts
getPlayStats(range: StatsRange): Promise<PlayStats>
```

## 6. 聚合算法

### 6.1 输入

```sql
SELECT started_at, duration_seconds, game_id, status
FROM play_sessions
WHERE status != 'running' AND started_at >= ?1
ORDER BY started_at ASC
```

`?1` 为区间起点的 UTC 字符串（`all` 传空串则不加该条件）。
**不 JOIN games**：聚合只需要 `game_id` 与时长，游戏名在 `topGames` 组装时批量查一次。

### 6.2 步骤

1. 解析 `started_at` 为 `DateTime<Utc>`；解析失败的行跳过并记 warn（铁律：单条损坏不崩溃）。
2. 加偏移 `tz_offset_minutes` 得到本地时间，取 `.date()` 作为归属日（ADR-22）。
3. 只保留 `date >= 区间起始日` 的行；`daily` 用连续日期轴补 0（ADR-23）。
4. 累加 `total_seconds` / `session_count` / `longest_session_seconds`。
5. **按全量 `game_id` 聚合**后再截断 Top 5 —— 否则 `game_count` 会漏掉第 6 名之后的游戏。
6. `average_session_seconds = total / session_count`，`session_count = 0` 时为 0。
7. `topGames` 用一次 `WHERE id IN (...)` 批量补名字与图标，避免 N 次查询。
8. `library_total_seconds` 单独 `SELECT COALESCE(SUM(total_play_seconds), 0) FROM games`，
   不与会话扫描混在一起（它统计的是全库，不受区间影响）。

### 6.3 边界

| 情况 | 行为 |
|---|---|
| 库为空 | `daily` 给出全 0 轴，`topGames` 空，页面走空态 |
| 区间内无会话 | 数值全 0，不报错，不显示「加载失败」 |
| `duration_seconds = 0`（心跳前被杀） | 计入 `session_count`，时长贡献 0 |
| `started_at` 无法解析 | 跳过该行，其余正常 |
| 系统时区变更 | 按当前时区重算归属日，某天数字会变（见 §11） |

## 7. 前端设计

### 7.1 页面结构

```
StatsPage
├─ PageHeader    标题「统计」+ 区间切换（本周 / 本月 / 全部）+「游玩记录」入口 + 返回
├─ MetricRow     4 张指标卡：区间时长 / 本区间游戏数 / 最长单次 / 平均每局
├─ TrendRow      左：每日时长柱状图（周视图 7 列，月视图按周聚合，全部按月聚合）
│                右：常玩排行 Top 5（名字可点 → 打开 GameDetailDialog）
└─ Heatmap       近 60 / 90 天日历热力图，格子 title「12-05 · 2 小时 44 分」
```

- **会话时间线不在本页**：它是从 header 右侧「游玩记录」进入的二级页面，
  页面本身、分页与交互全部由 `session-history-design.md` 定义（其 ADR-33）。
  本文只管「入口按钮存在」这一件事。

- 图表**不引入图表库**：柱子用 flex + 高度百分比，热力图用 CSS grid，与
  `GameCard` / `GameGrid` 一致，不为一张图增加 200 KB 依赖。
- 颜色只用 `--viz-series-1` 一类主题变量，跟随深浅色，不硬编码。
- 柱状图不显示纵轴刻度，只标最高值 —— 这张图的用途是看「哪天多哪天少」，
  不是读精确数字。

### 7.2 入口与导航

- 库页工具条（搜索框右侧）新增「统计」按钮，图标 + 文字，`aria-label="查看游玩统计"`。
- 统计页 header：左侧返回箭头 → `library`；右侧区间切换之后追加「游玩记录」按钮
  → `Page = "sessions"`（会话文档 ADR-33）。这个按钮是**本页唯一**通向时间线的入口。
- 手柄：`B` 返回，`←/→` 切换区间，`A` 在排行上打开对应游戏详情，
  `Y` 打开时间线页。提示条文案同步进 `GamepadHintBar` 的 `stats-page` 层。

### 7.3 排序 UI

- `SORT_OPTIONS` 插入 `{ value: "lastPlayed", label: "最近游玩" }`，排在「添加时间」之后。
- 选中该项时方向控件禁用，`title="最近游玩固定按由近到远排列"`，`order` 内部强制 `desc`。
- `localStorage` 校验白名单补 `lastPlayed`；旧版本存下的值若不在白名单，
  回退到默认 `createdAt`（不要静默变成空列表）。

### 7.4 状态与刷新

| 时机 | 动作 |
|---|---|
| 进入统计页 | 只拉 `get_play_stats(range)`；**不拉会话列表**（那是二级页面的职责） |
| 切换区间 | 重拉，展示骨架屏，不保留旧区间的数字 |
| 收到 `session://ended` | 页面可见则静默重拉；不可见则置脏标记，下次进入重拉 |
| 会话被删除 / 补记 | 由会话文档触发全局刷新，统计页监听同一事件后重拉 |

- 请求竞态用「后发覆盖先发」处理（cleanup 标记），与 `useGames` 一致。
- 统计页首次加载显示骨架屏而非「0 小时」，避免用户误读为数据丢失。

## 8. 交互与文案

| 场景 | 文案 |
|---|---|
| 页面空态 | 「还没有可统计的游玩记录。启动任意游戏一次，这里就会出现数据。」 |
| 区间无数据 | 「这个时间范围内还没有游玩记录」+ 按钮「看全部时间」 |
| 区间切换 | 「本周（周一起）」/「本月」/「全部时间」 |
| 加载失败 | 「读取统计数据失败」+ 按钮「重试」 |
| 鼠标悬停柱形 | 「12-05 · 2 小时 44 分 · 3 次」 |

## 9. 测试计划

### 9.1 Rust 单元测试（≥ 9 条）

| # | 用例 | 断言 |
|---|---|---|
| 1 | 周界：周日 23:59 与周一 00:01 两条会话 | 只有周一那条算入「本周」 |
| 2 | 跨零点：22:10 → 次日 01:02 | 整段计入开始日，`daily` 不拆分 |
| 3 | 空库 | `daily` 长度符合区间且全 0，无 Err |
| 4 | 脏 `started_at` | 跳过该行，其余正常聚合 |
| 5 | `duration_seconds = 0` | 计入会话数，时长 0 |
| 6 | 时区偏移 +480 / −300 同一批数据 | 归属日随偏移变化，总时长不变 |
| 7 | Top 5 截断 | 6 款游戏时只返回 5 条，且 `game_count` 仍为 6 |
| 8 | 平均每局 | `average = total / session_count`；`session_count = 0` 时不为 NaN |
| 9 | `lastPlayed` 排序 | 有值在前（降序），`NULL` 在末 |

### 9.2 手工验收

1. 真实库核对：某游戏 `SUM(duration_seconds)` == `total_play_seconds`。
2. 启动游戏 2 分钟 → 关闭 → 统计页本周 +2 分钟，卡片数字同步。
3. 切换深浅色主题，统计页与热力图配色跟随，无硬编码颜色残留。
4. 手柄：`B` 从统计页返回库页，不残留焦点。
5. 入口：「游玩记录」按钮在区间切换右侧、不与返回箭头挤压；点击进入时间线页，
   返回后回到统计页（不是库页）。
6. 排序：选「最近游玩」→ 上次玩的那款排第一；方向控件不可用。
7. 排序无副作用：切到「最近游玩」再切回「自定义」，长按拖拽排出的顺序原样还在。
8. **联调**（需会话文档 S4 完成）：补记 1 小时 → 统计页数字 +1 小时。

## 10. 实施阶段

| 阶段 | 内容 | 出口条件 |
|---|---|---|
| **S1 数据层** | 迁移 0003、`models::PlaySession.origin`、`database/stats.rs` 聚合纯函数、`LastPlayed` 排序 | 9.1 全绿 |
| **S2 统计页** | `StatsPage` + `useStats` + 指标卡 / 趋势 / 排行 / 热力图 + 骨架屏与空态 + 库页入口 | 手工验收 1–4 通过 |
| **S3 排序入口** | `SORT_OPTIONS` 新增项、方向控件禁用、`localStorage` 白名单 | 手工验收 5、6 通过 |

> 顺序依赖：会话文档的 S1（`list_sessions`）复用本文档迁移 0003 与聚合纯函数，
> 因此**本文档 S1 必须先完成**。

每阶段结束跑六项：`cargo fmt --check`、`cargo clippy --all-targets`（零警告）、
`cargo test`、`npx tsc --noEmit`、`npm run build`、`npm run tauri build`。

## 11. 已知限制

1. **跨零点不拆分**：单日时长可能超过 24 小时（ADR-22）。
2. **时区变更会改历史归属**：改系统时区后旧数据按新时区重新归日，某天数字会变；
   总时长不受影响。
3. **「全部」区间的图表截断到 365 天**：更早的会话仍计入总时长，只是不画在图上。
   会话时间线列表不受此限制。
4. **统计页只读**：修正入口在会话明细里，统计页不提供任何写操作。
5. **排序 `asc` 时 `NULL` 在前**：前端已禁用该组合，但 API 层不做特殊处理。

## 12. 风险与回滚

| 风险 | 说明 | 缓解 |
|---|---|---|
| 统计页拖慢启动 | 全量扫描会话 | 仅在进入页面时查询；`all` 区间加 365 天上限 |
| 与会话文档口径漂移 | 两处各自实现「本周」「归日」，算法分叉 | 聚合纯函数只写一份，会话 `dayTotals` 复用；区间定义写进两份文档并互相引用 |
| 与自定义排序冲突 | 用户误以为切换排序会改拖拽顺序 | `sort_order` 在 `lastPlayed` 路径上完全不写；UI 文案写明 |
| 聚合纯函数被改成读时钟 | 后来者图省事直接 `Local::now()`，单测失效 | 签名强制注入 `tz_offset_minutes` 与 `now_local`；注释说明原因 |

**回滚方式**：新增列与索引不参与既有逻辑；删除 `get_play_stats`、统计页与排序项即可回退。
旧版本程序读新库会忽略 `origin` 列，**前后版本可共存**。
