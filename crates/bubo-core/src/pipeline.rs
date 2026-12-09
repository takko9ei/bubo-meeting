use std::{
    io,
    ops::Range,
    sync::atomic::{AtomicBool, Ordering},
};

use serde::Serialize;

use crate::{
    audio::{SAMPLE_RATE, samples_to_ms},
    model::Word,
};

const MAX_CLIP: usize = 7 * SAMPLE_RATE as usize;
const OVERLAP: usize = 3 * SAMPLE_RATE as usize / 10;

#[derive(Default)]
pub struct Cancellation(AtomicBool);

impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn check(&self) -> io::Result<()> {
        if self.0.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消处理"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Models,
    Vad,
    Transcribing,
    Diarizing,
    Saving,
    Completed,
    Cancelled,
    Failed,
}

impl Stage {
    fn span(self) -> Range<u8> {
        match self {
            Self::Models => 0..15,
            Self::Vad => 15..20,
            Self::Transcribing => 20..72,
            Self::Diarizing => 72..96,
            Self::Saving => 96..100,
            Self::Completed | Self::Cancelled | Self::Failed => 100..100,
        }
    }

    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Progress {
    pub stage: Stage,
    pub percent: u8,
    pub message: Option<String>,
}

pub struct ProgressTracker(Progress);

impl Default for ProgressTracker {
    fn default() -> Self {
        Self(Progress {
            stage: Stage::Models,
            percent: 0,
            message: None,
        })
    }
}

impl ProgressTracker {
    pub fn update(
        &mut self,
        stage: Stage,
        fraction: f32,
        message: Option<String>,
    ) -> Option<Progress> {
        let span = stage.span();
        if self.0.stage.terminal() || (!stage.terminal() && span.start < self.0.stage.span().start)
        {
            return None;
        }
        let percent = match stage {
            Stage::Completed => 100,
            Stage::Cancelled | Stage::Failed => self.0.percent,
            _ => span.start + (f32::from(span.end - span.start) * fraction.clamp(0.0, 1.0)) as u8,
        };
        if percent < self.0.percent {
            return None;
        }
        let next = Progress {
            stage,
            percent,
            message,
        };
        if next == self.0 {
            return None;
        }
        self.0 = next.clone();
        Some(next)
    }
}

pub fn split_speech(regions: impl IntoIterator<Item = Range<usize>>) -> Vec<Range<usize>> {
    let mut clips = Vec::new();
    for region in regions {
        let len = region.len();
        if len == 0 {
            continue;
        }
        let count = len
            .saturating_sub(OVERLAP)
            .max(1)
            .div_ceil(MAX_CLIP - OVERLAP);
        let covered = len + OVERLAP * (count - 1);
        let width = covered / count;
        let remainder = covered % count;
        let mut start = region.start;
        for index in 0..count {
            let end = start + width + usize::from(index < remainder);
            clips.push(start..end);
            start = end.saturating_sub(OVERLAP);
        }
    }
    clips
}

pub struct ClipMerger {
    words: Vec<Word>,
    previous_end: usize,
}

impl ClipMerger {
    pub fn new() -> Self {
        Self {
            words: Vec::new(),
            previous_end: 0,
        }
    }

    pub fn append(&mut self, range: &Range<usize>, mut words: Vec<Word>) {
        let left = samples_to_ms(range.start);
        let right = samples_to_ms(range.end);
        for word in &mut words {
            word.start_ms = left.saturating_add(word.start_ms).min(right);
            word.end_ms = left.saturating_add(word.end_ms).clamp(word.start_ms, right);
        }
        let overlap_end = samples_to_ms(self.previous_end);
        let duplicates = if left < overlap_end {
            duplicate_prefix(&self.words, &words, left, overlap_end)
        } else {
            0
        };
        self.words.extend(words.into_iter().skip(duplicates));
        self.previous_end = range.end;
    }

    pub fn into_words(mut self) -> Vec<Word> {
        self.words.sort_by_key(|word| (word.start_ms, word.end_ms));
        self.words
    }
}

impl Default for ClipMerger {
    fn default() -> Self {
        Self::new()
    }
}

fn duplicate_prefix(previous: &[Word], next: &[Word], left: u64, right: u64) -> usize {
    // Accept a small timestamp tolerance for Whisper's estimated word boundaries.
    const TOLERANCE: u64 = 180;
    let limit = previous.len().min(next.len()).min(32);
    (1..=limit)
        .rev()
        .find(|&count| {
            previous[previous.len() - count..]
                .iter()
                .zip(&next[..count])
                .all(|(old, new)| {
                    let a = normalized(&old.text);
                    let b = normalized(&new.text);
                    let old_center = old.start_ms + (old.end_ms - old.start_ms) / 2;
                    let new_center = new.start_ms + (new.end_ms - new.start_ms) / 2;
                    old.end_ms > left
                        && new.start_ms < right
                        && old_center.abs_diff(new_center) <= TOLERANCE
                        && !a.is_empty()
                        && a == b
                })
        })
        .unwrap_or(0)
}

fn normalized(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_length_with_exact_overlap_and_no_empty_tail() {
        let clips = split_speech([123..420_124, 900_000..1_012_000]);
        assert_eq!(clips.len(), 5);
        assert_eq!(clips[0].start, 123);
        assert_eq!(clips[3].end, 420_124);
        assert_eq!(clips[4], 900_000..1_012_000);
        assert!(clips.iter().all(|clip| clip.len() <= MAX_CLIP));
        for adjacent in clips[..4].windows(2) {
            assert_eq!(adjacent[0].end - adjacent[1].start, OVERLAP);
        }
    }

    #[test]
    fn removes_boundary_duplicate_and_keeps_later_repeated_word() {
        let mut merge = ClipMerger::new();
        merge.append(
            &(0..112_000),
            vec![Word::new("We", 6500, 6600), Word::new("agree,", 6800, 6970)],
        );
        merge.append(
            &(107_200..180_000),
            vec![Word::new("Agree", 90, 240), Word::new("agree", 700, 850)],
        );
        let words = merge.into_words();
        assert_eq!(
            words
                .iter()
                .map(|word| word.text.as_str())
                .collect::<Vec<_>>(),
            ["We", "agree,", "agree"]
        );
        assert_eq!(words[2].start_ms, 7400);
    }

    #[test]
    fn progresses_monotonically_and_cannot_leave_terminal_state() {
        let mut tracker = ProgressTracker::default();
        assert_eq!(tracker.update(Stage::Vad, 1.0, None).unwrap().percent, 20);
        assert!(tracker.update(Stage::Models, 1.0, None).is_none());
        assert_eq!(
            tracker
                .update(Stage::Transcribing, 0.5, None)
                .unwrap()
                .percent,
            46
        );
        assert!(tracker.update(Stage::Transcribing, 0.4, None).is_none());
        assert_eq!(
            tracker.update(Stage::Cancelled, 0.0, None).unwrap().percent,
            46
        );
        assert!(tracker.update(Stage::Completed, 1.0, None).is_none());
        let mut tracker = ProgressTracker::default();
        assert_eq!(
            tracker.update(Stage::Completed, 1.0, None).unwrap().percent,
            100
        );
        let cancel = Cancellation::default();
        cancel.check().unwrap();
        cancel.cancel();
        assert_eq!(
            cancel.check().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    }
}
