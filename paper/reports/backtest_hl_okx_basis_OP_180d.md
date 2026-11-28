# Backtest `hl_okx_basis`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

## Window

- coin OP
- start_ms 1780307761852, end_ms 1795859761852, days 180
- Beijing window {'requested_start': '2026-06-01 17:56:01 北京时间 UTC+8', 'requested_end': '2026-11-28 17:56:01 北京时间 UTC+8', 'okx_first': '2026-06-01 18:00:00 北京时间 UTC+8', 'okx_last': '2026-11-28 17:00:00 北京时间 UTC+8', 'hl_first': '2026-06-01 17:00:00 北京时间 UTC+8', 'hl_last': '2026-11-28 17:00:00 北京时间 UTC+8'}
- cache `backtest/data/op_180d.json` refreshed=False
- bars 4320, OKX funding 282, HL funding 4320
- OKX interval hours 8.0 (history_gap)

## Costs and shared risk

- Four-leg taker 19.0 bps, slip buffer 8.0 bps, entry hurdle 27.0 bps. Maker not used.
- Basis threshold for BTC remains 40.0 bps.
- Capital 10000.0, leverage 2.0x, hard cap 3.0x.
- Circuits soft 5.0% / hard 8.0% / daily 4.0%, single-trade MTM 0.8%.
- Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.

## Hourly mid spread (OKX close minus HL close)

- mean -0.49964, median 0.00000, min -44.33186, max 38.80930
- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.
- share of bars with absolute spread at least 10 / 19 / 32 bps: 0.16458333333333333 / 0.022685185185185187 / 0.001388888888888889

## Result

- trades 1, entered True
- end equity 10009.5970, PnL 9.5970 (0.0960% of capital)
- fees -26.9402, funding 0.1217, price PnL 36.4155
- max drawdown 0.2694%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- This strategy does not enter on the funding-carry test (next OKX settlement plus next HL hour).
- Full-sample hindsight static best 115.36752 bps (lhso), 0.64108 bps/day. Not a fill.
- Last 7 days hindsight static best 19.75243 bps, 2.82178 bps/day.
- Best rolling 24h hindsight static 12.77921 bps.

## What this sample cannot support

OP hourly mid spread mean -0.49964, median 0.00000, min -44.33186 (OKX below HL), max 38.80930 (OKX above HL). At least one side of the hourly mid reached the 40 bps entry. Trades 1. This sample does not support a 30% annualized claim.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
