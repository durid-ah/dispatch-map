//! Three-stage speech pipeline: ingestion -> VAD segmentation -> transcription.
//!
//! Stages communicate over bounded channels (backpressure, no dropped audio) and
//! stop promptly when the shared [`CancellationToken`] is cancelled.

use std::sync::Arc;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::file_ingest::{AudioChunk, FileAudioIngester, IngestError};
use crate::speaker::SpeakerDiarizer;
use crate::types::{FrameSpeechScorer, SpeakerEmbedder, SpeechSegment, Transcriber};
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
    pub speakers_seen: u64,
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
    speakers_seen: u64,
    stopped_early: bool,
}

/// Run ingestion, VAD, transcription, and lightweight speaker embedding
/// diarization to completion (EOF) or until `shutdown` is cancelled.
///
/// # Errors
///
/// Returns an error if ingestion or VAD segmentation fails, or if a worker task
/// panics. Per-utterance transcription and speaker embedding failures are
/// isolated and logged rather than aborting the stream.
pub async fn run_pipeline<S, T, E>(
    ingester: FileAudioIngester,
    segmenter: VadSegmenter<S>,
    transcriber: Arc<T>,
    speaker_diarizer: SpeakerDiarizer<E>,
    shutdown: CancellationToken,
) -> Result<PipelineStats, PipelineError>
where
    S: FrameSpeechScorer + Send + 'static,
    T: Transcriber + 'static,
    E: SpeakerEmbedder + 'static,
{
    // audio source to vad
    let (audio_tx, audio_rx) = mpsc::channel::<AudioChunk>(AUDIO_CHANNEL_CAPACITY);
    // vad to transcriber
    let (segment_tx, segment_rx) = mpsc::channel::<SpeechSegment>(SEGMENT_CHANNEL_CAPACITY);

    let vad_handle = tokio::spawn(run_vad_worker(
        audio_rx,
        segment_tx,
        segmenter,
        shutdown.clone(),
    ));
    let stt_handle = tokio::spawn(run_transcription_worker(
        segment_rx,
        transcriber,
        speaker_diarizer,
        shutdown,
    ));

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
        speakers_seen: stt_stats.speakers_seen,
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
/// transcripts with `SPEAKER_XX` labels, and isolates per-utterance inference
/// failures.
async fn run_transcription_worker<T: Transcriber, E: SpeakerEmbedder>(
    mut segment_rx: mpsc::Receiver<SpeechSegment>,
    transcriber: Arc<T>,
    mut speaker_diarizer: SpeakerDiarizer<E>,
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
                    speakers_seen = stats.speakers_seen,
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
                        speakers_seen = stats.speakers_seen,
                        "segment channel closed; transcription worker drained"
                    );
                    break;
                };
                segment
            }
        };

        let feed_id = segment.feed_id.clone();
        let segment_index = segment.segment_index;
        let start_ms = segment.start_ms;
        let end_ms = segment.end_ms;
        let duration_ms = segment.duration_ms();
        let samples_for_speaker = segment.samples_f32.clone();

        let result = tokio::select! {
            biased;
            () = shutdown.cancelled() => {
                info!(
                    segment_index,
                    "transcription worker aborting active utterance on shutdown signal"
                );
                stats.stopped_early = true;
                break;
            }
            res = transcriber.transcribe(segment) => res,
        };

        match result {
            Ok(output) if output.text.is_empty() => {
                stats.segments_filtered += 1;
                debug!(
                    feed_id = %feed_id,
                    segment_index,
                    start_ms,
                    end_ms,
                    duration_ms,
                    inference_ms = output.inference_ms,
                    "filtered empty or non-speech utterance"
                );
            }
            Ok(output) => {
                stats.transcripts_emitted += 1;
                let rtf = if duration_ms > 0 {
                    output.inference_ms as f64 / duration_ms as f64
                } else {
                    0.0
                };
                let speaker_match = match speaker_diarizer
                    .identify(&samples_for_speaker, duration_ms)
                {
                    Ok(matched) => {
                        stats.speakers_seen = speaker_diarizer.speakers_seen() as u64;
                        matched
                    }
                    Err(err) => {
                        warn!(
                            feed_id = %feed_id,
                            segment_index,
                            error = %err,
                            "speaker embedding failed; emitting transcript without speaker label"
                        );
                        None
                    }
                };
                if let Some(speaker) = speaker_match {
                    info!(
                        feed_id = %feed_id,
                        segment_index,
                        start_ms,
                        end_ms,
                        duration_ms,
                        inference_ms = output.inference_ms,
                        rtf = format_args!("{rtf:.3}"),
                        avg_prob = format_args!("{:.3}", output.avg_prob),
                        speaker_id = %speaker.speaker_id,
                        speaker_similarity = format_args!("{:.3}", speaker.similarity),
                        speaker_is_new = speaker.is_new,
                        text = %output.text,
                        "transcribed speech segment"
                    );
                } else {
                    info!(
                        feed_id = %feed_id,
                        segment_index,
                        start_ms,
                        end_ms,
                        duration_ms,
                        inference_ms = output.inference_ms,
                        rtf = format_args!("{rtf:.3}"),
                        avg_prob = format_args!("{:.3}", output.avg_prob),
                        text = %output.text,
                        "transcribed speech segment"
                    );
                }
            }
            Err(err) => {
                stats.segments_failed += 1;
                error!(
                    feed_id = %feed_id,
                    segment_index,
                    start_ms,
                    end_ms,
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
    use crate::speaker::SpeakerRegistryConfig;
    use crate::speaker::mock::ScriptedEmbedder;
    use crate::test_support::{ScriptedScorer, TestDir, write_synthetic_wav};
    use crate::transcriber::mock::{MockResponse, MockTranscriber};
    use crate::types::TranscriptOutput;
    use crate::vad::VadConfig;

    fn constant_diarizer() -> SpeakerDiarizer<ScriptedEmbedder> {
        SpeakerDiarizer::new(
            ScriptedEmbedder::new(vec![
                Ok(vec![1.0, 0.0]),
                Ok(vec![1.0, 0.0]),
                Ok(vec![1.0, 0.0]),
                Ok(vec![1.0, 0.0]),
                Ok(vec![1.0, 0.0]),
            ]),
            SpeakerRegistryConfig {
                similarity_threshold: 0.70,
                min_embed_ms: 100,
                max_speakers: 8,
            },
        )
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
        let dir = TestDir::new("eof-flush");
        let wav = write_synthetic_wav(dir.path(), "trailing.wav", 16_000, 1, 600);

        let segmenter =
            VadSegmenter::new(ScriptedScorer::constant(0.9), VadConfig::default()).unwrap();
        let transcriber =
            Arc::new(MockTranscriber::new(Vec::new()).with_default_text("Engine 17 responding"));

        let stats = run_pipeline(
            fast_ingester(wav),
            segmenter,
            Arc::clone(&transcriber),
            constant_diarizer(),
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
        assert_eq!(stats.speakers_seen, 1);
        assert_eq!(transcriber.recorded_segment_indices(), vec![0]);
    }

    #[tokio::test]
    async fn pipeline_preserves_all_chunks_and_segments_under_backpressure() {
        let dir = TestDir::new("backpressure");
        let pattern = speech_pattern(5);
        let wav = write_synthetic_wav(
            dir.path(),
            "multi.wav",
            16_000,
            1,
            (pattern.len() as u32) * 32 + 64,
        );

        let segmenter =
            VadSegmenter::new(ScriptedScorer::from_probs(pattern), VadConfig::default()).unwrap();
        let transcriber = Arc::new(
            MockTranscriber::new(Vec::new())
                .with_delay(Duration::from_millis(10))
                .with_default_text("copy"),
        );

        let stats = run_pipeline(
            fast_ingester(wav),
            segmenter,
            Arc::clone(&transcriber),
            constant_diarizer(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(!stats.stopped_early);
        assert_eq!(stats.chunks_sent, stats.chunks_consumed);
        assert_eq!(stats.speech_segments, 5);
        assert_eq!(stats.transcripts_emitted, 5);
        assert_eq!(stats.speakers_seen, 1);
        assert_eq!(transcriber.recorded_segment_indices(), vec![0, 1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn pipeline_isolates_utterance_errors_and_counts_filtered_segments() {
        let dir = TestDir::new("error-isolation");
        let pattern = speech_pattern(3);
        let wav = write_synthetic_wav(
            dir.path(),
            "three.wav",
            16_000,
            1,
            (pattern.len() as u32) * 32 + 64,
        );

        let segmenter =
            VadSegmenter::new(ScriptedScorer::from_probs(pattern), VadConfig::default()).unwrap();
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
            constant_diarizer(),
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
    }

    #[tokio::test]
    async fn pipeline_stops_promptly_on_shutdown_signal() {
        let dir = TestDir::new("shutdown");
        let wav = write_synthetic_wav(dir.path(), "long.wav", 16_000, 1, 5_000);

        let ingester = FileAudioIngester::new(FileIngestConfig {
            file_path: wav,
            simulate_realtime: true,
            ..FileIngestConfig::default()
        });
        let segmenter = VadSegmenter::new(
            ScriptedScorer::constant(0.9),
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
            tokio::time::sleep(Duration::from_millis(50)).await;
            trigger.cancel();
        });

        let start = Instant::now();
        let stats = run_pipeline(
            ingester,
            segmenter,
            transcriber,
            constant_diarizer(),
            shutdown,
        )
        .await
        .unwrap();
        let elapsed = start.elapsed();

        assert!(stats.stopped_early);
        assert!(
            elapsed < Duration::from_millis(1_500),
            "expected prompt shutdown < 1500ms, took {elapsed:?}"
        );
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

        let dir = TestDir::new("real-e2e");
        let wav = write_synthetic_wav(dir.path(), "tone.wav", 16_000, 1, 1_000);

        let stats = run_pipeline(
            fast_ingester(wav),
            segmenter,
            transcriber,
            constant_diarizer(),
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(!stats.stopped_early);
        assert!(stats.chunks_sent > 0);
        assert_eq!(stats.chunks_sent, stats.chunks_consumed);
        assert_eq!(stats.segments_failed, 0);
    }

    #[tokio::test]
    async fn pipeline_with_speakers_tracks_unique_speakers_and_isolates_errors() {
        use crate::speaker::mock::ScriptedEmbedder;
        use crate::speaker::{SpeakerDiarizer, SpeakerRegistryConfig};

        let dir = TestDir::new("speakers");
        let pattern = speech_pattern(3);
        let wav = write_synthetic_wav(
            dir.path(),
            "speakers.wav",
            16_000,
            1,
            (pattern.len() as u32) * 32 + 64,
        );

        let segmenter =
            VadSegmenter::new(ScriptedScorer::from_probs(pattern), VadConfig::default()).unwrap();
        let transcriber =
            Arc::new(MockTranscriber::new(Vec::new()).with_default_text("Unit responding"));
        let diarizer = SpeakerDiarizer::new(
            ScriptedEmbedder::new(vec![
                Ok(vec![1.0, 0.0]),
                Err("embedding failure".to_string()),
                Ok(vec![0.0, 1.0]),
            ]),
            SpeakerRegistryConfig {
                similarity_threshold: 0.70,
                min_embed_ms: 100,
                max_speakers: 8,
            },
        );

        let stats = run_pipeline(
            fast_ingester(wav),
            segmenter,
            transcriber,
            diarizer,
            CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(!stats.stopped_early);
        assert_eq!(stats.speech_segments, 3);
        assert_eq!(stats.transcripts_emitted, 3);
        assert_eq!(stats.segments_failed, 0);
        assert_eq!(stats.speakers_seen, 2);
    }
}
