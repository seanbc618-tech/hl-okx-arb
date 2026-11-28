#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PY="$ROOT/venv/bin/python"
export PYTHONPATH="$ROOT"
cd "$ROOT"
cmd="${1:-help}"
shift || true
case "$cmd" in
  test)
    exec "$PY" -m pytest -q "$ROOT/tests" "$@"
    ;;
  accept)
    exec "$PY" -m paper.cli accept "$@"
    ;;
  paper)
    exec "$PY" -m paper.cli paper "$@"
    ;;
  backtest-btc)
    exec "$PY" -m paper.cli backtest-btc "$@"
    ;;
  rtt)
    exec "$PY" -m paper.cli rtt "$@"
    ;;
  help|--help|-h)
    echo "Usage: paper/run.sh {test|accept|paper|backtest-btc|rtt}"
    echo "  paper --duration-seconds N --interval-seconds S"
    echo "  backtest-btc --days 30"
    echo "Does not start a 24-hour run. Public APIs only. No keys."
    exit 0
    ;;
  *)
    echo "unknown command: $cmd" >&2
    exit 2
    ;;
esac
