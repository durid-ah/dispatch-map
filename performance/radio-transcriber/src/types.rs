//! Shared pipeline contracts between ingestion, VAD, and transcription.

use std::fmt;
use std::future::Future;
use std::path::PathBuf;

/// Error returned by a [`FrameSpeechScorer`] implementation.
#[derive(Debug, thiserror::Error)]
pub struct ScoreError {
    message: String,
    #[source]
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl ScoreError {
    /// Construct a scoring error without an underlying cause.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    /// Construct a scoring error wrapping an underlying cause.
    pub fn with_source(
        message: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl fmt::Display for ScoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        if let Some(source) = &self.source {
            write!(f, ": {source}")?;
        }
        Ok(())
    }
}

/// Error returned by [`Transcriber`] implementations and constructors.
#[derive(Debug, thiserror::Error)]
pub enum TranscribeError {
    #[error("invalid transcriber configuration: {0}")]
    InvalidConfig(String),
    #[error("failed to load Whisper GGML model from '{}': {reason}", path.display())]
    ModelLoad { path: PathBuf, reason: String },
    #[error("failed to allocate initial Whisper inference state: {0}")]
    StateInit(String),
    #[error("Whisper inference failed: {0}")]
    Inference(String),
    #[error("Whisper blocking inference task panicked: {0}")]
    TaskPanicked(#[from] tokio::task::JoinError),
}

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

/// Error returned by a [`SpeakerEmbedder`] implementation.
#[derive(Debug, thiserror::Error)]
pub enum SpeakerError {
    #[error("failed to initialize ONNX Runtime environment: {0}")]
    OrtInit(String),
    #[error("failed to configure speaker embedding session: {0}")]
    OrtConfig(String),
    #[error("failed to load speaker embedding model from '{}': {reason}", path.display())]
    ModelLoad { path: PathBuf, reason: String },
    #[error("speaker embedding inference failed: {0}")]
    Inference(String),
}

/// Extracts a fixed-dimension voice embedding from 16 kHz mono `f32` audio.
pub trait SpeakerEmbedder: Send {
    /// Return an embedding vector representing the speaker's voice.
    fn embed(&mut self, samples_f32: &[f32]) -> Result<Vec<f32>, SpeakerError>;
}

/// Scores fixed 512-sample (32 ms @ 16 kHz) frames for speech probability.
pub trait FrameSpeechScorer {
    /// Return the probability in `[0.0, 1.0]` that `frame_512` contains speech.
    fn score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32, ScoreError>;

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
        segment: SpeechSegment,
    ) -> impl Future<Output = Result<TranscriptOutput, TranscribeError>> + Send;
}
