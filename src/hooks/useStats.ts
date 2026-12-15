import { useCallback, useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { gameApi } from "../services/gameApi";
import { toUserMessage } from "../services/errorMessages";
import { SESSION_EVENTS } from "../types/session";
import type { PlayStats, StatsRange } from "../types/stats";

/** 统计页状态：区间选择 + 双查询（当前区间 + 全库热力图）+ 会话结束静默刷新。 */
export function useStats() {
  const [range, setRange] = useState<StatsRange>("week");
  const [stats, setStats] = useState<PlayStats | null>(null);
  // 「全部」区间用于热力图（近 90 天）与空态判断，与所选区间无关
  const [allStats, setAllStats] = useState<PlayStats | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async (next: StatsRange, silent = false) => {
    if (!silent) {
      setLoading(true);
    }
    try {
      const [current, all] = await Promise.all([
        gameApi.getPlayStats(next),
        gameApi.getPlayStats("all"),
      ]);
      setStats(current);
      setAllStats(all);
      setError(null);
    } catch (err) {
      setError(toUserMessage(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load(range);
  }, [range, load]);

  // 恢复成功 → 全量重拉（backup-restore 阶段 E）
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen("data://restored", () => {
      void load(range, true);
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
  }, [range, load]);

  // 会话结束 → 静默重拉（页面已卸载时监听随之解除）
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    void listen(SESSION_EVENTS.ended, () => {
      void load(range, true);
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
  }, [range, load]);

  return {
    range,
    setRange,
    stats,
    allStats,
    loading,
    error,
    /** 静默重拉当前区间（供详情保存后刷新）。 */
    reload: () => load(range, true),
  };
}
