//! Voice activity detection and push-to-talk segmentation.

use anyhow::{bail, Result};

use crate::config::{
    Config, DEFAULT_VAD_MAX_SPEECH_MS, DEFAULT_VAD_MIN_SPEECH_MS, DEFAULT_VAD_PRE_ROLL_MS,
    DEFAULT_VAD_SILENCE_MS, DEFAULT_VAD_THRESHOLD, MAX_VAD_MAX_SPEECH_MS, MAX_VAD_PRE_ROLL_MS,
    REQUIRED_SAMPLE_RATE,
};
use crate::file_ingest::AudioChunk;
use crate::types::{FrameSpeechScorer, SpeechSegment};

/// Sample rate required by Silero VAD v5 (`16,000 Hz`).
pub const VAD_SAMPLE_RATE: u32 = REQUIRED_SAMPLE_RATE;
/// Frame window size required by Silero VAD v5 at 16 kHz (`32 ms`).
pub const VAD_FRAME_SAMPLES: usize = 512;
/// Context prefix length prepended by Silero VAD v5 at 16 kHz (`4 ms`).
pub const SILERO_CONTEXT_SAMPLES: usize = 64;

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

/// Re-frames 16 kHz `s16le` [`AudioChunk`]s into 512-sample windows and emits
/// push-to-talk [`SpeechSegment`] utterances using a [`FrameSpeechScorer`].
pub struct VadSegmenter<S: FrameSpeechScorer> {
    scorer: S,
    config: VadConfig,
    pending_samples: Vec<f32>,
}

impl<S: FrameSpeechScorer> VadSegmenter<S> {
    /// Validate `config` and initialize a [`VadSegmenter`] around `scorer`.
    pub fn new(scorer: S, config: VadConfig) -> Result<Self> {
        if config.sample_rate != VAD_SAMPLE_RATE {
            bail!(
                "invalid VAD sample_rate {}: expected {VAD_SAMPLE_RATE}",
                config.sample_rate
            );
        }
        if !(config.threshold > 0.0 && config.threshold <= 1.0) {
            bail!(
                "invalid VAD threshold {}: expected value in (0.0, 1.0]",
                config.threshold
            );
        }
        if config.pre_roll_ms > MAX_VAD_PRE_ROLL_MS {
            bail!(
                "invalid VAD pre_roll_ms {}: expected <= {MAX_VAD_PRE_ROLL_MS}",
                config.pre_roll_ms
            );
        }
        if config.min_speech_ms == 0 {
            bail!("invalid VAD min_speech_ms: must be > 0");
        }
        if config.silence_ms == 0 {
            bail!("invalid VAD silence_ms: must be > 0");
        }
        if config.max_speech_ms <= config.min_speech_ms
            || config.max_speech_ms > MAX_VAD_MAX_SPEECH_MS
        {
            bail!(
                "invalid VAD max_speech_ms {}: must be in ({}..={MAX_VAD_MAX_SPEECH_MS}]",
                config.max_speech_ms,
                config.min_speech_ms
            );
        }

        Ok(Self {
            scorer,
            config,
            pending_samples: Vec::new(),
        })
    }

    /// Feed a mono 16 kHz `s16le` [`AudioChunk`] and return any completed [`SpeechSegment`]s.
    pub fn push_chunk(&mut self, chunk: &AudioChunk) -> Result<Vec<SpeechSegment>> {
        if chunk.sample_rate != self.config.sample_rate {
            bail!(
                "audio chunk sample_rate {} does not match configured VAD sample_rate {}",
                chunk.sample_rate,
                self.config.sample_rate
            );
        }
        if chunk.channels != 1 {
            bail!(
                "VAD expects mono audio (channels == 1), got {} channels",
                chunk.channels
            );
        }
        let samples = pcm_s16le_to_f32(&chunk.pcm_bytes)?;
        self.pending_samples.extend_from_slice(&samples);

        let full_frames = self.pending_samples.len() / VAD_FRAME_SAMPLES;
        for frame_idx in 0..full_frames {
            let start = frame_idx * VAD_FRAME_SAMPLES;
            let frame: [f32; VAD_FRAME_SAMPLES] = self.pending_samples
                [start..start + VAD_FRAME_SAMPLES]
                .try_into()
                .expect("exact 512-sample frame slice");
            let _prob = self.scorer.score_frame(&frame)?;
        }
        if full_frames > 0 {
            self.pending_samples
                .drain(..full_frames * VAD_FRAME_SAMPLES);
        }

        Ok(Vec::new())
    }

    /// Flush any remaining buffered samples at EOF and finalize an open utterance.
    pub fn flush_eof(&mut self) -> Result<Option<SpeechSegment>> {
        Ok(None)
    }
}

/// Convert little-endian signed 16-bit PCM bytes (`s16le`) into normalized `f32` samples.
pub fn pcm_s16le_to_f32(pcm_bytes: &[u8]) -> Result<Vec<f32>> {
    if !pcm_bytes.len().is_multiple_of(2) {
        bail!(
            "invalid s16le PCM byte length {}: expected an even number of bytes",
            pcm_bytes.len()
        );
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
        fn score_frame(&mut self, _frame_512: &[f32; 512]) -> Result<f32> {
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
            fn score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32> {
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
}
