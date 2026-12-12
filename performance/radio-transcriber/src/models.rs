//! Model provisioning (Silero VAD and Whisper weights).

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

const HASH_CHUNK_BYTES: usize = 64 * 1024;

/// Built-in model artifact metadata with pinned download URL and SHA-256 checksum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownModel {
    pub filename: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
}

/// Resolved download URL and expected SHA-256 checksum for a model artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSource {
    pub url: String,
    pub sha256: String,
}

impl From<&KnownModel> for ModelSource {
    fn from(model: &KnownModel) -> Self {
        Self {
            url: model.url.to_string(),
            sha256: model.sha256.to_string(),
        }
    }
}

/// Built-in manifest of supported Silero VAD and Whisper GGML model weights.
pub const KNOWN_MODELS: &[KnownModel] = &[
    KnownModel {
        filename: "silero_vad.onnx",
        url:
            "https://github.com/snakers4/silero-vad/raw/v5.1.2/src/silero_vad/data/silero_vad.onnx",
        sha256: "2623a2953f6ff3d2c1e61740c6cdb7168133479b267dfef114a4a3cc5bdd788f",
    },
    KnownModel {
        filename: "ggml-base.en-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en-q5_1.bin",
        sha256: "4baf70dd0d7c4247ba2b81fafd9c01005ac77c2f9ef064e00dcf195d0e2fdd2f",
    },
    KnownModel {
        filename: "ggml-small.en-q5_1.bin",
        url: "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.en-q5_1.bin",
        sha256: "bfdff4894dcb76bbf647d56263ea2a96645423f1669176f4844a1bf8e478ad30",
    },
];

/// Look up a built-in model entry by its filename.
pub fn lookup_known_model(filename: &str) -> Option<&'static KnownModel> {
    KNOWN_MODELS.iter().find(|model| model.filename == filename)
}

/// Ensure a model artifact exists at `path` and passes verification, optionally
/// downloading missing built-in models when `auto_download` is `true`.
pub async fn ensure_model_file(path: &Path, auto_download: bool) -> Result<()> {
    ensure_model_file_with(path, auto_download, |name| {
        lookup_known_model(name).map(ModelSource::from)
    })
    .await
}

/// Ensure a model artifact exists at `path`, resolving built-in sources via `lookup`.
pub async fn ensure_model_file_with<F>(path: &Path, _auto_download: bool, lookup: F) -> Result<()>
where
    F: Fn(&str) -> Option<ModelSource>,
{
    let filename = path.file_name().and_then(|s| s.to_str()).with_context(|| {
        format!(
            "model path '{}' does not have a valid filename",
            path.display()
        )
    })?;

    let known = lookup(filename);
    let meta = tokio::fs::metadata(path)
        .await
        .with_context(|| format!("model path '{}' is not accessible", path.display()))?;
    if !meta.is_file() {
        bail!("model path '{}' is not a regular file", path.display());
    }

    match known {
        Some(source) => {
            let actual = sha256_file(path).await?;
            if !actual.eq_ignore_ascii_case(&source.sha256) {
                bail!(
                    "corrupt model file '{}': expected SHA-256 {}, got {} (delete the file or run './run-dev.sh transcriber:models')",
                    path.display(),
                    source.sha256,
                    actual
                );
            }
        }
        None => {
            if meta.len() == 0 {
                bail!("custom model file '{}' is empty", path.display());
            }
        }
    }
    Ok(())
}

async fn sha256_file(path: &Path) -> Result<String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("failed to open model file '{}' for hashing", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK_BYTES];
    loop {
        let n = file
            .read(&mut buf)
            .await
            .with_context(|| format!("failed to read model file '{}'", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_lower_hex(&hasher.finalize()))
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Known-good SHA-256 digest of b"abc" (NIST FIPS 180-4 test vector).
    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "radio-transcriber-models-test-{name}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lookup_known_model_resolves_builtin_manifest_entries() {
        assert_eq!(KNOWN_MODELS.len(), 3);

        for expected in [
            "silero_vad.onnx",
            "ggml-base.en-q5_1.bin",
            "ggml-small.en-q5_1.bin",
        ] {
            let model = lookup_known_model(expected)
                .unwrap_or_else(|| panic!("expected built-in model '{expected}'"));
            assert_eq!(model.filename, expected);
            assert!(
                model.url.starts_with("https://"),
                "unexpected URL for {expected}: {}",
                model.url
            );
            assert_eq!(model.sha256.len(), 64, "sha256 length for {expected}");
            assert!(
                model
                    .sha256
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "sha256 must be lowercase hex for {expected}: {}",
                model.sha256
            );
        }

        assert_eq!(lookup_known_model("custom-model.bin"), None);
    }

    #[tokio::test]
    async fn cached_known_model_with_matching_sha256_succeeds() {
        let dir = TestDir::new("cached-valid");
        let path = dir.path().join("silero_vad.onnx");
        std::fs::write(&path, b"abc").unwrap();

        ensure_model_file_with(&path, false, |name| {
            (name == "silero_vad.onnx").then(|| ModelSource {
                url: "http://127.0.0.1:0/unused".to_string(),
                sha256: ABC_SHA256.to_string(),
            })
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cached_known_model_with_mismatched_sha256_is_rejected() {
        let dir = TestDir::new("cached-corrupt");
        let path = dir.path().join("silero_vad.onnx");
        std::fs::write(&path, b"corrupt-bytes").unwrap();

        let err = ensure_model_file_with(&path, true, |name| {
            (name == "silero_vad.onnx").then(|| ModelSource {
                url: "http://127.0.0.1:0/unused".to_string(),
                sha256: ABC_SHA256.to_string(),
            })
        })
        .await
        .unwrap_err();

        let msg = format!("{err:#}");
        assert!(msg.contains("corrupt"), "unexpected error: {msg}");
        assert!(
            msg.contains("./run-dev.sh transcriber:models"),
            "unexpected error: {msg}"
        );
    }

    #[tokio::test]
    async fn existing_custom_non_empty_file_succeeds() {
        let dir = TestDir::new("custom-valid");
        let path = dir.path().join("my-custom-whisper.bin");
        std::fs::write(&path, b"custom-weights").unwrap();

        ensure_model_file_with(&path, false, |_| None)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn existing_custom_empty_file_and_directories_are_rejected() {
        let dir = TestDir::new("custom-invalid");

        let empty_custom = dir.path().join("empty-custom.bin");
        std::fs::write(&empty_custom, b"").unwrap();
        let err = ensure_model_file_with(&empty_custom, false, |_| None)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("empty"),
            "unexpected error: {err:#}"
        );

        let dir_custom = dir.path().join("custom-dir.bin");
        std::fs::create_dir(&dir_custom).unwrap();
        let err = ensure_model_file_with(&dir_custom, false, |_| None)
            .await
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file"),
            "unexpected error: {err:#}"
        );

        let dir_known = dir.path().join("silero_vad.onnx");
        std::fs::create_dir(&dir_known).unwrap();
        let err = ensure_model_file_with(&dir_known, false, |name| {
            (name == "silero_vad.onnx").then(|| ModelSource {
                url: "http://127.0.0.1:0/unused".to_string(),
                sha256: ABC_SHA256.to_string(),
            })
        })
        .await
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("regular file"),
            "unexpected error: {err:#}"
        );
    }
}
