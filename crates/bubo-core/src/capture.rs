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
    recording::{Level, LevelMeter, Recording, RecordingState},
};

const RECORDING_SIGNAL_WINDOW: Duration = Duration::from_secs(2);
const MICROPHONE_TEST_WINDOW: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("{operation}：{source}")]
    Microphone {
        operation: &'static str,
        source: io::Error,
    },
    #[error(transparent)]
    Other(#[from] io::Error),
}

impl CaptureError {
    fn microphone(operation: &'static str, source: impl Into<io::Error>) -> Self {
        Self::Microphone {
            operation,
            source: source.into(),
        }
    }

    pub fn is_microphone(&self) -> bool {
        matches!(self, Self::Microphone { .. })
    }
}

#[derive(Default)]
struct SignalCheck {
    heard_signal: bool,
}

impl SignalCheck {
    fn observe(&mut self, pcm: &[i16]) {
        self.heard_signal |= pcm.iter().any(|&sample| sample != 0);
    }

    fn check(&self, elapsed: Duration, window: Duration) -> Result<(), CaptureError> {
        if !self.heard_signal && elapsed >= window {
            return Err(CaptureError::microphone(
                "采集不到麦克风信号",
                io::Error::other(format!(
                    "{} 秒内没有输入样本或电平始终为零",
                    window.as_secs()
                )),
            ));
        }
        Ok(())
    }
}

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
    Error(CaptureError),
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
    ) -> Result<Self, CaptureError> {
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
    errors: Receiver<CaptureError>,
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
) -> Result<(Recording<WavChunkWriter>, Input), CaptureError> {
    let input = open_input(selected)?;
    clear_empty_recording(directory)?;
    let mut session = Recording::new(WavChunkWriter::create(directory)?);
    session.start()?;
    Ok((session, input))
}

fn open_input(selected: Option<&str>) -> Result<Input, CaptureError> {
    let open_error = |error| CaptureError::microphone("无法打开麦克风", error);
    let input = build_input(selected).map_err(open_error)?;
    input.stream.play().map_err(|error| {
        CaptureError::microphone("无法启动麦克风输入流", io::Error::other(error))
    })?;
    Ok(input)
}

fn build_input(selected: Option<&str>) -> io::Result<Input> {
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
    errors: SyncSender<CaptureError>,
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
                        .try_send(io::Error::other("音频缓冲区已满，输入处理速度不足").into());
                }
            },
            move |error| {
                let _ = errors.try_send(CaptureError::microphone(
                    "麦克风输入中断",
                    io::Error::other(error),
                ));
            },
            None,
        )
        .map_err(io::Error::other)
}

/// Call on a blocking worker before opening a stream or starting its signal timer.
pub fn request_microphone_access() -> Result<(), CaptureError> {
    #[cfg(target_os = "macos")]
    {
        use block2::RcBlock;
        use objc2::{rc::autoreleasepool, runtime::Bool};
        use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};

        let permission_error = |cause| CaptureError::microphone("macOS 麦克风授权失败", cause);
        autoreleasepool(|_| {
            // AVMediaTypeAudio is the AVFoundation constant for microphone capture.
            let audio = unsafe { AVMediaTypeAudio }
                .ok_or_else(|| permission_error(io::Error::other("AVMediaTypeAudio 不可用")))?;
            let status = unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) };
            let status = match status {
                AVAuthorizationStatus::Authorized => return Ok(()),
                AVAuthorizationStatus::NotDetermined => {
                    let (reply, granted) = mpsc::channel();
                    let callback = RcBlock::new(move |allowed: Bool| {
                        let _ = reply.send(allowed.as_bool());
                    });
                    // The callback owns its sender and can run on AVFoundation's queue.
                    unsafe {
                        AVCaptureDevice::requestAccessForMediaType_completionHandler(
                            audio, &callback,
                        );
                    }
                    if granted
                        .recv()
                        .map_err(io::Error::other)
                        .map_err(permission_error)?
                    {
                        return Ok(());
                    }
                    unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) }
                }
                status => status,
            };
            Err(permission_error(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("AVAuthorizationStatus({})", status.0),
            )))
        })?;
    }
    Ok(())
}

pub fn test_microphone(
    selected: Option<&str>,
    mut emit: impl FnMut(Level),
) -> Result<(), CaptureError> {
    let input = open_input(selected)?;
    let started = Instant::now();
    let mut signal = SignalCheck::default();
    let mut meter = LevelMeter::default();
    loop {
        if let Ok(error) = input.errors.try_recv() {
            return Err(match error {
                CaptureError::Other(source) => CaptureError::microphone("麦克风测试失败", source),
                error => error,
            });
        }
        let remaining = MICROPHONE_TEST_WINDOW.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return signal.check(started.elapsed(), MICROPHONE_TEST_WINDOW);
        }
        match input.pcm.recv_timeout(remaining.min(POLL_INTERVAL)) {
            Ok(pcm) => {
                signal.observe(&pcm);
                meter.input(&pcm, &mut emit);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(error) => {
                return Err(CaptureError::microphone(
                    "麦克风输入中断",
                    io::Error::other(error),
                ));
            }
        }
    }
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
    let mut signal_check = Some((last_check, SignalCheck::default()));
    let result = (|| -> Result<(), CaptureError> {
        loop {
            match commands.recv_timeout(POLL_INTERVAL) {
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
                        signal_check = Some((last_check, SignalCheck::default()));
                        state(RecordingState::Recording, 1);
                    }
                    Err(error) => emit(CaptureEvent::Error(error)),
                },
                _ => {}
            }
            if let Some(active) = &input {
                if let Ok(error) = active.errors.try_recv() {
                    return Err(error);
                }
                for pcm in active.pcm.try_iter().take(32) {
                    if let Some((_, signal)) = &mut signal_check {
                        signal.observe(&pcm);
                    }
                    ingest(&mut session, &pcm)?;
                }
                if let Some((started, signal)) = &signal_check {
                    if let Err(error) = signal.check(started.elapsed(), RECORDING_SIGNAL_WINDOW) {
                        emit(CaptureEvent::Error(error));
                        signal_check = None;
                    } else if signal.heard_signal {
                        signal_check = None;
                    }
                }
                if last_check.elapsed() >= Duration::from_secs(1) {
                    check_device(active, selected)?;
                    last_check = Instant::now();
                }
            }
        }
    })();
    let mut complete = result.is_ok();
    if let Err(error) = result {
        emit(CaptureEvent::Error(error));
    }
    state(RecordingState::Finalizing, 3);
    if let Some(active) = input
        && let Err(error) = close_input(active, &mut session)
    {
        complete = false;
        emit(CaptureEvent::Error(error.into()));
    }
    if let Err(error) = session.begin_finish().and_then(|()| {
        session.finish(|writer| {
            if complete {
                writer.finish()
            } else {
                writer.finish_interrupted()
            }
            .map(|_| ())
        })
    }) {
        emit(CaptureEvent::Error(
            io::Error::other(format!("无法提交录音尾片：{error}")).into(),
        ));
    }
    state(RecordingState::Idle, 0);
}

fn check_device(input: &Input, selected: Option<&str>) -> Result<(), CaptureError> {
    let changed = |source| CaptureError::microphone("麦克风已断开或采样格式已变化", source);
    let device = selected_device(selected).map_err(changed)?;
    let config = device
        .default_input_config()
        .map_err(|error| changed(io::Error::other(error)))?;
    if device
        .id()
        .map_err(|error| changed(io::Error::other(error)))?
        != input.id
        || config.sample_rate() != input.config.sample_rate
        || config.channels() != input.config.channels
        || config.sample_format() != input.format
    {
        return Err(changed(io::Error::other("已保存的录音仍可处理")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_linux_returns_no_devices() {
        if std::env::var_os("BUBO_EXPECT_NO_AUDIO").is_some() {
            assert!(super::input_devices().is_empty());
        }
    }

    #[test]
    fn missing_callbacks_and_zero_samples_fail_only_at_the_deadline() {
        for pcm in [&[][..], &[0; 800][..]] {
            let mut signal = SignalCheck::default();
            signal.observe(pcm);
            for window in [RECORDING_SIGNAL_WINDOW, MICROPHONE_TEST_WINDOW] {
                assert!(
                    signal
                        .check(window - Duration::from_millis(1), window)
                        .is_ok()
                );
                let error = signal.check(window, window).unwrap_err();
                assert!(error.is_microphone());
                assert!(
                    error
                        .to_string()
                        .contains(&format!("{} 秒", window.as_secs()))
                );
            }
        }
    }

    #[test]
    fn a_nonzero_sample_passes_even_if_followed_by_silence() {
        let mut signal = SignalCheck::default();
        signal.observe(&[0, -1, 0]);
        signal.observe(&[0; 800]);
        assert!(
            signal
                .check(MICROPHONE_TEST_WINDOW, MICROPHONE_TEST_WINDOW)
                .is_ok()
        );
    }

    #[test]
    fn microphone_errors_preserve_the_backend_message_and_leave_io_errors_generic() {
        for operation in ["无法打开麦克风", "无法启动麦克风输入流"] {
            let error =
                CaptureError::microphone(operation, io::Error::other("CoreAudio OSStatus -50"));
            assert!(error.is_microphone());
            assert_eq!(
                error.to_string(),
                format!("{operation}：CoreAudio OSStatus -50")
            );
        }
        let error = CaptureError::from(io::Error::other("disk full"));
        assert!(!error.is_microphone());
        assert_eq!(error.to_string(), "disk full");
    }
}
