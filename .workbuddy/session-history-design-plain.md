---
title: session-history-design
---

# 
  历史会话与记录修正 · 设计文档（v2.4 候选）

> 
  

    状态：设计稿，待评审（未开始编码）\
    关联文档：`docs/play-stats-design.md`（统计页与「最近游玩」排序，ADR-20 ~ ADR-25）、\
    `docs/architecture.md`（ADR-01 ~ ADR-19）\
    本文新增决策编号 ADR-26 ~ ADR-34，评审通过后与统计文档一并合并进 `architecture.md` §14。
  

  

    分工：本文只负责「会话记录的读取与修正」；统计页的聚合、图表、排序不在本文范围，\
    见统计文档。两文共享同一份数据库变更（迁移 0003），由统计文档定义 SQL。
  

---

## 
  1. 背景

  三个事实：

- 
  会话记录写得很勤，读不回来。\
  每次游玩结束，`settle_and_accumulate` 都会把 `ended_at` / `duration_seconds` /\
  `status` 落到 `play_sessions`，但应用内没有任何入口能读到这些行。

- 
  时长记错了，用户无从确认。\
  卡片上只有一个 `total_play_seconds`。用户看到「累计 37 小时」觉得不对时，\
  无法回答「是哪一次记错了」——因为看不到明细。

- 
  `stop_tracking` 只能停表，不能改数。\
  唯一能干预计时的动作是「停止计时」，它把当前会话结算成 `interrupted`，\
  但已经记错的历史记录既看不到，也没法作废。

  因此本文的目标不是「加一个列表」，而是让时长数据变成可追溯、可纠正的数据。

## 
  2. 目标与非目标

### 
  2.1 目标

  
    
      

        目标
      
    

    
      

        验收标准
      
    
  

  
    
      

        可回溯
      
    

    
      

        时间线页按日期倒序，可筛区间与游戏，回答「我最近都玩了什么」
      
    
  

  
    
      

        可查
      
    

    
      

        任一游戏的会话历史可列出，含时段、时长、状态、来源（计时 / 补记）
      
    
  

  
    
      

        可纠正
      
    

    
      

        可补记漏掉的游玩、可删除记错的记录
      
    
  

  
    
      

        账实相符
      
    

    
      

        任何删除 / 补记后，`games.total_play_seconds` 与 `SUM(duration_seconds)` 保持一致
      
    
  

### 
  2.2 非目标

  不改单条会话的任何字段：既不改开始时间，也不改时长（ADR-34）。\
  修正方式是「删除 + 补记」。

  不做编辑历史 / 撤销栈：一次删除就是终态。

  不做批量操作：本轮只支持单条删除。

  不做数据导出：导出另行设计。

  不碰游戏文件：删除只删库内记录（铁律 #2）。

## 
  3. 决策记录

### 
  ADR-26 全库时间线与单游戏明细共用一条命令

  两者差异只是「多一个 `game_id` 过滤」，排序、分页、DTO 完全一致。

  决策：只提供 `list_sessions`，`gameId` 可选；不提供 `list_game_sessions`。

  理由：两个命令意味着两套游标逻辑与两套边角行为（区间边界、空结果、分页末尾），\
  分叉只是时间问题，而它们本来就会一起被改。

  代价：单游戏明细也要传 `range`（固定 `all`），参数上略显冗余。

### 
  ADR-27 `running` 会话不进分页结果

  决策：`list_sessions` 一律过滤 `status != 'running'`；正在游玩的状态由\
  `get_active_sessions`（已有命令）+ `session://tick` 事件单独渲染成一条状态条。

  理由一：游标分页基于 `started_at` 静态排序。若把实时行塞进列表，它的时长随 tick 增长，\
  而位置固定在顶部，与该行所处分组的日期自相矛盾。

  理由二：`running` 会话的 `duration_seconds` 恒为 0（尚未结算），混进列表会制造\
  「一条 0 分钟的记录」，也让统计口径（ADR-20）变脏。

  推论：不为 `running` 设计编辑 / 删除按钮。用户想干预就点「停止计时」，\
  结算后它变成一条 `interrupted` / `completed` 记录，再走本文档的修正路径。

### 
  ADR-28 游标分页，不用 `OFFSET`

  决策：`list_sessions` 用 `(started_at, id)` 游标，不用 `OFFSET`。

  理由：游玩过程中会不断插入新会话。`OFFSET` 分页时，新行插入会让「已翻过的页」\
  整体位移，导致翻页出现重复项或漏项。

  游标编码 `"|"`，前端原样回传，不解析、不拼接。

  带 `id` 的原因：同一秒可能有多条会话（手动补记时常见），只按 `started_at`\
  比较会漏掉同秒其他行。

  不用行值比较 `(a,b) 
  分页会切断某一天的记录。若分组头部只对本页求和，「12-05 共 2 小时 44 分」会随翻页变化，\
  用户会以为数据在跳。

  决策：每页额外查一次本页日期范围内的全量数据，算出 `dayTotals` 一并返回。

  成本：范围最多覆盖本页涉及的几天，行数与一页相当，可忽略。

  推论：`dayTotals` 可能包含本页之外的记录，因此它不等于 `items` 的求和 ——\
  这点必须写进代码注释，否则下一个人会「优化」掉这次查询。

### 
  ADR-30 手动补记用 `origin` 列标记，不伪造进程信息

  `play_sessions` 的 `process_id` / `process_start_identity` 都是 `NOT NULL`，\
  手动补记没有真实进程可填。两种做法：

  
    
      

        方案
      
    

    
      

        评价
      
    
  

  
    
      

        填 `process_id = 0`、identity = `'manual'`，靠魔法值识别
      
    

    
      

        隐式约定，日后必然误读；查询里到处出现 `pid != 0`
      
    
  

  
    
      

        迁移新增 `origin TEXT NOT NULL DEFAULT 'app' CHECK (origin IN ('app','manual'))`
      
    

    
      

        显式语义，可筛选、可统计补记占比；存量行自动回填 `app`
      
    
  

  决策：新增列。补记记录里 `process_id = 0`、`process_start_identity = 'manual'`\
  仅作占位，代码注释必须写明「对 manual 记录无意义」。

### 
  ADR-31 删除必须同事务回写累计值

  `games.total_play_seconds` 是 `SUM(duration_seconds)` 的物化缓存，任何写入都可能让它漂移。

  ```
  delta = -该会话的 duration_seconds
  DELETE FROM play_sessions WHERE id = ? AND status != 'running'
  UPDATE games SET total_play_seconds = total_play_seconds + delta
    WHERE id = (SELECT game_id FROM play_sessions WHERE id = ?)
  ```

  必须在 `Db::with_tx` 内完成，中途失败整体回滚。\
  由于本文档不支持改时长（ADR-34），回写只有「减法」一条路径，没有差值为正的分支。

  约束：

  若回写后 `total_play_seconds + delta 
  删除会话后，若它是该游戏最后一次会话，重算最近游玩时间：

  
    ```sql
    UPDATE games SET last_played_at = (
      SELECT MAX(ended_at) FROM play_sessions
      WHERE game_id = ?1 AND status != 'running'
    ) WHERE id = ?1
    ```
  

  只允许删除 `status != 'running'` 的会话。

### 
  ADR-32 单游戏明细复用 `SessionRow`

  时间线页与单游戏明细共用同一个行组件 `SessionRow`，只在「是否显示游戏名 / 图标」\
  上分叉。两套样式必然随时间漂移。

  单游戏明细不受统计页区间影响：详情里要看的是「这款游戏的全部历史」，\
  而不是「本周」。因此固定传 `range: "all"`。

  时间线页则继承统计页进入时的区间，页内仍可切换。

### 
  ADR-33 全库时间线是二级页面，不是统计页的第五个区块

  入口：统计页 header 右侧、区间切换按钮之后，一个「游玩记录」按钮。

  落点：整页切换（`Page = "library" | "stats" | "sessions" | "settings"`），\
  标题「游玩记录」+ 返回箭头 → 回 `stats`（不回 `library`）。

  理由一：统计页已有 4 个区块，时间线排第 5 个要滚过指标卡、趋势、排行、热力图。\
  而「我最近玩了什么」是高频动作，不该藏在最底部。

  理由二：整页高度比分页区块更适合承载连续翻页，且不会与统计页的滚动位置互相干扰。

  继承区间：进入时沿用统计页当前 `range`。用户刚看完「本周 34 小时」，\
  点进来看本周明细是连续动作；页内仍保留区间切换与游戏筛选。

### 
  ADR-34 不提供「修改单条会话时长」

  决策：不做 `update_session_duration`，也没有「改时长」入口。\
  修正一条错误记录的唯一方式是「删除 + 补记」。

  理由一：改时长本质是「这条记录错了」。正确动作是作废重建；直接改数值会留下一条\
  `origin = app` 但时长由人工填写的记录 —— 来源与数值自相矛盾，口径就脏了。

  理由二：少一个命令、少一个对话框、少一条回写分支（ADR-31 只剩减法）。

  理由三：「删除 + 补记」产出的记录带 `origin = manual`，可追溯、可统计。

  代价：改一条 3 小时的记录要两步操作。因此删除确认里必须写明\
  「如需修正时长，删除后重新补记」。

  已知限制：这意味着用户无法「只改一点点」—— 见 §11。

## 
  4. 数据模型变更

### 
  4.1 迁移 0003（与统计文档共用，SQL 见该文档 §4.1）

  本文档依赖其中两项：

  ```sql
  ALTER TABLE play_sessions
    ADD COLUMN origin TEXT NOT NULL DEFAULT 'app'
    CHECK (origin IN ('app', 'manual'));

  CREATE INDEX idx_sessions_started ON play_sessions (started_at);
  ```

  `ALTER TABLE ... ADD COLUMN` 带 `DEFAULT` 对存量行安全，SQLite 会回填 `app`。

  索引服务于「全库按时间取数」；单游戏历史仍走已有的 `idx_sessions_game`\
  （`(game_id, started_at DESC)`），两条路径各用各的。

### 
  4.2 `models::PlaySession`

  新增 `origin: String`，同步 `COLUMNS` 常量与 `from_row`。`Serialize` 输出 camelCase，\
  前端类型加 `origin: "app" | "manual"`。

### 
  4.3 手动补记的字段约定

  
    
      

        字段
      
    

    
      

        补记时的值
      
    

    
      

        说明
      
    
  

  
    
      

        `status`
      
    

    
      

        `completed`
      
    

    
      

        补记的是一次已发生的游玩，不可能是 `running`
      
    
  

  
    
      

        `origin`
      
    

    
      

        `manual`
      
    

    
      

        区分来源的唯一依据
      
    
  

  
    
      

        `started_at`
      
    

    
      

        用户选定的日期 + 时间（转 UTC）
      
    

    
      

        分组归属按此字段（ADR-22 口径）
      
    
  

  
    
      

        `ended_at`
      
    

    
      

        `started_at + duration_seconds`
      
    

    
      

        墙钟；补记没有休眠概念，两者相等
      
    
  

  
    
      

        `duration_seconds`
      
    

    
      

        用户输入
      
    

    
      

        统计口径
      
    
  

  
    
      

        `tracked_seconds`
      
    

    
      

        同 `duration_seconds`
      
    

    
      

        保持两列一致，避免下游读到 0
      
    
  

  
    
      

        `process_id`
      
    

    
      

        `0`
      
    

    
      

        占位，无语义
      
    
  

  
    
      

        `process_start_identity`
      
    

    
      

        `"manual"`
      
    

    
      

        占位，无语义
      
    
  

### 
  4.4 不改动的部分

  `games` 表结构不变（`total_play_seconds` / `last_played_at` 已够用）。

  `idx_sessions_single_running` 不变：补记写 `completed`，不触发该约束。

## 
  5. 接口契约

### 
  5.1 命令（3 个）

  
    
      

        命令
      
    

    
      

        参数
      
    

    
      

        返回
      
    

    
      

        说明
      
    
  

  
    
      

        `list_sessions`
      
    

    
      

        `range, gameId?, before?, limit?`
      
    

    
      

        `SessionPage`
      
    

    
      

        时间线页 / 单游戏明细共用
      
    
  

  
    
      

        `add_manual_session`
      
    

    
      

        `gameId, startedAt, durationSeconds`
      
    

    
      

        `SessionListItem`
      
    

    
      

        手动补记
      
    
  

  
    
      

        `delete_session`
      
    

    
      

        `sessionId`
      
    

    
      

        `DeleteSessionResult`
      
    

    
      

        删会话并回写累计
      
    
  

  不提供 `update_session_duration`（ADR-34）：已有记录不可改写时长，只允许删除后补记。

  参数细节：

  `range`：`"week" | "month" | "all"`，语义与统计文档 ADR-23 一致（本地周一为界）。

  `gameId`：缺省 = 全库；给出则只看该游戏。

  `before`：游标，格式 `"|"`；缺省 = 第一页。

  `limit`：默认 20，上限 100，非法值夹到边界（不报错）。

### 
  5.2 DTO

  ```rust
  #[derive(Serialize)] #[serde(rename_all = "camelCase")]
  pub struct SessionPage {
      pub items: Vec,
      /// 下一页游标；`None` 表示没有更多。
      pub next_before: Option,
      /// 本页涉及日期的**全量**当日小计（含本页之外的同日记录，见 ADR-29）。
      pub day_totals: Vec,
  }

  pub struct DayTotal {
      pub date: String,      // YYYY-MM-DD，本地时区
      pub seconds: i64,
      pub sessions: i64,
  }

  pub struct SessionListItem {
      pub id: String,
      pub game_id: String,
      /// 跨游戏时间线要显示是哪款游戏，因此内联游戏快照（JOIN games 一次取回）。
      pub game_name: String,
      pub icon_path: Option,
      pub cover_path: Option,
      pub started_at: String,          // UTC ISO8601
      pub ended_at: Option,    // UTC ISO8601
      pub local_date: String,          // YYYY-MM-DD 本地，前端直接用作分组键
      pub duration_seconds: i64,       // 统计口径（无偏计时）
      pub wall_clock_seconds: i64,     // ended_at - started_at，仅展示
      pub status: String,              // completed | interrupted
      pub origin: String,              // app | manual
  }

  pub struct DeleteSessionResult {
      /// 被删除的那条记录，便于前端展示「累计减少 X」。
      pub removed: SessionListItem,
      /// 删除后该游戏的累计时长。
      pub total_play_seconds: i64,
      /// 是否因删除最后一次会话而回退了最近游玩时间。
      pub last_played_rewound: bool,
  }
  ```

  `localDate` 与 `wallClockSeconds` 都由后端算，前端不重复解析时区。

  `status` 不包含 `running`（ADR-27）。

### 
  5.3 错误契约

  沿用现有 `AppErrorCode`，不新增枚举值：

  
    
      

        场景
      
    

    
      

        code
      
    

    
      

        message（面向用户）
      
    
  

  
    
      

        会话不存在
      
    

    
      

        `NotFound`
      
    

    
      

        找不到该会话记录
      
    
  

  
    
      

        补记时长越界（\ 24 小时）
      
    

    
      

        `InvalidArgument`
      
    

    
      

        补记时长需在 1 分钟到 24 小时之间
      
    
  

  
    
      

        补记开始时间在未来
      
    

    
      

        `InvalidArgument`
      
    

    
      

        开始时间不能晚于现在
      
    
  

  
    
      

        试图删除 `running` 会话
      
    

    
      

        `InvalidArgument`
      
    

    
      

        该游戏正在计时，请先停止计时
      
    
  

  
    
      

        回写导致累计值为负
      
    

    
      

        `InvalidArgument`
      
    

    
      

        累计时长与会话记录不一致，请先运行一致性校验
      
    
  

  
    
      

        数据库写入失败
      
    

    
      

        `DatabaseError`
      
    

    
      

        保存会话记录失败
      
    
  

### 
  5.4 前端服务层

  `services/gameApi.ts` 追加 3 个方法（组件不直接 invoke）：

  ```ts
  listSessions(query: {
    range: StatsRange;
    gameId?: string;
    before?: string;
    limit?: number;
  }): Promise

  addManualSession(input: {
    gameId: string;
    startedAt: string;        // UTC ISO8601
    durationSeconds: number;
  }): Promise

  deleteSession(sessionId: string): Promise
  ```

## 
  6. 查询与分页

### 
  6.1 列表查询

  ```sql
  SELECT s.id, s.game_id, g.name, g.icon_path, g.cover_path,
         s.started_at, s.ended_at, s.duration_seconds, s.status, s.origin
  FROM play_sessions s
  JOIN games g ON g.id = s.game_id
  WHERE s.status != 'running'
    AND (?1 = '' OR s.started_at >= ?1)                    -- 区间起点，all 传空串
    AND (?2 = '' OR s.game_id = ?2)                        -- 可选：单游戏
    AND (?3 = '' OR s.started_at 
  取 `limit + 1` 行来判断「是否还有下一页」，避免额外的 `COUNT(*)`。

  返回时截掉多余一行，用被截掉那行的 `(started_at, id)` 作为 `nextBefore`。

### 
  6.2 `dayTotals`

  ```sql
  SELECT started_at, duration_seconds FROM play_sessions
  WHERE status != 'running'
    AND started_at >= ?1 AND started_at 
  
    
      

        情况
      
    

    
      

        行为
      
    
  

  
    
      

        无任何记录
      
    

    
      

        `items` 空、`nextBefore` 为 `None`、`dayTotals` 空；前端走空态
      
    
  

  
    
      

        恰好 `limit` 条且无更多
      
    

    
      

        `nextBefore` 必须为 `None`（用 `limit + 1` 判定）
      
    
  

  
    
      

        `started_at` 无法解析（脏数据）
      
    

    
      

        跳过该行并记 warn，不阻断整页
      
    
  

  
    
      

        游标格式非法
      
    

    
      

        视为第一页，不报错（前端不该因此崩）
      
    
  

  
    
      

        `ended_at` 为 `NULL`（脏数据）
      
    

    
      

        `wallClockSeconds` 用 `started_at + duration_seconds` 兜底
      
    
  

  
    
      

        `duration_seconds = 0`
      
    

    
      

        正常返回，前端显示「不足 1 分钟」
      
    
  

## 
  7. 前端设计

### 
  7.1 时间线页（二级页面）

  定位：回答「我最近都玩了什么」。跨游戏、按日期倒序，只读（不含删除 / 补记）。

  入口：统计页 header 右侧、区间切换按钮之后，一个「游玩记录」按钮（ADR-33），\
  `aria-label="查看游玩记录"`。不放在页面底部 —— 那里要滚过四个区块才看得到。

  落点：整页切换 `Page = "sessions"`，标题「游玩记录」+ 返回箭头 → 回 `stats`\
  （不回 `library`，保持层级）。

  继承区间：进入时沿用统计页当前 `range`；页内切换只影响本页，不写回统计页。

  筛选：本页区间切换 + 游戏筛选下拉（「全部游戏」/ 具体游戏）。\
  筛选变化时清空游标、回到第一页，避免旧游标落在新结果集中间。

  分组：按 `localDate` 倒序，组头一段三段式：`12-05 周六` · `共 2 小时 44 分` · `3 次`。\
  数字取 `dayTotals`（ADR-29），翻页时不变。

  组内行：`游戏图标 20px` · 游戏名 · `21:04 → 23:48` · 时长 · 状态徽章。\
  图标复用 `Cover` 的三级降级（图标 → 封面 → SVG 占位），不新写一套。

  点击行为：点整行 → 打开该游戏的 `GameDetailDialog`，并滚动到「游玩记录」区块。\
  该区块展示的是这款游戏的全部记录，不是时间线里那一天 —— 标题写明\
  「巫师 3：狂猎 · 全部 26 次」，避免误解。

  分页：首屏 20 条，底部「加载更多」按钮；没有更多时按钮消失，显示「已显示全部记录」。\
  不做滚动自动加载：滚动追加 DOM 会让手柄焦点丢失。

  正在游玩：存在活动会话时，在分组之上固定一条\
  「正在游玩：巫师 3 · 已 12 分钟」（数据来自 `get_active_sessions`，不混进分页）。

  空态：「这个时间范围内还没有游玩记录」+「看全部时间」快捷按钮。

### 
  7.2 单游戏明细（`GameDetailDialog` 内）

  定位：回答「这款游戏我什么时候玩的」，并提供删除与补记。\
  不提供改时长（ADR-34）。

  位置：详情对话框底部，标题「游玩记录（26 次）」。默认展开前 3 条，其后是\
  「展开全部 26 次」—— 完全折叠时用户发现不了这里有什么。

  数据：`listSessions({ gameId, range: "all", limit: 20 })`（ADR-32）。

  复用：与时间线页共用 `SessionRow`，只在「是否显示游戏名 / 图标」上分叉。

  行内操作（hover 或键盘聚焦时出现，始终在 DOM 中以保证 Tab 可达）：

  
    `删除` → 二次确认（文案见下）
  

  顶部实时条：该游戏正在计时时显示「正在游玩 · 已 12 分钟」+「停止计时」。

  底部：`＋ 补记一次游玩`。

  删除确认文案（四句必须都在 —— 因为这是唯一的修正手段）：

> 
  

    删除「12-05 周六 21:04 · 2 小时 44 分」这条记录？\
    该游戏的累计时长会同步减少 2 小时 44 分；若这是最后一次记录，最近游玩时间将回退。\
    如需修正时长，删除后重新补记即可。\
    不会删除任何游戏文件。
  

### 
  7.3 补记对话框（`AddSessionDialog`）

  
    
      

        字段
      
    

    
      

        默认值
      
    

    
      

        校验
      
    
  

  
    
      

        日期
      
    

    
      

        今天
      
    

    
      

        不得晚于今天
      
    
  

  
    
      

        开始时间
      
    

    
      

        当前时间 − 1 小时
      
    

    
      

        日期为今天时，不得晚于当前时刻
      
    
  

  
    
      

        时长
      
    

    
      

        1 小时
      
    

    
      

        1 分钟 ≤ 时长 ≤ 24 小时；小时 0–23、分钟 0–55、步进 5
      
    
  

  
    
      

        预览
      
    

    
      

        —
      
    

    
      

        「将记为 12-05 21:04 → 22:34，共 1 小时 30 分」
      
    
  

  Enter 提交；校验失败在字段下方就地提示，不弹 toast。

  成功后关闭对话框、toast「已补记 1 小时 30 分」、刷新会话列表与库列表。

  底部一行灰色提示：「实际时长与墙钟跨度不一致是正常的 —— 休眠期间不计时。」

### 
  7.4 状态与刷新

  
    
      

        时机
      
    

    
      

        动作
      
    
  

  
    
      

        进入统计页
      
    

    
      

        只拉 `get_play_stats`，不拉会话
      
    
  

  
    
      

        点「游玩记录」进入时间线页
      
    

    
      

        按统计页当前 `range` 拉第一页
      
    
  

  
    
      

        时间线页切区间 / 改游戏筛选
      
    

    
      

        清游标、回到第一页，骨架屏
      
    
  

  
    
      

        「加载更多」
      
    

    
      

        用 `nextBefore` 追加，不清空已有列表，按钮 loading
      
    
  

  
    
      

        展开某游戏详情
      
    

    
      

        懒加载该游戏会话（`range = all`）
      
    
  

  
    
      

        补记 / 删除成功
      
    

    
      

        重拉当前列表 + 统计数字 + 库列表 `reload()`
      
    
  

  
    
      

        收到 `session://ended`
      
    

    
      

        当前页可见则静默重拉，不可见则置脏标记
      
    
  

  请求竞态用「后发覆盖先发」处理（cleanup 标记），与 `useGames` 一致。

### 
  7.5 入口与手柄

  时间线页入口：统计页 header 右侧「游玩记录」按钮。

  单游戏明细入口：卡片 → 详情对话框（已有路径，不新增）。

  时间线页手柄：`↑/↓` 行间移动，`A` 打开游戏详情，`B` 返回统计页，`←/→` 切区间。

  统计页手柄新增：`Y` 打开时间线页（与「游玩记录」按钮等价）。\
  提示条文案同步进 `GamepadHintBar` 的 `stats-page` 层。

## 
  8. 交互与文案

  
    
      

        场景
      
    

    
      

        文案
      
    
  

  
    
      

        补记成功
      
    

    
      

        「已补记 1 小时 30 分」
      
    
  

  
    
      

        删除成功
      
    

    
      

        「已删除该次记录，累计时长已同步减少 2 小时 44 分」
      
    
  

  
    
      

        删除最后一条
      
    

    
      

        追加「该游戏的最近游玩时间已回退到上一次记录」
      
    
  

  
    
      

        分组头
      
    

    
      

        「12-05 周六 · 共 2 小时 44 分 · 3 次」
      
    
  

  
    
      

        区间空态
      
    

    
      

        「这个时间范围内还没有游玩记录」+ 按钮「看全部时间」
      
    
  

  
    
      

        加载到底
      
    

    
      

        「已显示全部记录」
      
    
  

  
    
      

        休眠差值
      
    

    
      

        「期间休眠 / 待机约 1 小时 20 分（不计入时长）」
      
    
  

  
    
      

        不足一分钟
      
    

    
      

        「不足 1 分钟」
      
    
  

## 
  9. 测试计划

### 
  9.1 Rust 单元测试（≥ 14 条）

  
    
      

        #
      
    

    
      

        用例
      
    

    
      

        断言
      
    
  

  
    
      

        1
      
    

    
      

        补记写入
      
    

    
      

        `origin='manual'`、`status='completed'`、`duration` 与 `tracked` 一致
      
    
  

  
    
      

        2
      
    

    
      

        补记累加
      
    

    
      

        事务后 `total_play_seconds` 增加等量
      
    
  

  
    
      

        3
      
    

    
      

        补记时长越界（0 / 25 小时）
      
    

    
      

        `InvalidArgument`，库未变
      
    
  

  
    
      

        4
      
    

    
      

        补记开始时间在未来
      
    

    
      

        `InvalidArgument`
      
    
  

  
    
      

        5
      
    

    
      

        删除会话
      
    

    
      

        会话消失，累计值减去该段
      
    
  

  
    
      

        6
      
    

    
      

        删除最后一次会话
      
    

    
      

        `last_played_at` 回退到上一条；`last_played_rewound = true`
      
    
  

  
    
      

        7
      
    

    
      

        删除 `running` 会话
      
    

    
      

        `InvalidArgument`，库未修改
      
    
  

  
    
      

        8
      
    

    
      

        回写导致负数
      
    

    
      

        `InvalidArgument` 且事务回滚（会话保持原值）
      
    
  

  
    
      

        9
      
    

    
      

        游标分页：25 条
      
    

    
      

        首屏 20 + 次屏 5，并集无重复、无遗漏
      
    
  

  
    
      

        10
      
    

    
      

        同秒多条会话
      
    

    
      

        游标带 `id`，翻页不漏行
      
    
  

  
    
      

        11
      
    

    
      

        `gameId` 过滤
      
    

    
      

        只返回该游戏；`dayTotals` 也只统计该游戏
      
    
  

  
    
      

        12
      
    

    
      

        `dayTotals` 跨页稳定
      
    

    
      

        某天 3 条分散两页，两页组头合计都为 3 条之和
      
    
  

  
    
      

        13
      
    

    
      

        `running` 不出现
      
    

    
      

        任意页结果都不含 `running`
      
    
  

  
    
      

        14
      
    

    
      

        游标格式非法
      
    

    
      

        退化为第一页，不报错
      
    
  

### 
  9.2 手工验收

- 
  真实库核对：某游戏 `SUM(duration_seconds)` == `total_play_seconds`。

- 
  补记 1 小时 → 卡片总时长 +1 小时、统计页 +1 小时、「最近游玩」跳到最前。

- 
  启动游戏 2 分钟 → 关闭 → 历史出现一条 `completed`，统计页本周 +2 分钟。

- 
  强杀应用 → 重启 → 恢复为 `interrupted`，历史显示「中断」且时长非 0。

- 
  删除最后一条会话 → 累计减少、最近游玩时间回退、游戏文件仍在。

- 
  时间线：本周筛选只显示本周；切「全部」能看到更早；组头合计与当天实际一致。

- 
  时间线：选某游戏后只剩该游戏记录，切回全部恢复；切筛选后回到第一页。

- 
  入口层级：统计页点「游玩记录」进入时间线页 → `B` 或返回箭头回到统计页（不是库页）。

- 
  手柄：`↑/↓` 移动不丢焦点；统计页 `Y` 能直接打开时间线页。

## 
  10. 实施阶段

  
    
      

        阶段
      
    

    
      

        内容
      
    

    
      

        出口条件
      
    
  

  
    
      

        S1 查询层
      
    

    
      

        `list_sessions`（游标 + 双筛选 + `limit + 1` 判定 + `day_totals`）、`SessionPage` DTO
      
    

    
      

        9.1 的 #9–#14 全绿
      
    
  

  
    
      

        S2 删除与补记
      
    

    
      

        `add_manual_session` / `delete_session`（事务回写 + `last_played_at` 重算）
      
    

    
      

        9.1 的 #1–#8 全绿
      
    
  

  
    
      

        S3 时间线页
      
    

    
      

        `SessionHistoryPage` + 统计页入口 + `SessionRow` + 日期分组 + 加载更多 + 双筛选 + 实时条
      
    

    
      

        手工验收 6、7 通过
      
    
  

  
    
      

        S4 单游戏明细
      
    

    
      

        详情内区块（默认展开 3 条）、删除确认、补记对话框、休眠差值提示
      
    

    
      

        手工验收 2、3、4、5 通过
      
    
  

> 
  

    依赖：`origin` 列与索引来自统计文档的迁移 0003，S1 开始前必须先跑通该迁移。
  

  每阶段结束跑六项：`cargo fmt --check`、`cargo clippy --all-targets`（零警告）、\
  `cargo test`、`npx tsc --noEmit`、`npm run build`、`npm run tauri build`。

## 
  11. 已知限制

- 
  不支持修改单条时长：只能「删除 + 补记」（ADR-34）。改一条 3 小时的记录要两步操作，\
  且补记后 `origin` 会变成 `manual` —— 这是有意保留的痕迹。

- 
  补记无法验证真伪：系统没有依据判断「真玩了 3 小时」还是「补错了」。

- 
  不做无限滚动：长列表需反复点「加载更多」，这是为保住手柄焦点的取舍。

- 
  筛选不持久化：离开时间线页再进入，总是「统计页当前区间 + 全部游戏」。

- 
  跨零点整段归属开始日（统计文档 ADR-22）：某天合计可能超过 24 小时。

- 
  删除无审计痕迹：删掉就没了，不保留「曾经有过这条记录」的信息。

## 
  12. 风险与回滚

  
    
      

        风险
      
    

    
      

        说明
      
    

    
      

        缓解
      
    
  

  
    
      

        累计值漂移
      
    

    
      

        回写写错会让 `total_play_seconds` 与 `SUM(duration_seconds)` 不一致
      
    

    
      

        事务内差值回写；单测逐一比对两者
      
    
  

  
    
      

        分页漏项
      
    

    
      

        游标缺 `id`、排序不稳定会导致翻页重复或丢行
      
    

    
      

        游标编码带 `id`；`ORDER BY started_at DESC, id DESC` 稳定排序；单测覆盖
      
    
  

  
    
      

        `dayTotals` 被「优化」掉
      
    

    
      

        后来者以为它是本页求和，删掉那次查询
      
    

    
      

        ADR-29 + 代码注释写明「可能含本页外记录」
      
    
  

  
    
      

        误删会话
      
    

    
      

        用户点错，累计值减少且无法恢复
      
    

    
      

        二次确认四句话，其中一句告知「修正请删除后补记」；本轮不做撤销栈（限制 6）
      
    
  

  
    
      

        「只能删不能改」被当缺陷
      
    

    
      

        后续维护者加上 `update_session_duration`「补全功能」
      
    

    
      

        ADR-34 写明三条理由；`origin` 语义会因此变脏
      
    
  

  回滚方式：新增列与索引不参与既有逻辑；删除 3 个命令与相关 UI 即可回退。\
  旧版本程序读新库会忽略 `origin` 列，前后版本可共存。

KS_DOC_REVIEWS	sHmCDbCC83q56kIHW2YHU1	110701	https://www.workbuddy.cn/space/d/sHmCDbCC83q56kIHW2YHU1
