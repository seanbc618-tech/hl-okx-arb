# Backtest `okx_perp_vs_expiry`

OKX USDT linear perp versus one OKX USD_UM dated future. Not the HL hedge. Not directional grid/MA.

- cache `backtest/data/btc_okx_perp_expiry_30d.json`
- instruments BTC-USDT-SWAP vs BTC-USD_UM-261225
- Beijing window {'start': '2026-10-29 17:44:48 北京时间 UTC+8', 'end': '2026-11-28 17:44:48 北京时间 UTC+8'}
- bars 720
- entry 32 bps, round-trip cost 28 bps, hold 24h/48h

- mean -75.24422, median -63.59874, min -752.44815, max 385.45086
min is the negative extreme only. max is the positive extreme.

- trades 23, end equity 9599.0755, pnl -400.9245, max drawdown 5.0939%
- soft True, hard True daily loss 4.009% >= 4.0%

BTC OKX perp vs BTC-USD_UM-261225 hourly mid mean -75.24422, median -63.59874, min -752.44815 (negative extreme only), max 385.45086 (positive extreme). A side reached the 32 bps entry. Round trip charged at 28 bps (four OKX taker legs plus 8 bps slip), not maker fees. Hold is 24h/48h, not to expiry. Trades 23. Not a 30% annualized claim.

This sample is not a 30% annualized claim.

The widest hourly last was perp 75815 vs dated future 81742.7 (about -752 bps). That is a public close, not an order book, so those 23 round trips are not evidence of a fillable edge. The simulation lost about 401 USD and raised the soft circuit and the 4% daily-loss hard circuit.
