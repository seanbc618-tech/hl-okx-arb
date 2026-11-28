# cross_venue_basis ETH dydx vs hl

dydx/hl ETH cross_venue_basis. Hurdle 25 bps = 2*(5+4.5)+4*1+2=25. All-in cost charged on a fill is 23 bps (taker round trip plus 4 x 1 bp slip). Maker was not used. Matched hourly bars 709 from 2026-10-29 19:00 to 2026-11-28 07:00 Beijing. Max absolute USD close spread 64.55 bps. Hours at or beyond the hurdle: 25. 1 of 17 simulated next-hour fills had positive PnL after the all-in cost. End equity 9588.0766, PnL -411.9234, max drawdown 4.2913%. Those fills are hourly closes, not books, and this is not a 30% annualized claim.

## Costs

- Formula `2*(5+4.5)+4*1+2=25`. Entry hurdle 25.0 bps. All-in charged 23.0 bps.
- Taker 5.0 bps (dydx) and 4.5 bps (hl). Maker not used.
- Fee as of 2026-11-28.
- dYdX docs https://docs.dydx.xyz/concepts/trading/rewards read 2026-11-28: Tier 1 (<$1M 30d volume) taker 5.0 bps, maker 1.0 bps. Staking discounts are not applied. The same page mentions a 50% trading-reward rebate; that rebate is not used to lower the hurdle.
- Hyperliquid docs Fees, tier 0 taker 0.045% and maker 0.015%, https://hyperliquid.gitbook.io/hyperliquid-docs/trading/fees read 2026-11-28. Same 4.5 bps taker as the locked HL+OKX note. Maker is not used. Growth-mode and staking discounts are not used.

## Coverage

- 2026-10-29 19:00 to 2026-11-28 07:00 Beijing, matched bars 709, dropped for missing FX 11.
- Candles left 720, right 720. Funding events 744 / 744.
- Intervals 1.0 (published_1_matches_history) and 1.0 (published_1_matches_history).

## Result

- Signals 19, trades 17, fills with positive PnL after all-in cost 1.
- End equity 9588.0766, PnL -411.9234, fees -390.0464, funding 6.0641, price PnL -27.9411.
- Max drawdown 4.2913%. Soft circuit False. Hard circuit False.
- Max absolute spread 64.55 bps. Hours beyond the hurdle 25.
- Max next-settlement edge 1.871 bps. Rolling 24h hindsight 11.627500000000001 bps (not a fill).

Hourly closes and last trades are not bid/ask. No live order was sent.
