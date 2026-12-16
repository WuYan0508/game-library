/** 导出向导（阶段 F）：说明 → 选择保存位置 → 执行 → 结果与警告。
 *
 * 沿用设置页 Dialog 视觉与手柄导航（B 取消）。
 */

import { useRef, useState } from "react";
import { save } from "@tauri-apps/plugin-dialog";
import { revealItemInDir } from "@tauri-apps/plugin-opener";
import { gameApi } from "../services/gameApi";
import { toUserMessage } from "../services/errorMessages";
import { pushToast } from "../services/toastStore";
import { useGamepadDialog } from "../hooks/useGamepadDialog";
import type { ExportResult } from "../types/backup";
import styles from "./TransferDialog.module.css";

interface ExportDialogProps {
  onClose: () => void;
}

export default function ExportDialog({ onClose }: ExportDialogProps) {
  const dialogRef = useRef<HTMLDivElement>(null);
  const [running, setRunning] = useState(false);
  const [result, setResult] = useState<ExportResult | null>(null);
  const [savedPath, setSavedPath] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useGamepadDialog(dialogRef, {
    onBack: running ? undefined : onClose,
    hints: [{ key: "B", label: running ? "导出中" : "关闭" }],
  });

  async function chooseAndExport() {
    const target = await save({
      title: "选择迁移包保存位置",
      defaultPath: "my-library.gamelibrary",
      filters: [{ name: "游戏库迁移包", extensions: ["gamelibrary"] }],
    });
    if (target === null) {
      return; // 用户取消
    }
    setRunning(true);
    setError(null);
    try {
      // 系统保存对话框已做覆盖确认 → 告知后端允许覆盖
      const result = await gameApi.exportLibrary(target, true);
      setResult(result);
      setSavedPath(target);
      pushToast("导出完成", "info");
    } catch (err) {
      setError(toUserMessage(err));
    } finally {
      setRunning(false);
    }
  }

  async function openFolder() {
    if (savedPath === null) {
      return;
    }
    try {
      await revealItemInDir(savedPath);
    } catch (err) {
      pushToast(toUserMessage(err));
    }
  }

  return (
    <div className={styles.backdrop} role="presentation">
      <div
        ref={dialogRef}
        className={styles.dialog}
        role="dialog"
        aria-modal="true"
        aria-label="导出游戏库"
      >
        <h2 className={styles.title}>导出游戏库</h2>

        {result === null ? (
          <div className={styles.body}>
            <p className={styles.line}>
              将游戏信息、游玩历史与封面图标导出为迁移包（.gamelibrary），
              可在另一台电脑的「导入迁移包」中恢复。
            </p>
            <p className={styles.hint}>
              不包含游戏安装文件与启动器文件；正在计时的游戏本次会话不会导出。
            </p>
            {error !== null && <p className={styles.error}>{error}</p>}
            <div className={styles.actions}>
              <button
                className={styles.cancel}
                type="button"
                disabled={running}
                onClick={onClose}
              >
                取消
              </button>
              <button
                className={styles.confirm}
                type="button"
                disabled={running}
                onClick={() => void chooseAndExport()}
              >
                {running ? "导出中…" : "选择保存位置"}
              </button>
            </div>
          </div>
        ) : (
          <div className={styles.body}>
            <p className={styles.line}>✓ 导出完成：{savedPath}</p>
            <div className={styles.statGrid}>
              <span>游戏 {result.games} 个</span>
              <span>会话 {result.sessions} 条</span>
              <span>资源 {result.assets} 项</span>
              <span>包大小 {formatSize(result.sizeBytes)}</span>
            </div>
            {result.warnings.length > 0 && (
              <div className={styles.warningBox}>
                <p className={styles.warningTitle}>警告：</p>
                {result.warnings.map((warning, index) => (
                  <p key={index} className={styles.warningLine}>
                    {warning}
                  </p>
                ))}
              </div>
            )}
            <div className={styles.actions}>
              <button className={styles.cancel} type="button" onClick={openFolder}>
                打开所在目录
              </button>
              <button className={styles.confirm} type="button" onClick={onClose}>
                完成
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

function formatSize(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
