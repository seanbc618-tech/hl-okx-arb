# cross_venue_basis BTC kraken vs dydx

kraken/dydx BTC cross_venue_basis. Hurdle 26 bps = 2*(5+5)+4*1+2=26. All-in cost charged on a fill is 24 bps (taker round trip plus 4 x 1 bp slip). Maker was not used. Matched hourly bars 720 from 2026-10-29 08:00 to 2026-11-28 07:00 Beijing. Max absolute USD close spread 66.13 bps. Hours at or beyond the hurdle: 17. 14 next-hour close fills were simulated. None had positive PnL after the all-in cost. End equity 9635.0715, max drawdown 3.8409%. The public data does not support a tradeable edge after costs.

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

- Signals 16, trades 14, fills with positive PnL after all-in cost 0.
- End equity 9635.0715, PnL -364.9285, fees -335.7143, funding -3.5273, price PnL -25.6869.
- Max drawdown 3.8409%. Soft circuit False. Hard circuit False.
- Max absolute spread 66.13 bps. Hours beyond the hurdle 17.
- Max next-settlement edge 1.06 bps. Rolling 24h hindsight 7.949152541666681 bps (not a fill).

Hourly closes and last trades are not bid/ask. No live order was sent.
