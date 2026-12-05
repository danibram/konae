CREATE TABLE IF NOT EXISTS notes (
  id INTEGER PRIMARY KEY,
  owner_id TEXT NOT NULL,
  path TEXT NOT NULL,
  file_id TEXT NOT NULL,
  body TEXT NOT NULL,
  source_file_id TEXT,
  UNIQUE (owner_id, path)
);
