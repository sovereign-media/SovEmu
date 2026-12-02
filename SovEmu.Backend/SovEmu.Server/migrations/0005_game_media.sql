-- Game information and its media, fetched in two steps a source is asked for separately: a
-- lookup finds a game's information and where its media are (`game_lookups`, and the links in
-- `game_media`), and the downloads fetch the media (`game_media.state`). `game_metadata` keeps
-- what a game page shows: the information, and the downloaded files and their shapes.

-- One row per game and kind of media (`box_art`, `screenshot`, `marquee`, `video`). No row: no
-- source has been asked for it. `state`:
--   none        the source was asked (`checked_at`) and has none
--   queued      a link, waiting to be downloaded (or retried: `attempts` failed so far)
--   downloaded  `game_metadata.<kind>` is the file
--   gave_up     its download failed 3 times; tried once a day after that, or when asked
-- `ref` is the source's own handle for the file (ScreenScraper's URL without credentials), only
-- ever handed back to that source. `error` says why the last download failed.
CREATE TABLE game_media (
    game_id    INTEGER NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    kind       TEXT    NOT NULL,
    source     TEXT,
    ref        TEXT,
    state      TEXT    NOT NULL,
    attempts   INTEGER NOT NULL DEFAULT 0,
    error      TEXT,
    checked_at TEXT,
    updated_at TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (game_id, kind)
) WITHOUT ROWID;
-- The download queue, and each state's count.
CREATE INDEX game_media_state ON game_media (state, kind);

-- What each source last answered about each game: `found`, `not_found`, or `failed` (and why,
-- in `error`). A failed lookup is kept, so it is counted per system and asked again.
CREATE TABLE game_lookups (
    game_id      INTEGER NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    source       TEXT    NOT NULL,
    state        TEXT    NOT NULL,
    error        TEXT,
    looked_up_at TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (game_id, source)
) WITHOUT ROWID;
CREATE INDEX game_lookups_state ON game_lookups (state);

-- What was stored before moves over. A download that failed or gave up is queued afresh (most
-- failed before a user account was set): no lookup is spent on it.
INSERT INTO game_media (game_id, kind, source, ref, state, attempts, error, checked_at)
SELECT game_id, 'box_art', box_art_source, box_art_url,
       CASE WHEN box_art IS NOT NULL THEN 'downloaded' ELSE 'queued' END, 0, NULL, fetched_at
FROM game_metadata WHERE box_art_url IS NOT NULL
UNION ALL
SELECT game_id, 'screenshot', screenshot_source, screenshot_url,
       CASE WHEN screenshot IS NOT NULL THEN 'downloaded' ELSE 'queued' END, 0, NULL, fetched_at
FROM game_metadata WHERE screenshot_url IS NOT NULL
UNION ALL
SELECT game_id, 'marquee', marquee_source, marquee_url,
       CASE WHEN marquee IS NOT NULL THEN 'downloaded' ELSE 'queued' END, 0, NULL, fetched_at
FROM game_metadata WHERE marquee_url IS NOT NULL
UNION ALL
SELECT game_id, 'video', video_source, video_url,
       CASE WHEN video IS NOT NULL THEN 'downloaded' ELSE 'queued' END, 0, NULL, fetched_at
FROM game_metadata WHERE video_url IS NOT NULL;

-- A game ScreenScraper found without a kind of media has none there.
INSERT INTO game_media (game_id, kind, source, state, checked_at)
SELECT m.game_id, k.kind, 'screenscraper', 'none', m.fetched_at
FROM game_metadata m
JOIN (SELECT 'box_art' AS kind UNION ALL SELECT 'screenshot' UNION ALL SELECT 'marquee'
      UNION ALL SELECT 'video') k
WHERE m.status = 'found' AND (',' || m.tried || ',') LIKE '%,screenscraper,%'
  AND NOT EXISTS (SELECT 1 FROM game_media x WHERE x.game_id = m.game_id AND x.kind = k.kind);

-- Each source asked: found when it filled a field, else not found.
INSERT INTO game_lookups (game_id, source, state, looked_up_at)
SELECT m.game_id, s.value,
       CASE WHEN (',' || m.sources || ',') LIKE '%,' || s.value || ',%' THEN 'found'
            ELSE 'not_found' END,
       m.fetched_at
FROM game_metadata m, json_each('["' || REPLACE(m.tried, ',', '","') || '"]') s
WHERE m.tried <> '';

ALTER TABLE game_metadata DROP COLUMN box_art_url;
ALTER TABLE game_metadata DROP COLUMN box_art_source;
ALTER TABLE game_metadata DROP COLUMN box_art_attempts;
ALTER TABLE game_metadata DROP COLUMN box_art_error;
ALTER TABLE game_metadata DROP COLUMN screenshot_url;
ALTER TABLE game_metadata DROP COLUMN screenshot_source;
ALTER TABLE game_metadata DROP COLUMN screenshot_attempts;
ALTER TABLE game_metadata DROP COLUMN screenshot_error;
ALTER TABLE game_metadata DROP COLUMN marquee_url;
ALTER TABLE game_metadata DROP COLUMN marquee_source;
ALTER TABLE game_metadata DROP COLUMN marquee_attempts;
ALTER TABLE game_metadata DROP COLUMN marquee_error;
ALTER TABLE game_metadata DROP COLUMN video_url;
ALTER TABLE game_metadata DROP COLUMN video_source;
ALTER TABLE game_metadata DROP COLUMN video_attempts;
ALTER TABLE game_metadata DROP COLUMN video_error;
ALTER TABLE game_metadata DROP COLUMN tried;
