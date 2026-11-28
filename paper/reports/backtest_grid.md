# Backtest `grid`

Paper and backtest only. Public candles and funding. No API keys, no live orders, no profit claim.

**Directional strategy.** This is inventory risk on one venue, not a delta-neutral hedge.

## Window

- start_ms 1793214743446, end_ms 1795806743446, days 30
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

- trades 12, entered True
- end equity 9624.5396, PnL -375.4604 (-3.7546% of capital)
- fees -98.8577, funding -17.7854, price PnL -258.8173
- max drawdown 5.1485%
- soft circuit True, hard circuit True daily loss 4.991% >= 4.0%

## Funding the data actually contains

- This strategy does not enter on the funding-carry test (next OKX settlement plus next HL hour).
- Full-sample hindsight static best 21.61717 bps (losh), 0.72157 bps/day. Not a fill.
- Last 7 days hindsight static best 1.61825 bps, 0.23118 bps/day.
- Best rolling 24h hindsight static null bps.

## Later public pull (does not replace the locked cache)

This is a later public pull of a shifted 30-day window, not the locked cache. Keep the locked mean, median, min, and max above. Do not rewrite them from this pull.

- cache `backtest/data/btc_30d_refresh.json` start_ms 1793262278269 end_ms 1795854278269 bars 720
- mean -1.11665, median -1.03893, min -7.94392, max 4.94665
- trades 15, PnL -165.4252, max drawdown 4.1496%
- fees -95.3037, funding -16.2944
- max next-settlement edge 0.00000 bps

## What this sample cannot support

Directional, not arbitrage. Trades 12, PnL -375.4604. Hourly closes can gap through the 0.8% single-trade stop. Candle fills, taker costs, shared circuits. This is not a live result and not a 30% annualized claim.

It cannot support 30% annualized returns, live fill quality, or a maker-fee cost.
