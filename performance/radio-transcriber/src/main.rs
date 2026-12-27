//! radio-transcriber: thin binary entry point for the 3-stage local-file
//! audio ingestion, Silero VAD, and embedded Whisper transcription service.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use radio_transcriber::config::Config;
use radio_transcriber::file_ingest::{FileAudioIngester, FileIngestConfig};
use radio_transcriber::models::ensure_model_file;
use radio_transcriber::pipeline::run_pipeline;
use radio_transcriber::speaker::{OnnxSpeakerEmbedder, SpeakerDiarizer, SpeakerRegistryConfig};
use radio_transcriber::transcriber::{WhisperConfig, WhisperLocalTranscriber};
use radio_transcriber::vad::{SileroVadScorer, VadConfig, VadSegmenter};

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
        speaker_model_path = %cfg.speaker_model_path.display(),
        speaker_similarity_threshold = cfg.speaker_similarity_threshold,
        speaker_min_embed_ms = cfg.speaker_min_embed_ms,
        speaker_max_speakers = cfg.speaker_max_speakers,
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
    ensure_model_file(&cfg.speaker_model_path, cfg.auto_download_models).await?;

    let speaker_embedder = OnnxSpeakerEmbedder::new(&cfg.speaker_model_path)?;
    let speaker_diarizer =
        SpeakerDiarizer::new(speaker_embedder, SpeakerRegistryConfig::from(&cfg));

    let vad_scorer = SileroVadScorer::new(&cfg.vad_model_path)?;
    let segmenter = VadSegmenter::new(vad_scorer, VadConfig::from(&cfg))?;
    let transcriber = Arc::new(WhisperLocalTranscriber::new(WhisperConfig::from(&cfg))?);
    let ingester = FileAudioIngester::new(FileIngestConfig::from(&cfg));

    let shutdown = CancellationToken::new();
    let signal_token = shutdown.clone();
    let signal_handle = tokio::spawn(async move {
        shutdown_signal().await;
        info!("shutdown signal received; stopping transcription pipeline");
        signal_token.cancel();
    });

    let pipeline_result =
        run_pipeline(ingester, segmenter, transcriber, speaker_diarizer, shutdown).await;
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
        speakers_seen = stats.speakers_seen,
        stopped_early = stats.stopped_early,
        "radio-transcriber finished"
    );
    Ok(())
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

    #[tokio::test]
    async fn verify_samples_dir_lists_entries_and_rejects_invalid_paths() {
        let dir = std::env::temp_dir().join(format!(
            "radio-transcriber-samples-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("not-a-dir.txt");
        std::fs::write(dir.join("b.wav"), b"").unwrap();
        std::fs::write(dir.join("a.mp3"), b"").unwrap();
        std::fs::write(&file, b"").unwrap();

        let entries = verify_samples_dir(&dir).await.unwrap();
        assert_eq!(
            entries,
            vec![
                "a.mp3".to_string(),
                "b.wav".to_string(),
                "not-a-dir.txt".to_string()
            ]
        );

        let err = verify_samples_dir(&file).await.unwrap_err();
        assert!(err.to_string().contains("not a directory"));

        let missing = dir.join("missing");
        let err = verify_samples_dir(&missing).await.unwrap_err();
        assert!(err.to_string().contains("not accessible"));

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
