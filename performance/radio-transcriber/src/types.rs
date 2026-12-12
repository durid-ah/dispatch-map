//! Shared pipeline contracts between ingestion, VAD, and transcription.

use std::path::PathBuf;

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
