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
