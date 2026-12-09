CREATE TABLE summary_failures (
    meeting_id INTEGER PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE,
    reason TEXT NOT NULL
);
