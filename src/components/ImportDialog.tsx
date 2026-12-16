/** 导入向导（阶段 F）：选包 → 摘要与预览（路径状态 / 重定位 / 目录映射 / 操作选择）→ 提交。
 *
 * 手柄：B 关闭（任务可 cancel）。
 */

import { useRef, useState } from "react";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";
import { gameApi } from "../services/gameApi";
import { toUserMessage } from "../services/errorMessages";
import { pushToast } from "../services/toastStore";
import { useGamepadDialog } from "../hooks/useGamepadDialog";
import type {
  ImportResultSummary,
  ImportTaskHandle,
  PreviewGame,
} from "../types/backup";
import styles from "./TransferDialog.module.css";

interface ImportDialogProps {
  onClose: () => void;
}

/** 路径状态徽章文案。 */
function statusLabel(status: PreviewGame["pathStatus"]): string {
  if (status === "matched") {
    return "✓ 路径已匹配";
  }
  if (status === "needs_relocation") {
    return "⚠ 需重新定位";
  }
  return "? 待验证";
}

/** 操作标签。 */
// eslint 未启用 —— 此 helper 供后续合并行展示使用，暂以注释引用避免 TS6133。
void actionLabel;
function actionLabel(action: string): string {
  if (action === "merge") {
    return "合并";
  }
  if (action === "skip") {
    return "跳过";
  }
  return "新增";
}

export default function ImportDialog({ onClose }: ImportDialogProps) {
  const dialogRef = useRef<HTMLDivElement>(null);
  const [task, setTask] = useState<ImportTaskHandle | null>(null);
  const [previews, setPreviews] = useState<PreviewGame[] | null>(null);
  const [loading, setLoading] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [relocatingId, setRelocatingId] = useState<string | null>(null);
  const [result, setResult] = useState<ImportResultSummary | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [sourceRoot, setSourceRoot] = useState("");
  const [targetRoot, setTargetRoot] = useState("");
  const [confirming, setConfirming] = useState(false);

  useGamepadDialog(dialogRef, {
    onBack: loading || committing ? undefined : onClose,
    hints: [{ key: "B", label: committing ? "提交中" : "关闭" }],
  });

  async function chooseAndInspect() {
    const selected = await openFileDialog({
      title: "选择迁移包",
      multiple: false,
      directory: false,
      filters: [{ name: "游戏库迁移包", extensions: ["gamelibrary"] }],
    });
    if (selected === null || Array.isArray(selected)) {
      return;
    }
    setLoading(true);
    setError(null);
    try {
      const handle = await gameApi.inspectImportPackage(selected);
      setTask(handle);
      setPreviews(handle.games);
    } catch (err) {
      setError(toUserMessage(err));
    } finally {
      setLoading(false);
    }
  }

  function updatePreview(entryId: string, patch: Partial<PreviewGame>) {
    setPreviews((current) =>
      current === null
        ? current
        : current.map((preview) =>
            preview.entry.id === entryId ? { ...preview, ...patch } : preview,
          ),
    );
  }

  async function relocate(preview: PreviewGame) {
    if (task === null) {
      return;
    }
    const selected = await openFileDialog({
      title: `重新定位「${preview.entry.name}」`,
      multiple: false,
      directory: false,
      filters: [{ name: "启动目标", extensions: ["exe", "lnk"] }],
    });
    if (selected === null || Array.isArray(selected)) {
      return;
    }
    setRelocatingId(preview.entry.id);
    try {
      const updated = await gameApi.relocateImportGame(
        task.taskId,
        preview.entry.id,
        selected,
      );
      updatePreview(preview.entry.id, {
        pathStatus: updated.pathStatus as PreviewGame["pathStatus"],
        resolvedLaunchPath: updated.resolvedLaunchPath,
        matchedLocalGameId: updated.matchedLocalGameId,
        action: updated.action as PreviewGame["action"],
      });
      pushToast("已重新定位", "info");
    } catch (err) {
      pushToast(toUserMessage(err));
    } finally {
      setRelocatingId(null);
    }
  }

  /** 目录映射：源根目录前缀替换为目标根目录后逐条重验（不存在的保持待重定位）。 */
  async function applyDirectoryMapping() {
    if (task === null || previews === null || sourceRoot === "" || targetRoot === "") {
      return;
    }
    const pending = previews.filter(
      (preview) =>
        preview.pathStatus === "needs_relocation" &&
        preview.entry.launchPath.toLowerCase().startsWith(sourceRoot.toLowerCase()),
    );
    let applied = 0;
    for (const preview of pending) {
      const suffix = preview.entry.launchPath.slice(sourceRoot.length);
      const candidate = `${targetRoot.replace(/[\\/]+$/, "")}\\${suffix.replace(/^[\\/]+/, "")}`;
      try {
        const updated = await gameApi.relocateImportGame(
          task.taskId,
          preview.entry.id,
          candidate,
        );
        updatePreview(preview.entry.id, {
          pathStatus: updated.pathStatus as PreviewGame["pathStatus"],
          resolvedLaunchPath: updated.resolvedLaunchPath,
          matchedLocalGameId: updated.matchedLocalGameId,
          action: updated.action as PreviewGame["action"],
        });
        applied += 1;
      } catch {
        // 该条目映射后不存在 → 保持待重定位
      }
    }
    pushToast(`目录映射：${applied}/${pending.length} 条已重新定位`, "info");
  }

  function setAction(entryId: string, action: PreviewGame["action"]) {
    updatePreview(entryId, { action });
  }

  function setAllActions(action: PreviewGame["action"]) {
    setPreviews((current) =>
      current === null
        ? current
        : current.map((preview) =>
            preview.pathStatus === "needs_relocation" && action === "merge"
              ? preview // 未重定位不能合并（无目标）——保持原操作
              : { ...preview, action },
          ),
    );
  }

  const planned = previews ?? [];
  const counts = {
    added: planned.filter((preview) => preview.action === "new").length,
    merged: planned.filter((preview) => preview.action === "merge").length,
    skipped: planned.filter((preview) => preview.action === "skip").length,
  };

  async function commit() {
    if (task === null || previews === null) {
      return;
    }
    setConfirming(false);
    setCommitting(true);
    try {
      const actions = previews
        .filter((preview) => preview.action !== "new" || preview.entry.id !== "")
        .map((preview) => ({
          entryId: preview.entry.id,
          action: preview.action,
          mergeTarget: preview.matchedLocalGameId,
        }));
      const summary = await gameApi.commitLibraryImport(task.taskId, actions);
      setResult(summary);
      pushToast(
        `导入完成：新增 ${summary.added} · 合并 ${summary.merged} · 跳过 ${summary.skipped}`,
        "info",
      );
    } catch (err) {
      setError(toUserMessage(err));
    } finally {
      setCommitting(false);
    }
  }

  async function handleCancel() {
    if (task !== null && result === null) {
      try {
        await gameApi.cancelLibraryImport(task.taskId);
      } catch {
        // 任务已消费（提交完成）属正常
      }
    }
    onClose();
  }

  return (
    <div className={styles.backdrop} role="presentation">
      <div
        ref={dialogRef}
        className={`${styles.dialog} ${styles.wide}`}
        role="dialog"
        aria-modal="true"
        aria-label="导入迁移包"
      >
        <h2 className={styles.title}>导入迁移包</h2>

        {result !== null ? (
          <div className={styles.body}>
            <p className={styles.line}>✓ 导入完成</p>
            <div className={styles.statGrid}>
              <span>新增 {result.added}</span>
              <span>合并 {result.merged}</span>
              <span>跳过 {result.skipped}</span>
              <span>待重定位 {result.relocatedPending}</span>
            </div>
            {result.relocatedPending > 0 && (
              <p className={styles.hint}>
                「待重定位」的游戏已导入元数据与历史 —— 请在游戏详情中重新定位后再启动。
              </p>
            )}
            {result.warnings.length > 0 && (
              <div className={styles.warningBox}>
                {result.warnings.map((warning, index) => (
                  <p key={index} className={styles.warningLine}>
                    {warning}
                  </p>
                ))}
              </div>
            )}
            <div className={styles.actions}>
              <button className={styles.confirm} type="button" onClick={onClose}>
                完成
              </button>
            </div>
          </div>
        ) : task === null ? (
          <div className={styles.body}>
            <p className={styles.line}>
              选择另一台电脑导出的迁移包（.gamelibrary），预览后按需重定位游戏路径并确认导入。
            </p>
            {error !== null && <p className={styles.error}>{error}</p>}
            <div className={styles.actions}>
              <button className={styles.cancel} type="button" disabled={loading} onClick={handleCancel}>
                取消
              </button>
              <button
                className={styles.confirm}
                type="button"
                disabled={loading}
                onClick={() => void chooseAndInspect()}
              >
                {loading ? "解析中…" : "选择迁移包"}
              </button>
            </div>
          </div>
        ) : (
          <>
            <div className={styles.body}>
              <div className={styles.statGrid}>
                <span>游戏 {task.summary.games} 个</span>
                <span>会话 {task.summary.sessions} 条</span>
                <span>资源 {task.summary.assets} 项</span>
                <span>导自 v{task.summary.appVersion}</span>
              </div>

              <div className={styles.mappingRow}>
                <input
                  className={styles.mappingInput}
                  placeholder="源根目录（如 D:\Games）"
                  value={sourceRoot}
                  onChange={(event) => setSourceRoot(event.currentTarget.value)}
                />
                <span className={styles.mappingArrow}>→</span>
                <input
                  className={styles.mappingInput}
                  placeholder="目标根目录（如 E:\Games）"
                  value={targetRoot}
                  onChange={(event) => setTargetRoot(event.currentTarget.value)}
                />
                <button
                  className={styles.mappingButton}
                  type="button"
                  onClick={() => void applyDirectoryMapping()}
                >
                  应用映射
                </button>
              </div>

              <div className={styles.previewHead}>
                <span>逐条操作：</span>
                <button type="button" onClick={() => setAllActions("new")}>
                  全部新增
                </button>
                <button type="button" onClick={() => setAllActions("skip")}>
                  全部跳过
                </button>
              </div>

              <div className={styles.previewList}>
                {previews === null
                  ? null
                  : previews.map((preview) => (
                      <div key={preview.entry.id} className={styles.previewRow}>
                        <span className={styles.previewName}>{preview.entry.name}</span>
                        <span
                          className={styles.statusBadge}
                          data-status={preview.pathStatus}
                        >
                          {statusLabel(preview.pathStatus)}
                        </span>
                        <span className={styles.previewMeta}>
                          {preview.sessionsCount} 次 ·{" "}
                          {formatPlayTime(preview.totalPlaySeconds)}
                        </span>
                        <select
                          className={styles.actionSelect}
                          value={preview.action}
                          onChange={(event) =>
                            setAction(
                              preview.entry.id,
                              event.currentTarget.value as PreviewGame["action"],
                            )
                          }
                        >
                          <option value="new">新增</option>
                          {preview.matchedLocalGameId !== null && (
                            <option value="merge">合并到本机</option>
                          )}
                          <option value="skip">跳过</option>
                        </select>
                        {preview.pathStatus === "needs_relocation" && (
                          <button
                            type="button"
                            disabled={relocatingId !== null}
                            onClick={() => void relocate(preview)}
                          >
                            {relocatingId === preview.entry.id ? "定位中…" : "重新定位"}
                          </button>
                        )}
                      </div>
                    ))}
              </div>

              {error !== null && <p className={styles.error}>{error}</p>}
              <p className={styles.hint}>
                合并 = 会话历史并入本机同名记录（累计时长重算，不重复统计）；同名但路径不同不会自动合并。
              </p>
            </div>

            <div className={styles.actions}>
              <button
                className={styles.cancel}
                type="button"
                disabled={committing}
                onClick={() => void handleCancel()}
              >
                取消
              </button>
              <button
                className={styles.confirm}
                type="button"
                disabled={committing || planned.every((preview) => preview.action === "skip")}
                onClick={() => setConfirming(true)}
              >
                {committing ? "导入中…" : `导入（新增 ${counts.added} · 合并 ${counts.merged}）`}
              </button>
            </div>
          </>
        )}

        {confirming && (
          <div className={styles.nestedBackdrop} role="presentation">
            <div className={styles.nestedDialog} role="alertdialog" aria-modal="true">
              <p className={styles.line}>
                将导入：新增 {counts.added} · 合并 {counts.merged} · 跳过 {counts.skipped}。
              </p>
              <p className={styles.hint}>
                累计时长按最终会话集合重算，不会重复统计；正在计时的游戏会被拒绝。
              </p>
              <div className={styles.actions}>
                <button
                  className={styles.cancel}
                  type="button"
                  onClick={() => setConfirming(false)}
                >
                  再看看
                </button>
                <button
                  className={styles.confirm}
                  type="button"
                  onClick={() => void commit()}
                >
                  确认导入
                </button>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

function formatPlayTime(seconds: number): string {
  if (seconds <= 0) {
    return "0 分钟";
  }
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.round((seconds % 3600) / 60);
  if (hours === 0) {
    return `${minutes} 分钟`;
  }
  return minutes === 0 ? `${hours} 小时` : `${hours} 小时 ${minutes} 分`;
}
