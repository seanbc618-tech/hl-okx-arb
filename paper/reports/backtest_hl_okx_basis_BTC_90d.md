# Backtest `hl_okx_basis`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

## Window

- coin BTC
- start_ms 1788083625751, end_ms 1795859625751, days 90
- Beijing window {'requested_start': '2026-08-30 17:53:45 北京时间 UTC+8', 'requested_end': '2026-11-28 17:53:45 北京时间 UTC+8', 'okx_first': '2026-08-30 18:00:00 北京时间 UTC+8', 'okx_last': '2026-11-28 17:00:00 北京时间 UTC+8', 'hl_first': '2026-08-30 17:00:00 北京时间 UTC+8', 'hl_last': '2026-11-28 17:00:00 北京时间 UTC+8'}
- cache `backtest/data/btc_90d.json` refreshed=False
- bars 2160, OKX funding 270, HL funding 2160
- OKX interval hours 8.0 (history_gap)

## Costs and shared risk

- Four-leg taker 19.0 bps, slip buffer 8.0 bps, entry hurdle 27.0 bps. Maker not used.
- Basis threshold for BTC remains 32.0 bps.
- Capital 10000.0, leverage 2.0x, hard cap 3.0x.
- Circuits soft 5.0% / hard 8.0% / daily 4.0%, single-trade MTM 0.8%.
- Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.

## Hourly mid spread (OKX close minus HL close)

- mean -1.45146, median -1.09705, min -15.63554, max 10.73854
- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.
- share of bars with absolute spread at least 10 / 19 / 32 bps: 0.010185185185185186 / 0.0 / 0.0

## Result

- trades 0, entered False
- end equity 10000.0000, PnL 0.0000 (0.0000% of capital)
- fees 0, funding 0, price PnL 0
- max drawdown 0.0000%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- This strategy does not enter on the funding-carry test (next OKX settlement plus next HL hour).
- Full-sample hindsight static best 76.21311 bps (losh), 0.84720 bps/day. Not a fill.
- Last 7 days hindsight static best 0.52008 bps, 0.07430 bps/day.
- Best rolling 24h hindsight static 3.31509 bps.

## What this sample cannot support

BTC hourly mid spread mean -1.45146, median -1.09705, min -15.63554 (OKX below HL), max 10.73854 (OKX above HL). Neither side of the hourly mid reached the 32 bps entry. The minimum is the negative extreme; it is not a two-sided max of about 7.94 bps. Trades 0. This sample does not support a 30% annualized claim.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
