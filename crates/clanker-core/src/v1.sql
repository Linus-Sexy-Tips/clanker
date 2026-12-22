CREATE TABLE usage (
		id INTEGER PRIMARY KEY,
		ts INTEGER NOT NULL,
		user_id TEXT NOT NULL,
		guild_id TEXT,
		model TEXT NOT NULL,
		input_tokens INTEGER NOT NULL,
		output_tokens INTEGER NOT NULL,
		cache_write_5m_tokens INTEGER NOT NULL,
		cache_write_1h_tokens INTEGER NOT NULL,
		cache_read_tokens INTEGER NOT NULL,
		web_searches INTEGER NOT NULL,
		web_fetches INTEGER NOT NULL,
		cost INTEGER NOT NULL,
		day TEXT NOT NULL,
		month TEXT NOT NULL
	);
	CREATE INDEX usage_user_day ON usage (user_id, day);
	CREATE INDEX usage_month ON usage (month, user_id);
	CREATE TABLE marks (
		kind TEXT NOT NULL,
		subject TEXT NOT NULL,
		period TEXT NOT NULL,
		ts INTEGER NOT NULL,
		PRIMARY KEY (kind, subject, period)
	) WITHOUT ROWID;
