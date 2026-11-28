# Backtest `overlap_carry_screen`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

## Window

- coin ARB
- start_ms 1793267072384, end_ms 1795859072384, days 30
- Beijing window {'start': '2026-10-29 17:44:32 北京时间 UTC+8', 'end': '2026-11-28 17:44:32 北京时间 UTC+8'}
- cache `backtest/data/arb_30d.json` refreshed=False
- bars 720, OKX funding 90, HL funding 720
- OKX interval hours 8.0 (history_gap)

## Costs and shared risk

- Four-leg taker 19.0 bps, slip buffer 8.0 bps, entry hurdle 27.0 bps. Maker not used.
- Basis threshold for BTC remains 40.0 bps.
- Capital 10000.0, leverage 2.0x, hard cap 3.0x.
- Circuits soft 5.0% / hard 8.0% / daily 4.0%, single-trade MTM 0.8%.
- Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.

## Hourly mid spread (OKX close minus HL close)

- mean -1.23194, median -1.22696, min -26.32001, max 18.92983
- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.
- share of bars with absolute spread at least 10 / 19 / 32 bps: 0.05277777777777778 / 0.004166666666666667 / 0.0

## Result

- trades 0, entered False
- end equity 10000.0000, PnL 0.0000 (0.0000% of capital)
- fees 0, funding 0, price PnL 0
- max drawdown 0.0000%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- This strategy does not enter on the funding-carry test (next OKX settlement plus next HL hour).
- Full-sample hindsight static best 2.78698 bps (lhso), 0.09303 bps/day. Not a fill.
- Last 7 days hindsight static best 27.35765 bps, 3.90824 bps/day.
- Best rolling 24h hindsight static null bps.

## What this sample cannot support

ARB screen only; no orders were emitted. Hourly mid mean -1.23194, median -1.22696, min -26.32001 (negative extreme only), max 18.92983 (positive extreme). Overlap spread gate stays 40 bps. Known next-settlement edge max 1.89323 bps versus the 27 bps hurdle. Trades 0. This is not a 30% annualized claim.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
