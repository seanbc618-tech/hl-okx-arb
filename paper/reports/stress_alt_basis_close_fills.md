# Stress test: 90d/180d alt `hl_okx_basis` closes

Paper research on cached public candles. No API keys, no live orders, no new order books.
This file does not replace `backtest_hl_okx_basis_*` or any `*_30d.json` / `*_90d.json` / `*_180d.json` report.
The published fills stay close-to-close. They are not a 30% annualized result.

## What was tested

Coins NEAR, OP, AAVE, and DOGE. Strategy `hl_okx_basis`, entry 40 bps, stop 20 bps, converge 6 bps, hold 24h/48h.
Published reserve is 27.0 bps (19.0 taker + 8.0 slip) on the OKX entry notional. Maker fees are not used.
The published hedge fill reserves major_slip_buffer_bps (8) plus 19 bps of taker on the OKX entry notional, including for alts. The config also stores alt_slip_buffer_bps 16, which is the extra width inside the 40 bps entry gate (19 + 16 + 5) and is not what the simulator deducts. Wider-slip rows charge 16, 24, and 32 instead of 8. None of those rows uses a maker fee, and none lowers the 8 bps floor.

Matched hourly bars, not the cache's span field:

- NEAR 90d matched bars 2160, gaps 0, last-minus-first span 2159.0 hours, coverage.overlap_hours field 2159.0 (that field is the span, so it prints 2159/4319 when the bar count is 2160/4320).
- NEAR 180d matched bars 4320, gaps 0, last-minus-first span 4319.0 hours, coverage.overlap_hours field 4319.0 (that field is the span, so it prints 2159/4319 when the bar count is 2160/4320).
- OP 90d matched bars 2160, gaps 0, last-minus-first span 2159.0 hours, coverage.overlap_hours field 2159.0 (that field is the span, so it prints 2159/4319 when the bar count is 2160/4320).
- OP 180d matched bars 4320, gaps 0, last-minus-first span 4319.0 hours, coverage.overlap_hours field 4319.0 (that field is the span, so it prints 2159/4319 when the bar count is 2160/4320).
- AAVE 90d matched bars 2160, gaps 0, last-minus-first span 2159.0 hours, coverage.overlap_hours field 2159.0 (that field is the span, so it prints 2159/4319 when the bar count is 2160/4320).
- AAVE 180d matched bars 4320, gaps 0, last-minus-first span 4319.0 hours, coverage.overlap_hours field 4319.0 (that field is the span, so it prints 2159/4319 when the bar count is 2160/4320).
- DOGE 90d matched bars 2160, gaps 0, last-minus-first span 2159.0 hours, coverage.overlap_hours field 2159.0 (that field is the span, so it prints 2159/4319 when the bar count is 2160/4320).
- DOGE 180d matched bars 4320, gaps 0, last-minus-first span 4319.0 hours, coverage.overlap_hours field 4319.0 (that field is the span, so it prints 2159/4319 when the bar count is 2160/4320).

## Public data that is missing

The cached public files are hourly OHLC candles plus funding history. OKX rows are ts, open, high, low, close, volume fields, and confirm. HL rows are t, T, s, i, o, c, h, l, v, n. There is no bid, ask, trade print, or L2 book. High and low are each venue's own hour range. They are not a simultaneous cross-venue spread, so they are not used as a fill. A flat extra charge of N bps on the OKX entry notional is the same dollar amount as raising the reserved slip buffer by N bps. That charge is the cost stress in the slip table. It is not a reconstructed book.

- Pack keys: coin, coverage, days, end_ms, fetched, hl_candles, hl_funding, okx_candles, okx_funding, okx_inst_id, requested_days, sources, start_ms, window_bjt.
- OKX candle width 9: ts, open, high, low, close, vol, volCcy, volCcyQuote, confirm.
- HL candle fields: T, c, h, i, l, n, o, s, t, v.
- Sources recorded on the cache: `{"okx_candles": "https://www.okx.com/api/v5/market/history-candles", "okx_funding": "https://www.okx.com/api/v5/public/funding-rate-history", "hl_candles": "POST https://api.hyperliquid.xyz/info {type:candleSnapshot}", "hl_funding": "POST https://api.hyperliquid.xyz/info {type:fundingHistory}"}`.
- Bid, ask, and L2 are absent. A mid-versus-book haircut cannot be measured from these files.
- Raising the slip buffer is the cost sensitivity that can be run. It uses the same notional unit as the published fee.

## Recorded trades

Spread is OKX minus HL, in bps of the pair mid. Negative means OKX is cheaper.
For a losh hedge (long OKX, short HL) the candle rule's `stop_adverse` fires when the close spread has risen by at least 20 bps from the entry close. That is a 20 bps move back toward zero, which is the profitable direction of this hedge. The rule does not fire because the spread became more negative. The reason string is the one the strategy writes. The exit prices are still hourly closes.

| coin | windows | entry Beijing | exit Beijing | hold h | dir | entry close | entry open | exit close | exit open | published net slip 8 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| NEAR | 180d | 2026-08-22 05:00 | 2026-08-22 07:00 | 2 | losh | -48.30304 | -14.57271 | -17.79586 | -27.18075 | 7.0849 |
| NEAR | 90d,180d | 2026-10-05 11:00 | 2026-10-05 12:00 | 1 | losh | -53.99724 | -10.74038 | -4.31739 | -51.73604 | 23.0069 |
| OP | 90d,180d | 2026-09-23 22:00 | 2026-09-23 23:00 | 1 | losh | -44.33186 | -16.49918 | -8.13736 | 7.14201 | 9.5970 |
| AAVE | 180d | 2026-08-22 04:00 | 2026-08-22 06:00 | 2 | losh | -49.65753 | -15.44402 | -23.17497 | -38.54197 | 0.0624 |
| DOGE | 180d | 2026-08-22 05:00 | 2026-08-22 06:00 | 1 | losh | -66.07690 | -23.32975 | -21.32841 | -65.31863 | 18.4819 |

AAVE and DOGE have no `hl_okx_basis` trade inside the 90d window. Their only trade is on 2026-08-22, which the 180d cache includes and the 90d cache does not. OP's one trade, and NEAR's 2026-10-05 trade, sit in both windows. NEAR's 2026-08-22 trade is 180d only. Replay trade counts match the published 90d and 180d reports.

Every entry close is past -40 bps. Every entry open is between about -10 and -24 bps, inside the 40 bps gate. Every exit reason is `stop_adverse`. Holds are 1 or 2 hourly closes.

## Wider slip

Same close prices and the same published funding. Only the reserved slip changes. 8 bps is the published simulator. 16 bps is `alt_slip_buffer_bps` from config, which the simulator does not currently deduct.

| coin | entry Beijing | net slip 8 | net slip 16 | net slip 24 | net slip 32 | still positive at 16 | still positive at 32 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| NEAR | 2026-08-22 05:00 | 7.0849 | -0.8957 | -8.8764 | -16.8571 | false | false |
| NEAR | 2026-10-05 11:00 | 23.0069 | 15.0285 | 7.0501 | -0.9283 | true | false |
| OP | 2026-09-23 22:00 | 9.5970 | 1.6147 | -6.3676 | -14.3498 | true | false |
| AAVE | 2026-08-22 04:00 | 0.0624 | -7.9177 | -15.8978 | -23.8780 | false | false |
| DOGE | 2026-08-22 05:00 | 18.4819 | 10.5083 | 2.5347 | -5.4389 | true | false |

An extra flat haircut of N bps versus the close, charged on the same OKX entry notional, moves these nets by the same dollars as the slip row N bps wider than 8. There is no separate book-based haircut.

## Same-bar open, close, and the next print

The simulator stamps the hourly close at the candle's open time and fills that close. The close is knowable at the end of the hour. The other paired prints in the cache are that hour's open and the next hour's open.
High-low ranges below are per venue. They are not crossed into a synthetic spread.

### NEAR 2026-08-22 05:00 to 2026-08-22 07:00

- Direction `losh`, reason `stop_adverse`, hold 2.0 hour(s), windows 180d.
- Entry close spread -48.30304 bps. Entry open spread -14.57271 bps. Open was past 40 bps: false.
- Exit close spread -17.79586 bps. Exit open spread -27.18075 bps.
- Entry hour range, OKX / HL: 275.23 / 300.28 bps. Open-to-close return: 218.75 / 253.28 bps.
- Exit hour range, OKX / HL: 178.12 / 178.82 bps. Open-to-close return: -95.77 / -105.06 bps.
- Next hour open spread -50.86470 bps. Still past 40 bps: true. Boundary gap, next open minus this close, OKX / HL: -5.097 / -2.536 bps.
- Published slip-8 price / funding / fee / net: 30.5072 / 3.5125 / 26.9348 / 7.0849.
- Fill at the signal hour's open, exit at the published stop close, slip 8: net -27.0281. The open was not an entry signal.
- Fill at the next hour's open, exit at the published stop close, slip 8 / 16: net 11.6327 / 3.6531.
- Fill at the next open and exit at the following hour's open, slip 8 / 16: net 11.6327 / 3.6531.
- Path (Beijing, open spread / close spread):
  - 2026-08-22 04:00: -14.95407 / -12.49219
  - 2026-08-22 05:00: -14.57271 / -48.30304
  - 2026-08-22 06:00: -50.86470 / -28.68863
  - 2026-08-22 07:00: -27.18075 / -17.79586
  - 2026-08-22 08:00: -17.79586 / -25.59534
  - 2026-08-22 09:00: -25.59534 / -23.85212

### NEAR 2026-10-05 11:00 to 2026-10-05 12:00

- Direction `losh`, reason `stop_adverse`, hold 1.0 hour(s), windows 90d, 180d.
- Entry close spread -53.99724 bps. Entry open spread -10.74038 bps. Open was past 40 bps: false.
- Exit close spread -4.31739 bps. Exit open spread -51.73604 bps.
- Entry hour range, OKX / HL: 305.85 / 230.82 bps. Open-to-close return: -188.56 / -146.03 bps.
- Exit hour range, OKX / HL: 152.17 / 151.49 bps. Open-to-close return: 49.60 / 2.06 bps.
- Next hour open spread -51.73604 bps. Still past 40 bps: true. Boundary gap, next open minus this close, OKX / HL: 0.000 / -2.261 bps.
- Published slip-8 price / funding / fee / net: 49.6692 / 0.2648 / 26.9271 / 23.0069.
- Fill at the signal hour's open, exit at the published stop close, slip 8: net -20.2404. The open was not an entry signal.
- Fill at the next hour's open, exit at the published stop close, slip 8 / 16: net 20.6027 / 12.6234.
- Fill at the next open and exit at the following hour's open, slip 8 / 16: net 20.6027 / 12.6234.
- The published hold is one hourly close. A next-open entry is that next bar's open, and the published exit is that same bar's close. The causal round trip is one hour's open versus its close.
- Path (Beijing, open spread / close spread):
  - 2026-10-05 10:00: -12.32286 / -14.78736
  - 2026-10-05 11:00: -10.74038 / -53.99724
  - 2026-10-05 12:00: -51.73604 / -4.31739
  - 2026-10-05 13:00: -4.31739 / -16.75242
  - 2026-10-05 14:00: -14.56316 / -15.41228

### OP 2026-09-23 22:00 to 2026-09-23 23:00

- Direction `losh`, reason `stop_adverse`, hold 1.0 hour(s), windows 90d, 180d.
- Entry close spread -44.33186 bps. Entry open spread -16.49918 bps. Open was past 40 bps: false.
- Exit close spread -8.13736 bps. Exit open spread 7.14201 bps.
- Entry hour range, OKX / HL: 825.93 / 736.18 bps. Open-to-close return: -539.67 / -513.30 bps.
- Exit hour range, OKX / HL: 367.14 / 349.76 bps. Open-to-close return: -255.43 / -240.53 bps.
- Next hour open spread 7.14201 bps. Still past 40 bps: false. Boundary gap, next open minus this close, OKX / HL: 1.587 / -49.763 bps.
- Published slip-8 price / funding / fee / net: 36.4155 / 0.1217 / 26.9402 / 9.5970.
- Fill at the signal hour's open, exit at the published stop close, slip 8: net -17.8629. The open was not an entry signal.
- Fill at the next hour's open, exit at the published stop close, slip 8 / 16: net -42.9565 / -50.9594.
- Fill at the next open and exit at the following hour's open, slip 8 / 16: net -50.8921 / -58.8949.
- The published hold is one hourly close. A next-open entry is that next bar's open, and the published exit is that same bar's close. The causal round trip is one hour's open versus its close.
- Path (Beijing, open spread / close spread):
  - 2026-09-23 21:00: -2.96560 / -5.25269
  - 2026-09-23 22:00: -16.49918 / -44.33186
  - 2026-09-23 23:00: 7.14201 / -8.13736
  - 2026-09-24 00:00: -16.26942 / -15.99872
  - 2026-09-24 01:00: -8.00320 / -16.75510

### AAVE 2026-08-22 04:00 to 2026-08-22 06:00

- Direction `losh`, reason `stop_adverse`, hold 2.0 hour(s), windows 180d.
- Entry close spread -49.65753 bps. Entry open spread -15.44402 bps. Open was past 40 bps: false.
- Exit close spread -23.17497 bps. Exit open spread -38.54197 bps.
- Entry hour range, OKX / HL: 608.53 / 636.26 bps. Open-to-close return: 592.78 / 629.08 bps.
- Exit hour range, OKX / HL: 226.22 / 254.63 bps. Open-to-close return: -84.63 / -99.85 bps.
- Next hour open spread -49.65753 bps. Still past 40 bps: true. Boundary gap, next open minus this close, OKX / HL: 0.000 / 0.000 bps.
- Published slip-8 price / funding / fee / net: 25.6849 / 1.3105 / 26.9330 / 0.0624.
- Fill at the signal hour's open, exit at the published stop close, slip 8: net -35.5818. The open was not an entry signal.
- Fill at the next hour's open, exit at the published stop close, slip 8 / 16: net 4.3769 / -3.6033.
- Fill at the next open and exit at the following hour's open, slip 8 / 16: net 4.3769 / -3.6033.
- Path (Beijing, open spread / close spread):
  - 2026-08-22 03:00: -13.66680 / -14.53620
  - 2026-08-22 04:00: -15.44402 / -49.65753
  - 2026-08-22 05:00: -49.65753 / -41.81527
  - 2026-08-22 06:00: -38.54197 / -23.17497
  - 2026-08-22 07:00: -23.17497 / -19.53125
  - 2026-08-22 08:00: -21.15541 / -17.70624

### DOGE 2026-08-22 05:00 to 2026-08-22 06:00

- Direction `losh`, reason `stop_adverse`, hold 1.0 hour(s), windows 180d.
- Entry close spread -66.07690 bps. Entry open spread -23.32975 bps. Open was past 40 bps: false.
- Exit close spread -21.32841 bps. Exit open spread -65.31863 bps.
- Entry hour range, OKX / HL: 527.75 / 573.02 bps. Open-to-close return: 500.34 / 545.33 bps.
- Exit hour range, OKX / HL: 362.23 / 329.02 bps. Open-to-close return: 264.97 / 219.91 bps.
- Next hour open spread -65.31863 bps. Still past 40 bps: true. Boundary gap, next open minus this close, OKX / HL: 0.000 / -0.758 bps.
- Published slip-8 price / funding / fee / net: 44.2324 / 1.1603 / 26.9108 / 18.4819.
- Fill at the signal hour's open, exit at the published stop close, slip 8: net -25.4045. The open was not an entry signal.
- Fill at the next hour's open, exit at the published stop close, slip 8 / 16: net 20.4527 / 12.4788.
- Fill at the next open and exit at the following hour's open, slip 8 / 16: net 21.5395 / 13.5656.
- The published hold is one hourly close. A next-open entry is that next bar's open, and the published exit is that same bar's close. The causal round trip is one hour's open versus its close.
- Path (Beijing, open spread / close spread):
  - 2026-08-22 04:00: -16.47640 / -26.41343
  - 2026-08-22 05:00: -23.32975 / -66.07690
  - 2026-08-22 06:00: -65.31863 / -21.32841
  - 2026-08-22 07:00: -20.26837 / -10.69881
  - 2026-08-22 08:00: -9.60657 / -19.37963

## Majors on those hours

BTC, ETH, and SOL close spreads on the entry and exit hours stayed inside the 32 bps major gate. The alt extremes are not a complex-wide USDC print that also pushed BTC through 32 bps.

| coin | Beijing | open spread | close spread |
| --- | --- | --- | --- |
| BTC | 2026-08-22 04:00 | -2.59710 | -2.59355 |
| BTC | 2026-08-22 05:00 | -2.46453 | -7.15669 |
| BTC | 2026-08-22 06:00 | -7.28399 | -4.47319 |
| BTC | 2026-08-22 07:00 | -5.47970 | -8.35990 |
| BTC | 2026-09-23 22:00 | -9.53334 | -4.18785 |
| BTC | 2026-09-23 23:00 | -4.18785 | -4.65646 |
| BTC | 2026-10-05 11:00 | -2.89046 | -2.12672 |
| BTC | 2026-10-05 12:00 | -2.12672 | -2.67800 |
| ETH | 2026-08-22 04:00 | -5.47028 | -7.41501 |
| ETH | 2026-08-22 05:00 | -6.96450 | -10.93559 |
| ETH | 2026-08-22 06:00 | -10.93559 | -3.60761 |
| ETH | 2026-08-22 07:00 | -7.53087 | -9.53478 |
| ETH | 2026-09-23 22:00 | -9.31471 | -8.66920 |
| ETH | 2026-09-23 23:00 | -9.08009 | -6.73995 |
| ETH | 2026-10-05 11:00 | -2.34408 | -3.68256 |
| ETH | 2026-10-05 12:00 | -3.27754 | -4.36728 |
| SOL | 2026-08-22 04:00 | -9.78189 | -6.63978 |
| SOL | 2026-08-22 05:00 | -5.87742 | -10.98532 |
| SOL | 2026-08-22 06:00 | -10.23803 | -9.11664 |
| SOL | 2026-08-22 07:00 | -9.22162 | -11.94590 |
| SOL | 2026-09-23 22:00 | -7.70713 | -10.42481 |
| SOL | 2026-09-23 23:00 | -10.42481 | -8.78426 |
| SOL | 2026-10-05 11:00 | 0.00000 | -0.83081 |
| SOL | 2026-10-05 12:00 | -0.83081 | -0.83019 |

## 180d close-extreme census

Counted on matched hourly closes. Entry gates were not lowered to pull in the 32 bps readings.

| coin | bars | close abs >= 32 | close abs >= 40 | close <= -40 | close >= +40 | open abs >= 40 | same bar open and close past 40, same sign | close min | close max |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| AAVE | 4320 | 2 | 2 | 2 | 0 | 1 | 1 | -49.65753 | 15.87874 |
| ADA | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -29.84047 | 18.32454 |
| ARB | 4320 | 4 | 0 | 0 | 0 | 1 | 0 | -37.14362 | 18.92983 |
| AVAX | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -25.72233 | 16.02914 |
| BCH | 4320 | 5 | 0 | 0 | 0 | 2 | 0 | -36.29764 | 29.08245 |
| BNB | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -20.30796 | 13.49266 |
| BTC | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -15.63554 | 10.73854 |
| DOGE | 4320 | 1 | 1 | 1 | 0 | 1 | 0 | -66.07690 | 17.00875 |
| DOT | 4320 | 4 | 0 | 0 | 0 | 1 | 0 | -38.00311 | 33.69442 |
| ETH | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -23.21371 | 15.15843 |
| HYPE | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -18.77698 | 20.58506 |
| LINK | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -31.87251 | 14.82486 |
| LTC | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -25.94248 | 14.30232 |
| NEAR | 4320 | 3 | 2 | 2 | 0 | 2 | 0 | -53.99724 | 24.49038 |
| OP | 4320 | 6 | 1 | 1 | 0 | 6 | 0 | -44.33186 | 38.80930 |
| SOL | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -18.24071 | 13.61892 |
| SUI | 4320 | 1 | 0 | 0 | 0 | 0 | 0 | -32.63203 | 17.71382 |
| XRP | 4320 | 0 | 0 | 0 | 0 | 0 | 0 | -22.83928 | 13.23517 |

Only AAVE, DOGE, NEAR, and OP have a close past 40 bps. The only hour whose open and close are both past 40 bps with the same sign is one AAVE hour (the 2026-08-22 05:00 bar on the path above: open about -49.7 bps, close about -41.8 bps). Every published entry hour still has an open inside 40 bps. A gate that required the entry hour's own open and close both past 40 bps would have skipped all five published entries.

## Stricter plugin: `confirmed_hl_okx_basis`

This plugin uses the existing Intent interface. It is not the default. `config.yaml` stays `hl_okx_basis`.
A candle entry requires the previous hourly close and the current hourly close both past 32 bps (BTC, ETH, SOL) or 40 bps (every other coin), with the same sign. The stop, the 24h/48h hold, the 27 bps reserve, and the shared risk caps are the parent's. The host still fills closes, not books.
Switch: `python -m paper.cli backtest --strategy confirmed_hl_okx_basis --coin AAVE --days 180`.

Signed PnL is the host's trade PnL after fees and funding. An empty trade list is a real zero, not a skipped run.

| days | coin | bars | trades | end equity | pnl | max dd % | soft | hard | signed trade pnl |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 90 | BTC | 2160 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 90 | AAVE | 2160 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 90 | DOGE | 2160 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 90 | ETH | 2160 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 90 | NEAR | 2160 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 90 | OP | 2160 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 90 | SOL | 2160 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | BTC | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | AAVE | 4320 | 1 | 10000.6444 | 0.6444 | 0.2694 | False | False | 0.6444 |
| 180 | ADA | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | ARB | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | AVAX | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | BCH | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | BNB | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | DOGE | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | DOT | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | ETH | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | HYPE | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | LINK | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | LTC | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | NEAR | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | OP | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | SOL | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | SUI | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |
| 180 | XRP | 4320 | 0 | 10000.0000 | 0.0000 | 0.0000 | False | False | (none) |

Rows with a trade are the whole non-zero set. Every other cached coin at 90d and 180d is 0 trades, end equity 10000, drawdown 0, circuits false. Hindsight funding sums are not counted as fills.

## Outcome

Every recorded alt basis trade entered on a negative close past 40 bps and exited stop_adverse one or two hourly closes later. Confirmation plugin: AAVE 180d trades 1 pnl 0.6444 dd 0.2694%. NEAR 2026-08-22 05:00 close -48.30304 bps, open -14.57271 bps, hold 2.0h, published net 7.0849, slip16 -0.8957, next-open net 11.6327 (slip16 3.6531), signal-open entry net -27.0281. NEAR 2026-10-05 11:00 close -53.99724 bps, open -10.74038 bps, hold 1.0h, published net 23.0069, slip16 15.0285, next-open net 20.6027 (slip16 12.6234), signal-open entry net -20.2404. OP 2026-09-23 22:00 close -44.33186 bps, open -16.49918 bps, hold 1.0h, published net 9.597, slip16 1.6147, next-open net -42.9565 (slip16 -50.9594), signal-open entry net -17.8629. AAVE 2026-08-22 04:00 close -49.65753 bps, open -15.44402 bps, hold 2.0h, published net 0.0624, slip16 -7.9177, next-open net 4.3769 (slip16 -3.6033), signal-open entry net -35.5818. DOGE 2026-08-22 05:00 close -66.0769 bps, open -23.32975 bps, hold 1.0h, published net 18.4819, slip16 10.5083, next-open net 20.4527 (slip16 12.4788), signal-open entry net -25.4045.

Read the tables for the split. The published positive nets are the close that crossed -40 bps versus a later close, after a 27 bps reserve. They do not all survive a 16 bps slip reserve. None of them survives if the entry price is that same hour's open. OP's next open has already moved through the dislocation, and that fill loses. Where a next-open entry is still past -40 bps, the exit is still an hourly close inside a bar whose high-low range is hundreds of bps, and there is no book to show a fill inside that range.

`confirmed_hl_okx_basis` waits for a second hourly close past the locked 32/40 bps gate. That removes NEAR, OP, and DOGE, and every other cached coin, at both 90d and 180d. AAVE 180d is the only confirmation trade: pnl 0.6444 USD, price 22.1375, funding 5.4504, fees -26.9435, max drawdown 0.2694%, soft circuit False, hard circuit False. Price PnL is below the fee (price clears the fee: False). The positive net is the funding the host credited during the hold. The same prices with a 16 bps slip reserve instead of 8 bps net -7.3389. One close-to-close AAVE round trip that needs the funding credit to cover the 27 bps reserve, and that turns negative at 16 bps of slip, is not a basis edge that clears the hurdle. It is not a 30% annualized result.

No cached coin besides these four printed a 40 bps close extreme on the 180d window. Majors did not print a 32 bps close extreme. Directional `grid` and `ma_trend` were left as they are.

Remaining blocker: without historical bids, asks, or prints, a mid-versus-book haircut cannot be measured. The slip table is the substitute, and it is a charge, not a book. These samples still cannot support live fill quality or a 30% annualized claim.
