# Backtest `patient_funding_carry`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

## Window

- coin DOT
- start_ms 1780307745773, end_ms 1795859745773, days 180
- Beijing window {'requested_start': '2026-06-01 17:55:45 北京时间 UTC+8', 'requested_end': '2026-11-28 17:55:45 北京时间 UTC+8', 'okx_first': '2026-06-01 18:00:00 北京时间 UTC+8', 'okx_last': '2026-11-28 17:00:00 北京时间 UTC+8', 'hl_first': '2026-06-01 17:00:00 北京时间 UTC+8', 'hl_last': '2026-11-28 17:00:00 北京时间 UTC+8'}
- cache `backtest/data/dot_180d.json` refreshed=False
- bars 4320, OKX funding 282, HL funding 4320
- OKX interval hours 8.0 (history_gap)

## Costs and shared risk

- Four-leg taker 19.0 bps, slip buffer 8.0 bps, entry hurdle 27.0 bps. Maker not used.
- Basis threshold for BTC remains 40.0 bps.
- Capital 10000.0, leverage 2.0x, hard cap 3.0x.
- Circuits soft 5.0% / hard 8.0% / daily 4.0%, single-trade MTM 0.8%.
- Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.

## Hourly mid spread (OKX close minus HL close)

- mean -1.89640, median -1.69590, min -38.00311, max 33.69442
- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.
- share of bars with absolute spread at least 10 / 19 / 32 bps: 0.09791666666666667 / 0.011111111111111112 / 0.000925925925925926

## Result

- trades 0, entered False
- end equity 10000.0000, PnL 0.0000 (0.0000% of capital)
- fees 0, funding 0, price PnL 0
- max drawdown 0.0000%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- Max edge from the next OKX settlement plus the next HL hour only: 3.44209 bps. HL hourly x 8 was not used.
- Full-sample hindsight static best 85.79285 bps (losh), 0.47674 bps/day. Not a fill.
- Last 7 days hindsight static best 19.81180 bps, 2.83026 bps/day.
- Best rolling 24h hindsight static 10.59149 bps.

## What this sample cannot support

DOT: no locked HL hourly x 8 income. Max next-settlement edge in sample 3.44209 bps versus hurdle 27.00 bps (taker 19.00 plus slip buffer). Best hindsight 24h static funding 10.59149 bps. Last 7 days best static net 19.81180 bps (2.83026 bps/day); 30 days at that last-7-day pace is 84.91 bps before costs. That is still hindsight, not a fill, and it does not lower the 27 bps known-settlement hurdle. Full-window hindsight static 85.79285 bps before costs in direction losh is above the all-in hurdle only as a hindsight sum, and is still not a fill. Trades 0, strategy PnL 0.0000. The 30-day review clock does not lower the entry hurdle. It did not open a trade. Not a 30% annualized result.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
