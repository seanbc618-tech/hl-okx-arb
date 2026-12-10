# Meridian (`meridian-arb`)

**English** | [简体中文](README.zh-CN.md)

**Meridian** is a pure-Rust, read-only **global multi-asset arbitrage operating system** — spanning discovery, mark-to-market basis backtesting, zero-lookahead walk-forward OOS research, institutional scoring, and L2 pre-trade verification across **40 crypto & RWA (tokenized US equities, ETFs, commodities, FX) venues worldwide**.

> **Zero-Risk Guarantee**: Public market data APIs only · Zero API keys · Zero live order submission (`orders_submitted: false`) · Zero production `.unwrap()` / `.expect()` · `343/343` offline workspace tests passing.

---

## Highlights

- **40 Global Venues (~21,400+ Live Quotes)**: Unified across fiat-USD spot, offshore CEX spot & perpetuals, on-chain perp DEXs, and RWA tokenized equity/commodity venues behind a single pluggable `GlobalVenueAdapter` trait and declarative `venue_registry!`.
- **True Hourly Basis + Settled Funding MTM**: Full-coverage 60–90 day historical engines across **35 funding-carry venues** and **32 hourly candle basis-MTM venues** — supporting 13-venue **Crypto Spot-Perp Cash & Carry** (including 5 bps taker `mexc_spot`, `bingx_spot`, & fiat-USD `coinbase_spot` / `bitfinex_spot` / `cryptocom_spot`, strictly Spot-long-only) and cross-venue Perp-Perp / RWA spreads.
- **Zero-Lookahead Walk-Forward, Risk-Parity (`inv-vol`), Regime & Persistence Gating**: Rolling out-of-sample portfolio simulation (`--carry-over` delta-turnover fees, exact water-filling `--weight-mode inv-vol`, causal `--min-entry-basis-bps`, `--min-persistence-pct`, `--max-pair-corr`), AR(1) funding half-life & regime classification (`global-regime`), synchronized hourly MTM correlation (`global-correlation`), and a 4-pillar Tier A / B / C scorer.
- **One-Command Institutional Desk Cycle (`global-cycle`) & Automated Alerts (`global-alerts`)**: Chains Scorecard → Walk-Forward OOS → Basis Portfolio → Scenario + Stablecoin Depeg Stress (`global-stress`) → Hourly MTM Correlation (`global-correlation`) → Live L2 Preflight → Dual-Gated Rebalance → 6-Pillar Desk Brief (`global-desk-brief`) → Threshold Alerts (`global-alerts --fail-on-critical`) into one atomic, **19-file byte-identical** replayable `run_*` directory.
- **Locked Legacy Parity**: Fully preserves the original 24h-validated Hyperliquid × OKX deterministic paper-trading, L2 replay, and stress-testing suite in strict isolation.

---

## Architecture

Unidirectional, cleanly decoupled layers — adding a new exchange touches **one adapter file** and **one line in `venue_registry!`**:

```mermaid
flowchart LR
    subgraph Adapters["40 Global Venue Adapters (crates/hl-okx-core/src/global/venues/)"]
        SPOT["Crypto Spot (13 — Long-Only Cash & Carry)\nFiat USD: Coinbase · Kraken · Bitfinex · Crypto.com\nUSDT: MEXC (5 bps) · Binance · OKX · Bybit · Gate · Bitget · KuCoin · BingX · HTX"]
        CEX["CEX Perps (16)\nBinance · OKX · Bybit · Bitget · Gate · HTX\nKraken · KuCoin · MEXC · BingX · Crypto.com · WOO X\nDeribit · Bitfinex · WhiteBIT · WEEX"]
        DEX["On-Chain Perp DEXs (7)\nHyperliquid · Lighter · Extended · dYdX\nParadex · Aster · Backpack"]
        RWA["RWA & Tokenized Equities (4)\nOndo Perp · Ondo Spot\nHL HIP-3 (xyz) · Ostium"]
    end

    subgraph Core["Pure Zero-IO Domain & Risk"]
        Model["model.rs\nCanonical symbols & blacklist"]
        Risk["risk.rs & scoring.rs\nComparability & L2 net edge"]
    end

    subgraph Engines["Decoupled Research & Planning Engines"]
        Live["scan · watch · shadow\nLive discovery & L2 replay"]
        Hist["carry · basis_carry · *_matrix\n60–90d settled funding + hourly MTM"]
        Port["portfolio · basis_portfolio · walk_forward\nSplit-cap allocation & OOS folds"]
        Ops["scorecard · preflight · rebalance\nTier A/B/C & live L2 trade gating"]
    end

    CLI["Thin CLI (hl-okx-cli)\nglobal-* & legacy paper/replay"]

    Adapters --> Model --> Risk
    Risk --> Live & Hist
    Hist --> Port --> Ops
    Live & Ops --> CLI
```

Deep engineering notes live in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md).

---

## Quick Start

Requires **Rust 1.88+** (verified on `rustc 1.100.1`). Run all commands from the repository root.

```bash
# 1. Offline verification (343 tests, zero network, frozen archives untouched)
cargo test --workspace --locked
cargo run -p hl-okx-arb --locked -- global-doctor
./paper/run.sh doctor

# 2. Inspect all 40 registered venues and capability matrix (add --probe-rtt for live latency)
cargo run -p hl-okx-arb --locked -- global-venues

# 3. Live 40-venue spread scan with L2 order-book depth verification
cargo run -p hl-okx-arb --locked -- global-scan --verify-top 15 --notional-usd 10000 --reports-dir /tmp/global-scan

# 4. 60-day hourly MTM + settled funding matrix across crypto or RWA assets
cargo run -p hl-okx-arb --locked -- global-basis-matrix \
  --assets BTC,ETH,SOL --days 60 --notional-usd 10000 --reports-dir /tmp/basis-60d

# 5. Offline walk-forward OOS + Tier A/B/C institutional scorecard
cargo run -p hl-okx-arb --locked -- global-walk-forward \
  --archive-file /tmp/basis-60d/global_basis_matrix.json \
  --train-days 14 --test-days 14 --carry-over --rank-by funding-apr --reports-dir /tmp/wf-60d
cargo run -p hl-okx-arb --locked -- global-scorecard \
  --archive-file /tmp/basis-60d/global_basis_matrix.json --reports-dir /tmp/scorecard-60d

# 6. One-command closed-loop desk cycle (Scorecard -> OOS -> Portfolio -> Stress -> Correlation -> Live L2 Preflight -> Gated Rebalance -> 6-Pillar Desk Brief)
cargo run -p hl-okx-arb --locked -- global-cycle \
  --archive-file /tmp/basis-60d/global_basis_matrix.json \
  --capital-usd 100000 --max-long-venue-pct 35 --max-short-venue-pct 25 \
  --min-persistence-pct 75 --min-entry-basis-bps 0.0 \
  --min-live-apr-pct 2.0 --min-live-exec-spread-bps -3.0 \
  --reports-dir /tmp/global-cycle
```

---

## Venue Coverage Matrix

| Category | Venues | Live Quotes & L2 | Historical Carry (35) | Historical Basis MTM (32) |
| --- | --- | :---: | :---: | :---: |
| **Fiat-USD Crypto Spot** | `coinbase_spot`, `bitfinex_spot`, `cryptocom_spot`, `kraken_spot` | Yes | Yes (4 — zero funding) | Yes (3 — `coinbase`, `bitfinex`, `cryptocom`; Kraken OHLC ~30d) |
| **Offshore USDT Spot** | `mexc_spot` (5 bps), `binance_spot`, `okx_spot`, `bybit_spot`, `gate_spot`, `bitget_spot`, `kucoin_spot`, `bingx_spot`, `htx_spot` | Yes | Yes (9 — zero funding) | Yes (9 — HTX Spot ≤83d) |
| **CEX Perps** | `binance_perp`, `okx_perp`, `bybit_perp`, `bitget_perp`, `gate_perp`, `htx_perp`, `cryptocom_perp`, `woo_perp`, `kraken_perp`, `kucoin_perp`, `mexc_perp`, `bingx_perp`, `deribit_perp` | Yes | Yes (13) | Yes (12 — Deribit carry-only) |
| **CEX Perps (Discovery)** | `bitfinex_perp`, `whitebit_perp`, `weex_perp` | Yes | — | — |
| **Perp DEXs** | `hl_perp`, `lighter`, `extended_perp`, `dydx_perp`, `backpack_perp`, `aster` | Yes | Yes (6) | Yes (6) |
| **Perp DEX (Discovery)** | `paradex` | Yes | — | — |
| **RWA / Tokenized** | `ondo_spot`, `ondo_perp`, `hl_hip3_xyz`, `ostium` | Yes | Yes (3 — `ondo_spot`, `ondo_perp`, `hl_hip3_xyz`) | Yes (2 — `ondo_spot`, `hl_hip3_xyz`) |

---

## CLI Command Reference

### Global Arbitrage OS (`cargo run -p hl-okx-arb --locked -- <cmd>`)

| Command | Mode | Purpose |
| --- | :---: | --- |
| `global-doctor` | Offline | 6-check offline architectural audit, including settlement quotes and spot-short safety |
| `global-venues` | Offline / Live | List 40-venue capability table; optional concurrent `--probe-rtt` |
| `global-scan` | Live | Discover cross-venue spreads & verify top candidates against live L2 depth |
| `global-watch` / `global-watch-report` | Live / Offline | Record multi-poll live L2 persistence JSONL & aggregate session reports |
| `global-shadow` | Offline | Deterministic L2 shadow portfolio replay with split caps & sticky drawdown circuit |
| `global-carry` / `global-carry-matrix` / `global-portfolio` | Live / Offline | Settled historical funding-carry backtest, matrix scan & split-cap portfolio |
| `global-basis-carry` / `global-basis-matrix` / `global-basis-portfolio` | Live / Offline | Unit-matched hourly price basis MTM + settled funding backtest & allocator |
| `global-walk-forward` | Offline | Zero-lookahead rolling train/test OOS evaluation with `--carry-over` turnover fees |
| `global-scorecard` | Offline | 4-pillar Tier A / B / C institutional quality ranking |
| `global-preflight` | Live | Exact-notional L2 pre-trade verifier for target portfolio pairs |
| `global-rebalance` | Offline | Risk-reducing-first read-only rebalance planner with live APR, breakeven & L2 entry-basis gates |
| `global-stress` | Offline | Institutional shock suite (funding haircut/inversion, 50–200 bps basis blowout, 50–200 bps cross-quote stablecoin depeg, 2–3× cost, custody default, 1h/24h/168h tails) |
| `global-correlation` | Offline | Synchronized hourly MTM return correlation matrix, `N_eff` effective independent bets & redundancy alerts |
| `global-regime` | Offline | Settled funding AR(1) mean-reversion half-life, sign-flip rate, breakeven safety ratio & Structural/Persistent/Spiky classification |
| `global-desk-brief` | Offline | Synthesize Scorecard, Walk-Forward, Stress, Correlation, Preflight & Rebalance into a 6-pillar executive tearsheet |
| `global-alerts` | Offline | Machine-readable threshold monitoring (`ok`/`warn`/`critical`, optional `--fail-on-critical` CI exit code) over cycle or pillar JSON reports |
| `global-paper` / `global-paper-report` | Live / Offline | 7×24 multi-venue read-only paper-trading daemon (PID lock, atomic resume, L2 entry/exit VWAP, sticky 8% hard circuit, bit-identical `--replay-snapshots`) & offline diagnostic tearsheet |
| `global-cycle` | Live / Offline | One-command 9-stage institutional desk cycle (19 files) with byte-identical `--offline-preflight` replay |

### Legacy Hyperliquid × OKX Paper & Replay Suite (`./paper/run.sh <cmd>`)

| Command | Purpose |
| --- | --- |
| `doctor` / `config-check` / `accept` / `stress-l2` | 5-check offline preflight, config validation, deterministic paper acceptance & 6 L2 stress tests |
| `paper` / `paper-report` | Locked 24h-verified HL × OKX paper loop (`paper/config.yaml`) & hourly diagnostic report |
| `snapshots-inspect` / `snapshots-pack` / `replay-l2` | Offline L2 recording audit, session packing & multi-strategy / threshold-grid replay |
| `backtest-*` / `backtest-compare` / `archive-inspect` | Historical parity backtests against frozen `backtest/data/` archives |

See [docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md), [STRATEGY.md](STRATEGY.md), and [PLAN.md](PLAN.md) for exhaustive flags and locked legacy specifications.

---

## Safety Redlines

- **Read-only public APIs only**: Never reads, stores, or prints API keys; never places live orders.
- **Hard-coded blacklist**: Rejects `SKHYNIX` / `SKHX` / `SKHY` and wrapped aliases (`CSOP*2L/2S`, `NCSK*2USD`, `*STOCK`) across every venue adapter.
- **No synthetic fabrication**: Venues without clean fixed-interval settlement histories are excluded from historical carry/basis rather than approximated.
- **Fail-closed risk gates**: Stale quotes, duplicate scan keys, missing live APR, or hard circuit breakers (`8%`, no programmatic reset) fail closed.
- **Frozen baseline protection**: `backtest/data/`, `paper/reports/`, `research/*.json`, and `paper/config.yaml` are strictly read-only.

Meridian is frozen at **42 global venues**. The offline suite passes **333 tests**. Use `--max-quote-mismatch-pct` to cap cross-quote exposure against total capital and `--min-regime` to filter by funding regime.
