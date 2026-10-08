use crate::model::*;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use walkdir::WalkDir;

pub struct Catalog {
    conn: Connection,
    path: PathBuf,
}

pub fn stable_id(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

impl Catalog {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(Duration::from_secs(10))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        conn.execute_batch(include_str!("schema.sql"))?;
        Ok(Self {
            conn,
            path: path.to_owned(),
        })
    }

    pub fn overview(&self) -> Result<Overview> {
        let mut libraries = self.conn.prepare("SELECT l.id,l.name,l.path,COUNT(i.id) FROM libraries l LEFT JOIN images i ON i.library_id=l.id AND i.hidden=0 GROUP BY l.id ORDER BY l.name COLLATE NOCASE")?;
        let libraries = libraries
            .query_map([], |r| {
                Ok(Collection {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    path: Some(PathBuf::from(r.get::<_, String>(2)?)),
                    count: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut albums = self.conn.prepare("SELECT a.id,a.name,COUNT(i.id) FROM albums a LEFT JOIN album_images ai ON ai.album_id=a.id LEFT JOIN images i ON i.id=ai.image_id AND i.hidden=0 GROUP BY a.id ORDER BY a.name COLLATE NOCASE")?;
        let albums = albums
            .query_map([], |r| {
                Ok(Collection {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    path: None,
                    count: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Overview {
            total: self
                .conn
                .query_row("SELECT COUNT(*) FROM images WHERE hidden=0", [], |r| {
                    r.get(0)
                })?,
            favorites: self.conn.query_row(
                "SELECT COUNT(*) FROM images WHERE hidden=0 AND favorite=1",
                [],
                |r| r.get(0),
            )?,
            libraries,
            albums,
        })
    }

    fn predicate(query: &Query) -> (String, Vec<String>) {
        let mut sql = "i.hidden=0".to_string();
        let mut args = Vec::new();
        match &query.scope {
            Scope::All => {}
            Scope::Favorites => sql.push_str(" AND i.favorite=1"),
            Scope::Library(id) => {
                sql.push_str(" AND i.library_id=?");
                args.push(id.clone());
            }
            Scope::Album(id) => {
                sql.push_str(" AND EXISTS(SELECT 1 FROM album_images ai WHERE ai.image_id=i.id AND ai.album_id=?)");
                args.push(id.clone());
            }
        }
        if !query.search.is_empty() {
            sql.push_str(" AND (i.file_name LIKE ? ESCAPE '\\' OR COALESCE(i.title,'') LIKE ? ESCAPE '\\' OR i.path LIKE ? ESCAPE '\\' OR EXISTS(SELECT 1 FROM image_tags it JOIN tags t ON t.id=it.tag_id WHERE it.image_id=i.id AND t.name LIKE ? ESCAPE '\\'))");
            let escaped = query
                .search
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            args.extend(std::iter::repeat_n(format!("%{escaped}%"), 4));
        }
        (sql, args)
    }

    pub fn count(&self, query: &Query) -> Result<usize> {
        let (predicate, args) = Self::predicate(query);
        Ok(self.conn.query_row(
            &format!("SELECT COUNT(*) FROM images i WHERE {predicate}"),
            rusqlite::params_from_iter(args),
            |r| r.get(0),
        )?)
    }

    pub fn page(&self, query: &Query, offset: usize, limit: usize) -> Result<Vec<Photo>> {
        let (predicate, args) = Self::predicate(query);
        let order = match query.sort {
            Sort::Newest => "COALESCE(i.date_taken,i.imported_at) DESC,i.id",
            Sort::Oldest => "COALESCE(i.date_taken,i.imported_at) ASC,i.id",
            Sort::Name => "i.file_name COLLATE NOCASE,i.id",
        };
        let sql = format!(
            "SELECT i.id,i.path,COALESCE(NULLIF(i.title,''),i.file_name),i.width,i.height,i.file_size,i.modified_ns,i.favorite,i.missing,i.rating FROM images i WHERE {predicate} ORDER BY {order} LIMIT {limit} OFFSET {offset}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        Ok(stmt
            .query_map(rusqlite::params_from_iter(args), |r| {
                Ok(Photo {
                    id: r.get(0)?,
                    path: PathBuf::from(r.get::<_, String>(1)?),
                    name: r.get(2)?,
                    width: r.get(3)?,
                    height: r.get(4)?,
                    file_size: r.get(5)?,
                    modified_ns: r.get(6)?,
                    favorite: r.get(7)?,
                    missing: r.get(8)?,
                    rating: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn set_favorite(&self, id: &str, value: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE images SET favorite=? WHERE id=?",
            params![value, id],
        )?;
        Ok(())
    }

    /// Import a consistent SQLite snapshot, including WAL transactions. Only an empty
    /// Rust catalog may be replaced; the Python catalog is opened read-only.
    pub fn import_snapshot(&mut self, source: &Path) -> Result<()> {
        if fs::canonicalize(source)? == fs::canonicalize(&self.path)? {
            bail!("Choose the Python catalog, not this prototype's catalog.");
        }
        if self.overview()?.total != 0 || !self.overview()?.libraries.is_empty() {
            bail!(
                "Import needs an empty Rust catalog. Use --data-dir with a new directory to compare another catalog."
            );
        }
        let src = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        src.prepare("SELECT id,path,width,height,file_size,modified_ns,favorite,missing,rating,hidden,imported_at,date_taken,file_name,title FROM images LIMIT 0")?;
        src.prepare("SELECT id,name,path FROM libraries LIMIT 0")?;
        for table in ["albums", "album_images", "tags", "image_tags"] {
            src.prepare(&format!("SELECT * FROM {table} LIMIT 0"))?;
        }
        let backup = rusqlite::backup::Backup::new(&src, &mut self.conn)?;
        backup.run_to_completion(100, Duration::from_millis(5), None)?;
        drop(backup);
        self.conn.execute_batch(include_str!("schema.sql"))?;
        Ok(())
    }

    pub fn scan(&mut self, root: &Path, mut progress: impl FnMut(usize)) -> Result<(usize, usize)> {
        let root = fs::canonicalize(root).context("Cannot access this folder")?;
        if !root.is_dir() {
            bail!("Choose a folder containing images.");
        }
        // Verify traversal before changing availability; an offline drive must not
        // make the catalog forget its records.
        fs::read_dir(&root)?;
        let root_string = root.to_string_lossy().into_owned();
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM libraries WHERE path=?",
                [&root_string],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_none() {
            let mut stmt = self.conn.prepare("SELECT path FROM libraries")?;
            let paths = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for other in paths {
                let other_path = Path::new(&other);
                if root.starts_with(other_path) || other_path.starts_with(&root) {
                    bail!(
                        "This folder overlaps a registered library: {other}. Choose a separate folder or rescan the existing library."
                    );
                }
            }
        }
        let library_id = existing.unwrap_or_else(|| stable_id(&format!("library:{root_string}")));
        let tx = self.conn.transaction()?;
        tx.execute("INSERT INTO libraries(id,path,name,created_at) VALUES(?,?,?,strftime('%Y-%m-%dT%H:%M:%SZ','now')) ON CONFLICT(path) DO NOTHING",params![library_id,root_string,root.file_name().unwrap_or_default().to_string_lossy()])?;
        let mut seen = std::collections::HashSet::new();
        let (mut found, mut skipped) = (0, 0);
        for entry in WalkDir::new(&root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'))
        {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            if !entry.file_type().is_file() || !supported(entry.path()) {
                continue;
            }
            let path = entry.path();
            let stat = match fs::metadata(path) {
                Ok(s) => s,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
            let path_string = path.to_string_lossy().into_owned();
            let (device, inode) = identity(&stat);
            let previous:Option<(String,i64,u32,u32)>=tx.query_row("SELECT id,modified_ns,width,height FROM images WHERE library_id=? AND (path=? OR (device_id=? AND inode=?)) ORDER BY path=? DESC LIMIT 1",params![library_id,path_string,device,inode,path_string],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
            let modified = modified_ns(&stat);
            let dimensions = if let Some((_, old, w, h)) = &previous {
                if *old == modified {
                    Some((*w, *h))
                } else {
                    image::image_dimensions(path).ok()
                }
            } else {
                image::image_dimensions(path).ok()
            };
            let Some((width, height)) = dimensions else {
                if let Some((id, ..)) = &previous {
                    seen.insert(id.clone());
                }
                skipped += 1;
                continue;
            };
            let id = previous.map(|p| p.0).unwrap_or_else(|| {
                stable_id(&format!(
                    "image:{path_string}:{}",
                    SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos()
                ))
            });
            tx.execute("INSERT INTO images(id,library_id,path,device_id,inode,file_size,modified_ns,file_name,width,height,date_taken,imported_at) VALUES(?,?,?,?,?,?,?,?,?,?,strftime('%Y-%m-%dT%H:%M:%SZ', ? / 1000000000, 'unixepoch'),strftime('%Y-%m-%dT%H:%M:%SZ','now')) ON CONFLICT(id) DO UPDATE SET path=excluded.path,device_id=excluded.device_id,inode=excluded.inode,file_size=excluded.file_size,modified_ns=excluded.modified_ns,file_name=excluded.file_name,width=excluded.width,height=excluded.height,missing=0",params![id,library_id,path_string,device,inode,stat.len(),modified,path.file_name().unwrap_or_default().to_string_lossy(),width,height,modified])?;
            seen.insert(id);
            found += 1;
            if found % 100 == 0 {
                progress(found);
            }
        }
        // If traversal failed, retain availability for unseen files. A later complete
        // scan can establish missing records safely.
        if skipped == 0 {
            let mut stmt = tx.prepare("SELECT id FROM images WHERE library_id=?")?;
            let ids = stmt
                .query_map([&library_id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for id in ids {
                if !seen.contains(&id) {
                    tx.execute("UPDATE images SET missing=1 WHERE id=?", [id])?;
                }
            }
        }
        tx.execute("UPDATE libraries SET last_scan=strftime('%Y-%m-%dT%H:%M:%SZ','now'),available=1,last_error=NULL WHERE id=?",[library_id])?;
        tx.commit()?;
        progress(found);
        Ok((found, skipped))
    }
}

pub fn supported(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff"
    )
}
fn modified_ns(stat: &fs::Metadata) -> i64 {
    stat.modified()
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(i64::MAX as u128) as i64
}
#[cfg(unix)]
fn identity(stat: &fs::Metadata) -> (Option<u64>, Option<u64>) {
    use std::os::unix::fs::MetadataExt;
    (Some(stat.dev()), Some(stat.ino()))
}
#[cfg(not(unix))]
fn identity(_: &fs::Metadata) -> (Option<u64>, Option<u64>) {
    (None, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn photo(path: &Path, color: u8) {
        image::RgbImage::from_pixel(40, 30, image::Rgb([color, 80, 120]))
            .save(path)
            .unwrap();
    }
    #[test]
    fn scan_pages_search_and_external_rename_preserve_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let pictures = dir.path().join("photos");
        fs::create_dir(&pictures).unwrap();
        for i in 0..7 {
            photo(&pictures.join(format!("picture-{i}.png")), i);
        }
        let mut cat = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        cat.scan(&pictures, |_| {}).unwrap();
        let query = Query {
            sort: Sort::Name,
            ..Default::default()
        };
        assert_eq!(cat.count(&query).unwrap(), 7);
        assert_eq!(cat.page(&query, 5, 4).unwrap().len(), 2);
        let first = cat.page(&query, 0, 1).unwrap().remove(0);
        cat.set_favorite(&first.id, true).unwrap();
        fs::rename(&first.path, pictures.join("renamed.png")).unwrap();
        cat.scan(&pictures, |_| {}).unwrap();
        let favorites = cat
            .page(
                &Query {
                    scope: Scope::Favorites,
                    ..Default::default()
                },
                0,
                10,
            )
            .unwrap();
        assert_eq!(favorites.len(), 1);
        assert_eq!(favorites[0].id, first.id);
        assert!(favorites[0].path.ends_with("renamed.png"));
        assert_eq!(
            cat.count(&Query {
                search: "picture-".into(),
                ..Default::default()
            })
            .unwrap(),
            6
        );
        fs::remove_file(&favorites[0].path).unwrap();
        cat.scan(&pictures, |_| {}).unwrap();
        assert!(
            cat.page(
                &Query {
                    scope: Scope::Favorites,
                    ..Default::default()
                },
                0,
                1
            )
            .unwrap()[0]
                .missing
        );
        assert!(cat.scan(&dir.path().join("offline"), |_| {}).is_err());
        assert_eq!(cat.overview().unwrap().total, 7);
    }
    #[test]
    fn snapshot_includes_uncheckpointed_wal_and_does_not_modify_source() {
        let dir = tempfile::tempdir().unwrap();
        let pics = dir.path().join("pics");
        fs::create_dir(&pics).unwrap();
        photo(&pics.join("100%_nice.png"), 20);
        let source = dir.path().join("python.sqlite3");
        let mut original = Catalog::open(&source).unwrap();
        original.scan(&pics, |_| {}).unwrap();
        let before = original.page(&Query::default(), 0, 1).unwrap().remove(0);
        original.set_favorite(&before.id, true).unwrap();
        original
            .conn
            .execute(
                "INSERT INTO albums(id,name,created_at) VALUES('album','Trips','2026-01-01')",
                [],
            )
            .unwrap();
        original
            .conn
            .execute(
                "INSERT INTO album_images(album_id,image_id) VALUES('album',?)",
                [&before.id],
            )
            .unwrap();
        original
            .conn
            .execute("INSERT INTO tags(id,name) VALUES('tag','landscape')", [])
            .unwrap();
        original
            .conn
            .execute(
                "INSERT INTO image_tags(image_id,tag_id) VALUES(?,'tag')",
                [&before.id],
            )
            .unwrap();
        original.conn.execute("UPDATE images SET title='A keepsake',description='Do not lose this',rating=4 WHERE id=?",[&before.id]).unwrap();
        let mut copied = Catalog::open(&dir.path().join("rust.sqlite3")).unwrap();
        copied.import_snapshot(&source).unwrap();
        let after = copied.page(&Query::default(), 0, 1).unwrap().remove(0);
        assert!(after.favorite);
        assert_eq!(before.id, after.id);
        assert_eq!(after.name, "A keepsake");
        assert_eq!(after.rating, 4);
        assert_eq!(copied.overview().unwrap().albums[0].count, 1);
        assert_eq!(
            copied
                .count(&Query {
                    scope: Scope::Album("album".into()),
                    search: "landscape".into(),
                    ..Default::default()
                })
                .unwrap(),
            1
        );
        assert_eq!(
            copied
                .conn
                .query_row(
                    "SELECT description FROM images WHERE id=?",
                    [&after.id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "Do not lose this"
        );
        copied.set_favorite(&after.id, false).unwrap();
        assert!(original.page(&Query::default(), 0, 1).unwrap()[0].favorite);
        assert!(copied.import_snapshot(&source).is_err());
        assert_eq!(
            copied
                .count(&Query {
                    search: "%_".into(),
                    ..Default::default()
                })
                .unwrap(),
            1
        );
    }

    #[test]
    fn overlapping_folder_is_rejected_without_changing_the_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let pictures = dir.path().join("photos");
        let nested = pictures.join("nested");
        fs::create_dir_all(&nested).unwrap();
        photo(&nested.join("one.png"), 42);
        let mut cat = Catalog::open(&dir.path().join("catalog.sqlite3")).unwrap();
        cat.scan(&pictures, |_| {}).unwrap();
        assert!(cat.scan(&nested, |_| {}).is_err());
        let summary = cat.overview().unwrap();
        assert_eq!(summary.total, 1);
        assert_eq!(summary.libraries.len(), 1);
    }
}
