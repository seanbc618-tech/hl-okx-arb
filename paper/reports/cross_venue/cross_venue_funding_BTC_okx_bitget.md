# cross_venue_funding BTC okx vs bitget

okx/bitget BTC cross_venue_funding. Hurdle 28 bps = 2*(5+6)+4*1+2=28. All-in cost charged on a fill is 26 bps (taker round trip plus 4 x 1 bp slip). Maker was not used. Matched hourly bars 709 from 2026-10-29 19:00 to 2026-11-28 07:00 Beijing. Max absolute USD close spread 3.552 bps. Hours at or beyond the hurdle: 0. Max next-settlement edge 1.38 bps. Best rolling 24h hindsight sum 3.784 bps is not a fill. No fill. These public hourly closes do not clear this pair's own all-in cost. This sample does not show a tradeable edge.

## Costs

- Formula `2*(5+6)+4*1+2=28`. Entry hurdle 28.0 bps. All-in charged 26.0 bps.
- Taker 5.0 bps (okx) and 6.0 bps (bitget). Maker not used.
- Fee as of 2026-11-28.
- OKX Regular user perp taker 0.0500% (5.0 bps), maker 0.0200%. research/okx_fee_table_futures_clazz4.json normal[0].takerFee=0.0005, and STRATEGY.md section 2 re-checked 2026-11-28 02:38:46 Asia/Shanghai. Maker is not used.
- Bitget public mix contract takerFeeRate 0.0006 and makerFeeRate 0.0002 on GET /api/v2/mix/market/contracts?productType=USDT-FUTURES, fetched 2026-11-28. Maker is not used.

## Coverage

- 2026-10-29 19:00 to 2026-11-28 07:00 Beijing, matched bars 709, dropped for missing FX 11.
- Candles left 720, right 720. Funding events 94 / 94.
- Intervals 8.0 (history_gap) and 8.0 (published_8_matches_history).

## Result

- Signals 0, trades 0, fills with positive PnL after all-in cost 0.
- End equity 10000.0000, PnL 0.0000, fees 0.0000, funding 0.0000, price PnL 0.0000.
- Max drawdown 0.0000%. Soft circuit False. Hard circuit False.
- Max absolute spread 3.552 bps. Hours beyond the hurdle 0.
- Max next-settlement edge 1.38 bps. Rolling 24h hindsight 3.7838361444330006 bps (not a fill).

Hourly closes and last trades are not bid/ask. No live order was sent.
