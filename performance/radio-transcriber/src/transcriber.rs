//! Speech-to-text transcription of speech segments.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};
use std::time::Instant;

use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

use crate::config::Config;
use crate::types::{SpeechSegment, TranscribeError, Transcriber, TranscriptOutput};

const KNOWN_ARTIFACT_TAGS: &[&str] = &[
    "[blank_audio]",
    "[music]",
    "[silence]",
    "[noise]",
    "[static]",
    "[sound]",
    "[tone]",
    "(static)",
    "(inaudible)",
    "(music)",
    "(silence)",
    "(noise)",
    "(beeping)",
    "(clicking)",
    "(radio static)",
];

/// Normalize whitespace and strip Whisper non-speech artifacts (e.g. `[BLANK_AUDIO]`,
/// `(static)`, pure `[...]`/`(...)` tags, or bare punctuation), returning an empty
/// string when no spoken content remains.
pub fn sanitize_transcript(raw: &str) -> String {
    let mut cleaned = strip_known_artifact_tags(raw);
    cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() || is_only_bracketed_tags(&cleaned) {
        return String::new();
    }
    if !cleaned.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    cleaned
}

fn strip_known_artifact_tags(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let mut out = String::with_capacity(raw.len());
    let mut idx = 0;

    while idx < raw.len() {
        let rest_lower = &lower[idx..];
        if let Some(tag) = KNOWN_ARTIFACT_TAGS
            .iter()
            .find(|&&tag| rest_lower.starts_with(tag))
        {
            out.push(' ');
            idx += tag.len();
            continue;
        }
        let ch = raw[idx..]
            .chars()
            .next()
            .expect("idx is on a char boundary");
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

fn is_only_bracketed_tags(s: &str) -> bool {
    let mut chars = s.chars().peekable();
    let mut saw_tag = false;

    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() || ch.is_ascii_punctuation() && ch != '[' && ch != '(' {
            chars.next();
            continue;
        }
        let close = match ch {
            '[' => ']',
            '(' => ')',
            _ => return false,
        };
        chars.next();
        let mut closed = false;
        for inner in chars.by_ref() {
            if inner == close {
                closed = true;
                saw_tag = true;
                break;
            }
        }
        if !closed {
            return false;
        }
    }

    saw_tag
}

/// Compute mean token probability over finite values, clamped to `[0.0, 1.0]`.
pub fn average_token_probability(probs: &[f32]) -> f32 {
    let mut sum = 0.0_f64;
    let mut count = 0_usize;
    for &p in probs {
        if p.is_finite() {
            sum += p as f64;
            count += 1;
        }
    }
    if count == 0 {
        return 0.0;
    }
    ((sum / count as f64) as f32).clamp(0.0, 1.0)
}

/// Deterministic test doubles for [`Transcriber`], gated behind `test` or `test-util`.
#[cfg(any(test, feature = "test-util"))]
pub mod mock {
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;
    use std::time::Duration;

    use crate::types::{SpeechSegment, TranscribeError, Transcriber, TranscriptOutput};

    /// Scripted outcome returned by [`MockTranscriber`].
    #[derive(Debug, Clone, PartialEq)]
    pub enum MockResponse {
        Ok(TranscriptOutput),
        Err(String),
    }

    struct MockState {
        responses: VecDeque<MockResponse>,
        recorded_indices: Vec<u64>,
    }

    /// Deterministic [`Transcriber`] test double with scripted responses, optional
    /// async latency, and per-segment failure injection.
    pub struct MockTranscriber {
        state: Mutex<MockState>,
        delay: Duration,
        failures_by_segment: HashMap<u64, String>,
        default_text: String,
    }

    impl MockTranscriber {
        /// Create a [`MockTranscriber`] returning `responses` in FIFO order.
        pub fn new(responses: Vec<MockResponse>) -> Self {
            Self {
                state: Mutex::new(MockState {
                    responses: VecDeque::from(responses),
                    recorded_indices: Vec::new(),
                }),
                delay: Duration::ZERO,
                failures_by_segment: HashMap::new(),
                default_text: String::new(),
            }
        }

        /// Add an artificial async delay before each transcription completes.
        pub fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = delay;
            self
        }

        /// Inject an error whenever `segment.segment_index == segment_index`.
        pub fn fail_on_segment(mut self, segment_index: u64, message: impl Into<String>) -> Self {
            self.failures_by_segment
                .insert(segment_index, message.into());
            self
        }

        /// Fallback transcript text emitted once scripted responses are exhausted.
        pub fn with_default_text(mut self, text: impl Into<String>) -> Self {
            self.default_text = text.into();
            self
        }

        /// Segment indices observed so far, in invocation order.
        pub fn recorded_segment_indices(&self) -> Vec<u64> {
            self.state
                .lock()
                .expect("MockTranscriber state mutex poisoned")
                .recorded_indices
                .clone()
        }

        /// Total number of `transcribe` invocations recorded.
        pub fn call_count(&self) -> usize {
            self.state
                .lock()
                .expect("MockTranscriber state mutex poisoned")
                .recorded_indices
                .len()
        }
    }

    impl Transcriber for MockTranscriber {
        async fn transcribe(
            &self,
            segment: &SpeechSegment,
        ) -> Result<TranscriptOutput, TranscribeError> {
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }

            let scripted = {
                let mut state = self
                    .state
                    .lock()
                    .expect("MockTranscriber state mutex poisoned");
                state.recorded_indices.push(segment.segment_index);
                state.responses.pop_front()
            };

            if let Some(err_msg) = self.failures_by_segment.get(&segment.segment_index) {
                return Err(TranscribeError::Inference(err_msg.clone()));
            }

            match scripted {
                Some(MockResponse::Ok(output)) => Ok(output),
                Some(MockResponse::Err(err_msg)) => Err(TranscribeError::Inference(err_msg)),
                None => Ok(TranscriptOutput {
                    text: self.default_text.clone(),
                    avg_prob: if self.default_text.is_empty() {
                        0.0
                    } else {
                        1.0
                    },
                    inference_ms: self.delay.as_millis() as u64,
                }),
            }
        }
    }
}

/// Configuration for [`WhisperLocalTranscriber`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperConfig {
    pub model_path: PathBuf,
    pub threads: u32,
    pub initial_prompt: Option<String>,
}

impl From<&Config> for WhisperConfig {
    fn from(cfg: &Config) -> Self {
        Self {
            model_path: cfg.whisper_model_path.clone(),
            threads: cfg.whisper_threads,
            initial_prompt: cfg.whisper_initial_prompt.clone(),
        }
    }
}

static WHISPER_LOGGING_ONCE: Once = Once::new();

/// Embedded local speech-to-text backend backed by `whisper-rs` (`whisper.cpp`).
pub struct WhisperLocalTranscriber {
    ctx: Arc<WhisperContext>,
    state: Arc<Mutex<WhisperState>>,
    threads: i32,
    initial_prompt: Option<String>,
}

impl WhisperLocalTranscriber {
    /// Load the GGML Whisper model from `config.model_path` and allocate a reusable state.
    pub fn new(config: WhisperConfig) -> Result<Self, TranscribeError> {
        if config.threads == 0 {
            return Err(TranscribeError::InvalidConfig(
                "invalid Whisper threads: must be > 0".to_string(),
            ));
        }
        let threads = i32::try_from(config.threads).map_err(|_| {
            TranscribeError::InvalidConfig("WHISPER_THREADS exceeds i32::MAX".to_string())
        })?;

        WHISPER_LOGGING_ONCE.call_once(whisper_rs::install_logging_hooks);

        let mut ctx_params = WhisperContextParameters::new();
        ctx_params.use_gpu(cfg!(any(feature = "metal", feature = "cuda")));

        let ctx = WhisperContext::new_with_params(&config.model_path, ctx_params).map_err(|e| {
            TranscribeError::ModelLoad {
                path: config.model_path.clone(),
                reason: e.to_string(),
            }
        })?;
        let state = ctx
            .create_state()
            .map_err(|e| TranscribeError::StateInit(e.to_string()))?;

        Ok(Self {
            ctx: Arc::new(ctx),
            state: Arc::new(Mutex::new(state)),
            threads,
            initial_prompt: config.initial_prompt,
        })
    }
}

impl Transcriber for WhisperLocalTranscriber {
    async fn transcribe(
        &self,
        segment: &SpeechSegment,
    ) -> Result<TranscriptOutput, TranscribeError> {
        if segment.samples_f32.is_empty() {
            return Ok(TranscriptOutput {
                text: String::new(),
                avg_prob: 0.0,
                inference_ms: 0,
            });
        }

        let ctx = Arc::clone(&self.ctx);
        let state_mutex = Arc::clone(&self.state);
        let samples = segment.samples_f32.clone();
        let threads = self.threads;
        let initial_prompt = self.initial_prompt.clone();

        tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            let mut state = state_mutex.lock().map_err(|_| {
                TranscribeError::Inference("Whisper state mutex poisoned".to_string())
            })?;

            let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            params.set_n_threads(threads);
            params.set_language(Some("en"));
            params.set_translate(false);
            params.set_no_context(true);
            params.set_temperature(0.0);
            params.set_suppress_blank(true);
            params.set_no_speech_thold(0.6);
            params.set_print_special(false);
            params.set_print_progress(false);
            params.set_print_realtime(false);
            params.set_print_timestamps(false);
            if let Some(prompt) = initial_prompt.as_deref() {
                params.set_initial_prompt(prompt);
            }

            state
                .full(params, &samples)
                .map_err(|e| TranscribeError::Inference(e.to_string()))?;

            let eot_id = ctx.token_eot();
            let mut raw_text = String::new();
            let mut token_probs = Vec::new();

            for seg in state.as_iter() {
                let text = seg.to_str_lossy().map_err(|e| {
                    TranscribeError::Inference(format!(
                        "failed to read decoded Whisper segment text: {e}"
                    ))
                })?;
                if !raw_text.is_empty() && !text.is_empty() {
                    raw_text.push(' ');
                }
                raw_text.push_str(&text);

                for token_idx in 0..seg.n_tokens() {
                    if let Some(token) = seg.get_token(token_idx) {
                        if token.token_id() < eot_id {
                            token_probs.push(token.token_probability());
                        }
                    }
                }
            }

            let text = sanitize_transcript(&raw_text);
            let avg_prob = if text.is_empty() {
                0.0
            } else {
                average_token_probability(&token_probs)
            };
            let inference_ms = started.elapsed().as_millis() as u64;

            Ok(TranscriptOutput {
                text,
                avg_prob,
                inference_ms,
            })
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::mock::{MockResponse, MockTranscriber};
    use super::*;

    #[test]
    fn sanitize_transcript_filters_artifacts_and_preserves_dispatch_speech() {
        for artifact in [
            "",
            "   \t\n  ",
            "...",
            "- --",
            "[BLANK_AUDIO]",
            "  [blank_audio]  ",
            "[MUSIC]",
            "(static)",
            "(inaudible)",
            "[BLANK_AUDIO] (static)",
            "[applause]",
            "(beeping) [silence]",
            "[laughter] - (sighing)",
        ] {
            assert_eq!(
                sanitize_transcript(artifact),
                "",
                "expected artifact '{artifact}' to be filtered"
            );
        }

        assert_eq!(
            sanitize_transcript("  Engine   17   respond to   420  Main St.  "),
            "Engine 17 respond to 420 Main St."
        );
        assert_eq!(
            sanitize_transcript("[BLANK_AUDIO] Engine 17 responding (static)"),
            "Engine 17 responding"
        );
        assert_eq!(
            sanitize_transcript("Medic 4 (Code 3) responding 10-4"),
            "Medic 4 (Code 3) responding 10-4"
        );
    }

    #[test]
    fn average_token_probability_handles_empty_non_finite_and_clamping() {
        assert_eq!(average_token_probability(&[]), 0.0);
        assert_eq!(average_token_probability(&[f32::NAN, f32::INFINITY]), 0.0);
        assert!((average_token_probability(&[0.2, 0.4, f32::NAN, 0.9]) - 0.5).abs() < 1e-6);
        assert_eq!(average_token_probability(&[-0.5, -0.1]), 0.0);
        assert_eq!(average_token_probability(&[1.2, 1.4]), 1.0);
    }

    fn make_segment(segment_index: u64) -> SpeechSegment {
        SpeechSegment {
            feed_id: "dispatch-feed".to_string(),
            source_path: std::path::PathBuf::from("samples/dispatch.mp3"),
            segment_index,
            start_ms: segment_index * 1_000,
            end_ms: segment_index * 1_000 + 500,
            samples_f32: vec![0.1; 8_000],
        }
    }

    #[tokio::test]
    async fn mock_transcriber_returns_scripted_responses_and_records_segments() {
        let transcriber = std::sync::Arc::new(
            MockTranscriber::new(vec![MockResponse::Ok(TranscriptOutput {
                text: "Engine 17 responding".to_string(),
                avg_prob: 0.92,
                inference_ms: 12,
            })])
            .with_default_text("fallback transcript"),
        );

        let handle = tokio::spawn({
            let t = std::sync::Arc::clone(&transcriber);
            async move {
                let first = t.transcribe(&make_segment(0)).await.unwrap();
                let second = t.transcribe(&make_segment(1)).await.unwrap();
                (first, second)
            }
        });

        let (first, second) = handle.await.unwrap();
        assert_eq!(first.text, "Engine 17 responding");
        assert_eq!(first.avg_prob, 0.92);
        assert_eq!(second.text, "fallback transcript");
        assert_eq!(transcriber.call_count(), 2);
        assert_eq!(transcriber.recorded_segment_indices(), vec![0, 1]);
    }

    #[tokio::test]
    async fn mock_transcriber_applies_configured_delay() {
        let transcriber = MockTranscriber::new(Vec::new())
            .with_delay(Duration::from_millis(50))
            .with_default_text("delayed");

        let start = tokio::time::Instant::now();
        let output = transcriber.transcribe(&make_segment(0)).await.unwrap();
        let elapsed = start.elapsed();

        assert_eq!(output.text, "delayed");
        assert!(
            elapsed >= Duration::from_millis(45),
            "expected >= 45ms delay, got {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn mock_transcriber_isolates_targeted_and_scripted_failures() {
        let transcriber = MockTranscriber::new(vec![
            MockResponse::Ok(TranscriptOutput {
                text: "seg 0".to_string(),
                avg_prob: 0.9,
                inference_ms: 5,
            }),
            MockResponse::Err("scripted decoder failure".to_string()),
        ])
        .fail_on_segment(2, "injected segment 2 failure")
        .with_default_text("seg ok");

        assert_eq!(
            transcriber.transcribe(&make_segment(0)).await.unwrap().text,
            "seg 0"
        );
        let err1 = transcriber.transcribe(&make_segment(1)).await.unwrap_err();
        assert!(format!("{err1:#}").contains("scripted decoder failure"));

        let err2 = transcriber.transcribe(&make_segment(2)).await.unwrap_err();
        assert!(format!("{err2:#}").contains("injected segment 2 failure"));

        assert_eq!(
            transcriber.transcribe(&make_segment(3)).await.unwrap().text,
            "seg ok"
        );
        assert_eq!(transcriber.recorded_segment_indices(), vec![0, 1, 2, 3]);
    }

    #[test]
    fn whisper_config_maps_from_app_config() {
        let cfg = crate::config::Config::from_env(|key| match key {
            "WHISPER_MODEL_PATH" => Some("/opt/ggml-small.en-q5_1.bin".to_string()),
            "WHISPER_THREADS" => Some("3".to_string()),
            "WHISPER_INITIAL_PROMPT" => Some("Engine 17, Medic 4".to_string()),
            _ => None,
        })
        .unwrap();

        let wcfg = WhisperConfig::from(&cfg);
        assert_eq!(
            wcfg.model_path,
            std::path::PathBuf::from("/opt/ggml-small.en-q5_1.bin")
        );
        assert_eq!(wcfg.threads, 3);
        assert_eq!(wcfg.initial_prompt.as_deref(), Some("Engine 17, Medic 4"));
    }

    #[test]
    fn whisper_local_transcriber_rejects_zero_threads_and_missing_model() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<WhisperLocalTranscriber>();

        let err_threads = WhisperLocalTranscriber::new(WhisperConfig {
            model_path: std::path::PathBuf::from("models/ggml-base.en-q5_1.bin"),
            threads: 0,
            initial_prompt: None,
        })
        .err()
        .expect("threads == 0 should error");
        assert!(format!("{err_threads:#}").contains("threads"));

        let missing = std::env::temp_dir().join("radio-transcriber-missing-whisper.bin");
        let _ = std::fs::remove_file(&missing);
        let err_missing = WhisperLocalTranscriber::new(WhisperConfig {
            model_path: missing,
            threads: 1,
            initial_prompt: None,
        })
        .err()
        .expect("missing model should error");
        assert!(format!("{err_missing:#}").contains("Whisper"));
    }

    #[tokio::test]
    #[ignore = "requires models/ggml-base.en-q5_1.bin fetched via ./run-dev.sh transcriber:models"]
    async fn whisper_local_transcriber_filters_silence_using_real_model() {
        let model_path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("models/ggml-base.en-q5_1.bin");
        let transcriber = WhisperLocalTranscriber::new(WhisperConfig {
            model_path: model_path.clone(),
            threads: 2,
            initial_prompt: None,
        })
        .unwrap();

        let silence_segment = SpeechSegment {
            feed_id: "silence".to_string(),
            source_path: std::path::PathBuf::from("samples/silence.wav"),
            segment_index: 0,
            start_ms: 0,
            end_ms: 1_000,
            samples_f32: vec![0.0_f32; 16_000],
        };

        let output = transcriber.transcribe(&silence_segment).await.unwrap();
        assert!(
            output.text.is_empty(),
            "expected silence to filter to empty text, got {:?}",
            output.text
        );
        assert!((0.0..=1.0).contains(&output.avg_prob));

        let prompted_transcriber = WhisperLocalTranscriber::new(WhisperConfig {
            model_path,
            threads: 2,
            initial_prompt: Some("Engine 17, Medic 4".to_string()),
        })
        .unwrap();
        let prompted = prompted_transcriber
            .transcribe(&silence_segment)
            .await
            .unwrap();
        assert!((0.0..=1.0).contains(&prompted.avg_prob));
    }
}
