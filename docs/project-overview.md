# 游戏库（GameLibrary）项目总结报告

> 版本：**2.4.0** · 报告日期：2026-12-15 · 仓库：[WuYan0508/game-library](https://github.com/WuYan0508/game-library)
> 数据来源：当前工作区代码（commit `e1525b1`）、`docs/` 设计文档与 2026-12-15 实测测试结果。

---

## 1. 项目概述

**定位**：Windows 桌面个人游戏库。把手动导入和自动发现两条通道结合起来，把散落各处的游戏统一到一个本地库里：可导入 `.exe` / `.lnk`、自定义名称与封面、应用内一键启动，并统计**仅由本应用启动**的游玩时长。

**产品原则**（贯穿全部实现）：

| 原则 | 含义 |
|---|---|
| 本地优先 | 数据存本机 SQLite；不做账号、云同步、社区；唯一联网点是「检查更新」（GitHub Releases） |
| 不碰用户文件 | 移除游戏只删库内记录与应用自管的封面/图标，**绝不删除或修改原始游戏文件** |
| 免管理员 | 日常使用不需要管理员权限；只有「内存优化」通过提权子进程按需执行 |
| 单实例 | 重复启动自动唤醒已运行窗口 |
| 远端可验证 | 发布走 NSIS 安装包 + 签名更新（`latest.json`），应用内可直接升级 |

当前状态：**P0–P8 基线已完成并验证，1.x / 2.x 持续迭代到 2.4.0**；`cargo test --lib` 实测 183 通过 / 0 失败 / 4 忽略。

---

## 2. 技术栈

| 层 | 选型 | 版本 | 说明 |
|---|---|---|---|
| 应用外壳 | Tauri | 2 | features：`protocol-asset`、`tray-icon` |
| 前端框架 | React + TypeScript | 19 / 6 | Vite 8 构建（`@vitejs/plugin-react`） |
| 后端 | Rust | edition 2024 | `src-tauri`，47 个源文件 |
| 数据库 | rusqlite（bundled）+ rusqlite_migration | 0.40 / 2.6 | SQLite 随之编译，无外部依赖 |
| Windows API | `windows` crate | 0.62 | 进程、Shell、GDI、注册表等 |
| 图像 | `image`（png/jpeg/webp/ico） | 0.25 | 图标与封面解码/编码 |
| 时间 | `chrono` | 0.4 | UTC 存储 + 本地展示 |
| 异步 | `tokio`（time） | 1.x | 计时轮询与定时任务 |
| Tauri 插件 | dialog / log / opener / autostart / updater / process / single-instance | 2 | 文件选择、日志、打开目录、自启、更新、退出、单实例 |

前端零运行时依赖：无路由库、无状态管理库、无图表库；图表全部用原生 CSS 实现（flex 柱状 + grid 热力图）。

---

## 3. 系统架构

### 3.1 分层结构

```
┌────────────────────────────────────────────────────────────┐
│  前端（WebView2 / React + TS）                              │
│   pages      LibraryPage · StatsPage · SessionsPage ·       │
│              SettingsPage                                   │
│   components 18 个（GameGrid / GameCard / 各 Dialog /       │
│              SessionRow / GamepadHintBar / Cover / Toast …） │
│   hooks      useGames · useSessions · useStats ·             │
│              useGamepadDialog                               │
│   services   gameApi（唯一 invoke 出口）· gamepad ·          │
│              updater · theme · toastStore · errorMessages    │
└───────────────────────────┬────────────────────────────────┘
                            │ Tauri IPC：30 个命令 + session:// 事件
┌───────────────────────────▼────────────────────────────────┐
│  commands 层（10 个模块，只做参数校验、错误映射、DTO 组装）   │
│   system · games · import · covers · sessions · stats ·      │
│   discovery · maintenance · tray_settings                    │
└───────────────────────────┬────────────────────────────────┘
┌───────────────────────────▼────────────────────────────────┐
│  业务模块层                                                  │
│   discovery/ 7 个发现源（steam nvidia epic ubisoft          │
│               battlenet amd directory）+ vdf 解析            │
│   importer/  exe 探测 · .lnk 解析 · 去重键                   │
│   covers/    自定义封面 · 图标提取 · 资源回收（gc）          │
│   launcher/  CreateProcessW 启动 · 参数原样传递              │
│   tracker/   会话管理器 · 进程树 BFS · 心跳与崩溃恢复        │
│   stats/     游玩统计聚合（纯函数、时区偏移注入）            │
│   memclean   提权子进程内存清理                              │
└───────────────────────────┬────────────────────────────────┘
┌───────────────────────────▼────────────────────────────────┐
│  基础设施层                                                  │
│   database/  连接与迁移 · games · sessions ·                 │
│              session_history · stats · models                │
│   platform/  Win32 封装（COM STA 线程、进程、图标、时钟）    │
│   error.rs   AppError（{code, message} 契约）                │
└───────────────────────────┬────────────────────────────────┘
                            │ rusqlite（同步 + Mutex）
                        SQLite 文件
```

**依赖方向单向向下**：`commands → 业务模块 → 基础设施`；`platform/` 是唯一直接接触 `windows` crate 的目录（`memclean` 除外，它直接调 Windows API）。

### 3.2 后端模块职责

| 模块 | 文件数 | 职责 |
|---|---|---|
| `commands/` | 10 | Tauri 命令入口：校验参数 → 调业务 → 转 DTO / 映射错误码 |
| `database/` | 6 + 3 SQL | 唯一持有 SQLite 的位置；迁移、行模型、查询、事务（`with_conn` / `with_tx`） |
| `discovery/` | 9 | 7 个只读发现源 + 协调器：按置信度与来源优先级合并候选、去重；**只读不写、不执行候选程序** |
| `importer/` | 4 | EXE 探测、`.lnk` 解析（`IShellLinkW`）、规范化去重键（`launch_path_key`） |
| `covers/` | 3 | 封面/图标落盘到应用数据目录、相对路径存库、孤儿文件回收 |
| `launcher/` | 3 | `CreateProcessW` 直调（路径与参数分离、不走 shell）、原样参数串处理 |
| `tracker/` | 4 | 会话生命周期：启动建 `running` 会话、进程树追踪、10s 心跳、幂等结算、保守恢复 |
| `platform/` | 3 | Win32 封装：COM 调用隔离到独立 STA 线程、进程句柄/快照、图标提取、`QueryUnbiasedInterruptTime` |
| `database/stats.rs` | — | 统计聚合纯函数：按本地日期归组、区间裁剪、Top 5、日均值 |
| `memclean.rs` | — | 提权子进程执行内存清理（工作集 / 系统缓存 / 备用页） |

### 3.3 Tauri 命令（30 个）

| 分组 | 命令 |
|---|---|
| system（5） | `get_app_info` `get_app_data_path` `open_log_dir` `set_translucent` `mem_optimize` |
| games（6） | `list_games` `get_game` `search_games` `update_game` `remove_game` `reorder_games` |
| import（4） | `probe_exe` `add_game_from_exe` `probe_shortcut` `add_game_from_shortcut` |
| covers（3） | `import_cover` `extract_game_icon` `import_game_icon` |
| maintenance（1） | `reextract_missing_icons` |
| tray_settings（2） | `get_close_to_tray` `set_close_to_tray` |
| discovery（2） | `scan_games` `import_discovered_games` |
| sessions（6） | `launch_game` `get_active_sessions` `stop_tracking` `add_manual_session` `list_sessions` `delete_session` |
| stats（1） | `get_play_stats` |

事件：`session://started` `session://tick` `session://ended` `sessions://recovered`。

### 3.4 数据模型

**表 `games`**（18 列）：`id`、`name`、`original_name`、`source_type`（`exe`/`shortcut`）、`source_path`、`launch_path`、`launch_args`（原样参数串）、`working_directory`、`cover_path`、`icon_path`、`launch_path_key`（唯一索引去重）、`is_launcher`、`total_play_seconds`（CHECK ≥ 0）、`last_played_at`、`created_at`、`updated_at`、`sort_order`（v1.0 新增）。

**表 `play_sessions`**（12 列）：`id`、`game_id`（`ON DELETE CASCADE`）、`started_at`、`ended_at`、`duration_seconds`、`tracked_seconds`、`last_heartbeat_at`、`status`（`running`/`completed`/`interrupted`）、`process_id`、`process_start_identity`、`created_at`、`origin`（v2.4 新增：`app`/`manual`）。

**约束与索引**：
- `idx_games_dedupe`（`launch_path_key` 唯一）—— 数据库层杜绝重复；
- `idx_sessions_single_running`（`game_id WHERE status='running'` 部分唯一索引）—— 同一游戏同时只能有一个活动会话；
- `idx_sessions_started`（v2.4）—— 全库按时间取数（统计页 / 时间线页）。

**迁移**：`0001_init.sql`（初始三表）→ `0002_custom_order.sql`（`sort_order` 回填）→ `0003_play_stats.sql`（`origin` 列 + `started_at` 索引）。

**表 `settings`**：`key` / `value` / `updated_at`（关闭行为等偏好）。

### 3.5 关键架构决策（ADR 摘要）

| # | 决策 | 要点 |
|---|---|---|
| 01 | 数据库只由 Rust 侧访问 | `rusqlite` 直连，不用 `tauri-plugin-sql`；前端不接触 SQLite |
| 02 | `CreateProcessW` 直调启动 | 路径与参数分离传递，不拼 shell 命令行；支持 UAC 提权 |
| 03 | `launch_args` 存原样参数串 | 不分词、不重新转义 |
| 04 | 进程识别 = 进程树 + 启动身份校验 | BFS 追踪整棵进程树，校验进程创建时间防 PID 复用 |
| 05 | 计时用 `QueryUnbiasedInterruptTime` | 单调递增，**不含系统休眠时间** |
| 06 | 心跳落库 + 保守恢复 | 10 秒一次心跳；异常退出后按最后心跳结算为 `interrupted`，只可能少记不会多记 |
| 07 | COM 调用隔离到独立 STA 线程 | `IShellLinkW` / 图标提取在专用线程执行，`oneshot` 回传 |
| 08 | 封面/图标用自有目录 + 相对路径 | 复制进 `app_data_dir`，DB 只存相对路径，asset protocol 仅放行这两个目录 |
| 13 | 无边框窗口 + 自绘标题栏 | 四边隐式缩放热区，按钮显式声明 ACL |
| 14 | 系统托盘 + 关闭行为 + 单实例 | 关窗默认最小化到托盘（继续计时），可设为直接退出 |
| 16 | 自定义排序 | `sort_order` 列；拖拽提交走 `reorder_games` 事务 |
| 17 | 图标内容归一化 | 按可见 alpha 裁剪透明留白并等比放大 |
| 18 | 启动工作目录规则 | 一律取 exe 所在目录，与资源管理器双击一致 |
| 20–25 | 统计与排序（v2.4） | 口径唯一权威 `duration_seconds`；聚合在 Rust 侧纯函数；跨零点整段归开始日；「本周」按本地周一起；「最近游玩」排序方向固定降序 |
| 26–34 | 会话历史（v2.4） | 两条视图一条 `list_sessions` 命令；`running` 不进分页；游标分页；`day_totals` 全量小计；删除事务回写累计；不提供改时长 |

---

## 4. 已实现功能

### 4.1 导入与管理

- **手动导入**：EXE 或快捷方式（`.lnk` 解析目标、参数、工作目录）；按规范化启动目标去重（大小写/分隔符不敏感）。
- **自动发现（7 个来源）**：Steam（`appmanifest` + VDF）、NVIDIA App（`ApplicationStorage.json`）、Epic、Ubisoft Connect、Battle.net、AMD 探测、指定目录扫描。候选经用户勾选确认后批量导入；来源未安装/不可用一目了然；一个来源失败不影响其他来源。
- **游戏详情**：点卡面进入二级界面——可改名、改启动目标（搬家不用删重加）、改图标（提取 EXE 图标或使用 ICO/PNG/JPG/WebP 图片）、查看启动目标与工作目录、一键在资源管理器定位。
- **封面三级降级**：自定义封面 → 提取 EXE 图标（256px，自动裁剪留白）→ 内联 SVG 占位图。
- **自定义排序**：长按卡面拖拽，带跟随动画与松手滑入动画；拖到边缘自动滚动；支持按名称 / 时长 / 添加时间 / 自定义 / **最近游玩**（v2.4）排序；偏好持久化。
- **数据保护**：移除游戏只删库内记录（会话级联删除）与应用自管封面/图标，绝不触碰原始文件。

### 4.2 启动与计时

- **启动**：`CreateProcessW` 直调，工作目录自动取 exe 所在目录；需提权的目标自动走 UAC；启动后显示转圈 → 进程确认后对勾描边的**启动动画**（v2.0）。
- **计时**：仅统计本应用启动的会话，按无偏中断时间累计，**不含睡眠时间**。
- **进程树追踪**：启动器拉起的游戏（Steam 先起客户端再起游戏）以整棵进程树是否存活判定结束。
- **心跳与恢复**：每 10 秒落库；异常退出后下次启动按最后心跳结算为「中断」。
- **手动停止计时**：`stop_tracking` 只停表不结束游戏；卡片标注「启动器」提示。

### 4.3 统计与回顾（v2.4）

- **统计页**：本周 / 本月 / 全部三段切换；4 张指标卡（区间时长、本区间游戏数、最长单次、平均每次）；每日时长柱状图（全部视图按月聚合）；常玩排行 Top 5（可点开详情）；近 90 天日历热力图；手柄导航与空态/骨架屏；**纯 CSS 图表无第三方库**。
- **游玩记录（时间线页，二级页面）**：从统计页头部「游玩记录」进入；跨游戏按本地日期倒序分组，组头显示日小计；支持区间与游戏筛选；显示「正在游玩」实时条；「加载更多」游标分页。
- **游戏详情内的游玩记录**：每款游戏的所有会话列表；**手动补记**（日期 + 开始时间 + 时长，带预览与校验）；**删除记录**（二次确认，事务回写累计时长，必要时回退最近游玩时间）；**不提供修改时长**（只能删除后补记）。
- **「最近游玩」排序**：库页新增排序项，方向固定由近到远，未玩过的沉底，不影响自定义顺序。

### 4.4 系统集成与外观

- **无边框窗口**：自绘标题栏（拖动 / 双击最大化 / 贴边缩放）+ 四边隐式缩放热区。
- **磨砂玻璃背景**：系统 Acrylic 材质透出桌面，深浅色主题各自适配。
- **深浅色主题**：偏好持久化，渲染前初始化防闪屏；下拉弹出列表背景跟随主题。
- **系统托盘**：左键显示主窗口；右键菜单含「最近启动的游戏」（带图标、点击一键启动）与退出（v2.3）；关闭按钮默认最小化到托盘（游戏继续计时），可设为直接退出。
- **开机自启动**：设置内一键开关（`tauri-plugin-autostart`）。
- **单实例**：重复启动自动唤醒已有窗口（`tauri-plugin-single-instance`）。
- **应用内更新**：检查更新按钮 + 启动 3 秒后静默检查；发现新版本弹窗内直接下载安装（官方 Updater 签名校验）。
- **更新日志**：内置各版本新增功能一览。
- **内存优化**（v2.4）：「优化」按钮提权子进程执行内存清理（进程工作集 / 系统缓存工作集 / 备用页列表），结果 Toast 显示释放量。
- **赛前热身**（v1.24）：内置反应力测试小游戏，独立小窗打开、不占用游戏库。
- **维护**：一键重新提取缺失图标；打开日志目录。
- **数据安全（v2.5）**：每日自动备份（保留份数可选）+ 手动备份；备份恢复（恢复前安全备份、活动会话互斥、失败回滚、恢复前备份不参与轮换）；**跨电脑迁移**（.gamelibrary 导出 / 导入：预览、路径重定位、目录映射、去重键重算、累计时长按最终会话集合重算）。

### 4.5 手柄支持（v2.0–v2.2）

- 方向键 / 左摇杆导航游戏库，`A` 启动，`Y` 详情，`B` 返回；底部按键提示条在切回键鼠后自动隐藏。
- 弹窗与设置页手柄操作：分层栈管理 + `useGamepadDialog` 通用钩子。
- 多类型手柄适配：兼容 DirectInput 风格十字键（轴帽）与非标准映射。
- 设置页「手柄控制」独立分区：连接状态 + 实时测试面板（手柄名称、布局、全部按键/摇杆状态）。

### 4.6 设置页

开机自启动、关闭按钮行为、软件外观、手柄控制（含测试面板）、注意事项、维护、检查更新、更新日志、版本号、GitHub 仓库链接、内存优化入口。

---

## 5. 版本演进

| 版本 | 主要新增 |
|---|---|
| 1.0 | 首个正式版：手动导入 + 去重、三级封面、启动、进程树计时、休眠不计时、崩溃恢复、无边框窗口、托盘、自启动、拖拽排序、详情页、单实例、维护 |
| 1.1 | 自动发现扩展：Battle.net、Ubisoft Connect、AMD 探测；扫描来源状态展示 |
| 1.2 | 白色手柄图标、更新日志、磨砂背景、交换动画、自动滚动、应用内更新与自动升级 |
| 1.21 | 「检查更新」移位；版本号旁 GitHub 链接 |
| 1.22 | 启动静默检查 → 弹窗内直接升级 |
| 1.23 | 更改图标（EXE 提取 / 图片）；更改启动目标 |
| 1.24 | 赛前热身小游戏 |
| 2.0 | 手柄控制；启动动画；弹窗与设置页手柄操作；下拉列表主题跟随 |
| 2.1 | 手柄多类型适配；手柄测试面板 |
| 2.2 | 设置页手柄独立分区；托盘恢复不可见修复 |
| 2.3 | 托盘右键「最近启动的游戏」（带图标） |
| **2.4** | **内存优化按钮；统计页；游玩记录时间线页；详情内游玩记录（补记/删除）；「最近游玩」排序** |

---

## 6. 工程质量

| 指标 | 数值（2026-12-15 实测） |
|---|---|
| Rust 单元测试（`cargo test --lib`） | **183 passed / 0 failed / 4 ignored**，3.77s |
| 测试代码位置 | `src-tauri/src/**` 内联 `#[cfg(test)]` 模块 + `src-tauri/tests/session_manager.rs`（173 行，`manual-tests` feature 门控） |
| Rust 源码规模 | 47 个文件 / ~11,252 行 |
| 前端 TS/TSX | 43 个文件 / ~6,208 行 |
| 前端 CSS | 23 个文件 / ~3,363 行 |
| Tauri 命令 | 30 个 |
| 迁移 | 3 个（0001–0003） |
| 发布产物 | NSIS 安装包（`游戏库_<版本>_x64-setup.exe`）+ `latest.json` 签名更新 |

**质量门禁**（每阶段结束运行）：`cargo fmt --check`、`cargo clippy --all-targets`（零警告）、`cargo test`、`npx tsc --noEmit`、`npm run build`、`npm run tauri build`。

**测试哲学**：真实 Windows API 用例会真实调用（生成 `.lnk`、提取图标、真实 EXE 启动）；无法取得系统样本时跳过并打印原因，**不伪装通过**；4 条 ignored 为需真实样本/环境的用例。

**架构约束可验证**：错误统一 `AppError { code, message }`（detail 只进日志）；前端只通过 `gameApi.ts` 调命令；命令层不含业务规则；数据库访问只出现在 `database/`。

---

## 7. 数据与隐私

| 内容 | 位置 | 说明 |
|---|---|---|
| 数据库、封面、图标、设置 | `%APPDATA%\com.wuayn.gamelibrary\` | 随用户漫游；Windows 的 `app_data_dir()` |
| 日志 | `%LOCALAPPDATA%\com.wuayn.gamelibrary\logs\` | 不漫游；`app_log_dir()` |

- 两目录**不是父子关系**，路径一律由 Tauri API 解析。
- **卸载应用不会删除数据目录**（游戏库记录、封面、日志保留；彻底清除需手动删两目录）。
- 游戏库数据格式：SQLite（WAL 模式，`PRAGMA foreign_keys = ON`、`busy_timeout = 5s`）。
- **无自动备份**（当前仅能手工复制 `game_library.db`），建议后续补每日快照。

---

## 8. 已知限制与未完成

**功能限制（有意设计）**

1. **休眠不计入时长**：时长按无偏中断时间累计，合盖睡眠期间不计时。
2. **崩溃恢复只可能少记**：按最后心跳（约 10 秒）结算，被强杀时最多丢约 10 秒。
3. **启动器计时偏差**：启动器在游戏退出后仍驻留时，会话会被判定「仍在运行」，卡片上标注「启动器」。
4. **托盘期间关机**：最小化到托盘时直接关机可能被拦截并提示「阻止关机」，需从托盘菜单退出。
5. **不识别内存/画面**：计时完全依赖进程树，不注入、不截图。
6. **单机数据**：本机 SQLite，无多设备同步。
7. **会话记录不可改时长**：只能「删除 + 补记」（ADR-34）；补记无法验证真伪。
8. **时间线分页**：手动「加载更多」，不做无限滚动（保住手柄焦点）。
9. **统计区间**：跨零点会话整段归开始日；时区变更会改历史归日。

**工程/文档债务**

- **README 滞后于代码**：仍写「自动发现仅 Steam / NVIDIA / Epic」，未列出 v2.0–2.4 的手柄、启动动画、内存优化、赛前热身、统计、游玩记录等；`docs/architecture.md` 的分层图也还是 1.0 时期版本。
- **自动发现未接入 Windows Game Bar 数据源**（调研结论：`HKCU\System\GameConfigStore\Children` 实测 119 键 / 56 条 exe 路径，可补「独立/绿色版游戏」盲区；但 62.5% 死链、无名称字段，需过滤后作为第 8 个只读来源）。
- **无数据导出/导入、无自动备份**。
- **4 条 ignored 测试** 需真实样本或人工环境。

---

## 9. 后续方向建议

| 优先级 | 事项 | 理由 |
|---|---|---|
| 高 | 同步 README 与 `architecture.md` 分层图到 2.4 | 文档是唯一说明书，现在落后三个大版本 |
| 中 | 数据库自动备份（每日快照保留 N 份） | 单 SQLite 文件，误删/损坏不可恢复；实施文档：`docs/backup-restore-implementation.md`（拟 v2.5） |
| 中 | Game Bar 发现源接入 | 覆盖非平台安装/绿色版游戏，实测收益明显 |
| 低 | 标签 / 收藏 / 分组 | 游戏数多后的组织需求 |
| 低 | 导出 / 导入库（`.gamelibrary` 迁移包） | 换机迁移；实施文档：`docs/export-import-implementation.md`（拟 v2.6） |

---

## 附：文档索引

| 文档 | 内容 |
|---|---|
| `README.md` | 使用说明、安装、测试、打包、数据目录、已知限制 |
| `RELEASE.md` | 发版流程（签名 / `latest.json` / 上传清单） |
| `docs/architecture.md` | 架构设计 + ADR-01 ~ ADR-19 |
| `docs/implementation-plan.md` | P0–P8 阶段计划与实测结果 |
| `docs/manual-testing.md` | 验收清单逐条核对 |
| `docs/auto-discovery-design.md` | 自动发现设计与 7 来源调查结论 |
| `docs/play-stats-design.md` | 游玩统计与排序（ADR-20 ~ ADR-25） |
| `docs/session-history-design.md` | 历史会话与记录修正（ADR-26 ~ ADR-34） |
| `docs/backup-restore-implementation.md` | 自动备份与恢复实施文档（最终版，拟 v2.5） |
| `docs/export-import-implementation.md` | 导出与导入实施文档（最终版，拟 v2.6） |
| `docs/project-overview.md` | **本报告** |

---

*报告基于当前代码与实测结果生成；所有「已实现」条目均有对应源码与测试支撑。*
