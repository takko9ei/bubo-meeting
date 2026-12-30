//! 将已归一化的 PCM 增量写入会议目录。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::PcmSink;

pub const SAMPLE_RATE: u32 = 16_000;
const CHUNK_SAMPLES: usize = 5 * SAMPLE_RATE as usize;
const HEADER_SIZE: usize = 44;
const MANIFEST_NAME: &str = "manifest.json";
const RECORDING_MARKER: &str = ".recording-in-progress";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioChunk {
    pub sequence: usize,
    pub file: String,
    pub samples: u32,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioManifest {
    pub chunks: Vec<AudioChunk>,
    pub total_duration_ms: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingHealth {
    #[default]
    Empty,
    Saved,
    Recovered,
    Unavailable,
    /// The readable audio no longer covers the last saved transcript.
    TranscriptMismatch,
}

impl AudioManifest {
    fn push(&mut self, file: String, samples: u32) {
        let duration_ms = u64::from(samples) * 1_000 / u64::from(SAMPLE_RATE);
        self.chunks.push(AudioChunk {
            sequence: self.chunks.len(),
            file,
            samples,
            duration_ms,
        });
        self.total_duration_ms += duration_ms;
    }
}

pub struct WavChunkWriter {
    directory: PathBuf,
    pcm: Vec<i16>,
    manifest: AudioManifest,
    failed: bool,
}

impl WavChunkWriter {
    /// 一个会议目录只创建一个写入器。已有录音可通过 recover 读取。
    pub fn create(directory: impl AsRef<Path>) -> io::Result<Self> {
        let directory = directory.as_ref();
        fs::create_dir_all(directory)?;
        File::open(
            directory
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
        )?
        .sync_all()?;
        require_empty_recording(directory)?;
        let manifest = AudioManifest::default();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join(MANIFEST_NAME))?;
        serde_json::to_writer_pretty(&mut file, &manifest)?;
        file.sync_all()?;
        File::create_new(directory.join(RECORDING_MARKER))?.sync_all()?;
        File::open(directory)?.sync_all()?;
        Ok(Self {
            directory: directory.into(),
            pcm: Vec::with_capacity(CHUNK_SAMPLES),
            manifest,
            failed: false,
        })
    }

    /// 正常停止时提交不足五秒的尾片。直接丢弃写入器只保留已提交的分片。
    pub fn finish(self) -> io::Result<AudioManifest> {
        self.finish_recording(true)
    }

    #[cfg(feature = "capture")]
    pub(crate) fn finish_interrupted(self) -> io::Result<AudioManifest> {
        self.finish_recording(false)
    }

    fn finish_recording(mut self, complete: bool) -> io::Result<AudioManifest> {
        self.check_ready()?;
        if !self.pcm.is_empty() {
            self.commit_chunk()?;
        }
        if complete {
            fs::remove_file(self.directory.join(RECORDING_MARKER))?;
            File::open(&self.directory)?.sync_all()?;
        }
        Ok(self.manifest)
    }

    fn check_ready(&self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("写入失败，请恢复已落盘的会议音频"));
        }
        Ok(())
    }

    fn commit_chunk(&mut self) -> io::Result<()> {
        let name = chunk_name(self.manifest.chunks.len());
        let mut data = NamedTempFile::new_in(&self.directory)?;
        let sample_count = self.pcm.len() as u32;
        data.write_all(&wav_header(sample_count))?;
        let mut pcm_bytes = Vec::with_capacity(self.pcm.len() * 2);
        for sample in &self.pcm {
            pcm_bytes.extend_from_slice(&sample.to_le_bytes());
        }
        data.write_all(&pcm_bytes)?;
        data.as_file().sync_all()?;
        data.persist_noclobber(self.directory.join(&name))?;
        let directory = File::open(&self.directory)?;
        directory.sync_all()?;

        self.manifest.push(name, sample_count);
        let mut manifest = NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer_pretty(&mut manifest, &self.manifest)?;
        manifest.as_file().sync_all()?;
        manifest.persist(self.directory.join(MANIFEST_NAME))?;
        directory.sync_all()?;
        self.pcm.clear();
        Ok(())
    }
}

impl PcmSink for WavChunkWriter {
    fn write_pcm(&mut self, mut samples: &[i16]) -> io::Result<()> {
        self.check_ready()?;
        while !samples.is_empty() {
            let count = (CHUNK_SAMPLES - self.pcm.len()).min(samples.len());
            self.pcm.extend_from_slice(&samples[..count]);
            samples = &samples[count..];
            if self.pcm.len() == CHUNK_SAMPLES
                && let Err(error) = self.commit_chunk()
            {
                self.failed = true;
                return Err(error);
            }
        }
        Ok(())
    }
}

/// 校验从第 0 片起连续可读的 WAV。清单尚未提交时也可恢复已发布的文件。
pub fn recover(directory: impl AsRef<Path>) -> io::Result<AudioManifest> {
    let directory = directory.as_ref();
    fs::metadata(directory)?;
    let mut manifest = AudioManifest::default();
    loop {
        let name = chunk_name(manifest.chunks.len());
        let mut file = match File::open(directory.join(&name)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error),
        };
        if !file.metadata()?.is_file() {
            break;
        }
        let mut header = [0; HEADER_SIZE];
        if let Err(error) = file.read_exact(&mut header) {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                break;
            }
            return Err(error);
        }
        let payload = u32::from_le_bytes(header[40..44].try_into().unwrap());
        let samples = payload / 2;
        if samples == 0
            || samples as usize > CHUNK_SAMPLES
            || header != wav_header(samples)
            || file.metadata()?.len() != HEADER_SIZE as u64 + u64::from(payload)
        {
            break;
        }
        manifest.push(name, samples);
        if (samples as usize) < CHUNK_SAMPLES {
            break;
        }
    }
    Ok(manifest)
}

/// Only the contiguous readable prefix is available for processing. Keep all other files.
pub fn inspect_recording(directory: &Path) -> io::Result<(AudioManifest, RecordingHealth)> {
    let manifest = match recover(directory) {
        Ok(manifest) => manifest,
        Err(error) if error.kind() == io::ErrorKind::NotFound => AudioManifest::default(),
        Err(error) => return Err(error),
    };
    let has_other_chunks = contains_numbered_chunk(directory, manifest.chunks.len())?;
    let interrupted = directory.join(RECORDING_MARKER).try_exists()?;
    let health = match (manifest.chunks.is_empty(), has_other_chunks, interrupted) {
        (true, true, _) => RecordingHealth::Unavailable,
        (true, false, _) => RecordingHealth::Empty,
        (false, true, _) | (false, false, true) => RecordingHealth::Recovered,
        (false, false, false) => RecordingHealth::Saved,
    };
    Ok((manifest, health))
}

fn contains_numbered_chunk(directory: &Path, from: usize) -> io::Result<bool> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let name = entry?.file_name();
        let Some((name, sequence)) = name.to_str().and_then(|name| {
            let sequence = name.strip_suffix(".wav")?.parse::<usize>().ok()?;
            Some((name, sequence))
        }) else {
            continue;
        };
        if sequence >= from && name == chunk_name(sequence) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn require_empty_recording(directory: &Path) -> io::Result<()> {
    if contains_numbered_chunk(directory, 0)? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "会议已有音频文件，请新建会议添加另一段音频",
        ));
    }
    Ok(())
}

fn chunk_name(sequence: usize) -> String {
    format!("{sequence:06}.wav")
}

fn wav_header(samples: u32) -> [u8; HEADER_SIZE] {
    let payload = samples * 2;
    let mut header =
        *b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\0\0\0\0\0\0\0\0\x02\0\x10\0data\0\0\0\0";
    header[4..8].copy_from_slice(&(36 + payload).to_le_bytes());
    header[24..28].copy_from_slice(&SAMPLE_RATE.to_le_bytes());
    header[28..32].copy_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    header[40..44].copy_from_slice(&payload.to_le_bytes());
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_full_chunks_and_final_partial_chunk() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = WavChunkWriter::create(dir.path()).unwrap();
        writer
            .write_pcm(&vec![-1; CHUNK_SAMPLES + SAMPLE_RATE as usize / 2])
            .unwrap();
        let manifest = writer.finish().unwrap();
        assert_eq!(manifest.chunks.len(), 2);
        assert_eq!(manifest.chunks[0].duration_ms, 5_000);
        assert_eq!(manifest.chunks[1].duration_ms, 500);
        assert_eq!(manifest.total_duration_ms, 5_500);
        let disk: AudioManifest =
            serde_json::from_reader(File::open(dir.path().join(MANIFEST_NAME)).unwrap()).unwrap();
        assert_eq!(disk, manifest);
        assert_eq!(recover(dir.path()).unwrap(), manifest);
        assert_eq!(
            inspect_recording(dir.path()).unwrap(),
            (manifest, RecordingHealth::Saved)
        );
        assert_eq!(
            &fs::read(dir.path().join(chunk_name(0))).unwrap()[44..48],
            &[255; 4]
        );
    }

    #[test]
    fn recovers_after_interruption_during_a_wav_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = WavChunkWriter::create(dir.path()).unwrap();
        writer
            .write_pcm(&vec![1; CHUNK_SAMPLES + CHUNK_SAMPLES / 2])
            .unwrap();
        drop(writer);
        let mut halfway = wav_header(CHUNK_SAMPLES as u32).to_vec();
        halfway.resize(HEADER_SIZE + CHUNK_SAMPLES, 0);
        fs::write(dir.path().join("000001.wav.part"), &halfway).unwrap();
        assert_eq!(recover(dir.path()).unwrap().total_duration_ms, 5_000);

        fs::write(dir.path().join(chunk_name(1)), &halfway).unwrap();
        fs::copy(
            dir.path().join(chunk_name(0)),
            dir.path().join(chunk_name(2)),
        )
        .unwrap();
        let first = fs::read(dir.path().join(chunk_name(0))).unwrap();
        let (saved, health) = inspect_recording(dir.path()).unwrap();
        assert_eq!(health, RecordingHealth::Recovered);
        assert_eq!(saved.total_duration_ms, 5_000);
        assert_eq!(fs::read(dir.path().join(chunk_name(1))).unwrap(), halfway);
        assert_eq!(fs::read(dir.path().join(chunk_name(2))).unwrap(), first);
        assert_eq!(fs::read(dir.path().join(chunk_name(0))).unwrap(), first);
    }

    #[test]
    fn recovers_wav_published_before_manifest_update() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = WavChunkWriter::create(dir.path()).unwrap();
        let stale = fs::read(dir.path().join(MANIFEST_NAME)).unwrap();
        writer.write_pcm(&vec![0; CHUNK_SAMPLES]).unwrap();
        fs::write(dir.path().join(MANIFEST_NAME), stale).unwrap();
        assert_eq!(recover(dir.path()).unwrap().total_duration_ms, 5_000);
    }

    #[test]
    fn failed_manifest_commit_keeps_audio_and_reports_recovery_after_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = WavChunkWriter::create(dir.path()).unwrap();
        writer.write_pcm(&vec![10; CHUNK_SAMPLES]).unwrap();
        fs::remove_file(dir.path().join(MANIFEST_NAME)).unwrap();
        fs::create_dir(dir.path().join(MANIFEST_NAME)).unwrap();
        assert!(writer.write_pcm(&vec![11; CHUNK_SAMPLES]).is_err());
        assert!(writer.finish().is_err());

        let (saved, health) = inspect_recording(dir.path()).unwrap();
        assert_eq!(health, RecordingHealth::Recovered);
        assert_eq!(saved.total_duration_ms, 10_000);
        for (index, sample) in [10_i16, 11].into_iter().enumerate() {
            assert_eq!(
                &fs::read(dir.path().join(chunk_name(index))).unwrap()[44..46],
                &sample.to_le_bytes()
            );
        }
        assert!(clear_empty_recording(dir.path()).is_err());
    }

    #[test]
    fn orphaned_audio_without_first_chunk_cannot_be_replaced() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("meeting");
        let mut writer = WavChunkWriter::create(&directory).unwrap();
        writer.write_pcm(&vec![123; CHUNK_SAMPLES]).unwrap();
        writer.finish().unwrap();
        let orphan = directory.join(chunk_name(1));
        fs::rename(directory.join(chunk_name(0)), &orphan).unwrap();
        let contents = fs::read(&orphan).unwrap();
        let old_manifest = fs::read(directory.join(MANIFEST_NAME)).unwrap();

        assert_eq!(
            inspect_recording(&directory).unwrap(),
            (AudioManifest::default(), RecordingHealth::Unavailable)
        );
        assert!(WavChunkWriter::create(&directory).is_err());
        assert!(clear_empty_recording(&directory).is_err());
        assert!(import_wav(&orphan, &directory).is_err());
        assert_eq!(fs::read(&orphan).unwrap(), contents);
        assert_eq!(
            fs::read(directory.join(MANIFEST_NAME)).unwrap(),
            old_manifest
        );
    }

    #[test]
    fn truncated_import_never_publishes_partial_audio_and_can_be_retried() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("truncated.wav");
        let target = root.path().join("meeting");
        let mut incomplete = wav_header((2 * CHUNK_SAMPLES) as u32).to_vec();
        incomplete.resize(HEADER_SIZE + 2 * (CHUNK_SAMPLES + 4_096), 0);
        fs::write(&source, &incomplete).unwrap();
        assert!(import_wav(&source, &target).is_err());
        assert_eq!(
            inspect_recording(&target).unwrap().1,
            RecordingHealth::Empty
        );
        assert_eq!(fs::read(&source).unwrap(), incomplete);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);

        let mut valid = wav_header(SAMPLE_RATE).to_vec();
        valid.resize(HEADER_SIZE + 2 * SAMPLE_RATE as usize, 0);
        fs::write(&source, valid).unwrap();
        import_wav(&source, &target).unwrap();
        assert_eq!(
            inspect_recording(&target).unwrap().1,
            RecordingHealth::Saved
        );
    }

    #[test]
    fn interrupted_capture_finalizes_a_readable_tail_and_empty_attempt_can_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = WavChunkWriter::create(dir.path()).unwrap();
        writer.write_pcm(&[1; 16_000]).unwrap();
        drop(writer);
        assert_eq!(
            inspect_recording(dir.path()).unwrap().1,
            RecordingHealth::Empty
        );
        clear_empty_recording(dir.path()).unwrap();
        let mut writer = WavChunkWriter::create(dir.path()).unwrap();
        writer.write_pcm(&[1; 16_000]).unwrap();
        let saved = writer.finish_recording(false).unwrap();
        assert_eq!(saved.total_duration_ms, 1_000);
        assert_eq!(
            inspect_recording(dir.path()).unwrap(),
            (saved, RecordingHealth::Recovered)
        );
    }

    #[test]
    fn imports_stereo_float_wav_as_recoverable_mono_pcm() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("stereo.wav");
        let target = root.path().join("meeting");
        let mut input = hound::WavWriter::create(
            &source,
            hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for _ in 0..48_000 {
            input.write_sample(0.75_f32).unwrap();
            input.write_sample(-0.25_f32).unwrap();
        }
        input.finalize().unwrap();
        let manifest = import_wav(&source, &target).unwrap();
        assert_eq!(manifest, recover(&target).unwrap());
        assert_eq!(manifest.total_duration_ms, 1_000);
        assert_eq!(manifest.chunks.len(), 1);
        let mut output = hound::WavReader::open(target.join(&manifest.chunks[0].file)).unwrap();
        assert_eq!(output.spec().channels, 1);
        assert_eq!(output.spec().sample_rate, 16_000);
        let samples = output
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(samples, vec![8192; 16_000]);

        assert!(import_wav(&source, &target).is_err());
        assert_eq!(recover(&target).unwrap(), manifest);
    }
}

pub(crate) fn samples_to_ms(samples: usize) -> u64 {
    samples as u64 * 1_000 / u64::from(SAMPLE_RATE)
}

/// A streaming weighted average. Integer phase keeps chunk boundaries sample-accurate.
pub(crate) struct Resampler {
    source_rate: u32,
    filled: u32,
    weighted: f64,
}

impl Resampler {
    pub(crate) fn new(source_rate: u32) -> io::Result<Self> {
        if source_rate == 0 {
            return Err(io::Error::other("输入采样率为零"));
        }
        Ok(Self {
            source_rate,
            filled: 0,
            weighted: 0.0,
        })
    }

    pub(crate) fn push(&mut self, mono: f32, output: &mut Vec<i16>) {
        let mono = if mono.is_finite() {
            mono.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let mut remaining = SAMPLE_RATE;
        while remaining > 0 {
            let weight = remaining.min(self.source_rate - self.filled);
            self.weighted += f64::from(mono) * f64::from(weight);
            self.filled += weight;
            remaining -= weight;
            if self.filled == self.source_rate {
                let sample = self.weighted / f64::from(self.source_rate) * 32768.0;
                output.push(sample.round() as i16);
                self.filled = 0;
                self.weighted = 0.0;
            }
        }
    }
}

/// A recording that failed before the first sample can be started again.
pub(crate) fn clear_empty_recording(directory: &Path) -> io::Result<()> {
    require_empty_recording(directory)?;
    for file in [MANIFEST_NAME, RECORDING_MARKER] {
        match fs::remove_file(directory.join(file)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Decode PCM or IEEE float WAV and publish the same chunks used for microphone input.
pub fn import_wav(source: &Path, directory: &Path) -> io::Result<AudioManifest> {
    require_empty_recording(directory)?;
    let parent = directory
        .parent()
        .ok_or_else(|| io::Error::other("缺少会议目录"))?;
    let staging = tempfile::Builder::new()
        .prefix(".wav-import-")
        .tempdir_in(parent)?;
    let mut writer = WavChunkWriter::create(staging.path())?;
    let mut wav = hound::WavReader::open(source).map_err(io::Error::other)?;
    let spec = wav.spec();
    let mut resampler = Resampler::new(spec.sample_rate)?;
    match spec.sample_format {
        hound::SampleFormat::Float => {
            decode_wav(
                wav.samples::<f32>(),
                spec.channels,
                &mut resampler,
                &mut writer,
                |v| v,
            )?;
        }
        hound::SampleFormat::Int => {
            let full_scale = 2_f32.powi(i32::from(spec.bits_per_sample) - 1);
            decode_wav(
                wav.samples::<i32>(),
                spec.channels,
                &mut resampler,
                &mut writer,
                |v| v as f32 / full_scale,
            )?;
        }
    }
    let manifest = writer.finish()?;
    if manifest.chunks.is_empty() {
        return Err(io::Error::other("WAV 文件没有可用的音频样本"));
    }
    clear_empty_recording(directory)?;
    fs::rename(staging.path(), directory)?;
    File::open(parent)?.sync_all()?;
    Ok(manifest)
}

fn decode_wav<T>(
    samples: impl Iterator<Item = hound::Result<T>>,
    channels: u16,
    resampler: &mut Resampler,
    writer: &mut WavChunkWriter,
    normalize: impl Fn(T) -> f32,
) -> io::Result<()> {
    if channels == 0 {
        return Err(io::Error::other("WAV 文件没有声道"));
    }
    let mut frame_sum = 0.0;
    let mut channel = 0;
    let mut pcm = Vec::with_capacity(4_096);
    for sample in samples {
        frame_sum += normalize(sample.map_err(io::Error::other)?);
        channel += 1;
        if channel == channels {
            resampler.push(frame_sum / f32::from(channels), &mut pcm);
            frame_sum = 0.0;
            channel = 0;
        }
        if pcm.len() >= 4_096 {
            writer.write_pcm(&pcm)?;
            pcm.clear();
        }
    }
    if channel != 0 {
        return Err(io::Error::other("WAV 文件含不完整的声道帧"));
    }
    writer.write_pcm(&pcm)
}

#[cfg(feature = "speech")]
pub(crate) fn read_chunk(path: &Path) -> io::Result<Vec<i16>> {
    hound::WavReader::open(path)
        .map_err(io::Error::other)?
        .into_samples()
        .collect::<hound::Result<_>>()
        .map_err(io::Error::other)
}

#[cfg(feature = "speech")]
pub(crate) fn write_clip(path: &Path, pcm: &[i16]) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(&wav_header(pcm.len() as u32))?;
    for sample in pcm {
        file.write_all(&sample.to_le_bytes())?;
    }
    Ok(())
}
