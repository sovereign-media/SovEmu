-- What was written and never read.

-- Each sign-in's capabilities document was kept only for `SignInNode.capabilities`, which no
-- client asks for: a session's codec is chosen from the document its own offer carries, and the
-- device's measured decode times (`device_decode_times`, by sign-in).
DROP TABLE sign_in_capabilities;

-- When a row was made or last changed, where nothing reads it.
ALTER TABLE sign_in_devices DROP COLUMN named_at;
ALTER TABLE device_decode_times DROP COLUMN measured_at;
ALTER TABLE cheats DROP COLUMN created_at;
ALTER TABLE favourites DROP COLUMN added_at;
ALTER TABLE collections DROP COLUMN created_at;
ALTER TABLE controller_mappings DROP COLUMN updated_at;
ALTER TABLE controller_defaults DROP COLUMN updated_at;
ALTER TABLE system_settings DROP COLUMN updated_at;
ALTER TABLE system_run_ahead DROP COLUMN updated_at;
ALTER TABLE core_options DROP COLUMN updated_at;
ALTER TABLE display_filters DROP COLUMN updated_at;

-- When a source was last asked about a kind of media: `updated_at`, which the retries read, says
-- the same.
ALTER TABLE game_media DROP COLUMN checked_at;

-- A session's end is its start and its `seconds`.
ALTER TABLE play_sessions DROP COLUMN ended_at;
