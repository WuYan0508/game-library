/** 备份与恢复（阶段 E）的前端类型契约。 */

/** 备份条目（列表用）。 */
export interface BackupInfo {
  /** 相对 backups/ 的目录 id（如 `2026-12-15T033000Z` 或 `pre-restore/2026-…Z`）。 */
  id: string;
  kind: "auto" | "manual" | "pre_restore";
  createdAt: string;
  appVersion: string;
  schemaVersion: number;
  /** verified / warning / failed。 */
  status: string;
  databaseSizeBytes: number;
  resourcesSizeBytes: number;
  integrity: string;
}

/** manifest 资源条目。 */
export interface BackupAssetEntry {
  relativePath: string;
  size: number;
  sha256: string;
}

/** manifest.json。 */
export interface BackupManifest {
  formatVersion: number;
  appVersion: string;
  kind: string;
  createdAt: string;
  databaseSchemaVersion: number;
  databaseIntegrity: string;
  foreignKeyCheck: string;
  assets: BackupAssetEntry[];
  verified: boolean;
}

/** 备份详情。 */
export interface BackupDetails {
  info: BackupInfo;
  manifest: BackupManifest;
}

/** 备份设置。 */
export interface BackupSettings {
  autoEnabled: boolean;
  keepCount: number;
}

/** 恢复结果摘要。 */
export interface RestoreResult {
  backupId: string;
  createdAt: string;
  gamesCount: number;
}

/** 导出结果摘要。 */
export interface ExportResult {
  games: number;
  sessions: number;
  assets: number;
  warnings: string[];
  sizeBytes: number;
}

/** 导出的游戏条目（包内 games.json）。 */
export interface ExportedGame {
  id: string;
  name: string;
  originalName: string;
  sourceType: string;
  sourcePath: string;
  launchPath: string;
  launchArgs: string;
  workingDirectory: string | null;
  coverFile: string | null;
  iconFile: string | null;
  coverSize: number | null;
  coverSha256: string | null;
  iconSize: number | null;
  iconSha256: string | null;
  isLauncher: boolean;
  totalPlaySeconds: number;
  lastPlayedAt: string | null;
  createdAt: string;
  updatedAt: string;
  sortOrder: number;
  sessionsCount: number;
}

/** 包摘要。 */
export interface PackageSummary {
  formatVersion: number;
  appVersion: string;
  exportedAt: string;
  games: number;
  sessions: number;
  assets: number;
}

/** 预览行。 */
export interface PreviewGame {
  entry: ExportedGame;
  pathStatus: "matched" | "needs_relocation" | "unverified";
  resolvedLaunchPath: string | null;
  matchedLocalGameId: string | null;
  sessionsCount: number;
  totalPlaySeconds: number;
  action: "new" | "merge" | "skip";
}

/** inspect 返回的任务句柄。 */
export interface ImportTaskHandle {
  taskId: string;
  summary: PackageSummary;
  games: PreviewGame[];
}

/** 导入结果摘要。 */
export interface ImportResultSummary {
  added: number;
  merged: number;
  skipped: number;
  relocatedPending: number;
  warnings: string[];
}
