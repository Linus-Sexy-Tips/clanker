CREATE TABLE settings (
		key TEXT PRIMARY KEY,
		value TEXT NOT NULL,
		ts INTEGER NOT NULL
	) WITHOUT ROWID;
	CREATE TABLE access_overrides (
		kind TEXT NOT NULL CHECK (kind IN ('user', 'role')),
		id TEXT NOT NULL,
		state TEXT NOT NULL CHECK (state IN ('grant', 'revoke')),
		ts INTEGER NOT NULL,
		PRIMARY KEY (kind, id)
	) WITHOUT ROWID;
	CREATE TABLE daily_resets (
		user_id TEXT PRIMARY KEY,
		ts INTEGER NOT NULL
	) WITHOUT ROWID;
