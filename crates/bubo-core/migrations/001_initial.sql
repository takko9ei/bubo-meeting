CREATE TABLE meetings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    title TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
);
CREATE TABLE participants (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    color TEXT NOT NULL,
    shortcut INTEGER CHECK (shortcut BETWEEN 1 AND 9),
    UNIQUE (meeting_id, id),
    UNIQUE (meeting_id, shortcut)
);
CREATE TABLE words (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    text TEXT NOT NULL,
    start_ms INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms INTEGER NOT NULL CHECK (end_ms >= start_ms),
    speaker_participant INTEGER,
    speaker_label TEXT,
    attribution INTEGER NOT NULL CHECK (attribution BETWEEN 0 AND 2),
    timestamp_precision INTEGER NOT NULL CHECK (timestamp_precision BETWEEN 0 AND 3),
    asr_flags_json TEXT NOT NULL,
    PRIMARY KEY (meeting_id, position),
    FOREIGN KEY (meeting_id, speaker_participant) REFERENCES participants(meeting_id, id),
    CHECK (
        (attribution = 0 AND speaker_participant IS NULL AND speaker_label IS NULL) OR
        (attribution = 1 AND speaker_participant IS NOT NULL AND speaker_label IS NULL) OR
        (attribution = 2 AND speaker_participant IS NULL AND speaker_label IS NOT NULL)
    )
);
CREATE TABLE speaker_marks (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    participant_id INTEGER NOT NULL,
    start_ms INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms INTEGER NOT NULL CHECK (end_ms > start_ms),
    PRIMARY KEY (meeting_id, position),
    FOREIGN KEY (meeting_id, participant_id) REFERENCES participants(meeting_id, id) ON DELETE CASCADE
);
CREATE INDEX speaker_marks_participant ON speaker_marks(meeting_id, participant_id);
CREATE TABLE diarization_intervals (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    speaker_label TEXT NOT NULL CHECK (length(speaker_label) > 0),
    start_ms INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms INTEGER NOT NULL CHECK (end_ms > start_ms),
    confidence REAL CHECK (confidence BETWEEN 0 AND 1),
    PRIMARY KEY (meeting_id, position)
);
CREATE TABLE notes (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    at_ms INTEGER CHECK (at_ms >= 0),
    text TEXT NOT NULL,
    PRIMARY KEY (meeting_id, position)
);
CREATE TABLE summaries (
    meeting_id INTEGER PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE,
    body_json TEXT NOT NULL
);
CREATE TABLE exports (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    PRIMARY KEY (meeting_id, filename)
);
