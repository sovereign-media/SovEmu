-- Read-only views an area publishes for the others to join against, so no area reads another's
-- tables (sovemu_db::OWNERS). Only the owner writes the tables behind them.

-- The catalog's games, as other areas name them (a session's game, a client event's game):
-- the file's title, not the game information's.
CREATE VIEW library_games AS
    SELECT id, system, title FROM games;

-- The sign-ins that still exist, by the refresh-token family that names them (identity's).
CREATE VIEW sign_in_families AS
    SELECT DISTINCT family_id FROM oauth_refresh_tokens;
