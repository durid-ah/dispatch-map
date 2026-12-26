#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$REPO_ROOT"

# Color formatting
GREEN='\033[0;32m'
BLUE='\033[0;34m'
RED='\033[0;31m'
NC='\033[0m' # No Color

log_info() { echo -e "${BLUE}[INFO]${NC} $1"; }
log_success() { echo -e "${GREEN}[SUCCESS]${NC} $1"; }
log_error() { echo -e "${RED}[ERROR]${NC} $1" >&2; }

show_help() {
  cat << EOF
Usage: ./run-dev.sh <command> [args...]

Development Commands:
  api                  Run FastAPI in dev mode (packages/api)
  web                  Run the Vite frontend (packages/web)
  consumer             Run the Rust dispatch consumer (performance/dispatch-consumer)
  transcriber          Run the Rust radio transcriber (performance/radio-transcriber)
  transcriber:models   Fetch and SHA-256-verify radio transcriber model weights
  diarizer             Run the Python WhisperX speaker diarizer (packages/radio-diarizer)
  docker               Run all services in Docker Compose (dev mode)

Spec-Driven Development (SDD) Commands:
  spec:check    Validate living spec structure, catalog sync, and source paths
  spec:export   Export OpenAPI schema from FastAPI offline
  spec:types    Export OpenAPI schema and regenerate frontend TypeScript types
  spec:verify   Run the full verification pipeline (specs, tests, typegen, build, lint)

Help:
  help          Show this help message

Examples:
  ./run-dev.sh api
  ./run-dev.sh transcriber:models
  ./run-dev.sh spec:check
  ./run-dev.sh spec:types
  ./run-dev.sh spec:verify
EOF
}

TARGET="${1:-help}"
shift || true

case "$TARGET" in
  api)
    log_info "Starting FastAPI dev server..."
    exec uv run fastapi dev packages/api/main.py "$@"
    ;;

  web)
    if [ ! -d "packages/web/node_modules" ]; then
      log_info "Installing web dependencies..."
      npm install --prefix packages/web
    fi
    log_info "Starting Vite frontend dev server..."
    exec npm run dev --prefix packages/web -- "$@"
    ;;

  consumer)
    log_info "Starting dispatch consumer (Rust)..."
    exec cargo run --manifest-path performance/Cargo.toml -p dispatch-consumer -- "$@"
    ;;

  transcriber|radio-transcriber)
    log_info "Starting radio-transcriber (Rust)..."
    cd performance/radio-transcriber
    exec cargo run -- "$@"
    ;;

  transcriber:models)
    exec "$REPO_ROOT/scripts/fetch_transcriber_models.sh" "$@"
    ;;

  diarizer|radio-diarizer)
    log_info "Starting radio-diarizer (WhisperX)..."
    exec uv run --project packages/radio-diarizer python packages/radio-diarizer/main.py "$@"
    ;;

  docker|compose)
    log_info "Starting Docker Compose development environment..."
    exec docker compose up "$@"
    ;;

  spec:check)
    log_info "Validating living specifications..."
    uv run python scripts/check_specs.py
    log_success "Living specifications validated successfully!"
    ;;

  spec:export)
    log_info "Exporting FastAPI OpenAPI JSON schema..."
    uv run python packages/api/export_openapi.py
    log_success "OpenAPI schema exported to packages/api/openapi.json"
    ;;

  spec:types)
    log_info "Exporting FastAPI OpenAPI schema..."
    uv run python packages/api/export_openapi.py
    log_info "Generating TypeScript types for web package..."
    npm run typegen --prefix packages/web
    log_success "TypeScript types regenerated in packages/web/src/types/api.generated.ts"
    ;;

  spec:verify)
    log_info "1/8: Validating living specifications..."
    uv run python scripts/check_specs.py
    log_info "2/8: Running Python API tests..."
    uv run python -m unittest discover packages/api/tests
    log_info "3/8: Running DB model contract tests..."
    uv run python -m unittest discover packages/db/tests
    log_info "4/8: Running Python consumer parser fixture tests..."
    uv run python -m unittest discover packages/dispatch-consumer/tests
    log_info "5/8: Running Python radio-diarizer unit tests..."
    uv run python -m unittest discover packages/radio-diarizer/tests
    log_info "6/8: Running Rust dispatch-consumer tests..."
    cargo test --manifest-path performance/Cargo.toml -p dispatch-consumer
    log_info "7/8: Checking OpenAPI schema & TypeScript contract sync..."
    uv run python packages/api/export_openapi.py
    npm run typegen:check --prefix packages/web
    log_info "8/8: Running frontend build & linter..."
    npm run build --prefix packages/web
    npm run lint --prefix packages/web
    echo ""
    log_success "All SDD verification gates passed successfully!"
    ;;

  help|-h|--help)
    show_help
    ;;

  *)
    log_error "Unknown command: '$TARGET'"
    echo ""
    show_help
    exit 1
    ;;
esac
