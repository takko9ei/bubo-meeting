//! Offline batch processing. Completed stages are atomically checkpointed beside the source audio.

use std::{
    fs::{self, File},
    io::{self, Write},
    ops::Range,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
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
    store::{Store, StoreError},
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
pub struct Diarization {
    pub generation: String,
    pub intervals: Vec<DiarizationInterval>,
}

pub struct SpeechResult {
    pub duration_ms: u64,
    pub words: Vec<Word>,
    pub diarization: Diarization,
    pub glossary: Vec<String>,
}

impl SpeechResult {
    pub fn save(self, store: &mut Store, meeting: MeetingId) -> Result<(), SpeechError> {
        store.apply_pipeline_with_glossary(
            meeting,
            self.duration_ms,
            &self.diarization.generation,
            self.words,
            &self.diarization.intervals,
            &self.glossary,
        )?;
        Ok(())
    }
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

pub fn process(
    directory: &Path,
    models: &Path,
    options: &SpeechOptions,
    cancel: &Cancellation,
    tracker: &mut ProgressTracker,
    report: impl Fn(Progress),
) -> Result<SpeechResult, SpeechError> {
    let mut progress = |stage, fraction, message| {
        if let Some(value) = tracker.update(stage, fraction, message) {
            report(value);
        }
    };
    if options.expected_speakers == Some(0) {
        return Err(SpeechError::Engine("预计说话人数需要大于零"));
    }
    cancel.check()?;
    let manifest = recover(directory)?;
    let count: usize = manifest
        .chunks
        .iter()
        .map(|chunk| chunk.samples as usize)
        .sum();
    if count == 0 {
        return Err(SpeechError::Engine("会议没有可处理的音频"));
    }
    if count > i32::MAX as usize {
        return Err(SpeechError::Engine("音频超过 sherpa-onnx 支持的样本数"));
    }
    let mut pcm = Vec::with_capacity(count);
    for chunk in &manifest.chunks {
        cancel.check()?;
        pcm.extend(read_chunk(&directory.join(&chunk.file))?);
    }
    let checkpoints = Checkpoints {
        directory: directory.join("pipeline-v1"),
        audio: &manifest,
        fresh: options.fresh,
    };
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
    let waveform: Vec<f32> = pcm
        .iter()
        .map(|&sample| f32::from(sample) / 32768.0)
        .collect();
    let clips = match (cached_clips, vad_model) {
        (Some(clips), _) => clips,
        (_, Some(model)) => {
            let clips = split_speech(speech_regions(&waveform, &model, cancel, |fraction| {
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
    drop(pcm);

    cancel.check()?;
    progress(Stage::Diarizing, 0.0, None);
    let diarization = match checkpoints.load("diarization.json", &options.expected_speakers) {
        Some(result) => result,
        None => {
            let intervals = if clips.is_empty() {
                Vec::new()
            } else {
                progress(Stage::Diarizing, 0.0, Some("准备说话人分离模型".into()));
                let segmentation = SEGMENTATION.ensure(models, cancel)?;
                let embedding = EMBEDDING.ensure(models, cancel)?;
                progress(Stage::Diarizing, 0.2, None);
                diarize(
                    &waveform,
                    &segmentation,
                    &embedding,
                    options.expected_speakers,
                    cancel,
                )?
            };
            let generation = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .to_string();
            let result = Diarization {
                generation,
                intervals,
            };
            checkpoints.save("diarization.json", &options.expected_speakers, &result)?;
            result
        }
    };
    cancel.check()?;
    progress(Stage::Saving, 0.0, None);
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
    Ok(SpeechResult {
        duration_ms: manifest.total_duration_ms,
        words,
        diarization,
        glossary: options.transcription.glossary.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
            threshold: 0.9,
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
