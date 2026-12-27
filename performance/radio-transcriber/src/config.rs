//! Environment-driven configuration for the radio transcriber service.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

/// Error returned when resolving or validating [`Config`] from environment variables.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum ConfigError {
    #[error("unsupported INGEST_MODE '{0}' (supported: file)")]
    UnsupportedIngestMode(String),
    #[error("invalid {key}: {reason}")]
    InvalidEnvVar { key: &'static str, reason: String },
    #[error(
        "invalid SAMPLE_RATE: must be {required}, got {got} \
         (FFmpeg resamples all inputs to 16,000 Hz, the rate required by Silero VAD and Whisper)"
    )]
    UnsupportedSampleRate { got: u32, required: u32 },
    #[error(
        "invalid VAD_MAX_SPEECH_MS: must be greater than VAD_MIN_SPEECH_MS ({max_ms} <= {min_ms})"
    )]
    MaxSpeechNotAboveMin { max_ms: u32, min_ms: u32 },
}

pub const DEFAULT_INGEST_MODE: &str = "file";
pub const DEFAULT_AUDIO_FILE_PATH: &str = "samples/sample_dispatch.mp3";
pub const DEFAULT_SIMULATE_REALTIME: bool = true;
pub const DEFAULT_SAMPLES_DIR: &str = "samples";
pub const DEFAULT_SAMPLE_RATE: u32 = 16_000;
/// The only supported PCM sample rate (Silero VAD and Whisper both expect 16 kHz).
pub const REQUIRED_SAMPLE_RATE: u32 = 16_000;
pub const DEFAULT_CHANNELS: u16 = 1;
pub const DEFAULT_CHUNK_DURATION_MS: u32 = 100;
pub const DEFAULT_MODELS_DIR: &str = "models";
pub const DEFAULT_AUTO_DOWNLOAD_MODELS: bool = true;
pub const DEFAULT_VAD_MODEL_FILE: &str = "silero_vad.onnx";
pub const DEFAULT_WHISPER_MODEL_FILE: &str = "ggml-base.en-q5_1.bin";
pub const DEFAULT_SPEAKER_MODEL_FILE: &str = "speaker_embedding.onnx";
/// Upper bound for the default `WHISPER_THREADS` value.
pub const MAX_DEFAULT_WHISPER_THREADS: u32 = 4;
pub const DEFAULT_VAD_THRESHOLD: f32 = 0.5;
pub const DEFAULT_VAD_PRE_ROLL_MS: u32 = 300;
pub const MAX_VAD_PRE_ROLL_MS: u32 = 2_000;
pub const DEFAULT_VAD_MIN_SPEECH_MS: u32 = 250;
pub const DEFAULT_VAD_SILENCE_MS: u32 = 500;
pub const DEFAULT_VAD_MAX_SPEECH_MS: u32 = 28_000;
/// Upper bound for `VAD_MAX_SPEECH_MS`, keeping segments inside Whisper's 30 s window.
pub const MAX_VAD_MAX_SPEECH_MS: u32 = 29_500;
/// Default cosine similarity threshold for matching an existing speaker embedding.
pub const DEFAULT_SPEAKER_SIMILARITY_THRESHOLD: f32 = 0.70;
/// Default minimum utterance duration (ms) allowed to seed or update a speaker centroid.
pub const DEFAULT_SPEAKER_MIN_EMBED_MS: u32 = 1_000;
/// Default cap on distinct speaker profiles retained in memory.
pub const DEFAULT_SPEAKER_MAX_SPEAKERS: usize = 64;

/// Source from which audio is ingested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestMode {
    /// Pre-recorded local audio file (e.g. `.mp3`, `.wav`, `.m4a`).
    File,
}

impl FromStr for IngestMode {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "file" => Ok(IngestMode::File),
            other => Err(ConfigError::UnsupportedIngestMode(other.to_string())),
        }
    }
}

impl fmt::Display for IngestMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IngestMode::File => f.write_str("file"),
        }
    }
}

/// Runtime configuration resolved from environment variables.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub ingest_mode: IngestMode,
    pub audio_file_path: PathBuf,
    pub simulate_realtime: bool,
    pub samples_dir: PathBuf,
    pub sample_rate: u32,
    pub chunk_duration_ms: u32,
    /// Directory holding model weights.
    pub models_dir: PathBuf,
    /// Fetch missing model weights on startup.
    pub auto_download_models: bool,
    /// Silero VAD ONNX model (defaults to `<MODELS_DIR>/silero_vad.onnx`).
    pub vad_model_path: PathBuf,
    /// Whisper GGML model (defaults to `<MODELS_DIR>/ggml-base.en-q5_1.bin`).
    pub whisper_model_path: PathBuf,
    /// Whisper inference threads (defaults to `min(available_parallelism, 4)`).
    pub whisper_threads: u32,
    /// Optional decoder prompt to bias vocabulary (unit names, codes, streets).
    pub whisper_initial_prompt: Option<String>,
    /// Speech probability threshold in `(0.0, 1.0]`.
    pub vad_threshold: f32,
    /// Audio retained before speech onset, in `0..=2000` ms.
    pub vad_pre_roll_ms: u32,
    /// Minimum speech duration for a segment to be emitted (`> 0`).
    pub vad_min_speech_ms: u32,
    /// Trailing silence that closes a segment (`> 0`).
    pub vad_silence_ms: u32,
    /// Force-split segments longer than this, in `(VAD_MIN_SPEECH_MS..=29500]` ms.
    pub vad_max_speech_ms: u32,
    /// ONNX speaker embedding model (defaults to `<MODELS_DIR>/speaker_embedding.onnx`).
    pub speaker_model_path: PathBuf,
    /// Cosine similarity threshold in `(0.0, 1.0]` for reusing a speaker ID.
    pub speaker_similarity_threshold: f32,
    /// Minimum utterance duration (ms) allowed to seed or update a speaker centroid.
    pub speaker_min_embed_ms: u32,
    /// Maximum number of speaker profiles retained in memory (`> 0`).
    pub speaker_max_speakers: usize,
}

impl Config {
    /// Build a [`Config`] using `lookup` to resolve environment variables.
    ///
    /// Empty values are treated as unset.
    pub fn from_env<F>(lookup: F) -> Result<Self, ConfigError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let get = |key: &str| lookup(key).filter(|v| !v.trim().is_empty());

        let ingest_mode = get("INGEST_MODE")
            .unwrap_or_else(|| DEFAULT_INGEST_MODE.to_string())
            .parse::<IngestMode>()?;

        let audio_file_path = PathBuf::from(
            get("AUDIO_FILE_PATH").unwrap_or_else(|| DEFAULT_AUDIO_FILE_PATH.to_string()),
        );

        let simulate_realtime = match get("SIMULATE_REALTIME") {
            Some(raw) => parse_bool(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                key: "SIMULATE_REALTIME",
                reason,
            })?,
            None => DEFAULT_SIMULATE_REALTIME,
        };

        let samples_dir =
            PathBuf::from(get("SAMPLES_DIR").unwrap_or_else(|| DEFAULT_SAMPLES_DIR.to_string()));

        let sample_rate = match get("SAMPLE_RATE") {
            Some(raw) => parse_positive_u32(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                key: "SAMPLE_RATE",
                reason,
            })?,
            None => DEFAULT_SAMPLE_RATE,
        };
        if sample_rate != REQUIRED_SAMPLE_RATE {
            return Err(ConfigError::UnsupportedSampleRate {
                got: sample_rate,
                required: REQUIRED_SAMPLE_RATE,
            });
        }

        let chunk_duration_ms = match get("CHUNK_DURATION_MS") {
            Some(raw) => parse_positive_u32(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                key: "CHUNK_DURATION_MS",
                reason,
            })?,
            None => DEFAULT_CHUNK_DURATION_MS,
        };

        let models_dir =
            PathBuf::from(get("MODELS_DIR").unwrap_or_else(|| DEFAULT_MODELS_DIR.to_string()));

        let auto_download_models = match get("AUTO_DOWNLOAD_MODELS") {
            Some(raw) => parse_bool(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                key: "AUTO_DOWNLOAD_MODELS",
                reason,
            })?,
            None => DEFAULT_AUTO_DOWNLOAD_MODELS,
        };

        let vad_model_path = get("VAD_MODEL_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| models_dir.join(DEFAULT_VAD_MODEL_FILE));

        let whisper_model_path = get("WHISPER_MODEL_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| models_dir.join(DEFAULT_WHISPER_MODEL_FILE));

        let whisper_threads = match get("WHISPER_THREADS") {
            Some(raw) => parse_positive_u32(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                key: "WHISPER_THREADS",
                reason,
            })?,
            None => default_whisper_threads(),
        };

        let whisper_initial_prompt = get("WHISPER_INITIAL_PROMPT");

        let vad_threshold = match get("VAD_THRESHOLD") {
            Some(raw) => {
                parse_vad_threshold(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                    key: "VAD_THRESHOLD",
                    reason,
                })?
            }
            None => DEFAULT_VAD_THRESHOLD,
        };

        let vad_pre_roll_ms = match get("VAD_PRE_ROLL_MS") {
            Some(raw) => parse_u32_at_most(&raw, MAX_VAD_PRE_ROLL_MS).map_err(|reason| {
                ConfigError::InvalidEnvVar {
                    key: "VAD_PRE_ROLL_MS",
                    reason,
                }
            })?,
            None => DEFAULT_VAD_PRE_ROLL_MS,
        };

        let vad_min_speech_ms = match get("VAD_MIN_SPEECH_MS") {
            Some(raw) => parse_positive_u32(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                key: "VAD_MIN_SPEECH_MS",
                reason,
            })?,
            None => DEFAULT_VAD_MIN_SPEECH_MS,
        };

        let vad_silence_ms = match get("VAD_SILENCE_MS") {
            Some(raw) => parse_positive_u32(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                key: "VAD_SILENCE_MS",
                reason,
            })?,
            None => DEFAULT_VAD_SILENCE_MS,
        };

        let vad_max_speech_ms = match get("VAD_MAX_SPEECH_MS") {
            Some(raw) => parse_positive_u32(&raw)
                .and_then(|v| {
                    if v > MAX_VAD_MAX_SPEECH_MS {
                        Err(format!(
                            "expected a value <= {MAX_VAD_MAX_SPEECH_MS}, got {v}"
                        ))
                    } else {
                        Ok(v)
                    }
                })
                .map_err(|reason| ConfigError::InvalidEnvVar {
                    key: "VAD_MAX_SPEECH_MS",
                    reason,
                })?,
            None => DEFAULT_VAD_MAX_SPEECH_MS,
        };
        if vad_max_speech_ms <= vad_min_speech_ms {
            return Err(ConfigError::MaxSpeechNotAboveMin {
                max_ms: vad_max_speech_ms,
                min_ms: vad_min_speech_ms,
            });
        }

        let speaker_model_path = get("SPEAKER_MODEL_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|| models_dir.join(DEFAULT_SPEAKER_MODEL_FILE));

        let speaker_similarity_threshold = match get("SPEAKER_SIMILARITY_THRESHOLD") {
            Some(raw) => {
                parse_vad_threshold(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                    key: "SPEAKER_SIMILARITY_THRESHOLD",
                    reason,
                })?
            }
            None => DEFAULT_SPEAKER_SIMILARITY_THRESHOLD,
        };

        let speaker_min_embed_ms = match get("SPEAKER_MIN_EMBED_MS") {
            Some(raw) => parse_positive_u32(&raw).map_err(|reason| ConfigError::InvalidEnvVar {
                key: "SPEAKER_MIN_EMBED_MS",
                reason,
            })?,
            None => DEFAULT_SPEAKER_MIN_EMBED_MS,
        };

        let speaker_max_speakers = match get("SPEAKER_MAX_SPEAKERS") {
            Some(raw) => parse_positive_u32(&raw)
                .map(|v| v as usize)
                .map_err(|reason| ConfigError::InvalidEnvVar {
                    key: "SPEAKER_MAX_SPEAKERS",
                    reason,
                })?,
            None => DEFAULT_SPEAKER_MAX_SPEAKERS,
        };

        Ok(Config {
            ingest_mode,
            audio_file_path,
            simulate_realtime,
            samples_dir,
            sample_rate,
            chunk_duration_ms,
            models_dir,
            auto_download_models,
            vad_model_path,
            whisper_model_path,
            whisper_threads,
            whisper_initial_prompt,
            vad_threshold,
            vad_pre_roll_ms,
            vad_min_speech_ms,
            vad_silence_ms,
            vad_max_speech_ms,
            speaker_model_path,
            speaker_similarity_threshold,
            speaker_min_embed_ms,
            speaker_max_speakers,
        })
    }
}

fn default_whisper_threads() -> u32 {
    std::thread::available_parallelism()
        .map(|n| u32::try_from(n.get()).unwrap_or(u32::MAX))
        .unwrap_or(1)
        .min(MAX_DEFAULT_WHISPER_THREADS)
}

fn parse_bool(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!(
            "expected a boolean (true/false/1/0/yes/no), got '{other}'"
        )),
    }
}

fn parse_vad_threshold(raw: &str) -> Result<f32, String> {
    let parsed = raw
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("expected a number, got '{raw}'"))?;
    if !(parsed > 0.0 && parsed <= 1.0) {
        return Err(format!("expected a value in (0.0, 1.0], got {parsed}"));
    }
    Ok(parsed)
}

fn parse_u32_at_most(raw: &str, max: u32) -> Result<u32, String> {
    let parsed = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("expected a non-negative integer, got '{raw}'"))?;
    if parsed > max {
        return Err(format!("expected a value in 0..={max}, got {parsed}"));
    }
    Ok(parsed)
}

fn parse_positive_u32(raw: &str) -> Result<u32, String> {
    let parsed = raw
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("expected a positive integer, got '{raw}'"))?;
    if parsed == 0 {
        return Err("expected a value greater than 0, got 0".to_string());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn defaults_and_empty_fallbacks() {
        let cfg = Config::from_env(env(&[])).unwrap();
        assert_eq!(cfg.ingest_mode, IngestMode::File);
        assert_eq!(cfg.audio_file_path, PathBuf::from(DEFAULT_AUDIO_FILE_PATH));
        assert!(cfg.simulate_realtime);
        assert_eq!(cfg.samples_dir, PathBuf::from(DEFAULT_SAMPLES_DIR));
        assert_eq!(cfg.sample_rate, 16_000);
        assert_eq!(cfg.chunk_duration_ms, 100);
        assert_eq!(cfg.models_dir, PathBuf::from("models"));
        assert!(cfg.auto_download_models);
        assert_eq!(cfg.vad_model_path, PathBuf::from("models/silero_vad.onnx"));
        assert_eq!(
            cfg.whisper_model_path,
            PathBuf::from("models/ggml-base.en-q5_1.bin")
        );
        assert!((1..=4).contains(&cfg.whisper_threads));
        assert_eq!(cfg.whisper_initial_prompt, None);
        assert_eq!(cfg.vad_threshold, 0.5);
        assert_eq!(cfg.vad_pre_roll_ms, 300);
        assert_eq!(cfg.vad_min_speech_ms, 250);
        assert_eq!(cfg.vad_silence_ms, 500);
        assert_eq!(cfg.vad_max_speech_ms, 28_000);
        assert_eq!(
            cfg.speaker_model_path,
            PathBuf::from("models/speaker_embedding.onnx")
        );
        assert_eq!(
            cfg.speaker_similarity_threshold,
            DEFAULT_SPEAKER_SIMILARITY_THRESHOLD
        );
        assert_eq!(cfg.speaker_min_embed_ms, DEFAULT_SPEAKER_MIN_EMBED_MS);
        assert_eq!(cfg.speaker_max_speakers, DEFAULT_SPEAKER_MAX_SPEAKERS);

        let with_blanks = Config::from_env(env(&[
            ("INGEST_MODE", ""),
            ("AUDIO_FILE_PATH", "  "),
            ("SAMPLE_RATE", ""),
            ("CHUNK_DURATION_MS", "  "),
            ("WHISPER_INITIAL_PROMPT", "   "),
        ]))
        .unwrap();
        assert_eq!(with_blanks, cfg);
    }

    #[test]
    fn valid_overrides_and_boundaries() {
        let derived = Config::from_env(env(&[("MODELS_DIR", "/app/models")])).unwrap();
        assert_eq!(derived.models_dir, PathBuf::from("/app/models"));
        assert_eq!(
            derived.vad_model_path,
            PathBuf::from("/app/models/silero_vad.onnx")
        );
        assert_eq!(
            derived.whisper_model_path,
            PathBuf::from("/app/models/ggml-base.en-q5_1.bin")
        );
        assert_eq!(
            derived.speaker_model_path,
            PathBuf::from("/app/models/speaker_embedding.onnx")
        );

        let cfg = Config::from_env(env(&[
            ("INGEST_MODE", "FILE"),
            ("AUDIO_FILE_PATH", "samples/other.wav"),
            ("SIMULATE_REALTIME", "false"),
            ("SAMPLES_DIR", "/app/samples"),
            ("SAMPLE_RATE", "16000"),
            ("CHUNK_DURATION_MS", "250"),
            ("MODELS_DIR", "/app/models"),
            ("AUTO_DOWNLOAD_MODELS", "false"),
            ("VAD_MODEL_PATH", "/opt/vad.onnx"),
            ("WHISPER_MODEL_PATH", "/opt/ggml-small.en.bin"),
            ("WHISPER_THREADS", "8"),
            ("WHISPER_INITIAL_PROMPT", "Engine 5, Medic 12"),
            ("VAD_THRESHOLD", "1.0"),
            ("VAD_PRE_ROLL_MS", "2000"),
            ("VAD_MIN_SPEECH_MS", "100"),
            ("VAD_SILENCE_MS", "800"),
            ("VAD_MAX_SPEECH_MS", "29500"),
            ("SPEAKER_MODEL_PATH", "/opt/speaker.onnx"),
            ("SPEAKER_SIMILARITY_THRESHOLD", "0.82"),
            ("SPEAKER_MIN_EMBED_MS", "1500"),
            ("SPEAKER_MAX_SPEAKERS", "12"),
        ]))
        .unwrap();
        assert_eq!(cfg.ingest_mode, IngestMode::File);
        assert_eq!(cfg.audio_file_path, PathBuf::from("samples/other.wav"));
        assert!(!cfg.simulate_realtime);
        assert_eq!(cfg.samples_dir, PathBuf::from("/app/samples"));
        assert_eq!(cfg.sample_rate, 16_000);
        assert_eq!(cfg.chunk_duration_ms, 250);
        assert!(!cfg.auto_download_models);
        assert_eq!(cfg.vad_model_path, PathBuf::from("/opt/vad.onnx"));
        assert_eq!(
            cfg.whisper_model_path,
            PathBuf::from("/opt/ggml-small.en.bin")
        );
        assert_eq!(cfg.whisper_threads, 8);
        assert_eq!(
            cfg.whisper_initial_prompt.as_deref(),
            Some("Engine 5, Medic 12")
        );
        assert_eq!(cfg.vad_threshold, 1.0);
        assert_eq!(cfg.vad_pre_roll_ms, 2_000);
        assert_eq!(cfg.vad_min_speech_ms, 100);
        assert_eq!(cfg.vad_silence_ms, 800);
        assert_eq!(cfg.vad_max_speech_ms, 29_500);
        assert_eq!(cfg.speaker_model_path, PathBuf::from("/opt/speaker.onnx"));
        assert_eq!(cfg.speaker_similarity_threshold, 0.82);
        assert_eq!(cfg.speaker_min_embed_ms, 1_500);
        assert_eq!(cfg.speaker_max_speakers, 12);

        let zero_preroll = Config::from_env(env(&[("VAD_PRE_ROLL_MS", "0")])).unwrap();
        assert_eq!(zero_preroll.vad_pre_roll_ms, 0);

        for (raw, expected) in [
            ("true", true),
            ("1", true),
            ("YES", true),
            ("on", true),
            ("false", false),
            ("0", false),
            ("No", false),
            ("off", false),
        ] {
            let bool_cfg = Config::from_env(env(&[("SIMULATE_REALTIME", raw)])).unwrap();
            assert_eq!(bool_cfg.simulate_realtime, expected, "input {raw}");
        }
    }

    #[test]
    fn rejects_invalid_env_values() {
        assert!(matches!(
            Config::from_env(env(&[("INGEST_MODE", "stream")])),
            Err(ConfigError::UnsupportedIngestMode(_))
        ));

        for bad_rate in ["8000", "44100", "48000"] {
            assert!(
                matches!(
                    Config::from_env(env(&[("SAMPLE_RATE", bad_rate)])),
                    Err(ConfigError::UnsupportedSampleRate {
                        required: 16_000,
                        ..
                    })
                ),
                "SAMPLE_RATE={bad_rate}"
            );
        }

        for (min, max) in [("1000", "1000"), ("1000", "999")] {
            assert!(
                matches!(
                    Config::from_env(env(&[
                        ("VAD_MIN_SPEECH_MS", min),
                        ("VAD_MAX_SPEECH_MS", max)
                    ])),
                    Err(ConfigError::MaxSpeechNotAboveMin { .. })
                ),
                "min={min} max={max}"
            );
        }

        for (expected_key, bad) in [
            ("SIMULATE_REALTIME", "maybe"),
            ("AUTO_DOWNLOAD_MODELS", "sometimes"),
            ("SAMPLE_RATE", "0"),
            ("SAMPLE_RATE", "-16000"),
            ("SAMPLE_RATE", "fast"),
            ("CHUNK_DURATION_MS", "0"),
            ("CHUNK_DURATION_MS", "-50"),
            ("CHUNK_DURATION_MS", "abc"),
            ("WHISPER_THREADS", "0"),
            ("WHISPER_THREADS", "-2"),
            ("WHISPER_THREADS", "many"),
            ("VAD_THRESHOLD", "0"),
            ("VAD_THRESHOLD", "0.0"),
            ("VAD_THRESHOLD", "-0.2"),
            ("VAD_THRESHOLD", "1.01"),
            ("VAD_THRESHOLD", "NaN"),
            ("VAD_THRESHOLD", "high"),
            ("VAD_PRE_ROLL_MS", "2001"),
            ("VAD_PRE_ROLL_MS", "-1"),
            ("VAD_MIN_SPEECH_MS", "0"),
            ("VAD_MIN_SPEECH_MS", "short"),
            ("VAD_SILENCE_MS", "0"),
            ("VAD_SILENCE_MS", "-500"),
            ("VAD_MAX_SPEECH_MS", "0"),
            ("VAD_MAX_SPEECH_MS", "-1"),
            ("VAD_MAX_SPEECH_MS", "long"),
            ("VAD_MAX_SPEECH_MS", "29501"),
            ("SPEAKER_SIMILARITY_THRESHOLD", "0"),
            ("SPEAKER_SIMILARITY_THRESHOLD", "1.1"),
            ("SPEAKER_MIN_EMBED_MS", "0"),
            ("SPEAKER_MAX_SPEAKERS", "0"),
        ] {
            let err = Config::from_env(env(&[(expected_key, bad)])).unwrap_err();
            assert!(
                matches!(err, ConfigError::InvalidEnvVar { key, .. } if key == expected_key),
                "{expected_key}={bad}: {err}"
            );
        }
    }
}
