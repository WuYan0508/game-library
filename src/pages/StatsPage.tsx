/** 统计页（S3）：总览指标 + 每日趋势 + 常玩排行 + 热力图。纯 CSS 图表，无第三方依赖。 */

import { useEffect, useMemo, useState } from "react";
import {
  setGamepadLayer,
  type GamepadAction,
} from "../services/gamepad";
import { gameApi } from "../services/gameApi";
import { useStats } from "../hooks/useStats";
import { formatPlayTime } from "../utils/format";
import type { DailyPoint, StatsRange } from "../types/stats";
import type { Game } from "../types/game";
import GameDetailDialog from "../components/GameDetailDialog";
import styles from "./StatsPage.module.css";

const RANGES: ReadonlyArray<{ value: StatsRange; label: string }> = [
  { value: "week", label: "本周" },
  { value: "month", label: "本月" },
  { value: "all", label: "全部" },
];

/** 把 daily 序列聚合成柱状图条目（周 = 7 天逐日，月 = 本月逐日，全部 = 按月聚合）。 */
function buildBars(
  daily: DailyPoint[],
  range: StatsRange,
): Array<{ label: string; seconds: number; showLabel: boolean }> {
  if (range === "week") {
    return daily.map((point) => ({
      label: point.date.slice(5).replace("-", "/"),
      seconds: point.seconds,
      showLabel: true,
    }));
  }
  if (range === "month") {
    // 本月逐日一柱，每根柱子都显示日号（用户反馈：日期不能省）
    return daily.map((point) => ({
      label: String(Number(point.date.slice(8))),
      seconds: point.seconds,
      showLabel: true,
    }));
  }
  // 全部：按月聚合
  const buckets = new Map<string, { label: string; seconds: number }>();
  for (const point of daily) {
    const key = point.date.slice(0, 7); // YYYY-MM
    const bucket = buckets.get(key) ?? {
      label: `${Number(key.slice(5, 7))} 月`,
      seconds: 0,
    };
    bucket.seconds += point.seconds;
    buckets.set(key, bucket);
  }
  return [...buckets.values()].map((bucket) => ({ ...bucket, showLabel: true }));
}

/** 纵坐标刻度用的紧凑时长格式。 */
function compactDuration(seconds: number): string {
  if (seconds >= 3600) {
    const hours = seconds / 3600;
    return `${hours % 1 === 0 ? hours : hours.toFixed(1)} 时`;
  }
  if (seconds >= 60) {
    return `${Math.round(seconds / 60)} 分`;
  }
  return `${Math.round(seconds)} 秒`;
}

export default function StatsPage({
  onBack,
  onOpenSessions,
}: {
  onBack: () => void;
  /** 打开时间线页（继承当前区间）。 */
  onOpenSessions: (range: StatsRange) => void;
}) {
  const { range, setRange, stats, allStats, loading, error, reload } = useStats();
  const [focusedGameId, setFocusedGameId] = useState<string | null>(null);
  const [detailGame, setDetailGame] = useState<Game | null>(null);

  const topGames = stats?.topGames ?? [];
  const topGameIds = useMemo(
    () => topGames.map((game) => game.gameId),
    [topGames],
  );

  // 手柄：←/→ 切换区间；↑/↓ 在排行间移动焦点；A 查看焦点游戏详情；B 返回
  useEffect(() => {
    setGamepadLayer(
      "stats-page",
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
        if (topGameIds.length === 0) {
          return;
        }
        setFocusedGameId((current) => {
          const index = current !== null ? topGameIds.indexOf(current) : -1;
          const next =
            current === null
              ? 0
              : (index + (action === "down" ? 1 : topGameIds.length - 1)) %
                topGameIds.length;
          return topGameIds[next];
        });
        return;
      }
      if (action === "confirm") {
        if (focusedGameId !== null) {
          void openDetail(focusedGameId);
        }
        return;
      }
      if (action === "detail") {
        onOpenSessions(range); // Y 键：打开时间线页
        return;
      }
    },
    [
      { key: "A", label: "查看" },
      { key: "Y", label: "游玩记录" },
      { key: "B", label: "返回" },
      { key: "←→", label: "切换区间" },
    ],
  );
    return () => setGamepadLayer("stats-page", null, []);
    // 依赖随区间 / 排行 / 焦点变化重建，保证闭包拿到最新状态
  }, [range, topGameIds, focusedGameId, detailGame !== null, onBack]);

  // 焦点游戏变化时把对应排行项滚入视野（提示条由 App 级 GamepadHintBar 呈现）
  useEffect(() => {
    if (focusedGameId === null) {
      return;
    }
    document
      .querySelector(`[data-top-game-id="${focusedGameId}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [focusedGameId]);

  /** 打开排行游戏的详情（排行条目只有 id，先查回完整记录）。 */
  async function openDetail(gameId: string) {
    try {
      const game = await gameApi.getGame(gameId);
      setDetailGame(game);
    } catch (err) {
      // 详情查询失败不打断页面（Toast 由全局错误处理呈现）
      console.warn("打开游戏详情失败", err);
    }
  }

  // 热力图数据：取「全部」区间日轴的最后 90 天
  const heatmap = useMemo(
    () => (allStats ? allStats.daily.slice(-90) : []),
    [allStats],
  );
  const heatmapMax = Math.max(1, ...heatmap.map((point) => point.seconds));

  const bars = useMemo(
    () => (stats ? buildBars(stats.daily, range) : []),
    [stats, range],
  );
  const barMax = Math.max(1, ...bars.map((bar) => bar.seconds));

  const isEmpty =
    allStats !== null && allStats.libraryTotalSeconds === 0 && allStats.sessionCount === 0;

  return (
    <div className={styles.page}>
      <header className={styles.header}>
        <button
          className={styles.backButton}
          type="button"
          onClick={onBack}
          aria-label="返回游戏库"
        >
          ←
        </button>
        <h1 className={styles.title}>统计</h1>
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
        <button
          className={styles.sessionsButton}
          type="button"
          onClick={() => onOpenSessions(range)}
          aria-label="查看游玩记录"
        >
          游玩记录
        </button>
      </header>

      {loading ? (
        <div className={styles.skeletonWrap}>
          <div className={styles.skeletonBlock} style={{ height: 96 }} />
          <div className={styles.skeletonBlock} style={{ height: 180 }} />
          <div className={styles.skeletonBlock} style={{ height: 120 }} />
        </div>
      ) : error !== null ? (
        <p className={styles.error}>{error}</p>
      ) : isEmpty ? (
        <p className={styles.emptyState}>
          还没有可统计的游玩记录。启动任意游戏一次，这里就会出现数据。
        </p>
      ) : stats ? (
        <div className={styles.body}>
          <div className={styles.metricRow}>
            <div className={styles.metricCard}>
              <span className={styles.metricLabel}>区间时长</span>
              <span className={styles.metricValue}>
                {formatPlayTime(stats.totalSeconds)}
              </span>
            </div>
            <div className={styles.metricCard}>
              <span className={styles.metricLabel}>本区间游戏数</span>
              <span className={styles.metricValue}>{stats.gameCount}</span>
            </div>
            <div className={styles.metricCard}>
              <span className={styles.metricLabel}>最长单次</span>
              <span className={styles.metricValue}>
                {formatPlayTime(stats.longestSessionSeconds)}
              </span>
            </div>
            <div className={styles.metricCard}>
              <span className={styles.metricLabel}>平均每次</span>
              <span className={styles.metricValue}>
                {stats.sessionCount > 0
                  ? formatPlayTime(Math.round(stats.totalSeconds / stats.sessionCount))
                  : "—"}
              </span>
            </div>
          </div>

          <div className={styles.trendRow}>
            <div className={styles.chartPanel}>
              <span className={styles.panelTitle}>时长</span>
              <div className={styles.chartRow}>
                <div className={styles.yAxis}>
                  <span>{compactDuration(barMax)}</span>
                  <span>{compactDuration(Math.round(barMax / 2))}</span>
                  <span>0</span>
                </div>
                <div className={styles.barChart}>
                  <div className={styles.gridLines} />
                {bars.map((bar) => (
                  <div key={bar.label} className={styles.barColumn}>
                    <div className={styles.barTrack}>
                      <div
                        className={styles.barFill}
                        style={{
                          height: `${Math.max(2, (bar.seconds / barMax) * 100)}%`,
                        }}
                        title={formatPlayTime(bar.seconds)}
                      />
                    </div>
                    <span className={styles.barLabel}>
                      {bar.showLabel ? bar.label : ""}
                    </span>
                  </div>
                ))}
              </div>
              </div>
            </div>
            <div className={styles.topPanel}>
              <span className={styles.panelTitle}>常玩排行</span>
              <ol className={styles.topList}>
                {topGames.map((game, index) => (
                  <li key={game.gameId}>
                    <button
                      type="button"
                      data-top-game-id={game.gameId}
                      className={
                        focusedGameId === game.gameId
                          ? `${styles.topItem} ${styles.topItemFocused}`
                          : styles.topItem
                      }
                      onClick={() => void openDetail(game.gameId)}
                    >
                      <span className={styles.topRank}>{index + 1}</span>
                      <span className={styles.topName}>{game.name}</span>
                      <span className={styles.topSeconds}>
                        {formatPlayTime(game.seconds)}
                      </span>
                    </button>
                  </li>
                ))}
              </ol>
            </div>
          </div>

          <div className={styles.heatmapPanel}>
            <span className={styles.panelTitle}>近 90 天</span>
            <div className={styles.heatmap}>
              {heatmap.map((point) => {
                const level =
                  point.seconds === 0
                    ? styles.heatZero
                    : point.seconds > heatmapMax / 2
                      ? styles.heatHigh
                      : styles.heatLow;
                return (
                  <span
                    key={point.date}
                    className={`${styles.heatCell} ${level}`}
                    title={`${point.date.slice(5)} · ${formatPlayTime(point.seconds)}`}
                  />
                );
              })}
            </div>
          </div>
        </div>
      ) : null}

      {detailGame !== null && (
        <GameDetailDialog
          game={detailGame}
          onClose={() => setDetailGame(null)}
          onUpdated={() => {
            // 改名 / 修正后排行与统计可能变化，静默重拉
            reload();
          }}
        />
      )}
    </div>
  );
}
