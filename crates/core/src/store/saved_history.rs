//! The saved history: the newest save of each video by site and video id, kept when the
//! video's library record is removed with its Downloads rows, so a video saved once is still
//! recognized afterwards (the user's request, 2026-11-30).
//!
//! The history is written together with the library (`add_library_item`, and a rename that
//! changes a file's path). Only erasing the video from 保存した動画 itself deletes its entry
//! ([`HistoryOnErase::Forget`]), so nothing in the app can trace it then (R8-7 A).

use rusqlite::{Connection, OptionalExtension, params};

use super::{Store, StoreError};

/// What erasing a saved video ([`Store::erase_library_item`]) does to its saved history entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryOnErase {
    /// Erased from 保存した動画 itself (ごみ箱へ移す, 一覧から外す（ファイルは残す）): the entry
    /// goes too, so nothing in the app can trace the video (R8-7 A).
    Forget,
    /// Erased because its Downloads rows were removed: the entry stays, so the video is
    /// still known as saved and is not downloaded again.
    Keep,
}

/// A video's entry in the saved history: its newest save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedHistoryItem {
    /// The page the video was saved from, when the save recorded one.
    pub url: Option<String>,
    /// The saved file when it was last recorded.
    pub path: String,
    /// Unix seconds of the newest save.
    pub saved_at: i64,
}

impl Store {
    /// The saved history's entry for this site and video id, if the app ever saved it.
    pub fn saved_history_item(
        &self,
        site: &str,
        video_id: &str,
    ) -> Result<Option<SavedHistoryItem>, StoreError> {
        self.conn
            .query_row(
                "SELECT url, path, saved_at FROM saved_history \
                 WHERE site = ?1 AND video_id = ?2",
                params![site, video_id],
                |row| {
                    Ok(SavedHistoryItem {
                        url: row.get(0)?,
                        path: row.get(1)?,
                        saved_at: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(StoreError::from)
    }

    /// Every remembered save under this site and video id, newest first: the library's
    /// records and the history's entry. For ids that several videos share.
    pub fn saves_sharing_id(
        &self,
        site: &str,
        video_id: &str,
    ) -> Result<Vec<SavedHistoryItem>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT url, path, added_at AS saved_at FROM library_items \
             WHERE site = ?1 AND video_id = ?2 \
             UNION ALL \
             SELECT url, path, saved_at FROM saved_history \
             WHERE site = ?1 AND video_id = ?2 \
             ORDER BY saved_at DESC",
        )?;
        let rows = statement.query_map(params![site, video_id], |row| {
            Ok(SavedHistoryItem {
                url: row.get(0)?,
                path: row.get(1)?,
                saved_at: row.get(2)?,
            })
        })?;
        rows.collect::<Result<_, _>>().map_err(StoreError::from)
    }

    /// Whether the app remembers saving this site and video id: a library record (marked
    /// missing or not) or a saved history entry exists.
    pub fn has_saved_record(&self, site: &str, video_id: &str) -> Result<bool, StoreError> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM library_items WHERE site = ?1 AND video_id = ?2) \
                 OR EXISTS(SELECT 1 FROM saved_history WHERE site = ?1 AND video_id = ?2)",
                params![site, video_id],
                |row| row.get(0),
            )
            .map_err(StoreError::from)
    }
}

/// Record a save as the newest of `site` and `video_id`: its url, path and time replace
/// the earlier entry's. An empty `video_id` cannot identify a video and is not recorded.
/// Runs inside the caller's transaction.
pub(super) fn remember_save(
    conn: &Connection,
    site: &str,
    video_id: &str,
    url: Option<&str>,
    path: &str,
    saved_at: i64,
) -> rusqlite::Result<()> {
    if video_id.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO saved_history (site, video_id, url, path, saved_at) \
         VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT (site, video_id) DO UPDATE SET \
             url = excluded.url, path = excluded.path, saved_at = excluded.saved_at",
        params![site, video_id, url, path, saved_at],
    )?;
    Ok(())
}

/// Follow a renamed file: when the entry of `site` and `video_id` held `old_path`, it holds
/// `new_path` now. An entry holding another path is left alone. Runs inside the caller's
/// transaction.
pub(super) fn follow_rename(
    conn: &Connection,
    site: &str,
    video_id: &str,
    old_path: &str,
    new_path: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE saved_history SET path = ?1 \
         WHERE site = ?2 AND video_id = ?3 AND path = ?4",
        params![new_path, site, video_id, old_path],
    )?;
    Ok(())
}
