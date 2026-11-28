# Multi-pair public backtests

Locked BTC cache `backtest/data/btc_30d.json` is not overwritten. Its hl_okx_basis hourly mid stays mean -1.13767, median -1.07024, min -7.94392, max +4.94665 bps, 0 trades. Min is the negative extreme only.

Thresholds were not loosened. Majors enter basis at 32 bps. Every other pair enters basis at 40 bps. Funding entry is the next OKX settlement plus the next HL hour versus 27 bps. `overlap_carry_screen` sends no orders; its spread flag is 40 bps.

| strategy | coin | trades | end equity | pnl | max dd % | soft | hard | mean | median | min | max | known next edge bps |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| hl_okx_basis | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.13767 | -1.07024 | -7.94392 | 4.94665 | 0.00000 |
| funding_carry | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.13767 | -1.07024 | -7.94392 | 4.94665 | 1.17902 |
| patient_funding_carry | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.13767 | -1.07024 | -7.94392 | 4.94665 | 1.17902 |
| overlap_carry_screen | BTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.13767 | -1.07024 | -7.94392 | 4.94665 | 1.17902 |
| hl_okx_basis | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.18531 | 0.00000 | -24.64915 | 15.63489 | 0.00000 |
| funding_carry | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.18531 | 0.00000 | -24.64915 | 15.63489 | 1.80010 |
| patient_funding_carry | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.18531 | 0.00000 | -24.64915 | 15.63489 | 1.80010 |
| overlap_carry_screen | AAVE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.18531 | 0.00000 | -24.64915 | 15.63489 | 1.80010 |
| hl_okx_basis | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.76937 | -3.95609 | -22.00513 | 17.86033 | 0.00000 |
| funding_carry | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.76937 | -3.95609 | -22.00513 | 17.86033 | 2.74595 |
| patient_funding_carry | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.76937 | -3.95609 | -22.00513 | 17.86033 | 2.74595 |
| overlap_carry_screen | ADA | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.76937 | -3.95609 | -22.00513 | 17.86033 | 2.74595 |
| hl_okx_basis | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.23194 | -1.22696 | -26.32001 | 18.92983 | 0.00000 |
| funding_carry | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.23194 | -1.22696 | -26.32001 | 18.92983 | 1.89323 |
| patient_funding_carry | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.23194 | -1.22696 | -26.32001 | 18.92983 | 1.89323 |
| overlap_carry_screen | ARB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.23194 | -1.22696 | -26.32001 | 18.92983 | 1.89323 |
| hl_okx_basis | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.23088 | -1.10872 | -22.60575 | 15.10135 | 0.00000 |
| funding_carry | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.23088 | -1.10872 | -22.60575 | 15.10135 | 1.82414 |
| patient_funding_carry | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.23088 | -1.10872 | -22.60575 | 15.10135 | 1.82414 |
| overlap_carry_screen | AVAX | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.23088 | -1.10872 | -22.60575 | 15.10135 | 1.82414 |
| hl_okx_basis | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 0.38615 | 0.59030 | -18.83691 | 29.08245 | 0.00000 |
| funding_carry | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 0.38615 | 0.59030 | -18.83691 | 29.08245 | 2.26053 |
| patient_funding_carry | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 0.38615 | 0.59030 | -18.83691 | 29.08245 | 2.26053 |
| overlap_carry_screen | BCH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 0.38615 | 0.59030 | -18.83691 | 29.08245 | 2.26053 |
| hl_okx_basis | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.40368 | -0.36484 | -11.91241 | 13.49266 | 0.00000 |
| funding_carry | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.40368 | -0.36484 | -11.91241 | 13.49266 | 4.29769 |
| patient_funding_carry | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.40368 | -0.36484 | -11.91241 | 13.49266 | 4.29769 |
| overlap_carry_screen | BNB | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.40368 | -0.36484 | -11.91241 | 13.49266 | 4.29769 |
| hl_okx_basis | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.17029 | -1.19139 | -16.32373 | 13.83532 | 0.00000 |
| funding_carry | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.17029 | -1.19139 | -16.32373 | 13.83532 | 1.16329 |
| patient_funding_carry | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.17029 | -1.19139 | -16.32373 | 13.83532 | 1.16329 |
| overlap_carry_screen | DOGE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.17029 | -1.19139 | -16.32373 | 13.83532 | 1.16329 |
| hl_okx_basis | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.57687 | -0.88201 | -31.82620 | 33.69442 | 0.00000 |
| funding_carry | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.57687 | -0.88201 | -31.82620 | 33.69442 | 2.97086 |
| patient_funding_carry | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.57687 | -0.88201 | -31.82620 | 33.69442 | 2.97086 |
| overlap_carry_screen | DOT | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.57687 | -0.88201 | -31.82620 | 33.69442 | 2.97086 |
| hl_okx_basis | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.58551 | -0.45165 | -7.47708 | 6.45808 | 0.00000 |
| funding_carry | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.58551 | -0.45165 | -7.47708 | 6.45808 | 1.77600 |
| patient_funding_carry | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.58551 | -0.45165 | -7.47708 | 6.45808 | 1.77600 |
| overlap_carry_screen | ETH | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -0.58551 | -0.45165 | -7.47708 | 6.45808 | 1.77600 |
| hl_okx_basis | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 5.76195 | 5.74258 | -9.94181 | 19.70838 | 0.00000 |
| funding_carry | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 5.76195 | 5.74258 | -9.94181 | 19.70838 | 1.30660 |
| patient_funding_carry | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 5.76195 | 5.74258 | -9.94181 | 19.70838 | 1.30660 |
| overlap_carry_screen | HYPE | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 5.76195 | 5.74258 | -9.94181 | 19.70838 | 1.30660 |
| hl_okx_basis | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.05583 | -0.93015 | -16.50810 | 14.36281 | 0.00000 |
| funding_carry | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.05583 | -0.93015 | -16.50810 | 14.36281 | 1.24022 |
| patient_funding_carry | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.05583 | -0.93015 | -16.50810 | 14.36281 | 1.24022 |
| overlap_carry_screen | LINK | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.05583 | -0.93015 | -16.50810 | 14.36281 | 1.24022 |
| hl_okx_basis | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.09594 | -2.25455 | -16.61150 | 14.30232 | 0.00000 |
| funding_carry | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.09594 | -2.25455 | -16.61150 | 14.30232 | 1.02266 |
| patient_funding_carry | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.09594 | -2.25455 | -16.61150 | 14.30232 | 1.02266 |
| overlap_carry_screen | LTC | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -2.09594 | -2.25455 | -16.61150 | 14.30232 | 1.02266 |
| hl_okx_basis | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.36963 | -3.39041 | -13.78360 | 11.54512 | 0.00000 |
| funding_carry | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.36963 | -3.39041 | -13.78360 | 11.54512 | 2.72439 |
| patient_funding_carry | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.36963 | -3.39041 | -13.78360 | 11.54512 | 2.72439 |
| overlap_carry_screen | NEAR | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -3.36963 | -3.39041 | -13.78360 | 11.54512 | 2.72439 |
| hl_okx_basis | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 0.09325 | 0.00000 | -26.92778 | 25.75581 | 0.00000 |
| funding_carry | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 0.09325 | 0.00000 | -26.92778 | 25.75581 | 3.19862 |
| patient_funding_carry | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 0.09325 | 0.00000 | -26.92778 | 25.75581 | 3.19862 |
| overlap_carry_screen | OP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | 0.09325 | 0.00000 | -26.92778 | 25.75581 | 3.19862 |
| hl_okx_basis | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.46058 | -1.39379 | -8.21243 | 5.65823 | 0.00000 |
| funding_carry | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.46058 | -1.39379 | -8.21243 | 5.65823 | 2.66265 |
| patient_funding_carry | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.46058 | -1.39379 | -8.21243 | 5.65823 | 2.66265 |
| overlap_carry_screen | SOL | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.46058 | -1.39379 | -8.21243 | 5.65823 | 2.66265 |
| hl_okx_basis | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.01431 | -1.04150 | -15.25648 | 15.44742 | 0.00000 |
| funding_carry | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.01431 | -1.04150 | -15.25648 | 15.44742 | 1.75331 |
| patient_funding_carry | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.01431 | -1.04150 | -15.25648 | 15.44742 | 1.75331 |
| overlap_carry_screen | SUI | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.01431 | -1.04150 | -15.25648 | 15.44742 | 1.75331 |
| hl_okx_basis | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.35388 | -1.52300 | -9.87612 | 13.23517 | 0.00000 |
| funding_carry | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.35388 | -1.52300 | -9.87612 | 13.23517 | 1.67461 |
| patient_funding_carry | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.35388 | -1.52300 | -9.87612 | 13.23517 | 1.67461 |
| overlap_carry_screen | XRP | 0 | 10000.00000 | 0.00000 | 0.00000 | False | False | -1.35388 | -1.52300 | -9.87612 | 13.23517 | 1.67461 |
| okx_perp_vs_expiry | BTC | 23 | 9599.07554 | -400.92446 | 5.09393 | True | True | -75.24422 | -63.59874 | -752.44815 | 385.45086 |  |

Per-pair caches are `backtest/data/<coin>_30d.json`. Each report is `paper/reports/backtest_<strategy>_<COIN>.md` except the original BTC files, which stay `paper/reports/backtest_<strategy>.md`.

`okx_perp_vs_expiry` uses `backtest/data/btc_okx_perp_expiry_30d.json` (BTC-USDT-SWAP vs BTC-USD_UM-261225). Inverse BTC-USD futures are not in that file. Hold is 24h/48h, not to expiry.

None of these samples is a 30% annualized claim.
