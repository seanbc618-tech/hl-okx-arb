# 程序缺口盘点（2026-11-28 12:59 北京时间 UTC+8）

活 24 小时纸面（PID 1431372）仍在跑。本文件只做盘点：能在不改活进程会读/import 的文件的前提下补的，已经用新文档补上；必须改活代码或 `config.yaml` 的，一律留到结束后，见 [AFTER_24H.md](AFTER_24H.md)。

## 已经用新文档补上（活进程不会 import）

| 缺口 | 处理 |
| --- | --- |
| 缺少可复用策略口径 | 已写 `/workspace/hl-okx-arb/STRATEGY.md`，锁定参数、开仓条件、风控、限制与 30 日回测结论 |
| 缺少别人能照着跑的操作说明 | 已写 `/workspace/hl-okx-arb/README.md`：环境、配置、回测、验收、RTT、纸面启停、报告读法、禁止事项（含不要对活进程跑 accept/rtt、不要在跑途中更新电脑） |
| 结束后改动没有书面计划 | 已写 `pending/AFTER_24H.md` |
| 空仓权益易被误读为交易 PnL | 已在 STRATEGY / README 写明约 10,004–10,005 是 USDT+USDC×FX |
| `equity.csv` 的 `funding` 列未先做 FX | 已在 STRATEGY / README 写明：该列把 OKX USDT 与 HL USDC 直接相加；持仓级 `pos["funding"]` 才对 HL 乘汇率。已锁定的非阻塞遗留，不要当成交易盈亏，24h 结束前不改活代码 |
| 本轮并非干净连续盯市 | 已写入策略与说明；只读日志：647 次心跳，平均约 53 秒，>30 秒空档 32 段，最长约 33 分钟。重启解不了宿主机卡住 |

## 必须等 24 小时结束后再改代码 / 配置（现在不要动）

| 缺口 | 为什么现在不能补 | 结束后做什么 |
| --- | --- | --- |
| 每轮 poll 没有耗时拆解与开始/结束事件 | 要改 `paper/cli.py`、`paper/engine/runner.py`（活进程已 import） | AFTER_24H 第 1 节。硬上限解释不了 VM fork / balloon |
| `as_completed` 无等待硬上限 | 要改 `paper/engine/snapshots.py`、可能 `httputil.py` | AFTER_24H 第 2 节。同样解释不了宿主机卡住 |
| 确认窗口 15 秒 vs 轮询约 17 秒（空档时更长） | 要改 `paper/config.yaml` 或启动参数，活进程在读 | AFTER_24H 第 3 节。不放宽 32/40 bps |
| 硬熔断只在新触发且仅平当轮有快照的仓 | 要改 `runner.py` | AFTER_24H 第 4 节 |
| 入场资金费跨结算点与 OKX 加密间隔 | 原 Python 运行的遗留 | Rust 主入口已在 P2 补齐。见 AFTER_24H 第 5 节 |
| 次级 XRP/DOGE/SUI 未接线 | 要改 `config.yaml` / 可能 `specs` | 仅当主BOT 要求时，见第 6 节 |
| 停机路径不清仓 | 要改 cli/runner | 第 7 节，先请示 |
| 回测不是可执行 L2、未做 FX / 本地溢价主信号 | 改回测会写 `paper/reports/`，且不必在 24h 期间跑 | 结束后若要增强，另开任务；不得靠降门槛「做出交易」 |

## 非阻塞遗留（已记录，不必为这一层文档交付改代码）

这些不影响「可复用策略 + 可运行程序文档」的交付，也不放宽任何门槛。24h 结束前不要为它们改活代码；以后清理时另开任务即可。

| 遗留 | 事实 |
| --- | --- |
| `okx_mmr_for_notional`（`paper/engine/margin.py`） | 死代码：函数直接 `return rows`，全仓库无调用。活路径用的是 `okx_mmr_for_contracts`。 |
| `PaperEngine.refresh_tiers`（`paper/engine/runner.py`） | 未被轮询路径调用。活路径走的是 `PublicMarketCache.refresh_tiers_if_needed`（在 `snapshots.py` 的拉数流程里）。 |
| `equity.csv` 的 `funding` 列 | 组合层把 OKX USDT 与 HL USDC 直接相加，没有先做 FX；持仓级 `pos["funding"]` 才把 HL 乘汇率。总权益仍按钱包折算。见 STRATEGY / README。 |

## 现有能力（无需再造一套引擎）

已可运行（无活进程抢占时）：离线单测、BTC≥30 日公共 K 线+资金费回测、9.4 验收、RTT、墙上时钟纸面启停、权益三分列 + 未实现、黑名单、相加清算缓冲缩仓、SOL 3×深度禁开、0.8% 盯市止损、5s 新鲜度与 2s/3s 一腿超时分离。代码与日志只在 `/workspace/hl-okx-arb/`，与 TREND-2 / `okx-paper` 隔离。
