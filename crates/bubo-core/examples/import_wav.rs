//! Run the desktop import, speech and export pipeline without a GUI.
use std::{
    env,
    error::Error,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use bubo_core::{
    asr::LanguagePolicy,
    audio::import_wav,
    export::ExportFormat,
    paths::AppPaths,
    pipeline::{Cancellation, ProgressTracker},
    speech::{self, SpeechOptions},
};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if !(3..=5).contains(&args.len()) {
        return Err(
            "用法：import_wav <输入.wav> <应用数据目录> <导出.md> [语言代码|auto] [说话人数]"
                .into(),
        );
    }
    let input = PathBuf::from(&args[0]);
    let root = PathBuf::from(&args[1]);
    let output = PathBuf::from(&args[2]);
    let mut options = SpeechOptions::default();
    if let Some(language) = args
        .get(3)
        .and_then(|value| value.to_str())
        .filter(|value| *value != "auto")
    {
        options.transcription.language = LanguagePolicy::Locked(language.into());
    }
    if let Some(count) = args.get(4).and_then(|value| value.to_str()) {
        options.expected_speakers = Some(count.parse()?);
    }
    let (paths, mut store) = AppPaths::open(&root)?;
    options.model = paths.asr_model()?;
    let preferences = paths.preferences()?;
    preferences.apply_transcription(&mut options.transcription);
    options.restore_punctuation = preferences.restore_punctuation;
    let created = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
    let title = input.file_stem().unwrap_or_default().to_string_lossy();
    let meeting = store.create_meeting(&title, created)?;
    let directory = store.meeting_directory(meeting.id)?;
    let manifest = import_wav(&input, &directory)?;
    eprintln!(
        "导入 {} 片，共 {} ms",
        manifest.chunks.len(),
        manifest.total_duration_ms
    );
    let result = speech::process(
        &directory,
        &paths.models,
        &options,
        &Cancellation::default(),
        &mut ProgressTracker::default(),
        |progress| {
            eprintln!(
                "{:?} {}% {}",
                progress.stage,
                progress.percent,
                progress.message.unwrap_or_default()
            )
        },
    )?;
    result.save(&mut store, meeting.id)?;
    let data = store.meeting_data(meeting.id)?;
    let labels: std::collections::HashSet<_> = data
        .diarization_intervals
        .iter()
        .map(|interval| &interval.speaker_label)
        .collect();
    eprintln!(
        "SQLite 会议 {}：{} 个转录单位，{} 个有归属，{} 个分离区间，{} 个说话人",
        meeting.id,
        data.words.len(),
        data.words
            .iter()
            .filter(|word| word.speaker.is_some())
            .count(),
        data.diarization_intervals.len(),
        labels.len()
    );
    ExportFormat::Markdown.save(&data, &output)?;
    println!("{}", output.display());
    Ok(())
}
