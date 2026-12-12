//! Three-stage speech pipeline: ingestion -> VAD segmentation -> transcription.
//!
//! Stages communicate over bounded channels (backpressure, no dropped audio) and
//! stop promptly when the shared [`CancellationToken`] is cancelled.

use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info};

use crate::file_ingest::{AudioChunk, FileAudioIngester, IngestError};
use crate::types::{FrameSpeechScorer, SpeechSegment, Transcriber};
use crate::vad::{VadError, VadSegmenter};

/// Error returned when running the three-stage speech pipeline.
#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error(transparent)]
    Ingest(#[from] IngestError),
    #[error(transparent)]
    Vad(#[from] VadError),
    #[error("{worker} worker task panicked: {source}")]
    WorkerPanicked {
        worker: &'static str,
        #[source]
        source: tokio::task::JoinError,
    },
}

const AUDIO_CHANNEL_CAPACITY: usize = 32;
const SEGMENT_CHANNEL_CAPACITY: usize = 16;

/// Aggregate counters reported when the pipeline finishes.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PipelineStats {
    pub chunks_sent: u64,
    pub bytes_sent: u64,
    pub chunks_consumed: u64,
    pub bytes_consumed: u64,
    pub speech_segments: u64,
    pub speech_duration_ms: u64,
    pub transcripts_emitted: u64,
    pub segments_filtered: u64,
    pub segments_failed: u64,
    pub stopped_early: bool,
}

#[derive(Debug, Default, Clone, Copy)]
struct VadWorkerStats {
    chunks_consumed: u64,
    bytes_consumed: u64,
    speech_segments: u64,
    speech_duration_ms: u64,
    stopped_early: bool,
}

#[derive(Debug, Default, Clone, Copy)]
struct TranscriptionWorkerStats {
    transcripts_emitted: u64,
    segments_filtered: u64,
    segments_failed: u64,
    stopped_early: bool,
}

/// Run ingestion, VAD, and transcription to completion (EOF) or until `shutdown`
/// is cancelled.
///
/// # Errors
///
/// Returns an error if ingestion or VAD segmentation fails, or if a worker task
/// panics. Per-utterance transcription failures are counted, not propagated.
pub async fn run_pipeline<S, T>(
    ingester: FileAudioIngester,
    segmenter: VadSegmenter<S>,
    transcriber: Arc<T>,
    shutdown: CancellationToken,
) -> Result<PipelineStats, PipelineError>
where
    S: FrameSpeechScorer + Send + 'static,
    T: Transcriber + 'static,
{
    let (audio_tx, audio_rx) = mpsc::channel::<AudioChunk>(AUDIO_CHANNEL_CAPACITY);
    let (segment_tx, segment_rx) = mpsc::channel::<SpeechSegment>(SEGMENT_CHANNEL_CAPACITY);

    let vad_handle = tokio::spawn(run_vad_worker(
        audio_rx,
        segment_tx,
        segmenter,
        shutdown.clone(),
    ));
    let stt_handle = tokio::spawn(run_transcription_worker(segment_rx, transcriber, shutdown));

    let ingest_result = ingester.run(audio_tx).await;
    let vad_result = vad_handle
        .await
        .map_err(|source| PipelineError::WorkerPanicked {
            worker: "VAD",
            source,
        })?;
    let stt_stats = stt_handle
        .await
        .map_err(|source| PipelineError::WorkerPanicked {
            worker: "transcription",
            source,
        })?;

    let ingest_stats = ingest_result?;
    let vad_stats = vad_result?;

    Ok(PipelineStats {
        chunks_sent: ingest_stats.chunks_sent,
        bytes_sent: ingest_stats.bytes_sent,
        chunks_consumed: vad_stats.chunks_consumed,
        bytes_consumed: vad_stats.bytes_consumed,
        speech_segments: vad_stats.speech_segments,
        speech_duration_ms: vad_stats.speech_duration_ms,
        transcripts_emitted: stt_stats.transcripts_emitted,
        segments_filtered: stt_stats.segments_filtered,
        segments_failed: stt_stats.segments_failed,
        stopped_early: ingest_stats.stopped_early
            || vad_stats.stopped_early
            || stt_stats.stopped_early,
    })
}

/// Pulls [`AudioChunk`] items from ingestion, segments speech with VAD, and
/// forwards [`SpeechSegment`]s downstream until clean EOF or shutdown.
///
/// Dropping `rx` and `segment_tx` on return unblocks the ingester and lets the
/// transcription worker drain.
async fn run_vad_worker<S: FrameSpeechScorer + Send>(
    mut rx: mpsc::Receiver<AudioChunk>,
    segment_tx: mpsc::Sender<SpeechSegment>,
    mut segmenter: VadSegmenter<S>,
    shutdown: CancellationToken,
) -> Result<VadWorkerStats, VadError> {
    let mut stats = VadWorkerStats::default();

    loop {
        tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                info!(
                    chunks_consumed = stats.chunks_consumed,
                    bytes_consumed = stats.bytes_consumed,
                    "VAD worker stopping on shutdown signal"
                );
                stats.stopped_early = true;
                break;
            }
            maybe_chunk = rx.recv() => {
                let Some(chunk) = maybe_chunk else {
                    let tail_segments = segmenter.flush_eof()?;
                    if !tail_segments.is_empty()
                        && !forward_segments(tail_segments, &segment_tx, &shutdown, &mut stats).await
                    {
                        stats.stopped_early = true;
                    }
                    debug!(
                        chunks_consumed = stats.chunks_consumed,
                        speech_segments = stats.speech_segments,
                        "audio channel closed; VAD worker flushed EOF"
                    );
                    break;
                };

                stats.chunks_consumed += 1;
                stats.bytes_consumed += chunk.pcm_bytes.len() as u64;
                debug!(
                    feed_id = %chunk.feed_id,
                    sequence = chunk.sequence,
                    bytes = chunk.pcm_bytes.len(),
                    sample_rate = chunk.sample_rate,
                    channels = chunk.channels,
                    "received PCM audio chunk"
                );

                let segments = segmenter.push_chunk(&chunk)?;
                if !forward_segments(segments, &segment_tx, &shutdown, &mut stats).await {
                    stats.stopped_early = true;
                    break;
                }
            }
        }
    }

    Ok(stats)
}

/// Sends `segments` downstream; returns `false` if shutdown fired or the
/// receiver closed.
async fn forward_segments(
    segments: Vec<SpeechSegment>,
    segment_tx: &mpsc::Sender<SpeechSegment>,
    shutdown: &CancellationToken,
    stats: &mut VadWorkerStats,
) -> bool {
    for segment in segments {
        let duration_ms = segment.duration_ms();
        tokio::select! {
            biased;
            () = shutdown.cancelled() => return false,
            send_res = segment_tx.send(segment) => {
                if send_res.is_err() {
                    return false;
                }
                stats.speech_segments += 1;
                stats.speech_duration_ms += duration_ms;
            }
        }
    }
    true
}

/// Consumes [`SpeechSegment`]s sequentially, emits structured `tracing::info!`
/// transcripts, and isolates per-utterance inference failures.
async fn run_transcription_worker<T: Transcriber + 'static>(
    mut segment_rx: mpsc::Receiver<SpeechSegment>,
    transcriber: Arc<T>,
    shutdown: CancellationToken,
) -> TranscriptionWorkerStats {
    let mut stats = TranscriptionWorkerStats::default();

    loop {
        let segment = tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                info!(
                    transcripts_emitted = stats.transcripts_emitted,
                    segments_filtered = stats.segments_filtered,
                    segments_failed = stats.segments_failed,
                    "transcription worker stopping on shutdown signal"
                );
                stats.stopped_early = true;
                break;
            }
            maybe_segment = segment_rx.recv() => {
                let Some(segment) = maybe_segment else {
                    debug!(
                        transcripts_emitted = stats.transcripts_emitted,
                        segments_filtered = stats.segments_filtered,
                        segments_failed = stats.segments_failed,
                        "segment channel closed; transcription worker drained"
                    );
                    break;
                };
                segment
            }
        };

        let result = tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                info!(
                    segment_index = segment.segment_index,
                    "transcription worker aborting active utterance on shutdown signal"
                );
                stats.stopped_early = true;
                break;
            }
            res = transcriber.transcribe(&segment) => res,
        };

        match result {
            Ok(output) if output.text.is_empty() => {
                stats.segments_filtered += 1;
                debug!(
                    feed_id = %segment.feed_id,
                    segment_index = segment.segment_index,
                    start_ms = segment.start_ms,
                    end_ms = segment.end_ms,
                    duration_ms = segment.duration_ms(),
                    inference_ms = output.inference_ms,
                    "filtered empty or non-speech utterance"
                );
            }
            Ok(output) => {
                stats.transcripts_emitted += 1;
                let duration_ms = segment.duration_ms();
                let rtf = if duration_ms > 0 {
                    output.inference_ms as f64 / duration_ms as f64
                } else {
                    0.0
                };
                info!(
                    feed_id = %segment.feed_id,
                    segment_index = segment.segment_index,
                    start_ms = segment.start_ms,
                    end_ms = segment.end_ms,
                    duration_ms,
                    inference_ms = output.inference_ms,
                    rtf = format_args!("{rtf:.3}"),
                    avg_prob = format_args!("{:.3}", output.avg_prob),
                    text = %output.text,
                    "transcribed speech segment"
                );
            }
            Err(err) => {
                stats.segments_failed += 1;
                error!(
                    feed_id = %segment.feed_id,
                    segment_index = segment.segment_index,
                    start_ms = segment.start_ms,
                    end_ms = segment.end_ms,
                    error = %err,
                    "failed transcribing speech segment"
                );
            }
        }
    }

    stats
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use super::*;
    use crate::file_ingest::FileIngestConfig;
    use crate::transcriber::mock::{MockResponse, MockTranscriber};
    use crate::types::{ScoreError, TranscriptOutput};
    use crate::vad::VadConfig;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "radio-transcriber-pipeline-test-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct ConstantScorer {
        prob: f32,
    }

    impl FrameSpeechScorer for ConstantScorer {
        fn score_frame(&mut self, _frame_512: &[f32; 512]) -> Result<f32, ScoreError> {
            Ok(self.prob)
        }

        fn reset(&mut self) {}
    }

    struct PatternScorer {
        pattern: Vec<f32>,
        idx: usize,
    }

    impl FrameSpeechScorer for PatternScorer {
        fn score_frame(&mut self, _frame_512: &[f32; 512]) -> Result<f32, ScoreError> {
            let p = self.pattern.get(self.idx).copied().unwrap_or(0.0);
            self.idx += 1;
            Ok(p)
        }

        fn reset(&mut self) {}
    }

    fn write_synthetic_wav(dir: &Path, name: &str, duration_ms: u32) -> PathBuf {
        let path = dir.join(name);
        let sample_rate: u32 = 16_000;
        let channels: u16 = 1;
        let total_frames = (u64::from(sample_rate) * u64::from(duration_ms) / 1_000) as usize;
        let bytes_per_sample: u16 = 2;
        let block_align = channels * bytes_per_sample;
        let byte_rate = sample_rate * u32::from(block_align);
        let data_size = (total_frames * usize::from(block_align)) as u32;
        let riff_chunk_size = 36 + data_size;

        let mut bytes = Vec::with_capacity(44 + data_size as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_chunk_size.to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&(bytes_per_sample * 8).to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());

        for frame in 0..total_frames {
            let t = frame as f64 / f64::from(sample_rate);
            let sample = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 12_000.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn fast_ingester(wav: PathBuf) -> FileAudioIngester {
        FileAudioIngester::new(FileIngestConfig {
            file_path: wav,
            simulate_realtime: false,
            ..FileIngestConfig::default()
        })
    }

    fn speech_pattern(utterances: usize) -> Vec<f32> {
        // Each utterance: 10 speech frames + 16 silence frames (512ms > 500ms hangover).
        let mut pattern = Vec::new();
        for _ in 0..utterances {
            pattern.extend(std::iter::repeat_n(0.9, 10));
            pattern.extend(std::iter::repeat_n(0.0, 16));
        }
        pattern
    }

    #[tokio::test]
    async fn pipeline_flushes_trailing_speech_at_eof_without_trailing_silence() {
        let dir = temp_dir("eof-flush");
        let wav = write_synthetic_wav(&dir, "trailing.wav", 600);

        let segmenter =
            VadSegmenter::new(ConstantScorer { prob: 0.9 }, VadConfig::default()).unwrap();
        let transcriber =
            Arc::new(MockTranscriber::new(Vec::new()).with_default_text("Engine 17 responding"));

        let stats = run_pipeline(
            fast_ingester(wav),
            segmenter,
            Arc::clone(&transcriber),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(!stats.stopped_early);
        assert!(stats.chunks_sent > 0);
        assert_eq!(stats.chunks_sent, stats.chunks_consumed);
        assert_eq!(stats.speech_segments, 1);
        assert_eq!(stats.transcripts_emitted, 1);
        assert_eq!(stats.segments_filtered, 0);
        assert_eq!(stats.segments_failed, 0);
        assert_eq!(transcriber.recorded_segment_indices(), vec![0]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn pipeline_preserves_all_chunks_and_segments_under_backpressure() {
        let dir = temp_dir("backpressure");
        let pattern = speech_pattern(5);
        let wav = write_synthetic_wav(&dir, "multi.wav", (pattern.len() as u32) * 32 + 64);

        let segmenter =
            VadSegmenter::new(PatternScorer { pattern, idx: 0 }, VadConfig::default()).unwrap();
        let transcriber = Arc::new(
            MockTranscriber::new(Vec::new())
                .with_delay(Duration::from_millis(25))
                .with_default_text("copy"),
        );

        let stats = run_pipeline(
            fast_ingester(wav),
            segmenter,
            Arc::clone(&transcriber),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(!stats.stopped_early);
        assert_eq!(stats.chunks_sent, stats.chunks_consumed);
        assert_eq!(stats.speech_segments, 5);
        assert_eq!(stats.transcripts_emitted, 5);
        assert_eq!(transcriber.recorded_segment_indices(), vec![0, 1, 2, 3, 4]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn pipeline_isolates_utterance_errors_and_counts_filtered_segments() {
        let dir = temp_dir("error-isolation");
        let pattern = speech_pattern(3);
        let wav = write_synthetic_wav(&dir, "three.wav", (pattern.len() as u32) * 32 + 64);

        let segmenter =
            VadSegmenter::new(PatternScorer { pattern, idx: 0 }, VadConfig::default()).unwrap();
        let output = |text: &str, avg_prob, inference_ms| {
            MockResponse::Ok(TranscriptOutput {
                text: text.to_string(),
                avg_prob,
                inference_ms,
            })
        };
        let transcriber = Arc::new(
            MockTranscriber::new(vec![
                output("Unit 12 on scene", 0.91, 10),
                output("ignored due to targeted error", 0.0, 0),
                output("", 0.0, 8),
            ])
            .fail_on_segment(1, "simulated Whisper failure"),
        );

        let stats = run_pipeline(
            fast_ingester(wav),
            segmenter,
            Arc::clone(&transcriber),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(!stats.stopped_early);
        assert_eq!(stats.speech_segments, 3);
        assert_eq!(stats.transcripts_emitted, 1);
        assert_eq!(stats.segments_failed, 1);
        assert_eq!(stats.segments_filtered, 1);
        assert_eq!(transcriber.recorded_segment_indices(), vec![0, 1, 2]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn pipeline_stops_promptly_on_shutdown_signal() {
        let dir = temp_dir("shutdown");
        let wav = write_synthetic_wav(&dir, "long.wav", 5_000);

        let ingester = FileAudioIngester::new(FileIngestConfig {
            file_path: wav,
            simulate_realtime: true,
            ..FileIngestConfig::default()
        });
        let segmenter = VadSegmenter::new(
            ConstantScorer { prob: 0.9 },
            VadConfig {
                max_speech_ms: 500,
                ..VadConfig::default()
            },
        )
        .unwrap();
        let transcriber = Arc::new(
            MockTranscriber::new(Vec::new())
                .with_delay(Duration::from_secs(5))
                .with_default_text("never finishes"),
        );
        let shutdown = CancellationToken::new();
        let trigger = shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            trigger.cancel();
        });

        let start = Instant::now();
        let stats = run_pipeline(ingester, segmenter, transcriber, shutdown)
            .await
            .unwrap();
        let elapsed = start.elapsed();

        assert!(stats.stopped_early);
        assert!(
            elapsed < Duration::from_millis(1_500),
            "expected prompt shutdown < 1500ms, took {elapsed:?}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires models fetched via ./run-dev.sh transcriber:models"]
    async fn pipeline_runs_end_to_end_with_real_silero_and_whisper_models() {
        use crate::transcriber::{WhisperConfig, WhisperLocalTranscriber};
        use crate::vad::SileroVadScorer;

        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let vad_model = manifest_dir.join("models/silero_vad.onnx");
        let whisper_model = manifest_dir.join("models/ggml-base.en-q5_1.bin");

        crate::models::ensure_model_file(&vad_model, false)
            .await
            .unwrap();
        crate::models::ensure_model_file(&whisper_model, false)
            .await
            .unwrap();

        let scorer = SileroVadScorer::new(&vad_model).unwrap();
        let segmenter = VadSegmenter::new(scorer, VadConfig::default()).unwrap();
        let transcriber = Arc::new(
            WhisperLocalTranscriber::new(WhisperConfig {
                model_path: whisper_model,
                threads: 2,
                initial_prompt: None,
            })
            .unwrap(),
        );

        let dir = temp_dir("real-e2e");
        let wav = write_synthetic_wav(&dir, "tone.wav", 1_000);

        let stats = run_pipeline(
            fast_ingester(wav),
            segmenter,
            transcriber,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(!stats.stopped_early);
        assert!(stats.chunks_sent > 0);
        assert_eq!(stats.chunks_sent, stats.chunks_consumed);
        assert_eq!(stats.segments_failed, 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
