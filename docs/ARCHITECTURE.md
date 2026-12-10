# Meridian (`meridian-arb`) — Rust Architecture

`crates/hl-okx-core` contains the market adapters, strategy plugins, paper engine, simulators, and report readers. `crates/hl-okx-cli` builds the `hl-okx-arb` binary and owns argument parsing and output-path validation. `./paper/run.sh` runs the binary from the repository root with locked dependencies. Its `test` shortcut runs the locked workspace test suite.

## Paper runtime

1. `paper::runtime` takes an exclusive run lock, loads any saved state, and starts a finite polling loop. A corrupt state or a saved strategy mismatch stops startup.
2. `paper::market::MarketCache` fetches public OKX and Hyperliquid L2 books, marks, funding and collateral metadata, plus USDC/USDT FX. It validates inputs and assembles market frames. An empty poll clears entry confirmation.
3. `paper::engine::Engine` settles observed funding, marks the portfolio and applies circuit breakers. `signals` and the strategy plugins evaluate entries and exits, `margin` checks collateral and sizes the hedge, and `paper::execution` walks the L2 books to simulate fills. A failed second leg triggers a simulated flatten attempt, with unresolved exposure tracked explicitly.
4. The runtime atomically replaces `state.json` through a synced same-directory temporary file. It writes `events.jsonl`, `equity.csv`, and `signals.csv`. With `--record-books`, it also appends versioned `snapshots.jsonl` frames at the engine input boundary. SIGINT and SIGTERM request orderly shutdown.

## Replay and diagnostics

The [CLI reference](CLI_REFERENCE.md) lists every subcommand and its options. `./paper/run.sh --help` shows the command inventory.

The CLI entry point in `crates/hl-okx-cli/src/main.rs` defines the command surface and dispatches to `commands/{backtest,paper,venues,ops}.rs`. Each command owns its argument handling and calls the core library. Shared output allocation and protected-path validation live in `paths.rs`.


`doctor` runs configuration validation, paper acceptance, six L2 stress scenarios, frozen BTC archive inspection, and protected-directory readability checks. It collects all five outcomes, reports the default paper lock as informational, and emits JSON to stdout. An explicit `--reports-dir` adds JSON and Markdown artifacts after destination validation.

| Input | Command | Result |
|---|---|---|
| One or more `snapshots.jsonl` files | `replay-l2` | The same engine replays sessions in timestamp order with optional inclusive time bounds. Entry confirmation resets between sessions. Strategy comparisons and tighter entry-gate sweeps use independent engine instances. |
| Paper configuration | `config-check` | Read-only configuration and risk validation. |
| Synthetic L2 scenarios | `stress-l2` | Six offline stress checks with optional report files. |
| Synthetic paper fixtures | `accept` | Deterministic paper engine acceptance. |
| Paper run directory | `paper-report` | Poll health, equity, signals, hourly diagnostics and optional multi-run comparison. |
| Public scan samples from `scan --watch` | `watch-report` | Offline spread distributions and clear streaks. Streaks break on missing or failed observations and at session boundaries. |
| Linear HL/OKX, cross-venue or FX archives | `archive-inspect` | Read-only coverage, schema and funding-cadence audit. |
| Hourly archives | `backtest` | Hourly-close simulation with the selected strategy. L2 replay uses recorded books. |

## Command map

| Subcommands | Responsibility |
|---|---|
| `help`, `list-strategies` | CLI usage and strategy discovery. |
| `paper`, `replay-l2` | Public market capture with simulated execution, and offline replay through the same engine. |
| `doctor`, `config-check`, `accept`, `stress-l2` | Offline configuration checks, deterministic engine acceptance and L2 stress. |
| `snapshots-pack`, `snapshots-inspect`, `archive-inspect` | L2 recording curation and read-only integrity and coverage checks for recorded streams and historical archives. Packing validates the full stream before atomically publishing a new file. |
| `paper-report`, `watch-report` | Offline log summaries. The former reports stop reasons and the latter aggregates persistence by session. |
| `scan`, `edge-search`, `rtt`, `research-snapshot` | Public market observation, edge diagnostics, endpoint timing and evidence capture. |
| `download`, `download-venue`, `download-fx` | Public history and conversion series written to explicit archive destinations. |
| `backtest`, `backtest-btc`, `backtest-universe`, `backtest-venues`, `backtest-compare` | Single-strategy, frozen BTC, cached universe and cross-venue historical simulation, plus side-by-side comparison across linear archives or a cross-venue archive directory. |
| `stress-alt-basis`, `stress-alt-intrabar` | Hourly close-fill stress and finer candle alignment checks. Intrabar uses frozen data by default and supports an explicit public fetch. |

Paper reports, snapshot inspection and watch reports use the same finite-sample percentile interpolation.

## Safety and risk

Values below are from [paper/config.yaml](../paper/config.yaml) and the shared caps in [risk.rs](../crates/hl-okx-core/src/risk.rs).

| Guard | Configuration or invariant |
|---|---|
| Capital, leverage, positions | USD 10,000 simulated starting capital, isolated margin, 2× default leverage, 3× hard cap, up to two concurrent symbols. |
| Circuit breakers | Soft drawdown 5%, hard drawdown 8%, daily loss 4% of capital, single-trade loss 0.8% of capital. Circuits persist across day rollover. Soft reset requires explicit review and an inactive hard circuit. |
| Holding limits | 24 h planned cap and 48 h hard cap. Patient funding carry has a separate review clock of up to 30 days and shares the capital and circuit limits. |
| Entry costs and gates | OKX 5 bps and HL 4.5 bps taker fees per leg, 19 bps round-trip. Major/alt slip buffers are 8/16 bps with 5 bps extra, yielding 32/40 bps basis entry gates. The major funding floor is 27 bps, with any tighter strategy floor applied. |
| Entry evidence | Two confirmations 3–15 s apart, 5 s quote/book freshness, 15 bps mark-to-mid divergence limit, 30 bps FX deviation limit, and OKX/HL funding blackouts of 30/5 s. Basis entry counts only the next known settlement on each venue if crossed by the planned hold, and rejects known OKX settlement intervals under 8 h. |
| Collateral and execution | Margin buffer is additive (`1 / leverage + 3 × MMR`). General depth requires 2× notional. SOL requires 3× within 2 bps. Second-leg send/fill deadlines are 2/3 s. |
| Strategy overrides | Shared caps constrain strategy parameters and refuse maker or risk-bypass options. Paper and L2 replay support the three neutral HL/OKX strategies. Replay grids can only tighten existing gates. |
| Public HTTP | Public market adapters, blocked auth-header prefixes and known private routes or HL request types, redirects disabled, 32 MiB response cap, and at most three attempts for selected transient statuses within the request timeout. No order submission. |
| Protected data | Frozen `backtest/data/`, `paper/reports/` historical artifacts, and `research/` are read-only. Generated Rust reports default to fresh directories under `paper/reports/rust/`. |
| Trading universe | BTC, ETH and SOL are enabled for paper by default. The secondary list is empty. The case-insensitive blacklist blocks `SKHY`, `SKHX`, `SKHYNIX` and the `SKHYNIX*` prefix family. |

`backtest-compare --venue-archive-dir` discovers coin and venue combinations from the archive directory. It excludes blacklisted coins and the locked HL/OKX pair, then runs each selected cross-venue strategy through the existing archive simulator before creating the comparison report.


## Global market scan

`global-scan` concurrently fetches public global venue snapshots and ranks indicative spreads, spot-long cash and carry, and perpetual funding differentials by canonical asset. Funding comparisons normalize the published rates per hour and retain the original settlement periods. The APR is indicative and uncompounded. A second stage caches public depth by market and checks both sides at the requested USD notional. Stablecoin depth uses public reference FX midpoints. Cross-currency first-stage spreads and closed-market RWA quotes carry explicit warnings.

The global scanner has one-way dependencies through the CLI, orchestration, and domain layers.

```mermaid
flowchart LR
  CLI[CLI] --> Scan[global/scan.rs]
  Scan --> Venues[global/venues adapters]
  Scan --> Scoring[global/scoring.rs]
  Scan --> Report[global/report.rs]
  Venues --> Model[global/model/]
  Scoring --> Model
  Report --> Scoring
  Scoring --> Util[global/venues/util.rs]
  Util --> Model
```

Each exchange family implements the public adapter trait and registers its constructor in `global/venues/mod.rs`. Scoring consumes snapshots and depth as data. Markdown rendering consumes scored results, and the report writer publishes both files together by renaming their staged directory. Lighter's public funding endpoint supplies 8-hour-normalized decimal rates, so hourly comparisons divide those values by eight.

The default registry covers sixteen venues. `ondo_perp`, `ondo_spot`, `hl_hip3`, `lighter`, `paradex`, `aster`, `ostium`, `hl_perp`, `okx_perp`, `bybit_perp`, `bitget_perp`, `gate_perp`, `dydx_perp`, `backpack_perp`, `kraken_perp`, and `deribit_perp` feed the same scanner and watch pipeline. OKX converts contract counts using confirmed instrument `ctVal` and leaves funding empty. Hyperliquid main publishes hourly rates. Bybit and Bitget use published settlement periods when available. Gate converts contract depth with its published multiplier. dYdX and Backpack use indicative discovery prices and fetch executable book levels during verification.



`global/watch/report.rs` runs the public scan on a timed schedule and records each poll as compact JSONL. The same accumulator reads those samples offline through `global-watch-report`. Persistence requires consecutive verified positive net observations within one session. Failed polls, missing candidates, and session boundaries break streaks. Offline validation completes before report allocation.


`global/risk.rs` compares raw oracle or index prices for matching quote currencies and USD/stablecoin crosses. It annotates Pre-IPO (`pre_ipo`) and commodity roll risks and computes fee breakeven from positive hourly funding and either the indicative spread or the verified L2 spread. `--max-index-diverge-bps` sets the warning threshold. `--clean-only` removes flagged comparability hazards and RWA market-hours warnings before L2 selection. Missing reference prices remain unknown, and a quote-currency mismatch by itself is informational. Watch summaries preserve warning tags and the median verified breakeven time, with older logs still readable.


Kraken Futures contributes USD-quoted linear perpetuals. The adapter preserves Kraken's relative hourly funding rate, canonicalizes XBT and XDG aliases, and sorts depth before truncation. Repeating `--hip3-dex` on the scan or watch command expands the HIP-3 registry entry into separate concurrent adapters. Each builder has its own venue identity for health, opportunity matching, and depth caching.

Deribit contributes active USDC linear perpetuals. The adapter uses published per-instrument commissions, the reported 8-hour funding rate, and base-coin depth quantities.

### Historical global carry

Funding HTTP requests and response parsing live in `global/carry/history.rs`.
`global/carry/symbols.rs` prepares venue symbols. Both carry modules keep
unit tests in their respective `tests.rs` files.

`global/carry/mod.rs` defines replayable archives and the pure
fixed-notional evaluator. The evaluator merges the two
settlement streams in UTC, applies signed leg payments, and charges round-trip
costs upfront. Missing settlements are never filled. The CLI can replay an
archive through the same evaluator without constructing an HTTP client.

`global/carry_matrix.rs` plans the batch on a shared time window and caches
each venue–asset funding result, including failures. It checks Ondo Spot
listings in one public request, sends viable archives to the single-pair carry
evaluator, and ranks the resulting carry-only APRs. The archive bundle stores
settlements and fetch-time skips for offline reproduction.

The historical carry engine supports eleven venues for both commands.
Ondo Spot is long-only. Historical perpetual legs are available on
`ondo_perp`, `hl_hip3`, `hl_perp`, `aster`, `bitget_perp`, `gate_perp`,
`lighter`, `bybit_perp`, `okx_perp`, and `deribit_perp`.
A run shares a single cached Lighter market catalog across its legs.
Lighter history converts signed hourly percentages to decimals, OKX prefers
realized rates, and Deribit uses hourly interest.

`global/portfolio/mod.rs` consumes the matrix archive loader without a public HTTP
client. It screens and ranks pairs using the single-pair carry evaluator, then
allocates against capital, asset and both venue budgets. It combines signed
settlements at equal timestamps before calculating drawdown and publishes UTC
daily totals. Portfolio return uses full capital, including unallocated cash.

`global/basis_carry/candles.rs` pages public candles in bounded time windows and
normalizes exchange open timestamps to completed close timestamps. The
offline evaluator in `global/basis_carry/mod.rs` inner-joins the two close series, holds equal base units,
and combines basis MTM with actual settled funding. It shares funding and
Lighter market discovery with the carry module and never writes into the
protected data or report trees. The optional entry-basis threshold scans
completed closes in order and accrues funding only after the selected close.

Global CLI handlers live under `commands/global/`. The entry module
re-exports live, historical research, offline analytics and operations
commands. Legacy venue handlers live in `commands/venues.rs`.
`global/model/mod.rs` defines the venue and quote types.
`global/model/identity.rs` handles symbol normalization, blacklist checks
and collision disambiguation. `global/catalog.rs` joins
adapter metadata with historical carry and candle support. Its offline path
constructs no HTTP client. Opt-in RTT runs probe each selected venue or
HIP-3 builder independently.

`global/shadow/mod.rs` consumes recorded global-watch observations in timestamp
order. It sizes entries against observed L2 depth and remaining risk budgets,
marks spread PnL and indicative funding, and latches the drawdown gate.
Replay constructs no HTTP client and cannot submit orders.

The adapter registry now includes 42 venues. WhiteBIT and WEEX use public bulk quotes,
market-specific funding intervals in minutes, and decimal base-unit books. Extended joins public crypto perpetual
market stats with hourly funding and base-unit depth. Bitfinex joins public
derivatives status and tickers, with 8-hour funding and signed base-unit depth. Binance USDⓈ-M depth uses
base quantities, while KuCoin linear perpetual depth converts contract
counts using each symbol's published multiplier. Scoring and shadow
share the hard-warning rule in `global/risk.rs`. Quote-currency mismatch
is informational.

`global/basis_matrix.rs` builds a shared history window, caches each
venue-symbol fetch and feeds the resulting pairs through the single basis
carry evaluator. The archive preserves fetch-time skips for offline replay.
Binance uses the existing forward funding cursor and bounded hourly candle
pagination.

`global/basis_portfolio/mod.rs` loads offline basis matrix bundles and renders
reports. Its `allocator.rs` screens, ranks and sizes pairs after checking UTC
close overlap. Its `accounting.rs` aggregates hourly funding and basis marks. The portfolio curve
uses the union of selected closes with last-observed marks and derives daily
MTM Sharpe, combined Calmar and the weighted pair drawdown comparison.

MEXC joins public contract details, tickers and published funding cycles. It
converts depth contract counts using each symbol’s contract size. BingX
joins its public market feeds and consumes depth directly in base units.

`global/walk_forward/mod.rs` defines the report and orchestration.
Its `engine.rs` schedules folds on common UTC close timestamps.
It slices training data before invoking the basis allocator, then passes
only the frozen selections and their unseen slices to the same portfolio
MTM accumulator. With entry-basis timing enabled, OOS retained and added
notional use separate close curves. The accumulator applies turnover fees at
their event timestamps. Fold totals are additive on fixed capital.

KuCoin historical funding uses bounded millisecond windows. MEXC funding
uses backward page traversal and its candle timestamps are in seconds. BingX
uses bounded funding windows with signed decimal rates and converts hourly
candle open timestamps to close timestamps. The historical registries cover
29 carry venues and 26 basis venues. dYdX uses a descending ISO timestamp
cursor for settled funding. Backpack uses increasing offsets and interprets
its timezone-less funding and candle timestamps as UTC. Extended funding uses bounded time windows
and retains the exact millisecond settlement times. Kraken funding uses the
relative decimal rate from one no-cursor history response, filtered to the
requested window. Both candle adapters normalize hourly opens to closes.
The walk-forward fee scheduler passes selected pair turnover costs to the
shared portfolio accumulator, which books final liquidation on the last
mark. Training may rank by funding APR while retaining combined risk gates.

`global/scorecard.rs` reuses the basis portfolio archive loader and basis carry
evaluator to score each pair independently offline. It ranks historical funding
persistence, basis risk, cost efficiency, and return quality, and reports the
blocking gates for each tier assignment.

`global/rebalance/mod.rs` diffs saved current and target positions offline.
It applies the optional saved scan gates to increases, allocates turnover
to reductions first, and derives one-way costs from the venue registry.

`global/preflight/mod.rs` selects exact portfolio legs from concurrent public
discovery, deduplicates market book requests, and reuses scan risk assessment
and VWAP evaluation at each requested notional. Exported gates retain the
target venue keys, including generic HIP-3 aliases, for offline rebalance.

Rebalance can apply optional indicative APR and L2 fee-breakeven thresholds
to new risk. Duplicate gate rows retain the lowest APR and longest breakeven
time, with missing metrics failing closed when their gate is enabled.

Preflight may request instrument-specific funding through the optional venue
adapter hook for selected perpetual legs with missing rates. Discovery for
the broader scanner does not call this hook. The offline `global/doctor.rs`
checks venue registration and historical capability consistency in-process.

Binance, OKX, Bybit, and Gate spot use separate adapters and base-quantity L2 books.
Instrument kind drives the common Spot long-only policy. Historical spot
legs use public hourly closes with no funding requests or settlements.
Gate Spot extracts the close from index 2 and requires the closed flag.
Bitget Spot returns trailing hourly bars with millisecond opens, trimmed to
each requested page. KuCoin Spot uses second timestamps and close column 2.
The registry has eleven spot venues, including ten crypto spot venues.

`global/desk_brief.rs` projects exported JSON reports into a deterministic
offline executive brief. It calls the in-process global doctor and has no
dependency on upstream report-generation engines.

`global/stress.rs` evaluates an exported basis portfolio through its own
input schema and a pure scenario evaluator. It measures synchronized tails
from the exported hourly marks and supplies an optional report section to
the offline desk brief.

Coinbase Exchange discovery uses one public product list and up to six concurrent
USD major ticker requests. Its Exchange candle windows support 60–90 days.
Kraken Spot uses bulk USD metadata and tickers and supports zero-funding carry.
Its public hourly OHLC retention is around 30 days, so it is excluded from basis-MTM.

`global/cycle.rs` coordinates the desk workflow in one run directory. It
loads archives once, validates inputs before creating the run directory,
and reuses the stage evaluators and Markdown renderers. Offline mode
replays an existing preflight report without creating a market-data client.

MEXC Spot joins the public USDT product list and bulk best-bid/ask feed,
using a modeled taker fee of 5 bps. Bitfinex Spot uses native fiat USD
quotes and a modeled 20 bps taker fee. Both support paginated hourly
spot candles and have zero funding settlements.

`global/correlation.rs` replays basis archives offline and measures Pearson correlation
on shared, consecutive hourly marks. It reports the full correlation quadratic form
as effective independent bets alongside the weight-only Herfindahl count. Flat
series have zero off-diagonal correlation. Missing hours do not become returns.

HTX adds linear USDT swaps and USDT spot, bringing the catalog to 36 venues,
31 carry venues, and 28 historical basis venues. Swap L2 sizes use the
instrument's contract multiplier. HTX swap history supports 90 days. HTX spot
carry is long-only with zero funding. Its public hourly candle endpoint returns
only the latest 2,000 bars and ignores requested dates. Live HTX spot basis
requests are capped at 83 days.

Portfolio selection can require positive settled net funding in a minimum share
of complete 24-hour buckets and cap positive hourly MTM correlation against
each earlier allocation. Walk-forward applies both filters on its training
slice. The cycle adds portfolio correlation to the desk brief and manifest.

Crypto.com Exchange adds USD spot and USD linear crypto perpetuals. The
registry had 38 venues, 33 carry venues, 30 historical basis venues, 13
spot venues, 24 perpetual venues, and one oracle. BTC spot and perpetual
hourly candle history and hourly perpetual settlements support 90-day replay.
The spot fee assumption is 50 bps, the published Level 1 taker fee without CRO
benefits. The perpetual model uses 5 bps. Targeted preflight fetches public Crypto.com mark and index valuations. Bulk discovery still avoids per-symbol requests.

BingX USDT spot and WOO X USDT perpetuals use public quotes and order books;
WOO X bulk marks are indicative and execution checks use its public order book.
Poloniex and XT USDT spot bring the registry to 42 venues,
37 historical carry, 34 historical basis, 16 spot, 25 perpetual, and one
oracle, with bounded 90-day BTC hourly history and 20 bps default taker fees.

Portfolio stress models 50, 100 and 200 bps quote depegs on cross-quote
notional. New portfolio files preserve raw leg symbols to disambiguate
multi-quote venues. Older files fall back to the venue's default historical
quote. Unrecognized venues with positive notional fail closed. Quote exposure
models quote denominations and does not infer exchange margin collateral.

The pure alert evaluator checks metrics from existing offline reports. The
cycle has nine report stages, producing 19 files including the manifest for a
full run with allocations and walk-forward enabled.

Inverse-volatility allocation admits candidates by the existing rank and
quality gates, then grows their notionals together in inverse proportion to
sample hourly MTM return volatility. Binding pair, asset, venue, or capital
limits freeze the affected positions and redistribute remaining headroom.
Walk-forward measures volatility on the training slice. Missing hours are
excluded from the return series.

The optional treasury limit budgets cross-quote routes against total capital
using instrument-level settlement currencies. Greedy sizing deducts consumed
headroom. Inverse-volatility sizing freezes cross-quote positions when their
shared constraint binds and continues funding same-quote positions under
their remaining caps.

The optional minimum funding regime uses the same classifier as the regime
report. Walk-forward applies it to the training archive slice before sizing
and carries the resulting target notionals into OOS.

Funding regime diagnostics share the portfolio persistence bucket convention.
They use only archived settled funding, report sample volatility and OLS
lag-one persistence, and compare stationary half-life with modeled
round-trip cost recovery.

The watch and shadow modules separate report I/O from their state machines.
Rebalance keeps saved-report I/O in `global/rebalance/io.rs`, while preflight
keeps public fetching in `global/preflight/live.rs`. Unit tests for each
live workflow are in dedicated `tests.rs` files.

The sixth offline `global-doctor` check validates settlement currencies for
the 42 registered venues, verifies that rebalance rejects every spot venue
as a target short, and checks that the historical registries are unique and
basis coverage is a strict subset of carry coverage.

### Global paper engine

`global/paper/` applies deterministic, in-memory polls in pair-key order.
Preflight can supply both entry and reverse-side exit VWAP from the same
public order books. Missing prices or fees prevent the corresponding fill.
Funding uses observed indicative APR and accrues only between consecutive
markable polls within the configured gap. The treasury cap uses registered
venue settlement currencies and initial capital. Entry basis on an increase
preserves the sum of base quantities on each leg.

The versioned checkpoint stores ledger and position floats as round-trip
decimal strings to preserve their exact values across JSON serialization.
A hard circuit stays latched across polls and restores. The engine has no
network, filesystem, clock, or order-submission side effects.

`global/paper/runtime.rs` drives public preflight on the union of targets and
open positions. The snapshot JSONL is the durable poll journal. Every
complete row is synced before its events and atomic state checkpoint are
written. Resume holds an exclusive Unix directory lock and publishes the
owner PID in `.lock`. It checks the checkpoint against journal replay,
discards a partial final snapshot row, and regenerates the derived events
and checkpoint. Offline replay and the completed-run tearsheet use the
same engine without a market-data client.
