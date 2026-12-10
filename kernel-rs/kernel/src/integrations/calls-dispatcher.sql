CREATE TABLE IF NOT EXISTS calls_dispatcher (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  last_deployment TEXT
);
INSERT OR IGNORE INTO calls_dispatcher (singleton, last_deployment) VALUES (1, NULL);
