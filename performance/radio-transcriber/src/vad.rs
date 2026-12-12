//! Voice activity detection and push-to-talk segmentation.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;

use crate::config::{
    Config, DEFAULT_VAD_MAX_SPEECH_MS, DEFAULT_VAD_MIN_SPEECH_MS, DEFAULT_VAD_PRE_ROLL_MS,
    DEFAULT_VAD_SILENCE_MS, DEFAULT_VAD_THRESHOLD, MAX_VAD_MAX_SPEECH_MS, MAX_VAD_PRE_ROLL_MS,
    REQUIRED_SAMPLE_RATE,
};
use crate::file_ingest::AudioChunk;
use crate::types::{FrameSpeechScorer, ScoreError, SpeechSegment};

/// Error returned by [`SileroVadScorer`] and [`VadSegmenter`].
#[derive(Debug, thiserror::Error)]
pub enum VadError {
    #[error("failed to initialize ONNX Runtime environment: {0}")]
    OrtInit(String),
    #[error("failed to configure ONNX Runtime session: {0}")]
    OrtConfig(String),
    #[error("failed to load Silero VAD ONNX model from '{}': {source}", path.display())]
    ModelLoad {
        path: PathBuf,
        #[source]
        source: ort::Error,
    },
    #[error("invalid VAD configuration: {0}")]
    InvalidConfig(String),
    #[error("{0}")]
    ChunkMismatch(String),
    #[error("invalid s16le PCM byte length {0}: expected an even number of bytes")]
    OddPcmByteLength(usize),
    #[error("VAD frame scoring failed: {0}")]
    Score(#[from] ScoreError),
}

/// Sample rate required by Silero VAD v5 (`16,000 Hz`).
pub const VAD_SAMPLE_RATE: u32 = REQUIRED_SAMPLE_RATE;
/// Frame window size required by Silero VAD v5 at 16 kHz (`32 ms`).
pub const VAD_FRAME_SAMPLES: usize = 512;
/// Context prefix length prepended by Silero VAD v5 at 16 kHz (`4 ms`).
pub const SILERO_CONTEXT_SAMPLES: usize = 64;
const SILERO_STATE_LEN: usize = 2 * 128;

static ORT_ENV: OnceLock<std::result::Result<Environment, String>> = OnceLock::new();

fn ort_environment() -> Result<Environment, VadError> {
    match ORT_ENV.get_or_init(|| {
        ort::init()
            .with_name("radio-transcriber")
            .build()
            .map_err(|err| err.to_string())
    }) {
        Ok(env) => Ok(env.clone()),
        Err(msg) => Err(VadError::OrtInit(msg.clone())),
    }
}

/// In-process Silero VAD v5 neural speech scorer backed by `ort::session::Session`.
pub struct SileroVadScorer {
    session: Session,
    state: Vec<f32>,
    context: [f32; SILERO_CONTEXT_SAMPLES],
}

impl SileroVadScorer {
    /// Load a Silero VAD v5 ONNX model from `model_path` with `intra_threads = 1`.
    pub fn new(model_path: &Path) -> Result<Self, VadError> {
        let env = ort_environment()?;
        let session = Session::builder(&env)
            .map_err(|e| VadError::OrtConfig(e.to_string()))?
            .with_intra_threads(1)
            .map_err(|e| VadError::OrtConfig(e.to_string()))?
            .commit_from_file(model_path)
            .map_err(|source| VadError::ModelLoad {
                path: model_path.to_path_buf(),
                source,
            })?;

        Ok(Self {
            session,
            state: vec![0.0_f32; SILERO_STATE_LEN],
            context: [0.0_f32; SILERO_CONTEXT_SAMPLES],
        })
    }
}

impl FrameSpeechScorer for SileroVadScorer {
    fn score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32, ScoreError> {
        let mut input_samples = Vec::with_capacity(SILERO_CONTEXT_SAMPLES + VAD_FRAME_SAMPLES);
        input_samples.extend_from_slice(&self.context);
        input_samples.extend_from_slice(frame_512);

        let input_tensor = Tensor::from_array((
            [1usize, SILERO_CONTEXT_SAMPLES + VAD_FRAME_SAMPLES],
            input_samples,
        ))
        .map_err(|e| ScoreError::with_source("failed to build Silero VAD input tensor", e))?;
        let state_tensor = Tensor::from_array(([2usize, 1, 128], self.state.clone()))
            .map_err(|e| ScoreError::with_source("failed to build Silero VAD state tensor", e))?;
        let sr_tensor = Tensor::from_array(((), vec![VAD_SAMPLE_RATE as i64])).map_err(|e| {
            ScoreError::with_source("failed to build Silero VAD sample rate tensor", e)
        })?;

        let outputs = self
            .session
            .run(ort::inputs! {
                "input" => input_tensor,
                "state" => state_tensor,
                "sr" => sr_tensor,
            })
            .map_err(|e| ScoreError::with_source("Silero VAD ONNX inference failed", e))?;

        let output_value = outputs
            .get("output")
            .ok_or_else(|| ScoreError::new("Silero VAD ONNX output missing 'output' tensor"))?;
        let (_, output_data) = output_value.try_extract_tensor::<f32>().map_err(|e| {
            ScoreError::with_source("failed to extract Silero VAD 'output' tensor", e)
        })?;
        let prob = *output_data
            .first()
            .ok_or_else(|| ScoreError::new("Silero VAD 'output' tensor was empty"))?;

        let next_state_value = outputs
            .get("stateN")
            .ok_or_else(|| ScoreError::new("Silero VAD ONNX output missing 'stateN' tensor"))?;
        let (_, next_state_data) = next_state_value.try_extract_tensor::<f32>().map_err(|e| {
            ScoreError::with_source("failed to extract Silero VAD 'stateN' tensor", e)
        })?;
        if next_state_data.len() != SILERO_STATE_LEN {
            return Err(ScoreError::new(format!(
                "unexpected Silero VAD stateN length {}: expected {SILERO_STATE_LEN}",
                next_state_data.len()
            )));
        }
        self.state.copy_from_slice(next_state_data);
        self.context
            .copy_from_slice(&frame_512[VAD_FRAME_SAMPLES - SILERO_CONTEXT_SAMPLES..]);

        Ok(prob)
    }

    fn reset(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
    }
}

/// Configuration for [`VadSegmenter`].
#[derive(Debug, Clone, PartialEq)]
pub struct VadConfig {
    pub sample_rate: u32,
    pub threshold: f32,
    pub pre_roll_ms: u32,
    pub min_speech_ms: u32,
    pub silence_ms: u32,
    pub max_speech_ms: u32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            sample_rate: VAD_SAMPLE_RATE,
            threshold: DEFAULT_VAD_THRESHOLD,
            pre_roll_ms: DEFAULT_VAD_PRE_ROLL_MS,
            min_speech_ms: DEFAULT_VAD_MIN_SPEECH_MS,
            silence_ms: DEFAULT_VAD_SILENCE_MS,
            max_speech_ms: DEFAULT_VAD_MAX_SPEECH_MS,
        }
    }
}

impl From<&Config> for VadConfig {
    fn from(cfg: &Config) -> Self {
        Self {
            sample_rate: cfg.sample_rate,
            threshold: cfg.vad_threshold,
            pre_roll_ms: cfg.vad_pre_roll_ms,
            min_speech_ms: cfg.vad_min_speech_ms,
            silence_ms: cfg.vad_silence_ms,
            max_speech_ms: cfg.vad_max_speech_ms,
        }
    }
}

const SAMPLES_PER_MS: usize = (VAD_SAMPLE_RATE / 1_000) as usize;

struct ActiveUtterance {
    start_sample: u64,
    samples: Vec<f32>,
    speech_samples: usize,
    trailing_silence_samples: usize,
    continued_from_split: bool,
}

/// Re-frames 16 kHz `s16le` [`AudioChunk`]s into 512-sample windows and emits
/// push-to-talk [`SpeechSegment`] utterances using a [`FrameSpeechScorer`].
pub struct VadSegmenter<S: FrameSpeechScorer> {
    scorer: S,
    config: VadConfig,
    enter_threshold: f32,
    exit_threshold: f32,
    pre_roll_samples: usize,
    min_speech_samples: usize,
    silence_samples: usize,
    max_speech_samples: usize,
    pending_samples: Vec<f32>,
    pre_roll: VecDeque<f32>,
    active: Option<ActiveUtterance>,
    total_samples_processed: u64,
    next_segment_index: u64,
    feed_id: String,
    source_path: PathBuf,
}

impl<S: FrameSpeechScorer> VadSegmenter<S> {
    /// Validate `config` and initialize a [`VadSegmenter`] around `scorer`.
    pub fn new(scorer: S, config: VadConfig) -> Result<Self, VadError> {
        if config.sample_rate != VAD_SAMPLE_RATE {
            return Err(VadError::InvalidConfig(format!(
                "invalid VAD sample_rate {}: expected {VAD_SAMPLE_RATE}",
                config.sample_rate
            )));
        }
        if !(config.threshold > 0.0 && config.threshold <= 1.0) {
            return Err(VadError::InvalidConfig(format!(
                "invalid VAD threshold {}: expected value in (0.0, 1.0]",
                config.threshold
            )));
        }
        if config.pre_roll_ms > MAX_VAD_PRE_ROLL_MS {
            return Err(VadError::InvalidConfig(format!(
                "invalid VAD pre_roll_ms {}: expected <= {MAX_VAD_PRE_ROLL_MS}",
                config.pre_roll_ms
            )));
        }
        if config.min_speech_ms == 0 {
            return Err(VadError::InvalidConfig(
                "invalid VAD min_speech_ms: must be > 0".to_string(),
            ));
        }
        if config.silence_ms == 0 {
            return Err(VadError::InvalidConfig(
                "invalid VAD silence_ms: must be > 0".to_string(),
            ));
        }
        if config.max_speech_ms <= config.min_speech_ms
            || config.max_speech_ms > MAX_VAD_MAX_SPEECH_MS
        {
            return Err(VadError::InvalidConfig(format!(
                "invalid VAD max_speech_ms {}: must be in ({}..={MAX_VAD_MAX_SPEECH_MS}]",
                config.max_speech_ms, config.min_speech_ms
            )));
        }

        let enter_threshold = config.threshold;
        let exit_threshold = (config.threshold - 0.15).max(0.1);
        let pre_roll_samples = config.pre_roll_ms as usize * SAMPLES_PER_MS;
        let min_speech_samples = config.min_speech_ms as usize * SAMPLES_PER_MS;
        let silence_samples = config.silence_ms as usize * SAMPLES_PER_MS;
        let max_speech_samples = config.max_speech_ms as usize * SAMPLES_PER_MS;

        Ok(Self {
            scorer,
            config,
            enter_threshold,
            exit_threshold,
            pre_roll_samples,
            min_speech_samples,
            silence_samples,
            max_speech_samples,
            pending_samples: Vec::new(),
            pre_roll: VecDeque::with_capacity(pre_roll_samples),
            active: None,
            total_samples_processed: 0,
            next_segment_index: 0,
            feed_id: String::new(),
            source_path: PathBuf::new(),
        })
    }

    /// Feed a mono 16 kHz `s16le` [`AudioChunk`] and return any completed [`SpeechSegment`]s.
    pub fn push_chunk(&mut self, chunk: &AudioChunk) -> Result<Vec<SpeechSegment>, VadError> {
        if chunk.sample_rate != self.config.sample_rate {
            return Err(VadError::ChunkMismatch(format!(
                "audio chunk sample_rate {} does not match configured VAD sample_rate {}",
                chunk.sample_rate, self.config.sample_rate
            )));
        }
        if chunk.channels != 1 {
            return Err(VadError::ChunkMismatch(format!(
                "VAD expects mono audio (channels == 1), got {} channels",
                chunk.channels
            )));
        }

        self.feed_id.clone_from(&chunk.feed_id);
        self.source_path.clone_from(&chunk.source_path);

        let samples = pcm_s16le_to_f32(&chunk.pcm_bytes)?;
        self.pending_samples.extend_from_slice(&samples);

        let buffered = std::mem::take(&mut self.pending_samples);
        let (frames, remainder) = buffered.as_chunks::<VAD_FRAME_SAMPLES>();
        self.pending_samples = remainder.to_vec();

        let mut emitted = Vec::new();
        for frame in frames {
            let prob = self.scorer.score_frame(frame)?;
            self.process_scored_samples(frame, prob, &mut emitted);
        }

        Ok(emitted)
    }

    /// Flush any remaining buffered samples at EOF and finalize an open utterance.
    pub fn flush_eof(&mut self) -> Result<Vec<SpeechSegment>, VadError> {
        let mut emitted = Vec::new();
        if !self.pending_samples.is_empty() {
            let remainder_len = self.pending_samples.len();
            let mut padded = [0.0_f32; VAD_FRAME_SAMPLES];
            padded[..remainder_len].copy_from_slice(&self.pending_samples);
            let prob = self.scorer.score_frame(&padded)?;
            self.process_scored_samples(&padded[..remainder_len], prob, &mut emitted);
            self.pending_samples.clear();
        }

        if let Some(mut active) = self.active.take() {
            let keep_len = active
                .samples
                .len()
                .saturating_sub(active.trailing_silence_samples);
            active.samples.truncate(keep_len);
            if let Some(segment) = self.build_segment_if_valid(active) {
                emitted.push(segment);
            }
        }
        self.pre_roll.clear();

        Ok(emitted)
    }

    fn process_scored_samples(
        &mut self,
        frame_samples: &[f32],
        prob: f32,
        emitted: &mut Vec<SpeechSegment>,
    ) {
        let frame_start = self.total_samples_processed;
        self.total_samples_processed += frame_samples.len() as u64;

        if self.active.is_none() {
            if prob >= self.enter_threshold {
                let pre_roll_len = self.pre_roll.len();
                let mut samples = Vec::with_capacity(pre_roll_len + frame_samples.len());
                samples.extend(self.pre_roll.drain(..));
                samples.extend_from_slice(frame_samples);
                self.active = Some(ActiveUtterance {
                    start_sample: frame_start.saturating_sub(pre_roll_len as u64),
                    samples,
                    speech_samples: frame_samples.len(),
                    trailing_silence_samples: 0,
                    continued_from_split: false,
                });
            } else {
                self.push_pre_roll(frame_samples);
                return;
            }
        } else if let Some(active) = self.active.as_mut() {
            active.samples.extend_from_slice(frame_samples);
            if prob >= self.exit_threshold {
                active.speech_samples += frame_samples.len();
                active.trailing_silence_samples = 0;
            } else {
                active.trailing_silence_samples += frame_samples.len();
            }
        }

        // Split any utterance that reaches or exceeds max_speech_ms before silence hangover.
        while self
            .active
            .as_ref()
            .is_some_and(|u| u.samples.len() >= self.max_speech_samples)
        {
            let mut active = self.active.take().expect("checked is_some_and");
            let overflow = active.samples.split_off(self.max_speech_samples);
            let next_start = active.start_sample + self.max_speech_samples as u64;
            let trailing_silence = active.trailing_silence_samples;
            emitted.push(self.emit_segment(active.start_sample, active.samples));

            let overflow_len = overflow.len();
            let remaining_silence = trailing_silence.min(overflow_len);
            self.active = Some(ActiveUtterance {
                start_sample: next_start,
                samples: overflow,
                speech_samples: overflow_len.saturating_sub(remaining_silence),
                trailing_silence_samples: remaining_silence,
                continued_from_split: true,
            });
        }

        if self
            .active
            .as_ref()
            .is_some_and(|u| u.trailing_silence_samples >= self.silence_samples)
        {
            let mut active = self.active.take().expect("checked is_some_and");
            let keep_len = active
                .samples
                .len()
                .saturating_sub(active.trailing_silence_samples);
            let trimmed_silence = active.samples.split_off(keep_len);
            self.push_pre_roll(&trimmed_silence);

            if let Some(segment) = self.build_segment_if_valid(active) {
                emitted.push(segment);
            }
        }
    }

    fn push_pre_roll(&mut self, samples: &[f32]) {
        if self.pre_roll_samples == 0 {
            return;
        }
        if samples.len() >= self.pre_roll_samples {
            self.pre_roll.clear();
            let start = samples.len() - self.pre_roll_samples;
            self.pre_roll.extend(samples[start..].iter().copied());
            return;
        }
        let overflow = (self.pre_roll.len() + samples.len()).saturating_sub(self.pre_roll_samples);
        if overflow > 0 {
            self.pre_roll.drain(..overflow);
        }
        self.pre_roll.extend(samples.iter().copied());
    }

    fn build_segment_if_valid(&mut self, active: ActiveUtterance) -> Option<SpeechSegment> {
        if active.samples.is_empty() {
            return None;
        }
        if !active.continued_from_split && active.speech_samples < self.min_speech_samples {
            return None;
        }
        Some(self.emit_segment(active.start_sample, active.samples))
    }

    fn emit_segment(&mut self, start_sample: u64, samples_f32: Vec<f32>) -> SpeechSegment {
        let end_sample = start_sample + samples_f32.len() as u64;
        let segment_index = self.next_segment_index;
        self.next_segment_index += 1;

        SpeechSegment {
            feed_id: self.feed_id.clone(),
            source_path: self.source_path.clone(),
            segment_index,
            start_ms: samples_to_ms(start_sample),
            end_ms: samples_to_ms(end_sample),
            samples_f32,
        }
    }
}

fn samples_to_ms(samples: u64) -> u64 {
    samples * 1_000 / VAD_SAMPLE_RATE as u64
}

/// Convert little-endian signed 16-bit PCM bytes (`s16le`) into normalized `f32` samples.
pub fn pcm_s16le_to_f32(pcm_bytes: &[u8]) -> Result<Vec<f32>, VadError> {
    if !pcm_bytes.len().is_multiple_of(2) {
        return Err(VadError::OddPcmByteLength(pcm_bytes.len()));
    }

    let mut samples = Vec::with_capacity(pcm_bytes.len() / 2);
    let (pairs, _) = pcm_bytes.as_chunks::<2>();
    for &pair in pairs {
        let raw = i16::from_le_bytes(pair);
        samples.push(raw as f32 / 32_768.0);
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_s16le_to_f32_converts_samples_and_rejects_odd_byte_length() {
        let mut bytes = Vec::new();
        for sample in [0_i16, 16_384, -32_768, 32_767] {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }

        let floats = pcm_s16le_to_f32(&bytes).unwrap();
        assert_eq!(floats, vec![0.0, 0.5, -1.0, 32_767.0 / 32_768.0]);

        let err = pcm_s16le_to_f32(&[0x01, 0x02, 0x03]).unwrap_err();
        assert!(
            format!("{err:#}").contains("even"),
            "unexpected error: {err:#}"
        );
    }

    struct SilentScorer;

    impl FrameSpeechScorer for SilentScorer {
        fn score_frame(&mut self, _frame_512: &[f32; 512]) -> Result<f32, ScoreError> {
            Ok(0.0)
        }

        fn reset(&mut self) {}
    }

    fn make_chunk(samples: &[i16], sample_rate: u32, channels: u16, sequence: u64) -> AudioChunk {
        let mut pcm_bytes = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            pcm_bytes.extend_from_slice(&s.to_le_bytes());
        }
        AudioChunk {
            feed_id: "dispatch-feed".to_string(),
            source_path: std::path::PathBuf::from("samples/dispatch.mp3"),
            pcm_bytes,
            sample_rate,
            channels,
            sequence,
        }
    }

    #[test]
    fn vad_config_and_segmenter_validation() {
        let cfg = Config::from_env(|_| None).unwrap();
        let vad_cfg = VadConfig::from(&cfg);
        assert_eq!(vad_cfg, VadConfig::default());
        assert_eq!(vad_cfg.sample_rate, 16_000);
        assert_eq!(vad_cfg.threshold, 0.5);
        assert_eq!(vad_cfg.pre_roll_ms, 300);
        assert_eq!(vad_cfg.min_speech_ms, 250);
        assert_eq!(vad_cfg.silence_ms, 500);
        assert_eq!(vad_cfg.max_speech_ms, 28_000);

        assert!(VadSegmenter::new(
            SilentScorer,
            VadConfig {
                sample_rate: 8_000,
                ..VadConfig::default()
            }
        )
        .is_err());
        assert!(VadSegmenter::new(
            SilentScorer,
            VadConfig {
                threshold: 0.0,
                ..VadConfig::default()
            }
        )
        .is_err());
        assert!(VadSegmenter::new(
            SilentScorer,
            VadConfig {
                min_speech_ms: 500,
                max_speech_ms: 500,
                ..VadConfig::default()
            }
        )
        .is_err());

        let mut seg = VadSegmenter::new(SilentScorer, VadConfig::default()).unwrap();
        assert!(seg.push_chunk(&make_chunk(&[0; 16], 8_000, 1, 0)).is_err());
        assert!(seg.push_chunk(&make_chunk(&[0; 16], 16_000, 2, 0)).is_err());
    }

    #[test]
    fn reframes_1600_sample_chunks_into_512_sample_windows_with_remainder_carry() {
        use std::sync::{Arc, Mutex};

        struct RecordingScorer {
            frames: Arc<Mutex<Vec<[f32; 512]>>>,
        }

        impl FrameSpeechScorer for RecordingScorer {
            fn score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32, ScoreError> {
                self.frames.lock().unwrap().push(*frame_512);
                Ok(0.0)
            }

            fn reset(&mut self) {}
        }

        let frames = Arc::new(Mutex::new(Vec::new()));
        let mut seg = VadSegmenter::new(
            RecordingScorer {
                frames: Arc::clone(&frames),
            },
            VadConfig::default(),
        )
        .unwrap();

        let chunk1_samples: Vec<i16> = (0..1_600).map(|i| (i % 10_000) as i16).collect();
        let chunk2_samples: Vec<i16> = (1_600..3_200).map(|i| (i % 10_000) as i16).collect();

        seg.push_chunk(&make_chunk(&chunk1_samples, 16_000, 1, 0))
            .unwrap();
        assert_eq!(
            frames.lock().unwrap().len(),
            3,
            "1600 samples should yield 3 full 512-sample frames (64 carried)"
        );

        seg.push_chunk(&make_chunk(&chunk2_samples, 16_000, 1, 1))
            .unwrap();
        let captured = frames.lock().unwrap();
        assert_eq!(
            captured.len(),
            6,
            "64 carried + 1600 new = 1664 -> 3 more 512-sample frames (128 carried)"
        );

        // Frame 4 (index 3) must contain the 64 carried samples from chunk 1 followed by 448 from chunk 2.
        let mut expected_frame4 = Vec::with_capacity(512);
        expected_frame4.extend(
            chunk1_samples[1_536..1_600]
                .iter()
                .map(|&s| s as f32 / 32_768.0),
        );
        expected_frame4.extend(chunk2_samples[..448].iter().map(|&s| s as f32 / 32_768.0));
        assert_eq!(captured[3].as_slice(), expected_frame4.as_slice());
    }

    struct ScriptedScorer {
        probs: Vec<f32>,
        idx: usize,
    }

    impl ScriptedScorer {
        fn new(probs: Vec<f32>) -> Self {
            Self { probs, idx: 0 }
        }
    }

    impl FrameSpeechScorer for ScriptedScorer {
        fn score_frame(&mut self, _frame_512: &[f32; 512]) -> Result<f32, ScoreError> {
            let p = self.probs.get(self.idx).copied().unwrap_or(0.0);
            self.idx += 1;
            Ok(p)
        }

        fn reset(&mut self) {
            self.idx = 0;
        }
    }

    #[test]
    fn retains_300ms_preroll_at_speech_onset() {
        // 20 silent frames (10,240 samples = 640 ms)
        // + 10 speech frames (5,120 samples = 320 ms >= 250 ms)
        // + 16 trailing silence frames (8,192 samples = 512 ms >= 500 ms)
        let mut probs = vec![0.0; 20];
        probs.extend(vec![0.9; 10]);
        probs.extend(vec![0.0; 16]);

        let total_samples = 46 * 512;
        let samples: Vec<i16> = (0..total_samples)
            .map(|i| ((i % 20_000) as i16) - 10_000)
            .collect();

        let mut seg = VadSegmenter::new(ScriptedScorer::new(probs), VadConfig::default()).unwrap();
        let emitted = seg.push_chunk(&make_chunk(&samples, 16_000, 1, 0)).unwrap();

        assert_eq!(emitted.len(), 1);
        let s = &emitted[0];
        assert_eq!(s.start_ms, 340);
        assert_eq!(s.end_ms, 960);
        assert_eq!(s.duration_ms(), 620);
        assert_eq!(s.samples_f32.len(), 4_800 + 5_120);

        let expected: Vec<f32> = samples[5_440..15_360]
            .iter()
            .map(|&v| v as f32 / 32_768.0)
            .collect();
        assert_eq!(s.samples_f32, expected);
    }

    #[test]
    fn rejects_short_squelch_click_below_min_speech_ms() {
        // 5 speech frames (160 ms < 250 ms) + 16 silence frames (512 ms >= 500 ms)
        let mut probs = vec![0.95; 5];
        probs.extend(vec![0.0; 16]);
        let samples = vec![1_000_i16; probs.len() * 512];

        let mut seg = VadSegmenter::new(ScriptedScorer::new(probs), VadConfig::default()).unwrap();
        let emitted = seg.push_chunk(&make_chunk(&samples, 16_000, 1, 0)).unwrap();
        assert!(emitted.is_empty());
        assert!(seg.flush_eof().unwrap().is_empty());
    }

    #[test]
    fn bridges_mid_transmission_pause_with_hysteresis_thresholds() {
        // 1 frame @ 0.50 (enter >= 0.5)
        // + 8 frames @ 0.40 (stays active since >= exit 0.35; total speech = 9*32 = 288 ms)
        // + 12 frames @ 0.10 (384 ms pause < 500 ms silence hangover)
        // + 4 frames @ 0.42 (continues active via hysteresis)
        // + 16 frames @ 0.00 (512 ms trailing silence >= 500 ms closes segment)
        let mut probs = vec![0.50];
        probs.extend(vec![0.40; 8]);
        probs.extend(vec![0.10; 12]);
        probs.extend(vec![0.42; 4]);
        probs.extend(vec![0.0; 16]);

        let samples = vec![500_i16; probs.len() * 512];
        let mut seg = VadSegmenter::new(ScriptedScorer::new(probs), VadConfig::default()).unwrap();
        let emitted = seg.push_chunk(&make_chunk(&samples, 16_000, 1, 0)).unwrap();

        assert_eq!(emitted.len(), 1);
        // 25 active frames before the 16 trailing silence frames = 12,800 samples = 800 ms.
        assert_eq!(emitted[0].start_ms, 0);
        assert_eq!(emitted[0].end_ms, 800);
        assert_eq!(emitted[0].samples_f32.len(), 25 * 512);
    }

    #[test]
    fn forces_split_at_max_speech_ms_without_dropping_samples() {
        // 1,000 frames = 512,000 samples = 32,000 ms continuous speech (> 28,000 ms limit)
        let total_frames = 1_000;
        let probs = vec![0.9; total_frames];
        let samples: Vec<i16> = (0..total_frames * 512)
            .map(|i| ((i % 30_000) as i16) - 15_000)
            .collect();

        let mut seg = VadSegmenter::new(ScriptedScorer::new(probs), VadConfig::default()).unwrap();
        let mut emitted = seg.push_chunk(&make_chunk(&samples, 16_000, 1, 0)).unwrap();
        emitted.extend(seg.flush_eof().unwrap());

        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0].segment_index, 0);
        assert_eq!(emitted[0].start_ms, 0);
        assert_eq!(emitted[0].end_ms, 28_000);
        assert_eq!(emitted[0].samples_f32.len(), 448_000);

        assert_eq!(emitted[1].segment_index, 1);
        assert_eq!(emitted[1].start_ms, emitted[0].end_ms);
        assert_eq!(emitted[1].end_ms, 32_000);
        assert_eq!(emitted[1].samples_f32.len(), 64_000);

        let expected: Vec<f32> = samples.iter().map(|&v| v as f32 / 32_768.0).collect();
        let mut combined = Vec::with_capacity(expected.len());
        combined.extend_from_slice(&emitted[0].samples_f32);
        combined.extend_from_slice(&emitted[1].samples_f32);
        assert_eq!(combined, expected);
    }

    #[test]
    fn flush_eof_zero_pads_remainder_frame_and_emits_trailing_speech() {
        use std::sync::{Arc, Mutex};

        struct CaptureScorer {
            frames: Arc<Mutex<Vec<[f32; 512]>>>,
        }

        impl FrameSpeechScorer for CaptureScorer {
            fn score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32, ScoreError> {
                self.frames.lock().unwrap().push(*frame_512);
                Ok(0.9)
            }

            fn reset(&mut self) {}
        }

        // 500 ms = 8,000 samples = 15 * 512 + 320 remainder
        let frames = Arc::new(Mutex::new(Vec::new()));
        let mut seg = VadSegmenter::new(
            CaptureScorer {
                frames: Arc::clone(&frames),
            },
            VadConfig::default(),
        )
        .unwrap();

        let samples: Vec<i16> = (1..=8_000).map(|i| (i % 10_000) as i16).collect();
        let emitted = seg.push_chunk(&make_chunk(&samples, 16_000, 1, 0)).unwrap();
        assert!(emitted.is_empty());
        assert_eq!(frames.lock().unwrap().len(), 15);

        let mut flushed = seg.flush_eof().unwrap();
        assert_eq!(flushed.len(), 1);
        let tail = flushed.pop().unwrap();
        let captured = frames.lock().unwrap();
        assert_eq!(captured.len(), 16);
        assert!(captured[15][..320].iter().all(|&s| s != 0.0));
        assert!(captured[15][320..].iter().all(|&s| s == 0.0));

        assert_eq!(tail.start_ms, 0);
        assert_eq!(tail.end_ms, 500);
        assert_eq!(tail.samples_f32.len(), 8_000);
    }

    #[test]
    fn emits_multiple_utterances_with_sample_derived_timestamps_and_metadata() {
        // Utterance 0: 10 speech frames (0..320 ms) + 16 silence frames (320..832 ms)
        // Gap: 4 silent frames (832..960 ms) -> pre-roll holds 300 ms (4,800 samples)
        // Utterance 1: onset at 960 ms -> start_ms = 660 ms; 10 speech frames (960..1280 ms) + 16 silence frames
        let mut probs = vec![0.9; 10];
        probs.extend(vec![0.0; 16]);
        probs.extend(vec![0.0; 4]);
        probs.extend(vec![0.9; 10]);
        probs.extend(vec![0.0; 16]);

        let samples = vec![2_000_i16; probs.len() * 512];
        let mut seg = VadSegmenter::new(ScriptedScorer::new(probs), VadConfig::default()).unwrap();
        let emitted = seg.push_chunk(&make_chunk(&samples, 16_000, 1, 0)).unwrap();

        assert_eq!(emitted.len(), 2);
        assert_eq!(emitted[0].segment_index, 0);
        assert_eq!(emitted[0].feed_id, "dispatch-feed");
        assert_eq!(
            emitted[0].source_path,
            std::path::PathBuf::from("samples/dispatch.mp3")
        );
        assert_eq!(emitted[0].start_ms, 0);
        assert_eq!(emitted[0].end_ms, 320);

        assert_eq!(emitted[1].segment_index, 1);
        assert_eq!(emitted[1].feed_id, "dispatch-feed");
        assert_eq!(emitted[1].start_ms, 660);
        assert_eq!(emitted[1].end_ms, 1_280);
    }

    #[test]
    fn flush_eof_preserves_all_segments_when_remainder_triggers_max_speech_split() {
        // max_speech_ms = 48 ms -> 768 samples; push 812 samples (1 * 512 + 300 remainder).
        let mut seg = VadSegmenter::new(
            ScriptedScorer::new(vec![0.9, 0.9]),
            VadConfig {
                pre_roll_ms: 0,
                min_speech_ms: 16,
                max_speech_ms: 48,
                ..VadConfig::default()
            },
        )
        .unwrap();

        let samples = vec![1_000_i16; 812];
        let mid = seg.push_chunk(&make_chunk(&samples, 16_000, 1, 0)).unwrap();
        assert!(mid.is_empty(), "512 samples < 768 max_speech_samples");

        let flushed = seg.flush_eof().unwrap();
        assert_eq!(flushed.len(), 2);
        assert_eq!(flushed[0].segment_index, 0);
        assert_eq!(flushed[0].samples_f32.len(), 768);
        assert_eq!(flushed[1].segment_index, 1);
        assert_eq!(flushed[1].samples_f32.len(), 44);
    }

    #[test]
    fn silero_vad_scorer_errors_on_missing_model_file() {
        let missing = std::env::temp_dir().join("radio-transcriber-definitely-missing-vad.onnx");
        let _ = std::fs::remove_file(&missing);
        assert!(SileroVadScorer::new(&missing).is_err());
    }

    #[test]
    #[ignore = "requires models/silero_vad.onnx fetched via ./run-dev.sh transcriber:models"]
    fn silero_vad_scorer_scores_real_onnx_model_and_resets_state() {
        let model_path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("models/silero_vad.onnx");
        let mut scorer = SileroVadScorer::new(&model_path).unwrap();

        let silence = [0.0_f32; VAD_FRAME_SAMPLES];
        let p_silence = scorer.score_frame(&silence).unwrap();
        assert!(
            (0.0..0.5).contains(&p_silence),
            "expected low speech probability on silence, got {p_silence}"
        );

        let mut tone = [0.0_f32; VAD_FRAME_SAMPLES];
        for (i, s) in tone.iter_mut().enumerate() {
            *s = 0.5 * (2.0 * std::f32::consts::PI * 300.0 * (i as f32 / 16_000.0)).sin();
        }
        let p_tone_1 = scorer.score_frame(&tone).unwrap();
        assert!(
            (0.0..=1.0).contains(&p_tone_1),
            "probability out of range: {p_tone_1}"
        );

        scorer.reset();
        let p_silence_after_reset = scorer.score_frame(&silence).unwrap();
        let p_tone_after_reset = scorer.score_frame(&tone).unwrap();
        assert_eq!(p_silence_after_reset.to_bits(), p_silence.to_bits());
        assert_eq!(p_tone_after_reset.to_bits(), p_tone_1.to_bits());
    }
}
