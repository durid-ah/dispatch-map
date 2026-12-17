//! Shared test-only fixtures (`TestDir`, synthetic WAV writer, `ScriptedScorer`).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::types::{FrameSpeechScorer, ScoreError};

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Unique temporary directory that removes itself on drop.
pub(crate) struct TestDir(PathBuf);

impl TestDir {
    pub(crate) fn new(label: &str) -> Self {
        let seq = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "radio-transcriber-test-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Write a PCM `s16le` 440 Hz sine-wave WAV file at `dir/name` and return its path.
pub(crate) fn write_synthetic_wav(
    dir: &Path,
    name: &str,
    sample_rate: u32,
    channels: u16,
    duration_ms: u32,
) -> PathBuf {
    let path = dir.join(name);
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
        for _ in 0..channels {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
    }

    std::fs::write(&path, bytes).expect("write synthetic wav");
    path
}

enum ScorerMode {
    Constant(f32),
    Script(Vec<f32>),
}

/// Configurable [`FrameSpeechScorer`] test double with optional frame capture.
pub(crate) struct ScriptedScorer {
    mode: ScorerMode,
    idx: usize,
    recorded_frames: Option<Arc<Mutex<Vec<[f32; 512]>>>>,
}

impl ScriptedScorer {
    pub(crate) fn constant(prob: f32) -> Self {
        Self {
            mode: ScorerMode::Constant(prob),
            idx: 0,
            recorded_frames: None,
        }
    }

    pub(crate) fn from_probs(probs: Vec<f32>) -> Self {
        Self {
            mode: ScorerMode::Script(probs),
            idx: 0,
            recorded_frames: None,
        }
    }

    pub(crate) fn with_frame_recording(mut self) -> (Self, Arc<Mutex<Vec<[f32; 512]>>>) {
        let frames = Arc::new(Mutex::new(Vec::new()));
        self.recorded_frames = Some(Arc::clone(&frames));
        (self, frames)
    }
}

impl FrameSpeechScorer for ScriptedScorer {
    fn score_frame(&mut self, frame_512: &[f32; 512]) -> Result<f32, ScoreError> {
        if let Some(frames) = &self.recorded_frames {
            frames.lock().unwrap().push(*frame_512);
        }
        let prob = match &self.mode {
            ScorerMode::Constant(p) => *p,
            ScorerMode::Script(probs) => {
                let p = probs.get(self.idx).copied().unwrap_or(0.0);
                self.idx += 1;
                p
            }
        };
        Ok(prob)
    }

    fn reset(&mut self) {
        self.idx = 0;
    }
}
