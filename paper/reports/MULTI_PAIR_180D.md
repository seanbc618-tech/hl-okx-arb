# Multi-pair public backtests (180 day caches)

Locked BTC cache `backtest/data/btc_30d.json` is not overwritten. Its 30-day hl_okx_basis hourly mid stays mean -1.13767, median -1.07024, min -7.94392, max +4.94665 bps, 0 trades. Min is the negative extreme only. Existing `<coin>_30d.json` files are not overwritten.

Thresholds were not loosened. Majors enter basis at 32 bps. Every other pair enters basis at 40 bps. Funding entry is the next OKX settlement plus the next HL hour versus 27 bps. `overlap_carry_screen` sends no orders; its spread flag is 40 bps.

180-day public overlap is 4319 hourly bars, about 2026-06-01 18:00 to 2026-11-28 17:00 Beijing time. Funding strategies and the screen are still 0 trades. The largest known next-settlement edge is AAVE 4.42593 bps, still below 27. A few hindsight 24h static sums exceed 27 bps (AAVE about 33.14, LINK about 30.03). Those sums use future prints and are not fills.

Basis trades, all from the negative extreme only (OKX cheaper). No positive extreme reached 40 bps. AAVE 1 trade, end equity 10000.06240, pnl +0.06240, max drawdown 0.26933%, no circuit. DOGE 1 trade, end equity 10018.48190, pnl +18.48190, max drawdown 0.26914%, no circuit. NEAR 2 trades, end equity 10030.09187, pnl +30.09187, max drawdown 0.26929%, no circuit. OP 1 trade, end equity 10009.59696, pnl +9.59696, max drawdown 0.26940%, no circuit. Hourly closes, not books. Not a 30% annualized claim.

| strategy | coin | trades | end equity | pnl | max dd % | soft | hard | mean | median | min | max | known next edge bps |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| hl_okx_basis | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.43484 | -1.06549 | -15.63554 | 10.73854 | 0.00000 |
| funding_carry | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.43484 | -1.06549 | -15.63554 | 10.73854 | 1.17902 |
| patient_funding_carry | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.43484 | -1.06549 | -15.63554 | 10.73854 | 1.17902 |
| overlap_carry_screen | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.43484 | -1.06549 | -15.63554 | 10.73854 | 1.17902 |
| hl_okx_basis | AAVE | 1 | 10000.06243 | 0.06243 | 0.26933 | False | False | -3.82269 | -3.15632 | -49.65753 | 15.87874 | 0.00000 |
| funding_carry | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.82269 | -3.15632 | -49.65753 | 15.87874 | 4.42593 |
| patient_funding_carry | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.82269 | -3.15632 | -49.65753 | 15.87874 | 4.42593 |
| overlap_carry_screen | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.82269 | -3.15632 | -49.65753 | 15.87874 | 4.42593 |
| hl_okx_basis | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.60540 | -3.61202 | -29.84047 | 18.32454 | 0.00000 |
| funding_carry | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.60540 | -3.61202 | -29.84047 | 18.32454 | 2.74595 |
| patient_funding_carry | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.60540 | -3.61202 | -29.84047 | 18.32454 | 2.74595 |
| overlap_carry_screen | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.60540 | -3.61202 | -29.84047 | 18.32454 | 2.74595 |
| hl_okx_basis | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.44720 | -2.64278 | -37.14362 | 18.92983 | 0.00000 |
| funding_carry | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.44720 | -2.64278 | -37.14362 | 18.92983 | 3.09417 |
| patient_funding_carry | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.44720 | -2.64278 | -37.14362 | 18.92983 | 3.09417 |
| overlap_carry_screen | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.44720 | -2.64278 | -37.14362 | 18.92983 | 3.09417 |
| hl_okx_basis | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.64544 | -2.24611 | -25.72233 | 16.02914 | 0.00000 |
| funding_carry | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.64544 | -2.24611 | -25.72233 | 16.02914 | 2.27609 |
| patient_funding_carry | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.64544 | -2.24611 | -25.72233 | 16.02914 | 2.27609 |
| overlap_carry_screen | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.64544 | -2.24611 | -25.72233 | 16.02914 | 2.27609 |
| hl_okx_basis | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.62791 | -3.22882 | -36.29764 | 29.08245 | 0.00000 |
| funding_carry | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.62791 | -3.22882 | -36.29764 | 29.08245 | 2.42597 |
| patient_funding_carry | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.62791 | -3.22882 | -36.29764 | 29.08245 | 2.42597 |
| overlap_carry_screen | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.62791 | -3.22882 | -36.29764 | 29.08245 | 2.42597 |
| hl_okx_basis | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.22900 | -1.79788 | -20.30796 | 13.49266 | 0.00000 |
| funding_carry | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.22900 | -1.79788 | -20.30796 | 13.49266 | 4.29769 |
| patient_funding_carry | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.22900 | -1.79788 | -20.30796 | 13.49266 | 4.29769 |
| overlap_carry_screen | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.22900 | -1.79788 | -20.30796 | 13.49266 | 4.29769 |
| hl_okx_basis | DOGE | 1 | 10018.48186 | 18.48186 | 0.26911 | False | False | -2.56810 | -2.00621 | -66.07690 | 17.00875 | 0.00000 |
| funding_carry | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.56810 | -2.00621 | -66.07690 | 17.00875 | 3.79508 |
| patient_funding_carry | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.56810 | -2.00621 | -66.07690 | 17.00875 | 3.79508 |
| overlap_carry_screen | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.56810 | -2.00621 | -66.07690 | 17.00875 | 3.79508 |
| hl_okx_basis | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.89640 | -1.69590 | -38.00311 | 33.69442 | 0.00000 |
| funding_carry | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.89640 | -1.69590 | -38.00311 | 33.69442 | 3.44209 |
| patient_funding_carry | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.89640 | -1.69590 | -38.00311 | 33.69442 | 3.44209 |
| overlap_carry_screen | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.89640 | -1.69590 | -38.00311 | 33.69442 | 3.44209 |
| hl_okx_basis | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.84471 | -1.25154 | -23.21371 | 15.15843 | 0.00000 |
| funding_carry | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.84471 | -1.25154 | -23.21371 | 15.15843 | 1.77600 |
| patient_funding_carry | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.84471 | -1.25154 | -23.21371 | 15.15843 | 1.77600 |
| overlap_carry_screen | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.84471 | -1.25154 | -23.21371 | 15.15843 | 1.77600 |
| hl_okx_basis | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 2.55101 | 2.88538 | -18.77698 | 20.58506 | 0.00000 |
| funding_carry | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 2.55101 | 2.88538 | -18.77698 | 20.58506 | 1.81011 |
| patient_funding_carry | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 2.55101 | 2.88538 | -18.77698 | 20.58506 | 1.81011 |
| overlap_carry_screen | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 2.55101 | 2.88538 | -18.77698 | 20.58506 | 1.81011 |
| hl_okx_basis | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.19922 | -2.60609 | -31.87251 | 14.82486 | 0.00000 |
| funding_carry | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.19922 | -2.60609 | -31.87251 | 14.82486 | 3.01565 |
| patient_funding_carry | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.19922 | -2.60609 | -31.87251 | 14.82486 | 3.01565 |
| overlap_carry_screen | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.19922 | -2.60609 | -31.87251 | 14.82486 | 3.01565 |
| hl_okx_basis | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.17270 | -3.61825 | -25.94248 | 14.30232 | 0.00000 |
| funding_carry | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.17270 | -3.61825 | -25.94248 | 14.30232 | 1.86664 |
| patient_funding_carry | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.17270 | -3.61825 | -25.94248 | 14.30232 | 1.86664 |
| overlap_carry_screen | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.17270 | -3.61825 | -25.94248 | 14.30232 | 1.86664 |
| hl_okx_basis | NEAR | 2 | 10030.09186 | 30.09186 | 0.26935 | False | False | -6.77792 | -6.30321 | -53.99724 | 24.49038 | 0.00000 |
| funding_carry | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -6.77792 | -6.30321 | -53.99724 | 24.49038 | 3.05282 |
| patient_funding_carry | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -6.77792 | -6.30321 | -53.99724 | 24.49038 | 3.05282 |
| overlap_carry_screen | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -6.77792 | -6.30321 | -53.99724 | 24.49038 | 3.05282 |
| hl_okx_basis | OP | 1 | 10009.59696 | 9.59696 | 0.26940 | False | False | -0.49964 | 0.00000 | -44.33186 | 38.80930 | 0.00000 |
| funding_carry | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.49964 | 0.00000 | -44.33186 | 38.80930 | 3.19862 |
| patient_funding_carry | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.49964 | 0.00000 | -44.33186 | 38.80930 | 3.19862 |
| overlap_carry_screen | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.49964 | 0.00000 | -44.33186 | 38.80930 | 3.19862 |
| hl_okx_basis | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.14756 | -1.80795 | -18.24071 | 13.61892 | 0.00000 |
| funding_carry | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.14756 | -1.80795 | -18.24071 | 13.61892 | 2.66265 |
| patient_funding_carry | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.14756 | -1.80795 | -18.24071 | 13.61892 | 2.66265 |
| overlap_carry_screen | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.14756 | -1.80795 | -18.24071 | 13.61892 | 2.66265 |
| hl_okx_basis | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.29867 | -3.67485 | -32.63203 | 17.71382 | 0.00000 |
| funding_carry | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.29867 | -3.67485 | -32.63203 | 17.71382 | 1.77943 |
| patient_funding_carry | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.29867 | -3.67485 | -32.63203 | 17.71382 | 1.77943 |
| overlap_carry_screen | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.29867 | -3.67485 | -32.63203 | 17.71382 | 1.77943 |
| hl_okx_basis | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.31962 | -1.84270 | -22.83928 | 13.23517 | 0.00000 |
| funding_carry | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.31962 | -1.84270 | -22.83928 | 13.23517 | 1.67461 |
| patient_funding_carry | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.31962 | -1.84270 | -22.83928 | 13.23517 | 1.67461 |
| overlap_carry_screen | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.31962 | -1.84270 | -22.83928 | 13.23517 | 1.67461 |
| okx_perp_vs_expiry | BTC | 23 | 9599.07554 | -400.92446 | 5.09393 | True | True | -75.24422 | -63.59874 | -752.44815 | 385.45086 |  |

Per-pair caches are `backtest/data/<coin>_30d.json`. Each report is `paper/reports/backtest_<strategy>_<COIN>.md` except the original BTC files, which stay `paper/reports/backtest_<strategy>.md`.

`okx_perp_vs_expiry` uses `backtest/data/btc_okx_perp_expiry_30d.json` (BTC-USDT-SWAP vs BTC-USD_UM-261225). Inverse BTC-USD futures are not in that file. Hold is 24h/48h, not to expiry.

None of these samples is a 30% annualized claim.
