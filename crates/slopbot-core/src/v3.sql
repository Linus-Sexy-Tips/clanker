CREATE TABLE pro_overrides (
		kind TEXT NOT NULL CHECK (kind IN ('user', 'role')),
		id TEXT NOT NULL,
		state TEXT NOT NULL CHECK (state IN ('add', 'remove')),
		ts INTEGER NOT NULL,
		PRIMARY KEY (kind, id)
	) WITHOUT ROWID;
