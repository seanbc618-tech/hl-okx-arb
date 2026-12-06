#!/usr/bin/env bash
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
cd "$(dirname "$0")/.."
if [[ "${1:-}" == test ]]; then
  shift
  exec cargo test --workspace --locked "$@"
fi
exec cargo run --quiet --locked -- "$@"
