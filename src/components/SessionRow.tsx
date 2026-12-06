/** 会话历史行（时间线页与单游戏明细共用，ADR-32）。
 *
 * showGame = true 时显示游戏图标与名称（跨游戏时间线）；
 * 单游戏明细内不显示（本身就是该游戏的详情）。
 */

import { formatPlayTime } from "../utils/format";
import Cover from "./Cover";
import styles from "./SessionRow.module.css";
import type { SessionListItem } from "../types/session";

/** 墙钟与计时的差值超过该阈值时，显示休眠 / 待机提示。 */
const SLEEP_NOTE_THRESHOLD = 120;

interface SessionRowProps {
  item: SessionListItem;
  showGame: boolean;
  focused?: boolean;
  /** 提供时显示删除按钮（单游戏明细内）。 */
  onDelete?: (item: SessionListItem) => void;
  /** 提供时整行可点击（时间线页：打开游戏详情）。 */
  onClick?: (item: SessionListItem) => void;
}

function localTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return "--:--";
  }
  return date.toLocaleTimeString("zh-CN", {
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

function displayDuration(seconds: number): string {
  if (seconds <= 0) {
    return "不足 1 分钟";
  }
  return formatPlayTime(seconds);
}

export default function SessionRow({
  item,
  showGame,
  focused = false,
  onDelete,
  onClick,
}: SessionRowProps) {
  const sleepSeconds = item.wallClockSeconds - item.durationSeconds;
  const showSleepNote = sleepSeconds > SLEEP_NOTE_THRESHOLD;
  return (
    <div
      className={
        focused
          ? `${styles.row} ${styles.rowFocused}`
          : styles.row
      }
      data-session-id={item.id}
    >
      <button
        type="button"
        className={styles.main}
        onClick={() => onClick?.(item)}
        aria-label={
          showGame ? `查看 ${item.gameName} 的详情` : "展开会话详情"
        }
      >
        {showGame && (
          <span className={styles.coverWrap}>
            <Cover
              game={{ name: item.gameName, coverPath: item.coverPath, iconPath: item.iconPath }}
            />
          </span>
        )}
        <span className={styles.info}>
          {showGame && <span className={styles.gameName}>{item.gameName}</span>}
          <span className={styles.timeRange}>
            {localTime(item.startedAt)}
            {item.endedAt !== null ? ` → ${localTime(item.endedAt)}` : " → ?"}
          </span>
          {showSleepNote && (
            <span className={styles.sleepNote}>
              期间休眠 / 待机约 {formatPlayTime(sleepSeconds)}（不计入时长）
            </span>
          )}
        </span>
        <span className={styles.duration}>{displayDuration(item.durationSeconds)}</span>
        <span className={styles.badges}>
          {item.origin === "manual" && (
            <span className={styles.badgeManual}>补记</span>
          )}
          <span
            className={
              item.status === "interrupted"
                ? `${styles.badge} ${styles.badgeInterrupted}`
                : `${styles.badge} ${styles.badgeNormal}`
            }
          >
            {item.status === "interrupted" ? "中断" : "正常"}
          </span>
        </span>
      </button>
      {onDelete && (
        <button
          type="button"
          className={styles.deleteButton}
          onClick={() => onDelete(item)}
          aria-label="删除该条记录"
        >
          删除
        </button>
      )}
    </div>
  );
}
