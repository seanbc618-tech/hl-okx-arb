# 第 9.4 节验收结果

总评：**通过**

命令：`/workspace/hl-okx-arb/paper/run.sh accept`

| 项 | 结果 | 要点 |
| --- | --- | --- |
| startup_rtt | 通过 | okx_ticker_btc min/med/max=192.2/198.3/272.6ms okx_books_btc min/med/max=203.7/239.7/266.8ms hl_l2Book_btc min/med/max=1560.5/1710.9/1755.8ms hl_allMids min/med/max=1594.3/1790.7/1901.9ms hl_meta min/med/max=1425.5/1592.6/2123.4ms hl_metaAndAssetCtxs min/med/max=1533.4/2139.4/2280.5ms |
| 9.4_heartbeat_120_flat | 通过 | heartbeats=120 positions=0 stay_flat_logged=True |
| 9.4_replay_open_close | 通过 | opened=True closed=True open_ev=True close_ev=True equity_cols=True |
| 9.4_one_leg_flatten | 通过 | flattened_logged=True no_position=True |
| 9.4_funding_formulas_and_timestamps | 通过 | okx_formula=True hl_formula=True logged_okx=True logged_hl=True wallets (5000.0, 5000.0) -> (4996.109216337874, 4997.0831153656245) |
| 9.4_blacklist_reject | 通过 | banned_all=True btc_safe=True |
| 9.4_equity_three_columns | 通过 | rows=3 fees=17.63279333 funding=0.0 spread_pnl=44.32636475 last_equity=10030.96142063 |
| review_additive_buffer_shrink | 通过 | planned_rejected=True shrink_qty=0.1552 hl_req=0.5375 additive=True |
| review_08pct_mtm_stop | 通过 | closed=True ev_stop=True |
| review_freshness_vs_one_leg_timeouts | 通过 | quote_freshness_ms=5000 send=2000 fill=3000 (freshness is a network allowance, not a looser entry threshold) |
| risk_sticky_circuits | 通过 | soft_then_hard ok; can_open=False,hard_circuit; reset_hard_method=False |

本验收本身不启动 24 小时连续纸面。空仓心跳采用 120 个加速的一分钟节拍（确定性验收），另在 `startup_rtt` 中对公共 API 做了实测。
一腿超时仍为发送 2 秒 / 成交 3 秒，未擅自修改。行情新鲜度约 5 秒是网络安排，不是放宽进场门槛。
