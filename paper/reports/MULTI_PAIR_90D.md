# Multi-pair public backtests (90 day caches)

Locked BTC cache `backtest/data/btc_30d.json` is not overwritten. Its 30-day hl_okx_basis hourly mid stays mean -1.13767, median -1.07024, min -7.94392, max +4.94665 bps, 0 trades. Min is the negative extreme only. Existing `<coin>_30d.json` files are not overwritten.

Thresholds were not loosened. Majors enter basis at 32 bps. Every other pair enters basis at 40 bps. Funding entry is the next OKX settlement plus the next HL hour versus 27 bps. `overlap_carry_screen` sends no orders; its spread flag is 40 bps.

90-day public overlap is 2159 hourly bars, about 2026-08-30 18:00 to 2026-11-28 17:00 Beijing time. Funding strategies and the screen are still 0 trades. Two basis trades exist, both because the negative extreme (OKX cheaper than HL) crossed 40 bps. The positive extreme did not: NEAR max +11.54512, OP max +38.80930. NEAR 1 trade, end equity 10023.00687, pnl +23.00687, max drawdown 0.26929%, no circuit. OP 1 trade, end equity 10009.59696, pnl +9.59696, max drawdown 0.26940%, no circuit. Those are hourly closes, not books, and they are not a 30% annualized claim.

| strategy | coin | trades | end equity | pnl | max dd % | soft | hard | mean | median | min | max | known next edge bps |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| hl_okx_basis | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.45146 | -1.09705 | -15.63554 | 10.73854 | 0.00000 |
| funding_carry | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.45146 | -1.09705 | -15.63554 | 10.73854 | 1.17902 |
| patient_funding_carry | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.45146 | -1.09705 | -15.63554 | 10.73854 | 1.17902 |
| overlap_carry_screen | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.45146 | -1.09705 | -15.63554 | 10.73854 | 1.17902 |
| hl_okx_basis | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.73484 | -2.28311 | -24.64915 | 15.63489 | 0.00000 |
| funding_carry | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.73484 | -2.28311 | -24.64915 | 15.63489 | 2.04568 |
| patient_funding_carry | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.73484 | -2.28311 | -24.64915 | 15.63489 | 2.04568 |
| overlap_carry_screen | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.73484 | -2.28311 | -24.64915 | 15.63489 | 2.04568 |
| hl_okx_basis | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.31158 | -3.49844 | -24.23674 | 17.86033 | 0.00000 |
| funding_carry | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.31158 | -3.49844 | -24.23674 | 17.86033 | 2.74595 |
| patient_funding_carry | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.31158 | -3.49844 | -24.23674 | 17.86033 | 2.74595 |
| overlap_carry_screen | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.31158 | -3.49844 | -24.23674 | 17.86033 | 2.74595 |
| hl_okx_basis | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.52506 | -3.52558 | -37.14362 | 18.92983 | 0.00000 |
| funding_carry | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.52506 | -3.52558 | -37.14362 | 18.92983 | 3.09417 |
| patient_funding_carry | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.52506 | -3.52558 | -37.14362 | 18.92983 | 3.09417 |
| overlap_carry_screen | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.52506 | -3.52558 | -37.14362 | 18.92983 | 3.09417 |
| hl_okx_basis | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.00193 | -2.27506 | -25.67849 | 15.20334 | 0.00000 |
| funding_carry | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.00193 | -2.27506 | -25.67849 | 15.20334 | 2.27609 |
| patient_funding_carry | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.00193 | -2.27506 | -25.67849 | 15.20334 | 2.27609 |
| overlap_carry_screen | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.00193 | -2.27506 | -25.67849 | 15.20334 | 2.27609 |
| hl_okx_basis | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.56429 | -2.93801 | -36.29764 | 29.08245 | 0.00000 |
| funding_carry | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.56429 | -2.93801 | -36.29764 | 29.08245 | 2.42597 |
| patient_funding_carry | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.56429 | -2.93801 | -36.29764 | 29.08245 | 2.42597 |
| overlap_carry_screen | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.56429 | -2.93801 | -36.29764 | 29.08245 | 2.42597 |
| hl_okx_basis | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.36343 | -1.92885 | -16.90723 | 13.49266 | 0.00000 |
| funding_carry | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.36343 | -1.92885 | -16.90723 | 13.49266 | 4.29769 |
| patient_funding_carry | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.36343 | -1.92885 | -16.90723 | 13.49266 | 4.29769 |
| overlap_carry_screen | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.36343 | -1.92885 | -16.90723 | 13.49266 | 4.29769 |
| hl_okx_basis | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.29098 | -2.70002 | -26.92049 | 17.00875 | 0.00000 |
| funding_carry | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.29098 | -2.70002 | -26.92049 | 17.00875 | 1.16329 |
| patient_funding_carry | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.29098 | -2.70002 | -26.92049 | 17.00875 | 1.16329 |
| overlap_carry_screen | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.29098 | -2.70002 | -26.92049 | 17.00875 | 1.16329 |
| hl_okx_basis | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.60039 | -1.66066 | -36.33061 | 33.69442 | 0.00000 |
| funding_carry | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.60039 | -1.66066 | -36.33061 | 33.69442 | 3.44209 |
| patient_funding_carry | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.60039 | -1.66066 | -36.33061 | 33.69442 | 3.44209 |
| overlap_carry_screen | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.60039 | -1.66066 | -36.33061 | 33.69442 | 3.44209 |
| hl_okx_basis | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.94808 | -1.30548 | -17.05154 | 15.15843 | 0.00000 |
| funding_carry | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.94808 | -1.30548 | -17.05154 | 15.15843 | 1.77600 |
| patient_funding_carry | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.94808 | -1.30548 | -17.05154 | 15.15843 | 1.77600 |
| overlap_carry_screen | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.94808 | -1.30548 | -17.05154 | 15.15843 | 1.77600 |
| hl_okx_basis | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 2.93913 | 3.02553 | -18.77698 | 19.70838 | 0.00000 |
| funding_carry | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 2.93913 | 3.02553 | -18.77698 | 19.70838 | 1.56457 |
| patient_funding_carry | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 2.93913 | 3.02553 | -18.77698 | 19.70838 | 1.56457 |
| overlap_carry_screen | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 2.93913 | 3.02553 | -18.77698 | 19.70838 | 1.56457 |
| hl_okx_basis | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.99109 | -2.40249 | -23.80952 | 14.36281 | 0.00000 |
| funding_carry | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.99109 | -2.40249 | -23.80952 | 14.36281 | 1.39225 |
| patient_funding_carry | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.99109 | -2.40249 | -23.80952 | 14.36281 | 1.39225 |
| overlap_carry_screen | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.99109 | -2.40249 | -23.80952 | 14.36281 | 1.39225 |
| hl_okx_basis | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.59816 | -4.04254 | -25.94248 | 14.30232 | 0.00000 |
| funding_carry | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.59816 | -4.04254 | -25.94248 | 14.30232 | 1.19559 |
| patient_funding_carry | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.59816 | -4.04254 | -25.94248 | 14.30232 | 1.19559 |
| overlap_carry_screen | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.59816 | -4.04254 | -25.94248 | 14.30232 | 1.19559 |
| hl_okx_basis | NEAR | 1 | 10023.00693 | 23.00693 | 0.26927 | False | False | -6.46277 | -5.84380 | -53.99724 | 11.54512 | 0.00000 |
| funding_carry | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -6.46277 | -5.84380 | -53.99724 | 11.54512 | 3.05282 |
| patient_funding_carry | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -6.46277 | -5.84380 | -53.99724 | 11.54512 | 3.05282 |
| overlap_carry_screen | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -6.46277 | -5.84380 | -53.99724 | 11.54512 | 3.05282 |
| hl_okx_basis | OP | 1 | 10009.59696 | 9.59696 | 0.26940 | False | False | -1.26391 | -1.02028 | -44.33186 | 38.80930 | 0.00000 |
| funding_carry | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.26391 | -1.02028 | -44.33186 | 38.80930 | 3.19862 |
| patient_funding_carry | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.26391 | -1.02028 | -44.33186 | 38.80930 | 3.19862 |
| overlap_carry_screen | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.26391 | -1.02028 | -44.33186 | 38.80930 | 3.19862 |
| hl_okx_basis | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.88504 | -1.68551 | -16.16540 | 13.61892 | 0.00000 |
| funding_carry | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.88504 | -1.68551 | -16.16540 | 13.61892 | 2.66265 |
| patient_funding_carry | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.88504 | -1.68551 | -16.16540 | 13.61892 | 2.66265 |
| overlap_carry_screen | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.88504 | -1.68551 | -16.16540 | 13.61892 | 2.66265 |
| hl_okx_basis | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.18385 | -3.32029 | -32.63203 | 17.71382 | 0.00000 |
| funding_carry | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.18385 | -3.32029 | -32.63203 | 17.71382 | 1.77943 |
| patient_funding_carry | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.18385 | -3.32029 | -32.63203 | 17.71382 | 1.77943 |
| overlap_carry_screen | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -4.18385 | -3.32029 | -32.63203 | 17.71382 | 1.77943 |
| hl_okx_basis | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.61814 | -2.25708 | -18.84402 | 13.23517 | 0.00000 |
| funding_carry | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.61814 | -2.25708 | -18.84402 | 13.23517 | 1.67461 |
| patient_funding_carry | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.61814 | -2.25708 | -18.84402 | 13.23517 | 1.67461 |
| overlap_carry_screen | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.61814 | -2.25708 | -18.84402 | 13.23517 | 1.67461 |
| okx_perp_vs_expiry | BTC | 23 | 9599.07554 | -400.92446 | 5.09393 | True | True | -75.24422 | -63.59874 | -752.44815 | 385.45086 |  |

Per-pair caches are `backtest/data/<coin>_30d.json`. Each report is `paper/reports/backtest_<strategy>_<COIN>.md` except the original BTC files, which stay `paper/reports/backtest_<strategy>.md`.

`okx_perp_vs_expiry` uses `backtest/data/btc_okx_perp_expiry_30d.json` (BTC-USDT-SWAP vs BTC-USD_UM-261225). Inverse BTC-USD futures are not in that file. Hold is 24h/48h, not to expiry.

None of these samples is a 30% annualized claim.
