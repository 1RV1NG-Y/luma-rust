
            CREATE TABLE IF NOT EXISTS libraries (
                id TEXT PRIMARY KEY,
                path TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                created_at TEXT NOT NULL,
                last_scan TEXT,
                available INTEGER NOT NULL DEFAULT 1,
                last_error TEXT
            );

            CREATE TABLE IF NOT EXISTS images (
                id TEXT PRIMARY KEY,
                library_id TEXT NOT NULL,
                path TEXT NOT NULL UNIQUE,
                device_id INTEGER,
                inode INTEGER,
                file_size INTEGER NOT NULL DEFAULT 0,
                modified_ns INTEGER NOT NULL DEFAULT 0,
                file_name TEXT NOT NULL,
                mime_type TEXT NOT NULL DEFAULT '',
                width INTEGER NOT NULL DEFAULT 0,
                height INTEGER NOT NULL DEFAULT 0,
                date_taken TEXT,
                imported_at TEXT NOT NULL,
                title TEXT,
                description TEXT,
                rating INTEGER NOT NULL DEFAULT 0 CHECK(rating BETWEEN 0 AND 5),
                favorite INTEGER NOT NULL DEFAULT 0,
                hidden INTEGER NOT NULL DEFAULT 0,
                missing INTEGER NOT NULL DEFAULT 0,
                FOREIGN KEY (library_id) REFERENCES libraries(id)
            );

            CREATE TABLE IF NOT EXISTS albums (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL COLLATE NOCASE UNIQUE,
                description TEXT,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS album_images (
                album_id TEXT NOT NULL,
                image_id TEXT NOT NULL,
                position INTEGER,
                PRIMARY KEY (album_id, image_id),
                FOREIGN KEY (album_id) REFERENCES albums(id) ON DELETE CASCADE,
                FOREIGN KEY (image_id) REFERENCES images(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS tags (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL COLLATE NOCASE UNIQUE
            );

            CREATE TABLE IF NOT EXISTS image_tags (
                image_id TEXT NOT NULL,
                tag_id TEXT NOT NULL,
                PRIMARY KEY (image_id, tag_id),
                FOREIGN KEY (image_id) REFERENCES images(id) ON DELETE CASCADE,
                FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_images_library ON images(library_id);
            CREATE INDEX IF NOT EXISTS idx_images_identity ON images(library_id, device_id, inode);
            CREATE INDEX IF NOT EXISTS idx_images_date ON images(date_taken DESC);
            CREATE INDEX IF NOT EXISTS idx_images_favorite ON images(favorite);
            CREATE INDEX IF NOT EXISTS idx_images_missing ON images(missing);
            CREATE INDEX IF NOT EXISTS idx_album_images_image ON album_images(image_id);
            CREATE INDEX IF NOT EXISTS idx_image_tags_tag ON image_tags(tag_id);
            