use std::{
    collections::BTreeSet,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::{SystemTime, UNIX_EPOCH},
};

use bubo_core::{
    asr::AsrModel,
    audio::{self, AudioManifest, RecordingHealth},
    capture::{self, CaptureControl, CaptureError, CaptureEvent, CaptureHandle, InputDevice},
    export::{self, ExportFormat, TranscriptSegment},
    model::{Meeting, MeetingId, Note, Participant, ParticipantId, RecordingSwitch},
    paths::{AppPaths, Preferences},
    pipeline::{Cancellation, Progress, ProgressTracker, Stage},
    question::{MeetingQuestion, QuestionRequest},
    recording::{Level, RecordingState},
    speech::{SpeechJob, SpeechOptions, SpeechRun},
    store::{ExportRecord, MeetingData, SPEAKER_COLORS, SegmentRange, SpeechStatus, Store},
    summary::{CodexStatus, SummaryError, SummaryStage},
};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow, ipc::Channel};
use tauri_plugin_dialog::DialogExt;

pub struct Desktop {
    pub paths: AppPaths,
    pub store: Mutex<Store>,
    pub activity: Mutex<Activity>,
}

#[derive(Default)]
pub struct Activity {
    recording: Option<(MeetingId, CaptureHandle)>,
    starting_recording: Option<MeetingId>,
    testing_microphone: bool,
    processing: Option<Processing>,
    importing: Option<MeetingId>,
    summarizing: Option<Summarizing>,
    questioning: Option<Questioning>,
    probing_codex: bool,
}

struct Summarizing {
    meeting: MeetingId,
    cancel: Arc<Cancellation>,
}

struct Questioning {
    meeting: MeetingId,
    cancel: Arc<Cancellation>,
}

struct Processing {
    meeting: MeetingId,
    cancel: Arc<Cancellation>,
    progress: Progress,
}

#[derive(Clone, Serialize)]
pub struct RecordingStatus {
    meeting: MeetingId,
    state: RecordingState,
    elapsed_ms: u64,
}

#[derive(Serialize)]
pub struct MarkResult {
    at_ms: u64,
    resolved: Option<Participant>,
}

#[derive(Clone, Serialize)]
pub struct RecordingLevel {
    meeting: MeetingId,
    #[serde(flatten)]
    level: Level,
}

#[derive(Clone, Serialize)]
pub struct RecordingError {
    meeting: MeetingId,
    #[serde(flatten)]
    error: AudioCommandError,
}

#[derive(Clone, Serialize)]
pub struct AudioCommandError {
    message: String,
    microphone: bool,
}

impl From<CaptureError> for AudioCommandError {
    fn from(error: CaptureError) -> Self {
        Self {
            message: error.to_string(),
            microphone: error.is_microphone(),
        }
    }
}

impl From<String> for AudioCommandError {
    fn from(message: String) -> Self {
        Self {
            message,
            microphone: false,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct PipelineProgress {
    meeting: MeetingId,
    #[serde(flatten)]
    progress: Progress,
}

#[derive(Serialize)]
pub struct Bootstrap {
    acknowledged: bool,
    meetings: Vec<Meeting>,
    recording: Option<RecordingStatus>,
    recording_switches: Vec<RecordingSwitch>,
    processing: Option<PipelineProgress>,
    importing: Option<MeetingId>,
    summary_enabled: bool,
    preferences: Preferences,
    asr_model: AsrModel,
}

#[derive(Serialize)]
pub struct MeetingView {
    #[serde(flatten)]
    data: MeetingData,
    segments: Vec<TranscriptSegment>,
    speaker_undo: Option<SegmentRange>,
    speech_status: Option<SpeechStatus>,
    questions: Vec<MeetingQuestion>,
    automatic_speakers: Vec<AutomaticSpeaker>,
    audio: AudioManifest,
    audio_health: RecordingHealth,
    summary_error_detail: Option<String>,
}

#[derive(Serialize)]
struct AutomaticSpeaker {
    label: String,
    name: String,
}

type Result<T> = std::result::Result<T, String>;

impl Desktop {
    fn store(&self) -> Result<MutexGuard<'_, Store>> {
        self.store.lock().map_err(|_| "会议数据库暂不可用".into())
    }

    fn activity(&self) -> Result<MutexGuard<'_, Activity>> {
        self.activity
            .lock()
            .map_err(|_| "后台任务状态暂不可用".into())
    }

    fn summary_enabled(&self) -> Result<bool> {
        match fs::read(self.paths.root.join("summary-disabled")) {
            Ok(_) => Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(display(error)),
        }
    }

    pub fn shutdown(&self) {
        if let Ok(mut activity) = self.activity() {
            if let Some(job) = &activity.processing {
                job.cancel.cancel();
            }
            if let Some(job) = &activity.summarizing {
                job.cancel.cancel();
            }
            if let Some(job) = &activity.questioning {
                job.cancel.cancel();
            }
            let recording = activity.recording.take();
            drop(activity);
            drop(recording);
        }
    }
}

impl Activity {
    fn recording_status(&self) -> Option<RecordingStatus> {
        let (meeting, capture) = self.recording.as_ref()?;
        let state = capture.state();
        (state != RecordingState::Idle).then(|| RecordingStatus {
            meeting: *meeting,
            state,
            elapsed_ms: capture.elapsed_ms(),
        })
    }

    fn require_idle(&self) -> Result<()> {
        if self.testing_microphone {
            return Err("请等待麦克风测试结束".into());
        }
        if self.recording_status().is_some()
            || self.starting_recording.is_some()
            || self.processing.is_some()
            || self.importing.is_some()
        {
            return Err("请先结束当前录音、导入或处理任务".into());
        }
        Ok(())
    }

    fn require_meeting_idle(&self, meeting: MeetingId) -> Result<()> {
        if self
            .recording_status()
            .is_some_and(|active| active.meeting == meeting)
            || self.starting_recording == Some(meeting)
            || self
                .processing
                .as_ref()
                .is_some_and(|job| job.meeting == meeting)
            || self.importing == Some(meeting)
            || self
                .summarizing
                .as_ref()
                .is_some_and(|job| job.meeting == meeting)
            || self
                .questioning
                .as_ref()
                .is_some_and(|job| job.meeting == meeting)
        {
            return Err("请先结束此会议正在运行的任务".into());
        }
        Ok(())
    }
}

fn display(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn title(text: &str) -> Result<&str> {
    let text = text.trim();
    if text.is_empty() {
        return Err("名称不能为空".into());
    }
    Ok(text)
}

fn audio_status(directory: &std::path::Path) -> Result<AudioManifest> {
    match audio::recover(directory) {
        Ok(audio) => Ok(audio),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(AudioManifest::default()),
        Err(error) => Err(display(error)),
    }
}

#[tauri::command]
pub async fn bootstrap(app: AppHandle) -> Result<Bootstrap> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Desktop>();
        let activity = state.activity()?;
        let store = state.store()?;
        let recording = activity.recording_status();
        let recording_switches = match &recording {
            Some(active) => store.recording_switches(active.meeting).map_err(display)?,
            None => Vec::new(),
        };
        Ok(Bootstrap {
            acknowledged: state.paths.root.join("privacy-acknowledged").is_file(),
            meetings: store.list_meetings().map_err(display)?,
            recording,
            recording_switches,
            processing: activity.processing.as_ref().map(|job| PipelineProgress {
                meeting: job.meeting,
                progress: job.progress.clone(),
            }),
            importing: activity.importing,
            summary_enabled: state.summary_enabled()?,
            preferences: state.paths.preferences().map_err(display)?,
            asr_model: state.paths.asr_model().map_err(display)?,
        })
    })
    .await
    .map_err(display)?
}

#[tauri::command]
pub fn set_asr_model(state: State<'_, Desktop>, model: AsrModel) -> Result<()> {
    let _activity = state.activity()?;
    state.paths.set_asr_model(model).map_err(display)
}

#[tauri::command]
pub fn set_preferences(
    state: State<'_, Desktop>,
    mut preferences: Preferences,
) -> Result<Preferences> {
    let _activity = state.activity()?;
    preferences.codex_path = preferences.codex_path.trim().into();
    preferences.codex_model = preferences.codex_model.trim().into();
    preferences.glossary = preferences
        .glossary
        .iter()
        .flat_map(|term| term.lines())
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .map(str::to_owned)
        .collect();
    state.paths.set_preferences(&preferences).map_err(display)?;
    Ok(preferences)
}

#[tauri::command]
pub async fn codex_status(app: AppHandle) -> Result<CodexStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        Ok(app
            .state::<Desktop>()
            .paths
            .codex()
            .map_err(display)?
            .inspect())
    })
    .await
    .map_err(display)?
}

#[tauri::command]
pub async fn reprobe_codex(app: AppHandle, progress: Channel<SummaryStage>) -> Result<CodexStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Desktop>();
        let codex = {
            let mut activity = state.activity()?;
            if activity.summarizing.is_some()
                || activity.questioning.is_some()
                || activity.probing_codex
            {
                return Err("Codex 正在运行，请稍后重新探测".into());
            }
            let codex = state.paths.codex().map_err(display)?;
            activity.probing_codex = true;
            codex
        };
        let status = codex.reprobe_connection(|stage| {
            let _ = progress.send(stage);
        });
        state.activity()?.probing_codex = false;
        Ok(status)
    })
    .await
    .map_err(display)?
}

fn probe_codex(app: AppHandle) {
    tauri::async_runtime::spawn_blocking(move || {
        if let Ok(codex) = app.state::<Desktop>().paths.codex() {
            codex.inspect();
        }
    });
}

pub fn probe_codex_at_startup(app: AppHandle) {
    let state = app.state::<Desktop>();
    if state.paths.has_codex_bridge()
        || (state.summary_enabled().unwrap_or(false) && !state.paths.has_codex_runtime())
    {
        probe_codex(app.clone());
    }
}

#[tauri::command]
pub fn set_summary_enabled(app: AppHandle, state: State<'_, Desktop>, enabled: bool) -> Result<()> {
    let activity = state.activity()?;
    if activity.summarizing.is_some() {
        return Err("请先等待当前纪要生成完成".into());
    }
    let path = state.paths.root.join("summary-disabled");
    if enabled {
        match fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(display(error));
            }
            _ => {}
        }
        probe_codex(app);
        Ok(())
    } else {
        fs::write(path, b"1\n").map_err(display)
    }
}

#[tauri::command]
pub async fn generate_summary(
    app: AppHandle,
    meeting: MeetingId,
    consent: bool,
    progress: Channel<SummaryStage>,
) -> Result<()> {
    if !consent {
        return Err("请先确认 Codex 云端推理提示".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Desktop>();
        let cancel = Arc::new(Cancellation::default());
        let (snapshot, codex) = {
            let mut activity = state.activity()?;
            activity.require_meeting_idle(meeting)?;
            if activity.summarizing.is_some() || activity.questioning.is_some() {
                return Err("Codex 正在处理另一条请求，请稍后重试".into());
            }
            if activity.probing_codex {
                return Err("正在探测 Codex 连接方式，请稍后生成纪要".into());
            }
            if !state.summary_enabled()? {
                return Err("纪要功能已关闭".into());
            }
            let snapshot = state.store()?.meeting_data(meeting).map_err(display)?;
            let codex = state.paths.codex().map_err(display)?;
            activity.summarizing = Some(Summarizing {
                meeting,
                cancel: cancel.clone(),
            });
            (snapshot, codex)
        };

        let generated = codex.generate_controlled(&snapshot, &cancel, |stage| {
            let _ = progress.send(stage);
        });
        let mut activity = state.activity()?;
        activity.summarizing = None;
        let mut store = state.store()?;
        if cancel.check().is_err() {
            return store
                .set_summary_error(meeting, &SummaryError::Cancelled.to_string())
                .map_err(display);
        }
        let current = store.meeting_data(meeting).map_err(display)?;
        if current.words != snapshot.words
            || current.notes != snapshot.notes
            || current.participants != snapshot.participants
            || current.speaker_mappings != snapshot.speaker_mappings
        {
            return store
                .set_summary_error(meeting, "会议资料已更新，请重新生成")
                .map_err(display);
        }
        match generated {
            Ok(summary) => store.set_summary(meeting, Some(&summary)).map_err(display),
            Err(error) => store
                .set_summary_failure(meeting, &error.to_string(), Some(&error.detail))
                .map_err(display),
        }
    })
    .await
    .map_err(display)?
}

#[tauri::command]
pub async fn ask_meeting_question(
    app: AppHandle,
    meeting: MeetingId,
    request: QuestionRequest,
) -> Result<()> {
    if !request.consent {
        return Err("请先确认本次问题与所选转录可发送给 Codex".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Desktop>();
        let cancel = Arc::new(Cancellation::default());
        let (prepared, codex) = {
            let mut activity = state.activity()?;
            activity.require_meeting_idle(meeting)?;
            if activity.questioning.is_some()
                || activity.summarizing.is_some()
                || activity.probing_codex
            {
                return Err("Codex 正在处理另一条请求，请稍后重试".into());
            }
            let mut store = state.store()?;
            if store
                .question_saved(meeting, &request.request_id)
                .map_err(display)?
            {
                return Ok(());
            }
            let data = store.meeting_data(meeting).map_err(display)?;
            let prepared = request
                .authorize(&export::transcript(&data))
                .map_err(display)?;
            let codex = state.paths.codex().map_err(display)?;
            activity.questioning = Some(Questioning {
                meeting,
                cancel: Arc::clone(&cancel),
            });
            (prepared, codex)
        };

        let answer = codex.answer_meeting_question(&prepared, &cancel);
        let mut activity = state.activity()?;
        activity.questioning = None;
        let answer = answer.map_err(display)?;
        cancel.check().map_err(display)?;
        state
            .store()?
            .save_meeting_question(meeting, &prepared, &answer)
            .map_err(display)
    })
    .await
    .map_err(display)?
}

#[tauri::command]
pub fn cancel_summary(state: State<'_, Desktop>, meeting: MeetingId) -> Result<()> {
    let activity = state.activity()?;
    if let Some(job) = &activity.summarizing
        && job.meeting == meeting
    {
        job.cancel.cancel();
    }
    Ok(())
}

#[tauri::command]
pub fn accept_privacy(state: State<'_, Desktop>) -> Result<()> {
    fs::write(state.paths.root.join("privacy-acknowledged"), b"1\n").map_err(display)
}

#[tauri::command]
pub fn list_meetings(state: State<'_, Desktop>) -> Result<Vec<Meeting>> {
    state.store()?.list_meetings().map_err(display)
}

#[tauri::command]
pub fn open_meeting(state: State<'_, Desktop>, meeting: MeetingId) -> Result<MeetingView> {
    let activity = state.activity()?;
    let mut store = state.store()?;
    let (audio, audio_health) = store.inspect_meeting_audio(meeting).map_err(display)?;
    if audio_health != RecordingHealth::TranscriptMismatch
        && !audio.chunks.is_empty()
        && activity.starting_recording != Some(meeting)
        && activity
            .recording_status()
            .is_none_or(|active| active.meeting != meeting)
    {
        store
            .finalize_recording_marks(meeting, audio.total_duration_ms)
            .map_err(display)?;
    }
    let data = store.meeting_data(meeting).map_err(display)?;
    let segments = export::transcript(&data);
    let automatic_speakers = data
        .diarization_intervals
        .iter()
        .map(|interval| &interval.speaker_label)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|label| AutomaticSpeaker {
            label: label.clone(),
            name: export::automatic_speaker_name(label),
        })
        .collect();
    Ok(MeetingView {
        data,
        segments,
        speaker_undo: store.last_segment_correction(meeting),
        speech_status: store.speech_status(meeting).map_err(display)?,
        questions: store.meeting_questions(meeting).map_err(display)?,
        automatic_speakers,
        audio,
        audio_health,
        summary_error_detail: store.summary_error_detail(meeting).map_err(display)?,
    })
}

#[tauri::command]
pub fn create_meeting(state: State<'_, Desktop>) -> Result<Meeting> {
    state
        .store()?
        .create_default_meeting(now())
        .map_err(display)
}

#[tauri::command]
pub fn rename_meeting(
    state: State<'_, Desktop>,
    meeting: MeetingId,
    name: String,
) -> Result<Meeting> {
    let name = title(&name)?;
    if name.chars().count() > 160 {
        return Err("会议名称不能超过 160 个字".into());
    }
    state
        .store()?
        .rename_meeting(meeting, name)
        .map_err(display)
}

#[tauri::command]
pub fn meeting_audio_duration(state: State<'_, Desktop>, meeting: MeetingId) -> Result<u64> {
    let activity = state.activity()?;
    activity.require_meeting_idle(meeting)?;
    let directory = state.store()?.meeting_directory(meeting).map_err(display)?;
    audio_status(&directory).map(|audio| audio.total_duration_ms)
}

#[tauri::command]
pub fn rename_speaker(
    state: State<'_, Desktop>,
    meeting: MeetingId,
    label: String,
    name: String,
) -> Result<()> {
    let activity = state.activity()?;
    activity.require_meeting_idle(meeting)?;
    state
        .store()?
        .rename_speaker(meeting, &label, title(&name)?)
        .map_err(display)
}

#[tauri::command]
pub fn delete_meeting(state: State<'_, Desktop>, meeting: MeetingId) -> Result<()> {
    let activity = state.activity()?;
    activity.require_meeting_idle(meeting)?;
    state.store()?.delete_meeting(meeting).map_err(display)
}

#[tauri::command]
pub async fn list_inputs() -> Result<Vec<InputDevice>> {
    tauri::async_runtime::spawn_blocking(capture::input_devices)
        .await
        .map_err(display)
}

fn new_audio_directory(
    state: &Desktop,
    activity: &Activity,
    meeting: MeetingId,
) -> Result<PathBuf> {
    activity.require_idle()?;
    activity.require_meeting_idle(meeting)?;
    state
        .store()?
        .new_recording_directory(meeting)
        .map_err(display)
}

#[tauri::command]
pub async fn start_recording(
    app: AppHandle,
    meeting: MeetingId,
    device: Option<String>,
) -> std::result::Result<(), AudioCommandError> {
    let state = app.state::<Desktop>();
    let directory = {
        let mut activity = state.activity()?;
        let directory = new_audio_directory(&state, &activity, meeting)?;
        activity.starting_recording = Some(meeting);
        directory
    };
    let events = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        capture::request_microphone_access()?;
        let desktop = events.state::<Desktop>();
        let store = desktop.store()?;
        store.new_recording_directory(meeting).map_err(display)?;
        store.reset_recording_switches(meeting).map_err(display)?;
        drop(store);
        let handle = CaptureHandle::start(directory, device, move |event| match event {
            CaptureEvent::State(state, elapsed_ms) => {
                let _ = events.emit(
                    "recording-state",
                    RecordingStatus {
                        meeting,
                        state,
                        elapsed_ms,
                    },
                );
            }
            CaptureEvent::Level(level) => {
                let _ = events.emit("recording-level", RecordingLevel { meeting, level });
            }
            CaptureEvent::Error(error) => {
                let _ = events.emit(
                    "recording-error",
                    RecordingError {
                        meeting,
                        error: error.into(),
                    },
                );
            }
        })?;
        Ok::<_, AudioCommandError>(handle)
    })
    .await;
    let mut activity = state.activity()?;
    activity.starting_recording = None;
    activity.recording = Some((meeting, result.map_err(display)??));
    Ok(())
}

#[tauri::command]
pub async fn test_microphone(
    app: AppHandle,
    device: Option<String>,
    levels: Channel<Level>,
) -> std::result::Result<(), AudioCommandError> {
    let state = app.state::<Desktop>();
    {
        let mut activity = state.activity()?;
        activity.require_idle()?;
        activity.testing_microphone = true;
    }
    let result = tauri::async_runtime::spawn_blocking(move || {
        capture::request_microphone_access()?;
        capture::test_microphone(device.as_deref(), |level| {
            let _ = levels.send(level);
        })
    })
    .await;
    state.activity()?.testing_microphone = false;
    result.map_err(display)?.map_err(Into::into)
}

#[tauri::command]
pub async fn open_microphone_settings() -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        tauri::async_runtime::spawn_blocking(|| {
            let output = std::process::Command::new("/usr/bin/open")
                .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone")
                .output()
                .map_err(display)?;
            if !output.status.success() {
                return Err(format!(
                    "无法打开系统设置（{}）{}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim(),
                ));
            }
            Ok(())
        })
        .await
        .map_err(display)?
    }
    #[cfg(not(target_os = "macos"))]
    Err("此系统无法打开 macOS 麦克风设置".into())
}

#[tauri::command]
pub fn control_recording(
    state: State<'_, Desktop>,
    meeting: MeetingId,
    control: CaptureControl,
) -> Result<()> {
    let activity = state.activity()?;
    let (_, handle) = activity
        .recording
        .as_ref()
        .filter(|(id, _)| *id == meeting)
        .ok_or_else(|| "此会议没有进行中的录音".to_string())?;
    handle.control(control).map_err(display)
}

#[tauri::command]
pub fn mark_speaker(
    state: State<'_, Desktop>,
    meeting: MeetingId,
    participant: Option<ParticipantId>,
    shortcut: Option<u8>,
) -> Result<MarkResult> {
    let activity = state.activity()?;
    let (_, handle) = activity
        .recording
        .as_ref()
        .filter(|(id, handle)| *id == meeting && handle.state() == RecordingState::Recording)
        .ok_or_else(|| "开始录音后才能标记发言人".to_string())?;
    let at_ms = handle.elapsed_ms();
    let mut store = state.store()?;
    let resolved = match shortcut {
        Some(number) if participant.is_none() => Some(
            store
                .record_shortcut_switch(meeting, at_ms, number)
                .map_err(display)?,
        ),
        Some(_) => return Err("无效的发言人编号".into()),
        None => {
            store
                .record_speaker_switch(meeting, at_ms, participant)
                .map_err(display)?;
            None
        }
    };
    Ok(MarkResult { at_ms, resolved })
}

#[tauri::command]
pub async fn import_audio(window: WebviewWindow, meeting: MeetingId) -> Result<bool> {
    let app = window.app_handle().clone();
    let state = app.state::<Desktop>();
    let directory = {
        let mut activity = state.activity()?;
        let directory = new_audio_directory(&state, &activity, meeting)?;
        activity.importing = Some(meeting);
        directory
    };
    let result = tauri::async_runtime::spawn_blocking(move || {
        let Some(source) = window
            .app_handle()
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("导入 WAV 文件")
            .add_filter("WAV 音频", &["wav"])
            .blocking_pick_file()
        else {
            return Ok(false);
        };
        let source = source.into_path().map_err(display)?;
        audio::import_wav(&source, &directory)
            .map(|_| true)
            .map_err(display)
    })
    .await;
    state.activity()?.importing = None;
    result.map_err(display)?
}

#[tauri::command]
pub fn start_pipeline(
    app: AppHandle,
    meeting: MeetingId,
    mut options: SpeechOptions,
) -> Result<()> {
    let state = app.state::<Desktop>();
    options.model = state.paths.asr_model().map_err(display)?;
    let preferences = state.paths.preferences().map_err(display)?;
    preferences.apply_transcription(&mut options.transcription);
    options.restore_punctuation = preferences.restore_punctuation;
    start_speech_job(app, meeting, SpeechRun::Full(options))
}

#[tauri::command]
pub fn retry_diarization(
    app: AppHandle,
    meeting: MeetingId,
    expected_speakers: Option<u8>,
) -> Result<()> {
    start_speech_job(app, meeting, SpeechRun::RetrySeparation(expected_speakers))
}

fn start_speech_job(app: AppHandle, meeting: MeetingId, run: SpeechRun) -> Result<()> {
    let state = app.state::<Desktop>();
    let mut activity = state.activity()?;
    activity.require_idle()?;
    activity.require_meeting_idle(meeting)?;
    let directory = {
        let store = state.store()?;
        let (audio, health) = store.inspect_meeting_audio(meeting).map_err(display)?;
        if health == RecordingHealth::TranscriptMismatch {
            return Err(bubo_core::store::StoreError::TranscriptAudioMismatch.to_string());
        }
        if audio.chunks.is_empty() {
            return Err("请先录音或导入 WAV".into());
        }
        store.meeting_directory(meeting).map_err(display)?
    };
    let (stage, percent) = match &run {
        SpeechRun::Full(_) => (Stage::Models, 0),
        SpeechRun::RetrySeparation(_) => (Stage::Diarizing, 72),
    };
    let cancel = Arc::new(Cancellation::default());
    let initial = Progress {
        stage,
        percent,
        message: None,
    };
    activity.processing = Some(Processing {
        meeting,
        cancel: Arc::clone(&cancel),
        progress: initial.clone(),
    });
    let _ = app.emit(
        "pipeline-progress",
        PipelineProgress {
            meeting,
            progress: initial,
        },
    );
    drop(activity);
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<Desktop>();
        let report = |progress: Progress| {
            if let Ok(mut activity) = state.activity()
                && let Some(job) = &mut activity.processing
            {
                job.progress = progress.clone();
            }
            let _ = app.emit("pipeline-progress", PipelineProgress { meeting, progress });
        };
        let mut tracker = ProgressTracker::default();
        let outcome = SpeechJob {
            store: &state.store,
            meeting,
            directory: &directory,
            models: &state.paths.models,
            cancel: &cancel,
        }
        .run(run, &mut tracker, report);
        let (stage, message) = match outcome {
            Ok(()) => (Stage::Completed, None),
            Err(error) if error.cancelled() => (Stage::Cancelled, None),
            Err(error) => (Stage::Failed, Some(error.to_string())),
        };
        if let Ok(mut activity) = state.activity() {
            activity.processing = None;
            if let Some(progress) = tracker.update(stage, 1.0, message) {
                let _ = app.emit("pipeline-progress", PipelineProgress { meeting, progress });
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub fn cancel_pipeline(state: State<'_, Desktop>, meeting: MeetingId) -> Result<()> {
    let activity = state.activity()?;
    if let Some(job) = &activity.processing
        && job.meeting == meeting
    {
        job.cancel.cancel();
    }
    Ok(())
}

#[tauri::command]
pub fn add_participant(state: State<'_, Desktop>, meeting: MeetingId, name: String) -> Result<()> {
    let mut store = state.store()?;
    let data = store.meeting_data(meeting).map_err(display)?;
    let shortcut = (1..=9).find(|number| {
        !data
            .participants
            .iter()
            .any(|person| person.shortcut == Some(*number))
    });
    store
        .add_participant(
            meeting,
            title(&name)?,
            SPEAKER_COLORS[shortcut
                .map_or(data.participants.len(), |number| usize::from(number - 1))
                % SPEAKER_COLORS.len()],
            shortcut,
        )
        .map_err(display)?;
    Ok(())
}

#[tauri::command]
pub fn rename_participant(
    state: State<'_, Desktop>,
    meeting: MeetingId,
    participant: ParticipantId,
    name: String,
) -> Result<()> {
    let mut store = state.store()?;
    let mut person = store
        .meeting_data(meeting)
        .map_err(display)?
        .participants
        .into_iter()
        .find(|person| person.id == participant)
        .ok_or_else(|| "找不到参会者".to_string())?;
    person.name = title(&name)?.into();
    store.update_participant(&person).map_err(display)
}

#[tauri::command]
pub fn correct_segment(
    state: State<'_, Desktop>,
    meeting: MeetingId,
    start_ms: u64,
    end_ms: u64,
    participant: Option<ParticipantId>,
) -> Result<()> {
    let activity = state.activity()?;
    activity.require_meeting_idle(meeting)?;
    state
        .store()?
        .correct_transcript_segment(meeting, start_ms, end_ms, participant)
        .map_err(display)
}

#[tauri::command]
pub fn undo_segment_correction(state: State<'_, Desktop>, meeting: MeetingId) -> Result<()> {
    let activity = state.activity()?;
    activity.require_meeting_idle(meeting)?;
    state
        .store()?
        .undo_segment_correction(meeting)
        .map_err(display)
}

#[tauri::command]
pub fn map_speaker(
    state: State<'_, Desktop>,
    meeting: MeetingId,
    label: String,
    participant: Option<ParticipantId>,
) -> Result<()> {
    let activity = state.activity()?;
    activity.require_meeting_idle(meeting)?;
    state
        .store()?
        .map_speaker(meeting, &label, participant)
        .map_err(display)
}

#[tauri::command]
pub fn merge_speakers(
    state: State<'_, Desktop>,
    meeting: MeetingId,
    source: String,
    target: String,
) -> Result<()> {
    let activity = state.activity()?;
    activity.require_meeting_idle(meeting)?;
    state
        .store()?
        .merge_speakers(meeting, &source, &target)
        .map_err(display)
}

#[tauri::command]
pub fn save_notes(state: State<'_, Desktop>, meeting: MeetingId, text: String) -> Result<()> {
    let mut store = state.store()?;
    let mut notes = store.meeting_data(meeting).map_err(display)?.notes;
    // P1 timestamped notes remain intact. The editor owns the untimed text.
    notes.retain(|note| note.at_ms.is_some());
    if !text.trim().is_empty() {
        notes.push(Note { at_ms: None, text });
    }
    store.replace_notes(meeting, &notes).map_err(display)
}

#[tauri::command]
pub async fn export_meeting(
    window: WebviewWindow,
    meeting: MeetingId,
    format: ExportFormat,
) -> Result<bool> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = window.state::<Desktop>();
        let data = state.store()?.meeting_data(meeting).map_err(display)?;
        let extension = format.extension();
        let safe_title = data
            .meeting
            .title
            .replace(['/', '\\', ':', '\r', '\n', '\0'], "-");
        let Some(destination) = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("保存会议导出")
            .add_filter(extension.to_uppercase(), &[extension])
            .set_file_name(format!("{safe_title}.{extension}"))
            .blocking_save_file()
        else {
            return Ok(false);
        };
        let destination: PathBuf = destination.into_path().map_err(display)?;
        // Recheck after closing the dialog in case the meeting was deleted while it was open.
        let store = state.store()?;
        store.meeting_directory(meeting).map_err(display)?;
        format.save(&data, &destination).map_err(display)?;
        let filename = destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        store
            .record_export(
                meeting,
                &ExportRecord {
                    filename,
                    created_at_ms: now(),
                },
            )
            .map_err(display)?;
        Ok(true)
    })
    .await
    .map_err(display)?
}
