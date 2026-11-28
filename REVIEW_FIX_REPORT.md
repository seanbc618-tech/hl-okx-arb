# 主BOT 复审修改汇报

- 撰写时间：2026-11-28 03:30 北京时间 UTC+8
- 规格约束维持：32/40 bps 门槛未放宽，杠杆仍为 2x（硬顶 3x），熔断仍为 5%/8%/4%，第 13 节「不能支撑 30% 年化」未改写。一腿发送/成交超时仍为 2s/3s。
- Codex：再次优先调用本机 `/home/box/.local/bin/codex` 0.167.0（`exec --sandbox workspace-write`，未用 `--dangerously-bypass-approvals-and-sandbox`，未 `--add-dir` 到 `/workspace/okx-paper`，未用 CloudAgent，未推 Origin/GitHub）。结果仍为模型刷新 HTTP 403 + `workspace routing discovery failed`。已按授权立刻自行改代码。日志：`codex-exec-fix.log`、`CODEX_PROMPT_FIX.md`。

---

## 1. 改了什么

### 1.1 清算缓冲改回相加公式

`buffer_ok` 现为：

`equity / notional ≥ 1/L + 3 × 当时 MMR`

不再使用 `max(1/L, 3×MMR)`。MMR 仍取两所当时维护保证金率（OKX 公共 `position-tiers` 的 `mmr`，HL 官方 `1/(2L)` + `maintenance_deduction`），不写死常数。

默认资本 10,000、50/50 钱包（每边 5,000）、杠杆 2x 时，计划名义 10,000 无法满足相加缓冲（HL 侧 required = 0.5 + 3×0.0125 = 0.5375）。`size_for_hedge` 缩减名义直到两侧都通过，**不加杠杆、不加资本**。验收中 BTC 示例缩到 qty=0.1552（约 9,300 名义量级），`hl_req=0.5375`。

### 1.2 热路径不再每轮每币拉 `metaAndAssetCtxs`

新增 `PublicMarketCache`：HL `metaAndAssetCtxs` 默认 60s 刷新，OKX 档位默认 300s 刷新。每个周期用线程池**并行**拉各币 OKX books / ticker / mark / index / funding 与 HL `l2Book`，以及一次 USDC-USDT ticker。24 小时纸面日志可见：启动时一次 `hl_meta_refreshed`，之后心跳不再每轮刷新 meta。

进入口改为 `PaperEngine.poll_live()`。

### 1.3 行情新鲜度与一腿超时分开

- 一腿超时仍为 `second_leg_send_deadline_ms=2000`、`second_leg_fill_deadline_ms=3000`，未改。
- 新增 `quote_freshness_ms=5000`（`book_stale_ms` 同步为 5000）。新鲜度优先用**请求发出时刻**（`Book.request_sent_ms`），避免把 HL REST RTT 再算一遍成「盘口腐烂」。
- 拒绝与 `paper_start` 事件都会注明：这是网络安排，**不是**放宽 32/40 bps 进场门槛。

### 1.4 补上单笔 0.8% 盯市止损

- `Portfolio.equity()` 计入按**可执行价**（平仓 taker：losh 用 OKX bid / HL ask，lhso 相反）计算的未实现价差损益。
- 单笔标记损益（未实现 + 该笔资金费 − 开仓费用）达到资本的 0.8% 即双边平仓，并记 `single_trade_stop`。
- `step_snapshots` 先记账资金费，再按含浮动的权益做 `observe_equity`，因此软/硬熔断与单日 4% 能看到这笔浮动；硬熔断仍会平掉全部仓位。权益日志新增 `unrealized` 列。

### 1.5 RTT 端点补全

`paper/run.sh rtt` 与纸面启动、验收开头均测量：OKX ticker、OKX books、HL `l2Book`、HL `allMids`、HL `meta`、HL `metaAndAssetCtxs`（各 5 次）。报告在 `paper/reports/api_rtt.md` 与 `.json`，并附录主BOT 03:17 的同机测量（标明不是本轮执行器实测）。

---

## 2. 单测与验收

命令：`/workspace/hl-okx-arb/paper/run.sh test`  
结果：**19 passed**（约 0.18s）。新增/更新覆盖：

- 相加公式；缩仓后能开仓；不得靠加杠杆或加资本通过（`tests/test_risk_and_margin.py`）
- 未实现计入 equity；0.8% 触发双边平仓；浮动亏损进入软熔断、硬熔断与单日 4%（`tests/test_mtm_and_stops.py`）
- 2s/3s 超时未改；5s 新鲜度按请求发出时刻判断（交易所 ts 即使早 10s 也不误杀，超过 5s 才 reject）

验收：`/workspace/hl-okx-arb/paper/run.sh accept`（单测通过之后、启动 24h 纸面之前）  
结果：**全部通过**。报告：`paper/reports/ACCEPTANCE.md`。

原 9.4 项（空仓心跳、回放开平、一腿平残、资金费、黑名单、权益三分列、熔断粘性）均通过。新增回归：`review_additive_buffer_shrink`、`review_08pct_mtm_stop`、`review_freshness_vs_one_leg_timeouts` 均通过。

---

## 3. 新的 RTT

### 3.1 本轮执行器实测（纸面启动时）

时间：2026-11-28 03:28:15 北京时间 UTC+8 / 2026-11-27 11:28:15 太平洋时间 PST  
文件：`/workspace/hl-okx-arb/paper/reports/api_rtt.md`、`api_rtt.json`  
（验收阶段另有一轮，已备份为 `api_rtt_accept_round.md`，量级一致。）

| 端点 | min / 中位 / max（ms） | 成功/错误 |
| --- | --- | --- |
| OKX ticker BTC | 203.3 / 272.5 / 320.9 | 5 / 0 |
| OKX books BTC | 226.2 / 247.5 / 251.0 | 5 / 0 |
| HL l2Book BTC | 1387.0 / 1768.0 / 1949.1 | 5 / 0 |
| HL allMids | 1378.1 / 1714.9 / 1986.2 | 5 / 0 |
| HL meta | 1280.1 / 1864.8 / 2417.9 | 5 / 0 |
| HL metaAndAssetCtxs | 1610.6 / 1761.4 / 2220.7 | 5 / 0 |

### 3.2 附录：主BOT 同机测量（不是本轮执行器实测）

时间：2026-11-28 03:17 北京时间 UTC+8 / 2026-11-27 11:17 太平洋时间 PST。由主BOT 从同一台电脑测到，各 5 次，数字来自其复审消息，此处只附录。

| 端点 | min / 中位 / max（ms） |
| --- | --- |
| OKX ticker | 196.5 / 202.0 / 209.1 |
| OKX books | 215.1 / 251.3 / 252.5 |
| HL l2Book BTC | 1210.9 / 1797.9 / 3528.9 |
| HL allMids | 1811.0 / 1941.8 / 2135.2 |
| HL meta | 1586.6 / 1812.5 / 2209.5 |
| HL metaAndAssetCtxs | 1581.8 / 1849.7 / 2138.2 |

### 3.3 结论

不只是重端点慢。这条网络到 HL REST 本身（`l2Book`、`allMids`、`meta`、`metaAndAssetCtxs`）大约 **1.6–2 秒**，偶发更长（主BOT 的 l2Book 最大曾到 3.5s；本轮 meta 最大约 2.4s）。OKX 公共接口约 0.2–0.3 秒。因此行情过期窗约 5 秒是网络安排，一腿 2s/3s 仍未改，进场门槛未放宽。

---

## 4. 24 小时墙上时钟纸面：**已启动**

在单测 19 passed 且验收全部通过之后启动，**未**用加速时钟冒充。只用两所公共行情 API，不读密钥，不下真钱单。

| 项 | 值 |
| --- | --- |
| PID | **1431372**（写入 `paper/state/paper_24h.pid`） |
| 进程启动 | 2026-11-28 03:28:14 北京时间 UTC+8 / 2026-11-27 11:28:14 太平洋时间 PST |
| `paper_start` 事件 | 2026-11-28 03:28:53 北京时间 UTC+8 / 2026-11-27 11:28:53 太平洋时间 PST（RTT 测完后） |
| 命令 | `/workspace/hl-okx-arb/paper/run.sh paper --duration-seconds 86400 --interval-seconds 15` |
| 配置要点 | 资本 10,000，杠杆 2x / 硬顶 3x，观察 BTC/ETH/SOL，门槛 32/40 bps，熔断 5%/8%/4%，单笔止损 0.8%，一腿 2s/3s，行情新鲜度 5s，相加清算缓冲 + 缩仓 |
| 日志 | `paper/logs/events.jsonl`、`equity.csv`、`signals.csv`；标准输出 `paper/logs/paper_24h.stdout` |
| 状态 | `paper/state/state.json` |
| RTT 报告 | `paper/reports/api_rtt.md` |

启动证据（前几条，墙上时钟，间隔约 17 秒 = 拉取 + 15s sleep）：

- `paper_start`：duration=86400，interval=15，`quote_freshness_ms=5000`，注明新鲜度是网络安排、不放宽门槛。
- `hl_meta_refreshed` 一次（2026-11-28 03:28:57 北京时间 UTC+8）。
- 心跳 03:28:57 / 03:29:14 / 03:29:31 北京时间 UTC+8：`n_pos=0`，`unrealized=0`，soft/hard=false，权益约 10,004.2（USDC-USDT 中间价约 1.00083–1.00085 把 5,000 USDC 折成 USDT）。
- 同期 signals：BTC/ETH/SOL 均为 `flat / below_threshold_stay_flat`。

查看：

```bash
ps -p $(cat /workspace/hl-okx-arb/paper/state/paper_24h.pid)
tail -n 20 /workspace/hl-okx-arb/paper/logs/events.jsonl
tail -n 10 /workspace/hl-okx-arb/paper/logs/equity.csv
```

停止（需要时；本轮未停）：

```bash
kill $(cat /workspace/hl-okx-arb/paper/state/paper_24h.pid)
```

未创建或改 routine，未重启 TREND-2 看门。`/workspace/okx-paper` mtime 仍为 2026-11-24，本轮未写。

---

## 5. 偏离与确认

偏离：

- 实现仍是执行器手写（Codex 再次 403 / routing 失败），规则按复审执行，未改松。
- 24 小时进程的标准输出文件可能因缓冲暂时为空；心跳与决策以 `events.jsonl` / `equity.csv` / `signals.csv` 为准。
- 纸面权益略高于 10,000 是 USDC-USDT 中间价折算，不是交易盈亏；当前空仓。

确认：

- 未读/写/打印 API 密钥；未开真钱；未查询或改动 SKHYNIX 实盘仓，未对其设报警。
- 未给用户或其他 agent 发信。
- 未改 32/40 bps、杠杆、5%/8%/4% 熔断、第 13 节结论、2s/3s 一腿超时。
