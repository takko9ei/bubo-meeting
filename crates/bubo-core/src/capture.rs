//! CPAL capture. The callback only downmixes, resamples and queues bounded PCM buffers.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cpal::{
    Device, DeviceId, FromSample, Host, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use serde::{Deserialize, Serialize};

use crate::{
    audio::{Resampler, WavChunkWriter, clear_empty_recording},
    recording::{Level, Recording, RecordingState},
};

#[derive(Debug, Serialize)]
pub struct InputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

pub fn input_devices() -> Vec<InputDevice> {
    let Ok(host) = audio_host() else {
        return Vec::new();
    };
    let default = host
        .default_input_device()
        .and_then(|device| device.id().ok());
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    devices
        .filter_map(|device| {
            let id = device.id().ok()?;
            // ALSA may advertise capture hints whose PCM cannot actually be opened.
            #[cfg(target_os = "linux")]
            if id.id() == "null" || device.default_input_config().is_err() {
                return None;
            }
            let description = device.description().ok()?;
            Some(InputDevice {
                is_default: Some(&id) == default.as_ref(),
                id: id.to_string(),
                name: description.name().into(),
            })
        })
        .collect()
}

fn audio_host() -> std::result::Result<Host, cpal::Error> {
    #[cfg(target_os = "linux")]
    return cpal::host_from_id(cpal::HostId::Alsa);

    #[cfg(target_os = "macos")]
    return cpal::host_from_id(cpal::HostId::CoreAudio);

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Ok(cpal::default_host())
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureControl {
    Pause,
    Resume,
    Stop,
}

pub enum CaptureEvent {
    State(RecordingState, u64),
    Level(Level),
    Error(String),
}

#[derive(Default)]
struct Snapshot {
    state: AtomicU8,
    elapsed_ms: AtomicU64,
}

pub struct CaptureHandle {
    commands: mpsc::Sender<CaptureControl>,
    snapshot: Arc<Snapshot>,
    worker: Option<JoinHandle<()>>,
}

impl CaptureHandle {
    pub fn start(
        directory: PathBuf,
        selected: Option<String>,
        emit: impl Fn(CaptureEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let (commands, receiver) = mpsc::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let snapshot = Arc::new(Snapshot::default());
        let worker_snapshot = Arc::clone(&snapshot);
        let worker = thread::Builder::new()
            .name("bubo-audio".into())
            .spawn(move || {
                let session = open_session(&directory, selected.as_deref());
                match session {
                    Ok((session, input)) => {
                        worker_snapshot.state.store(1, Ordering::Release);
                        let _ = ready.send(Ok(()));
                        drive(
                            session,
                            input,
                            selected.as_deref(),
                            &receiver,
                            &worker_snapshot,
                            &emit,
                        );
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })?;
        started.recv().map_err(io::Error::other)??;
        Ok(Self {
            commands,
            snapshot,
            worker: Some(worker),
        })
    }

    pub fn state(&self) -> RecordingState {
        if self.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            return RecordingState::Idle;
        }
        match self.snapshot.state.load(Ordering::Acquire) {
            1 => RecordingState::Recording,
            2 => RecordingState::Paused,
            3 => RecordingState::Finalizing,
            _ => RecordingState::Idle,
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.snapshot.elapsed_ms.load(Ordering::Acquire)
    }

    pub fn control(&self, command: CaptureControl) -> io::Result<()> {
        self.commands
            .send(command)
            .map_err(|_| io::Error::other("录音已经结束"))
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        let _ = self.control(CaptureControl::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Input {
    stream: Stream,
    pcm: Receiver<Vec<i16>>,
    errors: Receiver<String>,
    id: DeviceId,
    config: StreamConfig,
    format: SampleFormat,
}

fn selected_device(selected: Option<&str>) -> io::Result<Device> {
    let host = audio_host().map_err(io::Error::other)?;
    let device = match selected {
        Some(id) => host.device_by_id(&id.parse().map_err(io::Error::other)?),
        None => host.default_input_device(),
    };
    device.ok_or_else(|| io::Error::other("未找到可用的麦克风"))
}

fn open_session(
    directory: &Path,
    selected: Option<&str>,
) -> io::Result<(Recording<WavChunkWriter>, Input)> {
    let input = open_input(selected)?;
    clear_empty_recording(directory)?;
    let mut session = Recording::new(WavChunkWriter::create(directory)?);
    session.start()?;
    Ok((session, input))
}

fn open_input(selected: Option<&str>) -> io::Result<Input> {
    let device = selected_device(selected)?;
    let id = device.id().map_err(io::Error::other)?;
    let supported = device.default_input_config().map_err(io::Error::other)?;
    let config = supported.config();
    let format = supported.sample_format();
    let (pcm_tx, pcm) = mpsc::sync_channel(32);
    let (error_tx, errors) = mpsc::sync_channel(1);
    macro_rules! build {
        ($sample:ty) => {
            open_stream::<$sample>(&device, config, pcm_tx, error_tx)
        };
    }
    let stream = match format {
        SampleFormat::I8 => build!(i8),
        SampleFormat::I16 => build!(i16),
        SampleFormat::I24 => build!(cpal::I24),
        SampleFormat::I32 => build!(i32),
        SampleFormat::I64 => build!(i64),
        SampleFormat::U8 => build!(u8),
        SampleFormat::U16 => build!(u16),
        SampleFormat::U24 => build!(cpal::U24),
        SampleFormat::U32 => build!(u32),
        SampleFormat::U64 => build!(u64),
        SampleFormat::F32 => build!(f32),
        SampleFormat::F64 => build!(f64),
        _ => Err(io::Error::other("麦克风使用了不支持的样本格式")),
    }?;
    stream.play().map_err(io::Error::other)?;
    Ok(Input {
        stream,
        pcm,
        errors,
        id,
        config,
        format,
    })
}

fn open_stream<T: SizedSample>(
    device: &Device,
    config: StreamConfig,
    pcm: SyncSender<Vec<i16>>,
    errors: SyncSender<String>,
) -> io::Result<Stream>
where
    f32: FromSample<T>,
{
    let mut resampler = Resampler::new(config.sample_rate)?;
    let channels = usize::from(config.channels);
    if channels == 0 {
        return Err(io::Error::other("麦克风未提供输入声道"));
    }
    let callback_errors = errors.clone();
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                let mut samples = Vec::with_capacity(data.len() / channels);
                for frame in data.chunks_exact(channels) {
                    let value = frame
                        .iter()
                        .map(|sample| f32::from_sample_(*sample))
                        .sum::<f32>();
                    resampler.push(value / channels as f32, &mut samples);
                }
                if let Err(TrySendError::Full(_)) = pcm.try_send(samples) {
                    let _ = callback_errors
                        .try_send("写盘速度不足，录音已停止。已写入的分片仍可处理。".into());
                }
            },
            move |error| {
                let _ = errors.try_send(format!("麦克风输入中断：{error}"));
            },
            None,
        )
        .map_err(io::Error::other)
}

fn drive(
    mut session: Recording<WavChunkWriter>,
    input: Input,
    selected: Option<&str>,
    commands: &Receiver<CaptureControl>,
    snapshot: &Snapshot,
    emit: &impl Fn(CaptureEvent),
) {
    let state = |state: RecordingState, code| {
        snapshot.state.store(code, Ordering::Release);
        emit(CaptureEvent::State(
            state,
            snapshot.elapsed_ms.load(Ordering::Acquire),
        ));
    };
    let ingest = |session: &mut Recording<WavChunkWriter>, pcm: &[i16]| {
        session.input(pcm, |level| emit(CaptureEvent::Level(level)))?;
        snapshot
            .elapsed_ms
            .store(session.elapsed_ms(), Ordering::Release);
        Ok::<_, io::Error>(())
    };
    let close_input = |active: Input, session: &mut Recording<WavChunkWriter>| {
        drop(active.stream);
        for pcm in active.pcm.try_iter() {
            ingest(session, &pcm)?;
        }
        Ok::<_, io::Error>(())
    };
    let mut input = Some(input);
    state(RecordingState::Recording, 1);
    let mut last_check = Instant::now();
    let result = (|| -> io::Result<()> {
        loop {
            match commands.recv_timeout(Duration::from_millis(10)) {
                Ok(CaptureControl::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Ok(());
                }
                Ok(CaptureControl::Pause) if input.is_some() => {
                    if let Some(active) = input.take() {
                        close_input(active, &mut session)?;
                    }
                    session.pause()?;
                    state(RecordingState::Paused, 2);
                }
                Ok(CaptureControl::Resume) if input.is_none() => match open_input(selected) {
                    Ok(active) => {
                        session.start()?;
                        input = Some(active);
                        last_check = Instant::now();
                        state(RecordingState::Recording, 1);
                    }
                    Err(error) => emit(CaptureEvent::Error(format!("无法恢复录音：{error}"))),
                },
                _ => {}
            }
            if let Some(active) = &input {
                if let Ok(error) = active.errors.try_recv() {
                    return Err(io::Error::other(error));
                }
                for pcm in active.pcm.try_iter().take(32) {
                    ingest(&mut session, &pcm)?;
                }
                if last_check.elapsed() >= Duration::from_secs(1) {
                    check_device(active, selected)?;
                    last_check = Instant::now();
                }
            }
        }
    })();
    if let Err(error) = result {
        emit(CaptureEvent::Error(error.to_string()));
    }
    state(RecordingState::Finalizing, 3);
    if let Some(active) = input
        && let Err(error) = close_input(active, &mut session)
    {
        emit(CaptureEvent::Error(error.to_string()));
    }
    if let Err(error) = session
        .begin_finish()
        .and_then(|()| session.finish(|writer| writer.finish().map(|_| ())))
    {
        emit(CaptureEvent::Error(format!("无法提交录音尾片：{error}")));
    }
    state(RecordingState::Idle, 0);
}

fn check_device(input: &Input, selected: Option<&str>) -> io::Result<()> {
    let changed = || io::Error::other("麦克风已断开，或采样格式已变化。已保存的录音仍可处理。");
    let device = selected_device(selected).map_err(|_| changed())?;
    let config = device.default_input_config().map_err(|_| changed())?;
    if device.id().map_err(|_| changed())? != input.id
        || config.sample_rate() != input.config.sample_rate
        || config.channels() != input.config.channels
        || config.sample_format() != input.format
    {
        return Err(changed());
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn headless_linux_returns_no_devices() {
        if std::env::var_os("BUBO_EXPECT_NO_AUDIO").is_some() {
            assert!(super::input_devices().is_empty());
        }
    }
}
