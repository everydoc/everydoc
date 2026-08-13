//! SQLite metadata store for incremental scan

use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;

/// Database manager
pub struct Database {
    conn: Connection,
}

// SAFETY: Database is protected by Mutex for concurrent access
unsafe impl Send for Database {}
unsafe impl Sync for Database {}

impl Database {
    /// Open or create database
    pub fn open(db_path: &Path) -> Result<Self, String> {
        // Ensure parent dir exists
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create database directory: {}", e))?;
        }

        let conn = Connection::open(db_path).map_err(|e| format!("Failed to open database: {}", e))?;

        let db = Database { conn };
        db.init_tables()?;
        Ok(db)
    }

    fn init_tables(&self) -> Result<(), String> {
        self.conn
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS file_meta (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    path TEXT UNIQUE NOT NULL,
                    modified INTEGER NOT NULL,
                    indexed INTEGER NOT NULL DEFAULT 0,
                    size INTEGER NOT NULL DEFAULT 0,
                    last_error TEXT NOT NULL DEFAULT ''
                );
                CREATE INDEX IF NOT EXISTS idx_modified ON file_meta(modified);
                ",
            )
            .map_err(|e| format!("Failed to initialize database tables: {}", e))?;

        let _ = self.conn.execute_batch(
            "ALTER TABLE file_meta ADD COLUMN id INTEGER PRIMARY KEY AUTOINCREMENT;",
        );
        let _ = self.conn.execute_batch(
            "ALTER TABLE file_meta ADD COLUMN size INTEGER NOT NULL DEFAULT 0;",
        );
        let _ = self.conn.execute_batch(
            "ALTER TABLE file_meta ADD COLUMN last_error TEXT NOT NULL DEFAULT '';",
        );
        let _ = self.conn.execute_batch(
            "ALTER TABLE file_meta ADD COLUMN retry_count INTEGER NOT NULL DEFAULT 0;",
        );
        let _ = self.conn.execute_batch(
            "ALTER TABLE file_meta ADD COLUMN index_text_size INTEGER NOT NULL DEFAULT 0;",
        );

        Ok(())
    }

    /// Upsert file metadata
    pub fn upsert_file(
        &self,
        path: &str,
        modified: u64,
        indexed: i32,
        size: u64,
        last_error: &str,
        index_text_size: u64,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO file_meta (path, modified, indexed, size, last_error, index_text_size) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![path, modified as i64, indexed, size as i64, last_error, index_text_size as i64],
            )
            .map_err(|e| format!("Failed to write metadata: {}", e))?;
        Ok(())
    }

    /// Mark file as indexed
    pub fn mark_indexed(&self, path: &str, modified: u64, size: u64, index_text_size: u64) -> Result<(), String> {
        self.upsert_file(path, modified, 1, size, "", index_text_size)
    }

    /// Mark file as failed, increment retry count.
    ///
    /// The count is bookkeeping only: with AUTO_RETRY_LIMIT = 0 nothing is
    /// auto-retried, but the counter stays accurate for the manual "retry
    /// failed files" action and in case auto-retry is re-enabled later.
    pub fn mark_failed(
        &self,
        path: &str,
        modified: u64,
        size: u64,
        reason: &str,
        index_text_size: u64,
    ) -> Result<(), String> {
        // Existing record: increment retry_count
        let updated = self
            .conn
            .execute(
                "UPDATE file_meta SET indexed = 2, last_error = ?1, size = ?2, modified = ?3, index_text_size = ?4, retry_count = retry_count + 1 WHERE path = ?5",
                params![reason, size as i64, modified as i64, index_text_size as i64, path],
            )
            .map_err(|e| format!("Failed to update failure status: {}", e))?;
        if updated == 0 {
            // New record: insert with retry_count = 1
            self.conn
                .execute(
                    "INSERT INTO file_meta (path, modified, indexed, size, last_error, retry_count, index_text_size) VALUES (?1, ?2, 2, ?3, ?4, 1, ?5)",
                    params![path, modified as i64, size as i64, reason, index_text_size as i64],
                )
                .map_err(|e| format!("Failed to write failure status: {}", e))?;
        }
        Ok(())
    }

    /// Reset all PDF files for re-index
    pub fn reset_pdf_for_reindex(&self) -> Result<usize, String> {
        let count = self
            .conn
            .execute(
                "UPDATE file_meta SET indexed = 0, last_error = '', retry_count = 0 WHERE path LIKE '%.pdf'",
                [],
            )
            .map_err(|e| format!("Failed to reset PDF index status: {}", e))?;
        Ok(count)
    }

    /// Reset ALL failed files (indexed = 2) back to "not indexed" (indexed = 0),
    /// clearing error info. The next sync treats them as new files and
    /// re-extracts / re-indexes them.
    ///
    /// retry_count is deliberately KEPT so failure counts accumulate across
    /// manual retries (used by the fail-log sort order and statistics).
    pub fn reset_all_failed_for_reindex(&self) -> Result<usize, String> {
        let count = self
            .conn
            .execute(
                "UPDATE file_meta SET indexed = 0, last_error = '' WHERE indexed = 2",
                [],
            )
            .map_err(|e| format!("Failed to reset failed-file index status: {}", e))?;
        Ok(count)
    }

    /// Count successfully indexed files
    pub fn count_indexed(&self) -> Result<usize, String> {
        let count: usize = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM file_meta WHERE indexed = 1",
                [],
                |row| row.get(0),
            )
            .map_err(|e| format!("Failed to query indexed file count: {}", e))?;
        Ok(count)
    }

    /// Remove file record
    pub fn remove_file(&self, path: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM file_meta WHERE path = ?1", params![path])
            .map_err(|e| format!("Failed to delete metadata: {}", e))?;
        Ok(())
    }

    // Load cache
    pub fn load_all_handled(&self) -> Result<HashMap<String, (u64, u64)>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT path, modified, size FROM file_meta WHERE indexed IN (1, 2)",
            )
            .map_err(|e| format!("Failed to query: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (row.get::<_, i64>(1)? as u64, row.get::<_, i64>(2)? as u64),
                ))
            })
            .map_err(|e| format!("Failed to query: {}", e))?;

        let mut map = HashMap::new();
        for r in rows {
            let (path, modified_size) = r.map_err(|e| format!("Failed to read: {}", e))?;
            map.insert(path, modified_size);
        }

        Ok(map)
    }

    /// Load failed files, sorted by retry_count desc
    pub fn load_failed_files(&self) -> Result<Vec<(String, String)>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT path, last_error FROM file_meta WHERE indexed = 2 ORDER BY retry_count DESC, path",
            )
            .map_err(|e| format!("Failed to query failed files: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("Failed to query failed files: {}", e))?;

        let mut result = Vec::new();
        for r in rows {
            let (path, error) = r.map_err(|e| format!("Failed to read: {}", e))?;
            result.push((path, error));
        }

        Ok(result)
    }

    /// Index statistics: (total, ok, failed, pending)
    pub fn stats_counts(&self) -> Result<(usize, usize, usize, usize), String> {
        let mut stmt = self
            .conn
            .prepare("SELECT indexed, COUNT(*) FROM file_meta GROUP BY indexed")
            .map_err(|e| format!("Failed to aggregate: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i32>(0)?, row.get::<_, i64>(1)? as usize))
            })
            .map_err(|e| format!("Failed to aggregate: {}", e))?;

        let (mut total, mut ok, mut failed, mut pending) = (0usize, 0usize, 0usize, 0usize);
        for r in rows {
            let (indexed, n) = r.map_err(|e| format!("Failed to read statistics: {}", e))?;
            total += n;
            match indexed {
                1 => ok += n,
                2 => failed += n,
                _ => pending += n,
            }
        }
        Ok((total, ok, failed, pending))
    }

    /// All (path, indexed) rows for per-extension aggregation.
    pub fn load_all_indexed_states(&self) -> Result<Vec<(String, i32)>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, indexed FROM file_meta")
            .map_err(|e| format!("Failed to aggregate: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i32>(1)?))
            })
            .map_err(|e| format!("Failed to aggregate: {}", e))?;

        let mut result = Vec::new();
        for r in rows {
            result.push(r.map_err(|e| format!("Failed to read statistics: {}", e))?);
        }
        Ok(result)
    }

    /// Maximum automatic retries per failed file. `0` disables auto-retry:
    /// failed files are only re-indexed when the user clicks "retry failed
    /// files" in the fail-log dialog, or after their content changes.
    ///
    /// The retry bookkeeping (retry_count) is still maintained, so raising
    /// this limit again requires no schema change. Restore the previous
    /// behavior with `3` (retries on 1st and 2nd failure, the last one
    /// processed with eng OCR).
    const AUTO_RETRY_LIMIT: i32 = 0;

    /// Load failed files eligible for automatic retry (retry_count < limit).
    /// With AUTO_RETRY_LIMIT = 0 this always returns an empty set.
    pub fn load_failed_for_retry(&self) -> Result<HashMap<String, (u64, u32)>, String> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT path, modified, retry_count FROM file_meta WHERE indexed = 2 AND retry_count < {}",
                Self::AUTO_RETRY_LIMIT
            ))
            .map_err(|e| format!("Failed to query: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (
                        row.get::<_, i64>(1)? as u64,
                        row.get::<_, i32>(2)? as u32,
                    ),
                ))
            })
            .map_err(|e| format!("Failed to query: {}", e))?;

        let mut map = HashMap::new();
        for r in rows {
            let (path, info) = r.map_err(|e| format!("Failed to read: {}", e))?;
            map.insert(path, info);
        }

        Ok(map)
    }

    /// Load the real failure counter for every file that failed at least once
    /// (retry_count > 0), regardless of its current indexed status. Used to
    /// decide the eng-OCR fallback for files with >= 2 historical failures
    /// when they are re-processed (manual retry or content change).
    /// Independent of AUTO_RETRY_LIMIT: a manual retry resets indexed to 0 but
    /// keeps retry_count, and this still reports it.
    pub fn load_retry_counts(&self) -> Result<HashMap<String, u32>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT path, retry_count FROM file_meta WHERE retry_count > 0")
            .map_err(|e| format!("Failed to query retry counts: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i32>(1)? as u32,
                ))
            })
            .map_err(|e| format!("Failed to query retry counts: {}", e))?;

        let mut map = HashMap::new();
        for r in rows {
            let (path, count) = r.map_err(|e| format!("Failed to read retry counts: {}", e))?;
            map.insert(path, count);
        }

        Ok(map)
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Create temp DB for testing
    fn temp_db(tag: &str) -> (Database, std::path::PathBuf) {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "everydoc_test_retry_{}_{}.db",
            tag, n
        ));
        let _ = std::fs::remove_file(&path);
        let db = Database::open(&path).expect("Failed to open temporary database");
        (db, path)
    }

    #[test]
    fn auto_retry_disabled_never_queues_failures() {
        let (db, path) = temp_db("disabled");
        let p = "Docs/report.docx";
        let m = 1000u64;

        // Auto-retry is disabled: a failed file never re-enters the retry set,
        // no matter how many times it fails.
        db.mark_failed(p, m, 10, "err1", 0).unwrap();
        let retry = db.load_failed_for_retry().unwrap();
        assert!(
            retry.is_empty(),
            "Auto-retry disabled: first failure must not be queued"
        );

        db.mark_failed(p, m, 10, "err2", 0).unwrap();
        let retry = db.load_failed_for_retry().unwrap();
        assert!(
            retry.is_empty(),
            "Auto-retry disabled: repeated failures must not be queued"
        );

        // The file still shows up in the manual fail log.
        let failed = db.load_failed_files().unwrap();
        assert!(
            failed.iter().any(|(f, _)| f == p),
            "Failed file must remain visible in the fail log for manual retry"
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn manual_retry_keeps_retry_count() {
        let (db, path) = temp_db("keep");
        let p = "Docs/x.docx";

        // Two failures accumulate the counter.
        db.mark_failed(p, 100, 5, "err1", 0).unwrap();
        db.mark_failed(p, 100, 5, "err2", 0).unwrap();

        // Manual retry resets status to pending but KEEPS the counter, so
        // failure counts accumulate across manual retries.
        let n = db.reset_all_failed_for_reindex().unwrap();
        assert_eq!(n, 1, "one record should be reset");

        let count: i32 = db
            .conn
            .query_row(
                "SELECT retry_count FROM file_meta WHERE path = ?1",
                params![p],
                |r| r.get(0),
            )
            .expect("record should still exist");
        assert_eq!(count, 2, "retry_count must survive manual reset");

        // load_retry_counts (source of the eng-OCR fallback decision) must
        // report the same counter even after the manual reset.
        let counts = db.load_retry_counts().unwrap();
        assert_eq!(counts.get(p), Some(&2), "retry counts must include the file");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn success_clears_failure_state() {
        let (db, path) = temp_db("reset");
        let p = "Docs/ok.docx";
        db.mark_failed(p, 100, 5, "boom", 0).unwrap();
        db.mark_failed(p, 100, 5, "boom", 0).unwrap();
        assert!(
            db.load_failed_files()
                .unwrap()
                .iter()
                .any(|(f, _)| f == p),
            "Failed file should be listed in the fail log"
        );
        assert!(
            db.load_failed_for_retry().unwrap().is_empty(),
            "Auto-retry disabled: never queued for retry"
        );

        // Success clears the failure state entirely.
        db.mark_indexed(p, 100, 5, 0).unwrap();
        assert!(
            !db.load_failed_files()
                .unwrap()
                .iter()
                .any(|(f, _)| f == p),
            "Success should remove the file from the fail log"
        );

        let _ = std::fs::remove_file(&path);
    }
}