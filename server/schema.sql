CREATE TABLE IF NOT EXISTS reports (
  id      INTEGER PRIMARY KEY,
  at      INTEGER NOT NULL,          -- unix seconds
  install TEXT    NOT NULL,          -- random id made by the app, changes when the player deletes their data
  app     TEXT    NOT NULL,
  league  TEXT    NOT NULL,
  screen  TEXT    NOT NULL,
  kind    TEXT    NOT NULL,
  what    TEXT    NOT NULL,
  read    TEXT    NOT NULL,          -- JSON: the text recognised inside the picture
  picture BLOB
);
CREATE INDEX IF NOT EXISTS reports_install ON reports (install, at);
CREATE INDEX IF NOT EXISTS reports_at ON reports (at);
CREATE TABLE IF NOT EXISTS days (day INTEGER PRIMARY KEY, n INTEGER NOT NULL);
