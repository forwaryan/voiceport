#!/bin/bash
set -euo pipefail
project_directory="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$project_directory"

workspace_tests() { cargo test --workspace --all-targets --locked; }
format_check() { cargo fmt --all -- --check; }
strict_clippy() { cargo clippy --workspace --all-targets --locked -- -D warnings; }
streaming_tests() { python3 -I -S -B -m unittest discover -s Tests/StreamingTests -v; }

# Keep the original full sequence for local and release callers. CI owns both
# process groups and can run the checks that do not need the build directory.
case "$#:${1-}" in
    0:) workspace_tests; format_check; strict_clippy; streaming_tests ;;
    1:--test-and-clippy) workspace_tests; strict_clippy ;;
    1:--fmt-and-streaming) format_check; streaming_tests ;;
    *) printf 'Usage: bash scripts/test_rust.sh [--test-and-clippy | --fmt-and-streaming]\n' >&2; exit 2 ;;
esac
