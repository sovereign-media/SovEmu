-- Each downloaded picture's shape, width over height, read from its file when it is downloaded
-- (and, for one stored before, by the next library check): clients size a picture's card from
-- it before loading the picture, and a system's cards take the shape of most of its boxes.
-- NULL while there is no picture or it has not been measured yet.
ALTER TABLE game_metadata ADD COLUMN box_art_aspect    REAL;
ALTER TABLE game_metadata ADD COLUMN screenshot_aspect REAL;
ALTER TABLE game_metadata ADD COLUMN marquee_aspect    REAL;
