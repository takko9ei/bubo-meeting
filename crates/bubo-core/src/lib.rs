//! Bubo Meeting 的平台无关核心。

pub mod align;
pub mod asr;
pub mod audio;
#[cfg(feature = "capture")]
pub mod capture;
mod codex;
pub mod export;
pub mod model;
#[cfg(feature = "speech")]
mod models;
pub mod paths;
pub mod pipeline;
pub mod question;
pub mod recording;
#[cfg(feature = "speech")]
pub mod speech;
pub mod store;
pub mod summary;

/// 采集层交付给分片写入器的 16 kHz 单声道 PCM 接口。
pub trait PcmSink {
    fn write_pcm(&mut self, samples: &[i16]) -> std::io::Result<()>;
}
