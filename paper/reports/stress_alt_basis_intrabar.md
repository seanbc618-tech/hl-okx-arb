# Intrabar check: five alt `hl_okx_basis` hours

Public candles only. This file sits beside `stress_alt_basis_close_fills.md` and does not replace its figures.
No order book, bid, ask, trade print, or L2 was requested. These 1m and 5m candles would still not be books.
This is not a live-trading result. The 32/40 bps entry gates and the 27 bps next-settlement funding hurdle are unchanged. Known next-settlement funding edges remain far below 27 bps; this check does not revise that.

Fetched 2026-11-28 18:44:35 北京时间 (2026-11-28 10:44:35 UTC).
OKX: `GET https://www.okx.com/api/v5/market/history-candles`.
Hyperliquid: `POST https://api.hyperliquid.xyz/info {type:candleSnapshot}`.
Saved responses: `backtest/data/alt_basis_intrabar_1m_5m.json`. Locked `btc_30d.json` and the existing `*_30d.json`, `*_90d.json`, `*_180d.json`, and `btc_30d_refresh.json` files were not written.

Hyperliquid candleSnapshot returned 0 one-minute bars and 0 five-minute bars in every listed window. OKX history-candles returned a complete 1m and 5m grid. The cross-venue spread needs both. No OKX-only path was used as a spread, and no bars were invented for Hyperliquid. Minutes past 40 bps are unknown, not zero.

## What came back

The pull is half-open. `end` is the next hour's open, so the listed cover hours are included through their last minute.
Hyperliquid `1h` is a control that the same `candleSnapshot` call recognizes the coin and the clock. It is the hourly candle this repo already uses. It is not a 1m or 5m path.

| trade entry (Beijing) | hours covered | pull start | pull end (exclusive) | OKX 1m n / gaps | OKX 5m n / gaps | HL 1m | HL 5m | HL 1h in window | spread measured |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 2026-08-22 05:00 NEAR hold 2h | 04:00, 05:00, 06:00, 07:00 | 2026-08-22 04:00 | 2026-08-22 08:00 | 240 / 0 | 48 / 0 | 0 | 0 | 4 | no |
| 2026-10-05 11:00 NEAR hold 1h | 10:00, 11:00, 12:00 | 2026-10-05 10:00 | 2026-10-05 13:00 | 180 / 0 | 36 / 0 | 0 | 0 | 3 | no |
| 2026-09-23 22:00 OP hold 1h | 21:00, 22:00, 23:00 | 2026-09-23 21:00 | 2026-09-24 00:00 | 180 / 0 | 36 / 0 | 0 | 0 | 3 | no |
| 2026-08-22 04:00 AAVE hold 2h | 03:00, 04:00, 05:00, 06:00 | 2026-08-22 03:00 | 2026-08-22 07:00 | 240 / 0 | 48 / 0 | 0 | 0 | 4 | no |
| 2026-08-22 05:00 DOGE hold 1h | 04:00, 05:00, 06:00 | 2026-08-22 04:00 | 2026-08-22 07:00 | 180 / 0 | 36 / 0 | 0 | 0 | 3 | no |

OKX 1m first/last stamps match the pull: the first bar opens at the start hour and the last bar opens at the final minute inside the window (for example 07:59 when the window ends at 08:00). OKX 5m ends on the last 5-minute open inside the window (07:55 or 12:55 or 23:55). Gap count is zero on every OKX series. Unconfirmed OKX candles in these windows: see the JSON (`unconfirmed`).

## Each trade

The hourly open and close spreads below are copied from `stress_alt_basis_close_fills.json`. They are not recomputed here, and they are not changed.
Because Hyperliquid returned no 1m or 5m bars, there is no OKX-minus-HL minute path to set against the 40 bps gate. How long the spread stayed past 40 bps inside the hour is unknown.

### NEAR 2026-08-22 05:00 hold 2h

- Cover hours (Beijing): 2026-08-22 04:00, 2026-08-22 05:00, 2026-08-22 06:00, 2026-08-22 07:00.
- Pulled 2026-08-22 04:00 inclusive through 2026-08-22 08:00 exclusive.
- OKX 1m: 240 bars, 2026-08-22 04:00 to 2026-08-22 07:59, gaps 0.
- OKX 5m: 48 bars, 2026-08-22 04:00 to 2026-08-22 07:55, gaps 0.
- HL 1m returned 0, of which 0 open inside the window.
- HL 5m returned 0, of which 0 open inside the window.
- HL 1h control inside the window: 4 bars. That does not fill in the missing minutes.
- Hourly prints already reported: entry open -14.57271 bps, entry close -48.30304 bps, exit open -27.18075 bps, exit close -17.79586 bps.
- 1m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.
- 5m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.

### NEAR 2026-10-05 11:00 hold 1h

- Cover hours (Beijing): 2026-10-05 10:00, 2026-10-05 11:00, 2026-10-05 12:00.
- Pulled 2026-10-05 10:00 inclusive through 2026-10-05 13:00 exclusive.
- OKX 1m: 180 bars, 2026-10-05 10:00 to 2026-10-05 12:59, gaps 0.
- OKX 5m: 36 bars, 2026-10-05 10:00 to 2026-10-05 12:55, gaps 0.
- HL 1m returned 0, of which 0 open inside the window.
- HL 5m returned 0, of which 0 open inside the window.
- HL 1h control inside the window: 3 bars. That does not fill in the missing minutes.
- Hourly prints already reported: entry open -10.74038 bps, entry close -53.99724 bps, exit open -51.73604 bps, exit close -4.31739 bps.
- 1m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.
- 5m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.

### OP 2026-09-23 22:00 hold 1h

- Cover hours (Beijing): 2026-09-23 21:00, 2026-09-23 22:00, 2026-09-23 23:00.
- Pulled 2026-09-23 21:00 inclusive through 2026-09-24 00:00 exclusive.
- OKX 1m: 180 bars, 2026-09-23 21:00 to 2026-09-23 23:59, gaps 0.
- OKX 5m: 36 bars, 2026-09-23 21:00 to 2026-09-23 23:55, gaps 0.
- HL 1m returned 0, of which 0 open inside the window.
- HL 5m returned 0, of which 0 open inside the window.
- HL 1h control inside the window: 3 bars. That does not fill in the missing minutes.
- Hourly prints already reported: entry open -16.49918 bps, entry close -44.33186 bps, exit open 7.14201 bps, exit close -8.13736 bps.
- 1m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.
- 5m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.

### AAVE 2026-08-22 04:00 hold 2h

- Cover hours (Beijing): 2026-08-22 03:00, 2026-08-22 04:00, 2026-08-22 05:00, 2026-08-22 06:00.
- Pulled 2026-08-22 03:00 inclusive through 2026-08-22 07:00 exclusive.
- OKX 1m: 240 bars, 2026-08-22 03:00 to 2026-08-22 06:59, gaps 0.
- OKX 5m: 48 bars, 2026-08-22 03:00 to 2026-08-22 06:55, gaps 0.
- HL 1m returned 0, of which 0 open inside the window.
- HL 5m returned 0, of which 0 open inside the window.
- HL 1h control inside the window: 4 bars. That does not fill in the missing minutes.
- Hourly prints already reported: entry open -15.44402 bps, entry close -49.65753 bps, exit open -38.54197 bps, exit close -23.17497 bps.
- 1m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.
- 5m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.

### DOGE 2026-08-22 05:00 hold 1h

- Cover hours (Beijing): 2026-08-22 04:00, 2026-08-22 05:00, 2026-08-22 06:00.
- Pulled 2026-08-22 04:00 inclusive through 2026-08-22 07:00 exclusive.
- OKX 1m: 180 bars, 2026-08-22 04:00 to 2026-08-22 06:59, gaps 0.
- OKX 5m: 36 bars, 2026-08-22 04:00 to 2026-08-22 06:55, gaps 0.
- HL 1m returned 0, of which 0 open inside the window.
- HL 5m returned 0, of which 0 open inside the window.
- HL 1h control inside the window: 3 bars. That does not fill in the missing minutes.
- Hourly prints already reported: entry open -23.32975 bps, entry close -66.0769 bps, exit open -65.31863 bps, exit close -21.32841 bps.
- 1m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.
- 5m: not measured (missing_hl_candles). How long the spread stayed past 40 bps is unknown, not zero.

## Hyperliquid does accept 1m and 5m

On this fetch, a NEAR `candleSnapshot` for roughly 2026-11-28 16:44 to 2026-11-28 18:44 returned 1m n=121 and 5m n=25. The interval names are valid. The five trade windows, which sit in August, September, and October 2026, returned none. The recent bars are not used as a path for those trades.

## What this does not say

An empty Hyperliquid response is not a measurement that the spread stayed inside 40 bps. It is a missing series.
OKX 1m and 5m OHLC are not a cross-venue mid, and they are not a book. No duration past 40 bps is claimed.
The hourly stress conclusions stand: those fills are close-to-close, the entry opens were inside 40 bps, and several of them fail a wider slip or a next-open fill. This file does not edit those numbers.
Funding carry is untouched. The next-settlement hurdle stays 27 bps. This sample still cannot support a live fill or a 30% annualized claim.
