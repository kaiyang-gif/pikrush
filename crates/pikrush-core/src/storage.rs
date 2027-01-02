use crate::model::{
    DownloadTask, EngineSettings, SegmentState, TaskKind, TaskStatus, TorrentFileInfo,
    DEFAULT_BROWSER_USER_AGENT,
};
use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

pub struct TaskStore {
    conn: Mutex<Connection>,
}

impl TaskStore {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create db directory {}", parent.display()))?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("failed to open sqlite db {}", db_path.display()))?;

        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA cache_size = -2000;
            PRAGMA temp_store = MEMORY;
            PRAGMA mmap_size = 0;

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                name TEXT NOT NULL,
                source TEXT NOT NULL,
                save_dir TEXT NOT NULL,
                file_path TEXT,
                temp_path TEXT,
                status TEXT NOT NULL,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                uploaded_bytes INTEGER NOT NULL DEFAULT 0,
                threads INTEGER NOT NULL DEFAULT 16,
                supports_range INTEGER NOT NULL DEFAULT 0,
                segments_json TEXT NOT NULL DEFAULT '[]',
                files_json TEXT NOT NULL DEFAULT '[]',
                info_hash TEXT,
                headers_json TEXT NOT NULL DEFAULT '{}',
                audio_url TEXT,
                quality TEXT,
                priority INTEGER NOT NULL DEFAULT 0,
                download_subtitles INTEGER NOT NULL DEFAULT 0,
                embed_thumbnail INTEGER NOT NULL DEFAULT 0,
                retry_count INTEGER NOT NULL DEFAULT 0,
                max_retries INTEGER NOT NULL DEFAULT 5,
                error_message TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                completed_at INTEGER
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            "#,
        )?;

        // Safe schema migrations for existing v0.1-v0.6 databases (only run missing columns)
        let mut existing_cols = std::collections::HashSet::new();
        if let Ok(mut stmt) = conn.prepare("PRAGMA table_info(tasks)") {
            if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
                for col in rows.flatten() {
                    existing_cols.insert(col);
                }
            }
        }
        for (col, ddl) in [
            ("headers_json", "ALTER TABLE tasks ADD COLUMN headers_json TEXT NOT NULL DEFAULT '{}'"),
            ("audio_url", "ALTER TABLE tasks ADD COLUMN audio_url TEXT"),
            ("temp_path", "ALTER TABLE tasks ADD COLUMN temp_path TEXT"),
            ("quality", "ALTER TABLE tasks ADD COLUMN quality TEXT"),
            ("priority", "ALTER TABLE tasks ADD COLUMN priority INTEGER NOT NULL DEFAULT 0"),
            ("download_subtitles", "ALTER TABLE tasks ADD COLUMN download_subtitles INTEGER NOT NULL DEFAULT 0"),
            ("embed_thumbnail", "ALTER TABLE tasks ADD COLUMN embed_thumbnail INTEGER NOT NULL DEFAULT 0"),
        ] {
            if !existing_cols.contains(col) {
                let _ = conn.execute(ddl, []);
            }
        }

        // Purge any legacy JWT cache rows left from earlier dev builds (passwordless gateway needs none)
        let _ = conn.execute("DELETE FROM settings WHERE key = 'pansou_token_cache'", []);

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn load_settings(&self) -> Result<EngineSettings> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT value FROM settings WHERE key = 'engine_settings'")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            let json_str: String = row.get(0)?;
            if let Ok(mut settings) = serde_json::from_str::<EngineSettings>(&json_str) {
                // Auto-migrate legacy custom PikRush UA that caused 403 on NVIDIA / Cloudflare CDNs
                if settings.user_agent.starts_with("PikRush/") || settings.user_agent.trim().is_empty() {
                    settings.user_agent = DEFAULT_BROWSER_USER_AGENT.to_string();
                }
                settings.search_timeout_secs = settings.search_timeout_secs.clamp(5, 120);
                return Ok(settings);
            }
        }
        Ok(EngineSettings::default())
    }

    pub fn save_settings(&self, settings: &EngineSettings) -> Result<()> {
        let json = serde_json::to_string(settings)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('engine_settings', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    pub fn upsert_task(&self, task: &DownloadTask) -> Result<()> {
        let kind_str = serde_json::to_string(&task.kind)?;
        let status_str = serde_json::to_string(&task.status)?;
        let segments_json = serde_json::to_string(&task.segments)?;
        let files_json = serde_json::to_string(&task.files)?;
        let headers_json = serde_json::to_string(&task.headers)?;

        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            INSERT INTO tasks (
                id, kind, name, source, save_dir, file_path, temp_path, status,
                total_bytes, downloaded_bytes, uploaded_bytes, threads,
                supports_range, segments_json, files_json, info_hash,
                headers_json, audio_url, quality,
                priority, download_subtitles, embed_thumbnail,
                retry_count, max_retries, error_message,
                created_at, updated_at, completed_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16,
                ?17, ?18, ?19,
                ?20, ?21, ?22,
                ?23, ?24, ?25,
                ?26, ?27, ?28
            )
            ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                name = excluded.name,
                source = excluded.source,
                save_dir = excluded.save_dir,
                file_path = excluded.file_path,
                temp_path = excluded.temp_path,
                status = excluded.status,
                total_bytes = excluded.total_bytes,
                downloaded_bytes = excluded.downloaded_bytes,
                uploaded_bytes = excluded.uploaded_bytes,
                threads = excluded.threads,
                supports_range = excluded.supports_range,
                segments_json = excluded.segments_json,
                files_json = excluded.files_json,
                info_hash = excluded.info_hash,
                headers_json = excluded.headers_json,
                audio_url = excluded.audio_url,
                quality = excluded.quality,
                priority = excluded.priority,
                download_subtitles = excluded.download_subtitles,
                embed_thumbnail = excluded.embed_thumbnail,
                retry_count = excluded.retry_count,
                max_retries = excluded.max_retries,
                error_message = excluded.error_message,
                updated_at = excluded.updated_at,
                completed_at = excluded.completed_at
            "#,
            params![
                task.id,
                kind_str,
                task.name,
                task.source,
                task.save_dir,
                task.file_path,
                task.temp_path,
                status_str,
                task.total_bytes as i64,
                task.downloaded_bytes as i64,
                task.uploaded_bytes as i64,
                task.threads,
                if task.supports_range { 1 } else { 0 },
                segments_json,
                files_json,
                task.info_hash,
                headers_json,
                task.audio_url,
                task.quality,
                task.priority,
                if task.download_subtitles { 1 } else { 0 },
                if task.embed_thumbnail { 1 } else { 0 },
                task.retry_count,
                task.max_retries,
                task.error_message,
                task.created_at,
                task.updated_at,
                task.completed_at,
            ],
        )?;
        Ok(())
    }

    /// Persists multiple periodic progress checkpoints in a single SQLite transaction.
    /// Guards against stale background writes overwriting newer terminal/paused states.
    pub fn upsert_tasks_batch(&self, tasks: &[DownloadTask]) -> Result<()> {
        if tasks.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                r#"
                INSERT INTO tasks (
                    id, kind, name, source, save_dir, file_path, temp_path, status,
                    total_bytes, downloaded_bytes, uploaded_bytes, threads,
                    supports_range, segments_json, files_json, info_hash,
                    headers_json, audio_url, quality,
                    priority, download_subtitles, embed_thumbnail,
                    retry_count, max_retries, error_message,
                    created_at, updated_at, completed_at
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12,
                    ?13, ?14, ?15, ?16,
                    ?17, ?18, ?19,
                    ?20, ?21, ?22,
                    ?23, ?24, ?25,
                    ?26, ?27, ?28
                )
                ON CONFLICT(id) DO UPDATE SET
                    kind = excluded.kind,
                    name = excluded.name,
                    source = excluded.source,
                    save_dir = excluded.save_dir,
                    file_path = excluded.file_path,
                    temp_path = excluded.temp_path,
                    status = excluded.status,
                    total_bytes = excluded.total_bytes,
                    downloaded_bytes = excluded.downloaded_bytes,
                    uploaded_bytes = excluded.uploaded_bytes,
                    threads = excluded.threads,
                    supports_range = excluded.supports_range,
                    segments_json = excluded.segments_json,
                    files_json = excluded.files_json,
                    info_hash = excluded.info_hash,
                    headers_json = excluded.headers_json,
                    audio_url = excluded.audio_url,
                    quality = excluded.quality,
                    priority = excluded.priority,
                    download_subtitles = excluded.download_subtitles,
                    embed_thumbnail = excluded.embed_thumbnail,
                    retry_count = excluded.retry_count,
                    max_retries = excluded.max_retries,
                    error_message = excluded.error_message,
                    updated_at = excluded.updated_at,
                    completed_at = excluded.completed_at
                WHERE excluded.updated_at >= tasks.updated_at
                  AND (tasks.status != '"completed"' OR excluded.status = '"completed"')
                "#,
            )?;
            for task in tasks {
                let kind_str = serde_json::to_string(&task.kind)?;
                let status_str = serde_json::to_string(&task.status)?;
                let segments_json = serde_json::to_string(&task.segments)?;
                let files_json = serde_json::to_string(&task.files)?;
                let headers_json = serde_json::to_string(&task.headers)?;
                stmt.execute(params![
                    task.id,
                    kind_str,
                    task.name,
                    task.source,
                    task.save_dir,
                    task.file_path,
                    task.temp_path,
                    status_str,
                    task.total_bytes as i64,
                    task.downloaded_bytes as i64,
                    task.uploaded_bytes as i64,
                    task.threads,
                    if task.supports_range { 1 } else { 0 },
                    segments_json,
                    files_json,
                    task.info_hash,
                    headers_json,
                    task.audio_url,
                    task.quality,
                    task.priority,
                    if task.download_subtitles { 1 } else { 0 },
                    if task.embed_thumbnail { 1 } else { 0 },
                    task.retry_count,
                    task.max_retries,
                    task.error_message,
                    task.created_at,
                    task.updated_at,
                    task.completed_at,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_task(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM tasks WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn load_all_tasks(&self) -> Result<Vec<DownloadTask>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            r#"
            SELECT
                id, kind, name, source, save_dir, file_path, temp_path, status,
                total_bytes, downloaded_bytes, uploaded_bytes, threads,
                supports_range, segments_json, files_json, info_hash,
                headers_json, audio_url, quality,
                priority, download_subtitles, embed_thumbnail,
                retry_count, max_retries, error_message,
                created_at, updated_at, completed_at
            FROM tasks
            ORDER BY priority DESC, created_at DESC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let kind_str: String = row.get(1)?;
            let status_str: String = row.get(7)?;
            let segments_json: String = row.get(13)?;
            let files_json: String = row.get(14)?;
            let headers_json: String = row.get(16)?;

            let kind: TaskKind = serde_json::from_str(&kind_str).unwrap_or(TaskKind::Http);
            let mut status: TaskStatus =
                serde_json::from_str(&status_str).unwrap_or(TaskStatus::Paused);
            if matches!(
                status,
                TaskStatus::Downloading | TaskStatus::FetchingMeta | TaskStatus::Seeding
            ) {
                status = TaskStatus::Paused;
            }

            let segments: Vec<SegmentState> =
                serde_json::from_str(&segments_json).unwrap_or_default();
            let files: Vec<TorrentFileInfo> =
                serde_json::from_str(&files_json).unwrap_or_default();
            let headers: HashMap<String, String> =
                serde_json::from_str(&headers_json).unwrap_or_default();

            let mut task = DownloadTask {
                id: row.get(0)?,
                kind,
                name: row.get(2)?,
                source: row.get(3)?,
                save_dir: row.get(4)?,
                file_path: row.get(5)?,
                temp_path: row.get(6)?,
                status,
                total_bytes: row.get::<_, i64>(8)?.max(0) as u64,
                downloaded_bytes: row.get::<_, i64>(9)?.max(0) as u64,
                uploaded_bytes: row.get::<_, i64>(10)?.max(0) as u64,
                download_speed: 0,
                upload_speed: 0,
                eta_seconds: None,
                progress: 0.0,
                threads: row.get(11)?,
                peers_live: 0,
                peers_seen: 0,
                supports_range: row.get::<_, i64>(12)? != 0,
                segments,
                files,
                info_hash: row.get(15)?,
                headers,
                audio_url: row.get(17)?,
                quality: row.get(18)?,
                status_note: None,
                priority: row.get(19)?,
                download_subtitles: row.get::<_, i64>(20)? != 0,
                embed_thumbnail: row.get::<_, i64>(21)? != 0,
                retry_count: row.get(22)?,
                max_retries: row.get(23)?,
                error_message: row.get(24)?,
                created_at: row.get(25)?,
                updated_at: row.get(26)?,
                completed_at: row.get(27)?,
            };
            task.recompute_progress();
            Ok(task)
        })?;

        let mut tasks = Vec::new();
        for r in rows {
            tasks.push(r?);
        }
        Ok(tasks)
    }
}
