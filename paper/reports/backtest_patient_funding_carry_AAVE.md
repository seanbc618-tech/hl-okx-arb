# Backtest `patient_funding_carry`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

## Window

- coin AAVE
- start_ms 1793267069551, end_ms 1795859069551, days 30
- Beijing window {'start': '2026-10-29 17:44:29 北京时间 UTC+8', 'end': '2026-11-28 17:44:29 北京时间 UTC+8'}
- cache `backtest/data/aave_30d.json` refreshed=False
- bars 720, OKX funding 90, HL funding 720
- OKX interval hours 8.0 (history_gap)

## Costs and shared risk

- Four-leg taker 19.0 bps, slip buffer 8.0 bps, entry hurdle 27.0 bps. Maker not used.
- Basis threshold for BTC remains 40.0 bps.
- Capital 10000.0, leverage 2.0x, hard cap 3.0x.
- Circuits soft 5.0% / hard 8.0% / daily 4.0%, single-trade MTM 0.8%.
- Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.

## Hourly mid spread (OKX close minus HL close)

- mean -0.18531, median 0.00000, min -24.64915, max 15.63489
- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.
- share of bars with absolute spread at least 10 / 19 / 32 bps: 0.020833333333333332 / 0.002777777777777778 / 0.0

## Result

- trades 0, entered False
- end equity 10000.0000, PnL 0.0000 (0.0000% of capital)
- fees 0, funding 0, price PnL 0
- max drawdown 0.0000%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- Max edge from the next OKX settlement plus the next HL hour only: 1.80010 bps. HL hourly x 8 was not used.
- Full-sample hindsight static best 6.12364 bps (losh), 0.20441 bps/day. Not a fill.
- Last 7 days hindsight static best 11.71282 bps, 1.67326 bps/day.
- Best rolling 24h hindsight static 8.62899 bps.

## What this sample cannot support

AAVE: no locked HL hourly x 8 income. Max next-settlement edge in sample 1.80010 bps versus hurdle 27.00 bps (taker 19.00 plus slip buffer). Best hindsight 24h static funding 8.62899 bps. Last 7 days best static net 11.71282 bps (1.67326 bps/day); 30 days at that last-7-day pace is 50.20 bps before costs. That is still hindsight, not a fill, and it does not lower the 27 bps known-settlement hurdle. Full-window hindsight static 6.12364 bps before costs in direction losh does not clear the 27.00 bps all-in hurdle. Trades 0, strategy PnL 0.0000. The 30-day review clock does not lower the entry hurdle. It did not open a trade. Not a 30% annualized result.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
