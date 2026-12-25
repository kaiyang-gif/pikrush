use crate::model::{DownloadTask, EngineSettings, SegmentState, TaskKind, TaskStatus, TorrentFileInfo};
use anyhow::{Context, Result};
use rusqlite::{params, Connection};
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

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                name TEXT NOT NULL,
                source TEXT NOT NULL,
                save_dir TEXT NOT NULL,
                file_path TEXT,
                status TEXT NOT NULL,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                uploaded_bytes INTEGER NOT NULL DEFAULT 0,
                threads INTEGER NOT NULL DEFAULT 16,
                supports_range INTEGER NOT NULL DEFAULT 0,
                segments_json TEXT NOT NULL DEFAULT '[]',
                files_json TEXT NOT NULL DEFAULT '[]',
                info_hash TEXT,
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
            if let Ok(settings) = serde_json::from_str::<EngineSettings>(&json_str) {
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

        let conn = self.conn.lock().unwrap();
        conn.execute(
            r#"
            INSERT INTO tasks (
                id, kind, name, source, save_dir, file_path, status,
                total_bytes, downloaded_bytes, uploaded_bytes, threads,
                supports_range, segments_json, files_json, info_hash,
                retry_count, max_retries, error_message,
                created_at, updated_at, completed_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11,
                ?12, ?13, ?14, ?15,
                ?16, ?17, ?18,
                ?19, ?20, ?21
            )
            ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                name = excluded.name,
                source = excluded.source,
                save_dir = excluded.save_dir,
                file_path = excluded.file_path,
                status = excluded.status,
                total_bytes = excluded.total_bytes,
                downloaded_bytes = excluded.downloaded_bytes,
                uploaded_bytes = excluded.uploaded_bytes,
                threads = excluded.threads,
                supports_range = excluded.supports_range,
                segments_json = excluded.segments_json,
                files_json = excluded.files_json,
                info_hash = excluded.info_hash,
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
                status_str,
                task.total_bytes as i64,
                task.downloaded_bytes as i64,
                task.uploaded_bytes as i64,
                task.threads,
                if task.supports_range { 1 } else { 0 },
                segments_json,
                files_json,
                task.info_hash,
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
                id, kind, name, source, save_dir, file_path, status,
                total_bytes, downloaded_bytes, uploaded_bytes, threads,
                supports_range, segments_json, files_json, info_hash,
                retry_count, max_retries, error_message,
                created_at, updated_at, completed_at
            FROM tasks
            ORDER BY created_at DESC
            "#,
        )?;

        let rows = stmt.query_map([], |row| {
            let kind_str: String = row.get(1)?;
            let status_str: String = row.get(6)?;
            let segments_json: String = row.get(12)?;
            let files_json: String = row.get(13)?;

            let kind: TaskKind = serde_json::from_str(&kind_str).unwrap_or(TaskKind::Http);
            let mut status: TaskStatus =
                serde_json::from_str(&status_str).unwrap_or(TaskStatus::Paused);
            // Tasks that were actively downloading when the app exited become Paused on cold start
            // (or can be cleanly resumed from their saved byte segments).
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

            let mut task = DownloadTask {
                id: row.get(0)?,
                kind,
                name: row.get(2)?,
                source: row.get(3)?,
                save_dir: row.get(4)?,
                file_path: row.get(5)?,
                status,
                total_bytes: row.get::<_, i64>(7)?.max(0) as u64,
                downloaded_bytes: row.get::<_, i64>(8)?.max(0) as u64,
                uploaded_bytes: row.get::<_, i64>(9)?.max(0) as u64,
                download_speed: 0,
                upload_speed: 0,
                eta_seconds: None,
                progress: 0.0,
                threads: row.get(10)?,
                peers_live: 0,
                peers_seen: 0,
                supports_range: row.get::<_, i64>(11)? != 0,
                segments,
                files,
                info_hash: row.get(14)?,
                retry_count: row.get(15)?,
                max_retries: row.get(16)?,
                error_message: row.get(17)?,
                created_at: row.get(18)?,
                updated_at: row.get(19)?,
                completed_at: row.get(20)?,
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
