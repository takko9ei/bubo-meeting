//! Offline batch processing. Completed stages are atomically checkpointed beside the source audio.

use std::{
    fs::{self, File},
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sherpa_onnx::{
    FastClusteringConfig, OfflineSpeakerDiarization, OfflineSpeakerDiarizationConfig,
    OfflineSpeakerSegmentationModelConfig, OfflineSpeakerSegmentationPyannoteModelConfig,
    SileroVadModelConfig, SpeakerEmbeddingExtractorConfig, VadModelConfig, VoiceActivityDetector,
};
use tempfile::NamedTempFile;

use crate::{
    asr::{AsrError, AsrModel, LanguagePolicy, TranscribeOptions, WhisperCli},
    audio::{AudioManifest, SAMPLE_RATE, read_chunk, recover, samples_to_ms, write_clip},
    model::{DiarizationInterval, MeetingId, Word},
    models::{EMBEDDING, SEGMENTATION, VAD},
    pipeline::{
        Cancellation, ClipMerger, Progress, ProgressTracker, Stage, restore_chinese_punctuation,
        split_speech,
    },
    store::{SpeechStageState, Store, StoreError},
};

const THREADS: i32 = 2;
const WINDOW: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SpeechOptions {
    #[serde(flatten)]
    pub transcription: TranscribeOptions,
    pub model: AsrModel,
    pub expected_speakers: Option<u8>,
    pub restore_punctuation: bool,
    pub fresh: bool,
}

impl Default for SpeechOptions {
    fn default() -> Self {
        Self {
            transcription: TranscribeOptions::default(),
            model: AsrModel::default(),
            expected_speakers: None,
            restore_punctuation: true,
            fresh: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct AsrCheckpointOptions {
    #[serde(flatten)]
    transcription: TranscribeOptions,
    #[serde(default = "legacy_asr_model")]
    model: AsrModel,
}

fn legacy_asr_model() -> AsrModel {
    AsrModel::Base
}

#[derive(Debug, thiserror::Error)]
pub enum SpeechError {
    #[error("{0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Asr(#[from] AsrError),
    #[error("管线结果无法保存：{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Store(#[from] StoreError),
    #[error("{0}")]
    Engine(&'static str),
}

#[derive(Serialize, Deserialize)]
struct Diarization {
    intervals: Vec<DiarizationInterval>,
}

pub enum SpeechRun {
    Full(SpeechOptions),
    RetrySeparation(Option<u8>),
}

pub struct SpeechJob<'a> {
    pub store: &'a Mutex<Store>,
    pub meeting: MeetingId,
    pub directory: &'a Path,
    pub models: &'a Path,
    pub cancel: &'a Cancellation,
}

impl SpeechError {
    pub fn cancelled(&self) -> bool {
        match self {
            Self::Io(error) | Self::Asr(AsrError::Io(error)) => {
                error.kind() == io::ErrorKind::Interrupted
            }
            _ => false,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Checkpoint<K, V> {
    audio: AudioManifest,
    options: K,
    value: V,
}

struct Checkpoints<'a> {
    directory: PathBuf,
    audio: &'a AudioManifest,
    fresh: bool,
}

impl Checkpoints<'_> {
    fn load<K: DeserializeOwned + PartialEq, V: DeserializeOwned>(
        &self,
        name: &str,
        options: &K,
    ) -> Option<V> {
        if self.fresh {
            return None;
        }
        let file = File::open(self.directory.join(name)).ok()?;
        let checkpoint: Checkpoint<K, V> =
            serde_json::from_reader(io::BufReader::new(file)).ok()?;
        (checkpoint.audio == *self.audio && checkpoint.options == *options)
            .then_some(checkpoint.value)
    }

    fn save<K: Serialize, V: Serialize>(
        &self,
        name: &str,
        options: &K,
        value: &V,
    ) -> Result<(), SpeechError> {
        fs::create_dir_all(&self.directory)?;
        let mut file = NamedTempFile::new_in(&self.directory)?;
        let mut body = io::BufWriter::new(file.as_file_mut());
        serde_json::to_writer(
            &mut body,
            &Checkpoint {
                audio: self.audio.clone(),
                options,
                value,
            },
        )?;
        body.flush()?;
        drop(body);
        file.as_file().sync_all()?;
        file.persist(self.directory.join(name))
            .map_err(io::Error::from)?;
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }
}

pub fn whisper_executable() -> PathBuf {
    if let Some(path) = std::env::var_os("BUBO_WHISPER_CLI") {
        return path.into();
    }
    if let Ok(app) = std::env::current_exe() {
        let bundled = app.with_file_name("whisper-cli");
        if bundled.is_file() {
            return bundled;
        }
    }
    PathBuf::from("whisper-cli")
}

impl SpeechJob<'_> {
    pub fn run(
        &self,
        run: SpeechRun,
        tracker: &mut ProgressTracker,
        report: impl Fn(Progress),
    ) -> Result<(), SpeechError> {
        let mut progress = |stage, fraction, message| {
            if let Some(value) = tracker.update(stage, fraction, message) {
                report(value);
            }
        };
        let (speakers, fresh) = match &run {
            SpeechRun::Full(options) => (options.expected_speakers, options.fresh),
            SpeechRun::RetrySeparation(speakers) => (*speakers, false),
        };
        if speakers == Some(0) {
            return Err(SpeechError::Engine("预计说话人数需要大于零"));
        }

        let (manifest, waveform) = match run {
            SpeechRun::Full(options) => {
                let manifest = recover(self.directory)?;
                self.store()?.start_asr(self.meeting, &manifest)?;
                let saved = (|| {
                    let pcm = self.read_audio(&manifest)?;
                    let waveform = normalized(&pcm);
                    let words = transcribe(
                        &self.checkpoints(&manifest, fresh),
                        &pcm,
                        &waveform,
                        self.models,
                        &options,
                        self.cancel,
                        &mut progress,
                    )?;
                    self.check_audio(&manifest)?;
                    let mut store = self.store()?;
                    self.cancel.check()?;
                    let state = store.save_asr(
                        self.meeting,
                        &manifest,
                        words,
                        &options.transcription.glossary,
                    )?;
                    Ok((manifest, waveform, state))
                })();
                match saved {
                    Ok((manifest, waveform, state)) => {
                        progress(Stage::TranscriptSaved, 0.0, None);
                        if state == SpeechStageState::Protected {
                            return Ok(());
                        }
                        (manifest, Some(waveform))
                    }
                    Err(error) => {
                        self.store()?
                            .finish_asr_without_result(self.meeting, failure_state(&error))?;
                        return Err(error);
                    }
                }
            }
            SpeechRun::RetrySeparation(_) => (recover(self.directory)?, None),
        };

        let input = self
            .store()?
            .start_separation(self.meeting, &manifest, speakers)?;
        let result = (|| {
            let waveform = match waveform {
                Some(waveform) => waveform,
                None => normalized(&self.read_audio(&manifest)?),
            };
            let result = separate(
                &self.checkpoints(&manifest, fresh),
                &waveform,
                input.has_words,
                self.models,
                speakers,
                self.cancel,
                &mut progress,
            )?;
            if input.replacing_single_group
                && result.intervals.first().is_none_or(|first| {
                    result
                        .intervals
                        .iter()
                        .all(|item| item.speaker_label == first.speaker_label)
                })
            {
                return Err(SpeechError::Engine(
                    "未能分出多个发言人，已保留原分组。可在转录稿中逐段修正。",
                ));
            }
            progress(Stage::Saving, 0.0, None);
            self.check_audio(&manifest)?;
            let mut store = self.store()?;
            self.cancel.check()?;
            store.finish_separation(self.meeting, input.revision, Ok(&result.intervals))?;
            Ok(())
        })();
        if let Err(error) = &result {
            self.store()?.finish_separation(
                self.meeting,
                input.revision,
                Err(failure_state(error)),
            )?;
        }
        result
    }

    fn store(&self) -> Result<MutexGuard<'_, Store>, SpeechError> {
        self.store
            .lock()
            .map_err(|_| SpeechError::Engine("会议数据库暂不可用"))
    }

    fn checkpoints<'a>(&self, manifest: &'a AudioManifest, fresh: bool) -> Checkpoints<'a> {
        Checkpoints {
            directory: self.directory.join("pipeline-v1"),
            audio: manifest,
            fresh,
        }
    }

    fn read_audio(&self, manifest: &AudioManifest) -> Result<Vec<i16>, SpeechError> {
        self.cancel.check()?;
        let count = manifest
            .chunks
            .iter()
            .map(|chunk| chunk.samples as usize)
            .sum::<usize>();
        if count == 0 {
            return Err(SpeechError::Engine("会议没有可处理的音频"));
        }
        if count > i32::MAX as usize {
            return Err(SpeechError::Engine("音频超过 sherpa-onnx 支持的样本数"));
        }
        let mut pcm = Vec::with_capacity(count);
        for chunk in &manifest.chunks {
            self.cancel.check()?;
            pcm.extend(read_chunk(&self.directory.join(&chunk.file))?);
        }
        Ok(pcm)
    }

    fn check_audio(&self, manifest: &AudioManifest) -> Result<(), SpeechError> {
        self.cancel.check()?;
        if recover(self.directory)? != *manifest {
            return Err(SpeechError::Engine("处理期间会议音频发生变化，请重新转录"));
        }
        Ok(())
    }
}

fn failure_state(error: &SpeechError) -> SpeechStageState {
    if error.cancelled() {
        SpeechStageState::Cancelled
    } else {
        SpeechStageState::Failed
    }
}

fn normalized(pcm: &[i16]) -> Vec<f32> {
    pcm.iter()
        .map(|&sample| f32::from(sample) / 32768.0)
        .collect()
}

type ReportStage<'a> = dyn FnMut(Stage, f32, Option<String>) + 'a;

fn transcribe(
    checkpoints: &Checkpoints<'_>,
    pcm: &[i16],
    waveform: &[f32],
    models: &Path,
    options: &SpeechOptions,
    cancel: &Cancellation,
    progress: &mut ReportStage<'_>,
) -> Result<Vec<Word>, SpeechError> {
    let cached_clips: Option<Vec<Range<usize>>> = checkpoints.load("vad.json", &());
    let asr_options = AsrCheckpointOptions {
        transcription: options.transcription.clone(),
        model: options.model,
    };
    let cached_words: Option<Vec<(Word, bool)>> = checkpoints.load("asr.json", &asr_options);
    let vad_model = if cached_clips.is_none() {
        progress(Stage::Models, 0.0, Some("准备 Silero 模型".into()));
        Some(VAD.ensure(models, cancel)?)
    } else {
        None
    };
    let whisper_model = if cached_words.is_none() {
        let weights = options.model.weights();
        progress(
            Stage::Models,
            0.35,
            Some(format!("正在校验 {}", weights.file)),
        );
        let mut high_water = 0;
        Some(
            weights.ensure_with_progress(models, cancel, |attempt, attempts, percent| {
                high_water = high_water.max(percent);
                progress(
                    Stage::Models,
                    0.35 + 0.65 * f32::from(high_water) / 100.0,
                    Some(format!(
                        "下载 {} · {}% · 第 {attempt}/{attempts} 次",
                        weights.file, percent
                    )),
                );
            })?,
        )
    } else {
        None
    };

    progress(Stage::Vad, 0.0, None);
    let clips = match (cached_clips, vad_model) {
        (Some(clips), _) => clips,
        (_, Some(model)) => {
            let clips = split_speech(speech_regions(waveform, &model, cancel, |fraction| {
                progress(Stage::Vad, fraction, None);
            })?);
            checkpoints.save("vad.json", &(), &clips)?;
            clips
        }
        _ => return Err(SpeechError::Engine("缺少语音活动检测模型")),
    };
    progress(Stage::Transcribing, 0.0, None);
    let transcription = match (cached_words, whisper_model) {
        (Some(words), _) => words,
        (_, Some(model)) => {
            let scratch = tempfile::tempdir_in(&checkpoints.directory)?;
            let clip_path = scratch.path().join("clip.wav");
            let whisper = WhisperCli {
                executable: whisper_executable(),
                model,
                threads: THREADS as usize,
            };
            let mut merger = ClipMerger::new();
            for (index, clip) in clips.iter().enumerate() {
                cancel.check()?;
                let samples = pcm
                    .get(clip.clone())
                    .ok_or(SpeechError::Engine("分段超出会议音频范围，请重新处理"))?;
                write_clip(&clip_path, samples)?;
                let decoded = whisper.decode(&clip_path, &options.transcription, cancel)
                    .map_err(|error| match &error {
                        AsrError::Io(source) if source.kind() == io::ErrorKind::NotFound => {
                            SpeechError::Engine("找不到 whisper-cli。请使用打包版，或设置 BUBO_WHISPER_CLI 指向 whisper-cli")
                        }
                        _ => error.into(),
                    })?;
                let chinese = match &options.transcription.language {
                    LanguagePolicy::Locked(lang) => lang.eq_ignore_ascii_case("zh"),
                    LanguagePolicy::Auto => decoded.language == "zh",
                };
                merger.append_with_language(clip, decoded.words, chinese);
                progress(
                    Stage::Transcribing,
                    (index + 1) as f32 / clips.len() as f32,
                    None,
                );
            }
            let value = merger.into_words_with_language();
            checkpoints.save("asr.json", &asr_options, &value)?;
            value
        }
        _ => return Err(SpeechError::Engine("缺少转录模型")),
    };
    let (mut words, chinese): (Vec<_>, Vec<_>) = transcription.into_iter().unzip();
    if options.restore_punctuation {
        let mut offset = 0;
        for run in chinese.chunk_by(|left, right| left == right) {
            let end = offset + run.len();
            if run[0] {
                restore_chinese_punctuation(&mut words[offset..end]);
            }
            offset = end;
        }
    }
    Ok(words)
}

fn separate(
    checkpoints: &Checkpoints<'_>,
    waveform: &[f32],
    has_words: bool,
    models: &Path,
    speakers: Option<u8>,
    cancel: &Cancellation,
    progress: &mut ReportStage<'_>,
) -> Result<Diarization, SpeechError> {
    progress(Stage::Diarizing, 0.0, None);
    cancel.check()?;
    let checkpoint = diarization_checkpoint(speakers);
    if has_words && let Some(result) = checkpoints.load(checkpoint, &speakers) {
        return Ok(result);
    }
    let intervals = if has_words {
        progress(Stage::Diarizing, 0.0, Some("准备说话人分离模型".into()));
        let segmentation = SEGMENTATION.ensure(models, cancel)?;
        let embedding = EMBEDDING.ensure(models, cancel)?;
        progress(Stage::Diarizing, 0.2, None);
        diarize(waveform, &segmentation, &embedding, speakers, cancel)?
    } else {
        Vec::new()
    };
    cancel.check()?;
    let result = Diarization { intervals };
    checkpoints.save(checkpoint, &speakers, &result)?;
    Ok(result)
}

fn diarization_checkpoint(speakers: Option<u8>) -> &'static str {
    // 0.60 changes only automatic clustering. Reuse previous explicit-count checkpoints.
    if speakers.is_none() {
        "diarization-auto-v2.json"
    } else {
        "diarization.json"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{
        PcmSink,
        audio::WavChunkWriter,
        model::{Note, SpeakerId, Summary, SummaryItem},
        store::SpeechStatus,
    };

    struct Fixture {
        root: tempfile::TempDir,
        directory: PathBuf,
        manifest: AudioManifest,
        meeting: MeetingId,
    }

    impl Fixture {
        fn new() -> (Self, Mutex<Store>) {
            let root = tempfile::tempdir().unwrap();
            let mut store =
                Store::open(root.path().join("bubo.sqlite"), root.path().join("audio")).unwrap();
            let meeting = store.create_meeting("合成验收", 0).unwrap().id;
            let directory = store.meeting_directory(meeting).unwrap();
            let mut writer = WavChunkWriter::create(&directory).unwrap();
            writer
                .write_pcm(&vec![0; 9 * SAMPLE_RATE as usize])
                .unwrap();
            writer.finish().unwrap();
            let manifest = recover(&directory).unwrap();
            fs::write(root.path().join("invalid-models"), b"file, not a directory").unwrap();
            let fixture = Self {
                root,
                directory,
                manifest,
                meeting,
            };
            fixture.seed_asr();
            store
                .replace_notes(
                    meeting,
                    &[Note {
                        at_ms: Some(5_000),
                        text: "保留这条笔记".into(),
                    }],
                )
                .unwrap();
            (fixture, Mutex::new(store))
        }

        fn checkpoints(&self) -> Checkpoints<'_> {
            Checkpoints {
                directory: self.directory.join("pipeline-v1"),
                audio: &self.manifest,
                fresh: false,
            }
        }

        fn seed_asr(&self) {
            let cache = self.checkpoints();
            cache
                .save("vad.json", &(), &vec![0..SAMPLE_RATE as usize])
                .unwrap();
            cache
                .save(
                    "asr.json",
                    &AsrCheckpointOptions {
                        transcription: TranscribeOptions::default(),
                        model: AsrModel::default(),
                    },
                    &vec![
                        (Word::new("甲发言", 0, 1_000), false),
                        (Word::new("人工修正", 2_500, 3_500), false),
                        (Word::new("自动归属", 5_000, 6_000), false),
                        (Word::new("明确未知", 7_500, 8_500), false),
                    ],
                )
                .unwrap();
        }

        fn seed_separation(&self, speakers: Option<u8>) {
            self.checkpoints()
                .save(
                    diarization_checkpoint(speakers),
                    &speakers,
                    &Diarization {
                        intervals: vec![DiarizationInterval {
                            speaker_label: "speaker_00".into(),
                            start_ms: 0,
                            end_ms: 9_000,
                            confidence: None,
                        }],
                    },
                )
                .unwrap();
        }

        fn run(
            &self,
            store: &Mutex<Store>,
            run: SpeechRun,
            cancel: &Cancellation,
            report: impl Fn(Progress),
        ) -> Result<(), SpeechError> {
            SpeechJob {
                store,
                meeting: self.meeting,
                directory: &self.directory,
                models: &self.root.path().join("invalid-models"),
                cancel,
            }
            .run(run, &mut ProgressTracker::default(), report)
        }
    }

    #[test]
    fn missing_tail_cannot_replace_the_saved_transcript_after_reopen() {
        use crate::audio::RecordingHealth;
        let (fixture, store) = Fixture::new();
        let id = fixture.meeting;
        fixture.seed_separation(None);
        let run = |db: &Mutex<Store>, fresh| {
            fixture.run(
                db,
                SpeechRun::Full(SpeechOptions {
                    fresh,
                    ..SpeechOptions::default()
                }),
                &Cancellation::default(),
                |_| {},
            )
        };
        run(&store, false).unwrap();
        let before = {
            let mut db = store.lock().unwrap();
            let person = db.add_participant(id, "甲", "#536a48", Some(1)).unwrap();
            db.correct_transcript_segment(id, 7_500, 8_500, Some(person.id))
                .unwrap();
            db.set_summary(
                id,
                Some(&Summary {
                    overview: vec![SummaryItem {
                        text: "保留末段决定".into(),
                        speaker: None,
                        citations: vec![],
                    }],
                    ..Summary::default()
                }),
            )
            .unwrap();
            db.meeting_data(id).unwrap()
        };
        drop(store);
        let reopen = || {
            Store::open(
                fixture.root.path().join("bubo.sqlite"),
                fixture.root.path().join("audio"),
            )
            .unwrap()
        };
        let tail = fixture.directory.join("000001.wav");
        let backup = fixture.root.path().join("tail.wav");
        let original = fs::read(&tail).unwrap();
        fs::rename(&tail, &backup).unwrap();
        let store = Mutex::new(reopen());
        // The WAV scan alone sees a perfectly valid five-second recording.
        let prefix = recover(&fixture.directory).unwrap();
        assert_eq!(prefix.total_duration_ms, 5_000);
        assert_eq!(
            store.lock().unwrap().inspect_meeting_audio(id).unwrap(),
            (prefix.clone(), RecordingHealth::TranscriptMismatch)
        );
        for fresh in [false, true] {
            assert!(matches!(
                run(&store, fresh),
                Err(SpeechError::Store(StoreError::TranscriptAudioMismatch))
            ));
        }
        let mut db = store.into_inner().unwrap();
        assert_eq!(
            db.speech_status(id).unwrap().unwrap().asr,
            SpeechStageState::Completed
        );
        assert_eq!(db.meeting_data(id).unwrap(), before);
        let moved = fixture.root.path().join("offline");
        fs::rename(&fixture.directory, &moved).unwrap();
        assert_eq!(
            db.inspect_meeting_audio(id).unwrap().1,
            RecordingHealth::TranscriptMismatch
        );
        assert!(matches!(
            db.new_recording_directory(id),
            Err(StoreError::TranscriptAudioMismatch)
        ));
        assert!(!fixture.directory.exists());
        let export = fixture.root.path().join("preserved.json");
        crate::export::ExportFormat::Json
            .save(&db.meeting_data(id).unwrap(), &export)
            .unwrap();
        let document: crate::store::MeetingData =
            serde_json::from_slice(&fs::read(export).unwrap()).unwrap();
        assert_eq!(document, before);

        fs::rename(&moved, &fixture.directory).unwrap();
        fs::rename(&backup, &tail).unwrap();
        assert_eq!(fs::read(&tail).unwrap(), original);
        assert_eq!(
            db.inspect_meeting_audio(id).unwrap(),
            (fixture.manifest.clone(), RecordingHealth::Saved)
        );

        // Even a stale writer bypassing preflight cannot publish a shorter result.
        db.start_asr(id, &fixture.manifest).unwrap();
        assert!(matches!(
            db.save_asr(id, &prefix, vec![], &[]),
            Err(StoreError::TranscriptAudioMismatch)
        ));
        drop(db);
        let mut db = reopen();
        assert_eq!(db.meeting_data(id).unwrap(), before);
        let store = Mutex::new(db);
        run(&store, false).unwrap();
        assert_eq!(store.lock().unwrap().meeting_data(id).unwrap(), before);
    }

    #[test]
    fn restored_additional_chunks_can_extend_a_transcribed_prefix() {
        let (fixture, store) = Fixture::new();
        let mut db = store.lock().unwrap();
        let id = fixture.meeting;
        let tail = fixture.directory.join("000001.wav");
        let backup = fixture.root.path().join("tail.wav");
        fs::rename(&tail, &backup).unwrap();
        let prefix = recover(&fixture.directory).unwrap();
        db.start_asr(id, &prefix).unwrap();
        db.save_asr(id, &prefix, vec![Word::new("开场", 0, 1_000)], &[])
            .unwrap();
        fs::rename(&backup, &tail).unwrap();
        assert_eq!(
            db.inspect_meeting_audio(id).unwrap().1,
            crate::audio::RecordingHealth::Saved
        );
        db.start_asr(id, &fixture.manifest).unwrap();
        db.save_asr(
            id,
            &fixture.manifest,
            vec![Word::new("末段", 7_500, 8_500)],
            &[],
        )
        .unwrap();
        assert_eq!(db.meeting_data(id).unwrap().words[0].text, "末段");
    }

    #[test]
    fn upgrading_automatic_clustering_does_not_reuse_the_legacy_result() {
        let (fixture, store) = Fixture::new();
        let old_checkpoint = fixture.checkpoints().directory.join("diarization.json");
        fixture.seed_separation(None);
        fs::rename(
            fixture
                .checkpoints()
                .directory
                .join(diarization_checkpoint(None)),
            &old_checkpoint,
        )
        .unwrap();

        // The fixture has a saved ASR checkpoint and an unusable model directory. Loading
        // legacy diarization would incorrectly report success on this upgraded run.
        let error = fixture
            .run(
                &store,
                SpeechRun::Full(SpeechOptions::default()),
                &Cancellation::default(),
                |_| {},
            )
            .unwrap_err();
        assert!(matches!(error, SpeechError::Io(_)));
        {
            let mut store = store.lock().unwrap();
            let status = store.speech_status(fixture.meeting).unwrap().unwrap();
            assert_eq!(status.asr, SpeechStageState::Completed);
            assert_eq!(status.diarization, SpeechStageState::Failed);
            assert_eq!(store.meeting_data(fixture.meeting).unwrap().words.len(), 4);
        }
        assert!(old_checkpoint.is_file());

        fixture.seed_separation(None);
        fixture
            .run(
                &store,
                SpeechRun::RetrySeparation(None),
                &Cancellation::default(),
                |progress| assert!(!matches!(progress.stage, Stage::Vad | Stage::Transcribing)),
            )
            .unwrap();
        assert_eq!(
            store
                .lock()
                .unwrap()
                .speech_status(fixture.meeting)
                .unwrap()
                .unwrap()
                .diarization,
            SpeechStageState::Completed
        );
    }

    #[test]
    fn diarization_fault_saves_asr_and_retry_after_reopen_preserves_human_edits() {
        let (fixture, store) = Fixture::new();
        let id = fixture.meeting;
        let original_audio =
            fs::read(fixture.directory.join(&fixture.manifest.chunks[0].file)).unwrap();
        let status =
            |store: &Mutex<Store>| store.lock().unwrap().speech_status(id).unwrap().unwrap();
        let person = {
            let store = store.lock().unwrap();
            let person = store.add_participant(id, "甲", "#536a48", Some(1)).unwrap();
            store.record_speaker_switch(id, 0, Some(person.id)).unwrap();
            store.record_speaker_switch(id, 1_100, None).unwrap();
            person.id
        };
        let error = fixture
            .run(
                &store,
                SpeechRun::Full(SpeechOptions::default()),
                &Cancellation::default(),
                |value| {
                    if value.stage == Stage::TranscriptSaved {
                        assert_eq!(status(&store).asr, SpeechStageState::Completed);
                        assert_eq!(status(&store).diarization, SpeechStageState::Pending);
                        assert_eq!(
                            store.lock().unwrap().meeting_data(id).unwrap().words.len(),
                            4
                        );
                    }
                },
            )
            .unwrap_err();
        assert!(matches!(error, SpeechError::Io(_)));
        assert_eq!(status(&store).diarization, SpeechStageState::Failed);
        drop(store);

        let mut reopened = Store::open(
            fixture.root.path().join("bubo.sqlite"),
            fixture.root.path().join("audio"),
        )
        .unwrap();
        assert_eq!(
            reopened.speech_status(id).unwrap().unwrap().diarization,
            SpeechStageState::Failed
        );
        let before = reopened.meeting_data(id).unwrap();
        assert_eq!(
            before.words[0].speaker,
            Some(SpeakerId::Participant(person))
        );
        assert!(before.diarization_intervals.is_empty());
        reopened
            .correct_transcript_segment(id, 2_500, 3_500, Some(person))
            .unwrap();
        reopened
            .correct_transcript_segment(id, 7_500, 8_500, None)
            .unwrap();
        let summary = Summary {
            overview: vec![SummaryItem {
                text: "已有纪要".into(),
                speaker: None,
                citations: vec![],
            }],
            ..Summary::default()
        };
        reopened.set_summary(id, Some(&summary)).unwrap();
        let reopened = Mutex::new(reopened);

        fs::remove_file(fixture.checkpoints().directory.join("asr.json")).unwrap();
        fs::remove_file(fixture.checkpoints().directory.join("vad.json")).unwrap();
        fixture.seed_separation(Some(2));
        let cancel = Cancellation::default();
        let outcome = fixture.run(
            &reopened,
            SpeechRun::RetrySeparation(Some(2)),
            &cancel,
            |value| {
                assert!(!matches!(
                    value.stage,
                    Stage::Vad | Stage::Transcribing | Stage::TranscriptSaved
                ));
                if value.stage == Stage::Saving {
                    cancel.cancel();
                }
            },
        );
        assert!(outcome.unwrap_err().cancelled());
        assert_eq!(status(&reopened).diarization, SpeechStageState::Cancelled);
        assert!(
            reopened
                .lock()
                .unwrap()
                .meeting_data(id)
                .unwrap()
                .diarization_intervals
                .is_empty()
        );

        fixture
            .run(
                &reopened,
                SpeechRun::RetrySeparation(Some(2)),
                &Cancellation::default(),
                |value| {
                    assert!(!matches!(
                        value.stage,
                        Stage::Vad | Stage::Transcribing | Stage::TranscriptSaved
                    ));
                },
            )
            .unwrap();
        assert_eq!(status(&reopened).diarization, SpeechStageState::Completed);
        let after = reopened.lock().unwrap().meeting_data(id).unwrap();
        assert_eq!(after.notes, before.notes);
        assert_eq!(after.summary, Some(summary));
        assert_eq!(after.words[0].speaker, Some(SpeakerId::Participant(person)));
        assert_eq!(after.words[1].speaker, Some(SpeakerId::Participant(person)));
        assert_eq!(
            after.words[2].speaker,
            Some(SpeakerId::Label("speaker_00".into()))
        );
        assert_eq!(after.words[3].speaker, None);
        assert!(
            before
                .words
                .iter()
                .zip(after.words.iter())
                .all(|(old, new)| (&old.text, old.start_ms, old.end_ms)
                    == (&new.text, new.start_ms, new.end_ms))
        );
        assert_eq!(recover(&fixture.directory).unwrap(), fixture.manifest);
        assert_eq!(
            fs::read(fixture.directory.join(&fixture.manifest.chunks[0].file)).unwrap(),
            original_audio
        );
        assert!(!fixture.checkpoints().directory.join("asr.json").exists());
    }

    #[test]
    fn regroup_single_draft_keeps_last_good_data_until_commit() {
        let (fixture, store) = Fixture::new();
        let id = fixture.meeting;
        fixture.seed_separation(None);
        let person = {
            let db = store.lock().unwrap();
            let person = db.add_participant(id, "甲", "#536a48", Some(1)).unwrap().id;
            db.record_speaker_switch(id, 0, Some(person)).unwrap();
            db.record_speaker_switch(id, 1_100, None).unwrap();
            person
        };
        fixture
            .run(
                &store,
                SpeechRun::Full(SpeechOptions::default()),
                &Cancellation::default(),
                |_| {},
            )
            .unwrap();
        let before = {
            let mut db = store.lock().unwrap();
            db.correct_transcript_segment(id, 2_500, 3_500, Some(person))
                .unwrap();
            db.correct_transcript_segment(id, 7_500, 8_500, None)
                .unwrap();
            db.set_summary(
                id,
                Some(&Summary {
                    overview: vec![SummaryItem {
                        text: "保留原纪要".into(),
                        speaker: None,
                        citations: vec![],
                    }],
                    ..Summary::default()
                }),
            )
            .unwrap();
            db.meeting_data(id).unwrap()
        };
        for file in ["asr.json", "vad.json"] {
            fs::remove_file(fixture.checkpoints().directory.join(file)).unwrap();
        }
        let retry = |store: &Mutex<Store>, hint, cancel_at_save| {
            let cancel = Cancellation::default();
            fixture.run(
                store,
                SpeechRun::RetrySeparation(hint),
                &cancel,
                |progress| {
                    assert!(!matches!(
                        progress.stage,
                        Stage::Vad | Stage::Transcribing | Stage::TranscriptSaved
                    ));
                    if cancel_at_save && progress.stage == Stage::Saving {
                        cancel.cancel();
                    }
                },
            )
        };
        for hint in [None, Some(1)] {
            assert!(retry(&store, hint, false).is_err());
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .speech_status(id)
                    .unwrap()
                    .unwrap()
                    .diarization,
                SpeechStageState::Completed
            );
        }
        // Missing models and a non-improving checkpoint must not discard the first draft.
        assert!(matches!(
            retry(&store, Some(2), false),
            Err(SpeechError::Io(_))
        ));
        assert_eq!(store.lock().unwrap().meeting_data(id).unwrap(), before);
        fixture.seed_separation(Some(2));
        assert!(
            retry(&store, Some(2), false)
                .unwrap_err()
                .to_string()
                .contains("保留原分组")
        );
        assert_eq!(store.lock().unwrap().meeting_data(id).unwrap(), before);
        let mut intervals = before.diarization_intervals.clone();
        intervals[0].end_ms = 4_500;
        intervals.push(DiarizationInterval {
            speaker_label: "speaker_01".into(),
            start_ms: 4_500,
            end_ms: 9_000,
            confidence: None,
        });
        fixture
            .checkpoints()
            .save(
                diarization_checkpoint(Some(2)),
                &Some(2u8),
                &Diarization { intervals },
            )
            .unwrap();
        assert!(retry(&store, Some(2), true).unwrap_err().cancelled());
        drop(store);
        let reopen = || {
            Store::open(
                fixture.root.path().join("bubo.sqlite"),
                fixture.root.path().join("audio"),
            )
            .unwrap()
        };
        let mut db = reopen();
        assert_eq!(
            db.speech_status(id).unwrap().unwrap().diarization,
            SpeechStageState::Cancelled
        );
        assert_eq!(db.meeting_data(id).unwrap(), before);
        let store = Mutex::new(db);
        retry(&store, Some(2), false).unwrap();
        assert!(retry(&store, Some(3), false).is_err());
        drop(store);
        let mut db = reopen();
        let after = db.meeting_data(id).unwrap();
        assert_eq!(after.diarization_intervals.len(), 2);
        let mut expected = before.words;
        expected[2].speaker = Some(SpeakerId::Label("speaker_01".into()));
        assert_eq!(after.words, expected);
        assert_eq!(after.notes, before.notes);
        assert_eq!(after.summary, before.summary);
        assert_eq!(recover(&fixture.directory).unwrap(), fixture.manifest);
        assert!(!fixture.checkpoints().directory.join("asr.json").exists());

        // Two anonymous groups merged by hand can look like a single automatic group.
        db.merge_speakers(id, "speaker_01", "speaker_00").unwrap();
        assert!(db.speech_status(id).unwrap().unwrap().has_cluster_choices);
        let merged = db.meeting_data(id).unwrap();
        assert!(merged.speaker_mappings.is_empty());
        let store = Mutex::new(db);
        assert!(
            retry(&store, Some(2), false)
                .unwrap_err()
                .to_string()
                .contains("合并")
        );
        assert_eq!(store.lock().unwrap().meeting_data(id).unwrap(), merged);
    }

    #[test]
    fn replacing_the_transcript_while_separating_discards_the_stale_result() {
        let (fixture, store) = Fixture::new();
        fixture.seed_separation(None);
        let outcome = fixture.run(
            &store,
            SpeechRun::Full(SpeechOptions::default()),
            &Cancellation::default(),
            |value| {
                if value.stage == Stage::Saving {
                    store
                        .lock()
                        .unwrap()
                        .replace_transcript(
                            fixture.meeting,
                            vec![Word::new("较新的转录", 0, 1_000)],
                        )
                        .unwrap();
                }
            },
        );
        assert!(outcome.unwrap_err().to_string().contains("转录已经更新"));
        let mut store = store.lock().unwrap();
        let data = store.meeting_data(fixture.meeting).unwrap();
        assert_eq!(data.words[0].text, "较新的转录");
        assert!(data.diarization_intervals.is_empty());
        assert!(store.speech_status(fixture.meeting).unwrap().is_none());
    }

    #[test]
    fn legacy_named_groups_are_preserved_and_failed_retranscription_keeps_saved_words() {
        let (fixture, store) = Fixture::new();
        let id = fixture.meeting;
        {
            let mut store = store.lock().unwrap();
            store
                .apply_pipeline(
                    id,
                    9_000,
                    "legacy",
                    vec![Word::new("旧转录", 0, 500)],
                    &[DiarizationInterval {
                        speaker_label: "speaker_00".into(),
                        start_ms: 0,
                        end_ms: 9_000,
                        confidence: None,
                    }],
                )
                .unwrap();
            store.rename_speaker(id, "speaker_00", "既有分组").unwrap();
            assert!(store.speech_status(id).unwrap().is_none());
        }
        assert!(
            fixture
                .run(
                    &store,
                    SpeechRun::RetrySeparation(None),
                    &Cancellation::default(),
                    |_| {}
                )
                .is_err()
        );
        fixture
            .run(
                &store,
                SpeechRun::Full(SpeechOptions::default()),
                &Cancellation::default(),
                |value| {
                    assert_ne!(value.stage, Stage::Diarizing);
                },
            )
            .unwrap();
        let saved = store.lock().unwrap().meeting_data(id).unwrap();
        assert_eq!(saved.words.len(), 4);
        assert_eq!(saved.participants[0].name, "既有分组");
        assert!(saved.speaker_mappings.contains_key("speaker_00"));
        assert_eq!(
            store
                .lock()
                .unwrap()
                .speech_status(id)
                .unwrap()
                .unwrap()
                .diarization,
            SpeechStageState::Protected
        );

        let options = SpeechOptions {
            fresh: true,
            ..Default::default()
        };
        assert!(
            fixture
                .run(
                    &store,
                    SpeechRun::Full(options),
                    &Cancellation::default(),
                    |_| {}
                )
                .is_err()
        );
        let mut store = store.lock().unwrap();
        assert_eq!(
            store.speech_status(id).unwrap().unwrap(),
            SpeechStatus {
                asr: SpeechStageState::Failed,
                diarization: SpeechStageState::Protected,
                has_saved_transcript: true,
                has_cluster_choices: true,
            }
        );
        assert_eq!(store.meeting_data(id).unwrap().words, saved.words);
    }

    #[test]
    fn changing_models_invalidates_only_the_asr_checkpoint() {
        let root = tempfile::tempdir().unwrap();
        let manifest = AudioManifest::default();
        let checkpoints = Checkpoints {
            directory: root.path().into(),
            audio: &manifest,
            fresh: false,
        };
        let transcription = TranscribeOptions::default();
        let words = vec![Word::new("会议", 0, 500)];
        checkpoints
            .save("asr.json", &transcription, &words)
            .unwrap();
        checkpoints.save("vad.json", &(), &vec![0..100]).unwrap();

        let mut options = AsrCheckpointOptions {
            transcription,
            model: AsrModel::Base,
        };
        assert_eq!(checkpoints.load("asr.json", &options), Some(words.clone()));
        options.model = AsrModel::LargeV3Turbo;
        assert_eq!(checkpoints.load::<_, Vec<Word>>("asr.json", &options), None);
        assert_eq!(checkpoints.load("vad.json", &()), Some(vec![0..100]));
        checkpoints.save("asr.json", &options, &words).unwrap();
        assert_eq!(checkpoints.load("asr.json", &options), Some(words));
        options.model = AsrModel::Base;
        assert_eq!(checkpoints.load::<_, Vec<Word>>("asr.json", &options), None);
    }
}

fn model_path(path: &Path) -> Result<Option<String>, SpeechError> {
    Ok(Some(
        path.to_str()
            .ok_or(SpeechError::Engine("模型路径须为 UTF-8"))?
            .into(),
    ))
}

fn speech_regions(
    waveform: &[f32],
    model: &Path,
    cancel: &Cancellation,
    mut progress: impl FnMut(f32),
) -> Result<Vec<Range<usize>>, SpeechError> {
    let config = VadModelConfig {
        silero_vad: SileroVadModelConfig {
            model: model_path(model)?,
            threshold: 0.5,
            min_speech_duration: 0.2,
            min_silence_duration: 0.25,
            max_speech_duration: 25.0,
            window_size: WINDOW as i32,
        },
        sample_rate: SAMPLE_RATE as i32,
        num_threads: THREADS,
        provider: Some("cpu".into()),
        ..Default::default()
    };
    let vad = VoiceActivityDetector::create(&config, 30.0)
        .ok_or(SpeechError::Engine("无法初始化 Silero VAD"))?;
    let mut regions = Vec::new();
    let mut collect = || {
        while let Some(segment) = vad.front() {
            let start = segment.start().max(0) as usize;
            let end = (start + segment.samples().len()).min(waveform.len());
            if start < end {
                regions.push(start..end);
            }
            vad.pop();
        }
    };
    let frames = waveform.len().div_ceil(WINDOW);
    for (index, frame) in waveform.chunks(WINDOW).enumerate() {
        cancel.check()?;
        if frame.len() < WINDOW {
            let mut padded = [0.0; WINDOW];
            padded[..frame.len()].copy_from_slice(frame);
            vad.accept_waveform(&padded);
        } else {
            vad.accept_waveform(frame);
        }
        collect();
        if index % 100 == 0 {
            progress(index as f32 / frames as f32);
        }
    }
    vad.flush();
    collect();
    Ok(regions)
}

/// Run the desktop diarizer on a normalized 16 kHz mono PCM16 WAV.
pub fn diarize_wav(
    path: &Path,
    models: &Path,
    cancel: &Cancellation,
) -> Result<Vec<DiarizationInterval>, SpeechError> {
    let reader = hound::WavReader::open(path).map_err(io::Error::other)?;
    let spec = reader.spec();
    if spec.channels != 1
        || spec.sample_rate != SAMPLE_RATE
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
    {
        return Err(SpeechError::Engine("分离需要 16 kHz 单声道 PCM16 WAV"));
    }
    if reader.duration() > i32::MAX as u32 {
        return Err(SpeechError::Engine("音频超过 sherpa-onnx 支持的样本数"));
    }
    let waveform = reader
        .into_samples::<i16>()
        .map(|sample| sample.map(|value| f32::from(value) / 32768.0))
        .collect::<hound::Result<Vec<_>>>()
        .map_err(io::Error::other)?;
    let segmentation = SEGMENTATION.ensure(models, cancel)?;
    let embedding = EMBEDDING.ensure(models, cancel)?;
    diarize(&waveform, &segmentation, &embedding, None, cancel)
}

fn diarize(
    waveform: &[f32],
    segmentation: &Path,
    embedding: &Path,
    speakers: Option<u8>,
    cancel: &Cancellation,
) -> Result<Vec<DiarizationInterval>, SpeechError> {
    let config = OfflineSpeakerDiarizationConfig {
        segmentation: OfflineSpeakerSegmentationModelConfig {
            pyannote: OfflineSpeakerSegmentationPyannoteModelConfig {
                model: model_path(segmentation)?,
                ..Default::default()
            },
            num_threads: THREADS,
            ..Default::default()
        },
        embedding: SpeakerEmbeddingExtractorConfig {
            model: model_path(embedding)?,
            num_threads: THREADS,
            provider: Some("cpu".into()),
            ..Default::default()
        },
        clustering: FastClusteringConfig {
            num_clusters: speakers.map_or(-1, i32::from),
            // Apply the evaluated threshold only when the user left the count automatic.
            threshold: if speakers.is_none() { 0.60 } else { 0.90 },
            ..Default::default()
        },
        ..Default::default()
    };
    let engine = OfflineSpeakerDiarization::create(&config)
        .ok_or(SpeechError::Engine("无法初始化 sherpa-onnx 分离引擎"))?;
    if engine.sample_rate() != SAMPLE_RATE as i32 {
        return Err(SpeechError::Engine("分离模型需要不同的采样率"));
    }
    cancel.check()?;
    let result = engine
        .process(waveform)
        .ok_or(SpeechError::Engine("sherpa-onnx 没有返回分离结果"))?;
    let duration = samples_to_ms(waveform.len());
    Ok(result
        .sort_by_start_time()
        .into_iter()
        .filter_map(|segment| {
            let start_ms = (segment.start * 1000.0).round() as u64;
            let end_ms = ((segment.end * 1000.0).round() as u64).min(duration);
            (start_ms < end_ms).then(|| DiarizationInterval {
                speaker_label: format!("speaker_{:02}", segment.speaker),
                start_ms,
                end_ms,
                confidence: None,
            })
        })
        .collect())
}
