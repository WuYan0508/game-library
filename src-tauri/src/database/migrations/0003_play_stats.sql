-- 统计与回顾（设计文档 §4.1，ADR-25）：
-- 1) 会话来源标记：区分应用计时（app）与手动补记（manual）。存量行回填 app。
ALTER TABLE play_sessions
  ADD COLUMN origin TEXT NOT NULL DEFAULT 'app' CHECK (origin IN ('app', 'manual'));

-- 2) 统计页按时间区间取数（单游戏历史仍走已有索引）。
CREATE INDEX idx_sessions_started ON play_sessions (started_at);
