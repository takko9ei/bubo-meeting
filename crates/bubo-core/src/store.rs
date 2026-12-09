//! SQLite 负责结构化数据，独立的会议目录容纳音频与导出缓存。

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::align::assign_speakers;
use crate::model::*;

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/001_initial.sql"),
    include_str!("../migrations/002_corrections.sql"),
    include_str!("../migrations/003_summary_failures.sql"),
    include_str!("../migrations/004_summary_details_and_glossary.sql"),
];
const DELETED_PREFIX: &str = ".deleted-meeting-";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("SQLite 错误：{0}")]
    Sql(#[from] rusqlite::Error),
    #[error("文件错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 错误：{0}")]
    Json(#[from] serde_json::Error),
    #[error("数据库 schema 版本 {0} 高于当前程序支持的版本")]
    NewerSchema(usize),
    #[error("找不到会议 {0}")]
    MeetingNotFound(MeetingId),
    #[error("{0}")]
    Invalid(&'static str),
    #[error("找不到参会者 {0}")]
    ParticipantNotFound(ParticipantId),
}

pub type Result<T> = std::result::Result<T, StoreError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportRecord {
    pub filename: String,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeetingData {
    pub meeting: Meeting,
    pub participants: Vec<Participant>,
    pub words: Vec<Word>,
    #[serde(default)]
    pub glossary: Vec<String>,
    pub speaker_marks: Vec<SpeakerMark>,
    pub diarization_intervals: Vec<DiarizationInterval>,
    pub notes: Vec<Note>,
    pub speaker_mappings: std::collections::BTreeMap<String, ParticipantId>,
    pub summary: Option<Summary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_error: Option<String>,
    pub exports: Vec<ExportRecord>,
}

pub struct Store {
    connection: Connection,
    audio_root: PathBuf,
}

impl Store {
    /// 每个数据库使用独立的会议目录根路径。
    pub fn open(database: impl AsRef<Path>, audio_root: impl AsRef<Path>) -> Result<Self> {
        let connection = Connection::open(database)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;")?;
        fs::create_dir_all(&audio_root)?;
        let mut store = Self {
            connection,
            audio_root: fs::canonicalize(audio_root)?,
        };
        store.migrate()?;
        store.reconcile_deleted_directories()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: usize = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if current > MIGRATIONS.len() {
            return Err(StoreError::NewerSchema(current));
        }
        for (version, migration) in MIGRATIONS.iter().enumerate().skip(current) {
            tx.execute_batch(migration)?;
            tx.pragma_update(None, "user_version", version + 1)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn create_meeting(&self, title: &str, created_at_ms: u64) -> Result<Meeting> {
        self.connection.execute(
            "INSERT INTO meetings(title, created_at_ms) VALUES (?1, ?2)",
            params![title, created_at_ms],
        )?;
        Ok(Meeting {
            id: self.connection.last_insert_rowid(),
            title: title.into(),
            created_at_ms,
        })
    }

    pub fn list_meetings(&self) -> Result<Vec<Meeting>> {
        select(
            &self.connection,
            "SELECT id, title, created_at_ms FROM meetings ORDER BY created_at_ms DESC, id DESC",
            [],
            read_meeting,
        )
    }

    pub fn update_meeting(&self, meeting: &Meeting) -> Result<()> {
        if self.connection.execute(
            "UPDATE meetings SET title=?1, created_at_ms=?2 WHERE id=?3",
            params![meeting.title, meeting.created_at_ms, meeting.id],
        )? == 0
        {
            return Err(StoreError::MeetingNotFound(meeting.id));
        }
        Ok(())
    }

    /// CPAL 录音接入方需结束写入后再删会议。导出缓存存放在该目录下的 exports/。
    pub fn meeting_directory(&self, id: MeetingId) -> Result<PathBuf> {
        require_meeting(&self.connection, id)?;
        Ok(self.audio_root.join(format!("meeting-{id}")))
    }

    pub fn meeting_data(&mut self, id: MeetingId) -> Result<MeetingData> {
        let tx = self.connection.transaction()?;
        let meeting = tx
            .query_row(
                "SELECT id, title, created_at_ms FROM meetings WHERE id=?1",
                [id],
                read_meeting,
            )
            .optional()?
            .ok_or(StoreError::MeetingNotFound(id))?;
        let participants = select(
            &tx,
            "SELECT id, meeting_id, name, color, shortcut FROM participants WHERE meeting_id=?1 ORDER BY id",
            [id],
            |row| {
                Ok(Participant {
                    id: row.get(0)?,
                    meeting_id: row.get(1)?,
                    name: row.get(2)?,
                    color: row.get(3)?,
                    shortcut: row.get(4)?,
                })
            },
        )?;
        let notes = select(
            &tx,
            "SELECT at_ms, text FROM notes WHERE meeting_id=?1 ORDER BY position",
            [id],
            |row| {
                Ok(Note {
                    at_ms: row.get(0)?,
                    text: row.get(1)?,
                })
            },
        )?;
        let summary: Option<String> = tx
            .query_row(
                "SELECT body_json FROM summaries WHERE meeting_id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        let exports = select(
            &tx,
            "SELECT filename, created_at_ms FROM exports WHERE meeting_id=?1 ORDER BY created_at_ms, filename",
            [id],
            |row| {
                Ok(ExportRecord {
                    filename: row.get(0)?,
                    created_at_ms: row.get(1)?,
                })
            },
        )?;
        let mut data = MeetingData {
            meeting,
            participants,
            notes,
            exports,
            words: read_words(&tx, id)?,
            glossary: serde_json::from_str(&tx.query_row(
                "SELECT glossary_json FROM meetings WHERE id=?1",
                [id],
                |row| row.get::<_, String>(0),
            )?)?,
            speaker_mappings: select(
                &tx,
                "SELECT speaker_label, participant_id FROM speaker_mappings WHERE meeting_id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?
            .into_iter()
            .collect(),
            speaker_marks: read_marks(&tx, id)?,
            diarization_intervals: merged_diarization(&tx, id)?,
            summary_error: tx
                .query_row(
                    "SELECT reason FROM summary_failures WHERE meeting_id=?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()?,
            summary: summary
                .map(|json| serde_json::from_str(&json))
                .transpose()?,
        };
        if let Some(mut summary) = data.summary.take() {
            crate::summary::refresh_citations(&data, &mut summary);
            data.summary = Some(summary);
        }
        tx.commit()?;
        Ok(data)
    }

    pub fn add_participant(
        &self,
        meeting_id: MeetingId,
        name: &str,
        color: &str,
        shortcut: Option<u8>,
    ) -> Result<Participant> {
        self.connection.execute(
            "INSERT INTO participants(meeting_id, name, color, shortcut) VALUES (?1, ?2, ?3, ?4)",
            params![meeting_id, name, color, shortcut],
        )?;
        Ok(Participant {
            id: self.connection.last_insert_rowid(),
            meeting_id,
            name: name.into(),
            color: color.into(),
            shortcut,
        })
    }

    pub fn update_participant(&self, participant: &Participant) -> Result<()> {
        if self.connection.execute(
            "UPDATE participants SET name=?1, color=?2, shortcut=?3 WHERE meeting_id=?4 AND id=?5",
            params![
                participant.name,
                participant.color,
                participant.shortcut,
                participant.meeting_id,
                participant.id
            ],
        )? == 0
        {
            return Err(StoreError::ParticipantNotFound(participant.id));
        }
        Ok(())
    }

    pub fn delete_participant(
        &mut self,
        meeting_id: MeetingId,
        participant: ParticipantId,
    ) -> Result<()> {
        self.update_data(meeting_id, |tx| {
            // 重写词归属时允许参会者引用在提交前短暂失效。
            tx.execute_batch("PRAGMA defer_foreign_keys=ON")?;
            if tx.execute(
                "DELETE FROM participants WHERE meeting_id=?1 AND id=?2",
                params![meeting_id, participant],
            )? == 0
            {
                return Err(StoreError::ParticipantNotFound(participant));
            }
            realign_words(tx, meeting_id)
        })
    }

    /// 替换转录，并使用现有的人工标记与分离区间重新计算归属。
    pub fn replace_transcript(&mut self, id: MeetingId, mut words: Vec<Word>) -> Result<()> {
        self.update_data(id, |tx| {
            tx.execute("UPDATE meetings SET glossary_json='[]' WHERE id=?1", [id])?;
            project_words(tx, id, &mut words)?;
            write_words(tx, id, &words)
        })
    }

    pub fn replace_speaker_marks(&mut self, id: MeetingId, marks: &[SpeakerMark]) -> Result<()> {
        self.update_data(id, |tx| {
            tx.execute("DELETE FROM speaker_marks WHERE meeting_id=?1", [id])?;
            let mut insert = tx.prepare(
                "INSERT INTO speaker_marks(meeting_id, position, participant_id, start_ms, end_ms) VALUES (?1, ?2, ?3, ?4, ?5)")?;
            for (position, mark) in marks.iter().enumerate() {
                insert.execute(params![id, position, mark.participant, mark.start_ms, mark.end_ms])?;
            }
            realign_words(tx, id)
        })
    }

    pub fn replace_diarization(
        &mut self,
        id: MeetingId,
        intervals: &[DiarizationInterval],
    ) -> Result<()> {
        self.update_data(id, |tx| {
            write_diarization(tx, id, intervals)?;
            realign_words(tx, id)
        })
    }

    pub fn reset_recording_switches(&self, id: MeetingId) -> Result<()> {
        self.connection
            .execute("DELETE FROM recording_switches WHERE meeting_id=?1", [id])?;
        Ok(())
    }

    pub fn recording_switches(&self, id: MeetingId) -> Result<Vec<RecordingSwitch>> {
        select(
            &self.connection,
            "SELECT at_ms, participant_id FROM recording_switches WHERE meeting_id=?1 ORDER BY at_ms",
            [id],
            |row| {
                Ok(RecordingSwitch {
                    at_ms: row.get(0)?,
                    participant: row.get(1)?,
                })
            },
        )
    }

    pub fn record_speaker_switch(
        &self,
        id: MeetingId,
        at_ms: u64,
        participant: Option<ParticipantId>,
    ) -> Result<()> {
        write_recording_switch(&self.connection, id, at_ms, participant)
    }

    pub fn record_shortcut_switch(
        &mut self,
        id: MeetingId,
        at_ms: u64,
        shortcut: u8,
        name: &str,
        color: &str,
    ) -> Result<Participant> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO participants(meeting_id, name, color, shortcut) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(meeting_id, shortcut) DO NOTHING",
            params![id, name, color, shortcut],
        )?;
        let participant = tx.query_row(
            "SELECT id, name, color FROM participants WHERE meeting_id=?1 AND shortcut=?2",
            params![id, shortcut],
            |row| {
                Ok(Participant {
                    id: row.get(0)?,
                    meeting_id: id,
                    name: row.get(1)?,
                    color: row.get(2)?,
                    shortcut: Some(shortcut),
                })
            },
        )?;
        write_recording_switch(&tx, id, at_ms, Some(participant.id))?;
        tx.commit()?;
        Ok(participant)
    }

    pub fn finalize_recording_marks(&mut self, id: MeetingId, duration_ms: u64) -> Result<()> {
        self.update_data(id, |tx| {
            if append_recording_marks(tx, id, duration_ms)? {
                realign_words(tx, id)?;
            }
            Ok(())
        })
    }

    pub fn apply_pipeline(
        &mut self,
        id: MeetingId,
        duration_ms: u64,
        generation: &str,
        words: Vec<Word>,
        intervals: &[DiarizationInterval],
    ) -> Result<()> {
        self.apply_pipeline_with_glossary(id, duration_ms, generation, words, intervals, &[])
    }

    pub fn apply_pipeline_with_glossary(
        &mut self,
        id: MeetingId,
        duration_ms: u64,
        generation: &str,
        mut words: Vec<Word>,
        intervals: &[DiarizationInterval],
        glossary: &[String],
    ) -> Result<()> {
        self.update_data(id, |tx| {
            let previous: Option<String> = tx
                .query_row(
                    "SELECT generation FROM pipeline_results WHERE meeting_id=?1",
                    [id],
                    |row| row.get(0),
                )
                .optional()?;
            if previous.as_deref() != Some(generation) {
                tx.execute("DELETE FROM speaker_mappings WHERE meeting_id=?1", [id])?;
                tx.execute("DELETE FROM speaker_merges WHERE meeting_id=?1", [id])?;
            }
            tx.execute(
                "INSERT INTO pipeline_results(meeting_id, generation) VALUES (?1, ?2)
                 ON CONFLICT(meeting_id) DO UPDATE SET generation=excluded.generation",
                params![id, generation],
            )?;
            tx.execute(
                "UPDATE meetings SET glossary_json=?2 WHERE id=?1",
                params![id, serde_json::to_string(glossary)?],
            )?;
            append_recording_marks(tx, id, duration_ms)?;
            write_diarization(tx, id, intervals)?;
            project_words(tx, id, &mut words)?;
            write_words(tx, id, &words)
        })
    }

    pub fn correct_segment(
        &mut self,
        id: MeetingId,
        start: u64,
        end: u64,
        participant: Option<ParticipantId>,
    ) -> Result<()> {
        if start >= end {
            return Err(StoreError::Invalid("转录段的时间范围无效"));
        }
        self.update_data(id, |tx| {
            let previous: Vec<(u64, u64, Option<ParticipantId>)> = select(tx,
                "SELECT start_ms, end_ms, participant_id FROM segment_corrections
                 WHERE meeting_id=?1 AND start_ms<?3 AND end_ms>?2", params![id, start, end],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            tx.execute(
                "DELETE FROM segment_corrections WHERE meeting_id=?1 AND start_ms<?3 AND end_ms>?2",
                params![id, start, end],
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO segment_corrections(meeting_id, start_ms, end_ms, participant_id) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (left, right, old_participant) in previous {
                if left < start {
                    insert.execute(params![id, left, start, old_participant])?;
                }
                if right > end {
                    insert.execute(params![id, end, right, old_participant])?;
                }
            }
            insert.execute(params![id, start, end, participant])?;
            realign_words(tx, id)
        })
    }

    pub fn map_speaker(
        &mut self,
        id: MeetingId,
        label: &str,
        participant: Option<ParticipantId>,
    ) -> Result<()> {
        self.update_data(id, |tx| {
            require_speaker(tx, id, label)?;
            if let Some(participant) = participant {
                tx.execute(
                    "INSERT INTO speaker_mappings(meeting_id, speaker_label, participant_id) VALUES (?1, ?2, ?3)
                     ON CONFLICT(meeting_id, speaker_label) DO UPDATE SET participant_id=excluded.participant_id",
                    params![id, label, participant],
                )?;
            } else {
                tx.execute("DELETE FROM speaker_mappings WHERE meeting_id=?1 AND speaker_label=?2", params![id, label])?;
            }
            Ok(())
        })
    }

    pub fn merge_speakers(&mut self, id: MeetingId, source: &str, target: &str) -> Result<()> {
        if source == target {
            return Err(StoreError::Invalid("请选择两个不同的说话人"));
        }
        self.update_data(id, |tx| {
            require_speaker(tx, id, source)?;
            require_speaker(tx, id, target)?;
            tx.execute(
                "UPDATE speaker_merges SET target_label=?3 WHERE meeting_id=?1 AND target_label=?2",
                params![id, source, target],
            )?;
            tx.execute(
                "INSERT INTO speaker_merges(meeting_id, source_label, target_label) VALUES (?1, ?2, ?3)",
                params![id, source, target],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO speaker_mappings(meeting_id, speaker_label, participant_id)
                 SELECT meeting_id, ?3, participant_id FROM speaker_mappings WHERE meeting_id=?1 AND speaker_label=?2",
                params![id, source, target],
            )?;
            tx.execute("DELETE FROM speaker_mappings WHERE meeting_id=?1 AND speaker_label=?2", params![id, source])?;
            realign_words(tx, id)
        })
    }

    pub fn replace_notes(&mut self, id: MeetingId, notes: &[Note]) -> Result<()> {
        self.update_data(id, |tx| {
            tx.execute("DELETE FROM notes WHERE meeting_id=?1", [id])?;
            let mut insert = tx.prepare(
                "INSERT INTO notes(meeting_id, position, at_ms, text) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (position, note) in notes.iter().enumerate() {
                insert.execute(params![id, position, note.at_ms, note.text])?;
            }
            Ok(())
        })
    }

    pub fn set_summary(&mut self, id: MeetingId, summary: Option<&Summary>) -> Result<()> {
        self.update_data(id, |tx| {
            tx.execute("DELETE FROM summary_failures WHERE meeting_id=?1", [id])?;
            if let Some(summary) = summary {
                tx.execute(
                    "INSERT INTO summaries(meeting_id, body_json) VALUES (?1, ?2)
                    ON CONFLICT(meeting_id) DO UPDATE SET body_json=excluded.body_json",
                    params![id, serde_json::to_string(summary)?],
                )?;
            } else {
                tx.execute("DELETE FROM summaries WHERE meeting_id=?1", [id])?;
            }
            Ok(())
        })
    }

    pub fn set_summary_error(&mut self, id: MeetingId, reason: &str) -> Result<()> {
        self.set_summary_failure(id, reason, None)
    }

    pub fn summary_error_detail(&self, id: MeetingId) -> Result<Option<String>> {
        Ok(self
            .connection
            .query_row(
                "SELECT detail FROM summary_failures WHERE meeting_id=?1",
                [id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_summary_failure(
        &mut self,
        id: MeetingId,
        reason: &str,
        detail: Option<&str>,
    ) -> Result<()> {
        self.update_data(id, |tx| {
            tx.execute(
                "INSERT INTO summary_failures(meeting_id, reason, detail) VALUES (?1, ?2, ?3)
                 ON CONFLICT(meeting_id) DO UPDATE SET reason=excluded.reason, detail=excluded.detail",
                params![id, reason, detail],
            )?;
            Ok(())
        })
    }

    pub fn record_export(&self, id: MeetingId, export: &ExportRecord) -> Result<()> {
        self.connection.execute(
            "INSERT INTO exports(meeting_id, filename, created_at_ms) VALUES (?1, ?2, ?3)
            ON CONFLICT(meeting_id, filename) DO UPDATE SET created_at_ms=excluded.created_at_ms",
            params![id, export.filename, export.created_at_ms],
        )?;
        Ok(())
    }

    pub fn delete_meeting(&mut self, id: MeetingId) -> Result<()> {
        self.delete(Some(id))
    }

    pub fn delete_all(&mut self) -> Result<()> {
        self.delete(None)
    }

    fn update_data(
        &mut self,
        id: MeetingId,
        apply: impl FnOnce(&Transaction<'_>) -> Result<()>,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_meeting(&tx, id)?;
        apply(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn delete(&mut self, id: Option<MeetingId>) -> Result<()> {
        self.reconcile_deleted_directories()?;
        let result = (|| {
            let tx = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            for id in select(
                &tx,
                "SELECT id FROM meetings WHERE ?1 IS NULL OR id=?1",
                [id],
                |row| row.get::<_, MeetingId>(0),
            )? {
                let source = self.audio_root.join(format!("meeting-{id}"));
                if source.try_exists()? {
                    fs::rename(
                        source,
                        self.audio_root.join(format!("{DELETED_PREFIX}{id}")),
                    )?;
                }
            }
            File::open(&self.audio_root)?.sync_all()?;
            tx.execute("DELETE FROM meetings WHERE ?1 IS NULL OR id=?1", [id])?;
            tx.commit()?;
            Ok::<(), StoreError>(())
        })();
        // 提交后清理隔离目录，回滚后恢复原路径。重启时可继续处理。
        let cleanup = self.reconcile_deleted_directories();
        result.and(cleanup)
    }

    fn reconcile_deleted_directories(&mut self) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = false;
        for entry in fs::read_dir(&self.audio_root)? {
            let entry = entry?;
            let filename = entry.file_name();
            let Some(id) = filename
                .to_str()
                .and_then(|name| name.strip_prefix(DELETED_PREFIX))
                .and_then(|id| id.parse::<MeetingId>().ok())
                .filter(|id| *id > 0)
            else {
                continue;
            };
            if meeting_exists(&tx, id)? {
                let destination = self.audio_root.join(format!("meeting-{id}"));
                if destination.try_exists()? {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "待恢复的会议目录与现有目录冲突",
                    )
                    .into());
                }
                fs::rename(entry.path(), destination)?;
            } else {
                fs::remove_dir_all(entry.path())?;
            }
            changed = true;
        }
        if changed {
            File::open(&self.audio_root)?.sync_all()?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn select<T>(
    connection: &Connection,
    sql: &str,
    values: impl rusqlite::Params,
    map: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = connection.prepare(sql)?;
    Ok(statement
        .query_map(values, map)?
        .collect::<rusqlite::Result<_>>()?)
}

fn meeting_exists(connection: &Connection, id: MeetingId) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM meetings WHERE id=?1)",
        [id],
        |row| row.get(0),
    )?)
}

fn require_meeting(connection: &Connection, id: MeetingId) -> Result<()> {
    if !meeting_exists(connection, id)? {
        return Err(StoreError::MeetingNotFound(id));
    }
    Ok(())
}

fn read_meeting(row: &Row<'_>) -> rusqlite::Result<Meeting> {
    Ok(Meeting {
        id: row.get(0)?,
        title: row.get(1)?,
        created_at_ms: row.get(2)?,
    })
}

fn read_marks(connection: &Connection, id: MeetingId) -> Result<Vec<SpeakerMark>> {
    select(
        connection,
        "SELECT participant_id, start_ms, end_ms FROM speaker_marks WHERE meeting_id=?1 ORDER BY position",
        [id],
        |row| {
            Ok(SpeakerMark {
                participant: row.get(0)?,
                start_ms: row.get(1)?,
                end_ms: row.get(2)?,
            })
        },
    )
}

fn read_diarization(connection: &Connection, id: MeetingId) -> Result<Vec<DiarizationInterval>> {
    select(
        connection,
        "SELECT speaker_label, start_ms, end_ms, confidence FROM diarization_intervals WHERE meeting_id=?1 ORDER BY position",
        [id],
        |row| {
            Ok(DiarizationInterval {
                speaker_label: row.get(0)?,
                start_ms: row.get(1)?,
                end_ms: row.get(2)?,
                confidence: row.get(3)?,
            })
        },
    )
}

fn read_words(connection: &Connection, id: MeetingId) -> Result<Vec<Word>> {
    let mut statement = connection.prepare(
        "SELECT text, start_ms, end_ms, speaker_participant, speaker_label, attribution, timestamp_precision, asr_flags_json
         FROM words WHERE meeting_id=?1 ORDER BY position")?;
    let mut rows = statement.query([id])?;
    let mut words = Vec::new();
    while let Some(row) = rows.next()? {
        let speaker = row
            .get::<_, Option<ParticipantId>>(3)?
            .map(SpeakerId::Participant)
            .or(row.get::<_, Option<String>>(4)?.map(SpeakerId::Label));
        words.push(Word {
            text: row.get(0)?,
            start_ms: row.get(1)?,
            end_ms: row.get(2)?,
            speaker,
            attribution: match row.get::<_, u8>(5)? {
                1 => Attribution::Manual,
                2 => Attribution::Auto,
                _ => Attribution::Uncertain,
            },
            timestamp_precision: match row.get::<_, u8>(6)? {
                1 => TimestampPrecision::TokenAligned,
                2 => TimestampPrecision::TokenEstimated,
                3 => TimestampPrecision::SegmentEstimated,
                _ => TimestampPrecision::Unknown,
            },
            asr_flags: serde_json::from_str(&row.get::<_, String>(7)?)?,
        });
    }
    Ok(words)
}

fn write_words(tx: &Transaction<'_>, id: MeetingId, words: &[Word]) -> Result<()> {
    tx.execute("DELETE FROM words WHERE meeting_id=?1", [id])?;
    let mut insert = tx.prepare(
        "INSERT INTO words(meeting_id, position, text, start_ms, end_ms, speaker_participant, speaker_label,
         attribution, timestamp_precision, asr_flags_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)")?;
    for (position, word) in words.iter().enumerate() {
        let (participant, label) = match &word.speaker {
            Some(SpeakerId::Participant(id)) => (Some(*id), None),
            Some(SpeakerId::Label(label)) => (None, Some(label)),
            None => (None, None),
        };
        let attribution = match word.attribution {
            Attribution::Manual => 1,
            Attribution::Auto => 2,
            Attribution::Uncertain => 0,
        };
        let precision = match word.timestamp_precision {
            TimestampPrecision::TokenAligned => 1,
            TimestampPrecision::TokenEstimated => 2,
            TimestampPrecision::SegmentEstimated => 3,
            TimestampPrecision::Unknown => 0,
        };
        insert.execute(params![
            id,
            position,
            word.text,
            word.start_ms,
            word.end_ms,
            participant,
            label,
            attribution,
            precision,
            serde_json::to_string(&word.asr_flags)?
        ])?;
    }
    Ok(())
}

fn write_diarization(
    tx: &Transaction<'_>,
    id: MeetingId,
    intervals: &[DiarizationInterval],
) -> Result<()> {
    tx.execute(
        "DELETE FROM diarization_intervals WHERE meeting_id=?1",
        [id],
    )?;
    let mut insert = tx.prepare(
                "INSERT INTO diarization_intervals(meeting_id, position, speaker_label, start_ms, end_ms, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
    for (position, interval) in intervals.iter().enumerate() {
        insert.execute(params![
            id,
            position,
            interval.speaker_label,
            interval.start_ms,
            interval.end_ms,
            interval.confidence
        ])?;
    }
    Ok(())
}

fn merged_diarization(connection: &Connection, id: MeetingId) -> Result<Vec<DiarizationInterval>> {
    let merges: std::collections::HashMap<String, String> = select(
        connection,
        "SELECT source_label, target_label FROM speaker_merges WHERE meeting_id=?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?
    .into_iter()
    .collect();
    let mut intervals = read_diarization(connection, id)?;
    for interval in &mut intervals {
        if let Some(target) = merges.get(&interval.speaker_label) {
            interval.speaker_label.clone_from(target);
        }
    }
    Ok(intervals)
}

fn require_speaker(connection: &Connection, id: MeetingId, label: &str) -> Result<()> {
    if !merged_diarization(connection, id)?
        .iter()
        .any(|interval| interval.speaker_label == label)
    {
        return Err(StoreError::Invalid("找不到该说话人，请刷新会议"));
    }
    Ok(())
}

fn project_words(connection: &Connection, id: MeetingId, words: &mut [Word]) -> Result<()> {
    assign_speakers(
        words,
        &read_marks(connection, id)?,
        &merged_diarization(connection, id)?,
    );
    let corrections: Vec<(u64, u64, Option<ParticipantId>)> = select(
        connection,
        "SELECT start_ms, end_ms, participant_id FROM segment_corrections WHERE meeting_id=?1 ORDER BY start_ms",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    for word in words {
        let middle = word.start_ms + (word.end_ms - word.start_ms) / 2;
        let index = corrections.partition_point(|(start, _, _)| *start <= middle);
        if index > 0 && middle < corrections[index - 1].1 {
            let participant = corrections[index - 1].2;
            word.speaker = participant.map(SpeakerId::Participant);
            word.attribution = if participant.is_some() {
                Attribution::Manual
            } else {
                Attribution::Uncertain
            };
        }
    }
    Ok(())
}

fn write_recording_switch(
    connection: &Connection,
    id: MeetingId,
    at_ms: u64,
    participant: Option<ParticipantId>,
) -> Result<()> {
    connection.execute(
        "INSERT INTO recording_switches(meeting_id, at_ms, participant_id) VALUES (?1, ?2, ?3)
         ON CONFLICT(meeting_id, at_ms) DO UPDATE SET participant_id=excluded.participant_id",
        params![id, at_ms, participant],
    )?;
    Ok(())
}

fn append_recording_marks(tx: &Transaction<'_>, id: MeetingId, duration_ms: u64) -> Result<bool> {
    let switches: Vec<(u64, Option<ParticipantId>)> = select(
        tx,
        "SELECT at_ms, participant_id FROM recording_switches WHERE meeting_id=?1 AND at_ms<?2 ORDER BY at_ms",
        params![id, duration_ms],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut insert = tx.prepare(
        "INSERT INTO speaker_marks(meeting_id, position, participant_id, start_ms, end_ms)
         SELECT ?1, COALESCE(MAX(position)+1,0), ?2, ?3, ?4 FROM speaker_marks WHERE meeting_id=?1",
    )?;
    let mut added = false;
    for (index, (start, participant)) in switches.iter().enumerate() {
        if let Some(participant) = participant {
            let end = switches.get(index + 1).map_or(duration_ms, |next| next.0);
            insert.execute(params![id, participant, start, end])?;
            added = true;
        }
    }
    tx.execute("DELETE FROM recording_switches WHERE meeting_id=?1", [id])?;
    Ok(added)
}

fn realign_words(tx: &Transaction<'_>, id: MeetingId) -> Result<()> {
    let mut words = read_words(tx, id)?;
    project_words(tx, id, &mut words)?;
    write_words(tx, id, &words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PcmSink;
    use crate::audio::{WavChunkWriter, recover};

    fn setup() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("bubo.sqlite"), dir.path().join("audio")).unwrap();
        (dir, store)
    }

    fn interval(speaker_label: &str) -> DiarizationInterval {
        DiarizationInterval {
            speaker_label: speaker_label.into(),
            start_ms: 0,
            end_ms: 100,
            confidence: Some(0.8),
        }
    }

    #[test]
    fn reopens_database_and_realigns_without_losing_manual_marks() {
        let (dir, mut store) = setup();
        let mut meeting = store.create_meeting("立项", 100).unwrap();
        let mut participant = store
            .add_participant(meeting.id, "甲", "#ababab", Some(1))
            .unwrap();
        let marks = [SpeakerMark {
            participant: participant.id,
            start_ms: 0,
            end_ms: 100,
        }];
        store.replace_speaker_marks(meeting.id, &marks).unwrap();
        store
            .replace_diarization(meeting.id, &[interval("A")])
            .unwrap();
        store
            .replace_transcript(meeting.id, vec![Word::new("旧稿", 0, 100)])
            .unwrap();
        let mut new_word = Word::new("新稿", 20, 100);
        new_word.timestamp_precision = TimestampPrecision::TokenAligned;
        new_word.asr_flags = vec![AsrFlag::LowConfidence];
        store
            .replace_transcript(meeting.id, vec![new_word.clone()])
            .unwrap();
        meeting.title = "评审".into();
        store.update_meeting(&meeting).unwrap();
        participant.name = "甲同学".into();
        store.update_participant(&participant).unwrap();
        drop(store);

        let mut reopened =
            Store::open(dir.path().join("bubo.sqlite"), dir.path().join("audio")).unwrap();
        assert_eq!(reopened.list_meetings().unwrap(), [meeting.clone()]);
        let data = reopened.meeting_data(meeting.id).unwrap();
        assert_eq!(data.speaker_marks, marks);
        assert_eq!(data.participants, [participant.clone()]);
        new_word.speaker = Some(SpeakerId::Participant(participant.id));
        new_word.attribution = Attribution::Manual;
        assert_eq!(data.words, [new_word]);

        reopened
            .delete_participant(meeting.id, participant.id)
            .unwrap();
        let data = reopened.meeting_data(meeting.id).unwrap();
        assert!(data.speaker_marks.is_empty());
        assert_eq!(data.words[0].speaker, Some(SpeakerId::Label("A".into())));
        assert_eq!(data.words[0].attribution, Attribution::Auto);
    }

    #[test]
    fn rejects_cross_meeting_marks_and_rolls_back_the_whole_replacement() {
        let (_dir, mut store) = setup();
        let first = store.create_meeting("会议一", 100).unwrap();
        let second = store.create_meeting("会议二", 200).unwrap();
        let a = store
            .add_participant(first.id, "甲", "#ababab", Some(1))
            .unwrap();
        let b = store
            .add_participant(second.id, "乙", "#cdcdcd", Some(1))
            .unwrap();
        let mark = SpeakerMark {
            participant: a.id,
            start_ms: 0,
            end_ms: 100,
        };
        store
            .replace_speaker_marks(first.id, std::slice::from_ref(&mark))
            .unwrap();
        let invalid = SpeakerMark {
            participant: b.id,
            start_ms: 100,
            end_ms: 200,
        };
        assert!(
            store
                .replace_speaker_marks(first.id, &[mark.clone(), invalid])
                .is_err()
        );
        assert_eq!(store.meeting_data(first.id).unwrap().speaker_marks, [mark]);
    }

    #[test]
    fn preserves_manual_recording_marks_and_corrections_across_pipeline_reruns() {
        let (_dir, mut store) = setup();
        let meeting = store.create_meeting("复盘", 100).unwrap().id;
        let first = store
            .add_participant(meeting, "甲", "#aabbcc", Some(1))
            .unwrap()
            .id;
        let second = store
            .add_participant(meeting, "乙", "#ccddee", Some(2))
            .unwrap()
            .id;
        store
            .record_speaker_switch(meeting, 0, Some(first))
            .unwrap();
        store.record_speaker_switch(meeting, 80, None).unwrap();
        let words = vec![
            Word::new("一", 0, 60),
            Word::new("二", 100, 160),
            Word::new("三", 200, 260),
        ];
        let intervals = [
            DiarizationInterval {
                start_ms: 0,
                end_ms: 180,
                ..interval("A")
            },
            DiarizationInterval {
                start_ms: 180,
                end_ms: 300,
                ..interval("B")
            },
        ];
        store
            .apply_pipeline(meeting, 300, "first", words.clone(), &intervals)
            .unwrap();
        store.map_speaker(meeting, "B", Some(second)).unwrap();
        store.merge_speakers(meeting, "B", "A").unwrap();
        store
            .correct_segment(meeting, 100, 160, Some(first))
            .unwrap();

        store
            .apply_pipeline(meeting, 300, "first", words.clone(), &intervals)
            .unwrap();
        let data = store.meeting_data(meeting).unwrap();
        assert_eq!(
            data.speaker_marks,
            [SpeakerMark {
                participant: first,
                start_ms: 0,
                end_ms: 80
            }]
        );
        assert_eq!(data.words[0].speaker, Some(SpeakerId::Participant(first)));
        assert_eq!(data.words[1].speaker, Some(SpeakerId::Participant(first)));
        assert_eq!(data.words[2].speaker, Some(SpeakerId::Label("A".into())));
        assert_eq!(data.speaker_mappings.get("A"), Some(&second));

        store
            .apply_pipeline(meeting, 300, "fresh", words, &intervals)
            .unwrap();
        let data = store.meeting_data(meeting).unwrap();
        assert!(data.speaker_mappings.is_empty());
        assert_eq!(data.words[0].speaker, Some(SpeakerId::Participant(first)));
        assert_eq!(data.words[1].speaker, Some(SpeakerId::Participant(first)));
        assert_eq!(data.words[2].speaker, Some(SpeakerId::Label("B".into())));
    }

    #[test]
    fn deletes_meeting_rows_audio_and_export_cache_with_retry() {
        let (_dir, mut store) = setup();
        let a = store.create_meeting("待删会议", 100).unwrap();
        let b = store.create_meeting("保留会议", 200).unwrap();
        let participant = store
            .add_participant(a.id, "甲", "#ababab", Some(1))
            .unwrap();
        store
            .replace_speaker_marks(
                a.id,
                &[SpeakerMark {
                    participant: participant.id,
                    start_ms: 0,
                    end_ms: 100,
                }],
            )
            .unwrap();
        store
            .replace_transcript(a.id, vec![Word::new("测试", 0, 100)])
            .unwrap();
        store.replace_diarization(a.id, &[interval("A")]).unwrap();
        store
            .replace_notes(
                a.id,
                &[Note {
                    at_ms: Some(100),
                    text: "笔记".into(),
                }],
            )
            .unwrap();
        let summary = Summary {
            overview: vec![SummaryItem {
                text: "概要".into(),
                speaker: None,
                citations: vec![Citation {
                    start_ms: 0,
                    end_ms: 100,
                    speaker: None,
                    verified: true,
                }],
            }],
            ..Summary::default()
        };
        store.set_summary(a.id, Some(&summary)).unwrap();
        let export = ExportRecord {
            filename: "record.md".into(),
            created_at_ms: 100,
        };
        store.record_export(a.id, &export).unwrap();

        let directory = store.meeting_directory(a.id).unwrap();
        let mut writer = WavChunkWriter::create(&directory).unwrap();
        writer.write_pcm(&[3; 1600]).unwrap();
        writer.finish().unwrap();
        assert_eq!(recover(&directory).unwrap().total_duration_ms, 100);
        fs::create_dir(directory.join("exports")).unwrap();
        fs::write(directory.join("exports/record.md"), "测试").unwrap();
        let snapshot = store.meeting_data(a.id).unwrap();
        assert_eq!(snapshot.summary, Some(summary));
        assert_eq!(snapshot.exports, [export]);

        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_delete BEFORE DELETE ON meetings
            BEGIN SELECT RAISE(ABORT, '模拟事务失败'); END;",
            )
            .unwrap();
        assert!(store.delete_meeting(a.id).is_err());
        assert!(directory.join("exports/record.md").is_file());
        assert_eq!(store.meeting_data(a.id).unwrap(), snapshot);
        store
            .connection
            .execute_batch("DROP TRIGGER fail_delete;")
            .unwrap();

        store.delete_meeting(a.id).unwrap();
        store.delete_meeting(a.id).unwrap();
        assert!(!directory.exists());
        for table in [
            "participants",
            "words",
            "speaker_marks",
            "diarization_intervals",
            "notes",
            "summaries",
            "exports",
        ] {
            let count: u64 = store
                .connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "{table}");
        }
        assert_eq!(store.list_meetings().unwrap(), [b]);
        store.delete_all().unwrap();
        assert!(store.list_meetings().unwrap().is_empty());
    }

    #[test]
    fn startup_recovers_interrupted_deletions_before_and_after_commit() {
        let (dir, store) = setup();
        let present = store.create_meeting("事务待回滚", 100).unwrap();
        let absent = store.create_meeting("事务已提交", 200).unwrap();
        for meeting in [&present, &absent] {
            let staged = store
                .audio_root
                .join(format!("{DELETED_PREFIX}{}", meeting.id));
            fs::create_dir(&staged).unwrap();
            fs::write(staged.join("manifest.json"), "{}").unwrap();
        }
        store
            .connection
            .execute("DELETE FROM meetings WHERE id=?1", [absent.id])
            .unwrap();
        drop(store);

        let store = Store::open(dir.path().join("bubo.sqlite"), dir.path().join("audio")).unwrap();
        assert!(
            store
                .meeting_directory(present.id)
                .unwrap()
                .join("manifest.json")
                .is_file()
        );
        assert_eq!(fs::read_dir(&store.audio_root).unwrap().count(), 1);
    }
}
