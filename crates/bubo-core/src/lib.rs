//! Bubo Meeting 的平台无关核心。

pub mod align;
pub mod asr;
pub mod audio;
pub mod model;
pub mod store;

/// macOS 采集层交付给分片写入器的 PCM 接口。
///
/// TODO(macOS): 用 CPAL 接入权限、设备切换和重采样，输出 16 kHz 单声道 PCM。
pub trait PcmSink {
    fn write_pcm(&mut self, samples: &[i16]) -> std::io::Result<()>;
}
