//! Model provisioning (Silero VAD and Whisper weights).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::info;

const HASH_CHUNK_BYTES: usize = 64 * 1024;

/// Error returned while verifying or downloading a model artifact.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("model path '{}' does not have a valid filename", path.display())]
    InvalidFilename { path: PathBuf },
    #[error(
        "missing model file '{}' and AUTO_DOWNLOAD_MODELS is disabled \
         (run './run-dev.sh transcriber:models', set AUTO_DOWNLOAD_MODELS=true, \
         or set WHISPER_MODEL_PATH / VAD_MODEL_PATH)",
        path.display()
    )]
    MissingAutoDownloadDisabled { path: PathBuf },
    #[error(
        "missing custom model file '{}' (set WHISPER_MODEL_PATH / VAD_MODEL_PATH to an \
         existing file or run './run-dev.sh transcriber:models' for built-in weights)",
        path.display()
    )]
    MissingCustomModel { path: PathBuf },
    #[error("model path '{}' is not a regular file", path.display())]
    NotRegularFile { path: PathBuf },
    #[error("custom model file '{}' is empty", path.display())]
    EmptyCustomModel { path: PathBuf },
    #[error(
        "corrupt model file '{}': expected SHA-256 {expected}, got {actual} \
         (delete the file or run './run-dev.sh transcriber:models')",
        path.display()
    )]
    CorruptModel {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    #[error(
        "downloaded model checksum mismatch from '{url}': expected SHA-256 {expected}, got {actual}"
    )]
    DownloadChecksumMismatch {
        url: String,
        expected: String,
        actual: String,
    },
    #[error("failed to download model from '{url}': HTTP {status}")]
    HttpStatus { url: String, status: StatusCode },
    #[error("failed to download model from '{url}': {source}")]
    Http {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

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
pub async fn ensure_model_file(path: &Path, auto_download: bool) -> Result<(), ModelError> {
    ensure_model_file_with(path, auto_download, |name| {
        lookup_known_model(name).map(ModelSource::from)
    })
    .await
}

/// Ensure a model artifact exists at `path`, resolving built-in sources via `lookup`.
pub async fn ensure_model_file_with<F>(
    path: &Path,
    auto_download: bool,
    lookup: F,
) -> Result<(), ModelError>
where
    F: Fn(&str) -> Option<ModelSource>,
{
    let filename =
        path.file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| ModelError::InvalidFilename {
                path: path.to_path_buf(),
            })?;

    let known = lookup(filename);
    match tokio::fs::metadata(path).await {
        Ok(meta) => verify_existing_model(path, &meta, known.as_ref()).await,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => match (known, auto_download) {
            (Some(source), true) => download_and_verify(path, &source).await,
            (Some(_), false) => Err(ModelError::MissingAutoDownloadDisabled {
                path: path.to_path_buf(),
            }),
            (None, _) => Err(ModelError::MissingCustomModel {
                path: path.to_path_buf(),
            }),
        },
        Err(source) => Err(ModelError::Io {
            context: format!("model path '{}' is not accessible", path.display()),
            source,
        }),
    }
}

async fn verify_existing_model(
    path: &Path,
    meta: &std::fs::Metadata,
    known: Option<&ModelSource>,
) -> Result<(), ModelError> {
    if !meta.is_file() {
        return Err(ModelError::NotRegularFile {
            path: path.to_path_buf(),
        });
    }

    match known {
        Some(source) => {
            let actual = sha256_file(path).await?;
            if !actual.eq_ignore_ascii_case(&source.sha256) {
                return Err(ModelError::CorruptModel {
                    path: path.to_path_buf(),
                    expected: source.sha256.clone(),
                    actual,
                });
            }
        }
        None => {
            if meta.len() == 0 {
                return Err(ModelError::EmptyCustomModel {
                    path: path.to_path_buf(),
                });
            }
        }
    }
    Ok(())
}

async fn download_and_verify(path: &Path, source: &ModelSource) -> Result<(), ModelError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|source| ModelError::Io {
                context: format!("failed to create model directory '{}'", parent.display()),
                source,
            })?;
    }

    let part_path = part_file_path(path);
    info!(
        path = %path.display(),
        url = %source.url,
        "downloading model artifact"
    );

    let result = stream_download_to_part(&source.url, &source.sha256, &part_path).await;
    match result {
        Ok(bytes_written) => {
            if let Err(err) = tokio::fs::rename(&part_path, path).await {
                let _ = tokio::fs::remove_file(&part_path).await;
                return Err(ModelError::Io {
                    context: format!(
                        "failed to rename downloaded model '{}' to '{}'",
                        part_path.display(),
                        path.display()
                    ),
                    source: err,
                });
            }
            info!(
                path = %path.display(),
                bytes = bytes_written,
                sha256 = %source.sha256,
                "model artifact downloaded and verified"
            );
            Ok(())
        }
        Err(err) => {
            let _ = tokio::fs::remove_file(&part_path).await;
            Err(err)
        }
    }
}

async fn stream_download_to_part(
    url: &str,
    expected_sha256: &str,
    part_path: &Path,
) -> Result<u64, ModelError> {
    let client = reqwest::Client::new();
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|source| ModelError::Http {
            url: url.to_string(),
            source,
        })?;

    let status = response.status();
    if !status.is_success() {
        return Err(ModelError::HttpStatus {
            url: url.to_string(),
            status,
        });
    }

    let mut file = tokio::fs::File::create(part_path)
        .await
        .map_err(|source| ModelError::Io {
            context: format!(
                "failed to create partial model file '{}'",
                part_path.display()
            ),
            source,
        })?;

    let mut hasher = Sha256::new();
    let mut stream = response.bytes_stream();
    let mut total_bytes: u64 = 0;

    while let Some(chunk_res) = stream.next().await {
        let chunk = chunk_res.map_err(|source| ModelError::Http {
            url: url.to_string(),
            source,
        })?;
        file.write_all(&chunk)
            .await
            .map_err(|source| ModelError::Io {
                context: format!(
                    "failed writing partial model file '{}'",
                    part_path.display()
                ),
                source,
            })?;
        hasher.update(&chunk);
        total_bytes += chunk.len() as u64;
    }

    file.flush().await.map_err(|source| ModelError::Io {
        context: format!(
            "failed flushing partial model file '{}'",
            part_path.display()
        ),
        source,
    })?;
    drop(file);

    let actual_sha256 = encode_lower_hex(&hasher.finalize());
    if !actual_sha256.eq_ignore_ascii_case(expected_sha256) {
        return Err(ModelError::DownloadChecksumMismatch {
            url: url.to_string(),
            expected: expected_sha256.to_string(),
            actual: actual_sha256,
        });
    }

    Ok(total_bytes)
}

fn part_file_path(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(format!(".part.{}", std::process::id()));
    PathBuf::from(os)
}

async fn sha256_file(path: &Path) -> Result<String, ModelError> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|source| ModelError::Io {
            context: format!("failed to open model file '{}' for hashing", path.display()),
            source,
        })?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf).await.map_err(|source| ModelError::Io {
            context: format!("failed to read model file '{}'", path.display()),
            source,
        })?;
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

    #[tokio::test]
    async fn missing_known_model_with_auto_download_disabled_fails_fast() {
        let dir = TestDir::new("missing-no-download");
        let path = dir.path().join("nested").join("silero_vad.onnx");

        let err = ensure_model_file_with(&path, false, |name| {
            (name == "silero_vad.onnx").then(|| ModelSource {
                url: "http://127.0.0.1:0/unused".to_string(),
                sha256: ABC_SHA256.to_string(),
            })
        })
        .await
        .unwrap_err();

        let msg = format!("{err:#}");
        assert!(
            msg.contains("./run-dev.sh transcriber:models"),
            "unexpected error: {msg}"
        );
        assert!(
            msg.contains("AUTO_DOWNLOAD_MODELS=true"),
            "unexpected error: {msg}"
        );
        assert!(
            msg.contains("WHISPER_MODEL_PATH"),
            "unexpected error: {msg}"
        );
        assert!(!path.exists());
        assert!(!dir.path().join("nested").exists());
    }

    #[tokio::test]
    async fn missing_unknown_filename_fails_fast_even_when_auto_download_enabled() {
        let dir = TestDir::new("missing-unknown");
        let path = dir.path().join("custom-unlisted.bin");

        for auto_download in [true, false] {
            let err = ensure_model_file_with(&path, auto_download, |_| None)
                .await
                .unwrap_err();
            let msg = format!("{err:#}");
            assert!(
                msg.contains("./run-dev.sh transcriber:models"),
                "auto_download={auto_download}: {msg}"
            );
            assert!(
                msg.contains("WHISPER_MODEL_PATH"),
                "auto_download={auto_download}: {msg}"
            );
        }

        let err = ensure_model_file_with(Path::new("/"), true, |_| None)
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("valid filename"));
    }

    async fn spawn_http_once(
        status_line: &str,
        body: Vec<u8>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let status_line = status_line.to_string();

        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                let n = socket.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&tmp[..n]);
                if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }

            let headers = format!(
                "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
            socket.flush().await.unwrap();
            let _ = socket.shutdown().await;
        });

        (format!("http://{addr}/model.bin"), handle)
    }

    #[tokio::test]
    async fn downloads_missing_known_model_atomically_and_verifies_sha256() {
        let dir = TestDir::new("download-ok");
        let target_dir = dir.path().join("nested").join("models");
        let path = target_dir.join("silero_vad.onnx");
        let (url, server) = spawn_http_once("200 OK", b"abc".to_vec()).await;

        ensure_model_file_with(&path, true, |name| {
            (name == "silero_vad.onnx").then(|| ModelSource {
                url: url.clone(),
                sha256: ABC_SHA256.to_string(),
            })
        })
        .await
        .unwrap();

        server.await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"abc");
        let entries: Vec<_> = std::fs::read_dir(&target_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["silero_vad.onnx".to_string()]);
    }

    #[tokio::test]
    async fn download_sha256_mismatch_removes_part_file_and_does_not_create_target() {
        let dir = TestDir::new("download-mismatch");
        let path = dir.path().join("silero_vad.onnx");
        let (url, server) = spawn_http_once("200 OK", b"wrong-payload".to_vec()).await;

        let err = ensure_model_file_with(&path, true, |name| {
            (name == "silero_vad.onnx").then(|| ModelSource {
                url: url.clone(),
                sha256: ABC_SHA256.to_string(),
            })
        })
        .await
        .unwrap_err();

        server.await.unwrap();
        let msg = format!("{err:#}");
        assert!(msg.contains("checksum mismatch"), "unexpected error: {msg}");
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn download_http_error_status_removes_part_file_and_fails() {
        let dir = TestDir::new("download-http-error");
        let path = dir.path().join("silero_vad.onnx");
        let (url, server) = spawn_http_once("404 Not Found", b"not found".to_vec()).await;

        let err = ensure_model_file_with(&path, true, |name| {
            (name == "silero_vad.onnx").then(|| ModelSource {
                url: url.clone(),
                sha256: ABC_SHA256.to_string(),
            })
        })
        .await
        .unwrap_err();

        server.await.unwrap();
        let msg = format!("{err:#}");
        assert!(msg.contains("404"), "unexpected error: {msg}");
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn ensure_model_file_uses_builtin_manifest_and_fails_fast_when_missing() {
        let dir = TestDir::new("wrapper-smoke");
        let path = dir.path().join("silero_vad.onnx");

        let err = ensure_model_file(&path, false).await.unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("./run-dev.sh transcriber:models"),
            "unexpected error: {msg}"
        );
    }
}
