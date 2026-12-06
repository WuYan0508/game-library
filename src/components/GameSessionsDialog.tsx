/** 单游戏游玩记录二级界面（用户要求：详情页只留入口按钮，记录在新界面中展示）。
 *
 * 功能：全量会话列表（内部滚动）、正在游玩状态条、删除（四句确认）、补记对话框。
 * 返回按钮回到游戏详情。
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { gameApi } from "../services/gameApi";
import { toUserMessage } from "../services/errorMessages";
import { pushToast } from "../services/toastStore";
import { formatPlayTime } from "../utils/format";
import SessionRow from "./SessionRow";
import AddSessionDialog from "./AddSessionDialog";
import { useGamepadDialog } from "../hooks/useGamepadDialog";
import type { Game } from "../types/game";
import type { SessionListItem } from "../types/session";
import styles from "./GameSessionsDialog.module.css";

export default function GameSessionsDialog({
  game,
  onClose,
  onUpdated,
}: {
  game: Game;
  onClose: () => void;
  /** 删除 / 补记成功后的回调：外层刷新库列表累计值。 */
  onUpdated: (game: Game) => void;
}) {
  const dialogRef = useRef<HTMLDivElement>(null);
  const [sessions, setSessions] = useState<SessionListItem[] | null>(null);
  const [sessionsLoading, setSessionsLoading] = useState(false);
  const [sessionError, setSessionError] = useState<string | null>(null);
  const [runningStartedAt, setRunningStartedAt] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  const [deleting, setDeleting] = useState<SessionListItem | null>(null);
  const [addOpen, setAddOpen] = useState(false);

  // 游玩记录：全量拉取（单游戏明细固定 range = all，ADR-32）
  const loadSessions = useCallback(() => {
    setSessionsLoading(true);
    void (async () => {
      try {
        const page = await gameApi.listSessions({ gameId: game.id, range: "all", limit: 100 });
        setSessions(page.items);
        setSessionError(null);
      } catch (err) {
        setSessionError(toUserMessage(err));
      } finally {
        setSessionsLoading(false);
      }
    })();
  }, [game.id]);

  useEffect(() => {
    loadSessions();
  }, [loadSessions]);

  // 正在游玩状态（running 不进列表，单独渲染状态条，ADR-27）
  useEffect(() => {
    void (async () => {
      try {
        const active = await gameApi.getActiveSessions();
        const match = active.find((session) => session.gameId === game.id);
        setRunningStartedAt(match?.startedAt ?? null);
      } catch {
        setRunningStartedAt(null);
      }
    })();
  }, [game.id]);

  // running 时每 10 秒刷新一次「已 X 分钟」
  useEffect(() => {
    if (runningStartedAt === null) {
      return;
    }
    const timer = window.setInterval(() => setTick((value) => value + 1), 10_000);
    return () => window.clearInterval(timer);
  }, [runningStartedAt]);

  function refreshAfterEdit() {
    loadSessions();
    onUpdated(game);
  }

  async function confirmDelete() {
    if (deleting === null) {
      return;
    }
    try {
      const result = await gameApi.deleteSession(deleting.id);
      let message = `已删除该次记录，累计时长已同步减少 ${formatPlayTime(result.removed.durationSeconds)}`;
      if (result.lastPlayedRewound) {
        message += "；该游戏的最近游玩时间已回退到上一次记录";
      }
      pushToast(message, "info");
      setDeleting(null);
      refreshAfterEdit();
    } catch (err) {
      pushToast(toUserMessage(err));
    }
  }

  // 手柄：B 返回详情；↑/↓ 行间移动；A 无独立动作（行点击用鼠标 / 焦点确认）
  useGamepadDialog(dialogRef, {
    onBack: onClose,
    hints: [
      { key: "B", label: "返回" },
      { key: "↑↓", label: "移动" },
    ],
  });

  const runningElapsed =
    runningStartedAt !== null
      ? Math.max(
          0,
          Math.round((Date.now() - new Date(runningStartedAt).getTime()) / 1000) +
            tick * 0,
        )
      : null;

  return (
    <div className={styles.backdrop} role="presentation">
      <div
        ref={dialogRef}
        className={styles.dialog}
        role="dialog"
        aria-modal="true"
        aria-label="游玩记录"
      >
        <header className={styles.header}>
          <button
            className={styles.backButton}
            type="button"
            onClick={onClose}
            aria-label="返回游戏详情"
          >
            ←
          </button>
          <h2 className={styles.title}>
            {game.name} · 游玩记录
            {sessions !== null && `（${sessions.length} 次）`}
          </h2>
        </header>

        {runningStartedAt !== null && (
          <div className={styles.runningBar}>
            正在游玩 · 已 {formatPlayTime(runningElapsed ?? 0)}
            <button
              className={styles.stopButton}
              type="button"
              onClick={() =>
                void (async () => {
                  try {
                    await gameApi.stopTracking(game.id);
                    setRunningStartedAt(null);
                    refreshAfterEdit();
                  } catch (err) {
                    pushToast(toUserMessage(err));
                  }
                })()
              }
            >
              停止计时
            </button>
          </div>
        )}

        <div className={styles.body}>
          {sessionsLoading ? (
            <p className={styles.loading}>加载中…</p>
          ) : sessionError !== null ? (
            <p className={styles.error}>{sessionError}</p>
          ) : sessions === null || sessions.length === 0 ? (
            <p className={styles.empty}>还没有游玩记录 —— 启动游戏或补记一次，这里就会出现。</p>
          ) : (
            <div className={styles.list}>
              {sessions.map((item) => (
                <SessionRow
                  key={item.id}
                  item={item}
                  showGame={false}
                  onDelete={(rowItem) => setDeleting(rowItem)}
                />
              ))}
            </div>
          )}
        </div>

        <footer className={styles.footer}>
          <button
            className={styles.addButton}
            type="button"
            onClick={() => setAddOpen(true)}
          >
            ＋ 补记一次游玩
          </button>
        </footer>

        {deleting !== null && (
          <div className={styles.deleteConfirm} role="alertdialog" aria-modal="true">
            <p className={styles.deleteTitle}>
              删除「{deleting.localDate.slice(5)} ·{" "}
              {new Date(deleting.startedAt).toLocaleTimeString("zh-CN", {
                hour: "2-digit",
                minute: "2-digit",
                hour12: false,
              })}
              {" · "}
              {formatPlayTime(deleting.durationSeconds)}」这条记录？
            </p>
            <p className={styles.deleteLine}>
              该游戏的累计时长会同步减少 {formatPlayTime(deleting.durationSeconds)}；
              若这是最后一次记录，最近游玩时间将回退。
            </p>
            <p className={styles.deleteLine}>如需修正时长，删除后重新补记即可。</p>
            <p className={styles.deleteLine}>不会删除任何游戏文件。</p>
            <div className={styles.deleteActions}>
              <button
                className={styles.deleteCancel}
                type="button"
                onClick={() => setDeleting(null)}
              >
                取消
              </button>
              <button
                className={styles.deleteConfirmButton}
                type="button"
                onClick={() => void confirmDelete()}
              >
                删除
              </button>
            </div>
          </div>
        )}

        {addOpen && (
          <AddSessionDialog
            game={game}
            onClose={() => setAddOpen(false)}
            onAdded={refreshAfterEdit}
          />
        )}
      </div>
    </div>
  );
}
