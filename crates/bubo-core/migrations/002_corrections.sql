CREATE TABLE recording_switches (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    at_ms INTEGER NOT NULL CHECK (at_ms >= 0),
    participant_id INTEGER,
    PRIMARY KEY (meeting_id, at_ms),
    FOREIGN KEY (meeting_id, participant_id) REFERENCES participants(meeting_id, id) ON DELETE CASCADE
);
CREATE TABLE segment_corrections (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    start_ms INTEGER NOT NULL CHECK (start_ms >= 0),
    end_ms INTEGER NOT NULL CHECK (end_ms > start_ms),
    participant_id INTEGER,
    PRIMARY KEY (meeting_id, start_ms),
    FOREIGN KEY (meeting_id, participant_id) REFERENCES participants(meeting_id, id) ON DELETE CASCADE
);
CREATE TABLE speaker_mappings (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    speaker_label TEXT NOT NULL,
    participant_id INTEGER NOT NULL,
    PRIMARY KEY (meeting_id, speaker_label),
    FOREIGN KEY (meeting_id, participant_id) REFERENCES participants(meeting_id, id) ON DELETE CASCADE
);
CREATE TABLE speaker_merges (
    meeting_id INTEGER NOT NULL REFERENCES meetings(id) ON DELETE CASCADE,
    source_label TEXT NOT NULL,
    target_label TEXT NOT NULL,
    PRIMARY KEY (meeting_id, source_label)
);
CREATE TABLE pipeline_results (
    meeting_id INTEGER PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE,
    generation TEXT NOT NULL
);
