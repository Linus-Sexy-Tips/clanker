CREATE TABLE blocked_users (
		user_id TEXT PRIMARY KEY,
		ts INTEGER NOT NULL
	) WITHOUT ROWID;
	INSERT INTO blocked_users (user_id, ts) SELECT id, ts FROM access_overrides WHERE kind = 'user' AND state = 'revoke';
	CREATE TABLE admins (
		user_id TEXT PRIMARY KEY,
		ts INTEGER NOT NULL
	) WITHOUT ROWID;
