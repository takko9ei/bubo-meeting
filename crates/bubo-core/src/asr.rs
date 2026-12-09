//! ASR 接口及 whisper.cpp CLI 参考实现。

use std::fmt;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    model::{AsrFlag, TimestampPrecision, Word},
    pipeline::Cancellation,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AsrModel {
    #[default]
    LargeV3Turbo,
    Base,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguagePolicy {
    #[default]
    Auto,
    Locked(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscribeOptions {
    pub language: LanguagePolicy,
    pub glossary: Vec<String>,
    pub chinese_prompt: bool,
}

pub const DEFAULT_GLOSSARY: &str = include_str!("default-glossary.txt");

const CHINESE_PUNCTUATION_PROMPT: &str =
    "上一项已经完成，接下来讨论下一项。时间到了，我们明天继续。";

impl TranscribeOptions {
    fn whisper_prompt(&self) -> String {
        let chinese = matches!(&self.language, LanguagePolicy::Locked(lang) if lang.eq_ignore_ascii_case("zh"));
        let glossary = self.glossary.join(if chinese { "、" } else { ", " });
        if !chinese || !self.chinese_prompt {
            return glossary;
        }
        if glossary.is_empty() {
            CHINESE_PUNCTUATION_PROMPT.into()
        } else {
            format!("{glossary}。{CHINESE_PUNCTUATION_PROMPT}")
        }
    }
}

pub(crate) struct WhisperTranscript {
    pub words: Vec<Word>,
    #[cfg_attr(not(feature = "speech"), allow(dead_code))]
    pub language: String,
}

/// 每次调用处理一个 VAD 片段，词的时间戳相对于输入音频。
pub trait AsrEngine {
    fn transcribe(
        &self,
        audio_path: &Path,
        opts: &TranscribeOptions,
    ) -> Result<Vec<Word>, AsrError>;

    fn transcribe_cancellable(
        &self,
        audio_path: &Path,
        opts: &TranscribeOptions,
        cancel: &Cancellation,
    ) -> Result<Vec<Word>, AsrError> {
        cancel.check()?;
        let words = self.transcribe(audio_path, opts)?;
        cancel.check()?;
        Ok(words)
    }
}

// TODO(macOS): 按 ADR-002 接入 Qwen3-ASR / MLX 与 ForcedAligner，并实测 CoreML 备选方案。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WhisperCli {
    pub executable: PathBuf,
    pub model: PathBuf,
    pub threads: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum AsrError {
    #[error("ASR 文件或进程错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("无法解析 whisper.cpp JSON：{0}")]
    Json(#[from] serde_json::Error),
    #[error("whisper.cpp 退出状态 {status}：{stderr}")]
    Cli {
        status: std::process::ExitStatus,
        stderr: String,
    },
    #[error("无效的 ASR 选项或时间戳：{0}")]
    Invalid(&'static str),
}

impl AsrEngine for WhisperCli {
    fn transcribe(
        &self,
        audio_path: &Path,
        opts: &TranscribeOptions,
    ) -> Result<Vec<Word>, AsrError> {
        self.transcribe_cancellable(audio_path, opts, &Cancellation::default())
    }

    fn transcribe_cancellable(
        &self,
        audio_path: &Path,
        opts: &TranscribeOptions,
        cancel: &Cancellation,
    ) -> Result<Vec<Word>, AsrError> {
        Ok(self.decode(audio_path, opts, cancel)?.words)
    }
}

impl WhisperCli {
    pub(crate) fn decode(
        &self,
        audio_path: &Path,
        opts: &TranscribeOptions,
        cancel: &Cancellation,
    ) -> Result<WhisperTranscript, AsrError> {
        cancel.check()?;
        let language = match &opts.language {
            LanguagePolicy::Auto => "auto",
            LanguagePolicy::Locked(lang) if !lang.is_empty() => lang,
            LanguagePolicy::Locked(_) => return Err(AsrError::Invalid("锁定语言不能为空")),
        };
        if self.threads == 0 {
            return Err(AsrError::Invalid("线程数必须大于 0"));
        }
        let output_dir = tempfile::tempdir()?;
        let output_stem = output_dir.path().join("whisper");
        let mut command = Command::new(&self.executable);
        command
            .arg("--model")
            .arg(&self.model)
            .arg("--file")
            .arg(audio_path)
            .args([
                "--language",
                language,
                "--beam-size",
                "5",
                "--threads",
                &self.threads.to_string(),
            ])
            .args([
                "--no-gpu",
                "--output-json-full",
                "--no-prints",
                "--output-file",
            ])
            .arg(&output_stem);
        let prompt = opts.whisper_prompt();
        if !prompt.is_empty() {
            command.arg("--prompt").arg(prompt);
        }
        let log = output_dir.path().join("stderr.log");
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&log)?)
            .spawn()?;
        let status = loop {
            let poll = cancel.check().and_then(|()| child.try_wait());
            match poll {
                Ok(Some(status)) => break status,
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.into());
                }
            }
        };
        if !status.success() {
            return Err(AsrError::Cli {
                status,
                stderr: String::from_utf8_lossy(&fs::read(log)?).trim().into(),
            });
        }
        decode_whisper_json(&fs::read(output_stem.with_extension("json"))?)
    }
}

#[derive(Deserialize)]
struct WhisperOutput {
    #[serde(default)]
    result: WhisperResult,
    transcription: Vec<WhisperSegment>,
}

#[derive(Default, Deserialize)]
struct WhisperResult {
    language: String,
}

#[derive(Deserialize)]
struct WhisperSegment {
    text: String,
    offsets: Offsets,
    #[serde(default)]
    tokens: Vec<Token>,
}

#[derive(Clone, Copy, Deserialize)]
struct Offsets {
    from: u64,
    to: u64,
}

#[derive(Deserialize)]
struct Token {
    #[serde(deserialize_with = "raw_token_text")]
    text: Vec<u8>,
    offsets: Option<Offsets>,
    p: Option<f32>,
}

/// whisper.cpp v1.8.3 会把 UTF-8 字符拆到多个 JSON 字符串中。
fn raw_token_text<'de, D: Deserializer<'de>>(reader: D) -> Result<Vec<u8>, D::Error> {
    struct RawBytes;

    impl<'de> Visitor<'de> for RawBytes {
        type Value = Vec<u8>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("whisper.cpp token 字节")
        }

        fn visit_bytes<E: de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
            Ok(bytes.to_vec())
        }

        fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
            Ok(text.as_bytes().to_vec())
        }
    }

    reader.deserialize_bytes(RawBytes)
}

pub fn parse_whisper_json(json: &[u8]) -> Result<Vec<Word>, AsrError> {
    Ok(decode_whisper_json(json)?.words)
}

fn decode_whisper_json(json: &[u8]) -> Result<WhisperTranscript, AsrError> {
    let decoded: WhisperOutput = serde_json::from_slice(json)?;
    let mut words = Vec::new();
    let mut previous_text = String::new();
    for segment in decoded.transcription {
        let span = segment.offsets;
        if span.to < span.from {
            return Err(AsrError::Invalid("片段结束早于起点"));
        }
        let units = word_ranges(&segment.text);
        if units.is_empty() {
            continue;
        }
        let tokens: Vec<_> = segment
            .tokens
            .iter()
            .filter(|token| !(token.text.starts_with(b"[_") && token.text.ends_with(b"]")))
            .collect();
        let (probability, count) = tokens
            .iter()
            .filter_map(|token| token.p)
            .fold((0.0, 0_u32), |(sum, count), p| (sum + p, count + 1));
        let mut flags = Vec::new();
        if count > 0 && probability / (count as f32) < 0.5 {
            flags.push(AsrFlag::LowConfidence);
        }
        if segment.text.trim() == previous_text {
            flags.push(AsrFlag::RepeatedSegment);
        }
        previous_text = segment.text.trim().into();

        let unit_times = token_times(&segment.text, span, &units, &tokens)
            .unwrap_or_else(|| estimated_times(&segment.text, span, &units));
        for (unit, (timestamps, precision)) in units.into_iter().zip(unit_times) {
            let mut word = Word::new(&segment.text[unit], timestamps.from, timestamps.to);
            word.timestamp_precision = precision;
            word.asr_flags.clone_from(&flags);
            words.push(word);
        }
    }
    Ok(WhisperTranscript {
        words,
        language: decoded.result.language,
    })
}

fn word_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (start, unit) in text.split_word_bound_indices() {
        if unit.trim().is_empty() {
            continue;
        }
        let end = start + unit.len();
        if let Some(previous) = ranges.last_mut()
            && previous.end == start
            && !unit.chars().any(char::is_alphanumeric)
        {
            previous.end = end;
        } else if unit.chars().all(east_asian) {
            ranges.extend(
                unit.char_indices()
                    .map(|(offset, c)| start + offset..start + offset + c.len_utf8()),
            );
        } else {
            ranges.push(start..end);
        }
    }
    ranges
}

pub(crate) fn east_asian(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}' | '\u{ff66}'..='\u{ff9f}' | '\u{20000}'..='\u{323af}')
}

fn token_times(
    text: &str,
    segment: Offsets,
    units: &[Range<usize>],
    tokens: &[&Token],
) -> Option<Vec<(Offsets, TimestampPrecision)>> {
    let mut cursor = 0;
    let mut spans = Vec::new();
    for token in tokens {
        let end = cursor + token.text.len();
        if text.as_bytes().get(cursor..end)? != token.text {
            return None;
        }
        if !token.text.is_empty() {
            let offsets = token.offsets?;
            if offsets.to < offsets.from {
                return None;
            }
            spans.push((
                cursor..end,
                Offsets {
                    from: offsets.from.clamp(segment.from, segment.to),
                    to: offsets.to.clamp(segment.from, segment.to),
                },
            ));
        }
        cursor = end;
    }
    if cursor != text.len() {
        return None;
    }
    let mut first = 0;
    let mut previous_start = segment.from;
    let mut result = Vec::with_capacity(units.len());
    for unit in units {
        while first < spans.len() && spans[first].0.end <= unit.start {
            first += 1;
        }
        let mut from = u64::MAX;
        let mut to = 0;
        let mut precision = TimestampPrecision::TokenAligned;
        for (bytes, token_time) in spans[first..]
            .iter()
            .take_while(|(bytes, _)| bytes.start < unit.end)
        {
            let start = unit.start.max(bytes.start);
            let end = unit.end.min(bytes.end);
            // 仅跨多个词的 token 需要插值。词前空格属于同一 token 时仍用原始起点。
            let starts_inside = start > bytes.start
                && !text.as_bytes()[bytes.start..start]
                    .iter()
                    .all(u8::is_ascii_whitespace);
            let ends_inside = end < bytes.end
                && !text.as_bytes()[end..bytes.end]
                    .iter()
                    .all(u8::is_ascii_whitespace);
            if starts_inside || ends_inside {
                precision = TimestampPrecision::TokenEstimated;
            }
            let token_start = if starts_inside {
                interpolate(*token_time, start - bytes.start, bytes.len())
            } else {
                token_time.from
            };
            let token_end = if ends_inside {
                interpolate(*token_time, end - bytes.start, bytes.len())
            } else {
                token_time.to
            };
            from = from.min(token_start);
            to = to.max(token_end);
        }
        if from >= to || from < previous_start {
            return None;
        }
        result.push((Offsets { from, to }, precision));
        previous_start = from;
    }
    Some(result)
}

fn estimated_times(
    text: &str,
    segment: Offsets,
    units: &[Range<usize>],
) -> Vec<(Offsets, TimestampPrecision)> {
    let lengths: Vec<_> = units
        .iter()
        .map(|range| text[range.clone()].chars().count())
        .collect();
    let total = lengths.iter().sum();
    let mut position = 0;
    lengths
        .into_iter()
        .map(|length| {
            let from = interpolate(segment, position, total);
            position += length;
            let to = interpolate(segment, position, total);
            (Offsets { from, to }, TimestampPrecision::SegmentEstimated)
        })
        .collect()
}

fn interpolate(span: Offsets, position: usize, total: usize) -> u64 {
    span.from + (u128::from(span.to - span.from) * position as u128 / total as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_prompt_switch_preserves_glossary_in_other_languages() {
        let mut options = TranscribeOptions {
            language: LanguagePolicy::Locked("zh".into()),
            glossary: vec!["SSQ".into(), "聚散调节冲突".into()],
            chinese_prompt: true,
        };
        let prompt = options.whisper_prompt();
        assert!(prompt.contains("SSQ、聚散调节冲突"));
        assert!(prompt.contains("，") && prompt.contains("。"));
        options.chinese_prompt = false;
        assert_eq!(options.whisper_prompt(), "SSQ、聚散调节冲突");
        options.chinese_prompt = true;
        options.language = LanguagePolicy::Auto;
        assert_eq!(options.whisper_prompt(), "SSQ, 聚散调节冲突");
    }

    #[test]
    fn uses_aligned_tokens_and_merges_subwords() {
        let words = parse_whisper_json(
            br#"{"transcription":[{"text":" Hi there!",
            "offsets":{"from":100,"to":800},"tokens":[
            {"text":"[_BEG_]"},{"text":" Hi","offsets":{"from":150,"to":300}},
            {"text":" th","offsets":{"from":400,"to":500}},
            {"text":"ere","offsets":{"from":500,"to":620}},
            {"text":"!","offsets":{"from":620,"to":700}}]}]}"#,
        )
        .unwrap();
        assert_eq!(
            words
                .iter()
                .map(|word| (word.text.as_str(), word.start_ms, word.end_ms))
                .collect::<Vec<_>>(),
            [("Hi", 150, 300), ("there!", 400, 700)]
        );
        assert!(
            words
                .iter()
                .all(|word| word.timestamp_precision == TimestampPrecision::TokenAligned)
        );
    }

    #[test]
    fn combines_token_bytes_split_inside_utf8() {
        let mut json =
            r#"{"transcription":[{"text":"你好","offsets":{"from":0,"to":300},"tokens":[{"text":""#
                .as_bytes()
                .to_vec();
        json.extend_from_slice(&[0xe4, 0xbd]);
        json.extend_from_slice(br#"","offsets":{"from":10,"to":40}},{"text":""#);
        json.extend_from_slice(&[0xa0]);
        json.extend_from_slice(r#"","offsets":{"from":40,"to":100}},{"text":"好","offsets":{"from":200,"to":280}}]}]}"#.as_bytes());
        let words = parse_whisper_json(&json).unwrap();
        assert_eq!(
            (words[0].text.as_str(), words[0].start_ms, words[0].end_ms),
            ("你", 10, 100)
        );
        assert_eq!(
            words[1].timestamp_precision,
            TimestampPrecision::TokenAligned
        );
    }

    #[test]
    fn estimates_from_unicode_character_counts_when_offsets_are_missing() {
        let words = parse_whisper_json(
            r#"{"transcription":[{"text":"日本語 hi",
            "offsets":{"from":100,"to":600}}]}"#
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(
            words
                .iter()
                .map(|word| (word.text.as_str(), word.start_ms, word.end_ms))
                .collect::<Vec<_>>(),
            [
                ("日", 100, 200),
                ("本", 200, 300),
                ("語", 300, 400),
                ("hi", 400, 600)
            ]
        );
        assert!(
            words
                .iter()
                .all(|word| word.timestamp_precision == TimestampPrecision::SegmentEstimated)
        );
    }
}
