# Backtest `overlap_carry_screen`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

## Window

- coin DOGE
- start_ms 1780307874554, end_ms 1795859874554, days 180
- Beijing window {'requested_start': '2026-06-01 17:57:54 北京时间 UTC+8', 'requested_end': '2026-11-28 17:57:54 北京时间 UTC+8', 'okx_first': '2026-06-01 18:00:00 北京时间 UTC+8', 'okx_last': '2026-11-28 17:00:00 北京时间 UTC+8', 'hl_first': '2026-06-01 17:00:00 北京时间 UTC+8', 'hl_last': '2026-11-28 17:00:00 北京时间 UTC+8'}
- cache `backtest/data/doge_180d.json` refreshed=False
- bars 4320, OKX funding 282, HL funding 4320
- OKX interval hours 8.0 (history_gap)

## Costs and shared risk

- Four-leg taker 19.0 bps, slip buffer 8.0 bps, entry hurdle 27.0 bps. Maker not used.
- Basis threshold for BTC remains 40.0 bps.
- Capital 10000.0, leverage 2.0x, hard cap 3.0x.
- Circuits soft 5.0% / hard 8.0% / daily 4.0%, single-trade MTM 0.8%.
- Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.

## Hourly mid spread (OKX close minus HL close)

- mean -2.56810, median -2.00621, min -66.07690, max 17.00875
- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.
- share of bars with absolute spread at least 10 / 19 / 32 bps: 0.05555555555555555 / 0.0030092592592592593 / 0.0002314814814814815

## Result

- trades 0, entered False
- end equity 10000.0000, PnL 0.0000 (0.0000% of capital)
- fees 0, funding 0, price PnL 0
- max drawdown 0.0000%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- This strategy does not enter on the funding-carry test (next OKX settlement plus next HL hour).
- Full-sample hindsight static best 233.07939 bps (losh), 1.29519 bps/day. Not a fill.
- Last 7 days hindsight static best 1.80834 bps, 0.25833 bps/day.
- Best rolling 24h hindsight static null bps.

## What this sample cannot support

DOGE screen only; no orders were emitted. Hourly mid mean -2.56810, median -2.00621, min -66.07690 (negative extreme only), max 17.00875 (positive extreme). Overlap spread gate stays 40 bps. Known next-settlement edge max 3.79508 bps versus the 27 bps hurdle. Trades 0. This is not a 30% annualized claim.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
