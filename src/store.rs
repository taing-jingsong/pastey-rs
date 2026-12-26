use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const PREVIEW_CHARS: usize = 200;

// Same tables as Pastey 1.x, so its database opens unchanged.
const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS items (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        hash TEXT UNIQUE NOT NULL,
        type TEXT NOT NULL,
        preview TEXT NOT NULL,
        file_path TEXT,
        created_at INTEGER NOT NULL,
        pinned INTEGER NOT NULL DEFAULT 0
    );
    CREATE INDEX IF NOT EXISTS idx_items_created ON items(pinned DESC, created_at DESC);
    CREATE TABLE IF NOT EXISTS content (
        item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
        full_text TEXT
    );";

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Text,
    Image(PathBuf),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub id: i64,
    pub kind: Kind,
    pub preview: String,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    pub pinned: bool,
}

pub struct Store {
    db: Connection,
    images: PathBuf,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self> {
        let images = dir.join("images");
        fs::create_dir_all(&images)?;
        // Clips are unencrypted, so keep other users of this Mac out.
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;

        let db = Connection::open(dir.join("pastey.db"))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db, images })
    }

    /// Saves a text clip. Copying the same text again moves it to the top.
    pub fn add_text(&mut self, text: &str, now: i64) -> Result<i64> {
        let preview: String = text.chars().take(PREVIEW_CHARS).collect();
        let tx = self.db.transaction()?;
        let id = tx.query_row(
            "INSERT INTO items (hash, type, preview, created_at) VALUES (?, 'text', ?, ?)
             ON CONFLICT(hash) DO UPDATE SET created_at = excluded.created_at
             RETURNING id",
            params![sha256(text.as_bytes()), preview, now],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO content (item_id, full_text) VALUES (?, ?)
             ON CONFLICT(item_id) DO UPDATE SET full_text = excluded.full_text",
            params![id, text],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Saves an image clip. `hash_input` identifies the image; `ext` is its file extension.
    pub fn add_image(
        &mut self,
        data: &[u8],
        ext: &str,
        hash_input: &[u8],
        now: i64,
    ) -> Result<i64> {
        let hash = sha256(hash_input);
        let path = self.images.join(format!("{hash}.{ext}"));
        let known = self
            .db
            .query_row(
                "UPDATE items SET created_at = ? WHERE hash = ? RETURNING id",
                params![now, hash],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = known {
            return Ok(id);
        }

        let path_text = path.to_str().ok_or("image folder path is not UTF-8")?;
        let saved = fs::write(&path, data).map_err(Into::into).and_then(|()| {
            Ok(self.db.query_row(
                "INSERT INTO items (hash, type, preview, file_path, created_at)
                 VALUES (?, 'image', '[image]', ?, ?) RETURNING id",
                params![hash, path_text, now],
                |row| row.get(0),
            )?)
        });
        if saved.is_err() {
            let _ = fs::remove_file(&path);
        }
        saved
    }

    /// Pinned clips first, then newest first. An empty query lists everything.
    pub fn list(&self, query: &str, limit: u32, offset: u32) -> Result<Vec<Clip>> {
        let escaped = query
            .trim()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        // CAST: Pastey 1.x stored some timestamps with a fraction.
        let mut statement = self.db.prepare_cached(
            "SELECT id, type, preview, file_path, CAST(created_at AS INTEGER), pinned
             FROM items LEFT JOIN content ON item_id = id
             WHERE ?1 = '' OR preview LIKE ?2 ESCAPE '\\' OR full_text LIKE ?2 ESCAPE '\\'
             ORDER BY pinned DESC, created_at DESC, id DESC
             LIMIT ?3 OFFSET ?4",
        )?;
        let clips = statement
            .query_map(
                params![escaped, format!("%{escaped}%"), limit, offset],
                read_clip,
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(clips)
    }

    pub fn text(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT full_text FROM content WHERE item_id = ?",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn toggle_pin(&self, id: i64) -> Result<()> {
        self.db
            .execute("UPDATE items SET pinned = 1 - pinned WHERE id = ?", [id])?;
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.delete_where("id = ?", params![id])?;
        Ok(())
    }

    pub fn clear(&self, include_pinned: bool) -> Result<usize> {
        self.delete_where("?1 OR pinned = 0", params![include_pinned])
    }

    /// Deletes unpinned clips created before `cutoff` or beyond the newest `max_items`.
    pub fn prune(&self, max_items: u32, cutoff: i64) -> Result<usize> {
        self.delete_where(
            "pinned = 0 AND (created_at < ?1 OR (created_at, id) <= (
                 SELECT created_at, id FROM items WHERE pinned = 0
                 ORDER BY created_at DESC, id DESC LIMIT 1 OFFSET ?2))",
            params![cutoff, max_items],
        )
    }

    /// Rows go first, then files, so a live row never points at a missing file.
    fn delete_where(&self, condition: &str, params: impl rusqlite::Params) -> Result<usize> {
        let paths: Vec<Option<String>> = self
            .db
            .prepare(&format!(
                "DELETE FROM items WHERE {condition} RETURNING file_path"
            ))?
            .query_map(params, |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for path in paths.iter().flatten().map(Path::new) {
            // Never follow a database path out of our own folder.
            if path.parent() != Some(&self.images) {
                continue;
            }
            match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    eprintln!("could not delete {}: {e}", path.display());
                }
                _ => {}
            }
        }
        Ok(paths.len())
    }
}

fn read_clip(row: &Row) -> rusqlite::Result<Clip> {
    let kind = match row.get::<_, String>(1)?.as_str() {
        "text" => Kind::Text,
        "image" => Kind::Image(row.get::<_, String>(3)?.into()),
        other => {
            let error = format!("unknown clip type {other:?}").into();
            return Err(rusqlite::Error::FromSqlConversionFailure(
                1,
                Type::Text,
                error,
            ));
        }
    };
    Ok(Clip {
        id: row.get(0)?,
        kind,
        preview: row.get(2)?,
        created_at: row.get(4)?,
        pinned: row.get(5)?,
    })
}

fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!("pastey-test-{}-{n}", std::process::id())))
        }
        fn store(&self) -> Store {
            Store::open(&self.0).unwrap()
        }
        fn files(&self) -> usize {
            fs::read_dir(self.0.join("images")).unwrap().count()
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn previews(store: &Store, query: &str) -> Vec<String> {
        store
            .list(query, 100, 0)
            .unwrap()
            .into_iter()
            .map(|c| c.preview)
            .collect()
    }

    #[test]
    fn copying_again_moves_to_top_without_a_duplicate() {
        let temp = Temp::new();
        let mut store = temp.store();
        let first = store.add_text("a", 1).unwrap();
        store.add_text("b", 2).unwrap();
        assert_eq!(store.add_text("a", 3).unwrap(), first);
        assert_eq!(previews(&store, ""), ["a", "b"]);
    }

    #[test]
    fn long_text_survives_and_is_searchable_past_the_preview() {
        let temp = Temp::new();
        let mut store = temp.store();
        let text = format!("{}needle", "é".repeat(300));
        let id = store.add_text(&text, 1).unwrap();
        drop(store);
        let store = temp.store();
        assert_eq!(store.text(id).unwrap(), Some(text));
        assert_eq!(
            store.list("NEEDLE", 10, 0).unwrap()[0]
                .preview
                .chars()
                .count(),
            200
        );
    }

    #[test]
    fn search_treats_wildcards_as_text() {
        let temp = Temp::new();
        let mut store = temp.store();
        for (i, text) in ["50% off", "500 off", "a_b", "axb", r"c:\dir"]
            .iter()
            .enumerate()
        {
            store.add_text(text, i as i64).unwrap();
        }
        assert_eq!(previews(&store, "0%"), ["50% off"]);
        assert_eq!(previews(&store, "a_b"), ["a_b"]);
        assert_eq!(previews(&store, r":\d"), [r"c:\dir"]);
    }

    #[test]
    fn pages_reach_the_whole_history_with_pins_first() {
        let temp = Temp::new();
        let mut store = temp.store();
        let oldest = store.add_text("0", 0).unwrap();
        for i in 1..250 {
            store.add_text(&i.to_string(), i).unwrap();
        }
        store.toggle_pin(oldest).unwrap();
        assert_eq!(store.list("", 100, 0).unwrap()[0].id, oldest);
        assert_eq!(store.list("", 100, 200).unwrap().len(), 50);
    }

    #[test]
    fn image_files_follow_their_rows() {
        let temp = Temp::new();
        let mut store = temp.store();
        let id = store.add_image(b"png", "png", b"png", 1).unwrap();
        assert_eq!(store.add_image(b"png", "png", b"png", 2).unwrap(), id);
        assert_eq!(temp.files(), 1);
        let Kind::Image(path) = store.list("", 1, 0).unwrap().remove(0).kind else {
            panic!()
        };
        assert_eq!(fs::read(path).unwrap(), b"png");
        store.delete(id).unwrap();
        assert_eq!(temp.files(), 0);
    }

    #[test]
    fn never_deletes_files_outside_the_image_folder() {
        let temp = Temp::new();
        let mut store = temp.store();
        let id = store.add_image(b"x", "png", b"x", 1).unwrap();
        let outside = temp.0.join("keep.txt");
        fs::write(&outside, "keep").unwrap();
        store
            .db
            .execute(
                "UPDATE items SET file_path = ?",
                [outside.to_str().unwrap()],
            )
            .unwrap();
        store.delete(id).unwrap();
        assert!(outside.exists());
    }

    #[test]
    fn prune_applies_both_limits_and_spares_pins() {
        let temp = Temp::new();
        let mut store = temp.store();
        let pinned = store.add_text("pinned", 0).unwrap();
        store.toggle_pin(pinned).unwrap();
        for (text, at) in [("old", 1), ("b", 10), ("c", 10), ("d", 10)] {
            store.add_text(text, at).unwrap();
        }
        assert_eq!(store.prune(100, 5).unwrap(), 1);
        assert_eq!(store.prune(3, 5).unwrap(), 0);
        assert_eq!(store.prune(2, 5).unwrap(), 1);
        assert_eq!(previews(&store, ""), ["pinned", "d", "c"]);
    }

    #[test]
    fn clear_keeps_pins_unless_asked() {
        let temp = Temp::new();
        let mut store = temp.store();
        let id = store.add_text("a", 1).unwrap();
        store.add_text("b", 2).unwrap();
        store.toggle_pin(id).unwrap();
        assert_eq!(store.clear(false).unwrap(), 1);
        assert_eq!(store.clear(true).unwrap(), 1);
        assert_eq!(store.text(id).unwrap(), None);
    }

    #[test]
    fn reads_fractional_timestamps_from_version_1() {
        let temp = Temp::new();
        let mut store = temp.store();
        store.add_text("a", 1).unwrap();
        store
            .db
            .execute("UPDATE items SET created_at = 1234.5", [])
            .unwrap();
        assert_eq!(store.list("", 1, 0).unwrap()[0].created_at, 1234);
    }
}
