//! 对半开区间 [start_ms, end_ms) 计算词级说话人归属。

use std::collections::HashMap;

use crate::model::{Attribution, DiarizationInterval, SpeakerId, SpeakerMark, Word};

pub fn assign_speakers(
    words: &mut [Word],
    marks: &[SpeakerMark],
    diarization: &[DiarizationInterval],
) {
    let mut manual = Layer::new(marks.iter().map(|mark| Interval {
        start: mark.start_ms,
        end: mark.end_ms,
        speaker: SpeakerId::Participant(mark.participant),
    }));
    let mut automatic = Layer::new(diarization.iter().map(|interval| Interval {
        start: interval.start_ms,
        end: interval.end_ms,
        speaker: SpeakerId::Label(interval.speaker_label.clone()),
    }));

    let mut order: Vec<_> = (0..words.len()).collect();
    if !words.is_sorted_by_key(|word| word.start_ms) {
        order.sort_unstable_by_key(|&index| words[index].start_ms);
    }
    for index in order {
        let word = &mut words[index];
        (word.speaker, word.attribution) = match manual.assign(word) {
            Match::Speaker(speaker) => (Some(speaker), Attribution::Manual),
            Match::Ambiguous => (None, Attribution::Uncertain),
            Match::Empty => match automatic.assign(word) {
                Match::Speaker(speaker) => (Some(speaker), Attribution::Auto),
                _ => (None, Attribution::Uncertain),
            },
        };
    }
}

struct Interval {
    start: u64,
    end: u64,
    speaker: SpeakerId,
}

struct Layer {
    intervals: Vec<Interval>,
    active: Vec<usize>,
    next: usize,
}

enum Match {
    Empty,
    Ambiguous,
    Speaker(SpeakerId),
}

impl Layer {
    fn new(intervals: impl Iterator<Item = Interval>) -> Self {
        let mut intervals: Vec<_> = intervals.filter(|i| i.start < i.end).collect();
        intervals.sort_unstable_by_key(|i| i.start);
        Self {
            intervals,
            active: Vec::new(),
            next: 0,
        }
    }

    fn assign(&mut self, word: &Word) -> Match {
        if word.start_ms >= word.end_ms {
            return Match::Ambiguous;
        }
        while self.next < self.intervals.len() && self.intervals[self.next].start < word.end_ms {
            self.active.push(self.next);
            self.next += 1;
        }
        self.active
            .retain(|&index| self.intervals[index].end > word.start_ms);
        let mut coverage = HashMap::new();
        let mut previous_end = word.start_ms;
        let mut previous_speaker = None;
        for &index in &self.active {
            let interval = &self.intervals[index];
            let start = word.start_ms.max(interval.start);
            let end = word.end_ms.min(interval.end);
            if start >= end {
                continue;
            }
            // 同一说话人的重叠只计一次。不同说话人同时发言时保留不确定性。
            if start < previous_end && previous_speaker != Some(&interval.speaker) {
                return Match::Ambiguous;
            }
            *coverage.entry(&interval.speaker).or_insert(0) +=
                end.saturating_sub(start.max(previous_end));
            if end > previous_end {
                previous_end = end;
                previous_speaker = Some(&interval.speaker);
            }
        }
        if coverage.is_empty() {
            return Match::Empty;
        }
        let threshold = (word.end_ms - word.start_ms).div_ceil(2);
        let mut eligible = coverage
            .into_iter()
            .filter(|&(_, duration)| duration >= threshold);
        match (eligible.next(), eligible.next()) {
            (Some((speaker, _)), None) => Match::Speaker(speaker.clone()),
            _ => Match::Ambiguous,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interval(label: &str, start_ms: u64, end_ms: u64) -> DiarizationInterval {
        DiarizationInterval {
            speaker_label: label.into(),
            start_ms,
            end_ms,
            confidence: None,
        }
    }

    #[test]
    fn assigns_automatic_speakers_in_word_order() {
        let mut words = [Word::new("乙", 200, 300), Word::new("甲", 0, 100)];
        assign_speakers(
            &mut words,
            &[],
            &[interval("A", 0, 200), interval("B", 200, 300)],
        );
        assert_eq!(words[0].speaker, Some(SpeakerId::Label("B".into())));
        assert_eq!(words[1].speaker, Some(SpeakerId::Label("A".into())));
        assert_eq!(words[0].attribution, Attribution::Auto);
    }

    #[test]
    fn half_coverage_passes_and_touching_is_not_overlap() {
        let mut words = [
            Word::new("边", 0, 100),
            Word::new("界", 100, 202),
            Word::new("外", 200, 300),
        ];
        assign_speakers(
            &mut words,
            &[],
            &[interval("A", 50, 150), interval("A", 190, 200)],
        );
        assert_eq!(words[0].attribution, Attribution::Auto);
        assert_eq!(words[1].attribution, Attribution::Auto);
        assert_eq!(words[2].attribution, Attribution::Uncertain);
        let mut odd = [Word::new("半", 0, 101)];
        assign_speakers(&mut odd, &[], &[interval("A", 0, 50), interval("A", 0, 50)]);
        assert_eq!(odd[0].attribution, Attribution::Uncertain);
    }

    #[test]
    fn competing_coverage_or_simultaneous_speech_is_uncertain() {
        let mut words = [Word::new("平", 0, 100), Word::new("重", 100, 200)];
        assign_speakers(
            &mut words,
            &[],
            &[
                interval("A", 0, 50),
                interval("B", 50, 100),
                interval("A", 100, 200),
                interval("B", 150, 160),
            ],
        );
        assert!(
            words
                .iter()
                .all(|word| word.speaker.is_none() && word.attribution == Attribution::Uncertain)
        );
    }

    #[test]
    fn manual_overlap_takes_precedence_even_when_uncertain() {
        let mut words = [
            Word::new("手", 0, 80),
            Word::new("边", 80, 160),
            Word::new("自", 160, 200),
        ];
        let marks = [SpeakerMark {
            participant: 1,
            start_ms: 0,
            end_ms: 100,
        }];
        assign_speakers(&mut words, &marks, &[interval("A", 0, 200)]);
        assert_eq!(words[0].speaker, Some(SpeakerId::Participant(1)));
        assert_eq!(words[0].attribution, Attribution::Manual);
        assert_eq!(words[1].attribution, Attribution::Uncertain);
        assert_eq!(words[2].attribution, Attribution::Auto);
    }

    #[test]
    fn empty_intervals_clear_stale_attribution() {
        let mut words = [Word::new("词", 0, 100)];
        assign_speakers(&mut words, &[], &[interval("A", 0, 100)]);
        assign_speakers(&mut words, &[], &[]);
        assert_eq!(words[0].attribution, Attribution::Uncertain);
        assert_eq!(words[0].speaker, None);
    }
}
