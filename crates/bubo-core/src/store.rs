//! SQLite 负责结构化数据，独立的会议目录容纳音频与导出缓存。

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::align::assign_speakers;
use crate::audio::{self, AudioManifest, RecordingHealth};
use crate::model::*;
use crate::question::{MeetingQuestion, PreparedQuestion, QuestionAnswer, QuestionError};

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/001_initial.sql"),
    include_str!("../migrations/002_corrections.sql"),
    include_str!("../migrations/003_summary_failures.sql"),
    include_str!("../migrations/004_summary_details_and_glossary.sql"),
    include_str!("../migrations/005_meeting_titles_and_speaker_source.sql"),
    include_str!("../migrations/006_speech_processing.sql"),
    include_str!("../migrations/007_meeting_questions.sql"),
];
const DELETED_PREFIX: &str = ".deleted-meeting-";
const DEFAULT_TITLE_PATTERN: &str =
    "[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9] [0-9][0-9]:[0-9][0-9] 会议";
pub const SPEAKER_COLORS: [&str; 9] = [
    "#536a48", "#997246", "#79658e", "#417c84", "#995c5b", "#5d6e90", "#8b663d", "#615a89",
    "#5d7270",
];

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
    #[error("无法核对原录音，已保护原转录。请恢复原录音后重新打开会议，或新建会议导入其他音频。")]
    TranscriptAudioMismatch,
    #[error("{0}")]
    Invalid(&'static str),
    #[error(transparent)]
    Question(#[from] QuestionError),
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

impl MeetingData {
    pub fn next_participant_style(&self) -> (&'static str, Option<u8>) {
        let shortcut = (1..=9).find(|number| {
            !self
                .participants
                .iter()
                .any(|person| person.shortcut == Some(*number))
        });
        let index = shortcut.map_or(self.participants.len(), |number| usize::from(number - 1));
        (SPEAKER_COLORS[index % SPEAKER_COLORS.len()], shortcut)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechStageState {
    Pending = 0,
    Completed = 1,
    Failed = 2,
    Cancelled = 3,
    Protected = 4,
}

impl SpeechStageState {
    fn read(row: &Row<'_>, column: usize) -> rusqlite::Result<Self> {
        match row.get::<_, u8>(column)? {
            0 => Ok(Self::Pending),
            1 => Ok(Self::Completed),
            2 => Ok(Self::Failed),
            3 => Ok(Self::Cancelled),
            4 => Ok(Self::Protected),
            _ => Err(rusqlite::Error::InvalidQuery),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct SpeechStatus {
    pub asr: SpeechStageState,
    pub diarization: SpeechStageState,
    pub has_saved_transcript: bool,
    pub has_cluster_choices: bool,
}

#[cfg(feature = "speech")]
pub(crate) struct SeparationInput {
    pub revision: i64,
    pub has_words: bool,
    pub replacing_single_group: bool,
}

type SegmentCorrection = (u64, u64, Option<ParticipantId>);

#[derive(Clone, Copy, Serialize)]
pub struct SegmentRange {
    pub start_ms: u64,
    pub end_ms: u64,
}

struct SegmentUndo {
    meeting: MeetingId,
    range: SegmentRange,
    before: Vec<SegmentCorrection>,
    after: Vec<SegmentCorrection>,
    previous_words: Vec<Word>,
}

pub struct Store {
    segment_undo: Option<SegmentUndo>,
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
            segment_undo: None,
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
        self.insert_meeting(Some(title), created_at_ms)
    }

    pub fn create_default_meeting(&self, created_at_ms: u64) -> Result<Meeting> {
        self.insert_meeting(None, created_at_ms)
    }

    fn insert_meeting(&self, title: Option<&str>, created_at_ms: u64) -> Result<Meeting> {
        Ok(self.connection.query_row(
            "INSERT INTO meetings(title, created_at_ms, title_source)
             VALUES (COALESCE(?1, strftime('%Y-%m-%d %H:%M', ?2 / 1000, 'unixepoch', 'localtime') || ' 会议'),
                     ?2, CASE WHEN ?1 IS NULL THEN 'auto' ELSE 'manual' END)
             RETURNING id, title, created_at_ms, title_source",
            params![title, created_at_ms],
            read_meeting,
        )?)
    }

    pub fn rename_meeting(&self, id: MeetingId, title: &str) -> Result<Meeting> {
        self.connection
            .query_row(
                "UPDATE meetings SET title=?2, title_source='manual' WHERE id=?1
                 RETURNING id, title, created_at_ms, title_source",
                params![id, title],
                read_meeting,
            )
            .optional()?
            .ok_or(StoreError::MeetingNotFound(id))
    }

    pub fn list_meetings(&self) -> Result<Vec<Meeting>> {
        select(
            &self.connection,
            "SELECT id, title, created_at_ms, title_source FROM meetings ORDER BY created_at_ms DESC, id DESC",
            [],
            read_meeting,
        )
    }

    pub fn update_meeting(&self, meeting: &Meeting) -> Result<()> {
        if self.connection.execute(
            "UPDATE meetings SET title_source=CASE WHEN title<>?1 THEN 'manual' ELSE title_source END,
             title=?1, created_at_ms=?2 WHERE id=?3",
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

    pub fn inspect_meeting_audio(&self, id: MeetingId) -> Result<(AudioManifest, RecordingHealth)> {
        let directory = self.meeting_directory(id)?;
        let (manifest, health) = match audio::inspect_recording(&directory) {
            Ok(result) => result,
            // Keep the document readable if the recorded files are inaccessible.
            Err(error) => {
                if !covers_transcript(&self.connection, id, &AudioManifest::default())? {
                    return Ok((
                        AudioManifest::default(),
                        RecordingHealth::TranscriptMismatch,
                    ));
                }
                return Err(error.into());
            }
        };
        if !covers_transcript(&self.connection, id, &manifest)? {
            return Ok((manifest, RecordingHealth::TranscriptMismatch));
        }
        Ok((manifest, health))
    }

    pub fn new_recording_directory(&self, id: MeetingId) -> Result<PathBuf> {
        let directory = self.meeting_directory(id)?;
        audio::require_empty_recording(&directory)?;
        // A missing directory does not make a transcribed meeting empty.
        require_transcript_audio(&self.connection, id, &AudioManifest::default())?;
        Ok(directory)
    }

    pub fn meeting_data(&mut self, id: MeetingId) -> Result<MeetingData> {
        let tx = self.connection.transaction()?;
        let meeting = tx
            .query_row(
                "SELECT id, title, created_at_ms, title_source FROM meetings WHERE id=?1",
                [id],
                read_meeting,
            )
            .optional()?
            .ok_or(StoreError::MeetingNotFound(id))?;
        let participants = select(
            &tx,
            "SELECT id, meeting_id, name, color, shortcut, source FROM participants WHERE meeting_id=?1 ORDER BY id",
            [id],
            |row| {
                Ok(Participant {
                    id: row.get(0)?,
                    meeting_id: row.get(1)?,
                    name: row.get(2)?,
                    color: row.get(3)?,
                    shortcut: row.get(4)?,
                    source: NameSource::from_column(row.get_ref(5)?.as_str()?),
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
        let id = insert_participant(&self.connection, meeting_id, name, color, shortcut)?;
        Ok(Participant {
            id,
            meeting_id,
            name: name.into(),
            color: color.into(),
            shortcut,
            source: NameSource::Manual,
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
            tx.execute("DELETE FROM speech_processing WHERE meeting_id=?1", [id])?;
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
    ) -> Result<Participant> {
        if !(1..=9).contains(&shortcut) {
            return Err(StoreError::Invalid("无效的发言人编号"));
        }
        let color = SPEAKER_COLORS[usize::from(shortcut - 1) % SPEAKER_COLORS.len()];
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO participants(meeting_id, name, color, shortcut) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(meeting_id, shortcut) DO NOTHING",
            params![id, format!("发言人 {shortcut}"), color, shortcut],
        )?;
        let participant = tx.query_row(
            "SELECT id, name, color, source FROM participants WHERE meeting_id=?1 AND shortcut=?2",
            params![id, shortcut],
            |row| {
                Ok(Participant {
                    id: row.get(0)?,
                    meeting_id: id,
                    name: row.get(1)?,
                    color: row.get(2)?,
                    shortcut: Some(shortcut),
                    source: NameSource::from_column(row.get_ref(3)?.as_str()?),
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

    pub fn speech_status(&self, id: MeetingId) -> Result<Option<SpeechStatus>> {
        self.connection.query_row(
            "SELECT asr, diarization, transcript_revision > 0 FROM speech_processing WHERE meeting_id=?1",
            [id],
            |row| Ok(SpeechStatus {
                asr: SpeechStageState::read(row, 0)?,
                diarization: SpeechStageState::read(row, 1)?,
                has_saved_transcript: row.get(2)?,
                has_cluster_choices: has_cluster_choices(&self.connection, id)?,
            }),
        ).optional().map_err(StoreError::from)
    }

    #[cfg(feature = "speech")]
    pub(crate) fn start_asr(&mut self, id: MeetingId, manifest: &AudioManifest) -> Result<()> {
        self.update_data(id, |tx| {
            require_transcript_audio(tx, id, manifest)?;
            tx.execute(
                "INSERT INTO speech_processing(meeting_id, asr, diarization) VALUES (?1, 0, 0)
                 ON CONFLICT(meeting_id) DO UPDATE SET asr=0",
                [id],
            )?;
            Ok(())
        })
    }

    #[cfg(feature = "speech")]
    pub(crate) fn finish_asr_without_result(
        &mut self,
        id: MeetingId,
        state: SpeechStageState,
    ) -> Result<()> {
        self.update_data(id, |tx| {
            tx.execute(
                "UPDATE speech_processing SET asr=?2 WHERE meeting_id=?1 AND asr=0",
                params![id, state as u8],
            )?;
            Ok(())
        })
    }

    #[cfg(feature = "speech")]
    pub(crate) fn save_asr(
        &mut self,
        id: MeetingId,
        manifest: &AudioManifest,
        mut words: Vec<Word>,
        glossary: &[String],
    ) -> Result<SpeechStageState> {
        self.update_data(id, |tx| {
            require_transcript_audio(tx, id, manifest)?;
            let protected = has_cluster_choices(tx, id)?;
            let separation = if protected {
                SpeechStageState::Protected
            } else {
                write_diarization(tx, id, &[])?;
                SpeechStageState::Pending
            };
            tx.execute("UPDATE meetings SET glossary_json=?2 WHERE id=?1",
                params![id, serde_json::to_string(glossary)?])?;
            append_recording_marks(tx, id, manifest.total_duration_ms)?;
            project_words(tx, id, &mut words)?;
            write_words(tx, id, &words)?;
            let saved = tx.execute(
                "UPDATE speech_processing
                 SET transcript_revision=transcript_revision+1, audio_manifest=?2, asr=1, diarization=?3
                 WHERE meeting_id=?1 AND asr=0",
                params![id, serde_json::to_string(manifest)?, separation as u8],
            )?;
            if saved != 1 {
                return Err(StoreError::Invalid("转录处理已更新，请重新打开会议"));
            }
            Ok(separation)
        })
    }

    #[cfg(feature = "speech")]
    pub(crate) fn start_separation(
        &mut self,
        id: MeetingId,
        manifest: &AudioManifest,
        expected_speakers: Option<u8>,
    ) -> Result<SeparationInput> {
        self.update_data(id, |tx| {
            let saved: Option<(i64, String, SpeechStageState, bool)> = tx
                .query_row(
                    "SELECT transcript_revision, audio_manifest, diarization,
                        EXISTS(SELECT 1 FROM words WHERE meeting_id=?1)
                 FROM speech_processing WHERE meeting_id=?1 AND transcript_revision > 0",
                    [id],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            SpeechStageState::read(row, 2)?,
                            row.get(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((revision, saved_audio, state, has_words)) = saved else {
                return Err(StoreError::Invalid(
                    "此会议没有可用于单独分离的已保存转录，请先转录",
                ));
            };
            if serde_json::from_str::<AudioManifest>(&saved_audio)? != *manifest {
                return Err(StoreError::Invalid("音频与已保存的转录不一致，请重新转录"));
            }
            if state == SpeechStageState::Protected || has_cluster_choices(tx, id)? {
                return Err(StoreError::Invalid(
                    "为保留已命名、指派或合并的分组，不能自动替换现有分组",
                ));
            }
            // A failed or interrupted regroup can still have the last usable draft.
            // Keep it in place until finish_separation commits a replacement.
            let groups: usize = tx.query_row(
                "SELECT COUNT(DISTINCT speaker_label) FROM diarization_intervals WHERE meeting_id=?1",
                [id],
                |row| row.get(0),
            )?;
            if groups > 0 || state == SpeechStageState::Completed {
                if groups != 1 || !has_words || !matches!(expected_speakers, Some(2..)) {
                    return Err(StoreError::Invalid(
                        "仅可为单个自动分组重新分离，请填写至少 2 人",
                    ));
                }
            }
            tx.execute(
                "UPDATE speech_processing SET diarization=0 WHERE meeting_id=?1",
                [id],
            )?;
            Ok(SeparationInput {
                revision,
                has_words,
                replacing_single_group: groups == 1,
            })
        })
    }

    #[cfg(feature = "speech")]
    pub(crate) fn finish_separation(
        &mut self,
        id: MeetingId,
        revision: i64,
        result: std::result::Result<&[DiarizationInterval], SpeechStageState>,
    ) -> Result<()> {
        self.update_data(id, |tx| {
            let state = result
                .as_ref()
                .map_or_else(|state| *state, |_| SpeechStageState::Completed);
            let saved = tx.execute(
                "UPDATE speech_processing SET diarization=?3
                 WHERE meeting_id=?1 AND transcript_revision=?2 AND diarization=0",
                params![id, revision, state as u8],
            )?;
            if saved != 1 {
                return Err(StoreError::Invalid(
                    "分离结果对应的转录已经更新，请重新打开会议",
                ));
            }
            if let Ok(intervals) = result {
                if has_cluster_choices(tx, id)? {
                    return Err(StoreError::Invalid("发言人分组已手动修改，已保留现有分组"));
                }
                write_diarization(tx, id, intervals)?;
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
            tx.execute("DELETE FROM speech_processing WHERE meeting_id=?1", [id])?;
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

    pub fn correct_transcript_segment(
        &mut self,
        id: MeetingId,
        start: u64,
        end: u64,
        participant: Option<ParticipantId>,
    ) -> Result<()> {
        self.checked_turn(id, start, end)?;
        self.correct_segment(id, start, end, participant)
    }

    /// Create the roster entry and the attribution in one transaction. Undo is
    /// scoped to the turn: later turns may already refer to the new person.
    pub fn name_transcript_segment(
        &mut self,
        id: MeetingId,
        start: u64,
        end: u64,
        name: &str,
    ) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(StoreError::Invalid("姓名不能为空"));
        }
        let data = self.checked_turn(id, start, end)?;
        if data
            .participants
            .iter()
            .any(|person| person.name.trim() == name)
        {
            return Err(StoreError::Invalid(
                "名单中已有同名发言人，请从名单选择或填写不同的称呼",
            ));
        }
        let (color, shortcut) = data.next_participant_style();
        self.correct_segment_with(id, start, end, |tx| {
            insert_participant(tx, id, name, color, shortcut).map(Some)
        })
    }

    fn checked_turn(&mut self, id: MeetingId, start: u64, end: u64) -> Result<MeetingData> {
        let data = self.meeting_data(id)?;
        let segments = crate::export::transcript(&data);
        if segments
            .iter()
            .filter(|turn| turn.start_ms < end && start < turn.end_ms)
            .count()
            != 1
            || !segments
                .iter()
                .any(|turn| turn.start_ms == start && turn.end_ms == end)
        {
            return Err(StoreError::Invalid("只可修正当前转录稿中时间不重叠的一段"));
        }
        Ok(data)
    }

    pub fn correct_segment(
        &mut self,
        id: MeetingId,
        start: u64,
        end: u64,
        participant: Option<ParticipantId>,
    ) -> Result<()> {
        self.correct_segment_with(id, start, end, |_| Ok(participant))
    }

    fn correct_segment_with(
        &mut self,
        id: MeetingId,
        start: u64,
        end: u64,
        resolve: impl FnOnce(&Transaction<'_>) -> Result<Option<ParticipantId>>,
    ) -> Result<()> {
        if start >= end {
            return Err(StoreError::Invalid("转录段的时间范围无效"));
        }
        let undo = self.update_data(id, |tx| {
            let participant = resolve(tx)?;
            let before = read_corrections(tx, id, start, end)?;
            let previous_words = words_in_range(tx, id, start, end)?;
            let mut after = vec![(start, end, participant)];
            for &(left, right, old_participant) in &before {
                if left < start {
                    after.push((left, start, old_participant));
                }
                if right > end {
                    after.push((end, right, old_participant));
                }
            }
            after.sort_by_key(|row| row.0);
            replace_corrections(tx, id, start, end, &after)?;
            Ok(SegmentUndo {
                meeting: id,
                range: SegmentRange {
                    start_ms: start,
                    end_ms: end,
                },
                before,
                after,
                previous_words,
            })
        })?;
        self.segment_undo = Some(undo);
        Ok(())
    }

    pub fn last_segment_correction(&self, id: MeetingId) -> Option<SegmentRange> {
        self.segment_undo
            .as_ref()
            .filter(|undo| undo.meeting == id)
            .map(|undo| undo.range)
    }

    pub fn undo_segment_correction(&mut self, id: MeetingId) -> Result<()> {
        let Some(undo) = self.segment_undo.take() else {
            return Err(StoreError::Invalid("没有可撤销的逐段修正"));
        };
        if undo.meeting != id {
            self.segment_undo = Some(undo);
            return Err(StoreError::Invalid("没有可撤销的逐段修正"));
        }
        let left = undo.after[0].0;
        let right = undo.after.last().unwrap().1;
        let result = self.update_data(id, |tx| {
            let changed = StoreError::Invalid("转录或发言人归属已经更新，无法安全撤销此修正");
            if read_corrections(tx, id, left, right)? != undo.after {
                return Err(changed);
            }
            replace_corrections(tx, id, left, right, &undo.before)?;
            if words_in_range(tx, id, undo.range.start_ms, undo.range.end_ms)?
                != undo.previous_words
            {
                return Err(changed);
            }
            Ok(())
        });
        if result.is_err() {
            self.segment_undo = Some(undo);
        }
        result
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
                assign_cluster(tx, id, label, participant)?;
            } else {
                tx.execute(
                    "DELETE FROM speaker_mappings WHERE meeting_id=?1 AND speaker_label=?2",
                    params![id, label],
                )?;
            }
            Ok(())
        })
    }

    pub fn rename_speaker(&mut self, id: MeetingId, label: &str, name: &str) -> Result<()> {
        self.update_data(id, |tx| {
            require_speaker(tx, id, label)?;
            let participant: Option<ParticipantId> = tx.query_row(
                "SELECT participant_id FROM speaker_mappings WHERE meeting_id=?1 AND speaker_label=?2",
                params![id, label],
                |row| row.get(0),
            ).optional()?;
            if let Some(participant) = participant {
                tx.execute("UPDATE participants SET name=?3 WHERE meeting_id=?1 AND id=?2",
                    params![id, participant, name])?;
            } else {
                let count: usize = tx.query_row(
                    "SELECT count(*) FROM participants WHERE meeting_id=?1", [id], |row| row.get(0),
                )?;
                tx.execute(
                    "INSERT INTO participants(meeting_id, name, color, source) VALUES (?1, ?2, ?3, 'auto')",
                    params![id, name, SPEAKER_COLORS[count % SPEAKER_COLORS.len()]],
                )?;
                assign_cluster(tx, id, label, tx.last_insert_rowid())?;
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

    /// The desktop editor owns only untimed text. Avoid loading the full
    /// transcript or rewriting timestamped notes on each local save.
    pub fn save_manual_notes(&mut self, id: MeetingId, text: &str) -> Result<()> {
        self.update_data(id, |tx| {
            tx.execute("DELETE FROM notes WHERE meeting_id=?1 AND at_ms IS NULL", [id])?;
            if !text.trim().is_empty() {
                tx.execute(
                    "INSERT INTO notes(meeting_id, position, at_ms, text)
                     SELECT ?1, COALESCE(MAX(position) + 1, 0), NULL, ?2 FROM notes WHERE meeting_id=?1",
                    params![id, text],
                )?;
            }
            Ok(())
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

    pub fn meeting_questions(&self, id: MeetingId) -> Result<Vec<MeetingQuestion>> {
        let rows = select(
            &self.connection,
            "SELECT id, question, answer_json FROM meeting_questions WHERE meeting_id=?1 ORDER BY id",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?)),
        )?;
        rows.into_iter()
            .map(|(id, question, body)| {
                Ok(MeetingQuestion {
                    id,
                    question,
                    answer: serde_json::from_str(&body)?,
                })
            })
            .collect()
    }

    pub fn question_saved(&self, meeting: MeetingId, request_id: &str) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM meeting_questions WHERE meeting_id=?1 AND request_id=?2)",
            params![meeting, request_id],
            |row| row.get(0),
        )?)
    }

    pub fn save_meeting_question(
        &mut self,
        id: MeetingId,
        question: &PreparedQuestion,
        answer: &QuestionAnswer,
    ) -> Result<()> {
        // Desktop owns the database through one Store mutex and the app data lock.
        let current = self.meeting_data(id)?;
        question.verify_selection(&crate::export::transcript(&current))?;
        self.update_data(id, |tx| {
            tx.execute(
                "INSERT INTO meeting_questions(meeting_id, request_id, question, answer_json) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(meeting_id, request_id) DO NOTHING",
                params![id, question.request_id, question.question, serde_json::to_string(answer)?],
            )?;
            Ok(())
        })
    }

    pub fn set_summary(&mut self, id: MeetingId, summary: Option<&Summary>) -> Result<()> {
        self.update_data(id, |tx| {
            tx.execute("DELETE FROM summary_failures WHERE meeting_id=?1", [id])?;
            if let Some(summary) = summary {
                if let Some(title) = &summary.title
                    && !valid_summary_title(title)
                {
                    return Err(StoreError::Invalid("纪要标题须为 1–20 个字"));
                }
                tx.execute(
                    "INSERT INTO summaries(meeting_id, body_json) VALUES (?1, ?2)
                    ON CONFLICT(meeting_id) DO UPDATE SET body_json=excluded.body_json",
                    params![id, serde_json::to_string(summary)?],
                )?;
                if let Some(title) = &summary.title {
                    tx.execute(
                        "UPDATE meetings SET title=?2 WHERE id=?1 AND title_source='auto' AND title GLOB ?3",
                        params![id, title.trim(), DEFAULT_TITLE_PATTERN],
                    )?;
                }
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

    fn update_data<T>(
        &mut self,
        id: MeetingId,
        apply: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        require_meeting(&tx, id)?;
        let result = apply(&tx)?;
        tx.commit()?;
        Ok(result)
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

// The disk manifest can lag a published WAV or disappear with the audio.
// Compare against SQLite's last successful ASR instead. Additional recovered
// chunks are fine, but every previously transcribed chunk must still be present.
fn covers_transcript(db: &Connection, id: MeetingId, audio: &AudioManifest) -> Result<bool> {
    let saved: Option<Option<String>> = db.query_row(
        "SELECT audio_manifest FROM speech_processing WHERE meeting_id=?1 AND transcript_revision > 0",
        [id], |row| row.get(0),
    ).optional()?;
    Ok(match saved {
        None => true,
        Some(Some(json)) => serde_json::from_str::<AudioManifest>(&json)
            .is_ok_and(|saved| !saved.chunks.is_empty() && audio.chunks.starts_with(&saved.chunks)),
        Some(None) => false,
    })
}

fn require_transcript_audio(db: &Connection, id: MeetingId, audio: &AudioManifest) -> Result<()> {
    if !covers_transcript(db, id, audio)? {
        return Err(StoreError::TranscriptAudioMismatch);
    }
    Ok(())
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
        title_source: NameSource::from_column(row.get_ref(3)?.as_str()?),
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

fn assign_cluster(
    tx: &Transaction<'_>,
    id: MeetingId,
    label: &str,
    participant: ParticipantId,
) -> Result<()> {
    tx.execute(
        "INSERT INTO speaker_mappings(meeting_id, speaker_label, participant_id) VALUES (?1, ?2, ?3)
         ON CONFLICT(meeting_id, speaker_label) DO UPDATE SET participant_id=excluded.participant_id",
        params![id, label, participant],
    )?;
    Ok(())
}

fn has_cluster_choices(connection: &Connection, id: MeetingId) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM speaker_mappings WHERE meeting_id=?1)
             OR EXISTS(SELECT 1 FROM speaker_merges WHERE meeting_id=?1)",
        [id],
        |row| row.get(0),
    )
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

fn words_in_range(
    connection: &Connection,
    id: MeetingId,
    start: u64,
    end: u64,
) -> Result<Vec<Word>> {
    Ok(read_words(connection, id)?
        .into_iter()
        .filter(|word| {
            let middle = word.start_ms + (word.end_ms - word.start_ms) / 2;
            (start..end).contains(&middle)
        })
        .collect())
}

fn insert_participant(
    db: &Connection,
    meeting: MeetingId,
    name: &str,
    color: &str,
    shortcut: Option<u8>,
) -> Result<ParticipantId> {
    db.execute(
        "INSERT INTO participants(meeting_id, name, color, shortcut) VALUES (?1, ?2, ?3, ?4)",
        params![meeting, name, color, shortcut],
    )?;
    Ok(db.last_insert_rowid())
}

fn read_corrections(
    connection: &Connection,
    id: MeetingId,
    start: u64,
    end: u64,
) -> Result<Vec<SegmentCorrection>> {
    select(
        connection,
        "SELECT start_ms, end_ms, participant_id FROM segment_corrections
         WHERE meeting_id=?1 AND start_ms<?3 AND end_ms>?2 ORDER BY start_ms",
        params![id, start, end],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
}

fn replace_corrections(
    tx: &Transaction<'_>,
    id: MeetingId,
    start: u64,
    end: u64,
    corrections: &[SegmentCorrection],
) -> Result<()> {
    tx.execute(
        "DELETE FROM segment_corrections WHERE meeting_id=?1 AND start_ms<?3 AND end_ms>?2",
        params![id, start, end],
    )?;
    let mut insert = tx.prepare(
        "INSERT INTO segment_corrections(meeting_id, start_ms, end_ms, participant_id) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for &(left, right, participant) in corrections {
        insert.execute(params![id, left, right, participant])?;
    }
    realign_words(tx, id)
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

    #[test]
    fn manual_notes_roll_back_on_write_failure_and_export_only_the_intended_meeting() {
        let (dir, mut store) = setup();
        let a = store.create_meeting("甲场", 1).unwrap().id;
        let b = store.create_meeting("乙场", 2).unwrap().id;
        let timed = Note {
            at_ms: Some(500),
            text: "保留时间标记".into(),
        };
        store
            .replace_notes(
                a,
                &[
                    Note {
                        at_ms: None,
                        text: "甲原稿".into(),
                    },
                    timed.clone(),
                ],
            )
            .unwrap();
        store.save_manual_notes(b, "別の会議").unwrap();
        let original = store.meeting_data(a).unwrap();
        let other = store.meeting_data(b).unwrap();
        store
            .connection
            .execute_batch(
                "CREATE TEMP TRIGGER reject_note BEFORE INSERT ON notes
             BEGIN SELECT RAISE(ABORT, 'injected note failure'); END;",
            )
            .unwrap();
        assert!(matches!(
            store.save_manual_notes(a, "未写入"),
            Err(StoreError::Sql(_))
        ));
        assert_eq!(store.meeting_data(a).unwrap(), original);
        drop(store);

        let reopen =
            || Store::open(dir.path().join("bubo.sqlite"), dir.path().join("audio")).unwrap();
        let mut store = reopen();
        assert_eq!(store.meeting_data(a).unwrap(), original);
        let text = "甲草稿：金曜は候補";
        store.save_manual_notes(a, text).unwrap();
        drop(store);
        let mut store = reopen();
        let saved = store.meeting_data(a).unwrap();
        assert_eq!(
            saved.notes,
            [
                timed.clone(),
                Note {
                    at_ms: None,
                    text: text.into()
                }
            ]
        );
        let path = dir.path().join("notes.txt");
        crate::export::ExportFormat::Txt
            .save(&saved, &path)
            .unwrap();
        let exported = fs::read_to_string(path).unwrap();
        assert!(exported.contains(text) && exported.contains(&timed.text));
        assert!(!exported.contains("別の会議") && !exported.contains("甲原稿"));
        store.save_manual_notes(a, "   ").unwrap();
        assert_eq!(store.meeting_data(a).unwrap().notes, [timed]);
        assert_eq!(store.meeting_data(b).unwrap(), other);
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
    fn summary_replaces_a_default_title_once_but_never_a_manually_saved_title() {
        let (_dir, mut store) = setup();
        let automatic = store.create_default_meeting(1_796_781_600_000).unwrap();
        let manual = store.create_default_meeting(1_796_781_660_000).unwrap();
        assert_eq!(automatic.title_source, NameSource::Auto);
        assert!(
            regex::Regex::new(r"^\d{4}-\d{2}-\d{2} \d{2}:\d{2} 会议$")
                .unwrap()
                .is_match(&automatic.title)
        );
        assert_ne!(automatic.title, manual.title);
        let manual = store.rename_meeting(manual.id, &manual.title).unwrap();
        assert_eq!(manual.title_source, NameSource::Manual);

        let mut summary = Summary {
            title: Some("项目进展".into()),
            ..Summary::default()
        };
        store.set_summary(automatic.id, Some(&summary)).unwrap();
        store.set_summary(manual.id, Some(&summary)).unwrap();
        assert_eq!(
            store.list_meetings().unwrap(),
            [
                manual.clone(),
                Meeting {
                    title: "项目进展".into(),
                    ..automatic.clone()
                }
            ]
        );
        summary.title = Some("最新项目进展".into());
        store.set_summary(automatic.id, Some(&summary)).unwrap();
        let view = store.meeting_data(automatic.id).unwrap();
        assert_eq!(view.meeting.title, "项目进展");
        assert_eq!(view.summary, Some(summary));
        assert_eq!(store.meeting_data(manual.id).unwrap().meeting, manual);
    }

    #[test]
    fn migrates_placeholder_titles_using_creation_time_and_loads_old_summary_json() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("bubo.sqlite");
        let connection = Connection::open(&database).unwrap();
        for migration in &MIGRATIONS[..4] {
            connection.execute_batch(migration).unwrap();
        }
        connection.execute_batch(
            "PRAGMA user_version=4;
             INSERT INTO meetings(title, created_at_ms) VALUES ('周会', 1000), ('未命名会议', 2000), (' ', 63000);
             INSERT INTO summaries(meeting_id, body_json) VALUES
             (1, '{\"overview\":[],\"topics\":[],\"viewpoints\":[],\"conclusions\":[],\"actions\":[],\"open_questions\":[]}');"
        ).unwrap();
        drop(connection);

        let mut store = Store::open(database, dir.path().join("audio")).unwrap();
        let meetings = store.list_meetings().unwrap();
        for legacy in &meetings[..2] {
            let expected = store.create_default_meeting(legacy.created_at_ms).unwrap();
            assert_eq!(legacy.title, expected.title);
            assert_eq!(legacy.title_source, NameSource::Auto);
        }
        assert_ne!(meetings[0].title, meetings[1].title);
        assert_eq!(meetings[2].title, "周会");
        assert_eq!(meetings[2].title_source, NameSource::Manual);
        assert_eq!(store.meeting_data(1).unwrap().summary.unwrap().title, None);
    }

    #[test]
    fn recording_creates_and_reuses_all_nine_slots() {
        let (_dir, mut store) = setup();
        let meeting = store.create_default_meeting(100).unwrap().id;
        for shortcut in 1..=9 {
            let speaker = store
                .record_shortcut_switch(meeting, u64::from(shortcut) * 100, shortcut)
                .unwrap();
            assert_eq!(speaker.name, format!("发言人 {shortcut}"));
            assert_eq!(speaker.color, SPEAKER_COLORS[usize::from(shortcut - 1)]);
            assert_eq!(speaker.shortcut, Some(shortcut));
            assert_eq!(speaker.source, NameSource::Manual);
        }
        let before = store.meeting_data(meeting).unwrap().participants;
        let mut ninth = before[8].clone();
        ninth.name = "小周".into();
        store.update_participant(&ninth).unwrap();
        assert_eq!(
            store.record_shortcut_switch(meeting, 1000, 9).unwrap(),
            ninth
        );
        for bad in [0, 10] {
            assert!(store.record_shortcut_switch(meeting, 1100, bad).is_err());
        }
        assert_eq!(store.meeting_data(meeting).unwrap().participants.len(), 9);
        let switches = store.recording_switches(meeting).unwrap();
        assert_eq!(switches.len(), 10);
        assert_eq!(switches[9].participant, Some(ninth.id));
    }

    #[test]
    fn cluster_assignment_updates_all_projected_turns_and_preserves_manual_priority() {
        let (_dir, mut store) = setup();
        let meeting = store.create_default_meeting(100).unwrap().id;
        let manual = store
            .add_participant(meeting, "小林", "#536a48", Some(1))
            .unwrap();
        store
            .replace_speaker_marks(
                meeting,
                &[SpeakerMark {
                    participant: manual.id,
                    start_ms: 2_000,
                    end_ms: 2_100,
                }],
            )
            .unwrap();
        store
            .apply_pipeline(
                meeting,
                4_100,
                "test-generation",
                vec![
                    Word::new("前", 0, 100),
                    Word::new("手动", 2_000, 2_100),
                    Word::new("后", 4_000, 4_100),
                ],
                &[
                    DiarizationInterval {
                        confidence: Some(0.4),
                        ..interval("speaker_00")
                    },
                    DiarizationInterval {
                        speaker_label: "speaker_00".into(),
                        start_ms: 2_000,
                        end_ms: 4_100,
                        confidence: Some(0.9),
                    },
                    DiarizationInterval {
                        speaker_label: "speaker_01".into(),
                        start_ms: 5_000,
                        end_ms: 5_100,
                        confidence: None,
                    },
                ],
            )
            .unwrap();
        let transcript =
            |store: &mut Store| crate::export::transcript(&store.meeting_data(meeting).unwrap());
        assert_eq!(
            transcript(&mut store)
                .iter()
                .map(|turn| turn.speaker_name.as_str())
                .collect::<Vec<_>>(),
            ["说话人 A", "小林", "说话人 A"]
        );
        let named = store
            .add_participant(meeting, "小周", "#997246", Some(2))
            .unwrap();
        store
            .map_speaker(meeting, "speaker_00", Some(named.id))
            .unwrap();
        let turns = transcript(&mut store);
        assert_eq!(
            turns
                .iter()
                .map(|turn| turn.speaker_name.as_str())
                .collect::<Vec<_>>(),
            ["小周", "小林", "小周"]
        );
        assert_eq!(
            turns.iter().map(|turn| turn.uncertain).collect::<Vec<_>>(),
            [true, false, false]
        );

        store.rename_speaker(meeting, "speaker_01", "小赵").unwrap();
        let view = store.meeting_data(meeting).unwrap();
        let renamed = view
            .participants
            .iter()
            .find(|person| person.name == "小赵")
            .unwrap();
        assert_eq!(renamed.source, NameSource::Auto);
        assert_eq!(renamed.shortcut, None);
        store
            .merge_speakers(meeting, "speaker_00", "speaker_01")
            .unwrap();
        assert_eq!(
            transcript(&mut store)
                .iter()
                .map(|turn| turn.speaker_name.as_str())
                .collect::<Vec<_>>(),
            ["小赵", "小林", "小赵"]
        );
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
    fn inline_speaker_is_atomic_and_only_the_assignment_is_undone() {
        let (dir, mut store) = setup();
        let id = store.create_meeting("合成会议", 10).unwrap().id;
        store
            .apply_pipeline(
                id,
                5_000,
                "test",
                vec![Word::new("候选", 0, 1_000), Word::new("待定", 3_000, 4_000)],
                &[],
            )
            .unwrap();
        let baseline = store.meeting_data(id).unwrap();
        assert!(store.name_transcript_segment(id, 0, 4_000, "小林").is_err());
        assert!(store.name_transcript_segment(id, 0, 1_000, "  ").is_err());
        store
            .connection
            .execute_batch(
                "CREATE TEMP TRIGGER reject_edit BEFORE INSERT ON segment_corrections
             BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .unwrap();
        assert!(matches!(
            store.name_transcript_segment(id, 0, 1_000, "小林"),
            Err(StoreError::Sql(_))
        ));
        assert_eq!(store.meeting_data(id).unwrap(), baseline);
        assert!(store.last_segment_correction(id).is_none());
        store
            .connection
            .execute_batch("DROP TRIGGER reject_edit")
            .unwrap();

        store
            .name_transcript_segment(id, 0, 1_000, "  小林  ")
            .unwrap();
        let saved = store.meeting_data(id).unwrap();
        let person = &saved.participants[0];
        assert_eq!(person.name, "小林");
        assert_eq!(person.shortcut, Some(1));
        assert_eq!(
            saved.words[0].speaker,
            Some(SpeakerId::Participant(person.id))
        );
        assert_eq!(saved.words[1], baseline.words[1]);
        assert!(
            store
                .name_transcript_segment(id, 3_000, 4_000, " 小林")
                .is_err()
        );
        store.undo_segment_correction(id).unwrap();
        let restored = store.meeting_data(id).unwrap();
        assert_eq!(restored.words, baseline.words);
        assert_eq!(restored.participants, saved.participants);
        store
            .name_transcript_segment(id, 3_000, 4_000, "青木")
            .unwrap();
        drop(store);
        let mut reopened =
            Store::open(dir.path().join("bubo.sqlite"), dir.path().join("audio")).unwrap();
        let data = reopened.meeting_data(id).unwrap();
        assert_eq!(data.participants.len(), 2);
        assert_eq!(data.participants[1].shortcut, Some(2));
        assert_eq!(data.words[0], baseline.words[0]);
        assert_eq!(
            data.words[1].speaker,
            Some(SpeakerId::Participant(data.participants[1].id))
        );
        assert!(reopened.last_segment_correction(id).is_none());
    }

    #[test]
    fn segment_undo_restores_auto_and_explicit_unknown_without_touching_other_turns() {
        let (dir, mut store) = setup();
        let meeting = store.create_meeting("测试会议", 10).unwrap().id;
        let other = store.create_meeting("另一场", 20).unwrap().id;
        let person = store
            .add_participant(meeting, "甲", "#aabbcc", None)
            .unwrap()
            .id;
        let outside = store
            .add_participant(other, "乙", "#aabbcc", None)
            .unwrap()
            .id;
        store
            .apply_pipeline(
                meeting,
                9_000,
                "test",
                vec![
                    Word::new("候选", 0, 1_000),
                    Word::new("延期", 3_000, 4_000),
                    Word::new("待定", 6_000, 7_000),
                ],
                &[
                    DiarizationInterval {
                        start_ms: 0,
                        end_ms: 4_000,
                        ..interval("A")
                    },
                    DiarizationInterval {
                        start_ms: 6_000,
                        end_ms: 7_000,
                        ..interval("B")
                    },
                ],
            )
            .unwrap();
        store.correct_segment(meeting, 5_500, 7_500, None).unwrap();
        let notes = vec![Note {
            at_ms: None,
            text: "原始会议笔记".into(),
        }];
        store.replace_notes(meeting, &notes).unwrap();
        let summary = Summary {
            overview: vec![SummaryItem {
                text: "日期待定。".into(),
                speaker: None,
                citations: vec![Citation {
                    start_ms: 6_000,
                    end_ms: 7_000,
                    speaker: None,
                    verified: true,
                }],
            }],
            ..Summary::default()
        };
        store.set_summary(meeting, Some(&summary)).unwrap();
        let baseline = store.meeting_data(meeting).unwrap().words;
        assert_eq!(baseline[0].attribution, Attribution::Auto);
        assert_eq!(baseline[2].speaker, None);
        assert_eq!(baseline[2].attribution, Attribution::Uncertain);

        assert!(
            store
                .correct_transcript_segment(meeting, 0, 4_000, Some(person))
                .is_err()
        );
        assert!(
            store
                .correct_transcript_segment(meeting, 0, 1_000, Some(outside))
                .is_err()
        );
        store
            .correct_transcript_segment(meeting, 0, 1_000, None)
            .unwrap();
        assert!(store.last_segment_correction(other).is_none());
        assert!(store.undo_segment_correction(other).is_err());
        let corrected = store.meeting_data(meeting).unwrap().words;
        assert_eq!(corrected[0].speaker, None);
        assert_eq!(corrected[1..], baseline[1..]);
        store.undo_segment_correction(meeting).unwrap();
        assert_eq!(store.meeting_data(meeting).unwrap().words, baseline);

        store
            .correct_transcript_segment(meeting, 6_000, 7_000, Some(person))
            .unwrap();
        assert_eq!(
            store.meeting_data(meeting).unwrap().words[2].speaker,
            Some(SpeakerId::Participant(person))
        );
        store.undo_segment_correction(meeting).unwrap();
        assert_eq!(store.meeting_data(meeting).unwrap().words, baseline);
        assert_eq!(
            read_corrections(&store.connection, meeting, 0, 9_000).unwrap(),
            [(5_500, 7_500, None)]
        );

        store
            .correct_transcript_segment(meeting, 6_000, 7_000, Some(person))
            .unwrap();
        drop(store);
        let mut reopened =
            Store::open(dir.path().join("bubo.sqlite"), dir.path().join("audio")).unwrap();
        let reopened_data = reopened.meeting_data(meeting).unwrap();
        assert_eq!(
            reopened_data.words[2].speaker,
            Some(SpeakerId::Participant(person))
        );
        assert_eq!(reopened_data.words[..2], baseline[..2]);
        assert_eq!(reopened_data.notes, notes);
        let saved_summary: String = reopened
            .connection
            .query_row(
                "SELECT body_json FROM summaries WHERE meeting_id=?1",
                [meeting],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(saved_summary, serde_json::to_string(&summary).unwrap());
        assert!(reopened.last_segment_correction(meeting).is_none());
    }

    #[test]
    fn rejects_overlapping_edits_and_rolls_back_an_undo_that_would_restore_stale_data() {
        let (_dir, mut store) = setup();
        let meeting = store.create_meeting("测试会议", 0).unwrap().id;
        let a = store
            .add_participant(meeting, "甲", "#aabbcc", None)
            .unwrap()
            .id;
        let b = store
            .add_participant(meeting, "乙", "#ccddee", None)
            .unwrap()
            .id;
        store
            .record_speaker_switch(meeting, 4_000, Some(a))
            .unwrap();
        store
            .record_speaker_switch(meeting, 8_000, Some(b))
            .unwrap();
        store
            .record_speaker_switch(meeting, 12_000, Some(a))
            .unwrap();
        let mut words = vec![
            Word::new("周五只是候选", 4_000, 8_000),
            Word::new("下周才决定", 7_000, 10_000),
            Word::new("日期未定", 12_000, 15_000),
        ];
        store
            .apply_pipeline(meeting, 15_000, "first", words.clone(), &[])
            .unwrap();
        let data = store.meeting_data(meeting).unwrap();
        let turns = crate::export::transcript(&data);
        assert_eq!(turns[0].speaker, Some(SpeakerId::Participant(a)));
        assert_eq!(turns[1].speaker, Some(SpeakerId::Participant(b)));
        assert!(
            store
                .correct_transcript_segment(meeting, 4_000, 8_000, Some(b))
                .is_err()
        );
        store
            .correct_transcript_segment(meeting, 12_000, 15_000, Some(b))
            .unwrap();
        words[2].text = "新转录：日期未定".into();
        store.replace_transcript(meeting, words).unwrap();
        let before_undo = store.meeting_data(meeting).unwrap().words;
        assert!(store.undo_segment_correction(meeting).is_err());
        assert_eq!(store.meeting_data(meeting).unwrap().words, before_undo);
        assert_eq!(before_undo[2].speaker, Some(SpeakerId::Participant(b)));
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
        store.map_speaker(a.id, "A", Some(participant.id)).unwrap();
        store
            .correct_segment(a.id, 0, 100, Some(participant.id))
            .unwrap();
        store
            .record_speaker_switch(a.id, 50, Some(participant.id))
            .unwrap();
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
        store
            .set_summary_failure(a.id, "待重试", Some("模拟错误"))
            .unwrap();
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
        let checkpoint = directory.join("pipeline-v1/asr.json");
        fs::create_dir(checkpoint.parent().unwrap()).unwrap();
        fs::write(&checkpoint, r#"{"value":[{"text":"测试"}]}"#).unwrap();
        crate::export::ExportFormat::Markdown
            .save(
                &store.meeting_data(a.id).unwrap(),
                &directory.join("exports/record.md"),
            )
            .unwrap();
        crate::export::ExportFormat::Json
            .save(
                &store.meeting_data(a.id).unwrap(),
                &directory.join("exports/record.json"),
            )
            .unwrap();
        let saved_files: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert!(
            saved_files
                .iter()
                .any(|path| path.extension().is_some_and(|ext| ext == "wav"))
        );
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
        assert!(saved_files.iter().all(|path| !path.exists()));
        assert!(!directory.join("exports/record.md").exists());
        assert!(!directory.join("exports/record.json").exists());
        assert!(!checkpoint.exists());
        assert!(
            !store
                .audio_root
                .join(format!("{DELETED_PREFIX}{}", a.id))
                .exists()
        );
        for table in [
            "participants",
            "words",
            "speaker_marks",
            "diarization_intervals",
            "notes",
            "summaries",
            "summary_failures",
            "speaker_mappings",
            "segment_corrections",
            "recording_switches",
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
