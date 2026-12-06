/** 统计页（S3）与后端 DTO 的类型契约。 */

export type StatsRange = "week" | "month" | "all";

/** 单日统计点（本地日期）。 */
export interface DailyPoint {
  date: string;
  seconds: number;
  sessions: number;
}

/** 常玩排行条目（最多 5 个，按时长降序）。 */
export interface TopGame {
  gameId: string;
  name: string;
  seconds: number;
  sessions: number;
}

/** 统计页主查询结果（与 Rust `PlayStats` 一一对应）。 */
export interface PlayStats {
  range: StatsRange;
  totalSeconds: number;
  gameCount: number;
  sessionCount: number;
  longestSessionSeconds: number;
  daily: DailyPoint[];
  topGames: TopGame[];
  libraryTotalSeconds: number;
}
