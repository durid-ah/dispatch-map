//! Shared pipeline contracts between ingestion, VAD, and transcription.

use std::future::Future;
use std::path::PathBuf;

use anyhow::Result;

/// A contiguous span of detected speech extracted from a feed.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechSegment {
    pub feed_id: String,
    pub source_path: PathBuf,
    pub segment_index: u64,
    pub start_ms: u64,
    pub end_ms: u64,
    pub samples_f32: Vec<f32>,
}

impl SpeechSegment {
    /// Duration of the segment in milliseconds (`0` if `end_ms < start_ms`).
    pub fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}

/// Result of transcribing a single [`SpeechSegment`].
#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptOutput {
    pub text: String,
    /// Mean token probability reported by the speech-to-text model.
    pub avg_prob: f32,
    /// Wall-clock time spent in inference, in milliseconds.
    pub inference_ms: u64,
}

/// Scores fixed 512-sample (32 ms @ 16 kHz) frames for speech probability.
pub trait FrameSpeechScorer {
    /// Return the probability in `[0.0, 1.0]` that `frame_512` contains speech.
    fn score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32>;

    /// Clear any recurrent model state (e.g. between feeds or segments).
    fn reset(&mut self);
}

/// Converts a [`SpeechSegment`] into text.
///
/// Implementors may write `async fn transcribe(...)`; the explicit `Send`
/// bound on the returned future lets callers spawn it on a multi-threaded
/// runtime.
pub trait Transcriber: Send + Sync {
    fn transcribe(
        &self,
        segment: &SpeechSegment,
    ) -> impl Future<Output = Result<TranscriptOutput>> + Send;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(start_ms: u64, end_ms: u64) -> SpeechSegment {
        SpeechSegment {
            feed_id: "feed-1".to_string(),
            source_path: PathBuf::from("samples/sample_dispatch.mp3"),
            segment_index: 0,
            start_ms,
            end_ms,
            samples_f32: Vec::new(),
        }
    }

    #[test]
    fn speech_segment_duration_is_end_minus_start() {
        assert_eq!(segment(1_200, 4_700).duration_ms(), 3_500);
    }

    #[test]
    fn speech_segment_duration_never_underflows() {
        assert_eq!(segment(5_000, 4_000).duration_ms(), 0);
    }
}
