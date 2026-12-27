//! Lightweight speaker diarization via ONNX voice embeddings and cosine matching.
//!
//! Each utterance's audio is turned into a fixed-length L2-normalized embedding
//! ("voice fingerprint") and compared against an in-memory [`SpeakerRegistry`].
//! This adds minimal CPU overhead and preserves consistent `SPEAKER_XX` IDs
//! across long-running live dispatch streams.

use std::path::Path;

use ort::session::Session;
use ort::value::TensorRef;

use crate::config::{
    Config, DEFAULT_SPEAKER_MAX_SPEAKERS, DEFAULT_SPEAKER_MIN_EMBED_MS,
    DEFAULT_SPEAKER_SIMILARITY_THRESHOLD,
};
use crate::types::{SpeakerEmbedder, SpeakerError};
use crate::vad::ort_environment;

/// Configuration for online cosine-similarity speaker matching.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpeakerRegistryConfig {
    /// Minimum cosine similarity in `(0.0, 1.0]` to reuse an existing speaker ID.
    pub similarity_threshold: f32,
    /// Minimum utterance duration (ms) allowed to create or update a speaker centroid.
    ///
    /// Short clips (e.g. "Copy" < 1 s) can still match existing voices but do not
    /// seed new profiles or mutate stored centroids.
    pub min_embed_ms: u64,
    /// Maximum number of speaker profiles retained in memory.
    pub max_speakers: usize,
}

impl Default for SpeakerRegistryConfig {
    fn default() -> Self {
        Self {
            similarity_threshold: DEFAULT_SPEAKER_SIMILARITY_THRESHOLD,
            min_embed_ms: u64::from(DEFAULT_SPEAKER_MIN_EMBED_MS),
            max_speakers: DEFAULT_SPEAKER_MAX_SPEAKERS,
        }
    }
}

impl From<&Config> for SpeakerRegistryConfig {
    fn from(cfg: &Config) -> Self {
        Self {
            similarity_threshold: cfg.speaker_similarity_threshold,
            min_embed_ms: u64::from(cfg.speaker_min_embed_ms),
            max_speakers: cfg.speaker_max_speakers,
        }
    }
}

/// Outcome of assigning a speaker embedding in [`SpeakerRegistry`].
#[derive(Debug, Clone, PartialEq)]
pub struct SpeakerMatch {
    pub speaker_id: String,
    pub similarity: f32,
    pub is_new: bool,
    pub centroid_updated: bool,
}

#[derive(Debug, Clone)]
struct SpeakerProfile {
    id: String,
    centroid: Vec<f32>,
    sample_count: u64,
}

/// In-memory registry mapping voice embeddings to persistent `SPEAKER_XX` IDs.
#[derive(Debug, Clone)]
pub struct SpeakerRegistry {
    config: SpeakerRegistryConfig,
    profiles: Vec<SpeakerProfile>,
}

impl SpeakerRegistry {
    /// Create an empty registry using `config`.
    pub fn new(config: SpeakerRegistryConfig) -> Self {
        Self {
            config,
            profiles: Vec::new(),
        }
    }

    /// Number of registered speaker profiles.
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    /// Returns `true` if no speaker profiles have been registered yet.
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    /// Match `embedding` against known speakers, optionally seeding a new profile
    /// or updating the matched centroid when `duration_ms >= min_embed_ms`.
    pub fn assign(&mut self, embedding: &[f32], duration_ms: u64) -> Option<SpeakerMatch> {
        let normalized = l2_normalize(embedding)?;
        let eligible_for_update = duration_ms >= self.config.min_embed_ms;

        let mut best: Option<(usize, f32)> = None;
        for (idx, profile) in self.profiles.iter().enumerate() {
            if profile.centroid.len() != normalized.len() {
                continue;
            }
            let sim = cosine_similarity(&profile.centroid, &normalized);
            if best.is_none_or(|(_, best_sim)| sim > best_sim) {
                best = Some((idx, sim));
            }
        }

        if let Some((idx, sim)) = best
            && sim >= self.config.similarity_threshold
        {
            let profile = &mut self.profiles[idx];
            if eligible_for_update {
                update_centroid(&mut profile.centroid, profile.sample_count, &normalized);
                profile.sample_count += 1;
            }
            return Some(SpeakerMatch {
                speaker_id: profile.id.clone(),
                similarity: sim,
                is_new: false,
                centroid_updated: eligible_for_update,
            });
        }

        if eligible_for_update && self.profiles.len() < self.config.max_speakers {
            let speaker_id = format!("SPEAKER_{:02}", self.profiles.len());
            self.profiles.push(SpeakerProfile {
                id: speaker_id.clone(),
                centroid: normalized,
                sample_count: 1,
            });
            return Some(SpeakerMatch {
                speaker_id,
                similarity: 1.0,
                is_new: true,
                centroid_updated: true,
            });
        }

        // Fall back to the closest known voice when the clip is too short to seed
        // a reliable profile or the registry has reached `max_speakers`.
        best.map(|(idx, sim)| SpeakerMatch {
            speaker_id: self.profiles[idx].id.clone(),
            similarity: sim,
            is_new: false,
            centroid_updated: false,
        })
    }
}

/// Pairs a [`SpeakerEmbedder`] backend with a [`SpeakerRegistry`].
pub struct SpeakerDiarizer<E: SpeakerEmbedder> {
    embedder: E,
    registry: SpeakerRegistry,
}

impl<E: SpeakerEmbedder> SpeakerDiarizer<E> {
    /// Create a diarizer from an embedder and registry configuration.
    pub fn new(embedder: E, config: SpeakerRegistryConfig) -> Self {
        Self {
            embedder,
            registry: SpeakerRegistry::new(config),
        }
    }

    /// Compute an embedding for `samples_f32` and assign a speaker ID.
    pub fn identify(
        &mut self,
        samples_f32: &[f32],
        duration_ms: u64,
    ) -> Result<Option<SpeakerMatch>, SpeakerError> {
        let embedding = self.embedder.embed(samples_f32)?;
        Ok(self.registry.assign(&embedding, duration_ms))
    }

    /// Number of distinct speakers registered so far.
    pub fn speakers_seen(&self) -> usize {
        self.registry.len()
    }
}

/// Compute cosine similarity in `[-1.0, 1.0]` between two vectors.
///
/// Returns `0.0` if either vector is empty, mismatched in length, or zero-norm.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom == 0.0 || !denom.is_finite() {
        return 0.0;
    }
    (dot / denom).clamp(-1.0, 1.0) as f32
}

fn l2_normalize(vec: &[f32]) -> Option<Vec<f32>> {
    if vec.is_empty() {
        return None;
    }
    let norm = vec
        .iter()
        .map(|&v| f64::from(v) * f64::from(v))
        .sum::<f64>()
        .sqrt();
    if norm == 0.0 || !norm.is_finite() {
        return None;
    }
    Some(vec.iter().map(|&v| (f64::from(v) / norm) as f32).collect())
}

fn update_centroid(centroid: &mut [f32], sample_count: u64, next_normalized: &[f32]) {
    let n = sample_count as f64;
    for (c, &v) in centroid.iter_mut().zip(next_normalized.iter()) {
        *c = ((f64::from(*c) * n + f64::from(v)) / (n + 1.0)) as f32;
    }
    if let Some(renorm) = l2_normalize(centroid) {
        centroid.copy_from_slice(&renorm);
    }
}

/// Number of speaker slots expected by `wespeaker.onnx`.
const WESPEAKER_SLOTS: usize = 1;
/// Fixed waveform length (10 s @ 16 kHz) expected by `wespeaker.onnx`.
const WESPEAKER_WAVEFORM_SAMPLES: usize = 160_000;
/// Frame mask length expected by `wespeaker.onnx`.
const WESPEAKER_MASK_FRAMES: usize = 589;
/// Output embedding dimension produced per slot by `wespeaker.onnx`.
const WESPEAKER_EMBED_DIM: usize = 256;

/// ONNX Runtime speaker embedding backend for `wespeaker.onnx`
/// (`talatapp/wespeaker-voxceleb-resnet34-LM-onnx`).
///
/// The model bakes STFT, 80-bin mel filterbank, and CMN directly into the ONNX
/// graph, accepting raw 16 kHz mono `f32` audio in `waveform: [1, 160_000]` and
/// an active-frame `mask: [1, 589]`, returning `embedding: [1, 256]`.
pub struct OnnxSpeakerEmbedder {
    session: Session,
    waveform_buf: Vec<f32>,
    mask_buf: Vec<f32>,
}

impl OnnxSpeakerEmbedder {
    /// Load `wespeaker.onnx` from `model_path` with `intra_threads = 1`.
    pub fn new(model_path: &Path) -> Result<Self, SpeakerError> {
        let env = ort_environment().map_err(|e| SpeakerError::OrtInit(e.to_string()))?;
        let session = Session::builder(&env)
            .map_err(|e| SpeakerError::OrtConfig(e.to_string()))?
            .with_intra_threads(1)
            .map_err(|e| SpeakerError::OrtConfig(e.to_string()))?
            .commit_from_file(model_path)
            .map_err(|e| SpeakerError::ModelLoad {
                path: model_path.to_path_buf(),
                reason: e.to_string(),
            })?;

        Ok(Self {
            session,
            waveform_buf: vec![0.0_f32; WESPEAKER_SLOTS * WESPEAKER_WAVEFORM_SAMPLES],
            mask_buf: vec![0.0_f32; WESPEAKER_SLOTS * WESPEAKER_MASK_FRAMES],
        })
    }
}

impl SpeakerEmbedder for OnnxSpeakerEmbedder {
    fn embed(&mut self, samples_f32: &[f32]) -> Result<Vec<f32>, SpeakerError> {
        if samples_f32.is_empty() {
            return Err(SpeakerError::Inference(
                "cannot compute embedding for empty audio segment".to_string(),
            ));
        }

        // Populate with up to 10 s of audio; zero-pad any remainder.
        self.waveform_buf.fill(0.0);
        self.mask_buf.fill(0.0);

        let copy_len = samples_f32.len().min(WESPEAKER_WAVEFORM_SAMPLES);
        self.waveform_buf[..copy_len].copy_from_slice(&samples_f32[..copy_len]);

        let active_frames = (copy_len * WESPEAKER_MASK_FRAMES / WESPEAKER_WAVEFORM_SAMPLES)
            .clamp(1, WESPEAKER_MASK_FRAMES);
        self.mask_buf[..active_frames].fill(1.0);

        let waveform_tensor = TensorRef::from_array_view((
            [WESPEAKER_SLOTS, WESPEAKER_WAVEFORM_SAMPLES],
            self.waveform_buf.as_slice(),
        ))
        .map_err(|e| SpeakerError::Inference(format!("failed to build waveform tensor: {e}")))?;

        let mask_tensor = TensorRef::from_array_view((
            [WESPEAKER_SLOTS, WESPEAKER_MASK_FRAMES],
            self.mask_buf.as_slice(),
        ))
        .map_err(|e| SpeakerError::Inference(format!("failed to build mask tensor: {e}")))?;

        let outputs = self
            .session
            .run(ort::inputs! {
                "waveform" => waveform_tensor,
                "mask" => mask_tensor,
            })
            .map_err(|e| SpeakerError::Inference(e.to_string()))?;

        let output_value = outputs
            .get("embedding")
            .ok_or_else(|| SpeakerError::Inference("missing output tensor 'embedding'".into()))?;

        let (_, data) = output_value.try_extract_tensor::<f32>().map_err(|e| {
            SpeakerError::Inference(format!("failed to extract f32 embedding tensor: {e}"))
        })?;
        if data.len() < WESPEAKER_EMBED_DIM {
            return Err(SpeakerError::Inference(format!(
                "expected at least {WESPEAKER_EMBED_DIM} embedding values, got {}",
                data.len()
            )));
        }

        Ok(data[..WESPEAKER_EMBED_DIM].to_vec())
    }
}

/// Deterministic mock [`SpeakerEmbedder`] for unit tests.
#[cfg(test)]
pub mod mock {
    use std::collections::VecDeque;

    use super::*;

    pub struct ScriptedEmbedder {
        responses: VecDeque<Result<Vec<f32>, String>>,
    }

    impl ScriptedEmbedder {
        pub fn new(responses: Vec<Result<Vec<f32>, String>>) -> Self {
            Self {
                responses: responses.into(),
            }
        }
    }

    impl SpeakerEmbedder for ScriptedEmbedder {
        fn embed(&mut self, _samples_f32: &[f32]) -> Result<Vec<f32>, SpeakerError> {
            match self.responses.pop_front() {
                Some(Ok(vec)) => Ok(vec),
                Some(Err(msg)) => Err(SpeakerError::Inference(msg)),
                None => Err(SpeakerError::Inference("no scripted embedding left".into())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_similarity_handles_identical_orthogonal_and_degenerate_vectors() {
        assert!((cosine_similarity(&[1.0, 2.0], &[2.0, 4.0]) - 1.0).abs() < 1e-6);
        assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
        assert!((cosine_similarity(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-6);
        assert_eq!(cosine_similarity(&[], &[]), 0.0);
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), 0.0);
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
    }

    #[test]
    fn registry_assigns_persistent_ids_and_updates_centroids() {
        let mut registry = SpeakerRegistry::new(SpeakerRegistryConfig {
            similarity_threshold: 0.70,
            min_embed_ms: 1_000,
            max_speakers: 8,
        });

        let first = registry.assign(&[1.0, 0.0, 0.0], 2_000).unwrap();
        assert_eq!(first.speaker_id, "SPEAKER_00");
        assert!(first.is_new);
        assert!(first.centroid_updated);

        let second = registry.assign(&[0.0, 1.0, 0.0], 1_500).unwrap();
        assert_eq!(second.speaker_id, "SPEAKER_01");
        assert!(second.is_new);

        let repeat = registry.assign(&[0.95, 0.1, 0.0], 1_200).unwrap();
        assert_eq!(repeat.speaker_id, "SPEAKER_00");
        assert!(!repeat.is_new);
        assert!(repeat.centroid_updated);
        assert!(repeat.similarity >= 0.70);
        assert_eq!(registry.len(), 2);
    }

    #[test]
    fn registry_does_not_seed_or_update_on_short_clips() {
        let mut registry = SpeakerRegistry::new(SpeakerRegistryConfig {
            similarity_threshold: 0.70,
            min_embed_ms: 1_000,
            max_speakers: 8,
        });

        // No speakers yet and clip is too short -> None.
        assert!(registry.assign(&[1.0, 0.0], 400).is_none());
        assert!(registry.is_empty());

        // Seed SPEAKER_00 with a clean clip.
        let seeded = registry.assign(&[1.0, 0.0], 1_500).unwrap();
        assert_eq!(seeded.speaker_id, "SPEAKER_00");

        // Short clip with a different voice falls back to closest without creating SPEAKER_01.
        let short = registry.assign(&[0.0, 1.0], 300).unwrap();
        assert_eq!(short.speaker_id, "SPEAKER_00");
        assert!(!short.is_new);
        assert!(!short.centroid_updated);
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn registry_respects_max_speakers_cap() {
        let mut registry = SpeakerRegistry::new(SpeakerRegistryConfig {
            similarity_threshold: 0.90,
            min_embed_ms: 500,
            max_speakers: 2,
        });

        assert_eq!(
            registry.assign(&[1.0, 0.0, 0.0], 1_000).unwrap().speaker_id,
            "SPEAKER_00"
        );
        assert_eq!(
            registry.assign(&[0.0, 1.0, 0.0], 1_000).unwrap().speaker_id,
            "SPEAKER_01"
        );

        let third = registry.assign(&[0.0, 0.0, 1.0], 1_000).unwrap();
        assert!(!third.is_new);
        assert!(!third.centroid_updated);
        assert_eq!(registry.len(), 2);
    }
}
