# Backtest `patient_funding_carry`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

## Window

- coin BTC
- start_ms 1793214743446, end_ms 1795806743446, days 30
- Beijing window None
- cache `backtest/data/btc_30d.json` refreshed=False
- bars 720, OKX funding 90, HL funding 720
- OKX interval hours 8.0 (history_gap)

## Costs and shared risk

- Four-leg taker 19.0 bps, slip buffer 8.0 bps, entry hurdle 27.0 bps. Maker not used.
- Basis threshold for BTC remains 32.0 bps.
- Capital 10000.0, leverage 2.0x, hard cap 3.0x.
- Circuits soft 5.0% / hard 8.0% / daily 4.0%, single-trade MTM 0.8%.
- Hedge plugins reserve taker+slip at entry and do not assume maker. Directional plugins pay taker plus min slip on each candle fill. Hourly closes are not executable books.

## Hourly mid spread (OKX close minus HL close)

- mean -1.13767, median -1.07024, min -7.94392, max 4.94665
- min is the negative extreme (OKX cheaper). max is the positive extreme (OKX richer). Do not describe the absolute value of the minimum as the max spread on both sides.
- share of bars with absolute spread at least 10 / 19 / 32 bps: 0.0 / 0.0 / 0.0

## Result

- trades 0, entered False
- end equity 10000.0000, PnL 0.0000 (0.0000% of capital)
- fees 0, funding 0, price PnL 0
- max drawdown 0.0000%
- soft circuit False, hard circuit False 

## Funding the data actually contains

- Max edge from the next OKX settlement plus the next HL hour only: 1.17902 bps. HL hourly x 8 was not used.
- Full-sample hindsight static best 21.61717 bps (losh), 0.72157 bps/day. Not a fill.
- Last 7 days hindsight static best 1.61825 bps, 0.23118 bps/day.
- Best rolling 24h hindsight static 3.31509 bps.

## Later public pull (does not replace the locked cache)

This is a later public pull of a shifted 30-day window, not the locked cache. Keep the locked mean, median, min, and max above. Do not rewrite them from this pull.

- cache `backtest/data/btc_30d_refresh.json` start_ms 1793262278269 end_ms 1795854278269 bars 720
- mean -1.11665, median -1.03893, min -7.94392, max 4.94665
- trades 0, PnL 0.0000, max drawdown 0.0000%
- fees 0, funding 0
- max next-settlement edge 1.17902 bps

## What this sample cannot support

BTC: no locked HL hourly x 8 income. Max next-settlement edge in sample 1.17902 bps versus hurdle 27.00 bps (taker 19.00 plus slip buffer). Best hindsight 24h static funding 3.31509 bps. Last 7 days best static net 1.61825 bps (0.23118 bps/day); 30 days at that pace does not repay 19 bps of taker. Full-window hindsight static 21.61717 bps before costs in direction losh does not clear the 27.00 bps all-in hurdle. Trades 0, strategy PnL 0.0000. The 30-day review clock does not lower the entry hurdle. It did not open a trade. Not a 30% annualized result.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
