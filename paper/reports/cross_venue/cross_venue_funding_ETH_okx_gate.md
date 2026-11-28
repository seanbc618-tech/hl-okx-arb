# cross_venue_funding ETH okx vs gate

okx/gate ETH cross_venue_funding. Hurdle 31 bps = 2*(5+7.5)+4*1+2=31. All-in cost charged on a fill is 29 bps (taker round trip plus 4 x 1 bp slip). Maker was not used. Matched hourly bars 709 from 2026-10-29 19:00 to 2026-11-28 07:00 Beijing. Max absolute USD close spread 4.844 bps. Hours at or beyond the hurdle: 0. Max next-settlement edge 0.9023 bps. Best rolling 24h hindsight sum 3.558 bps is not a fill. No fill. These public hourly closes do not clear this pair's own all-in cost. This sample does not show a tradeable edge.

## Costs

- Formula `2*(5+7.5)+4*1+2=31`. Entry hurdle 31.0 bps. All-in charged 29.0 bps.
- Taker 5.0 bps (okx) and 7.5 bps (gate). Maker not used.
- Fee as of 2026-11-28.
- OKX Regular user perp taker 0.0500% (5.0 bps), maker 0.0200%. research/okx_fee_table_futures_clazz4.json normal[0].takerFee=0.0005, and STRATEGY.md section 2 re-checked 2026-11-28 02:38:46 Asia/Shanghai. Maker is not used.
- Gate USDT futures contract taker_fee_rate 0.00075 and maker_fee_rate -0.0001 on GET /api/v4/futures/usdt/contracts/{contract}, fetched 2026-11-28. The maker rebate is not used to lower the hurdle.

## Coverage

- 2026-10-29 19:00 to 2026-11-28 07:00 Beijing, matched bars 709, dropped for missing FX 11.
- Candles left 720, right 720. Funding events 94 / 89.
- Intervals 8.0 (history_gap) and 8.0 (published_8_matches_history).

## Result

- Signals 0, trades 0, fills with positive PnL after all-in cost 0.
- End equity 10000.0000, PnL 0.0000, fees 0.0000, funding 0.0000, price PnL 0.0000.
- Max drawdown 0.0000%. Soft circuit False. Hard circuit False.
- Max absolute spread 4.844 bps. Hours beyond the hurdle 0.
- Max next-settlement edge 0.9023 bps. Rolling 24h hindsight 3.5582647761140005 bps (not a fill).

Hourly closes and last trades are not bid/ask. No live order was sent.
