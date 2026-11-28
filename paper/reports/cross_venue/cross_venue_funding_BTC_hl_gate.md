# cross_venue_funding BTC hl vs gate

hl/gate BTC cross_venue_funding. Hurdle 30 bps = 2*(4.5+7.5)+4*1+2=30. All-in cost charged on a fill is 28 bps (taker round trip plus 4 x 1 bp slip). Maker was not used. Matched hourly bars 709 from 2026-10-29 19:00 to 2026-11-28 07:00 Beijing. Max absolute USD close spread 23.35 bps. Hours at or beyond the hurdle: 0. Max next-settlement edge 1.129 bps. Best rolling 24h hindsight sum 3.131 bps is not a fill. No fill. These public hourly closes do not clear this pair's own all-in cost. This sample does not show a tradeable edge.

## Costs

- Formula `2*(4.5+7.5)+4*1+2=30`. Entry hurdle 30.0 bps. All-in charged 28.0 bps.
- Taker 4.5 bps (hl) and 7.5 bps (gate). Maker not used.
- Fee as of 2026-11-28.
- Hyperliquid docs Fees, tier 0 taker 0.045% and maker 0.015%, https://hyperliquid.gitbook.io/hyperliquid-docs/trading/fees read 2026-11-28. Same 4.5 bps taker as the locked HL+OKX note. Maker is not used. Growth-mode and staking discounts are not used.
- Gate USDT futures contract taker_fee_rate 0.00075 and maker_fee_rate -0.0001 on GET /api/v4/futures/usdt/contracts/{contract}, fetched 2026-11-28. The maker rebate is not used to lower the hurdle.

## Coverage

- 2026-10-29 19:00 to 2026-11-28 07:00 Beijing, matched bars 709, dropped for missing FX 11.
- Candles left 720, right 720. Funding events 744 / 89.
- Intervals 1.0 (published_1_matches_history) and 8.0 (published_8_matches_history).

## Result

- Signals 0, trades 0, fills with positive PnL after all-in cost 0.
- End equity 10000.0000, PnL 0.0000, fees 0.0000, funding 0.0000, price PnL 0.0000.
- Max drawdown 0.0000%. Soft circuit False. Hard circuit False.
- Max absolute spread 23.35 bps. Hours beyond the hurdle 0.
- Max next-settlement edge 1.129 bps. Rolling 24h hindsight 3.1308300000000004 bps (not a fill).

Hourly closes and last trades are not bid/ask. No live order was sent.
