use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rusqlite::types::Type;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, Transaction, params};
use sha2::{Digest, Sha256};

use crate::clipboard::{Copied, FORMATS, IMAGE_TYPES};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const PREVIEW_CHARS: usize = 200;
const VERSION: i32 = 2;
/// Marks an exported file as ours.
const EXPORT_ID: i32 = i32::from_be_bytes(*b"PSTY");

/// The tables of Pastey 1.x, which has version 0.
const VERSION_0: &str = "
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

/// `content.full_text` holds everything searchable: the text itself, the paths of copied files, or
/// the words in an image. An image without a `content` row has not been read yet.
const TO_VERSION_2: &str = "
    -- 1.x stored timestamps with a fraction.
    UPDATE items SET created_at = CAST(created_at AS INTEGER);
    UPDATE items SET preview = 'Image' WHERE type = 'image';
    INSERT OR REPLACE INTO content (item_id, full_text)
        SELECT id, preview FROM items LEFT JOIN content ON item_id = id
        WHERE type = 'text' AND full_text IS NULL;

    -- Bundle ID of the app it was copied from.
    ALTER TABLE items ADD COLUMN app TEXT;
    -- The same text with its formatting, by pasteboard type.
    CREATE TABLE formats (
        item_id INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
        type TEXT NOT NULL,
        data BLOB NOT NULL,
        PRIMARY KEY (item_id, type)
    );

    CREATE VIRTUAL TABLE search USING fts5(
        full_text, content = 'content', content_rowid = 'item_id', tokenize = 'trigram'
    );
    CREATE TRIGGER search_insert AFTER INSERT ON content BEGIN
        INSERT INTO search (rowid, full_text) VALUES (new.item_id, new.full_text);
    END;
    CREATE TRIGGER search_delete AFTER DELETE ON content BEGIN
        INSERT INTO search (search, rowid, full_text)
        VALUES ('delete', old.item_id, old.full_text);
    END;
    INSERT INTO search (search) VALUES ('rebuild');
    PRAGMA user_version = 2;";

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Text,
    Image(PathBuf),
    Files,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub id: i64,
    pub kind: Kind,
    pub preview: String,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    pub pinned: bool,
    /// Bundle ID of the app it was copied from, if known.
    pub app: Option<String>,
}

/// What to list. The default lists everything.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub query: String,
    /// "text", "image" or "files".
    pub kind: Option<&'static str>,
    pub app: Option<String>,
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

        let mut db = Connection::open(dir.join("pastey.db"))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        upgrade(&mut db, &dir.join("pastey-1.x-backup.db"))?;
        Ok(Self { db, images })
    }

    /// The folder given to `open`.
    pub fn dir(&self) -> &Path {
        self.images.parent().expect("always a subfolder")
    }

    /// Saves what was copied. Copying the same thing again moves it to the top.
    pub fn add(&mut self, copied: &Copied, app: Option<&str>, now: i64) -> Result<i64> {
        match copied {
            Copied::Text { text, formats } => {
                self.add_content("text", text.as_bytes(), text, text, formats, app, now)
            }
            Copied::Files(paths) => {
                let joined = paths.join("\n");
                let names: Vec<_> = paths
                    .iter()
                    .map(|p| p.rsplit('/').next().unwrap_or(p))
                    .collect();
                // The prefix keeps files apart from the same paths copied as text.
                let identity = format!("files\0{joined}");
                self.add_content(
                    "files",
                    identity.as_bytes(),
                    &names.join(", "),
                    &joined,
                    &[],
                    app,
                    now,
                )
            }
            Copied::Image {
                data,
                ext,
                hash_input,
            } => self.add_image(data, ext, hash_input, app, now),
        }
    }

    #[allow(clippy::too_many_arguments)] // one caller, right above
    fn add_content(
        &mut self,
        kind: &str,
        identity: &[u8],
        preview: &str,
        full_text: &str,
        formats: &[(String, Vec<u8>)],
        app: Option<&str>,
        now: i64,
    ) -> Result<i64> {
        let tx = self.db.transaction()?;
        let id: i64 = tx.query_row(
            "INSERT INTO items (hash, type, preview, created_at, app) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(hash) DO UPDATE SET created_at = excluded.created_at, app = excluded.app
             RETURNING id",
            params![sha256(identity), kind, shorten(preview), now, app],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO content (item_id, full_text) VALUES (?, ?) ON CONFLICT DO NOTHING",
            params![id, full_text],
        )?;
        // The same text may now be formatted differently: the latest copy wins.
        tx.execute("DELETE FROM formats WHERE item_id = ?", [id])?;
        for (kind, data) in formats {
            tx.execute(
                "INSERT INTO formats VALUES (?, ?, ?)",
                params![id, kind, data],
            )?;
        }
        tx.commit()?;
        Ok(id)
    }

    fn add_image(
        &mut self,
        data: &[u8],
        ext: &str,
        hash_input: &[u8],
        app: Option<&str>,
        now: i64,
    ) -> Result<i64> {
        let hash = sha256(hash_input);
        let known = self
            .db
            .query_row(
                "UPDATE items SET created_at = ?, app = ? WHERE hash = ? RETURNING id",
                params![now, app, hash],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = known {
            return Ok(id);
        }

        let path = self.images.join(format!("{hash}.{ext}"));
        let path_text = path.to_str().ok_or("image folder path is not UTF-8")?;
        let saved = fs::write(&path, data).map_err(Into::into).and_then(|()| {
            Ok(self.db.query_row(
                "INSERT INTO items (hash, type, preview, file_path, created_at, app)
                 VALUES (?, 'image', 'Image', ?, ?, ?) RETURNING id",
                params![hash, path_text, now, app],
                |row| row.get(0),
            )?)
        });
        if saved.is_err() {
            let _ = fs::remove_file(&path);
        }
        saved
    }

    /// Pinned clips first, then newest first.
    pub fn list(&self, filter: &Filter, limit: u32, offset: u32) -> Result<Vec<Clip>> {
        let query = filter.query.trim();
        let (matches, pattern) = match query.chars().count() {
            0 => ("?1 = ''", String::new()),
            // The index only knows sequences of three characters.
            1..3 => {
                let q = query
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                ("full_text LIKE ?1 ESCAPE '\\'", format!("%{q}%"))
            }
            _ => (
                "id IN (SELECT rowid FROM search WHERE search MATCH ?1)",
                format!("\"{}\"", query.replace('"', "\"\"")),
            ),
        };
        let clips = self
            .db
            .prepare_cached(&format!(
                "SELECT id, type, preview, file_path, created_at, pinned, app
                 FROM items LEFT JOIN content ON item_id = id
                 WHERE {matches} AND (?2 IS NULL OR type = ?2) AND (?3 IS NULL OR app = ?3)
                 ORDER BY pinned DESC, created_at DESC, id DESC
                 LIMIT ?4 OFFSET ?5"
            ))?
            .query_map(
                params![pattern, filter.kind, filter.app, limit, offset],
                read_clip,
            )?
            .collect::<rusqlite::Result<_>>()?;
        Ok(clips)
    }

    /// Bundle IDs of the apps clips came from, most used first.
    pub fn apps(&self) -> Result<Vec<String>> {
        Ok(self
            .db
            .prepare(
                "SELECT app FROM items WHERE app IS NOT NULL
                 GROUP BY app ORDER BY count(*) DESC, app LIMIT 20",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The whole text, the file paths (one per line), or the words found in an image.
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

    pub fn formats(&self, id: i64) -> Result<Vec<(String, Vec<u8>)>> {
        read_formats(&self.db, id)
    }

    /// Images whose words have not been read yet, newest first.
    pub fn unread_images(&self) -> Result<Vec<(i64, PathBuf)>> {
        Ok(self
            .db
            .prepare(
                "SELECT id, file_path FROM items LEFT JOIN content ON item_id = id
                 WHERE type = 'image' AND item_id IS NULL ORDER BY created_at DESC",
            )?
            .query_map([], |row| {
                Ok((row.get(0)?, PathBuf::from(row.get::<_, String>(1)?)))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Makes an image searchable by the words in it. Does nothing if it was deleted meanwhile.
    pub fn set_image_text(&mut self, id: i64, text: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        let first_words = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !first_words.is_empty() {
            tx.execute(
                "UPDATE items SET preview = ? WHERE id = ?",
                params![shorten(&first_words), id],
            )?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO content SELECT id, ?2 FROM items WHERE id = ?1",
            params![id, text],
        )?;
        tx.commit()?;
        Ok(())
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

    pub fn count(&self) -> Result<u32> {
        Ok(self
            .db
            .query_row("SELECT count(*) FROM items", [], |row| row.get(0))?)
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

    /// Writes the whole history, images included, to one file that `import` reads.
    pub fn export(&self, file: &Path) -> Result<()> {
        // Built next to the target, so a failure never leaves half a file under its name.
        let mut part = file.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        let _ = fs::remove_file(&part);
        let result = self
            .export_to(&part)
            .and_then(|()| Ok(fs::rename(&part, file)?));
        if result.is_err() {
            let _ = fs::remove_file(&part);
        }
        result
    }

    fn export_to(&self, part: &Path) -> Result<()> {
        // Private from the start: SQLite fills the empty file and keeps its permissions.
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(part)?;
        self.db.execute(
            "VACUUM INTO ?",
            [part.to_str().ok_or("the path is not UTF-8")?],
        )?;

        let mut out = Connection::open(part)?;
        let tx = out.transaction()?;
        // The search index is rebuilt on import.
        tx.execute_batch(
            "DROP TRIGGER search_insert; DROP TRIGGER search_delete; DROP TABLE search;
             CREATE TABLE images (item_id INTEGER PRIMARY KEY, ext TEXT NOT NULL, data BLOB NOT NULL);",
        )?;
        for (id, path) in image_paths(&tx)? {
            match fs::read(&path) {
                Ok(data) => {
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or_default();
                    tx.execute(
                        "INSERT INTO images VALUES (?, ?, ?)",
                        params![id, ext, data],
                    )?;
                }
                // Its picture is already gone from this Mac: nothing to export.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    tx.execute("DELETE FROM items WHERE id = ?", [id])?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        tx.execute_batch("UPDATE items SET file_path = NULL")?;
        tx.pragma_update(None, "application_id", EXPORT_ID)?;
        tx.commit()?;
        out.execute_batch("VACUUM")?;
        out.close().map_err(|(_, e)| e)?;
        Ok(())
    }

    /// Adds the clips of an exported file that are not here yet. All or nothing.
    pub fn import(&mut self, file: &Path) -> Result<()> {
        let source = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let pragma = |name: &str| source.pragma_query_value(None, name, |row| row.get::<_, i32>(0));
        if pragma("application_id").ok() != Some(EXPORT_ID) {
            return Err("This is not a Pastey export.".into());
        }
        if pragma("user_version")? != VERSION {
            return Err("This export was made by a different version of Pastey.".into());
        }

        let mut written = vec![];
        let tx = self.db.transaction()?;
        let result = import_items(&source, &tx, &self.images, &mut written);
        let result = result.and_then(|()| Ok(tx.commit()?));
        if result.is_err() {
            for path in written {
                let _ = fs::remove_file(path);
            }
        }
        result
    }
}

/// The file may come from anywhere, so nothing in it is used as a path or type unchecked.
fn import_items(
    source: &Connection,
    tx: &Transaction,
    images: &Path,
    written: &mut Vec<PathBuf>,
) -> Result<()> {
    let known: HashSet<String> = tx
        .prepare("SELECT hash FROM items")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut items = source.prepare(
        "SELECT id, hash, type, preview, created_at, pinned, app, full_text
         FROM items LEFT JOIN content ON item_id = id",
    )?;
    let mut rows = items.query([])?;
    while let Some(row) = rows.next()? {
        let (old_id, hash): (i64, String) = (row.get(0)?, row.get(1)?);
        let (kind, pinned): (String, bool) = (row.get(2)?, row.get(5)?);
        if known.contains(&hash) {
            if pinned {
                tx.execute("UPDATE items SET pinned = 1 WHERE hash = ?", [&hash])?;
            }
            continue;
        }
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("The export is damaged.".into());
        }

        let path = match kind.as_str() {
            "text" | "files" => None,
            "image" => {
                let (ext, data): (String, Vec<u8>) = source.query_row(
                    "SELECT ext, data FROM images WHERE item_id = ?",
                    [old_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if !IMAGE_TYPES.iter().any(|(_, known)| *known == ext) {
                    return Err("The export is damaged.".into());
                }
                let path = images.join(format!("{hash}.{ext}"));
                written.push(path.clone());
                fs::write(&path, data)?;
                Some(
                    path.to_str()
                        .ok_or("image folder path is not UTF-8")?
                        .to_owned(),
                )
            }
            _ => return Err("The export is damaged.".into()),
        };
        let id: i64 = tx.query_row(
            "INSERT INTO items (hash, type, preview, file_path, created_at, pinned, app)
             VALUES (?, ?, ?, ?, ?, ?, ?) RETURNING id",
            params![
                hash,
                kind,
                row.get::<_, String>(3)?,
                path,
                row.get::<_, i64>(4)?,
                pinned,
                row.get::<_, Option<String>>(6)?
            ],
            |row| row.get(0),
        )?;
        if let Some(text) = row.get::<_, Option<String>>(7)? {
            tx.execute("INSERT INTO content VALUES (?, ?)", params![id, text])?;
        }
        for (kind, data) in read_formats(source, old_id)? {
            if FORMATS.contains(&kind.as_str()) {
                tx.execute(
                    "INSERT INTO formats VALUES (?, ?, ?)",
                    params![id, kind, data],
                )?;
            }
        }
    }
    Ok(())
}

/// Brings any older database to the current tables, after a one-time copy to `backup`.
fn upgrade(db: &mut Connection, backup: &Path) -> Result<()> {
    let version: i32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    match version {
        VERSION => return Ok(()),
        0 => {}
        _ => return Err("This history was made by a newer version of Pastey.".into()),
    }
    db.execute_batch(VERSION_0)?;
    let used: bool = db.query_row("SELECT EXISTS (SELECT 1 FROM items)", [], |row| row.get(0))?;
    // An existing copy is from an upgrade that did not finish, and just as good.
    if used && !backup.exists() {
        db.execute(
            "VACUUM INTO ?",
            [backup.to_str().ok_or("the path is not UTF-8")?],
        )?;
    }
    let tx = db.transaction()?;
    tx.execute_batch(TO_VERSION_2)?;
    tx.commit()?;
    Ok(())
}

fn read_formats(db: &Connection, id: i64) -> Result<Vec<(String, Vec<u8>)>> {
    Ok(db
        .prepare_cached("SELECT type, data FROM formats WHERE item_id = ?")?
        .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

fn image_paths(db: &Connection) -> Result<Vec<(i64, PathBuf)>> {
    Ok(db
        .prepare("SELECT id, file_path FROM items WHERE type = 'image'")?
        .query_map([], |row| {
            Ok((row.get(0)?, PathBuf::from(row.get::<_, String>(1)?)))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn read_clip(row: &Row) -> rusqlite::Result<Clip> {
    let kind = match row.get::<_, String>(1)?.as_str() {
        "text" => Kind::Text,
        "files" => Kind::Files,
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
        app: row.get(6)?,
    })
}

fn shorten(text: &str) -> String {
    text.chars().take(PREVIEW_CHARS).collect()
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

    impl Store {
        fn add_text(&mut self, text: &str, now: i64) -> Result<i64> {
            self.add(
                &Copied::Text {
                    text: text.into(),
                    formats: vec![],
                },
                None,
                now,
            )
        }
        fn add_png(&mut self, data: &[u8], now: i64) -> Result<i64> {
            self.add_image(data, "png", data, None, now)
        }
        fn find(&self, query: &str) -> Vec<Clip> {
            self.list(
                &Filter {
                    query: query.into(),
                    ..Filter::default()
                },
                100,
                0,
            )
            .unwrap()
        }
    }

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
        store.find(query).into_iter().map(|c| c.preview).collect()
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
        assert_eq!(store.find("NEEDLE")[0].preview.chars().count(), 200);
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
        assert_eq!(
            store.list(&Filter::default(), 100, 0).unwrap()[0].id,
            oldest
        );
        assert_eq!(store.list(&Filter::default(), 100, 200).unwrap().len(), 50);
    }

    #[test]
    fn image_files_follow_their_rows() {
        let temp = Temp::new();
        let mut store = temp.store();
        let id = store.add_png(b"png", 1).unwrap();
        assert_eq!(store.add_png(b"png", 2).unwrap(), id);
        assert_eq!(temp.files(), 1);
        let Kind::Image(path) = store.find("").remove(0).kind else {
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
        let id = store.add_png(b"x", 1).unwrap();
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

    /// A folder as Pastey 1.x leaves it.
    fn version_1() -> Temp {
        let temp = Temp::new();
        fs::create_dir_all(temp.0.join("images")).unwrap();
        let picture = temp.0.join("images/ABC.png");
        fs::write(&picture, "png").unwrap();
        let db = Connection::open(temp.0.join("pastey.db")).unwrap();
        db.execute_batch(VERSION_0).unwrap();
        db.execute_batch(
            "INSERT INTO items VALUES (7, 'h1', 'text', 'hello', NULL, 1234.5, 1);
             INSERT INTO content VALUES (7, 'hello old world');
             INSERT INTO items VALUES (8, 'h2', 'text', 'only a preview', NULL, 1000.25, 0);",
        )
        .unwrap();
        db.execute(
            "INSERT INTO items VALUES (9, 'h3', 'image', '[image]', ?, 999.0, 0)",
            [picture.to_str().unwrap()],
        )
        .unwrap();
        temp
    }

    #[test]
    fn upgrades_version_1_and_keeps_a_backup() {
        let temp = version_1();
        let store = temp.store();
        let clips = store.find("");
        assert_eq!(clips.iter().map(|c| c.id).collect::<Vec<_>>(), [7, 8, 9]);
        assert_eq!((clips[0].created_at, clips[0].pinned), (1234, true));
        assert_eq!(store.find("OLD WORLD")[0].id, 7);
        assert_eq!(store.find("a preview")[0].id, 8);
        assert_eq!(store.unread_images().unwrap()[0].0, 9);
        drop(store);
        assert_eq!(temp.store().count().unwrap(), 3);

        let backup = Connection::open(temp.0.join("pastey-1.x-backup.db")).unwrap();
        let old: f64 = backup
            .query_row("SELECT created_at FROM items WHERE id = 7", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(old, 1234.5);
    }

    #[test]
    fn refuses_a_newer_database() {
        let temp = Temp::new();
        temp.store()
            .db
            .pragma_update(None, "user_version", 3)
            .unwrap();
        assert!(Store::open(&temp.0).is_err());
    }

    #[test]
    fn the_latest_formatting_wins() {
        let temp = Temp::new();
        let mut store = temp.store();
        let copy = |html: &[u8]| Copied::Text {
            text: "bold".into(),
            formats: vec![("public.html".into(), html.to_vec())],
        };
        let id = store.add(&copy(b"<b>bold</b>"), None, 1).unwrap();
        assert_eq!(store.add(&copy(b"<i>bold</i>"), None, 2).unwrap(), id);
        assert_eq!(
            store.formats(id).unwrap(),
            [("public.html".into(), b"<i>bold</i>".to_vec())]
        );
        store.add_text("bold", 3).unwrap();
        assert_eq!(store.formats(id).unwrap(), []);
    }

    #[test]
    fn filters_combine_with_search() {
        let temp = Temp::new();
        let mut store = temp.store();
        let files = Copied::Files(vec!["/tmp/report one.pdf".into(), "/tmp/b.txt".into()]);
        store.add(&files, Some("com.apple.finder"), 1).unwrap();
        store.add_text("report two", 2).unwrap();
        let find = |query: &str, kind, app: Option<&str>| {
            let filter = Filter {
                query: query.into(),
                kind,
                app: app.map(Into::into),
            };
            let clips = store.list(&filter, 10, 0).unwrap();
            clips.into_iter().map(|c| c.preview).collect::<Vec<_>>()
        };
        assert_eq!(find("report", None, None).len(), 2);
        assert_eq!(
            find("report", Some("files"), None),
            ["report one.pdf, b.txt"]
        );
        assert_eq!(
            find("", None, Some("com.apple.finder")),
            ["report one.pdf, b.txt"]
        );
        assert_eq!(find("two", None, Some("com.apple.finder")), [""; 0]);
        assert_eq!(store.apps().unwrap(), ["com.apple.finder"]);
    }

    #[test]
    fn search_accepts_any_characters() {
        let temp = Temp::new();
        let mut store = temp.store();
        store.add_text(r#"say "hi" AND (bye) * -x"#, 1).unwrap();
        store.add_text("សួស្តី ពិភពលោក", 2).unwrap();
        for query in [r#""hi""#, "AND (", ") * -", "\"h", "\""] {
            assert_eq!(store.find(query).len(), 1, "{query}");
        }
        assert_eq!(store.find("ពិភព").len(), 1);
        assert_eq!(store.find("nope").len(), 0);
    }

    #[test]
    fn deleted_clips_leave_the_index() {
        let temp = Temp::new();
        let mut store = temp.store();
        let id = store.add_text("secret words", 1).unwrap();
        store.delete(id).unwrap();
        let left: i64 = store
            .db
            .query_row(
                "SELECT count(*) FROM search WHERE search MATCH 'secret'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn words_in_images_are_found() {
        let temp = Temp::new();
        let mut store = temp.store();
        let id = store.add_png(b"x", 1).unwrap();
        let blank = store.add_png(b"y", 2).unwrap();
        store.set_image_text(id, "Invoice\n42").unwrap();
        store.set_image_text(blank, "").unwrap();
        store.set_image_text(999, "deleted meanwhile").unwrap();
        assert_eq!(store.unread_images().unwrap(), []);
        assert_eq!(store.find("invoice")[0].preview, "Invoice 42");
        assert_eq!(
            store
                .find("")
                .iter()
                .find(|c| c.id == blank)
                .unwrap()
                .preview,
            "Image"
        );
    }

    #[test]
    fn export_and_import_round_trip() {
        let (from, to, file) = (Temp::new(), Temp::new(), Temp::new());
        let mut a = from.store();
        let rich = Copied::Text {
            text: "rich text".into(),
            formats: vec![("public.rtf".into(), b"{rtf}".to_vec())],
        };
        let id = a.add(&rich, Some("com.app"), 5).unwrap();
        a.toggle_pin(id).unwrap();
        a.add_png(b"pixels", 6).unwrap();
        a.add_text("both have this", 7).unwrap();
        fs::write(&file.0, "an older export").unwrap();
        a.export(&file.0).unwrap();
        assert_eq!(
            fs::metadata(&file.0).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let mut b = to.store();
        b.add_text("both have this", 1).unwrap();
        for _ in 0..2 {
            b.import(&file.0).unwrap();
            assert_eq!(b.count().unwrap(), 3);
        }
        let found = b.find("rich").remove(0);
        assert_eq!(
            (found.pinned, found.app.as_deref(), found.created_at),
            (true, Some("com.app"), 5)
        );
        assert_eq!(b.formats(found.id).unwrap(), a.formats(id).unwrap());
        let image = b.find("").into_iter().find_map(|c| match c.kind {
            Kind::Image(path) => Some(path),
            _ => None,
        });
        let image = image.unwrap();
        assert!(image.starts_with(&to.0));
        assert_eq!(fs::read(image).unwrap(), b"pixels");
        fs::remove_file(&file.0).unwrap();
    }

    #[test]
    fn import_rejects_bad_files_without_changes() {
        let (from, to, file) = (Temp::new(), Temp::new(), Temp::new());
        let mut a = from.store();
        a.add_text("fine", 1).unwrap();
        a.add_png(b"pixels", 2).unwrap();
        let mut b = to.store();
        let mut fails = |sql: &str| {
            a.export(&file.0).unwrap();
            Connection::open(&file.0)
                .unwrap()
                .execute_batch(sql)
                .unwrap();
            assert!(b.import(&file.0).is_err(), "{sql}");
            assert_eq!((b.count().unwrap(), to.files()), (0, 0), "{sql}");
        };
        fails("UPDATE items SET hash = '../../evil' WHERE type = 'image'");
        fails("UPDATE images SET ext = '/../../evil'");
        fails("UPDATE items SET type = 'virus' WHERE type = 'image'");
        fails("DELETE FROM images");
        fails("PRAGMA application_id = 0");
        fs::write(&file.0, "not a database").unwrap();
        assert!(b.import(&file.0).is_err());
        assert!(b.import(Path::new("/nonexistent")).is_err());
        fs::remove_file(&file.0).unwrap();
    }
}
