/** 备份 / 删除的二次确认对话框（阶段 E）。
 *
 * 复用设置页的 Dialog 视觉与手柄导航模式：B 取消，A 确认。
 */

import { useRef } from "react";
import { useGamepadDialog } from "../hooks/useGamepadDialog";
import styles from "./BackupConfirmDialog.module.css";

interface BackupConfirmDialogProps {
  title: string;
  /** 正文行（按顺序展示）。 */
  lines: string[];
  confirmLabel: string;
  danger?: boolean;
  busy?: boolean;
  onConfirm: () => void;
  onClose: () => void;
}

export default function BackupConfirmDialog({
  title,
  lines,
  confirmLabel,
  danger = false,
  busy = false,
  onConfirm,
  onClose,
}: BackupConfirmDialogProps) {
  const dialogRef = useRef<HTMLDivElement>(null);

  useGamepadDialog(dialogRef, {
    onBack: onClose,
    hints: [
      { key: "A", label: confirmLabel },
      { key: "B", label: "取消" },
    ],
  });

  return (
    <div className={styles.backdrop} role="presentation">
      <div
        ref={dialogRef}
        className={styles.dialog}
        role="alertdialog"
        aria-modal="true"
        aria-label={title}
      >
        <h2 className={styles.title}>{title}</h2>
        <div className={styles.lines}>
          {lines.map((line, index) => (
            <p key={index} className={styles.line}>
              {line}
            </p>
          ))}
        </div>
        <div className={styles.actions}>
          <button
            className={styles.cancel}
            type="button"
            disabled={busy}
            onClick={onClose}
          >
            取消
          </button>
          <button
            className={danger ? styles.confirmDanger : styles.confirm}
            type="button"
            disabled={busy}
            onClick={onConfirm}
          >
            {busy ? "处理中…" : confirmLabel}
          </button>
        </div>
      </div>
    </div>
  );
}
