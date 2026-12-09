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
        if directory.join(chunk_name(0)).exists() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "会议已有录音"));
        }
        let manifest = AudioManifest::default();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join(MANIFEST_NAME))?;
        serde_json::to_writer_pretty(&mut file, &manifest)?;
        file.sync_all()?;
        File::open(directory)?.sync_all()?;
        Ok(Self {
            directory: directory.into(),
            pcm: Vec::with_capacity(CHUNK_SAMPLES),
            manifest,
            failed: false,
        })
    }

    /// 正常停止时提交不足五秒的尾片。直接丢弃写入器只保留已提交的分片。
    pub fn finish(mut self) -> io::Result<AudioManifest> {
        self.check_ready()?;
        if !self.pcm.is_empty() {
            self.commit_chunk()?;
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

        fs::write(dir.path().join(chunk_name(1)), halfway).unwrap();
        fs::copy(
            dir.path().join(chunk_name(0)),
            dir.path().join(chunk_name(2)),
        )
        .unwrap();
        assert_eq!(recover(dir.path()).unwrap().total_duration_ms, 5_000);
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
}
