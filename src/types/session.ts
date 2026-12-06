/** 与 Rust 侧 `tracker::session` / `tracker::recover` 的 DTO 一一对应。 */

export interface SessionStarted {
  gameId: string;
  sessionId: string;
  startedAt: string;
  processId: number;
}

export type SessionStatus = "running" | "completed" | "interrupted";

export interface SessionEnded {
  gameId: string;
  sessionId: string;
  status: SessionStatus;
  startedAt: string;
  endedAt: string;
}

/** 会话进度（约每 2 秒推送一次）。 */
export interface SessionTick {
  gameId: string;
  sessionId: string;
  /** 从会话开始累计的秒数（不含系统休眠）。 */
  elapsedSeconds: number;
}

export interface ActiveSession {
  gameId: string;
  sessionId: string;
  startedAt: string;
  processId: number;
}

/** 启动时被保守恢复的残留会话。 */
export interface RecoveredSession {
  sessionId: string;
  gameId: string;
  /** 按最后一次心跳结算的秒数。没来得及心跳就是 0。 */
  durationSeconds: number;
}

export interface StopTrackingResult {
  /** false 表示该游戏本来就没在跟踪。 */
  stopped: boolean;
  session: SessionEnded | null;
}

/** 后端推送的事件名。 */
export const SESSION_EVENTS = {
  started: "session://started",
  tick: "session://tick",
  ended: "session://ended",
  recovered: "sessions://recovered",
} as const;

/** 会话历史行（时间线 / 单游戏明细共用）。 */
export interface SessionListItem {
  id: string;
  gameId: string;
  gameName: string;
  iconPath: string | null;
  coverPath: string | null;
  startedAt: string;
  endedAt: string | null;
  /** YYYY-MM-DD 本地日期（后端算好，前端直接当分组键）。 */
  localDate: string;
  durationSeconds: number;
  /** ended_at - started_at，仅展示；缺失时后端按 started_at + duration 兜底。 */
  wallClockSeconds: number;
  status: "completed" | "interrupted";
  origin: "app" | "manual";
}

/** 本页涉及日期的全量当日小计（ADR-29：可能包含本页之外的记录）。 */
export interface DayTotal {
  date: string;
  seconds: number;
  sessions: number;
}

/** 分页结果（游标 ADR-28）。 */
export interface SessionPage {
  items: SessionListItem[];
  /** 下一页游标；null 表示没有更多。 */
  nextBefore: string | null;
  dayTotals: DayTotal[];
}

/** 删除会话的结果。 */
export interface DeleteSessionResult {
  /** 被删除的那条记录。 */
  removed: SessionListItem;
  /** 删除后该游戏的累计时长。 */
  totalPlaySeconds: number;
  /** 是否因删除最后一次会话而回退了最近游玩时间。 */
  lastPlayedRewound: boolean;
}

/** 手动补记输入（startedAt 为 UTC ISO8601）。 */
export interface ManualSessionInput {
  gameId: string;
  startedAt: string;
  durationSeconds: number;
}
