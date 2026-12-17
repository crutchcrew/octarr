-- What the pages need to say how a show stands now, and the waits a person can change.

-- Whether the series still airs, as its Sonarr says: "ongoing" and "complete" are different
-- answers to the same full shelf
ALTER TABLE healer_series ADD COLUMN airing TEXT NOT NULL DEFAULT 'unknown';

-- A request follows the exact app and title it matched, even when two titles are identical
ALTER TABLE healer_timelines ADD COLUMN app TEXT;
ALTER TABLE healer_timelines ADD COLUMN media_id INTEGER;

CREATE INDEX healer_items_episode ON healer_items (app, episode_id) WHERE episode_id IS NOT NULL;
CREATE INDEX healer_items_movie ON healer_items (app, movie_id) WHERE movie_id IS NOT NULL;

CREATE TABLE healer_preferences (
	id INTEGER PRIMARY KEY CHECK (id = 1),
	waits TEXT NOT NULL
) STRICT;
