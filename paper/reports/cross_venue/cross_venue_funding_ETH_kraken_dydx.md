# cross_venue_funding ETH kraken vs dydx

kraken/dydx ETH cross_venue_funding. Hurdle 26 bps = 2*(5+5)+4*1+2=26. All-in cost charged on a fill is 24 bps (taker round trip plus 4 x 1 bp slip). Maker was not used. Matched hourly bars 720 from 2026-10-29 08:00 to 2026-11-28 07:00 Beijing. Max absolute USD close spread 71.6 bps. Hours at or beyond the hurdle: 23. Max next-settlement edge 1.926 bps. Best rolling 24h hindsight sum 11.79 bps is not a fill. No fill. These public hourly closes do not clear this pair's own all-in cost. This sample does not show a tradeable edge.

## Costs

- Formula `2*(5+5)+4*1+2=26`. Entry hurdle 26.0 bps. All-in charged 24.0 bps.
- Taker 5.0 bps (kraken) and 5.0 bps (dydx). Maker not used.
- Fee as of 2026-11-28.
- Kraken Pro fees page https://www.kraken.com/pro/fees read 2026-11-28: Tier 1 futures ($0+ volume) maker 0.02%, taker 0.05%. This is the published base tier, not a higher-volume discount. The separate Consumer Linear Fees API row at 0.25 was not used because the crypto-perp page states Tier 1 taker 0.05%. Maker is not used.
- dYdX docs https://docs.dydx.xyz/concepts/trading/rewards read 2026-11-28: Tier 1 (<$1M 30d volume) taker 5.0 bps, maker 1.0 bps. Staking discounts are not applied. The same page mentions a 50% trading-reward rebate; that rebate is not used to lower the hurdle.

## Coverage

- 2026-10-29 08:00 to 2026-11-28 07:00 Beijing, matched bars 720, dropped for missing FX 0.
- Candles left 720, right 720. Funding events 744 / 744.
- Intervals 1.0 (published_1_matches_history) and 1.0 (published_1_matches_history).

## Result

- Signals 0, trades 0, fills with positive PnL after all-in cost 0.
- End equity 10000.0000, PnL 0.0000, fees 0.0000, funding 0.0000, price PnL 0.0000.
- Max drawdown 0.0000%. Soft circuit False. Hard circuit False.
- Max absolute spread 71.6 bps. Hours beyond the hurdle 23.
- Max next-settlement edge 1.926 bps. Rolling 24h hindsight 11.78840333333332 bps (not a fill).

Hourly closes and last trades are not bid/ask. No live order was sent.
