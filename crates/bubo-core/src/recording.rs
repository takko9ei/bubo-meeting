use std::io;

use serde::{Deserialize, Serialize};

use crate::{
    PcmSink,
    audio::{SAMPLE_RATE, samples_to_ms},
};

const LEVEL_SAMPLES: usize = SAMPLE_RATE as usize / 20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    #[default]
    Idle,
    Recording,
    Paused,
    Finalizing,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Level {
    pub rms: f32,
    pub peak: f32,
    pub elapsed_ms: u64,
}

#[derive(Default)]
pub(crate) struct LevelMeter {
    samples: usize,
    level_samples: usize,
    square_sum: f32,
    peak: f32,
}

impl LevelMeter {
    fn elapsed_ms(&self) -> u64 {
        samples_to_ms(self.samples)
    }

    pub(crate) fn input(&mut self, pcm: &[i16], mut level: impl FnMut(Level)) {
        for sample in pcm {
            let value = f32::from(*sample) / 32768.0;
            self.samples += 1;
            self.level_samples += 1;
            self.square_sum += value * value;
            self.peak = self.peak.max(value.abs());
            if self.level_samples == LEVEL_SAMPLES {
                level(Level {
                    rms: (self.square_sum / LEVEL_SAMPLES as f32).sqrt(),
                    peak: self.peak,
                    elapsed_ms: self.elapsed_ms(),
                });
                self.level_samples = 0;
                self.square_sum = 0.0;
                self.peak = 0.0;
            }
        }
    }
}

/// Input frames are supplied by the caller. File I/O runs outside the audio callback.
pub struct Recording<S> {
    state: RecordingState,
    sink: S,
    meter: LevelMeter,
}

impl<S: PcmSink> Recording<S> {
    pub fn new(sink: S) -> Self {
        Self {
            state: RecordingState::Idle,
            sink,
            meter: LevelMeter::default(),
        }
    }

    pub fn state(&self) -> RecordingState {
        self.state
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.meter.elapsed_ms()
    }

    pub fn start(&mut self) -> io::Result<()> {
        self.transition(RecordingState::Recording)
    }

    pub fn pause(&mut self) -> io::Result<()> {
        self.transition(RecordingState::Paused)
    }

    pub fn begin_finish(&mut self) -> io::Result<()> {
        self.transition(RecordingState::Finalizing)
    }

    pub fn finish(mut self, flush: impl FnOnce(S) -> io::Result<()>) -> io::Result<()> {
        self.transition(RecordingState::Idle)?;
        flush(self.sink)
    }

    pub fn input(&mut self, pcm: &[i16], level: impl FnMut(Level)) -> io::Result<()> {
        if self.state != RecordingState::Recording {
            return Ok(());
        }
        self.sink.write_pcm(pcm)?;
        self.meter.input(pcm, level);
        Ok(())
    }

    fn transition(&mut self, next: RecordingState) -> io::Result<()> {
        use RecordingState::*;
        if !matches!(
            (self.state, next),
            (Idle | Paused, Recording)
                | (Recording, Paused | Finalizing)
                | (Paused, Finalizing)
                | (Finalizing, Idle)
        ) {
            return Err(io::Error::other(format!(
                "录音无法从 {:?} 切换到 {next:?}",
                self.state
            )));
        }
        self.state = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct FakeAudioSink(Vec<i16>);

    impl PcmSink for FakeAudioSink {
        fn write_pcm(&mut self, samples: &[i16]) -> io::Result<()> {
            self.0.extend_from_slice(samples);
            Ok(())
        }
    }

    #[test]
    fn pauses_resumes_and_finalizes_using_injected_frames() {
        let mut recording = Recording::new(FakeAudioSink::default());
        assert_eq!(recording.state(), RecordingState::Idle);
        assert!(recording.pause().is_err());
        recording.start().unwrap();
        let mut levels = Vec::new();
        recording
            .input(&[16384; 1600], |level| levels.push(level))
            .unwrap();
        recording.pause().unwrap();
        recording
            .input(&[2; 1600], |_| panic!("paused input"))
            .unwrap();
        assert_eq!(recording.elapsed_ms(), 100);
        recording.start().unwrap();
        recording
            .input(&[0; 800], |level| levels.push(level))
            .unwrap();
        recording.begin_finish().unwrap();
        assert_eq!(recording.state(), RecordingState::Finalizing);
        assert!(recording.start().is_err());
        recording
            .finish(|sink| {
                assert_eq!(sink.0, [vec![16384; 1600], vec![0; 800]].concat());
                Ok(())
            })
            .unwrap();
        assert_eq!(levels.len(), 3);
        assert_eq!(
            (levels[0].rms, levels[0].peak, levels[0].elapsed_ms),
            (0.5, 0.5, 50)
        );
        assert_eq!(levels[2].elapsed_ms, 150);
    }
}
