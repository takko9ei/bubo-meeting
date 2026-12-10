CREATE TABLE speech_processing (
    meeting_id INTEGER PRIMARY KEY REFERENCES meetings(id) ON DELETE CASCADE,
    transcript_revision INTEGER NOT NULL DEFAULT 0 CHECK (transcript_revision >= 0),
    audio_manifest TEXT,
    asr INTEGER NOT NULL CHECK (asr BETWEEN 0 AND 3),
    diarization INTEGER NOT NULL CHECK (diarization BETWEEN 0 AND 4)
);
