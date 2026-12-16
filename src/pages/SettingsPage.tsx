import { useEffect, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { disable, enable, isEnabled } from "@tauri-apps/plugin-autostart";
import {
  getStoredAppearance,
  getStoredTranslucent,
  setAppearance,
  setTranslucent,
  type Appearance,
} from "../services/theme";
import {
  getConnectedGamepadName,
  getStoredGamepadEnabled,
  setGamepadEnabled,
} from "../services/gamepad";
import GamepadTester from "../components/GamepadTester";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useGamepadDialog } from "../hooks/useGamepadDialog";
import { gameApi } from "../services/gameApi";
import { toUserMessage } from "../services/errorMessages";
import { pushToast } from "../services/toastStore";
import { listen } from "@tauri-apps/api/event";
import BackupConfirmDialog from "../components/BackupConfirmDialog";
import ExportDialog from "../components/ExportDialog";
import ImportDialog from "../components/ImportDialog";
import type { BackupInfo, BackupSettings } from "../types/backup";
import styles from "./SettingsPage.module.css";
import ChangelogDialog from "../components/ChangelogDialog";
import UpdateChecker from "../components/UpdateChecker";

function formatBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)} KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function formatStamp(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return "—";
  }
  return date.toLocaleString("zh-CN", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

interface SettingsPageProps {
  onBack: () => void;
}

const APPEARANCE_OPTIONS: Array<{
  value: Appearance;
  label: string;
  hint: string;
}> = [
  { value: "dark", label: "深色", hint: "默认主题" },
  { value: "light", label: "白色", hint: "明亮主题" },
];

export default function SettingsPage({ onBack }: SettingsPageProps) {
  const pageRef = useRef<HTMLDivElement>(null);
  // 设置页手柄层：上下在按钮/开关间移动焦点，A 激活，B 返回游戏库
  useGamepadDialog(pageRef, {
    onBack,
    hints: [
      { key: "A", label: "确认" },
      { key: "B", label: "返回" },
    ],
  });
  // null = 还在读取当前状态
  const [autoStart, setAutoStart] = useState<boolean | null>(null);
  const [appearance, setAppearancePref] = useState<Appearance>(
    getStoredAppearance(),
  );
  // null = 还在读取当前状态
  const [closeToTray, setCloseToTray] = useState<boolean | null>(null);
  const [translucent, setTranslucentPref] = useState(getStoredTranslucent());
  const [gamepadControl, setGamepadControlPref] = useState(
    getStoredGamepadEnabled(),
  );
  const [gamepadName, setGamepadName] = useState<string | null>(null);
  const [version, setVersion] = useState<string | null>(null);
  // 数据安全 · 备份与恢复（阶段 E）
  const [backupSettings, setBackupSettings] =
    useState<BackupSettings | null>(null);
  const [backups, setBackups] = useState<BackupInfo[] | null>(null);
  const [creatingBackup, setCreatingBackup] = useState(false);
  const [restoringId, setRestoringId] = useState<string | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [confirmRestore, setConfirmRestore] = useState<BackupInfo | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<BackupInfo | null>(null);
  const [exportOpen, setExportOpen] = useState(false);
  const [importOpen, setImportOpen] = useState(false);
  const [changelogOpen, setChangelogOpen] = useState(false);
  const [reextracting, setReextracting] = useState(false);
  const [reextractResult, setReextractResult] = useState<string | null>(null);

  useEffect(() => {
    void getVersion()
      .then(setVersion)
      .catch(() => setVersion(null));
  }, []);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const value = await isEnabled();
        if (!cancelled) {
          setAutoStart(value);
        }
      } catch {
        // 读取失败按「未开启」展示；真正切换失败时会有 Toast
        if (!cancelled) {
          setAutoStart(false);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    void (async () => {
      try {
        const value = await gameApi.getCloseToTray();
        if (!cancelled) {
          setCloseToTray(value);
        }
      } catch {
        // 读取失败按「开启」展示（默认行为）
        if (!cancelled) {
          setCloseToTray(true);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  async function handleReextract() {
    setReextracting(true);
    setReextractResult(null);
    try {
      const report = await gameApi.reextractMissingIcons();
      const parts = [`已修复 ${report.fixed} 个`, `完好 ${report.alreadyOk} 个`];
      if (report.failed.length > 0) {
        parts.push(`失败 ${report.failed.length} 个：${report.failed.map((f) => `${f.name}（${f.reason}）`).join("；")}`);
      }
      setReextractResult(parts.join("，"));
    } catch (error) {
      pushToast(toUserMessage(error));
    } finally {
      setReextracting(false);
    }
  }

  async function toggleCloseToTray() {
    if (closeToTray === null) {
      return;
    }
    const target = !closeToTray;
    setCloseToTray(target);
    try {
      await gameApi.setCloseToTray(target);
    } catch (error) {
      setCloseToTray(!target);
      pushToast(toUserMessage(error));
    }
  }

  async function toggleAutoStart() {
    if (autoStart === null) {
      return;
    }
    const target = !autoStart;
    setAutoStart(target); // 乐观更新，失败回滚
    try {
      if (target) {
        await enable();
      } else {
        await disable();
      }
    } catch (error) {
      setAutoStart(!target);
      pushToast(toUserMessage(error));
    }
  }

  function changeAppearance(pref: Appearance) {
    setAppearancePref(pref);
    setAppearance(pref);
  }

  /** 切换通透模式：持久化 + 同步窗口 Acrylic 与透明变量。 */
  function changeTranslucent(enabled: boolean) {
    setTranslucentPref(enabled);
    setTranslucent(enabled);
  }

  /** 切换手柄控制：持久化并启停轮询。 */
  function changeGamepadControl(enabled: boolean) {
    setGamepadEnabled(enabled);
    setGamepadControlPref(enabled);
  }

  // 手柄连接状态实时显示（每秒刷新；浏览器需按一次手柄键才会激活连接）
  useEffect(() => {
    const timer = window.setInterval(() => {
      setGamepadName(getConnectedGamepadName());
    }, 1000);
    return () => window.clearInterval(timer);
  }, []);

  // ---- 数据安全 · 备份与恢复（阶段 E）----

  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | null = null;
    const load = async () => {
      try {
        const [settings, list] = await Promise.all([
          gameApi.getBackupSettings(),
          gameApi.listBackups(),
        ]);
        if (disposed) {
          return;
        }
        setBackupSettings(settings);
        setBackups(list);
      } catch (err) {
        if (!disposed) {
          pushToast(toUserMessage(err));
        }
      }
    };
    void load();
    void listen("backup://changed", () => {
      void load();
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
  }, []);

  async function runManualBackup() {
    setCreatingBackup(true);
    try {
      const info = await gameApi.createBackup();
      pushToast(`已备份（${formatBytes(info.databaseSizeBytes + info.resourcesSizeBytes)}）`, "info");
      setBackups(await gameApi.listBackups());
    } catch (err) {
      pushToast(toUserMessage(err));
    } finally {
      setCreatingBackup(false);
    }
  }

  async function changeAutoEnabled(value: boolean) {
    if (backupSettings === null) {
      return;
    }
    try {
      await gameApi.updateBackupSettings(value, backupSettings.keepCount);
      setBackupSettings({ ...backupSettings, autoEnabled: value });
      pushToast(value ? "已开启自动备份" : "已关闭自动备份", "info");
    } catch (err) {
      pushToast(toUserMessage(err));
    }
  }

  async function changeKeepCount(count: number) {
    if (backupSettings === null) {
      return;
    }
    try {
      await gameApi.updateBackupSettings(backupSettings.autoEnabled, count);
      setBackupSettings({ ...backupSettings, keepCount: count });
      pushToast(`保留份数已设为 ${count}`, "info");
    } catch (err) {
      pushToast(toUserMessage(err));
    }
  }

  async function runRestore(info: BackupInfo) {
    setConfirmRestore(null);
    setRestoringId(info.id);
    try {
      const result = await gameApi.restoreBackup(info.id);
      pushToast(
        `已恢复：当前游戏库回退到该备份（${result.gamesCount} 个游戏）`,
        "info",
      );
      setBackups(await gameApi.listBackups());
    } catch (err) {
      pushToast(toUserMessage(err));
    } finally {
      setRestoringId(null);
    }
  }

  async function runDelete(info: BackupInfo) {
    setConfirmDelete(null);
    setDeletingId(info.id);
    try {
      await gameApi.deleteBackup(info.id);
      pushToast("已删除该份备份", "info");
      setBackups(await gameApi.listBackups());
    } catch (err) {
      pushToast(toUserMessage(err));
    } finally {
      setDeletingId(null);
    }
  }

  async function checkBackup(info: BackupInfo) {
    try {
      const details = await gameApi.getBackupDetails(info.id);
      if (details.info.status === "verified" && details.manifest.verified) {
        pushToast(
          `校验通过：数据库 ${details.manifest.databaseIntegrity}，资源 ${details.manifest.assets.length} 项`,
          "info",
        );
      } else {
        pushToast(`校验发现问题：该备份标记为 ${details.info.status}`, "info");
      }
    } catch (err) {
      pushToast(toUserMessage(err));
    }
  }

  return (
    <div ref={pageRef} className={styles.page}>
      <header className={styles.topBar}>
        <button className={styles.backButton} type="button" onClick={onBack}>
          ← 返回游戏库
        </button>
        <h1 className={styles.heading}>设置</h1>
      </header>

      <main className={styles.content}>
        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>开机自启动</h2>
          <div className={styles.sectionBody}>
            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  登录 Windows 后自动启动游戏库
                </span>
                <span className={styles.settingDesc}>
                  {autoStart === null
                    ? "正在读取当前状态…"
                    : autoStart
                      ? "已开启：开机后游戏库会自动运行"
                      : "已关闭：需要手动打开游戏库"}
                </span>
              </div>
              <button
                className={
                  autoStart ? `${styles.switch} ${styles.switchOn}` : styles.switch
                }
                type="button"
                role="switch"
                aria-checked={autoStart === true}
                disabled={autoStart === null}
                onClick={() => void toggleAutoStart()}
              >
                <span className={styles.knob} />
              </button>
            </div>
          </div>
        </section>

        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>关闭按钮行为</h2>
          <div className={styles.sectionBody}>
            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>
                  关闭时最小化到系统托盘
                </span>
                <span className={styles.settingDesc}>
                  {closeToTray === null
                    ? "正在读取当前状态…"
                    : closeToTray
                      ? "点 ✕ 只是隐藏到托盘；托盘图标右键可选择打开或退出"
                      : "点 ✕ 将直接退出游戏库"}
                </span>
              </div>
              <button
                className={
                  closeToTray
                    ? `${styles.switch} ${styles.switchOn}`
                    : styles.switch
                }
                type="button"
                role="switch"
                aria-checked={closeToTray === true}
                disabled={closeToTray === null}
                onClick={() => void toggleCloseToTray()}
              >
                <span className={styles.knob} />
              </button>
            </div>
          </div>
        </section>

        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>软件外观</h2>
          <div className={styles.sectionBody}>
            <div className={styles.appearanceRow}>
              {APPEARANCE_OPTIONS.map((option) => (
                <button
                  key={option.value}
                  type="button"
                  className={
                    appearance === option.value
                      ? `${styles.appearanceOption} ${styles.selected}`
                      : styles.appearanceOption
                  }
                  onClick={() => changeAppearance(option.value)}
                >
                  <span
                    className={styles.appearancePreview}
                    data-preview={option.value}
                  />
                  <span className={styles.appearanceLabel}>{option.label}</span>
                  <span className={styles.appearanceHint}>{option.hint}</span>
                </button>
              ))}
            </div>
            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>通透模式</span>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={translucent}
                aria-label="通透模式"
                title="开启后窗口背景透过桌面（Acrylic 磨砂）；关闭则为不透明背景"
                className={
                  translucent ? `${styles.switch} ${styles.switchOn}` : styles.switch
                }
                onClick={() => changeTranslucent(!translucent)}
              >
                <span className={styles.switchKnob} />
              </button>
            </div>
          </div>
        </section>

        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>手柄控制</h2>
          <div className={styles.sectionBody}>
            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>手柄控制</span>
                <span className={styles.settingDesc}>
                  使用手柄导航游戏库：方向键 / 左摇杆选择，A 启动，Y 详情，B 返回，菜单键打开设置
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={gamepadControl}
                aria-label="手柄控制"
                className={
                  gamepadControl
                    ? `${styles.switch} ${styles.switchOn}`
                    : styles.switch
                }
                onClick={() => changeGamepadControl(!gamepadControl)}
              >
                <span className={styles.switchKnob} />
              </button>
            </div>
            {gamepadControl && (
              <p className={styles.settingDesc}>
                {gamepadName
                  ? `已连接：${gamepadName}`
                  : "未检测到手柄 —— 请确认手柄已连接，并在应用聚焦时按一下任意手柄键"}
              </p>
            )}
            {gamepadControl && (
              <div className={styles.testerWrap}>
                <GamepadTester />
              </div>
            )}
          </div>
        </section>

        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>数据安全 · 备份与恢复</h2>
          <div className={styles.sectionBody}>
            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>自动备份</span>
                <span className={styles.settingDesc}>
                  每日本地 02:00 检查一次，当日未备份会在启动后补做；保留最近{" "}
                  {backupSettings?.keepCount ?? 14} 份
                </span>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={backupSettings?.autoEnabled ?? true}
                aria-label="自动备份"
                className={
                  (backupSettings?.autoEnabled ?? true)
                    ? `${styles.switch} ${styles.switchOn}`
                    : styles.switch
                }
                onClick={() => void changeAutoEnabled(!(backupSettings?.autoEnabled ?? true))}
              >
                <span className={styles.switchKnob} />
              </button>
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>保留份数</span>
                <span className={styles.settingDesc}>
                  最近成功备份：{" "}
                  {backups !== null && backups.length > 0
                    ? formatStamp(backups[0].createdAt)
                    : "还没有备份"}
                </span>
              </div>
              <div className={styles.keepRow}>
                {[7, 14, 30].map((count) => (
                  <button
                    key={count}
                    type="button"
                    className={
                      backupSettings?.keepCount === count
                        ? `${styles.keepOption} ${styles.keepOptionActive}`
                        : styles.keepOption
                    }
                    onClick={() => void changeKeepCount(count)}
                  >
                    {count} 份
                  </button>
                ))}
              </div>
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>立即备份</span>
                <span className={styles.settingDesc}>
                  备份当前游戏库与封面图标（存放于应用数据目录的 backups 文件夹）
                </span>
              </div>
              <button
                className={styles.actionButton}
                type="button"
                disabled={creatingBackup}
                onClick={() => void runManualBackup()}
              >
                {creatingBackup ? "备份中…" : "立即备份"}
              </button>
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>备份列表</span>
                <span className={styles.settingDesc}>
                  恢复会替换当前游戏库；主题、通透模式、手柄与排序等界面设置不受影响
                </span>
              </div>
              <button
                className={styles.actionButton}
                type="button"
                onClick={() => void gameApi.openBackupDir()}
              >
                打开目录
              </button>
            </div>

            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>导出 / 导入迁移包</span>
                <span className={styles.settingDesc}>
                  跨电脑迁移游戏库：导出为 .gamelibrary 文件，在目标电脑导入（可重定位游戏路径）
                </span>
              </div>
              <div className={styles.keepRow}>
                <button
                  className={styles.keepOption}
                  type="button"
                  onClick={() => setExportOpen(true)}
                >
                  导出
                </button>
                <button
                  className={styles.keepOption}
                  type="button"
                  onClick={() => setImportOpen(true)}
                >
                  导入
                </button>
              </div>
            </div>

            <div className={styles.backupList}>
              {backups === null ? (
                <p className={styles.backupEmpty}>加载中…</p>
              ) : backups.length === 0 ? (
                <p className={styles.backupEmpty}>还没有备份 —— 点击「立即备份」创建第一份。</p>
              ) : (
                backups.map((backup) => (
                  <div key={backup.id} className={styles.backupRow}>
                    <div className={styles.backupInfo}>
                      <span className={styles.backupStamp}>
                        {formatStamp(backup.createdAt)}
                      </span>
                      <span className={styles.kindBadge} data-kind={backup.kind}>
                        {backup.kind === "auto"
                          ? "自动"
                          : backup.kind === "manual"
                            ? "手动"
                            : "恢复前"}
                      </span>
                      <span className={styles.backupMeta}>
                        {formatBytes(
                          backup.databaseSizeBytes + backup.resourcesSizeBytes,
                        )}{" "}
                        · v{backup.appVersion}
                      </span>
                      <span
                        className={styles.statusBadge}
                        data-status={backup.status}
                        title={`数据库完整性：${backup.integrity || "未知"}`}
                      >
                        {backup.status === "verified"
                          ? "✓ 完整"
                          : backup.status === "warning"
                            ? "⚠ 资源缺失"
                            : "✗ 损坏"}
                      </span>
                    </div>
                    <div className={styles.backupActions}>
                      <button type="button" onClick={() => void checkBackup(backup)}>
                        检查
                      </button>
                      <button
                        type="button"
                        disabled={restoringId !== null}
                        onClick={() => setConfirmRestore(backup)}
                      >
                        恢复
                      </button>
                      <button
                        type="button"
                        className={styles.deleteAction}
                        disabled={deletingId !== null}
                        onClick={() => setConfirmDelete(backup)}
                      >
                        删除
                      </button>
                    </div>
                  </div>
                ))
              )}
            </div>
          </div>
        </section>

        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>注意事项</h2>
          <div className={styles.sectionBody}>
            <ol className={styles.notesList}>
              <li>
                该软件用于实现单软件打开电脑内所有游戏，利好多平台玩家以及学习版玩家。
              </li>
              <li>
                当前该软件自动扫描功能仅支持 Steam、Epic 以及 NVIDIA App
                中可识别的软件，后续会开发其他平台的识别。若识别不到想添加的游戏，请手动导入或者指定目录扫描。
              </li>
              <li>
                如需打开 WeGame
                中的游戏，请手动导入游戏启动器（注意是游戏自带的启动器，不是通过
                WeGame 启动的快捷方式）。
              </li>
            </ol>
          </div>
        </section>

        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>维护</h2>
          <div className={styles.sectionBody}>
            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>重新提取缺失的图标</span>
                <span className={styles.settingDesc}>
                  扫描库中图标文件丢失的游戏，从启动目标重新提取（用于重装系统 / 清理数据目录后的恢复）
                </span>
              </div>
              <button
                className={styles.actionButton}
                type="button"
                disabled={reextracting}
                onClick={() => void handleReextract()}
              >
                {reextracting ? "提取中…" : "开始修复"}
              </button>
            </div>
            {reextractResult && (
              <p className={styles.maintenanceResult}>{reextractResult}</p>
            )}
          </div>
        </section>

        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>检查更新</h2>
          <div className={styles.sectionBody}>
            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>检查并安装更新</span>
                <span className={styles.settingDesc}>
                  需要联网访问 GitHub Releases；仅在你点击时联网，不做后台自动检查
                </span>
              </div>
              <UpdateChecker />
            </div>
          </div>
        </section>

        <section className={styles.section}>
          <h2 className={styles.sectionTitle}>更新日志</h2>
          <div className={styles.sectionBody}>
            <div className={styles.settingRow}>
              <div className={styles.settingText}>
                <span className={styles.settingLabel}>查看各版本新增内容</span>
                <span className={styles.settingDesc}>
                  只记录新增的功能，当前版本{" "}
                  {version ? version.replace(/\.0$/, "") : "未知"}
                </span>
              </div>
              <button
                className={styles.actionButton}
                type="button"
                onClick={() => setChangelogOpen(true)}
              >
                查看
              </button>
            </div>
          </div>
        </section>

        <p className={styles.versionLine}>
          {version
            ? `游戏库 · 版本 ${version.replace(/\.0$/, "")}`
            : "游戏库"}
          <a
            className={styles.repoLink}
            href="https://github.com/WuYan0508/game-library"
            onClick={(event) => {
              event.preventDefault();
              void openUrl("https://github.com/WuYan0508/game-library");
            }}
          >
            GitHub 仓库
          </a>
        </p>

        {confirmRestore !== null && (
          <BackupConfirmDialog
            title="恢复确认"
            lines={[
              `将用「${formatStamp(confirmRestore.createdAt)} · ${confirmRestore.kind === "auto" ? "自动" : confirmRestore.kind === "manual" ? "手动" : "恢复前"}」这份备份替换当前游戏库。`,
              `该备份的应用版本 v${confirmRestore.appVersion}；若其结构较旧，恢复时会自动升级。`,
              "有游戏正在计时会被拒绝恢复；界面设置（主题、通透、手柄、排序）不受影响。",
              "不会影响任何原始游戏文件。",
            ]}
            confirmLabel="确认恢复"
            danger
            busy={restoringId !== null}
            onConfirm={() => void runRestore(confirmRestore)}
            onClose={() => setConfirmRestore(null)}
          />
        )}

        {confirmDelete !== null && (
          <BackupConfirmDialog
            title="删除备份"
            lines={[
              `将永久删除「${formatStamp(confirmDelete.createdAt)}」这份备份，此操作不可撤销。`,
              "如需保留，请先在备份目录中手动导出。",
            ]}
            confirmLabel="删除"
            danger
            busy={deletingId !== null}
            onConfirm={() => void runDelete(confirmDelete)}
            onClose={() => setConfirmDelete(null)}
          />
        )}

        {exportOpen && <ExportDialog onClose={() => setExportOpen(false)} />}
        {importOpen && <ImportDialog onClose={() => setImportOpen(false)} />}

        {changelogOpen && (
          <ChangelogDialog onClose={() => setChangelogOpen(false)} />
        )}
      </main>
    </div>
  );
}
