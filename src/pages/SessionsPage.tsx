/** 时间线页（S3'，ADR-33）：跨游戏游玩记录，按日期倒序 + 游标分页 + 双筛选。
 *
 * 只读页面：不含删除 / 补记（那些在单游戏明细里，ADR-34 / ADR-32）。
 * 正在游玩的状态由 get_active_sessions 单独渲染成状态条，不混进分页（ADR-27）。
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { gameApi } from "../services/gameApi";
import { toUserMessage } from "../services/errorMessages";
import { pushToast } from "../services/toastStore";
import { SESSION_EVENTS } from "../types/session";
import { formatPlayTime } from "../utils/format";
import SessionRow from "../components/SessionRow";
import { useSessions } from "../hooks/useSessions";
import GameDetailDialog from "../components/GameDetailDialog";
import type { Game } from "../types/game";
import type { SessionListItem } from "../types/session";
import type { StatsRange } from "../types/stats";
import {
  setGamepadLayer,
  type GamepadAction,
} from "../services/gamepad";
import styles from "./SessionsPage.module.css";

const RANGES: ReadonlyArray<{ value: StatsRange; label: string }> = [
  { value: "week", label: "本周" },
  { value: "month", label: "本月" },
  { value: "all", label: "全部" },
];

function weekdayLabel(date: string): string {
  const parsed = new Date(`${date}T00:00:00`);
  if (Number.isNaN(parsed.getTime())) {
    return "";
  }
  return parsed.toLocaleDateString("zh-CN", { weekday: "short" });
}

export default function SessionsPage({
  initialRange,
  onBack,
}: {
  initialRange: StatsRange;
  onBack: () => void;
}) {
  const [range, setRange] = useState<StatsRange>(initialRange);
  const [gameFilter, setGameFilter] = useState<string>("");
  const [games, setGames] = useState<Game[]>([]);
  const [items, setItems] = useState<SessionListItem[]>([]);
  const [dayTotals, setDayTotals] = useState<Map<string, { seconds: number; sessions: number }>>(
    new Map(),
  );
  const [nextBefore, setNextBefore] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [focusedIndex, setFocusedIndex] = useState<number | null>(null);
  const [detailGame, setDetailGame] = useState<Game | null>(null);
  const requestSeq = useRef(0);

  // 游戏筛选下拉的数据源
  useEffect(() => {
    void gameApi
      .listGames({ sort: "name", order: "asc" })
      .then(setGames)
      .catch(() => setGames([]));
  }, []);

  const loadFirstPage = useCallback(async () => {
    const seq = ++requestSeq.current;
    setLoading(true);
    try {
      const page = await gameApi.listSessions({
        range,
        gameId: gameFilter === "" ? undefined : gameFilter,
        limit: 20,
      });
      if (seq !== requestSeq.current) {
        return;
      }
      setItems(page.items);
      setNextBefore(page.nextBefore);
      setDayTotals(new Map(page.dayTotals.map((total) => [total.date, total])));
      setError(null);
    } catch (err) {
      if (seq === requestSeq.current) {
        setError(toUserMessage(err));
      }
    } finally {
      if (seq === requestSeq.current) {
        setLoading(false);
      }
    }
  }, [range, gameFilter]);

  const loadMore = useCallback(async () => {
    if (nextBefore === null || loadingMore) {
      return;
    }
    const seq = ++requestSeq.current;
    setLoadingMore(true);
    try {
      const page = await gameApi.listSessions({
        range,
        gameId: gameFilter === "" ? undefined : gameFilter,
        before: nextBefore,
        limit: 20,
      });
      if (seq !== requestSeq.current) {
        return;
      }
      setItems((previous) => [...previous, ...page.items]);
      setNextBefore(page.nextBefore);
      setDayTotals((previous) => {
        const next = new Map(previous);
        for (const total of page.dayTotals) {
          next.set(total.date, total);
        }
        return next;
      });
      setError(null);
    } catch (err) {
      if (seq === requestSeq.current) {
        setError(toUserMessage(err));
      }
    } finally {
      if (seq === requestSeq.current) {
        setLoadingMore(false);
      }
    }
  }, [nextBefore, loadingMore, range, gameFilter]);

  // 区间 / 筛选变化：清游标、回到第一页（ADR-33）
  useEffect(() => {
    setFocusedIndex(null);
    void loadFirstPage();
  }, [loadFirstPage]);

  // 恢复成功 → 回第一页（backup-restore 阶段 E）
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen("data://restored", () => {
      setFocusedIndex(null);
      void loadFirstPage();
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [loadFirstPage]);

  // 会话结束 → 静默刷新（保持游标会破坏日小计一致性，直接回第一页）
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen(SESSION_EVENTS.ended, () => {
      void loadFirstPage();
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [loadFirstPage]);

  // 分组渲染（服务端已按时间倒序，连续分组即可）
  const groups = useMemo(() => {
    const map = new Map<string, SessionListItem[]>();
    for (const item of items) {
      const list = map.get(item.localDate) ?? [];
      list.push(item);
      map.set(item.localDate, list);
    }
    return [...map.entries()];
  }, [items]);

  const dayTotalOf = (date: string) =>
    dayTotals.get(date) ?? { seconds: 0, sessions: 0 };

  // 正在游玩实时条（ADR-27：不混进分页）。库页刷新回调在这里无意义，传空实现。
  const { active, elapsed, stopTracking } = useSessions(() => {});
  const runningGames = useMemo(
    () =>
      [...active.values()].map((session) => {
        const known = games.find((game) => game.id === session.gameId);
        return {
          gameId: session.gameId,
          name: known?.name ?? "正在游玩的游戏",
          seconds: elapsed.get(session.gameId) ?? 0,
        };
      }),
    [active, elapsed, games],
  );

  async function openGameDetail(gameId: string) {
    try {
      const game = await gameApi.getGame(gameId);
      setDetailGame(game);
    } catch (err) {
      pushToast(toUserMessage(err));
    }
  }

  async function handleStop(gameId: string) {
    try {
      await stopTracking(gameId);
      pushToast("已停止计时", "info");
    } catch (err) {
      pushToast(toUserMessage(err));
    }
  }

  // 手柄：↑/↓ 行间移动，A 打开游戏详情，B 返回统计页，←/→ 切区间
  useEffect(() => {
    setGamepadLayer(
      "sessions-page",
      (action: GamepadAction) => {
        if (action === "back") {
          onBack();
          return;
        }
        if (action === "left" || action === "right") {
          const index = RANGES.findIndex((option) => option.value === range);
          const next =
            (index + (action === "right" ? 1 : RANGES.length - 1)) % RANGES.length;
          setRange(RANGES[next].value);
          return;
        }
        if (action === "up" || action === "down") {
          if (items.length === 0) {
            return;
          }
          setFocusedIndex((current) => {
            if (current === null) {
              return action === "down" ? 0 : items.length - 1;
            }
            const next =
              (current + (action === "down" ? 1 : items.length - 1)) % items.length;
            return next;
          });
          return;
        }
        if (action === "confirm") {
          if (focusedIndex !== null) {
            void openGameDetail(items[focusedIndex].gameId);
          }
          return;
        }
        // detail / menu：时间线页不使用
      },
      [
        { key: "A", label: "查看" },
        { key: "B", label: "返回" },
        { key: "←→", label: "切区间" },
        { key: "↑↓", label: "移动" },
      ],
    );
    return () => setGamepadLayer("sessions-page", null, []);
    // 依赖随数据与焦点变化重建
  }, [range, items, focusedIndex, onBack]);

  // 焦点行滚入视野
  useEffect(() => {
    if (focusedIndex === null || items[focusedIndex] === undefined) {
      return;
    }
    document
      .querySelector(`[data-session-id="${items[focusedIndex].id}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [focusedIndex, items]);

  return (
    <div className={styles.page}>
      <header className={styles.header}>
        <button
          className={styles.backButton}
          type="button"
          onClick={onBack}
          aria-label="返回统计页"
        >
          ←
        </button>
        <h1 className={styles.title}>游玩记录</h1>
        <div className={styles.rangeTabs}>
          {RANGES.map((option) => (
            <button
              key={option.value}
              type="button"
              className={
                range === option.value
                  ? `${styles.rangeTab} ${styles.rangeTabActive}`
                  : styles.rangeTab
              }
              onClick={() => setRange(option.value)}
            >
              {option.label}
            </button>
          ))}
        </div>
        <select
          className={styles.gameFilter}
          value={gameFilter}
          aria-label="按游戏筛选"
          onChange={(event) => setGameFilter(event.currentTarget.value)}
        >
          <option value="">全部游戏</option>
          {games.map((game) => (
            <option key={game.id} value={game.id}>
              {game.name}
            </option>
          ))}
        </select>
      </header>

      {runningGames.length > 0 && (
        <div className={styles.runningBar}>
          {runningGames.map((running) => (
            <span key={running.gameId} className={styles.runningItem}>
              正在游玩：{running.name} · 已 {formatPlayTime(running.seconds)}
              <button
                type="button"
                className={styles.runningStop}
                onClick={() => void handleStop(running.gameId)}
              >
                停止计时
              </button>
            </span>
          ))}
        </div>
      )}

      {loading ? (
        <div className={styles.skeletonWrap}>
          <div className={styles.skeletonBlock} style={{ height: 64 }} />
          <div className={styles.skeletonBlock} style={{ height: 120 }} />
          <div className={styles.skeletonBlock} style={{ height: 120 }} />
        </div>
      ) : error !== null ? (
        <p className={styles.error}>{error}</p>
      ) : groups.length === 0 ? (
        <div className={styles.emptyState}>
          <p>这个时间范围内还没有游玩记录</p>
          {range !== "all" && (
            <button type="button" onClick={() => setRange("all")}>
              看全部时间
            </button>
          )}
        </div>
      ) : (
        <div className={styles.timeline}>
          {groups.map(([date, groupItems]) => {
            const totals = dayTotalOf(date);
            return (
              <section key={date} className={styles.dateGroup}>
                <h2 className={styles.groupHeader}>
                  <span>
                    {date.slice(5)} {weekdayLabel(date)}
                  </span>
                  <span className={styles.groupMeta}>
                    共 {formatPlayTime(totals.seconds)} · {totals.sessions} 次
                  </span>
                </h2>
                <div className={styles.groupRows}>
                  {groupItems.map((item) => {
                    const index = items.indexOf(item);
                    return (
                      <SessionRow
                        key={item.id}
                        item={item}
                        showGame
                        focused={focusedIndex === index}
                        onClick={(rowItem) => void openGameDetail(rowItem.gameId)}
                      />
                    );
                  })}
                </div>
              </section>
            );
          })}

          <div className={styles.moreRow}>
            {nextBefore !== null ? (
              <button
                type="button"
                className={styles.moreButton}
                disabled={loadingMore}
                onClick={() => void loadMore()}
              >
                {loadingMore ? "加载中…" : "加载更多"}
              </button>
            ) : (
              <span className={styles.allLoaded}>已显示全部记录</span>
            )}
          </div>
        </div>
      )}

      {detailGame !== null && (
        <GameDetailDialog
          game={detailGame}
          onClose={() => setDetailGame(null)}
          onUpdated={() => void loadFirstPage()}
        />
      )}
    </div>
  );
}
