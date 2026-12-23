//! Transactional SQLite persistence for clipboard history.
//!
//! Hardening goals (audit R-05 / S-02):
//! * every mutex access tolerates poisoning — no `.lock().unwrap()` anywhere;
//! * WAL journal + explicit checkpoint helper for safe storage migration;
//! * `LIKE` search escapes `%`, `_`, `\` and uses `ESCAPE '\'`;
//! * image paths are restricted to `images/<safe_name>` (no absolute paths,
//!   no `..`, no nested components);
//! * a `AppMeta(seeded)` marker prevents demo cards from resurrecting after the
//!   user clears history;
//! * backup merging runs in one transaction and only accepts whitelisted
//!   [`ItemType`] values;
//! * `ocr_status` prevents endless OCR retries on empty images;
//! * orphan image GC is split out (`collect_orphan_image_paths`) so card
//!   deletion never scans the disk while holding the DB lock.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Local, TimeZone};
use regex::{Regex, RegexBuilder};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};
use uuid::Uuid;

use crate::app_policy::normalize_process_name;
use crate::error::CoreResult;
use crate::models::{
    now_iso_string, parse_iso_datetime, AppPolicyFlags, AppPolicyOrigin, AppPolicyRule,
    CategoryFilter, ClipboardItem, CustomTagItem, DbStats, ItemType, OcrStatus, SortMode,
};

const ITEM_COLUMNS: &str =
    "Id, ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, \
     CharCount, Sha256, CustomTag, OcrText, OcrStatus, SourceIcon, IsFavorite, UseCount, UpdatedAt, Note, RichFormat, RichContent";

const ITEM_LIST_COLUMNS: &str =
    "Id, ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, \
     CharCount, Sha256, CustomTag, OcrText, OcrStatus, SourceIcon, IsFavorite, UseCount, UpdatedAt, Note, RichFormat, ''";

const ORPHAN_FILE_MIN_AGE: Duration = Duration::from_secs(15);

/// Result of merging an imported backup package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MergeResult {
    pub tags_added: usize,
    pub items_added: usize,
}

pub struct DatabaseService {
    inner: Mutex<DbInner>,
}

struct DbInner {
    storage_dir: PathBuf,
    db_path: PathBuf,
    conn: Connection,
    fts5_enabled: bool,
}

impl DatabaseService {
    pub fn open(storage_dir: impl AsRef<Path>) -> CoreResult<Self> {
        let inner = open_inner(storage_dir.as_ref())?;
        Ok(Self {
            inner: Mutex::new(inner),
        })
    }

    /// Poison-tolerant lock. A panicking writer must never take the whole app
    /// down (`panic = "abort"` builds turn `unwrap` on a poisoned lock into a
    /// hard crash), so we recover the guard instead.
    fn lock(&self) -> MutexGuard<'_, DbInner> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Test hook: panic while holding the inner lock to prove recovery works.
    #[cfg(test)]
    pub(crate) fn __test_poison_lock(&self) {
        let _guard = self.lock();
        panic!("intentional test panic while holding db lock");
    }

    pub fn switch_storage_directory(&self, new_dir: impl AsRef<Path>) -> CoreResult<()> {
        let mut guard = self.lock();
        // Flush WAL into the main database before abandoning the old handle so
        // no committed rows are lost when the directory is later migrated.
        guard
            .conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        let new_inner = open_inner(new_dir.as_ref())?;
        *guard = new_inner;
        Ok(())
    }

    /// Flush the write-ahead log into the main db file (used before migration).
    pub fn checkpoint_truncate(&self) -> CoreResult<()> {
        let guard = self.lock();
        guard
            .conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    pub fn storage_dir(&self) -> PathBuf {
        self.lock().storage_dir.clone()
    }

    pub fn db_path(&self) -> PathBuf {
        self.lock().db_path.clone()
    }

    /// Returns whether `PRAGMA secure_delete` is enabled on this connection.
    pub fn secure_delete_enabled(&self) -> CoreResult<bool> {
        let guard = self.lock();
        let enabled: i64 = guard
            .conn
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))?;
        Ok(enabled != 0)
    }

    /// Returns whether the SQLite FTS5 `trigram` full-text index is active.
    pub fn is_fts5_enabled(&self) -> bool {
        self.lock().fts5_enabled
    }

    pub fn insert_item(&self, item: &mut ClipboardItem) -> CoreResult<i64> {
        let guard = self.lock();
        if item.created_at.trim().is_empty() {
            item.created_at = now_iso_string();
        }
        if item.updated_at.trim().is_empty() {
            item.updated_at = item.created_at.clone();
        }
        let use_count = item.use_count.max(1);
        item.use_count = use_count;
        let clean_note = sanitize_note(&item.note);
        guard.conn.execute(
            "INSERT INTO ClipboardItems
             (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, CharCount, Sha256, CustomTag, OcrText, OcrStatus, SourceIcon, IsFavorite, UseCount, UpdatedAt, Note, RichFormat, RichContent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            params![
                item.item_type.as_str(),
                item.content,
                item.summary,
                item.source_app,
                item.source_process,
                item.created_at,
                i64::from(item.is_pinned),
                item.char_count,
                item.sha256,
                item.custom_tag,
                item.ocr_text,
                item.ocr_status.as_str(),
                item.source_icon,
                i64::from(item.is_favorite),
                use_count,
                item.updated_at,
                clean_note,
                item.rich_format,
                item.rich_content,
            ],
        )?;
        item.note = clean_note;
        let id = guard.conn.last_insert_rowid();
        item.id = id;
        if item.item_type.is_image() {
            item.full_image_path = resolve_image_path(&guard.storage_dir, &item.content)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        item.full_source_icon_path = resolve_app_icon_path(&guard.storage_dir, &item.source_icon)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(id)
    }

    /// Strongly-typed query entry point (defaults to [`SortMode::UpdatedAtDesc`]).
    pub fn get_items(
        &self,
        search: &str,
        category: &CategoryFilter,
        limit: usize,
    ) -> CoreResult<Vec<ClipboardItem>> {
        self.get_items_sorted(search, category, limit, SortMode::UpdatedAtDesc)
    }

    /// Strongly-typed query entry point with explicit sort order (always keeps pinned items first).
    pub fn get_items_sorted(
        &self,
        search: &str,
        category: &CategoryFilter,
        limit: usize,
        sort_mode: SortMode,
    ) -> CoreResult<Vec<ClipboardItem>> {
        let guard = self.lock();
        let storage = guard.storage_dir.clone();
        let parsed = parse_search_query(search);
        let has_plain_search = !parsed.plain_terms.is_empty();
        let has_post_filter = !parsed.regex_filters.is_empty() || parsed.since_cutoff.is_some();
        let plain_lower: Vec<String> = parsed
            .plain_terms
            .iter()
            .map(|t| t.to_lowercase())
            .collect();

        let mut conditions: Vec<String> = Vec::new();
        let mut bind_vals: Vec<String> = Vec::new();

        for term in &parsed.plain_terms {
            if guard.fts5_enabled && term.chars().count() >= 3 {
                let fts_idx = bind_vals.len() + 1;
                bind_vals.push(fts5_escape_phrase(term));
                conditions.push(format!(
                    "Id IN (SELECT rowid FROM ClipboardItemsFts WHERE ClipboardItemsFts MATCH ?{fts_idx})"
                ));
            } else {
                let idx = bind_vals.len() + 1;
                conditions.push(format!(
                    "(Content LIKE ?{idx} ESCAPE '\\' OR Summary LIKE ?{idx} ESCAPE '\\' \
                     OR SourceApp LIKE ?{idx} ESCAPE '\\' OR CustomTag LIKE ?{idx} ESCAPE '\\' \
                     OR OcrText LIKE ?{idx} ESCAPE '\\' OR Note LIKE ?{idx} ESCAPE '\\')"
                ));
                bind_vals.push(format!("%{}%", escape_like(term)));
            }
        }

        for app in &parsed.app_filters {
            let idx = bind_vals.len() + 1;
            conditions.push(format!(
                "(SourceApp LIKE ?{idx} ESCAPE '\\' OR SourceProcess LIKE ?{idx} ESCAPE '\\')"
            ));
            bind_vals.push(format!("%{}%", escape_like(app)));
        }

        for tag in &parsed.tag_filters {
            let idx = bind_vals.len() + 1;
            conditions.push(format!("CustomTag LIKE ?{idx} ESCAPE '\\'"));
            bind_vals.push(format!("%{}%", escape_like(tag)));
        }

        match category {
            CategoryFilter::All => {}
            CategoryFilter::Favorite => conditions.push("COALESCE(IsFavorite, 0) = 1".to_string()),
            CategoryFilter::Pinned => conditions.push("IsPinned = 1".to_string()),
            CategoryFilter::Text => conditions.push("LOWER(ItemType) = 'text'".to_string()),
            CategoryFilter::Code => conditions.push("LOWER(ItemType) = 'code'".to_string()),
            CategoryFilter::Images => conditions.push("LOWER(ItemType) = 'image'".to_string()),
            CategoryFilter::File => conditions.push("LOWER(ItemType) = 'file'".to_string()),
            CategoryFilter::Custom(tag) => {
                let clean = tag.trim();
                if clean.is_empty() {
                    conditions.push("1 = 0".to_string());
                } else {
                    let idx = bind_vals.len() + 1;
                    conditions.push(format!("LOWER(CustomTag) = LOWER(?{idx})"));
                    bind_vals.push(clean.to_string());
                }
            }
        }

        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conditions.join(" AND "))
        };

        let sql_limit = if has_post_filter {
            limit.saturating_mul(8).max(2000).min(i64::MAX as usize) as i64
        } else {
            limit.min(i64::MAX as usize) as i64
        };
        let order_clause = match sort_mode {
            SortMode::UpdatedAtDesc => {
                "IsPinned DESC, COALESCE(NULLIF(UpdatedAt, ''), CreatedAt) DESC, Id DESC"
            }
            SortMode::CreatedAtDesc => "IsPinned DESC, CreatedAt DESC, Id DESC",
            SortMode::UseCountDesc => {
                "IsPinned DESC, COALESCE(UseCount, 1) DESC, COALESCE(NULLIF(UpdatedAt, ''), CreatedAt) DESC, Id DESC"
            }
        };
        let limit_idx = bind_vals.len() + 1;
        let sql = format!(
            "SELECT {ITEM_LIST_COLUMNS} FROM ClipboardItems {where_clause} \
             ORDER BY {order_clause} LIMIT ?{limit_idx}"
        );

        let mut stmt = guard.conn.prepare(&sql)?;
        let mut params_refs: Vec<&dyn rusqlite::ToSql> = bind_vals
            .iter()
            .map(|s| s as &dyn rusqlite::ToSql)
            .collect();
        params_refs.push(&sql_limit);
        let rows = stmt.query_map(params_refs.as_slice(), |row| read_item_row(row, &storage))?;

        let mut out = Vec::new();
        for r in rows {
            let mut it = r?;
            if let Some(cutoff) = parsed.since_cutoff {
                let Some(dt) = parse_iso_datetime(&it.created_at) else {
                    continue;
                };
                if dt < cutoff {
                    continue;
                }
            }
            if !parsed.regex_filters.is_empty() {
                let all_match = parsed.regex_filters.iter().all(|re| {
                    re.is_match(&it.content)
                        || re.is_match(&it.summary)
                        || re.is_match(&it.ocr_text)
                        || re.is_match(&it.source_app)
                        || re.is_match(&it.custom_tag)
                        || re.is_match(&it.note)
                });
                if !all_match {
                    continue;
                }
            }
            if it.is_image() && !it.ocr_text.trim().is_empty() {
                let ocr_lower = it.ocr_text.to_lowercase();
                let plain_ocr_hit =
                    has_plain_search && plain_lower.iter().any(|t| ocr_lower.contains(t));
                let regex_ocr_hit = parsed
                    .regex_filters
                    .iter()
                    .any(|re| re.is_match(&it.ocr_text));
                if plain_ocr_hit || regex_ocr_hit {
                    it.is_ocr_keyword_matched = true;
                }
            }
            out.push(it);
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Legacy-compatible wrapper that accepts the old string category filter,
    /// including the `tag:<name>` prefix form.
    pub fn get_recent_items(
        &self,
        search: &str,
        category: &str,
        limit: usize,
    ) -> CoreResult<Vec<ClipboardItem>> {
        let filter = CategoryFilter::from_legacy(category);
        self.get_items(search, &filter, limit)
    }

    pub fn get_item_by_id(&self, id: i64) -> CoreResult<Option<ClipboardItem>> {
        let guard = self.lock();
        let storage = guard.storage_dir.clone();
        let mut stmt = guard.conn.prepare(&format!(
            "SELECT {ITEM_COLUMNS} FROM ClipboardItems WHERE Id = ?1 LIMIT 1"
        ))?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(read_item_row(row, &storage)?))
        } else {
            Ok(None)
        }
    }

    /// Batch lookup used to eliminate the per-item N+1 query pattern.
    pub fn get_items_by_ids(&self, ids: &[i64]) -> CoreResult<Vec<ClipboardItem>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let guard = self.lock();
        let storage = guard.storage_dir.clone();
        let placeholders = vec!["?"; ids.len()].join(",");
        let sql = format!("SELECT {ITEM_COLUMNS} FROM ClipboardItems WHERE Id IN ({placeholders})");
        let mut stmt = guard.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(ids.iter()), |row| {
            read_item_row(row, &storage)
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_latest_item_hash(&self) -> Option<String> {
        let guard = self.lock();
        guard
            .conn
            .query_row(
                "SELECT Sha256 FROM ClipboardItems ORDER BY CreatedAt DESC, Id DESC LIMIT 1",
                [],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
    }

    pub fn toggle_pin(&self, id: i64) -> CoreResult<()> {
        let guard = self.lock();
        guard.conn.execute(
            "UPDATE ClipboardItems SET IsPinned = CASE WHEN IsPinned = 1 THEN 0 ELSE 1 END WHERE Id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// Updates the user note for one item (trimmed and bounded to 1000 characters).
    pub fn update_item_note(&self, id: i64, note: &str) -> CoreResult<()> {
        let clean = sanitize_note(note);
        let guard = self.lock();
        guard.conn.execute(
            "UPDATE ClipboardItems SET Note = ?1 WHERE Id = ?2",
            params![clean, id],
        )?;
        Ok(())
    }

    pub fn toggle_favorite(&self, id: i64) -> CoreResult<()> {
        let guard = self.lock();
        guard.conn.execute(
            "UPDATE ClipboardItems SET IsFavorite = CASE WHEN COALESCE(IsFavorite, 0) = 1 THEN 0 ELSE 1 END WHERE Id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// Records a copy/paste reuse of an item by bumping its use counter and recency timestamp.
    pub fn record_item_used(&self, id: i64) -> CoreResult<()> {
        let guard = self.lock();
        let now = now_iso_string();
        guard.conn.execute(
            "UPDATE ClipboardItems SET UseCount = COALESCE(UseCount, 1) + 1, UpdatedAt = ?1 WHERE Id = ?2",
            params![now, id],
        )?;
        Ok(())
    }

    pub fn promote_duplicate_by_hash(
        &self,
        sha256: &str,
        source_app: &str,
        source_process: &str,
    ) -> CoreResult<Option<ClipboardItem>> {
        self.promote_duplicate_with_icon(sha256, source_app, source_process, "")
    }

    pub fn promote_duplicate_with_icon(
        &self,
        sha256: &str,
        source_app: &str,
        source_process: &str,
        source_icon: &str,
    ) -> CoreResult<Option<ClipboardItem>> {
        self.promote_duplicate_with_rich(sha256, source_app, source_process, source_icon, "", "")
    }

    pub fn promote_duplicate_with_rich(
        &self,
        sha256: &str,
        source_app: &str,
        source_process: &str,
        source_icon: &str,
        rich_format: &str,
        rich_content: &str,
    ) -> CoreResult<Option<ClipboardItem>> {
        if sha256.trim().is_empty() {
            return Ok(None);
        }
        let guard = self.lock();
        let storage = guard.storage_dir.clone();
        let found: Option<ClipboardItem> = guard
            .conn
            .query_row(
                &format!(
                    "SELECT {ITEM_COLUMNS} FROM ClipboardItems WHERE Sha256 = ?1 \
                     ORDER BY COALESCE(NULLIF(UpdatedAt, ''), CreatedAt) DESC, Id DESC LIMIT 1"
                ),
                params![sha256],
                |row| read_item_row(row, &storage),
            )
            .optional()?;

        let Some(mut item) = found else {
            return Ok(None);
        };

        let now = now_iso_string();
        let next_app = if source_app.is_empty() {
            item.source_app.clone()
        } else {
            source_app.to_string()
        };
        let next_proc = if source_process.is_empty() {
            item.source_process.clone()
        } else {
            source_process.to_string()
        };
        let next_icon = if source_icon.is_empty() {
            item.source_icon.clone()
        } else {
            source_icon.to_string()
        };
        let upgrade_rich = !rich_format.trim().is_empty() && !rich_content.is_empty();
        let (next_rich_format, next_rich_content) = if upgrade_rich {
            (rich_format.trim().to_string(), rich_content.to_string())
        } else {
            (item.rich_format.clone(), item.rich_content.clone())
        };

        guard.conn.execute(
            "UPDATE ClipboardItems SET UpdatedAt = ?1, UseCount = COALESCE(UseCount, 1) + 1, SourceApp = ?2, SourceProcess = ?3, SourceIcon = ?4, RichFormat = ?5, RichContent = ?6 WHERE Id = ?7",
            params![
                now,
                next_app,
                next_proc,
                next_icon,
                next_rich_format,
                next_rich_content,
                item.id
            ],
        )?;

        item.updated_at = now;
        item.use_count = item.use_count.max(1) + 1;
        item.source_app = next_app;
        item.source_process = next_proc;
        item.source_icon = next_icon;
        item.rich_format = next_rich_format;
        item.rich_content = next_rich_content;
        item.full_source_icon_path = resolve_app_icon_path(&storage, &item.source_icon)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Some(item))
    }

    /// Deletes one item. Disk GC is deliberately not performed here; callers
    /// use [`Self::collect_orphan_image_paths`] from a background task.
    pub fn delete_item(&self, id: i64) -> CoreResult<()> {
        let guard = self.lock();
        guard
            .conn
            .execute("DELETE FROM ClipboardItems WHERE Id = ?1", params![id])?;
        Ok(())
    }

    pub fn clear_all(&self) -> CoreResult<()> {
        let guard = self.lock();
        // Pinned, favorited, and tagged items are protected from a "clear history"
        // action; `seeded` prevents the demo cards from being re-inserted afterwards.
        guard.conn.execute(
            "DELETE FROM ClipboardItems WHERE IsPinned = 0 AND COALESCE(IsFavorite, 0) = 0 AND (CustomTag IS NULL OR CustomTag = '')",
            [],
        )?;
        if guard.fts5_enabled {
            // Rebuild FTS5 after row deletion so tombstoned trigram tokens do not
            // linger inside shadow tables after VACUUM scrubs free pages.
            guard.conn.execute(
                "INSERT INTO ClipboardItemsFts(ClipboardItemsFts) VALUES('rebuild')",
                [],
            )?;
        }
        // SEC-06: scrub free pages and truncate the WAL so deleted plaintext cannot linger on disk.
        guard
            .conn
            .execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }

    pub fn prune_old_items(&self, max_non_protected: i32) -> CoreResult<usize> {
        let guard = self.lock();
        if max_non_protected <= 0 {
            return Ok(0);
        }
        let deleted = guard.conn.execute(
            "DELETE FROM ClipboardItems
             WHERE Id IN (
                 SELECT Id FROM ClipboardItems
                 WHERE IsPinned = 0 AND COALESCE(IsFavorite, 0) = 0 AND (CustomTag IS NULL OR CustomTag = '')
                 ORDER BY CreatedAt DESC, Id DESC
                 LIMIT -1 OFFSET ?1
             )",
            params![max_non_protected],
        )?;
        if deleted > 0 {
            guard
                .conn
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        Ok(deleted)
    }

    /// Removes non-protected items older than `retention_days`.
    ///
    /// Returns `0` when `retention_days <= 0` ("never expire"). Unparseable
    /// `CreatedAt` strings are conservatively skipped rather than deleted.
    pub fn prune_expired_items(&self, retention_days: i32) -> CoreResult<usize> {
        if retention_days <= 0 {
            return Ok(0);
        }
        let cutoff = Local::now() - chrono::Duration::days(i64::from(retention_days));
        let mut guard = self.lock();
        let expired_ids: Vec<i64> = {
            let mut stmt = guard.conn.prepare(
                "SELECT Id, CreatedAt FROM ClipboardItems \
                 WHERE IsPinned = 0 AND COALESCE(IsFavorite, 0) = 0 \
                   AND (CustomTag IS NULL OR CustomTag = '')",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, created_at) = row?;
                if let Some(dt) = parse_iso_datetime(&created_at) {
                    if dt < cutoff {
                        ids.push(id);
                    }
                }
            }
            ids
        };
        if expired_ids.is_empty() {
            return Ok(0);
        }

        let tx = guard.conn.transaction()?;
        let mut total_deleted = 0usize;
        for chunk in expired_ids.chunks(500) {
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!("DELETE FROM ClipboardItems WHERE Id IN ({placeholders})");
            total_deleted += tx.execute(&sql, params_from_iter(chunk.iter()))?;
        }
        tx.commit()?;
        if total_deleted > 0 {
            guard
                .conn
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        Ok(total_deleted)
    }

    /// Returns the estimated storage bytes used by clipboard history (SQLite
    /// tables/indexes via `dbstat` with page-count fallback, plus files in `images/`).
    pub fn history_storage_bytes(&self) -> CoreResult<u64> {
        let (db_bytes, images_bytes) = {
            let guard = self.lock();
            (
                db_history_bytes_on_conn(&guard.conn)?,
                referenced_images_bytes_on_conn(&guard.conn, &guard.storage_dir)?,
            )
        };
        Ok(db_bytes.saturating_add(images_bytes))
    }

    /// Removes the oldest non-protected items until total history storage is at
    /// or below `max_bytes`.
    ///
    /// Returns `0` when `max_bytes == 0` ("unlimited") or already within limit.
    /// Pinned, favorited, and tagged items are never deleted.
    pub fn prune_by_storage_limit(&self, max_bytes: u64) -> CoreResult<usize> {
        if max_bytes == 0 {
            return Ok(0);
        }

        const BATCH_SIZE: i64 = 200;
        const DELETE_CHUNK: usize = 500;

        let mut total_deleted = 0usize;

        loop {
            let (db_bytes, images_bytes, storage_dir) = {
                let guard = self.lock();
                let db_bytes = db_history_bytes_on_conn(&guard.conn)?;
                let images_bytes =
                    referenced_images_bytes_on_conn(&guard.conn, &guard.storage_dir)?;
                (db_bytes, images_bytes, guard.storage_dir.clone())
            };
            let effective_current = db_bytes.saturating_add(images_bytes);
            if effective_current <= max_bytes {
                break;
            }
            let excess = effective_current - max_bytes;

            let candidates: Vec<(i64, ItemType, String, u64)> = {
                let guard = self.lock();
                let mut stmt = guard.conn.prepare(
                    "SELECT Id, ItemType, Content, \
                            LENGTH(CAST(Content AS BLOB)) + COALESCE(LENGTH(CAST(OcrText AS BLOB)), 0) + COALESCE(LENGTH(CAST(RichContent AS BLOB)), 0) \
                     FROM ClipboardItems \
                     WHERE IsPinned = 0 AND COALESCE(IsFavorite, 0) = 0 \
                       AND (CustomTag IS NULL OR CustomTag = '') \
                     ORDER BY CreatedAt ASC, Id ASC \
                     LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![BATCH_SIZE], |r| {
                    let id = r.get::<_, i64>(0)?;
                    let item_type = parse_item_type(&r.get::<_, String>(1)?);
                    let content = r.get::<_, String>(2)?;
                    let text_bytes = r.get::<_, i64>(3)?.max(0) as u64;
                    Ok((id, item_type, content, text_bytes))
                })?;
                let mut out = Vec::new();
                for row in rows {
                    out.push(row?);
                }
                out
            };

            if candidates.is_empty() {
                break;
            }

            let mut to_delete_ids: Vec<i64> = Vec::new();
            let mut freed_est = 0u64;

            for (id, item_type, content, text_bytes) in candidates {
                let row_bytes = if item_type.is_image() {
                    if let Some(path) = resolve_image_path(&storage_dir, &content) {
                        fs::metadata(&path)
                            .ok()
                            .filter(|m| m.is_file())
                            .map(|m| m.len())
                            .unwrap_or(0)
                    } else {
                        0
                    }
                } else {
                    text_bytes
                };
                to_delete_ids.push(id);
                freed_est = freed_est.saturating_add(row_bytes);
                if freed_est >= excess {
                    break;
                }
            }

            let deleted_this_round = {
                let mut guard = self.lock();
                let tx = guard.conn.transaction()?;
                let mut round_deleted = 0usize;
                for chunk in to_delete_ids.chunks(DELETE_CHUNK) {
                    let placeholders = vec!["?"; chunk.len()].join(",");
                    let sql = format!(
                        "DELETE FROM ClipboardItems \
                         WHERE Id IN ({placeholders}) \
                           AND IsPinned = 0 AND COALESCE(IsFavorite, 0) = 0 \
                           AND (CustomTag IS NULL OR CustomTag = '')"
                    );
                    round_deleted += tx.execute(&sql, params_from_iter(chunk.iter()))?;
                }
                tx.commit()?;
                round_deleted
            };

            if deleted_this_round == 0 {
                break;
            }
            total_deleted += deleted_this_round;
        }

        if total_deleted > 0 {
            let guard = self.lock();
            guard
                .conn
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        Ok(total_deleted)
    }

    pub fn count_images_missing_ocr(&self) -> i64 {
        let guard = self.lock();
        guard
            .conn
            .query_row(
                "SELECT COUNT(*) FROM ClipboardItems WHERE ItemType = 'Image' AND OcrStatus = 'Pending'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    pub fn get_images_missing_ocr(&self, limit: usize) -> CoreResult<Vec<ClipboardItem>> {
        let guard = self.lock();
        let storage = guard.storage_dir.clone();
        let mut stmt = guard.conn.prepare(&format!(
            "SELECT {ITEM_COLUMNS} FROM ClipboardItems \
             WHERE ItemType = 'Image' AND OcrStatus = 'Pending' \
             ORDER BY CreatedAt DESC, Id DESC LIMIT ?1"
        ))?;
        let limit_val = limit.min(i64::MAX as usize) as i64;
        let rows = stmt.query_map(params![limit_val], |r| read_item_row(r, &storage))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_pinned_and_tagged_text_items(&self) -> CoreResult<Vec<ClipboardItem>> {
        let guard = self.lock();
        let storage = guard.storage_dir.clone();
        let mut stmt = guard.conn.prepare(&format!(
            "SELECT {ITEM_COLUMNS} FROM ClipboardItems \
             WHERE ItemType != 'Image' AND (IsPinned = 1 OR COALESCE(IsFavorite, 0) = 1 OR (CustomTag IS NOT NULL AND CustomTag != '')) \
             ORDER BY CreatedAt DESC, Id DESC"
        ))?;
        let rows = stmt.query_map([], |r| read_item_row(r, &storage))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Merge imported tags + snippets inside a single transaction. Snippet item
    /// types are validated against the [`ItemType`] whitelist; images are
    /// skipped because their bytes are not part of the backup package.
    pub fn merge_backup_tags_and_items(
        &self,
        tags: &[CustomTagItem],
        snippets: &[ClipboardItem],
    ) -> CoreResult<MergeResult> {
        let mut guard = self.lock();
        let storage_dir = guard.storage_dir.clone();
        let tx = guard.conn.transaction()?;
        let mut result = MergeResult::default();

        for t in tags {
            let name = t.tag_name.trim();
            if name.is_empty() {
                continue;
            }
            let icon = if t.tag_icon.trim().is_empty() {
                "🏷️"
            } else {
                t.tag_icon.trim()
            };
            let created = if t.created_at.trim().is_empty() {
                now_iso_string()
            } else {
                t.created_at.clone()
            };
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO CustomTags (TagName, TagIcon, SortOrder, CreatedAt) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![name, icon, t.sort_order, created],
            )?;
            result.tags_added += inserted;
        }

        for s in snippets {
            if s.content.is_empty() || s.item_type.is_image() {
                continue;
            }
            // Re-parse the on-disk type string as a defense-in-depth whitelist
            // check (deserialization already produced a strong enum).
            if ItemType::from_str(s.item_type.as_str()).is_err() {
                continue;
            }
            if !s.sha256.trim().is_empty() {
                let exists: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM ClipboardItems WHERE Sha256 = ?1 AND Content = ?2",
                    params![s.sha256, s.content],
                    |r| r.get(0),
                )?;
                if exists > 0 {
                    continue;
                }
            }
            let app = if s.source_app.trim().is_empty() {
                "BackupImport"
            } else {
                s.source_app.as_str()
            };
            let created = if s.created_at.trim().is_empty() {
                now_iso_string()
            } else {
                s.created_at.clone()
            };
            let chars = if s.char_count > 0 {
                s.char_count
            } else {
                s.content.chars().count() as i64
            };
            let ocr_status = if s.ocr_text.trim().is_empty() {
                OcrStatus::Pending
            } else {
                OcrStatus::Done
            };
            let safe_icon = if resolve_app_icon_path(&storage_dir, &s.source_icon).is_some() {
                s.source_icon.as_str()
            } else {
                ""
            };
            let clean_note = sanitize_note(&s.note);
            let use_count = s.use_count.max(1);
            let updated_at = if s.updated_at.trim().is_empty() {
                created.clone()
            } else {
                s.updated_at.clone()
            };
            tx.execute(
                "INSERT INTO ClipboardItems
                 (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, CharCount, Sha256, CustomTag, OcrText, OcrStatus, SourceIcon, IsFavorite, UseCount, UpdatedAt, Note, RichFormat, RichContent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                params![
                    s.item_type.as_str(),
                    s.content,
                    s.summary,
                    app,
                    s.source_process,
                    created,
                    i64::from(s.is_pinned),
                    chars,
                    s.sha256,
                    s.custom_tag,
                    s.ocr_text,
                    ocr_status.as_str(),
                    safe_icon,
                    i64::from(s.is_favorite),
                    use_count,
                    updated_at,
                    clean_note,
                    s.rich_format,
                    s.rich_content,
                ],
            )?;
            result.items_added += 1;
        }

        tx.commit()?;
        Ok(result)
    }

    pub fn get_custom_tags(&self) -> CoreResult<Vec<CustomTagItem>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(
            "SELECT Id, TagName, TagIcon, SortOrder, CreatedAt FROM CustomTags ORDER BY SortOrder ASC, Id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(CustomTagItem {
                id: r.get(0)?,
                tag_name: r.get(1)?,
                tag_icon: r
                    .get::<_, Option<String>>(2)?
                    .unwrap_or_else(|| "🏷️".to_string()),
                sort_order: r.get::<_, Option<i32>>(3)?.unwrap_or(0),
                created_at: r
                    .get::<_, Option<String>>(4)?
                    .unwrap_or_else(now_iso_string),
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn add_custom_tag(&self, tag_name: &str, tag_icon: &str) -> CoreResult<bool> {
        let clean = tag_name.trim();
        if clean.is_empty() {
            return Ok(false);
        }
        let icon = if tag_icon.trim().is_empty() {
            "🏷️"
        } else {
            tag_icon.trim()
        };
        let guard = self.lock();
        let existing: i64 = guard.conn.query_row(
            "SELECT COUNT(*) FROM CustomTags WHERE LOWER(TagName) = LOWER(?1)",
            params![clean],
            |r| r.get(0),
        )?;
        if existing > 0 {
            return Ok(false);
        }
        guard.conn.execute(
            "INSERT INTO CustomTags (TagName, TagIcon, SortOrder, CreatedAt) \
             VALUES (?1, ?2, (SELECT COALESCE(MAX(SortOrder), 0) + 1 FROM CustomTags), ?3)",
            params![clean, icon, now_iso_string()],
        )?;
        Ok(true)
    }

    pub fn delete_custom_tag(&self, tag_name: &str) -> CoreResult<()> {
        let clean = tag_name.trim();
        if clean.is_empty() {
            return Ok(());
        }
        let mut guard = self.lock();
        let tx = guard.conn.transaction()?;
        tx.execute(
            "DELETE FROM CustomTags WHERE LOWER(TagName) = LOWER(?1)",
            params![clean],
        )?;
        tx.execute(
            "UPDATE ClipboardItems SET CustomTag = '' WHERE LOWER(CustomTag) = LOWER(?1)",
            params![clean],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn set_item_custom_tag(&self, item_id: i64, tag_name: &str) -> CoreResult<()> {
        let guard = self.lock();
        guard.conn.execute(
            "UPDATE ClipboardItems SET CustomTag = ?1 WHERE Id = ?2",
            params![tag_name.trim(), item_id],
        )?;
        Ok(())
    }

    /// Stores OCR output and records whether the image actually produced text,
    /// so empty screenshots are not retried forever.
    pub fn update_ocr_result(
        &self,
        item_id: i64,
        ocr_text: &str,
        status: OcrStatus,
    ) -> CoreResult<()> {
        let guard = self.lock();
        guard.conn.execute(
            "UPDATE ClipboardItems SET OcrText = ?1, OcrStatus = ?2 WHERE Id = ?3",
            params![ocr_text, status.as_str(), item_id],
        )?;
        Ok(())
    }

    pub fn update_item_ocr_text(&self, item_id: i64, ocr_text: &str) -> CoreResult<()> {
        let status = if ocr_text.trim().is_empty() {
            OcrStatus::Empty
        } else {
            OcrStatus::Done
        };
        self.update_ocr_result(item_id, ocr_text.trim(), status)
    }

    pub fn get_stats(&self) -> DbStats {
        let (db_path, storage_dir, total_count, pinned_count) = {
            let guard = self.lock();
            let (total_count, pinned_count) = guard
                .conn
                .query_row(
                    "SELECT COUNT(*), COALESCE(SUM(CASE WHEN IsPinned = 1 THEN 1 ELSE 0 END), 0) FROM ClipboardItems",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                )
                .unwrap_or((0, 0));
            (
                guard.db_path.clone(),
                guard.storage_dir.clone(),
                total_count,
                pinned_count,
            )
        };

        let db_size_bytes = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
        let (image_count, images_size_bytes) = scan_images_dir(&storage_dir);

        DbStats {
            db_size_bytes,
            total_count,
            pinned_count,
            image_count,
            images_size_bytes,
        }
    }

    /// Returns image files on disk that no item references. Intended to be
    /// called from a debounced background GC task; this function never deletes.
    /// Files newer than a short grace window are skipped so an in-flight write
    /// is not collected before its row is committed.
    pub fn collect_orphan_image_paths(&self) -> CoreResult<Vec<PathBuf>> {
        let (storage_dir, referenced) = {
            let guard = self.lock();
            let storage_dir = guard.storage_dir.clone();
            let mut referenced: HashSet<String> = HashSet::new();
            let mut stmt = guard.conn.prepare(
                "SELECT Content FROM ClipboardItems WHERE LOWER(ItemType) IN ('image', 'png', 'picture')",
            )?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            for rel in rows {
                let rel = rel?;
                if let Some(path) = resolve_image_path(&storage_dir, &rel) {
                    if let Some(name) = path.file_name() {
                        referenced.insert(name.to_string_lossy().to_ascii_lowercase());
                    }
                }
            }
            (storage_dir, referenced)
        };

        let images_dir = storage_dir.join("images");
        if !images_dir.is_dir() {
            return Ok(Vec::new());
        }

        let cutoff = SystemTime::now()
            .checked_sub(ORPHAN_FILE_MIN_AGE)
            .unwrap_or(SystemTime::UNIX_EPOCH);

        let mut orphans = Vec::new();
        if let Ok(entries) = fs::read_dir(&images_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let Some(name) = path.file_name() else {
                    continue;
                };
                let name_str = name.to_string_lossy();
                if !is_managed_image_filename(&name_str) {
                    continue;
                }
                if referenced.contains(&name_str.to_ascii_lowercase()) {
                    continue;
                }
                if let Ok(md) = entry.metadata() {
                    if let Ok(modified) = md.modified() {
                        if modified < cutoff {
                            orphans.push(path);
                        }
                    }
                }
            }
        }
        Ok(orphans)
    }

    /// Re-inserts previously deleted clipboard items in a single transaction,
    /// preserving timestamps, pin/favorite state, tags, OCR metadata and hashes.
    pub fn restore_items(&self, items: &[ClipboardItem]) -> CoreResult<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut guard = self.lock();
        let tx = guard.conn.transaction()?;
        let mut restored = 0usize;
        for item in items {
            let clean_note = sanitize_note(&item.note);
            let use_count = item.use_count.max(1);
            let updated_at = if item.updated_at.trim().is_empty() {
                item.created_at.as_str()
            } else {
                item.updated_at.as_str()
            };
            tx.execute(
                "INSERT INTO ClipboardItems
                 (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned,
                  CharCount, Sha256, CustomTag, OcrText, OcrStatus, SourceIcon, IsFavorite, UseCount, UpdatedAt, Note, RichFormat, RichContent)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
                params![
                    item.item_type.as_str(),
                    item.content,
                    item.summary,
                    item.source_app,
                    item.source_process,
                    item.created_at,
                    item.is_pinned as i32,
                    item.char_count,
                    item.sha256,
                    item.custom_tag,
                    item.ocr_text,
                    item.ocr_status.as_str(),
                    item.source_icon,
                    item.is_favorite as i32,
                    use_count,
                    updated_at,
                    clean_note,
                    item.rich_format,
                    item.rich_content,
                ],
            )?;
            restored += 1;
        }
        tx.commit()?;
        Ok(restored)
    }

    pub fn list_app_policies(&self) -> CoreResult<Vec<AppPolicyRule>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(
            "SELECT ProcessName, DisplayName, Flags, Origin, UpdatedAt \
             FROM AppPolicies ORDER BY ProcessName ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let flags_raw = r.get::<_, i64>(2)?;
            let flags =
                AppPolicyFlags::from_bits_truncate(flags_raw.clamp(0, i64::from(u8::MAX)) as u8);
            let origin_raw = r.get::<_, Option<String>>(3)?.unwrap_or_default();
            Ok(AppPolicyRule {
                process_name: r.get(0)?,
                display_name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                flags,
                origin: AppPolicyOrigin::from_str_lossy(&origin_raw),
                updated_at: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn upsert_app_policy(&self, rule: &AppPolicyRule) -> CoreResult<()> {
        let process_name = normalize_process_name(&rule.process_name);
        if process_name.is_empty() {
            return Ok(());
        }
        let display_name = rule.display_name.trim();
        let flags = i64::from(AppPolicyFlags::from_bits_truncate(rule.flags.bits()).bits());
        let origin = rule.origin.as_str();
        let updated_at = now_iso_string();
        let guard = self.lock();
        guard.conn.execute(
            "INSERT INTO AppPolicies (ProcessName, DisplayName, Flags, Origin, UpdatedAt) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(ProcessName) DO UPDATE SET \
                 DisplayName = excluded.DisplayName, \
                 Flags = excluded.Flags, \
                 Origin = excluded.Origin, \
                 UpdatedAt = excluded.UpdatedAt",
            params![process_name, display_name, flags, origin, updated_at],
        )?;
        Ok(())
    }

    pub fn delete_app_policy(&self, process_name: &str) -> CoreResult<()> {
        let normalized = normalize_process_name(process_name);
        if normalized.is_empty() {
            return Ok(());
        }
        let guard = self.lock();
        guard.conn.execute(
            "DELETE FROM AppPolicies WHERE ProcessName = ?1",
            params![normalized],
        )?;
        Ok(())
    }

    /// Returns deduplicated `(normalized_process_name, display_name)` pairs
    /// discovered from `ClipboardItems`, preferring the most recent non-empty
    /// `SourceApp` for each process.
    pub fn list_known_source_apps(&self) -> CoreResult<Vec<(String, String)>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(
            "SELECT SourceProcess, COALESCE(SourceApp, '') \
             FROM ClipboardItems \
             WHERE SourceProcess IS NOT NULL AND TRIM(SourceProcess) != '' \
             ORDER BY COALESCE(NULLIF(UpdatedAt, ''), CreatedAt) DESC, Id DESC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut apps: BTreeMap<String, String> = BTreeMap::new();
        for row in rows {
            let (raw_proc, raw_app) = row?;
            let proc_name = normalize_process_name(&raw_proc);
            if proc_name.is_empty() {
                continue;
            }
            let display_name = raw_app.trim();
            apps.entry(proc_name)
                .and_modify(|existing| {
                    if existing.is_empty() && !display_name.is_empty() {
                        *existing = display_name.to_string();
                    }
                })
                .or_insert_with(|| display_name.to_string());
        }
        Ok(apps.into_iter().collect())
    }
}

/// Returns `true` only for filenames matching ClipVertex's own image naming
/// convention: lowercase 64-char SHA-256 hex or 32-char UUID hex with an image
/// extension. Prevents orphan GC from deleting user files if a custom storage
/// directory already contains an `images/` folder.
pub fn is_managed_image_filename(name: &str) -> bool {
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    if !matches!(
        ext_lower.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    ) {
        return false;
    }
    if stem.len() != 64 && stem.len() != 32 {
        return false;
    }
    stem.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Default)]
struct ParsedSearchQuery {
    plain_terms: Vec<String>,
    app_filters: Vec<String>,
    tag_filters: Vec<String>,
    regex_filters: Vec<Regex>,
    since_cutoff: Option<DateTime<Local>>,
}

fn parse_days_spec(raw: &str) -> Option<u32> {
    let lower = raw.to_ascii_lowercase();
    if lower == "today" || raw == "今天" {
        return Some(0);
    }
    let num_str = lower.strip_suffix('d').or_else(|| raw.strip_suffix('天'))?;
    let days: u32 = num_str.parse().ok()?;
    (1..=3650).contains(&days).then_some(days)
}

fn cutoff_for_days(days: u32) -> Option<DateTime<Local>> {
    let now = Local::now();
    if days == 0 {
        let naive = now.date_naive().and_hms_opt(0, 0, 0)?;
        Local.from_local_datetime(&naive).earliest()
    } else {
        Some(now - chrono::Duration::days(i64::from(days)))
    }
}

fn parse_search_query(raw: &str) -> ParsedSearchQuery {
    let mut parsed = ParsedSearchQuery::default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return parsed;
    }
    if trimmed.len() >= 3 && trimmed.starts_with('/') && trimmed.ends_with('/') {
        let pattern = &trimmed[1..trimmed.len() - 1];
        if !pattern.is_empty() {
            if let Ok(re) = RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(256 * 1024)
                .build()
            {
                parsed.regex_filters.push(re);
                return parsed;
            }
        }
    }

    for token in trimmed.split_whitespace() {
        if let Some(rest) = token.strip_prefix('@') {
            if rest.is_empty() {
                continue;
            }
            if let Some(days) = parse_days_spec(rest) {
                parsed.since_cutoff = cutoff_for_days(days);
            } else {
                parsed.app_filters.push(rest.to_string());
            }
        } else if let Some(rest) = token.strip_prefix("date:") {
            if let Some(days) = parse_days_spec(rest) {
                parsed.since_cutoff = cutoff_for_days(days);
            } else {
                parsed.plain_terms.push(token.to_string());
            }
        } else if let Some(rest) = token.strip_prefix('#') {
            if !rest.is_empty() {
                parsed.tag_filters.push(rest.to_string());
            }
        } else if token.len() >= 3 && token.starts_with('/') && token.ends_with('/') {
            let pattern = &token[1..token.len() - 1];
            match RegexBuilder::new(pattern)
                .case_insensitive(true)
                .size_limit(256 * 1024)
                .build()
            {
                Ok(re) => parsed.regex_filters.push(re),
                Err(_) => parsed.plain_terms.push(token.to_string()),
            }
        } else {
            parsed.plain_terms.push(token.to_string());
        }
    }
    parsed
}

fn open_inner(storage_dir: &Path) -> CoreResult<DbInner> {
    fs::create_dir_all(storage_dir)?;
    fs::create_dir_all(storage_dir.join("images"))?;
    fs::create_dir_all(storage_dir.join("app-icons"))?;
    let db_path = storage_dir.join("clipboard.db");
    let conn = Connection::open(&db_path)?;
    conn.execute_batch(
        "PRAGMA secure_delete = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 3000;
         PRAGMA cache_size = -2000;

         CREATE TABLE IF NOT EXISTS ClipboardItems (
             Id INTEGER PRIMARY KEY AUTOINCREMENT,
             ItemType TEXT NOT NULL,
             Content TEXT NOT NULL,
             Summary TEXT NOT NULL,
             SourceApp TEXT,
             SourceProcess TEXT,
             CreatedAt TEXT NOT NULL,
             IsPinned INTEGER DEFAULT 0,
             CharCount INTEGER DEFAULT 0,
             Sha256 TEXT,
             CustomTag TEXT DEFAULT '',
             OcrText TEXT DEFAULT '',
             OcrStatus TEXT DEFAULT 'Pending',
             SourceIcon TEXT DEFAULT '',
             IsFavorite INTEGER DEFAULT 0,
             UseCount INTEGER DEFAULT 1,
             UpdatedAt TEXT DEFAULT '',
             Note TEXT DEFAULT '',
             RichFormat TEXT DEFAULT '',
             RichContent TEXT DEFAULT ''
         );

         CREATE TABLE IF NOT EXISTS CustomTags (
             Id INTEGER PRIMARY KEY AUTOINCREMENT,
             TagName TEXT NOT NULL UNIQUE COLLATE NOCASE,
             TagIcon TEXT DEFAULT '🏷️',
             SortOrder INTEGER DEFAULT 0,
             CreatedAt TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS AppMeta (
             Key TEXT PRIMARY KEY,
             Value TEXT NOT NULL
         );

         CREATE TABLE IF NOT EXISTS AppPolicies (
             ProcessName TEXT PRIMARY KEY,
             DisplayName TEXT DEFAULT '',
             Flags       INTEGER NOT NULL DEFAULT 0,
             Origin      TEXT NOT NULL DEFAULT 'user',
             UpdatedAt   TEXT DEFAULT ''
         );

         CREATE INDEX IF NOT EXISTS idx_items_created ON ClipboardItems(CreatedAt DESC);
         CREATE INDEX IF NOT EXISTS idx_items_sha256 ON ClipboardItems(Sha256);
         CREATE INDEX IF NOT EXISTS idx_items_pinned ON ClipboardItems(IsPinned);",
    )?;

    ensure_v3_columns(&conn)?;
    let fts5_enabled = ensure_fts5_index(&conn)?;
    seed_if_needed(&conn)?;

    Ok(DbInner {
        storage_dir: storage_dir.to_path_buf(),
        db_path,
        conn,
        fts5_enabled,
    })
}

fn ensure_v3_columns(conn: &Connection) -> CoreResult<()> {
    let mut has_tag = false;
    let mut has_ocr = false;
    let mut has_ocr_status = false;
    let mut has_source_icon = false;
    let mut has_favorite = false;
    let mut has_use_count = false;
    let mut has_updated_at = false;
    let mut has_note = false;
    let mut has_rich_format = false;
    let mut has_rich_content = false;
    {
        let mut stmt = conn.prepare("PRAGMA table_info(ClipboardItems)")?;
        let cols = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for col in cols {
            let col = col?;
            if col.eq_ignore_ascii_case("CustomTag") {
                has_tag = true;
            } else if col.eq_ignore_ascii_case("OcrText") {
                has_ocr = true;
            } else if col.eq_ignore_ascii_case("OcrStatus") {
                has_ocr_status = true;
            } else if col.eq_ignore_ascii_case("SourceIcon") {
                has_source_icon = true;
            } else if col.eq_ignore_ascii_case("IsFavorite") {
                has_favorite = true;
            } else if col.eq_ignore_ascii_case("UseCount") {
                has_use_count = true;
            } else if col.eq_ignore_ascii_case("UpdatedAt") {
                has_updated_at = true;
            } else if col.eq_ignore_ascii_case("Note") {
                has_note = true;
            } else if col.eq_ignore_ascii_case("RichFormat") {
                has_rich_format = true;
            } else if col.eq_ignore_ascii_case("RichContent") {
                has_rich_content = true;
            }
        }
    }
    if !has_tag {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN CustomTag TEXT DEFAULT ''",
            [],
        )?;
    }
    if !has_ocr {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN OcrText TEXT DEFAULT ''",
            [],
        )?;
    }
    if !has_ocr_status {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN OcrStatus TEXT DEFAULT 'Pending'",
            [],
        )?;
        // Backfill: rows that already carry OCR text should not be re-processed.
        conn.execute(
            "UPDATE ClipboardItems SET OcrStatus = CASE \
                 WHEN OcrText IS NOT NULL AND OcrText != '' THEN 'Done' \
                 ELSE 'Pending' END",
            [],
        )?;
    }
    if !has_source_icon {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN SourceIcon TEXT DEFAULT ''",
            [],
        )?;
    }
    if !has_favorite {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN IsFavorite INTEGER DEFAULT 0",
            [],
        )?;
    }
    if !has_use_count {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN UseCount INTEGER DEFAULT 1",
            [],
        )?;
    }
    if !has_updated_at {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN UpdatedAt TEXT DEFAULT ''",
            [],
        )?;
        conn.execute(
            "UPDATE ClipboardItems SET UpdatedAt = CreatedAt WHERE UpdatedAt IS NULL OR UpdatedAt = ''",
            [],
        )?;
    }
    if !has_note {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN Note TEXT DEFAULT ''",
            [],
        )?;
    }
    if !has_rich_format {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN RichFormat TEXT DEFAULT ''",
            [],
        )?;
    }
    if !has_rich_content {
        conn.execute(
            "ALTER TABLE ClipboardItems ADD COLUMN RichContent TEXT DEFAULT ''",
            [],
        )?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_items_custom_tag ON ClipboardItems(CustomTag)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_items_favorite ON ClipboardItems(IsFavorite)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_items_updated ON ClipboardItems(UpdatedAt DESC)",
        [],
    )?;
    Ok(())
}

fn ensure_fts5_index(conn: &Connection) -> CoreResult<bool> {
    let needs_v2_rebuild = meta_get(conn, "fts5_v2")?.as_deref() != Some("1");
    if needs_v2_rebuild {
        let _ = conn.execute_batch(
            "DROP TRIGGER IF EXISTS trg_items_fts_ai;
             DROP TRIGGER IF EXISTS trg_items_fts_ad;
             DROP TRIGGER IF EXISTS trg_items_fts_au;
             DROP TABLE IF EXISTS ClipboardItemsFts;",
        );
    }

    let create_sql = "CREATE VIRTUAL TABLE IF NOT EXISTS ClipboardItemsFts USING fts5(
        Content, Summary, SourceApp, OcrText, CustomTag, Note,
        content='ClipboardItems',
        content_rowid='Id',
        tokenize='trigram'
    );";
    if conn.execute_batch(create_sql).is_err() {
        return Ok(false);
    }

    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS trg_items_fts_ai AFTER INSERT ON ClipboardItems BEGIN
             INSERT INTO ClipboardItemsFts(rowid, Content, Summary, SourceApp, OcrText, CustomTag, Note)
             VALUES (new.Id, new.Content, new.Summary, new.SourceApp, new.OcrText, new.CustomTag, new.Note);
         END;

         CREATE TRIGGER IF NOT EXISTS trg_items_fts_ad AFTER DELETE ON ClipboardItems BEGIN
             INSERT INTO ClipboardItemsFts(ClipboardItemsFts, rowid, Content, Summary, SourceApp, OcrText, CustomTag, Note)
             VALUES ('delete', old.Id, old.Content, old.Summary, old.SourceApp, old.OcrText, old.CustomTag, old.Note);
         END;

         CREATE TRIGGER IF NOT EXISTS trg_items_fts_au AFTER UPDATE OF Content, Summary, SourceApp, OcrText, CustomTag, Note ON ClipboardItems BEGIN
             INSERT INTO ClipboardItemsFts(ClipboardItemsFts, rowid, Content, Summary, SourceApp, OcrText, CustomTag, Note)
             VALUES ('delete', old.Id, old.Content, old.Summary, old.SourceApp, old.OcrText, old.CustomTag, old.Note);
             INSERT INTO ClipboardItemsFts(rowid, Content, Summary, SourceApp, OcrText, CustomTag, Note)
             VALUES (new.Id, new.Content, new.Summary, new.SourceApp, new.OcrText, new.CustomTag, new.Note);
         END;",
    )?;

    if needs_v2_rebuild {
        conn.execute(
            "INSERT INTO ClipboardItemsFts(ClipboardItemsFts) VALUES('rebuild')",
            [],
        )?;
        meta_set(conn, "fts5_v1", "1")?;
        meta_set(conn, "fts5_v2", "1")?;
    }
    Ok(true)
}

fn meta_get(conn: &Connection, key: &str) -> CoreResult<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT Value FROM AppMeta WHERE Key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
}

fn meta_set(conn: &Connection, key: &str, value: &str) -> CoreResult<()> {
    conn.execute(
        "INSERT INTO AppMeta (Key, Value) VALUES (?1, ?2) \
         ON CONFLICT(Key) DO UPDATE SET Value = excluded.Value",
        params![key, value],
    )?;
    Ok(())
}

/// Seed demo cards only on the very first launch. Once `seeded = 1` is stored
/// the flag persists even after the user clears history, so demos never return.
fn seed_if_needed(conn: &Connection) -> CoreResult<()> {
    let already_seeded = meta_get(conn, "seeded")?.as_deref() == Some("1");
    if !already_seeded {
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM ClipboardItems", [], |r| r.get(0))?;
        if count == 0 {
            insert_seed_items(conn)?;
        }
        meta_set(conn, "seeded", "1")?;
    }
    Ok(())
}

fn insert_seed_items(conn: &Connection) -> CoreResult<()> {
    let now = now_iso_string();
    let seeds = [
        (
            ItemType::Code,
            "{\n  \"app\": \"ClipVertex\",\n  \"version\": \"0.1.0\",\n  \"engine\": \"Rust + Direct2D\"\n}",
            "[代码] JSON Config",
            "VS Code",
            "Code.exe",
        ),
        (
            ItemType::Text,
            "欢迎使用 ClipVertex 纯 Rust 原生版：极速启动、零运行时依赖；核心剪贴板功能 100% 本地离线，默认每日检查 GitHub 更新（可在设置中关闭）。",
            "欢迎使用 ClipVertex 纯 Rust 原生版",
            "ClipVertex",
            "ClipVertex.exe",
        ),
    ];
    for (item_type, content, summary, app, proc_name) in seeds {
        conn.execute(
            "INSERT INTO ClipboardItems
             (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, CharCount, Sha256, CustomTag, OcrText, OcrStatus)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, '', '', 'Pending')",
            params![
                item_type.as_str(),
                content,
                summary,
                app,
                proc_name,
                now,
                content.chars().count() as i64,
                Uuid::new_v4().simple().to_string(),
            ],
        )?;
    }
    Ok(())
}

fn scan_images_dir(storage_dir: &Path) -> (i64, u64) {
    let mut image_count = 0i64;
    let mut images_size_bytes = 0u64;
    if let Ok(entries) = fs::read_dir(storage_dir.join("images")) {
        for e in entries.flatten() {
            if let Ok(md) = e.metadata() {
                if md.is_file() {
                    image_count += 1;
                    images_size_bytes = images_size_bytes.saturating_add(md.len());
                }
            }
        }
    }
    (image_count, images_size_bytes)
}

fn referenced_images_bytes_on_conn(conn: &Connection, storage_dir: &Path) -> CoreResult<u64> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT Content FROM ClipboardItems \
         WHERE LOWER(ItemType) IN ('image', 'png', 'picture') AND Content != ''",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    let mut total = 0u64;
    for row in rows {
        let content = row?;
        if let Some(path) = resolve_image_path(storage_dir, &content) {
            if let Ok(md) = fs::metadata(&path) {
                if md.is_file() {
                    total = total.saturating_add(md.len());
                }
            }
        }
    }
    Ok(total)
}

fn db_history_bytes_on_conn(conn: &Connection) -> CoreResult<u64> {
    let dbstat_res = conn.query_row(
        "SELECT COALESCE(SUM(pgsize), 0) FROM dbstat \
         WHERE name = 'ClipboardItems' OR name LIKE 'idx_items_%' OR name LIKE 'ClipboardItemsFts%'",
        [],
        |r| r.get::<_, i64>(0),
    );
    if let Ok(bytes) = dbstat_res {
        return Ok(bytes.max(0) as u64);
    }

    let page_count = conn
        .query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0))?
        .max(0) as u64;
    let freelist_count = conn
        .query_row("PRAGMA freelist_count", [], |r| r.get::<_, i64>(0))?
        .max(0) as u64;
    let page_size = conn
        .query_row("PRAGMA page_size", [], |r| r.get::<_, i64>(0))?
        .max(0) as u64;
    Ok(page_count
        .saturating_sub(freelist_count)
        .saturating_mul(page_size))
}

fn sanitize_note(raw: &str) -> String {
    raw.trim().chars().take(1000).collect()
}

fn escape_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn fts5_escape_phrase(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn resolve_storage_subfile(storage_dir: &Path, folder: &str, content: &str) -> Option<PathBuf> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    if Path::new(trimmed).is_absolute() {
        return None;
    }
    let normalized = trimmed.replace('\\', "/");
    let mut parts = normalized.split('/');
    let first = parts.next()?;
    if !first.eq_ignore_ascii_case(folder) {
        return None;
    }
    let name = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if name.is_empty() || name == "." || name == ".." || name.contains(':') {
        return None;
    }
    if name.contains('\\') || name.contains('/') {
        return None;
    }
    Some(storage_dir.join(folder).join(name))
}

/// Restricts an image reference to exactly `images/<safe filename>`. Accepts
/// both Windows and POSIX separators for backward compatibility but rejects
/// absolute paths, `..`, drive prefixes and nested directories.
pub fn resolve_image_path(storage_dir: &Path, content: &str) -> Option<PathBuf> {
    resolve_storage_subfile(storage_dir, "images", content)
}

/// Restricts a source app icon reference to exactly `app-icons/<safe filename>`.
pub fn resolve_app_icon_path(storage_dir: &Path, content: &str) -> Option<PathBuf> {
    resolve_storage_subfile(storage_dir, "app-icons", content)
}

fn parse_item_type(raw: &str) -> ItemType {
    ItemType::from_str(raw).unwrap_or_default()
}

fn parse_ocr_status(raw: &str) -> OcrStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "done" => OcrStatus::Done,
        "empty" => OcrStatus::Empty,
        "failed" => OcrStatus::Failed,
        _ => OcrStatus::Pending,
    }
}

fn read_item_row(r: &Row<'_>, storage_dir: &Path) -> rusqlite::Result<ClipboardItem> {
    let item_type = parse_item_type(&r.get::<_, String>(1)?);
    let content: String = r.get(2)?;
    let full_image_path = if item_type.is_image() {
        resolve_image_path(storage_dir, &content)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let created_at: String = r.get(6)?;
    let source_icon = r.get::<_, Option<String>>(13)?.unwrap_or_default();
    let full_source_icon_path = resolve_app_icon_path(storage_dir, &source_icon)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let updated_at_raw = r.get::<_, Option<String>>(16)?.unwrap_or_default();
    let updated_at = if updated_at_raw.trim().is_empty() {
        created_at.clone()
    } else {
        updated_at_raw
    };
    let use_count = r.get::<_, Option<i64>>(15)?.unwrap_or(1).max(1);
    Ok(ClipboardItem {
        id: r.get(0)?,
        item_type,
        content,
        summary: r.get(3)?,
        source_app: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        source_process: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
        source_icon,
        created_at,
        is_pinned: r.get::<_, Option<i64>>(7)?.unwrap_or(0) == 1,
        is_favorite: r.get::<_, Option<i64>>(14)?.unwrap_or(0) == 1,
        char_count: r.get::<_, Option<i64>>(8)?.unwrap_or(0),
        sha256: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
        custom_tag: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
        ocr_text: r.get::<_, Option<String>>(11)?.unwrap_or_default(),
        ocr_status: parse_ocr_status(&r.get::<_, Option<String>>(12)?.unwrap_or_default()),
        use_count,
        updated_at,
        note: r.get::<_, Option<String>>(17)?.unwrap_or_default(),
        rich_format: r.get::<_, Option<String>>(18)?.unwrap_or_default(),
        rich_content: r.get::<_, Option<String>>(19)?.unwrap_or_default(),
        full_image_path,
        full_source_icon_path,
        is_ocr_keyword_matched: false,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "domain_db_{tag}_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn uses_wal_journal_mode() {
        let dir = temp_dir("wal");
        let db = DatabaseService::open(&dir).expect("open");
        {
            let guard = db.lock();
            let mode: String = guard
                .conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .expect("journal_mode");
            assert_eq!(mode.to_ascii_lowercase(), "wal");
            let secure_delete: i64 = guard
                .conn
                .query_row("PRAGMA secure_delete", [], |r| r.get(0))
                .expect("secure_delete");
            assert_eq!(secure_delete, 1);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poisoned_lock_is_recovered() {
        let dir = temp_dir("poison");
        let db = DatabaseService::open(&dir).expect("open");
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.__test_poison_lock()));
        assert!(result.is_err(), "test hook should panic while holding lock");

        let mut item = ClipboardItem {
            item_type: ItemType::Text,
            content: "after poison".to_string(),
            summary: "after poison".to_string(),
            ..Default::default()
        };
        db.insert_item(&mut item)
            .expect("insert must work after lock poisoning");
        assert!(item.id > 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn opens_legacy_v39_database_without_new_columns() {
        let dir = temp_dir("v39");
        {
            let conn = Connection::open(dir.join("clipboard.db")).expect("legacy db");
            conn.execute_batch(
                "CREATE TABLE ClipboardItems (
                     Id INTEGER PRIMARY KEY AUTOINCREMENT,
                     ItemType TEXT NOT NULL,
                     Content TEXT NOT NULL,
                     Summary TEXT NOT NULL,
                     SourceApp TEXT,
                     SourceProcess TEXT,
                     CreatedAt TEXT NOT NULL,
                     IsPinned INTEGER DEFAULT 0,
                     CharCount INTEGER DEFAULT 0,
                     Sha256 TEXT
                 );",
            )
            .expect("legacy schema");
            conn.execute(
                "INSERT INTO ClipboardItems (ItemType, Content, Summary, SourceApp, SourceProcess, CreatedAt, IsPinned, CharCount, Sha256)
                 VALUES ('Text', 'legacy row', 'legacy', 'Old', 'Old.exe', '2023-01-01T00:00:00+00:00', 0, 10, 'h')",
                [],
            )
            .expect("legacy row");
        }

        let db = DatabaseService::open(&dir).expect("open legacy db");
        let items = db.get_recent_items("", "all", 10).expect("query");
        assert_eq!(items.len(), 1, "existing rows must not be re-seeded");
        assert_eq!(items[0].item_type, ItemType::Text);
        assert_eq!(items[0].ocr_status, OcrStatus::Pending);
        assert_eq!(items[0].custom_tag, "");
        let _ = fs::remove_dir_all(&dir);
    }
}
