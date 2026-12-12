//! radio-transcriber: 3-stage local-file audio ingestion, Silero VAD, and
//! embedded Whisper transcription service.
//!
//! On startup the service resolves its configuration from the environment,
//! verifies access to the samples directory and `ffmpeg`, ensures/verifies
//! VAD and Whisper model weights via SHA-256, initializes the neural scorers,
//! and runs the 3-stage pipeline:
//! `FileAudioIngester` -> `VadSegmenter<SileroVadScorer>` -> `WhisperLocalTranscriber`.

use std::path::Path;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

use radio_transcriber::config::Config;
use radio_transcriber::file_ingest::{AudioChunk, FileAudioIngester, FileIngestConfig};
use radio_transcriber::models::ensure_model_file;
use radio_transcriber::transcriber::{WhisperConfig, WhisperLocalTranscriber};
use radio_transcriber::types::{FrameSpeechScorer, SpeechSegment, Transcriber};
use radio_transcriber::vad::{SileroVadScorer, VadConfig, VadSegmenter};

const AUDIO_CHANNEL_CAPACITY: usize = 32;
const SEGMENT_CHANNEL_CAPACITY: usize = 16;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct PipelineStats {
    chunks_sent: u64,
    bytes_sent: u64,
    chunks_consumed: u64,
    bytes_consumed: u64,
    speech_segments: u64,
    speech_duration_ms: u64,
    transcripts_emitted: u64,
    segments_filtered: u64,
    segments_failed: u64,
    stopped_early: bool,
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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let cfg = Config::from_env(|key| std::env::var(key).ok())?;
    info!(
        ingest_mode = %cfg.ingest_mode,
        audio_file_path = %cfg.audio_file_path.display(),
        sample_rate = cfg.sample_rate,
        chunk_duration_ms = cfg.chunk_duration_ms,
        simulate_realtime = cfg.simulate_realtime,
        samples_dir = %cfg.samples_dir.display(),
        "radio-transcriber starting"
    );
    info!(
        models_dir = %cfg.models_dir.display(),
        auto_download_models = cfg.auto_download_models,
        vad_model_path = %cfg.vad_model_path.display(),
        whisper_model_path = %cfg.whisper_model_path.display(),
        whisper_threads = cfg.whisper_threads,
        whisper_initial_prompt = cfg.whisper_initial_prompt.is_some(),
        vad_threshold = cfg.vad_threshold,
        vad_pre_roll_ms = cfg.vad_pre_roll_ms,
        vad_min_speech_ms = cfg.vad_min_speech_ms,
        vad_silence_ms = cfg.vad_silence_ms,
        vad_max_speech_ms = cfg.vad_max_speech_ms,
        "speech pipeline configuration"
    );

    let entries = verify_samples_dir(&cfg.samples_dir).await?;
    info!(
        samples_dir = %cfg.samples_dir.display(),
        count = entries.len(),
        files = ?entries,
        "samples directory is accessible"
    );

    let ffmpeg_version = verify_ffmpeg().await?;
    info!(version = %ffmpeg_version, "ffmpeg is available");

    ensure_model_file(&cfg.vad_model_path, cfg.auto_download_models).await?;
    ensure_model_file(&cfg.whisper_model_path, cfg.auto_download_models).await?;

    let vad_scorer = SileroVadScorer::new(&cfg.vad_model_path)?;
    let segmenter = VadSegmenter::new(vad_scorer, VadConfig::from(&cfg))?;
    let transcriber = Arc::new(WhisperLocalTranscriber::new(WhisperConfig::from(&cfg))?);

    let ingest_cfg = FileIngestConfig::from(&cfg);
    let ingester = FileAudioIngester::new(ingest_cfg);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let signal_handle = tokio::spawn(async move {
        shutdown_signal().await;
        info!("shutdown signal received; stopping transcription pipeline");
        let _ = shutdown_tx.send(true);
    });

    let pipeline_result = run_pipeline(ingester, segmenter, transcriber, shutdown_rx).await;
    signal_handle.abort();

    let stats = pipeline_result?;
    info!(
        chunks_sent = stats.chunks_sent,
        bytes_sent = stats.bytes_sent,
        chunks_consumed = stats.chunks_consumed,
        bytes_consumed = stats.bytes_consumed,
        speech_segments = stats.speech_segments,
        speech_duration_ms = stats.speech_duration_ms,
        transcripts_emitted = stats.transcripts_emitted,
        segments_filtered = stats.segments_filtered,
        segments_failed = stats.segments_failed,
        stopped_early = stats.stopped_early,
        "radio-transcriber finished"
    );
    Ok(())
}

async fn run_pipeline<S, T>(
    ingester: FileAudioIngester,
    segmenter: VadSegmenter<S>,
    transcriber: Arc<T>,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<PipelineStats>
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
        shutdown_rx.clone(),
    ));
    let stt_handle = tokio::spawn(run_transcription_worker(
        segment_rx,
        transcriber,
        shutdown_rx,
    ));

    let ingest_result = ingester.run(audio_tx).await;
    let vad_result = vad_handle.await.context("VAD worker task panicked")?;
    let stt_stats = stt_handle
        .await
        .context("transcription worker task panicked")?;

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
async fn run_vad_worker<S: FrameSpeechScorer + Send>(
    mut rx: mpsc::Receiver<AudioChunk>,
    segment_tx: mpsc::Sender<SpeechSegment>,
    mut segmenter: VadSegmenter<S>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<VadWorkerStats> {
    let mut stats = VadWorkerStats::default();

    loop {
        if *shutdown_rx.borrow() {
            stats.stopped_early = true;
            break;
        }

        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    info!(
                        chunks_consumed = stats.chunks_consumed,
                        bytes_consumed = stats.bytes_consumed,
                        "VAD worker stopping on shutdown signal"
                    );
                    stats.stopped_early = true;
                    break;
                }
            }
            maybe_chunk = rx.recv() => {
                match maybe_chunk {
                    Some(chunk) => {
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
                        if !forward_segments(segments, &segment_tx, &mut shutdown_rx, &mut stats).await {
                            stats.stopped_early = true;
                            break;
                        }
                    }
                    None => {
                        if let Some(tail) = segmenter.flush_eof()? {
                            let _ = forward_segments(vec![tail], &segment_tx, &mut shutdown_rx, &mut stats).await;
                        }
                        debug!(
                            chunks_consumed = stats.chunks_consumed,
                            speech_segments = stats.speech_segments,
                            "audio channel closed; VAD worker flushed EOF"
                        );
                        break;
                    }
                }
            }
        }
    }

    drop(rx);
    drop(segment_tx);
    Ok(stats)
}

async fn forward_segments(
    segments: Vec<SpeechSegment>,
    segment_tx: &mpsc::Sender<SpeechSegment>,
    shutdown_rx: &mut watch::Receiver<bool>,
    stats: &mut VadWorkerStats,
) -> bool {
    for segment in segments {
        let duration_ms = segment.duration_ms();
        tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    return false;
                }
            }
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
    mut shutdown_rx: watch::Receiver<bool>,
) -> TranscriptionWorkerStats {
    let mut stats = TranscriptionWorkerStats::default();

    loop {
        if *shutdown_rx.borrow() {
            stats.stopped_early = true;
            break;
        }

        let segment = tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    info!(
                        transcripts_emitted = stats.transcripts_emitted,
                        segments_filtered = stats.segments_filtered,
                        segments_failed = stats.segments_failed,
                        "transcription worker stopping on shutdown signal"
                    );
                    stats.stopped_early = true;
                    break;
                }
                continue;
            }
            maybe_segment = segment_rx.recv() => {
                match maybe_segment {
                    Some(segment) => segment,
                    None => {
                        debug!(
                            transcripts_emitted = stats.transcripts_emitted,
                            segments_filtered = stats.segments_filtered,
                            segments_failed = stats.segments_failed,
                            "segment channel closed; transcription worker drained"
                        );
                        break;
                    }
                }
            }
        };

        let result = tokio::select! {
            biased;
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    info!(
                        segment_index = segment.segment_index,
                        "transcription worker aborting active utterance on shutdown signal"
                    );
                    stats.stopped_early = true;
                    break;
                }
                continue;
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
                    error = %format!("{err:#}"),
                    "failed transcribing speech segment"
                );
            }
        }
    }

    drop(segment_rx);
    stats
}

/// Ensure `dir` exists, is a directory, and is readable. Returns sorted entry names.
async fn verify_samples_dir(dir: &Path) -> Result<Vec<String>> {
    let meta = tokio::fs::metadata(dir)
        .await
        .with_context(|| format!("samples directory '{}' is not accessible", dir.display()))?;
    if !meta.is_dir() {
        bail!("samples path '{}' is not a directory", dir.display());
    }

    let mut reader = tokio::fs::read_dir(dir)
        .await
        .with_context(|| format!("failed to read samples directory '{}'", dir.display()))?;
    let mut names = Vec::new();
    while let Some(entry) = reader.next_entry().await? {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

/// Run `ffmpeg -version` and return the first line of its output.
async fn verify_ffmpeg() -> Result<String> {
    let output = Command::new("ffmpeg")
        .arg("-version")
        .output()
        .await
        .context("failed to execute 'ffmpeg'; is it installed and on PATH?")?;
    if !output.status.success() {
        bail!("'ffmpeg -version' exited with status {}", output.status);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.lines().next().unwrap_or_default().trim().to_string())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            warn!(error = %err, "failed to listen for Ctrl+C");
            std::future::pending::<()>().await;
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(err) => {
                warn!(error = %err, "failed to listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "radio-transcriber-test-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn verify_samples_dir_lists_entries() {
        let dir = temp_dir("list");
        std::fs::write(dir.join("b.wav"), b"").unwrap();
        std::fs::write(dir.join("a.mp3"), b"").unwrap();

        let entries = verify_samples_dir(&dir).await.unwrap();
        assert_eq!(entries, vec!["a.mp3".to_string(), "b.wav".to_string()]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn verify_samples_dir_missing_errors() {
        let dir = std::env::temp_dir().join("radio-transcriber-test-definitely-missing");
        let _ = std::fs::remove_dir_all(&dir);
        let err = verify_samples_dir(&dir).await.unwrap_err();
        assert!(err.to_string().contains("not accessible"));
    }

    #[tokio::test]
    async fn verify_samples_dir_rejects_file() {
        let dir = temp_dir("file");
        let file = dir.join("not-a-dir.txt");
        std::fs::write(&file, b"").unwrap();

        let err = verify_samples_dir(&file).await.unwrap_err();
        assert!(err.to_string().contains("not a directory"));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    struct ConstantScorer {
        prob: f32,
    }

    impl radio_transcriber::types::FrameSpeechScorer for ConstantScorer {
        fn score_frame(&mut self, _frame_512: &[f32; 512]) -> Result<f32> {
            Ok(self.prob)
        }

        fn reset(&mut self) {}
    }

    struct PatternScorer {
        pattern: Vec<f32>,
        idx: usize,
    }

    impl radio_transcriber::types::FrameSpeechScorer for PatternScorer {
        fn score_frame(&mut self, _frame_512: &[f32; 512]) -> Result<f32> {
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
        let total_frames = ((sample_rate as u64) * (duration_ms as u64) / 1_000) as usize;
        let bytes_per_sample: u16 = 2;
        let block_align = channels * bytes_per_sample;
        let byte_rate = sample_rate * (block_align as u32);
        let data_size = (total_frames * (block_align as usize)) as u32;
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
            let t = frame as f64 / sample_rate as f64;
            let sample = ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 12_000.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[tokio::test]
    async fn pipeline_flushes_trailing_speech_at_eof_without_trailing_silence() {
        let dir = temp_dir("eof-flush");
        let wav = write_synthetic_wav(&dir, "trailing.wav", 600);

        let ingester = FileAudioIngester::new(FileIngestConfig {
            file_path: wav,
            simulate_realtime: false,
            ..FileIngestConfig::default()
        });
        let segmenter = radio_transcriber::vad::VadSegmenter::new(
            ConstantScorer { prob: 0.9 },
            radio_transcriber::vad::VadConfig::default(),
        )
        .unwrap();
        let transcriber = std::sync::Arc::new(
            radio_transcriber::transcriber::MockTranscriber::new(Vec::new())
                .with_default_text("Engine 17 responding"),
        );
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);

        let stats = run_pipeline(
            ingester,
            segmenter,
            std::sync::Arc::clone(&transcriber),
            shutdown_rx,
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
        // 5 utterances * (10 speech + 16 silence = 26 frames) = 130 frames = 4,160 ms
        let mut pattern = Vec::new();
        for _ in 0..5 {
            pattern.extend(std::iter::repeat_n(0.9, 10));
            pattern.extend(std::iter::repeat_n(0.0, 16));
        }
        let wav = write_synthetic_wav(&dir, "multi.wav", (pattern.len() as u32) * 32 + 64);

        let ingester = FileAudioIngester::new(FileIngestConfig {
            file_path: wav,
            simulate_realtime: false,
            ..FileIngestConfig::default()
        });
        let segmenter = radio_transcriber::vad::VadSegmenter::new(
            PatternScorer { pattern, idx: 0 },
            radio_transcriber::vad::VadConfig::default(),
        )
        .unwrap();
        let transcriber = std::sync::Arc::new(
            radio_transcriber::transcriber::MockTranscriber::new(Vec::new())
                .with_delay(std::time::Duration::from_millis(25))
                .with_default_text("copy"),
        );
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);

        let stats = run_pipeline(
            ingester,
            segmenter,
            std::sync::Arc::clone(&transcriber),
            shutdown_rx,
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
        // 3 utterances * (10 speech + 16 silence)
        let mut pattern = Vec::new();
        for _ in 0..3 {
            pattern.extend(std::iter::repeat_n(0.9, 10));
            pattern.extend(std::iter::repeat_n(0.0, 16));
        }
        let wav = write_synthetic_wav(&dir, "three.wav", (pattern.len() as u32) * 32 + 64);

        let ingester = FileAudioIngester::new(FileIngestConfig {
            file_path: wav,
            simulate_realtime: false,
            ..FileIngestConfig::default()
        });
        let segmenter = radio_transcriber::vad::VadSegmenter::new(
            PatternScorer { pattern, idx: 0 },
            radio_transcriber::vad::VadConfig::default(),
        )
        .unwrap();
        let transcriber = std::sync::Arc::new(
            radio_transcriber::transcriber::MockTranscriber::new(vec![
                radio_transcriber::transcriber::MockResponse::Ok(
                    radio_transcriber::types::TranscriptOutput {
                        text: "Unit 12 on scene".to_string(),
                        avg_prob: 0.91,
                        inference_ms: 10,
                    },
                ),
                radio_transcriber::transcriber::MockResponse::Ok(
                    radio_transcriber::types::TranscriptOutput {
                        text: "ignored due to targeted error".to_string(),
                        avg_prob: 0.0,
                        inference_ms: 0,
                    },
                ),
                radio_transcriber::transcriber::MockResponse::Ok(
                    radio_transcriber::types::TranscriptOutput {
                        text: String::new(),
                        avg_prob: 0.0,
                        inference_ms: 8,
                    },
                ),
            ])
            .fail_on_segment(1, "simulated Whisper failure"),
        );
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);

        let stats = run_pipeline(
            ingester,
            segmenter,
            std::sync::Arc::clone(&transcriber),
            shutdown_rx,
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
        let segmenter = radio_transcriber::vad::VadSegmenter::new(
            ConstantScorer { prob: 0.9 },
            radio_transcriber::vad::VadConfig {
                max_speech_ms: 500,
                ..radio_transcriber::vad::VadConfig::default()
            },
        )
        .unwrap();
        let transcriber = std::sync::Arc::new(
            radio_transcriber::transcriber::MockTranscriber::new(Vec::new())
                .with_delay(std::time::Duration::from_secs(5))
                .with_default_text("never finishes"),
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            let _ = shutdown_tx.send(true);
        });

        let start = std::time::Instant::now();
        let stats = run_pipeline(ingester, segmenter, transcriber, shutdown_rx)
            .await
            .unwrap();
        let elapsed = start.elapsed();

        assert!(stats.stopped_early);
        assert!(
            elapsed < std::time::Duration::from_millis(1_500),
            "expected prompt shutdown < 1500ms, took {elapsed:?}"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires models fetched via ./run-dev.sh transcriber:models"]
    async fn pipeline_runs_end_to_end_with_real_silero_and_whisper_models() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let vad_model = manifest_dir.join("models/silero_vad.onnx");
        let whisper_model = manifest_dir.join("models/ggml-base.en-q5_1.bin");

        radio_transcriber::models::ensure_model_file(&vad_model, false)
            .await
            .unwrap();
        radio_transcriber::models::ensure_model_file(&whisper_model, false)
            .await
            .unwrap();

        let scorer = radio_transcriber::vad::SileroVadScorer::new(&vad_model).unwrap();
        let segmenter = radio_transcriber::vad::VadSegmenter::new(
            scorer,
            radio_transcriber::vad::VadConfig::default(),
        )
        .unwrap();
        let transcriber = std::sync::Arc::new(
            radio_transcriber::transcriber::WhisperLocalTranscriber::new(
                radio_transcriber::transcriber::WhisperConfig {
                    model_path: whisper_model,
                    threads: 2,
                    initial_prompt: None,
                },
            )
            .unwrap(),
        );

        let dir = temp_dir("real-e2e");
        let wav = write_synthetic_wav(&dir, "tone.wav", 1_000);
        let ingester = FileAudioIngester::new(FileIngestConfig {
            file_path: wav,
            simulate_realtime: false,
            ..FileIngestConfig::default()
        });
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);

        let stats = run_pipeline(ingester, segmenter, transcriber, shutdown_rx)
            .await
            .unwrap();

        assert!(!stats.stopped_early);
        assert!(stats.chunks_sent > 0);
        assert_eq!(stats.chunks_sent, stats.chunks_consumed);
        assert_eq!(stats.segments_failed, 0);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
