-- Each user's display filter for a system (docs/DISPLAY_FILTERS.md). A system without a row is
-- drawn sharp, so choosing Sharp removes the row. Read by user when a game starts: the primary
-- key serves it.
CREATE TABLE display_filters (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    system     TEXT    NOT NULL,
    filter     TEXT    NOT NULL,
    updated_at TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (user_id, system)
);
