/** 手动补记对话框（S4'，ADR-30 / 34）：日期 + 开始时间 + 时长 + 预览。
 *
 * 校验就地提示（不弹 toast）：时长 1 分钟 ~ 24 小时；日期不晚于今天；
 * 日期为今天时开始时间不晚于当前时刻。
 */

import { useMemo, useState } from "react";
import { gameApi } from "../services/gameApi";
import { toUserMessage } from "../services/errorMessages";
import { pushToast } from "../services/toastStore";
import { formatPlayTime } from "../utils/format";
import type { Game } from "../types/game";
import styles from "./AddSessionDialog.module.css";

function pad(value: number): string {
  return String(value).padStart(2, "0");
}

function localDateToday(): string {
  const now = new Date();
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
}

function localTimeOneHourAgo(): string {
  const now = new Date(Date.now() - 3_600_000);
  return `${pad(now.getHours())}:${pad(now.getMinutes())}`;
}

export default function AddSessionDialog({
  game,
  onClose,
  onAdded,
}: {
  game: Game;
  onClose: () => void;
  /** 补记成功后的回调：刷新会话列表、统计数字与库列表。 */
  onAdded: () => void;
}) {
  const [date, setDate] = useState(localDateToday());
  const [time, setTime] = useState(localTimeOneHourAgo());
  const [hours, setHours] = useState(1);
  const [minutes, setMinutes] = useState(0);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);

  const durationSeconds = hours * 3600 + minutes * 60;
  const today = localDateToday();
  const nowTime = (() => {
    const now = new Date();
    return `${pad(now.getHours())}:${pad(now.getMinutes())}`;
  })();

  const dateInvalid = date > today;
  const timeInvalid = date === today && time > nowTime;
  const durationInvalid =
    durationSeconds < 60 || durationSeconds > 86_400;

  const startedIso = useMemo(() => {
    if (dateInvalid || timeInvalid || time === "") {
      return null;
    }
    const parsed = new Date(`${date}T${time}:00`);
    return Number.isNaN(parsed.getTime()) ? null : parsed.toISOString();
  }, [date, time, dateInvalid, timeInvalid]);

  const endedIso = useMemo(() => {
    if (startedIso === null) {
      return null;
    }
    return new Date(
      new Date(startedIso).getTime() + durationSeconds * 1000,
    ).toISOString();
  }, [startedIso, durationSeconds]);

  function submit() {
    if (dateInvalid) {
      setFormError("日期不能晚于今天");
      return;
    }
    if (timeInvalid) {
      setFormError("开始时间不能晚于现在");
      return;
    }
    if (durationInvalid) {
      setFormError("补记时长需在 1 分钟到 24 小时之间");
      return;
    }
    if (startedIso === null) {
      setFormError("开始时间无效");
      return;
    }
    setSaving(true);
    void (async () => {
      try {
        const item = await gameApi.addManualSession({
          gameId: game.id,
          startedAt: startedIso,
          durationSeconds,
        });
        pushToast(`已补记 ${formatPlayTime(item.durationSeconds)}`, "info");
        onAdded();
        onClose();
      } catch (err) {
        setFormError(toUserMessage(err));
        setSaving(false);
      }
    })();
  }

  const preview =
    startedIso !== null && endedIso !== null
      ? (() => {
          const startLocal = new Date(startedIso);
          const endLocal = new Date(endedIso);
          const stamp = (d: Date) =>
            `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
          return `将记为 ${stamp(startLocal)} → ${stamp(endLocal)}，共 ${formatPlayTime(durationSeconds)}`;
        })()
      : null;

  return (
    <div className={styles.backdrop} role="presentation">
      <form
        className={styles.dialog}
        role="dialog"
        aria-modal="true"
        aria-label="补记一次游玩"
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        <header className={styles.header}>
          <h2 className={styles.title}>补记一次游玩</h2>
          <span className={styles.gameName}>{game.name}</span>
        </header>

        <div className={styles.body}>
          <label className={styles.field}>
            <span className={styles.fieldLabel}>日期</span>
            <input
              type="date"
              value={date}
              max={today}
              onChange={(event) => setDate(event.currentTarget.value)}
            />
          </label>
          <label className={styles.field}>
            <span className={styles.fieldLabel}>开始时间</span>
            <input
              type="time"
              value={time}
              onChange={(event) => setTime(event.currentTarget.value)}
            />
          </label>
          <div className={styles.field}>
            <span className={styles.fieldLabel}>时长</span>
            <div className={styles.durationRow}>
              <label className={styles.durationPart}>
                <input
                  type="number"
                  min={0}
                  max={23}
                  value={hours}
                  onChange={(event) => setHours(Number(event.currentTarget.value))}
                />
                小时
              </label>
              <label className={styles.durationPart}>
                <select
                  value={minutes}
                  onChange={(event) => setMinutes(Number(event.currentTarget.value))}
                >
                  {[0, 5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55].map((value) => (
                    <option key={value} value={value}>
                      {pad(value)}
                    </option>
                  ))}
                </select>
                分钟
              </label>
            </div>
          </div>

          {preview !== null && <p className={styles.preview}>{preview}</p>}
          {formError !== null && <p className={styles.formError}>{formError}</p>}

          <p className={styles.hint}>
            实际时长与墙钟跨度不一致是正常的 —— 休眠期间不计时。
          </p>
        </div>

        <footer className={styles.footer}>
          <button
            className={styles.ghost}
            type="button"
            disabled={saving}
            onClick={onClose}
          >
            取消
          </button>
          <button
            className={styles.primary}
            type="submit"
            disabled={saving || dateInvalid || timeInvalid || durationInvalid}
          >
            {saving ? "保存中…" : "补记"}
          </button>
        </footer>
      </form>
    </div>
  );
}
