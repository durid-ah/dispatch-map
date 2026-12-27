#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
MODELS_DIR="${MODELS_DIR:-$REPO_ROOT/performance/radio-transcriber/models}"

GREEN='\033[0;32m'
BLUE='\033[0;34m'
YELLOW='\033[0;33m'
RED='\033[0;31m'
NC='\033[0m'

log_info() { echo -e "${BLUE}[INFO]${NC} $1"; }
log_success() { echo -e "${GREEN}[SUCCESS]${NC} $1"; }
log_warn() { echo -e "${YELLOW}[WARN]${NC} $1" >&2; }
log_error() { echo -e "${RED}[ERROR]${NC} $1" >&2; }

ACTIVE_PART_FILE=""

cleanup_part() {
  if [ -n "$ACTIVE_PART_FILE" ] && [ -e "$ACTIVE_PART_FILE" ]; then
    rm -f "$ACTIVE_PART_FILE"
  fi
}

trap cleanup_part EXIT INT TERM

show_help() {
  cat << 'EOF'
Usage: ./scripts/fetch_transcriber_models.sh [model...|all]

Fetch and SHA-256-verify radio-transcriber model weights into MODELS_DIR
(default: performance/radio-transcriber/models).

Models:
  silero_vad.onnx          Silero VAD v5 ONNX model (default)
  ggml-base.en-q5_1.bin    Whisper base.en Q5_1 GGML weights (default)
  wespeaker.onnx           WeSpeaker ResNet34-LM speaker embedding ONNX model (default)
  ggml-small.en-q5_1.bin   Whisper small.en Q5_1 GGML weights (optional)
  all                      Fetch all four built-in models

When called with no arguments, fetches silero_vad.onnx, ggml-base.en-q5_1.bin, and wespeaker.onnx.
EOF
}

compute_sha256() {
  local file="$1"
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print tolower($1)}'
  elif command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print tolower($1)}'
  else
    log_error "Neither 'shasum' nor 'sha256sum' is available on PATH."
    return 1
  fi
}

resolve_model_url() {
  case "$1" in
    silero_vad.onnx)
      echo "${SILERO_VAD_URL:-https://github.com/snakers4/silero-vad/raw/v5.1.2/src/silero_vad/data/silero_vad.onnx}"
      ;;
    ggml-base.en-q5_1.bin)
      echo "${WHISPER_BASE_URL:-https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.en-q5_1.bin}"
      ;;
    ggml-small.en-q5_1.bin)
      echo "${WHISPER_SMALL_URL:-https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.en-q5_1.bin}"
      ;;
    wespeaker.onnx)
      echo "${WESPEAKER_URL:-https://huggingface.co/talatapp/wespeaker-voxceleb-resnet34-LM-onnx/resolve/main/wespeaker.onnx}"
      ;;
    *)
      return 1
      ;;
  esac
}

resolve_model_sha256() {
  case "$1" in
    silero_vad.onnx)
      echo "${SILERO_VAD_SHA256:-2623a2953f6ff3d2c1e61740c6cdb7168133479b267dfef114a4a3cc5bdd788f}"
      ;;
    ggml-base.en-q5_1.bin)
      echo "${WHISPER_BASE_SHA256:-4baf70dd0d7c4247ba2b81fafd9c01005ac77c2f9ef064e00dcf195d0e2fdd2f}"
      ;;
    ggml-small.en-q5_1.bin)
      echo "${WHISPER_SMALL_SHA256:-bfdff4894dcb76bbf647d56263ea2a96645423f1669176f4844a1bf8e478ad30}"
      ;;
    wespeaker.onnx)
      echo "${WESPEAKER_SHA256:-131700f06e0f4efa9283d66f504d84aaea8c279e81cba8c7784c14d180333c61}"
      ;;
    *)
      return 1
      ;;
  esac
}

fetch_model() {
  local name="$1"
  local url expected_sha target part actual_sha

  if ! url="$(resolve_model_url "$name")" || ! expected_sha="$(resolve_model_sha256 "$name")"; then
    log_error "Unknown model '$name'. Supported: silero_vad.onnx, ggml-base.en-q5_1.bin, wespeaker.onnx, ggml-small.en-q5_1.bin, all"
    return 1
  fi

  expected_sha="$(echo "$expected_sha" | tr '[:upper:]' '[:lower:]')"
  target="$MODELS_DIR/$name"
  part="$target.part.$$"

  if [ -f "$target" ]; then
    actual_sha="$(compute_sha256 "$target")"
    if [ "$actual_sha" = "$expected_sha" ]; then
      log_success "$name already present and verified (SHA-256: $actual_sha); skipping download."
      return 0
    fi
    log_warn "$name exists at '$target' with mismatched SHA-256 ($actual_sha != $expected_sha); re-downloading."
  fi

  mkdir -p "$MODELS_DIR"
  ACTIVE_PART_FILE="$part"
  rm -f "$part"

  log_info "Downloading $name from $url ..."
  curl -fL --progress-bar "$url" -o "$part"

  actual_sha="$(compute_sha256 "$part")"
  if [ "$actual_sha" != "$expected_sha" ]; then
    log_error "SHA-256 mismatch for $name: expected $expected_sha, got $actual_sha"
    rm -f "$part"
    ACTIVE_PART_FILE=""
    return 1
  fi

  mv -f "$part" "$target"
  ACTIVE_PART_FILE=""
  log_success "Verified and installed $name -> $target (SHA-256: $actual_sha)"
}

main() {
  local requested=()

  for arg in "$@"; do
    case "$arg" in
      -h|--help|help)
        show_help
        return 0
        ;;
      all)
        requested+=("silero_vad.onnx" "ggml-base.en-q5_1.bin" "wespeaker.onnx" "ggml-small.en-q5_1.bin")
        ;;
      *)
        requested+=("$arg")
        ;;
    esac
  done

  if [ ${#requested[@]} -eq 0 ]; then
    requested=("silero_vad.onnx" "ggml-base.en-q5_1.bin" "wespeaker.onnx")
  fi

  for model in "${requested[@]}"; do
    fetch_model "$model"
  done
}

main "$@"
