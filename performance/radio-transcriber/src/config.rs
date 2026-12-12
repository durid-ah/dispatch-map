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
    fn defaults_when_unset() {
        let cfg = Config::from_env(env(&[])).unwrap();
        assert_eq!(cfg.ingest_mode, IngestMode::File);
        assert_eq!(cfg.audio_file_path, PathBuf::from(DEFAULT_AUDIO_FILE_PATH));
        assert!(cfg.simulate_realtime);
        assert_eq!(cfg.samples_dir, PathBuf::from(DEFAULT_SAMPLES_DIR));
        assert_eq!(cfg.sample_rate, DEFAULT_SAMPLE_RATE);
        assert_eq!(cfg.chunk_duration_ms, DEFAULT_CHUNK_DURATION_MS);
    }

    #[test]
    fn empty_values_fall_back_to_defaults() {
        let cfg = Config::from_env(env(&[
            ("INGEST_MODE", ""),
            ("AUDIO_FILE_PATH", "  "),
            ("SAMPLE_RATE", ""),
            ("CHUNK_DURATION_MS", "  "),
        ]))
        .unwrap();
        assert_eq!(cfg.ingest_mode, IngestMode::File);
        assert_eq!(cfg.audio_file_path, PathBuf::from(DEFAULT_AUDIO_FILE_PATH));
        assert_eq!(cfg.sample_rate, DEFAULT_SAMPLE_RATE);
        assert_eq!(cfg.chunk_duration_ms, DEFAULT_CHUNK_DURATION_MS);
    }

    #[test]
    fn overrides_are_applied() {
        let cfg = Config::from_env(env(&[
            ("INGEST_MODE", "FILE"),
            ("AUDIO_FILE_PATH", "samples/other.wav"),
            ("SIMULATE_REALTIME", "false"),
            ("SAMPLES_DIR", "/app/samples"),
            ("SAMPLE_RATE", "16000"),
            ("CHUNK_DURATION_MS", "250"),
        ]))
        .unwrap();
        assert_eq!(cfg.ingest_mode, IngestMode::File);
        assert_eq!(cfg.audio_file_path, PathBuf::from("samples/other.wav"));
        assert!(!cfg.simulate_realtime);
        assert_eq!(cfg.samples_dir, PathBuf::from("/app/samples"));
        assert_eq!(cfg.sample_rate, 16_000);
        assert_eq!(cfg.chunk_duration_ms, 250);
    }

    #[test]
    fn rejects_sample_rate_other_than_16khz() {
        for bad in ["8000", "44100", "48000"] {
            let err = Config::from_env(env(&[("SAMPLE_RATE", bad)])).unwrap_err();
            let msg = format!("{err:#}");
            assert!(msg.contains("SAMPLE_RATE"), "input {bad}: {msg}");
            assert!(msg.contains("16000"), "input {bad}: {msg}");
        }
    }

    #[test]
    fn model_paths_default_under_models_dir() {
        let cfg = Config::from_env(env(&[])).unwrap();
        assert_eq!(cfg.models_dir, PathBuf::from("models"));
        assert!(cfg.auto_download_models);
        assert_eq!(cfg.vad_model_path, PathBuf::from("models/silero_vad.onnx"));
        assert_eq!(
            cfg.whisper_model_path,
            PathBuf::from("models/ggml-base.en-q5_1.bin")
        );
    }

    #[test]
    fn model_paths_follow_overridden_models_dir() {
        let cfg = Config::from_env(env(&[("MODELS_DIR", "/app/models")])).unwrap();
        assert_eq!(cfg.models_dir, PathBuf::from("/app/models"));
        assert_eq!(
            cfg.vad_model_path,
            PathBuf::from("/app/models/silero_vad.onnx")
        );
        assert_eq!(
            cfg.whisper_model_path,
            PathBuf::from("/app/models/ggml-base.en-q5_1.bin")
        );
    }

    #[test]
    fn model_settings_overrides_are_applied() {
        let cfg = Config::from_env(env(&[
            ("MODELS_DIR", "/app/models"),
            ("AUTO_DOWNLOAD_MODELS", "false"),
            ("VAD_MODEL_PATH", "/opt/vad.onnx"),
            ("WHISPER_MODEL_PATH", "/opt/ggml-small.en.bin"),
        ]))
        .unwrap();
        assert!(!cfg.auto_download_models);
        assert_eq!(cfg.vad_model_path, PathBuf::from("/opt/vad.onnx"));
        assert_eq!(
            cfg.whisper_model_path,
            PathBuf::from("/opt/ggml-small.en.bin")
        );
    }

    #[test]
    fn rejects_invalid_auto_download_models() {
        let err = Config::from_env(env(&[("AUTO_DOWNLOAD_MODELS", "sometimes")])).unwrap_err();
        assert!(format!("{err:#}").contains("AUTO_DOWNLOAD_MODELS"));
    }

    #[test]
    fn whisper_defaults() {
        let cfg = Config::from_env(env(&[])).unwrap();
        assert!(
            (1..=4).contains(&cfg.whisper_threads),
            "default WHISPER_THREADS should be capped to 1..=4, got {}",
            cfg.whisper_threads
        );
        assert_eq!(cfg.whisper_initial_prompt, None);
    }

    #[test]
    fn whisper_overrides_are_applied() {
        let cfg = Config::from_env(env(&[
            ("WHISPER_THREADS", "8"),
            (
                "WHISPER_INITIAL_PROMPT",
                "Engine 5, Medic 12, respond code 3.",
            ),
        ]))
        .unwrap();
        assert_eq!(cfg.whisper_threads, 8);
        assert_eq!(
            cfg.whisper_initial_prompt.as_deref(),
            Some("Engine 5, Medic 12, respond code 3.")
        );
    }

    #[test]
    fn rejects_invalid_whisper_threads() {
        for bad in ["0", "-2", "many"] {
            let err = Config::from_env(env(&[("WHISPER_THREADS", bad)])).unwrap_err();
            assert!(
                format!("{err:#}").contains("WHISPER_THREADS"),
                "input {bad}"
            );
        }
    }

    #[test]
    fn vad_threshold_defaults_to_half() {
        let cfg = Config::from_env(env(&[])).unwrap();
        assert_eq!(cfg.vad_threshold, 0.5);
    }

    #[test]
    fn vad_threshold_accepts_upper_bound() {
        let cfg = Config::from_env(env(&[("VAD_THRESHOLD", "1.0")])).unwrap();
        assert_eq!(cfg.vad_threshold, 1.0);
    }

    #[test]
    fn rejects_vad_threshold_outside_unit_interval() {
        for bad in ["0", "0.0", "-0.2", "1.01", "NaN", "high"] {
            let err = Config::from_env(env(&[("VAD_THRESHOLD", bad)])).unwrap_err();
            assert!(format!("{err:#}").contains("VAD_THRESHOLD"), "input {bad}");
        }
    }

    #[test]
    fn vad_timing_defaults() {
        let cfg = Config::from_env(env(&[])).unwrap();
        assert_eq!(cfg.vad_pre_roll_ms, 300);
        assert_eq!(cfg.vad_min_speech_ms, 250);
        assert_eq!(cfg.vad_silence_ms, 500);
    }

    #[test]
    fn vad_timing_overrides_are_applied() {
        let cfg = Config::from_env(env(&[
            ("VAD_PRE_ROLL_MS", "0"),
            ("VAD_MIN_SPEECH_MS", "100"),
            ("VAD_SILENCE_MS", "800"),
        ]))
        .unwrap();
        assert_eq!(cfg.vad_pre_roll_ms, 0);
        assert_eq!(cfg.vad_min_speech_ms, 100);
        assert_eq!(cfg.vad_silence_ms, 800);

        let cfg = Config::from_env(env(&[("VAD_PRE_ROLL_MS", "2000")])).unwrap();
        assert_eq!(cfg.vad_pre_roll_ms, 2_000);
    }

    #[test]
    fn rejects_invalid_vad_timing() {
        for (key, bad) in [
            ("VAD_PRE_ROLL_MS", "2001"),
            ("VAD_PRE_ROLL_MS", "-1"),
            ("VAD_MIN_SPEECH_MS", "0"),
            ("VAD_MIN_SPEECH_MS", "short"),
            ("VAD_SILENCE_MS", "0"),
            ("VAD_SILENCE_MS", "-500"),
        ] {
            let err = Config::from_env(env(&[(key, bad)])).unwrap_err();
            assert!(format!("{err:#}").contains(key), "{key}={bad}");
        }
    }

    #[test]
    fn vad_max_speech_defaults_to_28s() {
        let cfg = Config::from_env(env(&[])).unwrap();
        assert_eq!(cfg.vad_max_speech_ms, 28_000);
    }

    #[test]
    fn vad_max_speech_accepts_upper_bound() {
        let cfg = Config::from_env(env(&[("VAD_MAX_SPEECH_MS", "29500")])).unwrap();
        assert_eq!(cfg.vad_max_speech_ms, 29_500);
    }

    #[test]
    fn rejects_vad_max_speech_above_whisper_window() {
        let err = Config::from_env(env(&[("VAD_MAX_SPEECH_MS", "29501")])).unwrap_err();
        assert!(format!("{err:#}").contains("VAD_MAX_SPEECH_MS"));
    }

    #[test]
    fn rejects_vad_max_speech_not_above_min_speech() {
        for (min, max) in [("1000", "1000"), ("1000", "999")] {
            let err = Config::from_env(env(&[
                ("VAD_MIN_SPEECH_MS", min),
                ("VAD_MAX_SPEECH_MS", max),
            ]))
            .unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.contains("VAD_MAX_SPEECH_MS"),
                "min={min} max={max}: {msg}"
            );
            assert!(
                msg.contains("VAD_MIN_SPEECH_MS"),
                "min={min} max={max}: {msg}"
            );
        }
    }

    #[test]
    fn rejects_unparseable_vad_max_speech() {
        for bad in ["0", "-1", "long"] {
            let err = Config::from_env(env(&[("VAD_MAX_SPEECH_MS", bad)])).unwrap_err();
            assert!(
                format!("{err:#}").contains("VAD_MAX_SPEECH_MS"),
                "input {bad}"
            );
        }
    }

    #[test]
    fn parses_boolean_variants() {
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
            assert_eq!(parse_bool(raw).unwrap(), expected, "input {raw}");
        }
    }

    #[test]
    fn rejects_invalid_boolean() {
        let err = Config::from_env(env(&[("SIMULATE_REALTIME", "maybe")])).unwrap_err();
        assert!(format!("{err:#}").contains("SIMULATE_REALTIME"));
    }

    #[test]
    fn rejects_unsupported_ingest_mode() {
        let err = Config::from_env(env(&[("INGEST_MODE", "stream")])).unwrap_err();
        assert!(err.to_string().contains("unsupported INGEST_MODE"));
    }

    #[test]
    fn rejects_invalid_sample_rate() {
        for bad in ["0", "-16000", "fast"] {
            let err = Config::from_env(env(&[("SAMPLE_RATE", bad)])).unwrap_err();
            assert!(format!("{err:#}").contains("SAMPLE_RATE"), "input {bad}");
        }
    }

    #[test]
    fn rejects_invalid_chunk_duration() {
        for bad in ["0", "-50", "abc"] {
            let err = Config::from_env(env(&[("CHUNK_DURATION_MS", bad)])).unwrap_err();
            assert!(
                format!("{err:#}").contains("CHUNK_DURATION_MS"),
                "input {bad}"
            );
        }
    }
}
