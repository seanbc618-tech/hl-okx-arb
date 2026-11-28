# Backtest `patient_funding_carry`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

## Window

- coin LTC
- start_ms 1793267062895, end_ms 1795859062895, days 30
- Beijing window {'start': '2026-10-29 17:44:22 北京时间 UTC+8', 'end': '2026-11-28 17:44:22 北京时间 UTC+8'}
- cache `backtest/data/ltc_30d.json` refreshed=False
- bars 720, OKX funding 90, HL funding 720
- OKX interval hours 8.0 (history_gap)

## Costs and shared risk

- Four-leg taker 19.0 bps, slip buffer 8.0 bps, entry hurdle 27.0 bps. Maker not used.
- Basis threshold for BTC remains 40.0 bps.
- Capital 10000.0, leverage 2.0x, hard cap 3.0x.
- Circuits soft 5.0% / hard 8.0% / daily 4.0%, single-trade MTM 0.8%.
- Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.

## Hourly mid spread (OKX close minus HL close)

- mean -2.09594, median -2.25455, min -16.61150, max 14.30232
- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.
- share of bars with absolute spread at least 10 / 19 / 32 bps: 0.029166666666666667 / 0.0 / 0.0

## Result

- trades 0, entered False
- end equity 10000.0000, PnL 0.0000 (0.0000% of capital)
- fees 0, funding 0, price PnL 0
- max drawdown 0.0000%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- Max edge from the next OKX settlement plus the next HL hour only: 1.02266 bps. HL hourly x 8 was not used.
- Full-sample hindsight static best 9.01704 bps (losh), 0.30099 bps/day. Not a fill.
- Last 7 days hindsight static best 1.42921 bps, 0.20417 bps/day.
- Best rolling 24h hindsight static 3.41881 bps.

## What this sample cannot support

LTC: no locked HL hourly x 8 income. Max next-settlement edge in sample 1.02266 bps versus hurdle 27.00 bps (taker 19.00 plus slip buffer). Best hindsight 24h static funding 3.41881 bps. Last 7 days best static net 1.42921 bps (0.20417 bps/day); 30 days at that pace does not repay 19 bps of taker. Full-window hindsight static 9.01704 bps before costs in direction losh does not clear the 27.00 bps all-in hurdle. Trades 0, strategy PnL 0.0000. The 30-day review clock does not lower the entry hurdle. It did not open a trade. Not a 30% annualized result.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
