# cross_venue_funding BTC bybit vs bitget

bybit/bitget BTC cross_venue_funding. Hurdle 29 bps = 2*(5.5+6)+4*1+2=29. All-in cost charged on a fill is 27 bps (taker round trip plus 4 x 1 bp slip). Maker was not used. Matched hourly bars 709 from 2026-10-29 19:00 to 2026-11-28 07:00 Beijing. Max absolute USD close spread 3.946 bps. Hours at or beyond the hurdle: 0. Funding history is missing for at least one venue (Bybit v5 market API returned CloudFront HTTP 403 from this host, and no official funding-rate archive was found under public.bybit.com. Funding is not scored for this venue.). No funding fill is claimed. No fill. These public hourly closes do not clear this pair's own all-in cost. This sample does not show a tradeable edge.

## Costs

- Formula `2*(5.5+6)+4*1+2=29`. Entry hurdle 29.0 bps. All-in charged 27.0 bps.
- Taker 5.5 bps (bybit) and 6.0 bps (bitget). Maker not used.
- Fee as of 2026-11-28.
- Bybit help center Trading Fee Structure https://www.bybit.com/en/help-center/article/Trading-Fee-Structure read 2026-11-28: VIP 0 Perpetual & Expiry Contracts taker 0.0550%, maker 0.0200%. Spot VIP 0 taker 0.1000% is a different column and is not used. Maker is not used.
- Bitget public mix contract takerFeeRate 0.0006 and makerFeeRate 0.0002 on GET /api/v2/mix/market/contracts?productType=USDT-FUTURES, fetched 2026-11-28. Maker is not used.

## Coverage

- 2026-10-29 19:00 to 2026-11-28 07:00 Beijing, matched bars 709, dropped for missing FX 11.
- Candles left 720, right 720. Funding events 0 / 94.
- Intervals None (missing) and 8.0 (published_8_matches_history).

## Result

- Signals 0, trades 0, fills with positive PnL after all-in cost 0.
- End equity 10000.0000, PnL 0.0000, fees 0.0000, funding 0.0000, price PnL 0.0000.
- Max drawdown 0.0000%. Soft circuit False. Hard circuit False.
- Max absolute spread 3.946 bps. Hours beyond the hurdle 0.
- Max next-settlement edge 0 bps. Rolling 24h hindsight None bps (not a fill).

Hourly closes and last trades are not bid/ask. No live order was sent.
