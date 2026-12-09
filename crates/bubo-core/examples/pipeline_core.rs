//! 原型的 JSON 桥接，让 Python 管线复用实际 ASR 解析和词归属逻辑。

use std::io::{self, Read};
use std::path::PathBuf;

use bubo_core::align::assign_speakers;
use bubo_core::asr::{AsrEngine, TranscribeOptions, WhisperCli};
use bubo_core::model::{DiarizationInterval, Word};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Clip {
    path: PathBuf,
    start_ms: u64,
    end_ms: u64,
}

#[derive(Deserialize)]
struct Input {
    engine: WhisperCli,
    options: TranscribeOptions,
    clips: Vec<Clip>,
}

#[derive(Deserialize)]
struct Alignment {
    words: Vec<Word>,
    diarization_intervals: Vec<DiarizationInterval>,
}

#[derive(Serialize)]
struct Transcript {
    words: Vec<Word>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("transcribe") => {
            let input: Input = serde_json::from_reader(io::stdin().lock())?;
            let mut words = Vec::new();
            for clip in input.clips {
                let duration = clip
                    .end_ms
                    .checked_sub(clip.start_ms)
                    .ok_or("音频片段时间无效")?;
                for mut word in input.engine.transcribe(&clip.path, &input.options)? {
                    word.start_ms = clip.start_ms + word.start_ms.min(duration);
                    word.end_ms = clip.start_ms + word.end_ms.min(duration);
                    if word.start_ms < word.end_ms {
                        words.push(word);
                    }
                }
            }
            serde_json::to_writer(io::stdout().lock(), &Transcript { words })?;
        }
        Some("align") => {
            let mut input: Alignment = serde_json::from_reader(io::stdin().lock())?;
            assign_speakers(&mut input.words, &[], &input.diarization_intervals);
            serde_json::to_writer(io::stdout().lock(), &Transcript { words: input.words })?;
        }
        Some("whisper-words") => {
            let mut input = Vec::new();
            io::stdin().lock().read_to_end(&mut input)?;
            let words = bubo_core::asr::parse_whisper_json(&input)?;
            serde_json::to_writer(io::stdout().lock(), &Transcript { words })?;
        }
        #[cfg(feature = "speech")]
        Some("diarize") => {
            let mut args = std::env::args_os().skip(2);
            let path = PathBuf::from(args.next().ok_or("缺少 WAV 路径")?);
            let models = PathBuf::from(args.next().ok_or("缺少模型目录")?);
            let intervals = bubo_core::speech::diarize_wav(
                &path, &models, &bubo_core::pipeline::Cancellation::default(),
            )?;
            serde_json::to_writer(io::stdout().lock(), &intervals)?;
        }
        _ => return Err("用法：pipeline_core transcribe|align|whisper-words < input.json，或 diarize WAV MODELS".into()),
    }
    Ok(())
}
