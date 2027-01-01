-- apptime schema v1（对应方案 4.2）
-- 时间戳：Unix 秒（UTC）；day：本地日历日 'YYYY-MM-DD'（跨日已切分）。
-- 隐私：image_path 默认 NULL（仅 privacy.store_process_path=true 时写入）；无窗口标题/URL 字段。

-- 进程维度（统计键 = 进程映像名，不区分大小写；同名进程归并）
CREATE TABLE process (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL COLLATE NOCASE UNIQUE, -- 进程映像名，如 'chrome.exe'、'System'
    group_kind    TEXT NOT NULL,                        -- 'app' | 'background' | 'windows'
    group_label   TEXT,                                 -- 任务管理器应用分组显示名
    display_name  TEXT,                                 -- 显示名；缺省回退 name
    image_path    TEXT DEFAULT NULL,                    -- 完整可执行路径：默认 NULL
    icon_path     TEXT,                                 -- 缓存图标相对路径
    first_seen_at INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    hidden        INTEGER NOT NULL DEFAULT 0            -- 用户排除（不计时、不显示）
);

-- 原始使用片段（核心事实表）
CREATE TABLE usage_session (
    id            INTEGER PRIMARY KEY,
    process_id    INTEGER NOT NULL REFERENCES process(id),
    started_at    INTEGER NOT NULL,                     -- Unix 秒（UTC）
    ended_at      INTEGER NOT NULL,                     -- Unix 秒（UTC），半开区间
    duration_s    INTEGER NOT NULL,                     -- = ended_at - started_at
    day           TEXT NOT NULL,                        -- 本地日历日 'YYYY-MM-DD'
    end_reason    TEXT NOT NULL,                        -- switch/idle/lock/suspend/pause/exit/day_boundary/unknown_gap
    created_at    INTEGER NOT NULL
);
CREATE INDEX idx_session_day_process ON usage_session(day, process_id);
CREATE INDEX idx_session_started ON usage_session(started_at);

-- 日汇总（可由 usage_session 重算；明细被月度清理后仍长期保留）
CREATE TABLE daily_process_stat (
    day         TEXT NOT NULL,
    process_id  INTEGER NOT NULL,
    duration_s  INTEGER NOT NULL,
    session_cnt INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (day, process_id)
);

-- 元数据/迁移版本
CREATE TABLE meta (
    k TEXT PRIMARY KEY,
    v TEXT NOT NULL
);
