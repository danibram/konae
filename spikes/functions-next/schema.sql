CREATE TABLE IF NOT EXISTS records (
  scope TEXT NOT NULL,
  id TEXT NOT NULL,
  value TEXT NOT NULL,
  PRIMARY KEY (scope, id)
);
