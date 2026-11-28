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
  backtest)
    exec "$PY" -m paper.cli backtest "$@"
    ;;
  backtest-universe)
    exec "$PY" -m paper.cli backtest-universe "$@"
    ;;
  list-strategies)
    exec "$PY" -m paper.cli list-strategies "$@"
    ;;
  stress-alt-basis)
    exec "$PY" -m paper.cli stress-alt-basis "$@"
    ;;
  stress-alt-intrabar)
    exec "$PY" -m paper.cli stress-alt-intrabar "$@"
    ;;
  rtt)
    exec "$PY" -m paper.cli rtt "$@"
    ;;
  help|--help|-h)
    echo "Usage: paper/run.sh {test|accept|paper|backtest|backtest-universe|backtest-btc|list-strategies|stress-alt-basis|stress-alt-intrabar|rtt}"
    echo "  list-strategies"
    echo "  backtest --strategy hl_okx_basis --coin ETH"
    echo "  backtest-universe --days 90"
    echo "  backtest --strategy funding_carry"
    echo "  backtest --strategy patient_funding_carry"
    echo "  paper --strategy NAME --duration-seconds N --interval-seconds S"
    echo "  backtest-btc --days 30"
    echo "Paper/backtest only. Public data. No keys. Does not start a 24-hour run."
    exit 0
    ;;
  *)
    echo "unknown command: $cmd" >&2
    exit 2
    ;;
esac
