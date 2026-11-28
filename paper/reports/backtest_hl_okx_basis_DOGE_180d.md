# Backtest `hl_okx_basis`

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

- trades 1, entered True
- end equity 10018.4819, PnL 18.4819 (0.1848% of capital)
- fees -26.9108, funding 1.1603, price PnL 44.2324
- max drawdown 0.2691%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- This strategy does not enter on the funding-carry test (next OKX settlement plus next HL hour).
- Full-sample hindsight static best 233.07939 bps (losh), 1.29519 bps/day. Not a fill.
- Last 7 days hindsight static best 1.80834 bps, 0.25833 bps/day.
- Best rolling 24h hindsight static 22.99675 bps.

## What this sample cannot support

DOGE hourly mid spread mean -2.56810, median -2.00621, min -66.07690 (OKX below HL), max 17.00875 (OKX above HL). At least one side of the hourly mid reached the 40 bps entry. Trades 1. This sample does not support a 30% annualized claim.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
