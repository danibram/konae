CREATE TABLE IF NOT EXISTS pieces (id INTEGER PRIMARY KEY AUTOINCREMENT, author_id TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, file_id TEXT NOT NULL, image_data TEXT NOT NULL, created_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS pieces_by_created_at ON pieces(created_at DESC);
CREATE INDEX IF NOT EXISTS pieces_files_by_author_created ON pieces(author_id, created_at DESC) WHERE file_id <> '-';
