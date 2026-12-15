use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use tinycut_core_domain::{
    DomainError, DomainResult, EditDiff, GlossaryEntry, InferenceMode, LabelCorrectionFeedback,
    MediaRef, Project, ProjectWorkspaceState, WhitelistedFaceInfo,
};
use uuid::Uuid;

/// Local persistence contract for the creator's Personal Glossary.
pub trait GlossaryStore: Send + Sync {
    fn upsert_term(&mut self, spoken_variant: &str, preferred_term: &str) -> DomainResult<()>;
    fn list_preferred_terms(&self) -> DomainResult<Vec<String>>;
    fn all_entries(&self) -> DomainResult<Vec<GlossaryEntry>>;
}

/// A queued opt-in text diff plus the minimal project context captured at enqueue time
/// (locale + content domain), so an offline flush can build a spec-compliant wire batch
/// without re-reading (or re-trusting) the project's current NDA state.
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedTelemetry {
    pub id: i64,
    pub diff: EditDiff,
    pub locale: String,
    pub content_domain: Option<String>,
}

/// Creator face embedding stored locally for the Visual Privacy Shield whitelist.
#[derive(Debug, Clone, PartialEq)]
pub struct WhitelistedFace {
    pub id: String,
    pub label: String,
    pub embedding: Vec<f32>,
}

/// Thread-safe SQLite-backed local store for Projects, Personal Glossary, Face Whitelist,
/// and the offline opt-in telemetry queue.
pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    /// Maximum rows kept in each offline opt-in queue. Past the cap the oldest
    /// rows are evicted FIFO, so a user who opted in but never configures an
    /// endpoint or presses "Sync now" cannot grow the local SQLite database
    /// without bound. Comfortably above the /v1 flush batch limit, so a regular
    /// sync cycle never evicts anything.
    pub const TEXT_DIFF_QUEUE_CAP: usize = 1_000;
    pub const LABEL_CORRECTION_QUEUE_CAP: usize = 1_000;

    pub fn open(path: impl AsRef<Path>) -> DomainResult<Self> {
        let conn = Connection::open(path)
            .map_err(|e| DomainError::Storage(format!("failed to open sqlite db: {e}")))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|e| DomainError::Storage(format!("failed configuring sqlite pragmas: {e}")))?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn open_in_memory() -> DomainResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| DomainError::Storage(format!("failed to open in-memory sqlite: {e}")))?;
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|e| DomainError::Storage(format!("failed configuring sqlite pragmas: {e}")))?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.migrate()?;
        Ok(store)
    }

    fn lock_conn(&self) -> DomainResult<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|e| DomainError::Storage(format!("sqlite mutex poisoned: {e}")))
    }

    fn migrate(&self) -> DomainResult<()> {
        self.lock_conn()?
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS glossary_entries (
                    spoken_key TEXT PRIMARY KEY,
                    spoken_variant TEXT NOT NULL,
                    preferred_term TEXT NOT NULL,
                    hit_count INTEGER NOT NULL DEFAULT 1,
                    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
                );

                CREATE TABLE IF NOT EXISTS projects (
                    id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    media_id TEXT NOT NULL,
                    media_path TEXT NOT NULL,
                    duration_ms INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    fps REAL NOT NULL,
                    is_nda_private INTEGER NOT NULL,
                    inference_mode TEXT NOT NULL,
                    locale TEXT NOT NULL,
                    content_domain TEXT,
                    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
                );

                CREATE TABLE IF NOT EXISTS project_workspaces (
                    project_id TEXT PRIMARY KEY,
                    state_json TEXT NOT NULL,
                    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
                );

                CREATE TABLE IF NOT EXISTS face_whitelist (
                    id TEXT PRIMARY KEY,
                    label TEXT NOT NULL,
                    embedding_json TEXT NOT NULL,
                    created_at INTEGER NOT NULL DEFAULT (unixepoch())
                );

                CREATE TABLE IF NOT EXISTS telemetry_queue (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    payload_json TEXT NOT NULL,
                    created_at INTEGER NOT NULL DEFAULT (unixepoch())
                );

                CREATE TABLE IF NOT EXISTS app_preferences (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL,
                    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
                );

                CREATE TABLE IF NOT EXISTS label_correction_queue (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    feature TEXT NOT NULL,
                    correction TEXT NOT NULL,
                    payload_json TEXT NOT NULL,
                    created_at INTEGER NOT NULL DEFAULT (unixepoch())
                );
                ",
            )
            .map_err(|e| DomainError::Storage(format!("sqlite migration failed: {e}")))?;
        // Additive migration: older builds queued telemetry without project context.
        // Must stay idempotent for databases already created by newer builds.
        self.ensure_queue_context_columns()?;
        Ok(())
    }

    fn table_has_column(conn: &Connection, table: &str, column: &str) -> DomainResult<bool> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .map_err(|e| DomainError::Storage(format!("failed reading {table} schema: {e}")))?;
        let names: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(|e| DomainError::Storage(format!("failed mapping {table} columns: {e}")))?
            .collect::<Result<_, _>>()
            .map_err(|e| DomainError::Storage(format!("failed reading {table} columns: {e}")))?;
        Ok(names.iter().any(|n| n == column))
    }

    /// Idempotently adds `locale` / `content_domain` context columns to the text-diff
    /// telemetry queue so queued rows can later be flushed into `/v1` telemetry batches.
    fn ensure_queue_context_columns(&self) -> DomainResult<()> {
        let conn = self.lock_conn()?;
        let table = "telemetry_queue";
        if !Self::table_has_column(&conn, table, "locale")? {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN locale TEXT NOT NULL DEFAULT '';"
            ))
            .map_err(|e| {
                DomainError::Storage(format!("failed adding {table}.locale column: {e}"))
            })?;
        }
        if !Self::table_has_column(&conn, table, "content_domain")? {
            conn.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN content_domain TEXT;"
            ))
            .map_err(|e| {
                DomainError::Storage(format!("failed adding {table}.content_domain column: {e}"))
            })?;
        }
        Ok(())
    }

    /// Thread-safe upsert usable through shared `&self` (e.g., Tauri managed state).
    pub fn upsert_glossary_term(
        &self,
        spoken_variant: &str,
        preferred_term: &str,
    ) -> DomainResult<()> {
        let spoken = spoken_variant.trim();
        let preferred = preferred_term.trim();
        if spoken.is_empty() || preferred.is_empty() {
            return Err(DomainError::Storage(
                "glossary spoken_variant and preferred_term must be non-empty".into(),
            ));
        }
        let key = spoken.to_lowercase();
        self.lock_conn()?
            .execute(
                "INSERT INTO glossary_entries (spoken_key, spoken_variant, preferred_term, hit_count, updated_at)
                 VALUES (?1, ?2, ?3, 1, unixepoch())
                 ON CONFLICT(spoken_key) DO UPDATE SET
                     spoken_variant = excluded.spoken_variant,
                     preferred_term = excluded.preferred_term,
                     hit_count = glossary_entries.hit_count + 1,
                     updated_at = unixepoch()",
                params![key, spoken, preferred],
            )
            .map_err(|e| DomainError::Storage(format!("failed to upsert glossary term: {e}")))?;
        Ok(())
    }

    /// Deletes a glossary entry by its spoken variant (case-insensitive).
    pub fn delete_glossary_term(&self, spoken_variant: &str) -> DomainResult<()> {
        let key = spoken_variant.trim().to_lowercase();
        if key.is_empty() {
            return Ok(());
        }
        self.lock_conn()?
            .execute(
                "DELETE FROM glossary_entries WHERE spoken_key = ?1",
                params![key],
            )
            .map_err(|e| DomainError::Storage(format!("failed to delete glossary term: {e}")))?;
        Ok(())
    }

    /// Counts glossary rows that [`GlossaryStore::all_entries`] had to skip
    /// because they cannot be decoded (a wrong-typed column left by a
    /// hand-edited or bit-rotted store file). Non-zero means the glossary
    /// holds rows the Studio can neither show nor apply; the rows remain in
    /// the database untouched until repaired or deleted.
    pub fn count_unreadable_glossary_rows(&self) -> DomainResult<usize> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT spoken_variant, preferred_term, hit_count FROM glossary_entries")
            .map_err(|e| DomainError::Storage(format!("failed to query glossary entries: {e}")))?;
        let rows = stmt
            .query_map([], Self::glossary_entry_from_row)
            .map_err(|e| DomainError::Storage(format!("failed to map glossary entries: {e}")))?;

        let mut unreadable = 0usize;
        for row in rows {
            if row.is_err() {
                unreadable += 1;
            }
        }
        Ok(unreadable)
    }

    /// Decodes one `glossary_entries` row into a [`GlossaryEntry`], failing if
    /// any column holds the wrong SQL type (a hand-edited or bit-rotted store
    /// file) — the same stance [`Self::face_from_row`] takes for a corrupt
    /// whitelist row, so one bad row is skippable instead of fatal.
    fn glossary_entry_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<GlossaryEntry> {
        Ok(GlossaryEntry {
            spoken_variant: row.get(0)?,
            preferred_term: row.get(1)?,
            hit_count: row.get::<_, i64>(2)?.max(0) as u32,
        })
    }

    pub fn save_project(&self, project: &Project) -> DomainResult<()> {
        let mode = match project.inference_mode {
            InferenceMode::Local => "local",
            InferenceMode::CloudBoost => "cloud_boost",
        };
        self.lock_conn()?
            .execute(
                "INSERT INTO projects (
                    id, title, media_id, media_path, duration_ms, width, height, fps,
                    is_nda_private, inference_mode, locale, content_domain, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, unixepoch())
                ON CONFLICT(id) DO UPDATE SET
                    title = excluded.title,
                    media_id = excluded.media_id,
                    media_path = excluded.media_path,
                    duration_ms = excluded.duration_ms,
                    width = excluded.width,
                    height = excluded.height,
                    fps = excluded.fps,
                    is_nda_private = excluded.is_nda_private,
                    inference_mode = excluded.inference_mode,
                    locale = excluded.locale,
                    content_domain = excluded.content_domain,
                    updated_at = unixepoch()",
                params![
                    project.id.to_string(),
                    project.title,
                    project.media.id.to_string(),
                    project.media.path,
                    project.media.duration_ms as i64,
                    project.media.width as i64,
                    project.media.height as i64,
                    project.media.fps as f64,
                    if project.is_nda_private { 1 } else { 0 },
                    mode,
                    project.locale,
                    project.content_domain,
                ],
            )
            .map_err(|e| DomainError::Storage(format!("failed to save project: {e}")))?;
        Ok(())
    }

    /// Lists every readable project, newest first.
    ///
    /// A single bit-rotted or hand-corrupted row (an unparsable UUID, a column of the
    /// wrong SQL type, …) is **skipped, not fatal**: the rest of the library still
    /// loads so one bad row can never lock the user out of every other project.
    /// Use [`Self::count_unreadable_project_rows`] to detect that such rows exist.
    pub fn list_projects(&self) -> DomainResult<Vec<Project>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, title, media_id, media_path, duration_ms, width, height, fps,
                        is_nda_private, inference_mode, locale, content_domain
                 FROM projects ORDER BY updated_at DESC",
            )
            .map_err(|e| DomainError::Storage(format!("failed to query projects: {e}")))?;

        let rows = stmt
            .query_map([], Self::project_from_row)
            .map_err(|e| DomainError::Storage(format!("failed to map projects: {e}")))?;

        let mut projects = Vec::new();
        for row in rows {
            match row {
                Ok(project) => projects.push(project),
                // Unreadable rows are skipped so the healthy library stays usable.
                Err(_unreadable) => continue,
            }
        }
        Ok(projects)
    }

    /// Counts project rows that [`Self::list_projects`] had to skip because they
    /// cannot be decoded (corrupt UUIDs, wrong-typed columns). Non-zero means the
    /// library holds rows the Studio can neither show nor reopen; the rows remain
    /// in the database untouched until the store file is repaired or removed.
    pub fn count_unreadable_project_rows(&self) -> DomainResult<usize> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, title, media_id, media_path, duration_ms, width, height, fps,
                        is_nda_private, inference_mode, locale, content_domain
                 FROM projects",
            )
            .map_err(|e| DomainError::Storage(format!("failed to query projects: {e}")))?;
        let rows = stmt
            .query_map([], Self::project_from_row)
            .map_err(|e| DomainError::Storage(format!("failed to map projects: {e}")))?;

        let mut unreadable = 0usize;
        for row in rows {
            if row.is_err() {
                unreadable += 1;
            }
        }
        Ok(unreadable)
    }

    /// Decodes one `projects` row into a [`Project`], failing if any field is
    /// bit-rotted or of the wrong SQL type. Shared by [`Self::list_projects`]
    /// (which skips failures) and [`Self::count_unreadable_project_rows`].
    fn project_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
        let id_str: String = row.get(0)?;
        let media_id_str: String = row.get(2)?;
        let mode_str: String = row.get(9)?;
        let id = Uuid::parse_str(&id_str).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let media_id = Uuid::parse_str(&media_id_str).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
        })?;
        Ok(Project {
            id,
            title: row.get(1)?,
            media: MediaRef {
                id: media_id,
                path: row.get(3)?,
                duration_ms: row.get::<_, i64>(4)?.max(0) as u64,
                width: row.get::<_, i64>(5)?.max(0) as u32,
                height: row.get::<_, i64>(6)?.max(0) as u32,
                fps: row.get::<_, f64>(7)? as f32,
            },
            is_nda_private: row.get::<_, i64>(8)? != 0,
            inference_mode: if mode_str == "cloud_boost" {
                InferenceMode::CloudBoost
            } else {
                InferenceMode::Local
            },
            locale: row.get(10)?,
            content_domain: row.get(11)?,
        })
    }

    /// Saves (upserts) the full editable Studio workspace state for a project and
    /// bumps the project's recency timestamp in the same transaction, so
    /// [`Self::list_projects`]' newest-first ordering reflects the last *edited*
    /// project instead of the last *created* one — every autosave is a workspace
    /// save, and without the bump a project edited for hours stayed buried under
    /// projects that were merely created more recently. When no project row exists
    /// the timestamp update matches zero rows: an orphaned workspace (its project
    /// row deleted out from under it) is still saved and loads, but never
    /// resurrects a library entry.
    pub fn save_workspace_state(&self, state: &ProjectWorkspaceState) -> DomainResult<()> {
        let json = serde_json::to_string(state).map_err(|e| {
            DomainError::Storage(format!("failed to serialize project workspace state: {e}"))
        })?;
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| {
            DomainError::Storage(format!("failed to begin workspace transaction: {e}"))
        })?;
        tx.execute(
            "INSERT INTO project_workspaces (project_id, state_json, updated_at)
             VALUES (?1, ?2, unixepoch())
             ON CONFLICT(project_id) DO UPDATE SET
                 state_json = excluded.state_json,
                 updated_at = unixepoch()",
            params![state.project_id.to_string(), json],
        )
        .map_err(|e| {
            DomainError::Storage(format!("failed to save project workspace state: {e}"))
        })?;
        tx.execute(
            "UPDATE projects SET updated_at = unixepoch() WHERE id = ?1",
            params![state.project_id.to_string()],
        )
        .map_err(|e| DomainError::Storage(format!("failed to bump project recency: {e}")))?;
        tx.commit().map_err(|e| {
            DomainError::Storage(format!("failed to commit workspace transaction: {e}"))
        })?;
        Ok(())
    }

    /// Loads the persisted Studio workspace state for a project, if one exists.
    ///
    /// A row that exists but cannot be decoded is reported as an error and the
    /// stored bytes are left exactly as they are: the Studio opens a fresh
    /// workspace behind a *load guard* (no automatic write may overwrite the
    /// row until a manual save replaces it on purpose), so a corrupt row or a
    /// transient store failure never destroys edits that are still recoverable
    /// from disk. `Ok(None)` therefore means "no workspace stored yet", never
    /// "the stored workspace was unreadable".
    pub fn load_workspace_state(
        &self,
        project_id: Uuid,
    ) -> DomainResult<Option<ProjectWorkspaceState>> {
        let conn = self.lock_conn()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT state_json FROM project_workspaces WHERE project_id = ?1",
                params![project_id.to_string()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| {
                DomainError::Storage(format!("failed to load project workspace state: {e}"))
            })?;
        match json {
            Some(raw) => {
                let state: ProjectWorkspaceState = serde_json::from_str(&raw).map_err(|e| {
                    DomainError::Storage(format!(
                        "failed to deserialize project workspace state: {e}"
                    ))
                })?;
                Ok(Some(state))
            }
            None => Ok(None),
        }
    }

    /// Longest project title accepted in the copy title (mirrors the UI rename cap),
    /// so `"<title> (copy)"` suffixes never push a duplicated title past the cap.
    const MAX_DUPLICATE_TITLE_CHARS: usize = 120;

    /// Derives the title for a duplicate of `source_title` that is unique against
    /// `existing_titles`: `"<title> (copy)"`, then `"<title> (copy 2)"`, `" (copy 3)"`, …
    /// The result is capped at [`Self::MAX_DUPLICATE_TITLE_CHARS`] so long source titles
    /// still get a suffix inside the rename cap.
    fn copy_title(source_title: &str, existing_titles: &[String]) -> String {
        let base = source_title.trim();
        let base = if base.is_empty() { "untitled" } else { base };
        let cap = Self::MAX_DUPLICATE_TITLE_CHARS;
        let candidate = |n: usize| -> String {
            let suffix = if n == 1 {
                " (copy)".to_string()
            } else {
                format!(" (copy {n})")
            };
            // Truncate the *base* so the suffix always survives intact: different
            // copy numbers must stay different strings even for long titles,
            // otherwise the uniqueness loop below could never terminate.
            let max_base = cap.saturating_sub(suffix.chars().count());
            let mut base_head: String = base.chars().take(max_base).collect();
            while base_head.ends_with(' ') {
                base_head.pop();
            }
            format!("{base_head}{suffix}")
        };
        let mut n = 1;
        loop {
            let title = candidate(n);
            if !existing_titles.iter().any(|t| t == &title) {
                return title;
            }
            n += 1;
        }
    }

    /// Duplicates a project (and its saved workspace state) under a fresh id,
    /// atomically: the new row copies every media/inference field of the source
    /// but gets a fresh project id and a unique `"<title> (copy)"` title, and the
    /// workspace JSON is re-pointed at the new id so transcript, cuts, shield
    /// tracks, and beeps carry over. A source with no workspace duplicates as a
    /// bare project, and a source whose stored workspace JSON is corrupt is
    /// still duplicated (project row only) instead of failing the copy.
    /// Returns the new [`Project`], or `Ok(None)` when no such project exists.
    pub fn duplicate_project(&self, source_id: Uuid) -> DomainResult<Option<Project>> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| {
            DomainError::Storage(format!("failed to begin duplicate transaction: {e}"))
        })?;

        let source: Option<Project> = tx
            .query_row(
                "SELECT id, title, media_id, media_path, duration_ms, width, height, fps,
                        is_nda_private, inference_mode, locale, content_domain
                 FROM projects WHERE id = ?1",
                params![source_id.to_string()],
                Self::project_from_row,
            )
            .optional()
            .map_err(|e| {
                // Dropping the uncommitted transaction rolls it back.
                DomainError::Storage(format!("failed to query project for duplication: {e}"))
            })?;
        let Some(source) = source else {
            return Ok(None);
        };

        let existing_titles: Vec<String> = {
            let mut stmt = tx.prepare("SELECT title FROM projects").map_err(|e| {
                DomainError::Storage(format!("failed to query project titles: {e}"))
            })?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| DomainError::Storage(format!("failed to map project titles: {e}")))?;
            let mut titles = Vec::new();
            for title in rows {
                match title {
                    Ok(title) => titles.push(title),
                    // Unreadable titles are skipped, mirroring list_projects.
                    Err(_unreadable) => continue,
                }
            }
            titles
        };

        let new_id = Uuid::new_v4();
        let title = Self::copy_title(&source.title, &existing_titles);
        let duplicate = Project {
            id: new_id,
            title: title.clone(),
            ..source.clone()
        };
        let mode = match duplicate.inference_mode {
            InferenceMode::Local => "local",
            InferenceMode::CloudBoost => "cloud_boost",
        };
        tx.execute(
            "INSERT INTO projects (
                id, title, media_id, media_path, duration_ms, width, height, fps,
                is_nda_private, inference_mode, locale, content_domain, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, unixepoch())",
            params![
                duplicate.id.to_string(),
                duplicate.title,
                duplicate.media.id.to_string(),
                duplicate.media.path,
                duplicate.media.duration_ms as i64,
                duplicate.media.width as i64,
                duplicate.media.height as i64,
                duplicate.media.fps as f64,
                if duplicate.is_nda_private { 1 } else { 0 },
                mode,
                duplicate.locale,
                duplicate.content_domain,
            ],
        )
        .map_err(|e| DomainError::Storage(format!("failed to insert duplicated project: {e}")))?;

        // Carry the saved workspace over when one exists. A corrupt stored JSON
        // degrades to a bare project copy rather than failing the whole duplicate.
        let workspace_json: Option<String> = tx
            .query_row(
                "SELECT state_json FROM project_workspaces WHERE project_id = ?1",
                params![source_id.to_string()],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| DomainError::Storage(format!("failed to load source workspace: {e}")))?;
        // A corrupt stored JSON degrades to a bare project copy rather than
        // failing the whole duplicate.
        let duplicated_workspace_json = workspace_json.and_then(|raw| {
            let mut state = serde_json::from_str::<ProjectWorkspaceState>(&raw).ok()?;
            state.project_id = new_id;
            serde_json::to_string(&state).ok()
        });
        if let Some(json) = duplicated_workspace_json {
            tx.execute(
                "INSERT INTO project_workspaces (project_id, state_json, updated_at)
                 VALUES (?1, ?2, unixepoch())",
                params![new_id.to_string(), json],
            )
            .map_err(|e| {
                DomainError::Storage(format!("failed to insert duplicated workspace: {e}"))
            })?;
        }

        tx.commit().map_err(|e| {
            DomainError::Storage(format!("failed to commit duplicate transaction: {e}"))
        })?;
        Ok(Some(duplicate))
    }

    /// Deletes a project and its persisted workspace state atomically.
    pub fn delete_project(&self, project_id: Uuid) -> DomainResult<()> {
        let id_str = project_id.to_string();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| {
            DomainError::Storage(format!("failed to begin delete transaction: {e}"))
        })?;
        tx.execute(
            "DELETE FROM project_workspaces WHERE project_id = ?1",
            params![id_str],
        )
        .map_err(|e| DomainError::Storage(format!("failed to delete project workspace: {e}")))?;
        tx.execute("DELETE FROM projects WHERE id = ?1", params![id_str])
            .map_err(|e| DomainError::Storage(format!("failed to delete project: {e}")))?;
        tx.commit().map_err(|e| {
            DomainError::Storage(format!("failed to commit delete transaction: {e}"))
        })?;
        Ok(())
    }

    pub fn upsert_face_whitelist(&self, face: &WhitelistedFace) -> DomainResult<()> {
        if face.id.trim().is_empty() {
            return Err(DomainError::Storage(
                "face whitelist id must be non-empty".into(),
            ));
        }
        if face.embedding.is_empty() || !face.embedding.iter().all(|v| v.is_finite()) {
            return Err(DomainError::Storage(
                "face whitelist embedding must be non-empty and contain only finite floats".into(),
            ));
        }
        let json = serde_json::to_string(&face.embedding)
            .map_err(|e| DomainError::Storage(format!("failed to serialize embedding: {e}")))?;
        self.lock_conn()?
            .execute(
                "INSERT INTO face_whitelist (id, label, embedding_json)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET label = excluded.label, embedding_json = excluded.embedding_json",
                params![face.id, face.label, json],
            )
            .map_err(|e| DomainError::Storage(format!("failed to upsert face whitelist: {e}")))?;
        Ok(())
    }

    pub fn delete_face_whitelist(&self, id: &str) -> DomainResult<()> {
        self.lock_conn()?
            .execute("DELETE FROM face_whitelist WHERE id = ?1", params![id])
            .map_err(|e| DomainError::Storage(format!("failed to delete face whitelist: {e}")))?;
        Ok(())
    }

    /// Lists every enrolled face, oldest first. A row that cannot be decoded
    /// (bit-rotted or hand-edited `embedding_json`, an empty or non-finite
    /// embedding) is **skipped**, never fatal: one bad row must not lock the
    /// creator out of the whole whitelist — and through it the entire privacy
    /// scan, which loads these embeddings before any detection runs. The same
    /// stance [`Self::list_projects`] takes for corrupt project rows; use
    /// [`Self::count_unreadable_face_whitelist_rows`] to detect skipped rows.
    pub fn list_face_whitelist(&self) -> DomainResult<Vec<WhitelistedFace>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT id, label, embedding_json FROM face_whitelist ORDER BY created_at ASC")
            .map_err(|e| DomainError::Storage(format!("failed to query face whitelist: {e}")))?;

        let rows = stmt
            .query_map([], Self::face_from_row)
            .map_err(|e| DomainError::Storage(format!("failed to map face whitelist: {e}")))?;

        // Unreadable rows are skipped so healthy enrollments stay usable.
        Ok(rows.flatten().collect())
    }

    /// Counts face-whitelist rows that [`Self::list_face_whitelist`] had to skip
    /// because they cannot be decoded (corrupt JSON, wrong-typed column, an
    /// empty or non-finite embedding). Non-zero means the whitelist holds rows
    /// the shield can neither match nor show; the rows remain in the database
    /// untouched until repaired or deleted.
    pub fn count_unreadable_face_whitelist_rows(&self) -> DomainResult<usize> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT id, label, embedding_json FROM face_whitelist")
            .map_err(|e| {
                DomainError::Storage(format!("failed to query face whitelist: {e}"))
            })?;
        let rows = stmt
            .query_map([], Self::face_from_row)
            .map_err(|e| DomainError::Storage(format!("failed to map face whitelist: {e}")))?;

        let mut unreadable = 0usize;
        for row in rows {
            if row.is_err() {
                unreadable += 1;
            }
        }
        Ok(unreadable)
    }

    /// Decodes one `face_whitelist` row into a [`WhitelistedFace`], failing if
    /// the stored JSON is corrupt or the embedding is empty/non-finite — the
    /// same shape [`Self::upsert_face_whitelist`] refuses to write, so a
    /// hand-edited or bit-rotted row is treated as unreadable instead of
    /// silently enrolling a degenerate embedding that could never match (or
    /// worse, match everything).
    fn face_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<WhitelistedFace> {
        let id: String = row.get(0)?;
        let label: String = row.get(1)?;
        let json: String = row.get(2)?;
        let embedding: Vec<f32> = serde_json::from_str(&json).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                2,
                rusqlite::types::Type::Text,
                Box::new(e),
            )
        })?;
        if embedding.is_empty() || !embedding.iter().all(|v| v.is_finite()) {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                2,
                rusqlite::types::Type::Text,
                "face whitelist embedding must be non-empty and finite".into(),
            ));
        }
        Ok(WhitelistedFace { id, label, embedding })
    }

    pub fn list_face_whitelist_info(&self) -> DomainResult<Vec<WhitelistedFaceInfo>> {
        let faces = self.list_face_whitelist()?;
        Ok(faces
            .into_iter()
            .map(|f| WhitelistedFaceInfo {
                id: f.id,
                label: f.label,
                embedding_dim: f.embedding.len() as u32,
            })
            .collect())
    }

    /// Queues a PII-scrubbed text diff together with the project context (locale +
    /// content domain) needed to build its wire batch during an online flush.
    pub fn enqueue_text_diff(
        &self,
        diff: &EditDiff,
        locale: &str,
        content_domain: Option<&str>,
    ) -> DomainResult<()> {
        let payload = serde_json::to_string(diff)
            .map_err(|e| DomainError::Storage(format!("failed to serialize edit diff: {e}")))?;
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| {
            DomainError::Storage(format!("failed to begin telemetry enqueue tx: {e}"))
        })?;
        tx.execute(
            "INSERT INTO telemetry_queue (payload_json, locale, content_domain) VALUES (?1, ?2, ?3)",
            params![payload, locale, content_domain],
        )
        .map_err(|e| DomainError::Storage(format!("failed to enqueue telemetry: {e}")))?;
        Self::evict_oldest_beyond_cap(&tx, "telemetry_queue", Self::TEXT_DIFF_QUEUE_CAP)?;
        tx.commit().map_err(|e| {
            DomainError::Storage(format!("failed to commit telemetry enqueue: {e}"))
        })?;
        Ok(())
    }

    /// FIFO eviction for an offline opt-in queue: keeps only the newest `cap` rows
    /// (autoincrement row ids are insertion order) and deletes the oldest ones past
    /// the cap, so an opt-in queue that is never flushed stays bounded on disk.
    /// `table` is always one of the two internal queue tables, never user input.
    fn evict_oldest_beyond_cap(
        tx: &rusqlite::Transaction<'_>,
        table: &str,
        cap: usize,
    ) -> DomainResult<usize> {
        tx.execute(
            &format!(
                "DELETE FROM {table} WHERE id NOT IN \
                 (SELECT id FROM {table} ORDER BY id DESC LIMIT ?1)"
            ),
            params![cap as i64],
        )
        .map_err(|e| {
            DomainError::Storage(format!("failed trimming {table} queue to {cap} rows: {e}"))
        })
    }

    pub fn pending_telemetry_count(&self) -> DomainResult<usize> {
        let count: i64 = self
            .lock_conn()?
            .query_row("SELECT COUNT(*) FROM telemetry_queue", [], |r| r.get(0))
            .map_err(|e| DomainError::Storage(format!("failed to count telemetry: {e}")))?;
        Ok(count.max(0) as usize)
    }

    pub fn clear_telemetry_queue(&self) -> DomainResult<usize> {
        let deleted = self
            .lock_conn()?
            .execute("DELETE FROM telemetry_queue", [])
            .map_err(|e| DomainError::Storage(format!("failed to clear telemetry queue: {e}")))?;
        Ok(deleted)
    }

    /// Reads up to `limit` queued telemetry diffs in FIFO order along with their row IDs
    /// and enqueue-time project context.
    ///
    /// Rows whose payload can no longer be decoded (e.g. written by an older `EditDiff` schema)
    /// can never be sent, so they are purged instead of failing the read; otherwise a single
    /// corrupt row would block the opt-in queue from ever flushing.
    pub fn list_pending_telemetry(&self, limit: usize) -> DomainResult<Vec<QueuedTelemetry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, payload_json, locale, content_domain FROM telemetry_queue ORDER BY id ASC LIMIT ?1 OFFSET ?2",
            )
            .map_err(|e| DomainError::Storage(format!("failed to query telemetry queue: {e}")))?;

        let mut out = Vec::new();
        let mut offset = 0_i64;
        loop {
            let remaining = limit - out.len();
            let rows: Vec<(i64, String, String, Option<String>)> = stmt
                .query_map(params![remaining as i64, offset], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                })
                .map_err(|e| DomainError::Storage(format!("failed to map telemetry rows: {e}")))?
                .collect::<Result<_, _>>()
                .map_err(|e| DomainError::Storage(format!("failed to read telemetry row: {e}")))?;
            if rows.is_empty() {
                break;
            }
            offset += rows.len() as i64;

            let mut corrupt_ids = Vec::new();
            for (id, json, locale, content_domain) in rows {
                match serde_json::from_str::<EditDiff>(&json) {
                    Ok(diff) => out.push(QueuedTelemetry {
                        id,
                        diff,
                        locale,
                        content_domain,
                    }),
                    Err(_) => corrupt_ids.push(id),
                }
            }
            for id in &corrupt_ids {
                conn.execute("DELETE FROM telemetry_queue WHERE id = ?1", params![id])
                    .map_err(|e| {
                        DomainError::Storage(format!(
                            "failed purging corrupt telemetry row {id}: {e}"
                        ))
                    })?;
            }
            offset -= corrupt_ids.len() as i64;
            if corrupt_ids.is_empty() || out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Deletes specific telemetry rows by ID after successful flush.
    pub fn delete_telemetry_ids(&self, ids: &[i64]) -> DomainResult<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| {
            DomainError::Storage(format!("failed to begin telemetry delete tx: {e}"))
        })?;
        let mut total = 0usize;
        for &id in ids {
            total += tx
                .execute("DELETE FROM telemetry_queue WHERE id = ?1", params![id])
                .map_err(|e| {
                    DomainError::Storage(format!("failed deleting telemetry row {id}: {e}"))
                })?;
        }
        tx.commit().map_err(|e| {
            DomainError::Storage(format!("failed committing telemetry delete: {e}"))
        })?;
        Ok(total)
    }

    /// Reads an arbitrary preference value from `app_preferences` by key.
    pub fn get_preference(&self, key: &str) -> DomainResult<Option<String>> {
        self.lock_conn()?
            .query_row(
                "SELECT value FROM app_preferences WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| DomainError::Storage(format!("failed to read preference '{key}': {e}")))
    }

    /// Persists an arbitrary preference value into `app_preferences`.
    pub fn set_preference(&self, key: &str, value: &str) -> DomainResult<()> {
        self.lock_conn()?
            .execute(
                "INSERT INTO app_preferences (key, value, updated_at)
                 VALUES (?1, ?2, unixepoch())
                 ON CONFLICT(key) DO UPDATE SET
                     value = excluded.value,
                     updated_at = unixepoch()",
                params![key, value],
            )
            .map_err(|e| DomainError::Storage(format!("failed to save preference '{key}': {e}")))?;
        Ok(())
    }

    /// Reads whether the user has explicitly opted in to model-improvement telemetry.
    /// Strictly defaults to `false` (opted out) when unset.
    pub fn get_telemetry_opt_in(&self) -> DomainResult<bool> {
        let val = self.get_preference("telemetry_opt_in")?;
        Ok(matches!(val.as_deref(), Some("true")))
    }

    /// Persists the user's explicit telemetry opt-in choice (`true` = opt in, `false` = opt out).
    pub fn set_telemetry_opt_in(&self, enabled: bool) -> DomainResult<bool> {
        let val = if enabled { "true" } else { "false" };
        self.set_preference("telemetry_opt_in", val)?;
        Ok(enabled)
    }

    /// Enqueues a PII-scrubbed manual label correction into the offline opt-in queue.
    /// The feedback payload already carries its own locale/content-domain context.
    pub fn enqueue_label_correction(&self, feedback: &LabelCorrectionFeedback) -> DomainResult<()> {
        let feature = serde_json::to_string(&feedback.feature).map_err(|e| {
            DomainError::Storage(format!("failed to serialize correction feature: {e}"))
        })?;
        let correction = serde_json::to_string(&feedback.correction).map_err(|e| {
            DomainError::Storage(format!("failed to serialize correction kind: {e}"))
        })?;
        let payload = serde_json::to_string(feedback).map_err(|e| {
            DomainError::Storage(format!("failed to serialize label correction: {e}"))
        })?;
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| {
            DomainError::Storage(format!("failed to begin label correction enqueue tx: {e}"))
        })?;
        tx.execute(
            "INSERT INTO label_correction_queue (feature, correction, payload_json)
             VALUES (?1, ?2, ?3)",
            params![
                feature.trim_matches('"'),
                correction.trim_matches('"'),
                payload
            ],
        )
        .map_err(|e| DomainError::Storage(format!("failed to enqueue label correction: {e}")))?;
        Self::evict_oldest_beyond_cap(
            &tx,
            "label_correction_queue",
            Self::LABEL_CORRECTION_QUEUE_CAP,
        )?;
        tx.commit().map_err(|e| {
            DomainError::Storage(format!("failed to commit label correction enqueue: {e}"))
        })?;
        Ok(())
    }

    pub fn pending_label_correction_count(&self) -> DomainResult<usize> {
        let count: i64 = self
            .lock_conn()?
            .query_row("SELECT COUNT(*) FROM label_correction_queue", [], |r| {
                r.get(0)
            })
            .map_err(|e| DomainError::Storage(format!("failed to count label corrections: {e}")))?;
        Ok(count.max(0) as usize)
    }

    pub fn clear_label_correction_queue(&self) -> DomainResult<usize> {
        let deleted = self
            .lock_conn()?
            .execute("DELETE FROM label_correction_queue", [])
            .map_err(|e| {
                DomainError::Storage(format!("failed to clear label correction queue: {e}"))
            })?;
        Ok(deleted)
    }

    /// Reads up to `limit` queued label corrections in FIFO order, purging any corrupt legacy rows.
    pub fn list_pending_label_corrections(
        &self,
        limit: usize,
    ) -> DomainResult<Vec<(i64, LabelCorrectionFeedback)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, payload_json FROM label_correction_queue ORDER BY id ASC LIMIT ?1 OFFSET ?2",
            )
            .map_err(|e| {
                DomainError::Storage(format!("failed to query label correction queue: {e}"))
            })?;

        let mut out = Vec::new();
        let mut offset = 0_i64;
        loop {
            let remaining = limit - out.len();
            let rows: Vec<(i64, String)> = stmt
                .query_map(params![remaining as i64, offset], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|e| {
                    DomainError::Storage(format!("failed to map label correction rows: {e}"))
                })?
                .collect::<Result<_, _>>()
                .map_err(|e| {
                    DomainError::Storage(format!("failed to read label correction row: {e}"))
                })?;
            if rows.is_empty() {
                break;
            }
            offset += rows.len() as i64;

            let mut corrupt_ids = Vec::new();
            for (id, json) in rows {
                match serde_json::from_str::<LabelCorrectionFeedback>(&json) {
                    Ok(item) => out.push((id, item)),
                    Err(_) => corrupt_ids.push(id),
                }
            }
            for id in &corrupt_ids {
                conn.execute(
                    "DELETE FROM label_correction_queue WHERE id = ?1",
                    params![id],
                )
                .map_err(|e| {
                    DomainError::Storage(format!(
                        "failed purging corrupt label correction row {id}: {e}"
                    ))
                })?;
            }
            offset -= corrupt_ids.len() as i64;
            if corrupt_ids.is_empty() || out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    pub fn delete_label_correction_ids(&self, ids: &[i64]) -> DomainResult<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(|e| {
            DomainError::Storage(format!("failed to begin label correction delete tx: {e}"))
        })?;
        let mut total = 0usize;
        for &id in ids {
            total += tx
                .execute(
                    "DELETE FROM label_correction_queue WHERE id = ?1",
                    params![id],
                )
                .map_err(|e| {
                    DomainError::Storage(format!("failed deleting label correction row {id}: {e}"))
                })?;
        }
        tx.commit().map_err(|e| {
            DomainError::Storage(format!("failed committing label correction delete: {e}"))
        })?;
        Ok(total)
    }
}

impl GlossaryStore for SqliteStore {
    fn upsert_term(&mut self, spoken_variant: &str, preferred_term: &str) -> DomainResult<()> {
        self.upsert_glossary_term(spoken_variant, preferred_term)
    }

    fn list_preferred_terms(&self) -> DomainResult<Vec<String>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT preferred_term FROM glossary_entries ORDER BY preferred_term ASC",
            )
            .map_err(|e| DomainError::Storage(format!("failed to query preferred terms: {e}")))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| DomainError::Storage(format!("failed to map preferred terms: {e}")))?;

        let mut terms = Vec::new();
        // A corrupt row is skipped so healthy terms still load — the same
        // stance the project and face-whitelist reads take — and counted
        // by `count_unreadable_glossary_rows`.
        for term in rows.flatten() {
            terms.push(term);
        }
        Ok(terms)
    }

    fn all_entries(&self) -> DomainResult<Vec<GlossaryEntry>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT spoken_variant, preferred_term, hit_count
                 FROM glossary_entries ORDER BY hit_count DESC, preferred_term ASC",
            )
            .map_err(|e| DomainError::Storage(format!("failed to query glossary entries: {e}")))?;
        let rows = stmt
            .query_map([], Self::glossary_entry_from_row)
            .map_err(|e| DomainError::Storage(format!("failed to map glossary entries: {e}")))?;

        let mut entries = Vec::new();
        // Unreadable rows are skipped so the healthy glossary stays usable
        // (a corrupt row can never block subtitle cleanup or the glossary UI).
        for entry in rows.flatten() {
            entries.push(entry);
        }
        Ok(entries)
    }
}

/// In-memory store for lightweight tests and prototyping.
#[derive(Debug, Default)]
pub struct InMemoryGlossaryStore {
    entries: HashMap<String, GlossaryEntry>,
}

impl GlossaryStore for InMemoryGlossaryStore {
    fn upsert_term(&mut self, spoken_variant: &str, preferred_term: &str) -> DomainResult<()> {
        let spoken = spoken_variant.trim();
        let preferred = preferred_term.trim();
        if spoken.is_empty() || preferred.is_empty() {
            return Err(DomainError::Storage(
                "glossary spoken_variant and preferred_term must be non-empty".into(),
            ));
        }
        let key = spoken.to_lowercase();
        let entry = self.entries.entry(key).or_insert_with(|| GlossaryEntry {
            spoken_variant: spoken.to_string(),
            preferred_term: preferred.to_string(),
            hit_count: 0,
        });
        entry.spoken_variant = spoken.to_string();
        entry.preferred_term = preferred.to_string();
        entry.hit_count += 1;
        Ok(())
    }

    fn list_preferred_terms(&self) -> DomainResult<Vec<String>> {
        let mut terms: Vec<String> = self
            .entries
            .values()
            .map(|e| e.preferred_term.clone())
            .collect();
        terms.sort();
        terms.dedup();
        Ok(terms)
    }

    fn all_entries(&self) -> DomainResult<Vec<GlossaryEntry>> {
        let mut entries: Vec<GlossaryEntry> = self.entries.values().cloned().collect();
        entries.sort_by(|a, b| {
            b.hit_count
                .cmp(&a.hit_count)
                .then_with(|| a.preferred_term.cmp(&b.preferred_term))
        });
        Ok(entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tinycut_core_domain::EditType;

    #[test]
    fn glossary_tracks_and_deduplicates_terms() {
        let mut store = InMemoryGlossaryStore::default();
        store.upsert_term("cơ sơ", "Cursor").unwrap();
        store.upsert_term("mác búc", "MacBook").unwrap();
        store.upsert_term("cơ sơ", "Cursor").unwrap();

        let terms = store.list_preferred_terms().unwrap();
        assert_eq!(terms, vec!["Cursor", "MacBook"]);
    }

    #[test]
    fn sqlite_store_persists_glossary_projects_faces_and_telemetry() {
        let mut store = SqliteStore::open_in_memory().unwrap();
        store.upsert_term("cơ sơ", "Cursor").unwrap();
        store.upsert_term("cơ sơ", "Cursor").unwrap();
        store.upsert_term("mác búc", "MacBook").unwrap();

        assert_eq!(
            store.list_preferred_terms().unwrap(),
            vec!["Cursor", "MacBook"]
        );
        let entries = store.all_entries().unwrap();
        assert_eq!(entries[0].preferred_term, "Cursor");
        assert_eq!(entries[0].hit_count, 2);

        store.delete_glossary_term("mác búc").unwrap();
        assert_eq!(store.list_preferred_terms().unwrap(), vec!["Cursor"]);

        let project = Project {
            id: Uuid::new_v4(),
            title: "Street Vlog #1".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/videos/vlog1.mp4".into(),
                duration_ms: 60_000,
                width: 3840,
                height: 2160,
                fps: 60.0,
            },
            is_nda_private: true,
            inference_mode: InferenceMode::Local,
            locale: "vi-VN".into(),
            content_domain: Some("vlog".into()),
        };
        store.save_project(&project).unwrap();
        let listed = store.list_projects().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title, "Street Vlog #1");
        assert!(listed[0].is_nda_private);

        store
            .upsert_face_whitelist(&WhitelistedFace {
                id: "creator-1".into(),
                label: "Host".into(),
                embedding: vec![0.6, 0.8],
            })
            .unwrap();
        assert_eq!(store.list_face_whitelist().unwrap().len(), 1);

        store
            .enqueue_text_diff(
                &EditDiff {
                    raw_asr: "cơ sơ".into(),
                    llm_draft: None,
                    user_final: "Cursor".into(),
                    edit_type: EditType::WordFix,
                    audio_clip_ref: None,
                    created_at_unix: 1_700_000_000,
                },
                "vi-VN",
                Some("tech_review"),
            )
            .unwrap();
        assert_eq!(store.pending_telemetry_count().unwrap(), 1);
        let queued = store.list_pending_telemetry(1).unwrap();
        assert_eq!(queued[0].locale, "vi-VN");
        assert_eq!(queued[0].content_domain.as_deref(), Some("tech_review"));
    }

    #[test]
    fn sqlite_store_workspace_state_roundtrip_and_project_delete_cascade() {
        use tinycut_core_domain::{
            CutReason, CutSpan, NormalizedBox, RedactionKeyframe, RedactionKind, RedactionTrack,
            ShieldConfig, SpokenPiiOverride, Transcript, TranscriptSegment,
        };

        let store = SqliteStore::open_in_memory().unwrap();
        let project_a = Project {
            id: Uuid::new_v4(),
            title: "Project A".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/videos/a.mp4".into(),
                duration_ms: 12_000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            },
            is_nda_private: false,
            inference_mode: InferenceMode::Local,
            locale: "en-US".into(),
            content_domain: None,
        };
        let project_b = Project {
            id: Uuid::new_v4(),
            title: "Project B".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/videos/b.mp4".into(),
                duration_ms: 8_000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            },
            is_nda_private: true,
            inference_mode: InferenceMode::Local,
            locale: "vi-VN".into(),
            content_domain: Some("vlog".into()),
        };

        store.save_project(&project_a).unwrap();
        store.save_project(&project_b).unwrap();

        assert!(store.load_workspace_state(project_a.id).unwrap().is_none());

        let seg_id = Uuid::new_v4();
        let mut ws_a = ProjectWorkspaceState {
            project_id: project_a.id,
            transcript: Transcript {
                locale: "en-US".into(),
                asr_model_version: "whisper-base".into(),
                llm_model_version: None,
                segments: vec![TranscriptSegment {
                    id: seg_id,
                    start_ms: 0,
                    end_ms: 2_000,
                    raw_asr: "hello world".into(),
                    llm_draft: None,
                    text: "Hello, world!".into(),
                    speaker: Some("Host".into()),
                    words: Vec::new(),
                }],
            },
            tracks: vec![RedactionTrack {
                track_id: 1,
                kind: RedactionKind::LicensePlate,
                enabled: true,
                whitelisted: false,
                keyframes: vec![RedactionKeyframe {
                    frame_index: 10,
                    bbox: NormalizedBox {
                        x: 0.2,
                        y: 0.3,
                        w: 0.15,
                        h: 0.08,
                    },
                    confidence: 0.91,
                }],
            }],
            shield_config: ShieldConfig::default(),
            beeped_segment_ids: vec![seg_id.to_string()],
            cut_spans: vec![CutSpan {
                start_ms: 2_000,
                end_ms: 3_500,
                reason: CutReason::Silence,
                enabled: true,
            }],
            spoken_pii_overrides: vec![SpokenPiiOverride {
                segment_id: seg_id.to_string(),
                pii_kind: Some("Phone #".into()),
            }],
            manual_track_ids: vec![1],
        };
        let ws_b = ProjectWorkspaceState {
            project_id: project_b.id,
            transcript: Transcript {
                locale: "vi-VN".into(),
                asr_model_version: "whisper-base".into(),
                llm_model_version: None,
                segments: Vec::new(),
            },
            tracks: Vec::new(),
            shield_config: ShieldConfig::default(),
            beeped_segment_ids: Vec::new(),
            cut_spans: Vec::new(),
            spoken_pii_overrides: Vec::new(),
            manual_track_ids: Vec::new(),
        };

        store.save_workspace_state(&ws_a).unwrap();
        store.save_workspace_state(&ws_b).unwrap();

        let loaded = store.load_workspace_state(project_a.id).unwrap().unwrap();
        assert_eq!(loaded.project_id, project_a.id);
        assert_eq!(loaded.transcript.segments.len(), 1);
        assert_eq!(loaded.transcript.segments[0].text, "Hello, world!");
        assert_eq!(loaded.tracks.len(), 1);
        assert_eq!(loaded.beeped_segment_ids, vec![seg_id.to_string()]);
        assert_eq!(loaded.cut_spans.len(), 1);
        assert_eq!(loaded.cut_spans[0].reason, CutReason::Silence);

        // Upsert updates existing workspace state in place.
        ws_a.cut_spans[0].enabled = false;
        store.save_workspace_state(&ws_a).unwrap();
        let reloaded = store.load_workspace_state(project_a.id).unwrap().unwrap();
        assert!(!reloaded.cut_spans[0].enabled);

        // Deleting project A cascades to its workspace while leaving project B intact.
        store.delete_project(project_a.id).unwrap();
        assert!(store.load_workspace_state(project_a.id).unwrap().is_none());
        let remaining = store.list_projects().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, project_b.id);
        assert!(store.load_workspace_state(project_b.id).unwrap().is_some());
    }

    #[test]
    fn corrupt_workspace_row_is_reported_and_left_intact() {
        // The Studio's workspace load guard distinguishes "no workspace yet"
        // (`Ok(None)`) from "the stored workspace could not be read" (`Err`)
        // and depends on the corrupt row surviving untouched on disk, so a
        // transient failure or a manual recovery can still read it later.
        use tinycut_core_domain::{ShieldConfig, Transcript};

        let dir = std::env::temp_dir().join(format!(
            "tinycut_store_corrupt_ws_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("corrupt.sqlite");

        let make_project = |title: &str, path: &str| Project {
            id: Uuid::new_v4(),
            title: title.into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: path.into(),
                duration_ms: 10_000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            },
            is_nda_private: false,
            inference_mode: InferenceMode::Local,
            locale: "en-US".into(),
            content_domain: None,
        };
        let project_a = make_project("Guarded", "/videos/a.mp4");
        let project_b = make_project("Healthy", "/videos/b.mp4");
        let empty_ws = |project_id: Uuid| ProjectWorkspaceState {
            project_id,
            transcript: Transcript {
                locale: "en-US".into(),
                asr_model_version: "whisper-base".into(),
                llm_model_version: None,
                segments: Vec::new(),
            },
            tracks: Vec::new(),
            shield_config: ShieldConfig::default(),
            beeped_segment_ids: Vec::new(),
            cut_spans: Vec::new(),
            spoken_pii_overrides: Vec::new(),
            manual_track_ids: Vec::new(),
        };

        {
            let store = SqliteStore::open(&db_path).unwrap();
            store.save_project(&project_a).unwrap();
            store.save_project(&project_b).unwrap();
            store.save_workspace_state(&empty_ws(project_a.id)).unwrap();
            store.save_workspace_state(&empty_ws(project_b.id)).unwrap();
        }

        // Bit-rot the stored row out from under the store, as a failed write
        // or an external edit would.
        let corrupt = String::from("{\"transcript\": <truncated mid-JSON");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "UPDATE project_workspaces SET state_json = ?1 WHERE project_id = ?2",
                params![corrupt, project_a.id.to_string()],
            )
            .unwrap();
        }

        let store = SqliteStore::open(&db_path).unwrap();
        // The corrupt row reads back as an error, never as a silent "missing".
        let err = store.load_workspace_state(project_a.id).unwrap_err();
        assert!(
            format!("{err}").contains("deserialize"),
            "expected a deserialize failure, got: {err}"
        );
        // A healthy sibling project is unaffected.
        assert!(store.load_workspace_state(project_b.id).unwrap().is_some());
        // The corrupt bytes survive on disk for a later recovery, and the
        // project row itself stays usable (duplicate still works, row-only).
        let raw: Option<String> = {
            let conn = Connection::open(&db_path).unwrap();
            conn.query_row(
                "SELECT state_json FROM project_workspaces WHERE project_id = ?1",
                params![project_a.id.to_string()],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
        };
        assert_eq!(raw.as_deref(), Some(corrupt.as_str()));
        let duplicated = store.duplicate_project(project_a.id).unwrap();
        assert!(duplicated.is_some());
        assert!(store
            .load_workspace_state(duplicated.unwrap().id)
            .unwrap()
            .is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_workspace_state_bumps_project_recency_without_resurrecting_rows() {
        use tinycut_core_domain::{ShieldConfig, Transcript};

        let store = SqliteStore::open_in_memory().unwrap();
        let make_project = |title: &str| Project {
            id: Uuid::new_v4(),
            title: title.into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/videos/x.mp4".into(),
                duration_ms: 10_000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            },
            is_nda_private: false,
            inference_mode: InferenceMode::Local,
            locale: "en-US".into(),
            content_domain: None,
        };
        let project_a = make_project("Project A");
        let project_b = make_project("Project B");
        store.save_project(&project_a).unwrap();
        store.save_project(&project_b).unwrap();

        let workspace = |project_id: Uuid| ProjectWorkspaceState {
            project_id,
            transcript: Transcript {
                locale: "en-US".into(),
                asr_model_version: "whisper-base".into(),
                llm_model_version: None,
                segments: Vec::new(),
            },
            tracks: Vec::new(),
            shield_config: ShieldConfig::default(),
            beeped_segment_ids: Vec::new(),
            cut_spans: Vec::new(),
            spoken_pii_overrides: Vec::new(),
            manual_track_ids: Vec::new(),
        };
        // `unixepoch()` has one-second resolution; back-date the project that is
        // *not* about to be edited so the ordering assertion is deterministic
        // inside a single test second.
        let backdate = |id: Uuid, store: &SqliteStore| {
            store
                .lock_conn()
                .unwrap()
                .execute(
                    "UPDATE projects SET updated_at = 1 WHERE id = ?1",
                    params![id.to_string()],
                )
                .unwrap();
        };

        // Editing project B floats it to the front of the recent list.
        backdate(project_a.id, &store);
        store
            .save_workspace_state(&workspace(project_b.id))
            .unwrap();
        let listed = store.list_projects().unwrap();
        assert_eq!(listed[0].id, project_b.id);
        assert_eq!(listed[1].id, project_a.id);

        // …and editing project A afterwards floats it back to the front.
        backdate(project_b.id, &store);
        store
            .save_workspace_state(&workspace(project_a.id))
            .unwrap();
        let listed = store.list_projects().unwrap();
        assert_eq!(listed[0].id, project_a.id);

        // A workspace save for a project row that does not exist (e.g. deleted out
        // from under an open session) succeeds and never resurrects a library row.
        store
            .save_workspace_state(&workspace(Uuid::new_v4()))
            .unwrap();
        assert_eq!(store.list_projects().unwrap().len(), 2);
    }

    #[test]
    fn duplicate_project_copies_row_and_workspace_under_fresh_ids() {
        use tinycut_core_domain::{ShieldConfig, Transcript};

        let store = SqliteStore::open_in_memory().unwrap();
        let project = Project {
            id: Uuid::new_v4(),
            title: "Street Vlog".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/videos/vlog.mp4".into(),
                duration_ms: 60_000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            },
            is_nda_private: true,
            inference_mode: InferenceMode::Local,
            locale: "en-US".into(),
            content_domain: Some("vlog".into()),
        };
        store.save_project(&project).unwrap();
        let seg_id = Uuid::new_v4();
        let workspace = ProjectWorkspaceState {
            project_id: project.id,
            transcript: Transcript {
                locale: "en-US".into(),
                asr_model_version: "whisper-base".into(),
                llm_model_version: None,
                segments: vec![tinycut_core_domain::TranscriptSegment {
                    id: seg_id,
                    start_ms: 0,
                    end_ms: 1_500,
                    raw_asr: "hello".into(),
                    llm_draft: None,
                    text: "Hello.".into(),
                    speaker: None,
                    words: Vec::new(),
                }],
            },
            tracks: Vec::new(),
            shield_config: ShieldConfig::default(),
            beeped_segment_ids: vec![seg_id.to_string()],
            cut_spans: Vec::new(),
            spoken_pii_overrides: Vec::new(),
            manual_track_ids: Vec::new(),
        };
        store.save_workspace_state(&workspace).unwrap();

        let duplicate = store
            .duplicate_project(project.id)
            .unwrap()
            .expect("source project exists");
        assert_ne!(duplicate.id, project.id);
        assert_eq!(duplicate.title, "Street Vlog (copy)");
        assert_eq!(duplicate.media.path, project.media.path);
        assert_eq!(duplicate.media.duration_ms, project.media.duration_ms);
        assert_eq!(duplicate.media.fps, project.media.fps);
        assert!(duplicate.is_nda_private);
        assert_eq!(duplicate.locale, "en-US");

        // The copy's workspace carries the transcript, cuts, and beeps over,
        // re-pointed at the fresh project id; the source workspace is untouched.
        let copied_ws = store
            .load_workspace_state(duplicate.id)
            .unwrap()
            .expect("workspace copied");
        assert_eq!(copied_ws.project_id, duplicate.id);
        assert_eq!(copied_ws.transcript.segments[0].text, "Hello.");
        assert_eq!(copied_ws.beeped_segment_ids, vec![seg_id.to_string()]);
        let source_ws = store.load_workspace_state(project.id).unwrap().unwrap();
        assert_eq!(source_ws.project_id, project.id);

        // Duplicating a second time steps the title to "(copy 2)".
        let second = store
            .duplicate_project(project.id)
            .unwrap()
            .expect("source project exists");
        assert_eq!(second.title, "Street Vlog (copy 2)");
        assert_eq!(store.list_projects().unwrap().len(), 3);
    }

    #[test]
    fn duplicate_project_missing_source_and_long_titles() {
        let store = SqliteStore::open_in_memory().unwrap();
        assert!(store.duplicate_project(Uuid::new_v4()).unwrap().is_none());

        // A title at the rename cap still gets a suffix within the cap: the copy
        // title never grows past MAX_PROJECT_TITLE_CHARS (120).
        let long_title = "x".repeat(120);
        let project = Project {
            id: Uuid::new_v4(),
            title: long_title.clone(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/videos/long.mp4".into(),
                duration_ms: 1_000,
                width: 1280,
                height: 720,
                fps: 30.0,
            },
            is_nda_private: false,
            inference_mode: InferenceMode::Local,
            locale: "en-US".into(),
            content_domain: None,
        };
        store.save_project(&project).unwrap();
        let duplicate = store
            .duplicate_project(project.id)
            .unwrap()
            .expect("source project exists");
        assert_eq!(duplicate.title.chars().count(), 120);
        assert!(duplicate.title.ends_with("(copy)"));
        assert!(duplicate.title.starts_with(&long_title[..100]));
    }

    #[test]
    fn sqlite_store_face_whitelist_info_delete_and_telemetry_clear() {
        let store = SqliteStore::open_in_memory().unwrap();

        store
            .upsert_face_whitelist(&WhitelistedFace {
                id: "creator-1".into(),
                label: "Host".into(),
                embedding: vec![0.1; 128],
            })
            .unwrap();
        store
            .upsert_face_whitelist(&WhitelistedFace {
                id: "guest-1".into(),
                label: "Co-host".into(),
                embedding: vec![0.5, 0.5, 0.5, 0.5],
            })
            .unwrap();

        let infos = store.list_face_whitelist_info().unwrap();
        assert_eq!(
            infos,
            vec![
                WhitelistedFaceInfo {
                    id: "creator-1".into(),
                    label: "Host".into(),
                    embedding_dim: 128,
                },
                WhitelistedFaceInfo {
                    id: "guest-1".into(),
                    label: "Co-host".into(),
                    embedding_dim: 4,
                },
            ]
        );

        store.delete_face_whitelist("creator-1").unwrap();
        let infos_after = store.list_face_whitelist_info().unwrap();
        assert_eq!(infos_after.len(), 1);
        assert_eq!(infos_after[0].id, "guest-1");

        // Deleting a non-existent face ID is a clean no-op.
        store.delete_face_whitelist("missing-id").unwrap();
        assert_eq!(store.list_face_whitelist_info().unwrap().len(), 1);

        for i in 0..3 {
            store
                .enqueue_text_diff(
                    &EditDiff {
                        raw_asr: format!("raw {i}"),
                        llm_draft: None,
                        user_final: format!("fixed {i}"),
                        edit_type: EditType::WordFix,
                        audio_clip_ref: None,
                        created_at_unix: 1_700_000_000 + i as u64,
                    },
                    "en-US",
                    None,
                )
                .unwrap();
        }
        assert_eq!(store.pending_telemetry_count().unwrap(), 3);

        let batch = store.list_pending_telemetry(2).unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].diff.raw_asr, "raw 0");
        assert_eq!(batch[1].diff.raw_asr, "raw 1");
        let ids: Vec<i64> = batch.iter().map(|q| q.id).collect();
        assert_eq!(store.delete_telemetry_ids(&ids).unwrap(), 2);
        assert_eq!(store.pending_telemetry_count().unwrap(), 1);

        let cleared = store.clear_telemetry_queue().unwrap();
        assert_eq!(cleared, 1);
        assert_eq!(store.pending_telemetry_count().unwrap(), 0);
        assert_eq!(store.clear_telemetry_queue().unwrap(), 0);

        // Non-finite or empty embeddings must be rejected on upsert.
        assert!(
            store
                .upsert_face_whitelist(&WhitelistedFace {
                    id: "bad-nan".into(),
                    label: "Bad".into(),
                    embedding: vec![0.1, f32::NAN],
                })
                .is_err()
        );
        assert!(
            store
                .upsert_face_whitelist(&WhitelistedFace {
                    id: "bad-empty".into(),
                    label: "Empty".into(),
                    embedding: Vec::new(),
                })
                .is_err()
        );
    }

    #[test]
    fn sqlite_store_save_project_updates_media_id_on_conflict() {
        let store = SqliteStore::open_in_memory().unwrap();
        let proj_id = Uuid::new_v4();
        let media_id_1 = Uuid::new_v4();
        let media_id_2 = Uuid::new_v4();
        let mut proj = Project {
            id: proj_id,
            title: "Relink Test".into(),
            media: MediaRef {
                id: media_id_1,
                path: "/tmp/a.mp4".into(),
                duration_ms: 5000,
                width: 1920,
                height: 1080,
                fps: 30.0,
            },
            is_nda_private: false,
            inference_mode: InferenceMode::Local,
            locale: "vi-VN".into(),
            content_domain: None,
        };
        store.save_project(&proj).unwrap();

        proj.media.id = media_id_2;
        proj.media.path = "/tmp/b.mp4".into();
        store.save_project(&proj).unwrap();

        let listed = store.list_projects().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].media.id, media_id_2);
        assert_eq!(listed[0].media.path, "/tmp/b.mp4");
    }

    #[test]
    fn corrupt_project_rows_are_skipped_without_blocking_the_library() {
        let store = SqliteStore::open_in_memory().unwrap();
        let healthy = Project {
            id: Uuid::new_v4(),
            title: "Healthy Vlog".into(),
            media: MediaRef {
                id: Uuid::new_v4(),
                path: "/videos/vlog.mp4".into(),
                duration_ms: 60_000,
                width: 3840,
                height: 2160,
                fps: 30.0,
            },
            is_nda_private: false,
            inference_mode: InferenceMode::Local,
            locale: "en-US".into(),
            content_domain: None,
        };
        store.save_project(&healthy).unwrap();
        assert_eq!(store.count_unreadable_project_rows().unwrap(), 0);

        // A row whose ids are not UUIDs (bit-rot / partial legacy write).
        store
            .lock_conn()
            .unwrap()
            .execute(
                "INSERT INTO projects (
                    id, title, media_id, media_path, duration_ms, width, height, fps,
                    is_nda_private, inference_mode, locale, content_domain, updated_at
                ) VALUES (
                    'not-a-uuid', 'Broken A', 'also-not-a-uuid', '/videos/a.mp4',
                    1000, 1920, 1080, 30.0, 0, 'local', 'en-US', NULL, 1
                )",
                [],
            )
            .unwrap();
        // A row whose fps column holds text instead of a number.
        store
            .lock_conn()
            .unwrap()
            .execute(
                "INSERT INTO projects (
                    id, title, media_id, media_path, duration_ms, width, height, fps,
                    is_nda_private, inference_mode, locale, content_domain, updated_at
                ) VALUES (
                    ?1, 'Broken B', ?2, '/videos/b.mp4',
                    1000, 1920, 1080, 'thirty fps', 0, 'local', 'en-US', NULL, 1
                )",
                params![Uuid::new_v4().to_string(), Uuid::new_v4().to_string()],
            )
            .unwrap();

        // The two corrupt rows are skipped; the healthy project still loads,
        // and the corruption is visible via the counter instead of being fatal.
        let listed = store.list_projects().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, healthy.id);
        assert_eq!(listed[0].title, "Healthy Vlog");
        assert_eq!(store.count_unreadable_project_rows().unwrap(), 2);

        // Deleting the healthy project leaves the corrupt rows untouched and
        // still counts them — the library read never hard-fails.
        store.delete_project(healthy.id).unwrap();
        assert!(store.list_projects().unwrap().is_empty());
        assert_eq!(store.count_unreadable_project_rows().unwrap(), 2);
    }

    #[test]
    fn corrupt_glossary_rows_are_skipped_without_blocking_cleanup() {
        let store = SqliteStore::open_in_memory().unwrap();
        store.upsert_glossary_term("cơ sơ", "Cursor").unwrap();
        store.upsert_glossary_term("mác búc", "MacBook").unwrap();
        assert_eq!(store.count_unreadable_glossary_rows().unwrap(), 0);

        // A row whose hit_count holds text (a hand-edited or bit-rotted store
        // file): the INTEGER column keeps the text value, so decoding it as a
        // count fails while the rest of the row still reads.
        store
            .lock_conn()
            .unwrap()
            .execute(
                "INSERT INTO glossary_entries (spoken_key, spoken_variant, preferred_term, hit_count)
                 VALUES ('broken-a', 'Broken A', 'Broken A', 'not-a-number')",
                [],
            )
            .unwrap();
        // A row whose spoken_variant and preferred_term are BLOBs: a
        // TEXT-affinity column keeps them, and decoding either as text fails.
        store
            .lock_conn()
            .unwrap()
            .execute(
                "INSERT INTO glossary_entries (spoken_key, spoken_variant, preferred_term, hit_count)
                 VALUES ('broken-b', CAST(x'0102' AS BLOB), CAST(x'0304' AS BLOB), 3)",
                [],
            )
            .unwrap();

        // Both corrupt rows are skipped and counted; the healthy terms still
        // load for subtitle cleanup and the glossary UI instead of the whole
        // read hard-failing on the first bad row. (`list_preferred_terms`
        // only decodes the preferred_term column, so the text-typed term of
        // the hit-count-corrupted row still appears there — it is only
        // unreadable where its count column is read.)
        let entries = store.all_entries().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            store.list_preferred_terms().unwrap(),
            vec![
                "Broken A".to_string(),
                "Cursor".to_string(),
                "MacBook".to_string()
            ]
        );
        assert_eq!(store.count_unreadable_glossary_rows().unwrap(), 2);

        // Deleting the healthy terms leaves the corrupt rows untouched and
        // still counted — the glossary read never hard-fails.
        store.delete_glossary_term("cơ sơ").unwrap();
        store.delete_glossary_term("mác búc").unwrap();
        assert!(store.all_entries().unwrap().is_empty());
        // Only the text-decodable term of the hit-count-corrupted row remains.
        assert_eq!(
            store.list_preferred_terms().unwrap(),
            vec!["Broken A".to_string()]
        );
        assert_eq!(store.count_unreadable_glossary_rows().unwrap(), 2);
    }

    #[test]
    fn corrupt_face_whitelist_rows_are_skipped_without_blocking_the_shield() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .upsert_face_whitelist(&WhitelistedFace {
                id: "creator-1".into(),
                label: "Host".into(),
                embedding: vec![0.6, 0.8],
            })
            .unwrap();
        assert_eq!(store.count_unreadable_face_whitelist_rows().unwrap(), 0);

        // A row whose embedding JSON is not valid JSON (bit-rot / partial write).
        store
            .lock_conn()
            .unwrap()
            .execute(
                "INSERT INTO face_whitelist (id, label, embedding_json) VALUES (?1, 'Broken A', 'not-json')",
                params![Uuid::new_v4().to_string()],
            )
            .unwrap();
        // A row whose embedding is empty or carries a non-finite value: a
        // degenerate embedding must never enroll, even if it decodes.
        store
            .lock_conn()
            .unwrap()
            .execute(
                "INSERT INTO face_whitelist (id, label, embedding_json) VALUES (?1, 'Broken B', '[]')",
                params![Uuid::new_v4().to_string()],
            )
            .unwrap();
        store
            .lock_conn()
            .unwrap()
            .execute(
                "INSERT INTO face_whitelist (id, label, embedding_json) VALUES (?1, 'Broken C', '[1.0, null, 3.0]')",
                params![Uuid::new_v4().to_string()],
            )
            .unwrap();

        // The healthy enrollment still loads; the corrupt rows are skipped and
        // counted instead of failing the whole read (which would block the
        // privacy scan that loads the whitelist before any detection).
        let listed = store.list_face_whitelist().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "creator-1");
        assert_eq!(store.count_unreadable_face_whitelist_rows().unwrap(), 3);
        assert_eq!(store.list_face_whitelist_info().unwrap().len(), 1);

        // Deleting the healthy face leaves the corrupt rows untouched and
        // still counts them — the whitelist read never hard-fails.
        store.delete_face_whitelist("creator-1").unwrap();
        assert!(store.list_face_whitelist().unwrap().is_empty());
        assert_eq!(store.count_unreadable_face_whitelist_rows().unwrap(), 3);
    }

    #[test]
    fn corrupt_telemetry_rows_are_purged_instead_of_blocking_the_queue() {
        let store = SqliteStore::open_in_memory().unwrap();
        let diff = |i: usize| EditDiff {
            raw_asr: format!("raw {i}"),
            llm_draft: None,
            user_final: format!("fixed {i}"),
            edit_type: EditType::WordFix,
            audio_clip_ref: None,
            created_at_unix: 1_700_000_000 + i as u64,
        };
        store.enqueue_text_diff(&diff(0), "en-US", None).unwrap();
        for _ in 0..3 {
            store
                .lock_conn()
                .unwrap()
                .execute(
                    "INSERT INTO telemetry_queue (payload_json) VALUES ('{\"legacy\":true}')",
                    [],
                )
                .unwrap();
        }
        store.enqueue_text_diff(&diff(1), "en-US", None).unwrap();
        store.enqueue_text_diff(&diff(2), "en-US", None).unwrap();

        let batch = store.list_pending_telemetry(2).unwrap();
        let raws: Vec<&str> = batch.iter().map(|q| q.diff.raw_asr.as_str()).collect();
        assert_eq!(raws, vec!["raw 0", "raw 1"]);
        assert_eq!(store.pending_telemetry_count().unwrap(), 3);

        let all = store.list_pending_telemetry(10).unwrap();
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn legacy_queue_without_context_columns_migrates_and_roundtrips() {
        // Simulate a database written by an older build: telemetry_queue has no
        // locale/content_domain columns. Opening the store must add them additively
        // and legacy rows must flush cleanly with an empty context.
        let dir = std::env::temp_dir().join(format!(
            "tinycut_store_migrate_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("legacy.sqlite");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE telemetry_queue (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    payload_json TEXT NOT NULL,
                    created_at INTEGER NOT NULL DEFAULT (unixepoch())
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO telemetry_queue (payload_json) VALUES (?1)",
                params![
                    // Hand-written JSON with no `created_at_unix` key at all, which is what a
                    // pre-stamp build actually wrote: the row must still decode, with the stamp
                    // defaulting to the unstamped marker.
                    r#"{"raw_asr":"legacy raw","llm_draft":null,"user_final":"legacy final","edit_type":"word_fix","audio_clip_ref":null}"#
                    .to_string()
                ],
            )
            .unwrap();
        }

        let store = SqliteStore::open(&db_path).unwrap();
        let rows = store.list_pending_telemetry(10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].diff.user_final, "legacy final");
        assert_eq!(rows[0].locale, "");
        assert_eq!(rows[0].content_domain, None);

        // Re-opening must be a no-op (columns already exist) and keep the row.
        drop(store);
        let store = SqliteStore::open(&db_path).unwrap();
        store
            .enqueue_text_diff(
                &EditDiff {
                    raw_asr: "new raw".into(),
                    llm_draft: None,
                    user_final: "new final".into(),
                    edit_type: EditType::WordFix,
                    audio_clip_ref: None,
                    created_at_unix: 1_700_000_500,
                },
                "en-GB",
                Some("podcast"),
            )
            .unwrap();
        let rows = store.list_pending_telemetry(10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].locale, "en-GB");
        assert_eq!(rows[1].content_domain.as_deref(), Some("podcast"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn telemetry_opt_in_defaults_false_and_label_correction_queue_roundtrips() {
        use tinycut_core_domain::{CorrectionKind, FeatureArea, NormalizedBox};

        let store = SqliteStore::open_in_memory().unwrap();
        assert!(!store.get_telemetry_opt_in().unwrap());

        assert!(store.set_telemetry_opt_in(true).unwrap());
        assert!(store.get_telemetry_opt_in().unwrap());

        let fb1 = LabelCorrectionFeedback {
            id: Uuid::new_v4(),
            feature: FeatureArea::VisionShield,
            correction: CorrectionKind::FalseLabel,
            machine_label: Some("license_plate".into()),
            user_label: None,
            machine_text: None,
            user_text: None,
            machine_bbox: Some(NormalizedBox {
                x: 0.1,
                y: 0.2,
                w: 0.3,
                h: 0.15,
            }),
            user_bbox: None,
            machine_start_ms: Some(1_000),
            machine_end_ms: Some(3_000),
            user_start_ms: None,
            user_end_ms: None,
            model_version: Some("rtdetrv2-r18-plate".into()),
            machine_confidence: Some(0.74),
            locale: "en-US".into(),
            content_domain: Some("street_vlog".into()),
            created_at_unix: 1_700_000_000,
        };
        let fb2 = LabelCorrectionFeedback {
            id: Uuid::new_v4(),
            feature: FeatureArea::AutoCut,
            correction: CorrectionKind::MissingLabel,
            machine_label: None,
            user_label: Some("silence".into()),
            machine_text: None,
            user_text: None,
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: None,
            machine_end_ms: None,
            user_start_ms: Some(4_000),
            user_end_ms: Some(5_200),
            model_version: Some("silero-vad-v5".into()),
            machine_confidence: None,
            locale: "en-US".into(),
            content_domain: None,
            created_at_unix: 1_700_000_005,
        };

        store.enqueue_label_correction(&fb1).unwrap();
        store
            .lock_conn()
            .unwrap()
            .execute(
                "INSERT INTO label_correction_queue (feature, correction, payload_json) VALUES ('legacy', 'bad', '{broken')",
                [],
            )
            .unwrap();
        store.enqueue_label_correction(&fb2).unwrap();

        let items = store.list_pending_label_corrections(10).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1.feature, FeatureArea::VisionShield);
        assert_eq!(items[1].1.feature, FeatureArea::AutoCut);
        assert_eq!(store.pending_label_correction_count().unwrap(), 2);

        assert_eq!(store.delete_label_correction_ids(&[items[0].0]).unwrap(), 1);
        assert_eq!(store.pending_label_correction_count().unwrap(), 1);

        assert_eq!(store.clear_label_correction_queue().unwrap(), 1);
        assert_eq!(store.pending_label_correction_count().unwrap(), 0);

        assert!(!store.set_telemetry_opt_in(false).unwrap());
        assert!(!store.get_telemetry_opt_in().unwrap());
    }

    #[test]
    fn generic_app_preferences_roundtrip_and_overwrite() {
        let store = SqliteStore::open_in_memory().unwrap();
        assert_eq!(store.get_preference("studio_settings_v1").unwrap(), None);

        store
            .set_preference(
                "studio_settings_v1",
                r#"{"theme":"light","autoSave":false}"#,
            )
            .unwrap();
        assert_eq!(
            store
                .get_preference("studio_settings_v1")
                .unwrap()
                .as_deref(),
            Some(r#"{"theme":"light","autoSave":false}"#)
        );

        store
            .set_preference("studio_settings_v1", r#"{"theme":"dark","autoSave":true}"#)
            .unwrap();
        assert_eq!(
            store
                .get_preference("studio_settings_v1")
                .unwrap()
                .as_deref(),
            Some(r#"{"theme":"dark","autoSave":true}"#)
        );
    }

    #[test]
    fn text_diff_queue_evicts_oldest_rows_beyond_the_cap() {
        let store = SqliteStore::open_in_memory().unwrap();
        let cap = SqliteStore::TEXT_DIFF_QUEUE_CAP;
        let total = cap + 15;
        let diff = |i: usize| EditDiff {
            raw_asr: format!("raw {i}"),
            llm_draft: None,
            user_final: format!("fixed {i}"),
            edit_type: EditType::WordFix,
            audio_clip_ref: None,
            created_at_unix: 1_700_000_000 + i as u64,
        };
        for i in 0..total {
            store.enqueue_text_diff(&diff(i), "en-US", None).unwrap();
        }

        // The queue stays capped and the newest rows survive FIFO eviction.
        assert_eq!(store.pending_telemetry_count().unwrap(), cap);
        let all = store.list_pending_telemetry(cap + 5).unwrap();
        assert_eq!(all.len(), cap);
        assert_eq!(all[0].diff.raw_asr, "raw 15");
        assert_eq!(all[cap - 1].diff.raw_asr, format!("raw {}", total - 1));

        // After a partial drain, further enqueues still respect the cap.
        let ids: Vec<i64> = all[..10].iter().map(|q| q.id).collect();
        store.delete_telemetry_ids(&ids).unwrap();
        for i in 0..25 {
            store.enqueue_text_diff(&diff(i), "en-GB", None).unwrap();
        }
        assert_eq!(store.pending_telemetry_count().unwrap(), cap);
    }

    #[test]
    fn label_correction_queue_evicts_oldest_rows_beyond_the_cap() {
        let store = SqliteStore::open_in_memory().unwrap();
        let cap = SqliteStore::LABEL_CORRECTION_QUEUE_CAP;
        let total = cap + 7;
        use tinycut_core_domain::{CorrectionKind, FeatureArea};
        let feedback = |i: usize| LabelCorrectionFeedback {
            id: Uuid::new_v4(),
            feature: FeatureArea::VisionShield,
            correction: CorrectionKind::FalseLabel,
            machine_label: Some(format!("machine {i}")),
            user_label: None,
            machine_text: None,
            user_text: Some(format!("user {i}")),
            machine_bbox: None,
            user_bbox: None,
            machine_start_ms: None,
            machine_end_ms: None,
            user_start_ms: None,
            user_end_ms: None,
            model_version: None,
            machine_confidence: None,
            locale: "en-US".into(),
            content_domain: None,
            created_at_unix: 1_700_000_000,
        };
        for i in 0..total {
            store.enqueue_label_correction(&feedback(i)).unwrap();
        }

        assert_eq!(store.pending_label_correction_count().unwrap(), cap);
        let all = store.list_pending_label_corrections(cap + 5).unwrap();
        assert_eq!(all.len(), cap);
        assert_eq!(
            all[0].1.user_text.as_deref(),
            Some("user 7"),
            "oldest rows past the cap must be evicted first"
        );
        assert_eq!(
            all[cap - 1].1.user_text.as_deref(),
            Some(format!("user {}", total - 1).as_str())
        );
    }
}
