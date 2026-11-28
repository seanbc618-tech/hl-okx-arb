# HL × OKX 纸面系统操作说明

本目录是一套可复用的「同标的 OKX USDT 永续 vs Hyperliquid USDC 永续」纸面 / 回测程序，只用两所公共行情 API，不需要 API 密钥。策略口径见 [STRATEGY.md](STRATEGY.md)。规格原文见 [PLAN.md](PLAN.md)。

克隆本仓库 <https://github.com/seanbc618-tech/hl-okx-arb> 之后，所有命令默认在仓库根目录执行（原稿里的 `/workspace/hl-okx-arb/` 即该根目录）。

## Rust（2026-11-28 起的主入口）

日常命令走 Rust。Python 树留在这次 PR 里，给已经落地的报告和黄金测试当对照。等主 BOT 另外复核过数值，再另开 PR 删 Python。这一份不删 Python，也不把迁移说成 Python 已经不在。

需要 Rust 1.85 或更新（本机用 rustc 1.100.1 编过）。仓库没有 GitHub Actions，所以没有 CI 绿灯可以报。本机 `cargo test --workspace` 在 2026-11-28 通过（含 `crates/hl-okx-core/tests/parity.rs` 对照锁定 JSON 的笔数、权益和价差）。

```bash
cargo test --workspace
cargo run --quiet -- list-strategies
cargo run --quiet -- backtest --strategy hl_okx_basis --coin BTC --days 30
cargo run --quiet -- backtest --strategy funding_carry --coin BTC --days 30
cargo run --quiet -- backtest --strategy hl_okx_basis --coin NEAR --days 90
cargo run --quiet -- backtest-universe --days 30
cargo run --quiet -- backtest --strategy cross_venue_basis --left okx --right bitget --coin BTC
cargo run --quiet -- backtest --strategy cross_venue_funding --left okx --right bitget --coin ETH
cargo run --quiet -- backtest-venues
cargo run --quiet -- edge-search
cargo run --quiet -- stress-alt-basis
cargo run --quiet -- stress-alt-intrabar
cargo run --quiet -- scan
```

默认策略仍是 `hl_okx_basis`。`--left` / `--right` 只给 `cross_venue_basis` 和 `cross_venue_funding`。这两个插件拒绝 Hyperliquid+OKX 这一对，也不套用 32/40 或结算对齐的 27 bps。

`--refresh` 和 `stress-alt-intrabar --fetch` 会拒绝，不重写 `backtest/data/btc_30d.json`（git blob `3d5039d2f1756be144566344aa6a266811b3f6fa`）、`btc_30d_refresh.json`、已有的 `*_30d.json` / `*_90d.json` / `*_180d.json`，也不重写 `backtest/data/xvenue/`。新报告写到 `paper/reports/rust/`（可用 `--reports-dir` 改地方），不覆盖已经落地的 `MULTI_PAIR*`、`BTC_BACKTEST*`、`stress_alt_basis*` 和原来的 `paper/reports/backtest_*.md`。

`cargo run --quiet -- paper` 直接退出，不启动纸面进程。不要用它去重启第 0 节那一轮。

锁定口径没有放宽：资本 10,000 USD，每边 2x，硬顶 3x，软熔断 5%、硬熔断 8%、单日亏损 4%，单笔盯市止损 0.8%，逐仓。清算缓冲是相加的 `equity/notional >= 1/L + 3×当时 MMR`，不是 `max()`。HL+OKX 进场仍是主力 32 bps、次级 40 bps（19 taker + 8 或 16 滑点 + 5 缓冲）。资金费进场门槛仍是 19 taker + 8 滑点 = 27 bps。`patient_funding_carry` 只有插件自己的 30 天复核/翻向时钟，共享风控不变，没有把 27 bps 放低。`overlap_carry_screen` 只筛选，不下单，价差旗标 40 bps。`okx_perp_vs_expiry` 是 OKX USDT 永续对交割线性 `USD_UM`，四腿 taker 20 bps + 8 滑点 = 28 成本，进场仍是 32，持仓 24h/48h，不是拿到期，也不是反向 `BTC-USD`。`confirmed_hl_okx_basis` 要连续两根同号收盘越过 32/40。`grid` 和 `ma_trend` 是可选的方向策略，不是套利。黑名单仍是 SKHYNIX / SKHX / SKHY 及等价写法。

跨所进场门槛是 `2*(taker_a+taker_b)+4*1+2` bps。成交上扣的成本是这个门槛减去只用于进场门的 2 bp。Maker 费率可以记在场所说明里，不当成成交。资金费只计未来 24 小时内下一笔已经印出来的结算。缺费率是未知，不是 0。正费率表示多头付给空头。回测成交是下一小时的 USD 收盘，不是订单簿。

`scan` 只做分析：已经登记的场所 × BTC、ETH、SOL。同一标的的跨所价差，加上已经印出的下一笔资金费。插件意向丢弃。价格用公开 mark、last，或 dYdX indexer oracle，不用 bid/ask/L2。没有交易所时间戳时，可以因为这一次响应到达而标成新鲜，报告里会写明这个限制。混合报价用 Kraken 公开 last 的 USDT/USD 和 USDC/USD。缺 FX 就跳过该桶，不用 1.0 代替。Bybit 和 Binance 按实跳过：不编一套 Binance taker 表，也不把记得的 5 bp VIP0 当成已读到的费率。缺数据不是 0。

`edge-search` 读 `backtest/data/xvenue/` 里 SOL 和其他已下载的流动币小时收盘（新文件，不覆盖 BTC/ETH 和 `fx_*.json`），按各交易对自己的门槛做下一小时收盘成交，并另读一轮公开 bid/ask。收盘不是订单簿。场所公布的 24 小时成交额低于共享名义时，不把那一行记成成交；缺成交额不是 0。报告写到 `paper/reports/rust/edge_search_*.md`。下载新缓存用 `PYTHONPATH=. python3 -m paper.venues.fetch_extension`，已有文件会拒绝覆盖。

HTTP 客户端不加鉴权头，不读交易密钥，不下实盘单。

下面第 1 节起的 Python 命令仍是对照实现。新的一轮请用上面的 `cargo` 命令。

`paper/run.sh` 会 `cd` 到根目录、设置 `PYTHONPATH`，并使用项目内 `venv/bin/python`。它是 Python 对照路径，不是这次的主入口。

---

## 0. 当前若有 24 小时纸面正在跑：先读这一节

**正在跑的这一轮不要去打扰。** 下面的 PID 与时刻是作者机器上那一轮纸面的记录。克隆本仓库不会带有该进程，也不会带有 `paper/state/` 或 `paper/logs/`（见 `.gitignore`）。截止本说明撰写时：

| 项 | 值 |
| --- | --- |
| PID | **1431372**（`paper/state/paper_24h.pid`） |
| 命令 | `python -m paper.cli paper --duration-seconds 86400 --interval-seconds 15` |
| 拉起 | 2026-11-28 03:28:14 北京时间 UTC+8（`paper_start` 事件 03:28:53） |
| 计划结束 | **2026-11-29 03:28 北京时间 UTC+8** |

对这一轮：

- **不要杀、不要重启** 该进程。
- **不要** 再跑 `paper/run.sh accept` 或 `paper/run.sh rtt`：二者会覆盖 `paper/reports/api_rtt.*`，并与活进程抢同一条到 OKX / HL 的公共连接。
- **不要** 再启动第二个 `paper`（会争用 `paper/state/state.json` 和 `paper/logs/*`）。
- **不要** 在跑途中更新电脑、升级系统、改动 `venv` 或修改活进程会读的代码 / 配置（尤其 `paper/config.yaml`、`paper/cli.py`、`paper/run.sh`、`paper/engine/`、`paper/acceptance.py`、`paper/config.py`、`paper/data/`）。
- **不要** 跑 `paper/run.sh backtest-btc`：它会访问公共 API，并覆盖 `paper/reports/BTC_BACKTEST_30D.*`。
- 离线单测（`paper/run.sh test`）不拉行情、不另起纸面，一般不覆盖 `paper/logs` 与 `paper/reports`；若你不确定，等 24 小时结束再跑。
- 宿主机 balloon / VM fork 会造成心跳空档。本轮 **已不是干净连续盯市**；重启进程也解不了宿主机卡住。不要为此去重启活进程。

只读查看：

```bash
pid=$(cat paper/state/paper_24h.pid)
ps -p "$pid" -o pid=,lstart=,etime=,args=
tail -n 20 paper/logs/events.jsonl
tail -n 10 paper/logs/equity.csv
tail -n 10 paper/logs/signals.csv
```

后台 `paper/logs/paper_24h.stdout` 可能因缓冲是空的，以结构化日志为准。空仓权益约 10,004–10,005 是 5,000 USDT + 5,000 USDC × USDC-USDT 中间价，不是交易盈亏。

下面「从零复现」适用于 **当前这轮已经结束之后**，或在一台没有活纸面进程的机器上。

---

## 1. 环境

需要 Python 3（本机实现与验收在 3.13 上跑过）和可访问的公共网络（OKX REST、`https://api.hyperliquid.xyz/info`）。不要配置交易 API 密钥，不要把本目录与作者本机上的另一目录 `/workspace/okx-paper`（TREND-2，不在本仓库内）混用。

克隆后没有 `venv`（`.gitignore` 排除了它）。在仓库根目录创建：

```bash
python3 -m venv venv
venv/bin/python -m pip install PyYAML pytest
```

不要在活纸面运行途中重建或升级这个 `venv`。

---

## 2. 配置

主配置：`paper/config.yaml`（CLI 没有 `--config` 开关，活进程也读这份文件）。

锁定默认值（不要为了多成交而改松）：

- 资本 10,000 USD，每边钱包 5,000，杠杆 2x，硬顶 3x，逐仓；
- 观察 BTC / ETH / SOL；`secondaries` 默认空（规格中的次级 XRP / DOGE / SUI 未启用）；
- 主力进场 32 bps，次级 40 bps；四腿按 taker 19 bps，不用 maker 假设；
- 软熔断 5%、硬熔断 8%、单日亏损 4%；单笔盯市止损 0.8%；
- 一腿发送 2000 ms / 成交 3000 ms；行情新鲜度 5000 ms；
- 清算缓冲为相加公式 `1/L + 3×当时 MMR`，由 `size_for_hedge` 缩名义。

相对路径按项目根目录解析。输出默认：

| 用途 | 路径 |
| --- | --- |
| 状态 | `paper/state/state.json` |
| 事件 | `paper/logs/events.jsonl` |
| 权益 | `paper/logs/equity.csv` |
| 信号 | `paper/logs/signals.csv` |
| 报告 | `paper/reports/` |
| 回测缓存 | `backtest/data/` |
| 研究快照 | `research/` |

再次启动纸面若发现已有 `state.json`，引擎会加载后继续追加日志。读某一轮记录时，按该轮 `paper_start` / `paper_stop` 的时间切分。

### 2.1 策略插件（纸面 / 回测，不是实盘）

同一套程序可以切换策略。接口只有一个：`on_start` / `on_bar` 返回 `Intent` 列表 / `on_stop`。`Intent` 只有 venue、symbol、side、size、type、reason，是意向，不是交易所订单。宿主用共享风控包住它。

`paper/config.yaml` 的 `strategy` 选择插件。命令行 `--strategy NAME` 覆盖该字段。

```bash
paper/run.sh list-strategies
python -m paper.cli list-strategies
paper/run.sh backtest --strategy hl_okx_basis
paper/run.sh backtest --strategy funding_carry
paper/run.sh backtest --strategy patient_funding_carry
```

默认 `hl_okx_basis`。不要把它改名叫别的插件。32/40 bps、24 小时持仓、48 小时硬上限保持不动。

| 插件 | 做什么 | 这份 30 日 BTC 公共数据上的结果 |
| --- | --- | --- |
| `hl_okx_basis` | 同标的 OKX/HL 对冲，币等额，taker，主力 32 bps / 次级 40 bps | 0 笔。小时收盘 mid 均值 -1.13767、中位 -1.07024、最小 -7.94392、最大 +4.94665 bps。最小是 OKX 更便宜的一侧，不是两边都到过约 7.94 bps；正侧只到约 +4.95 |
| `funding_carry` | 只在「下一笔 OKX 结算 + 下一小时 HL」能覆盖四腿 taker 19 bps + 8 bps 滑点缓冲时进场。OKX 周期按公开时间间隔读（1/2/4/8 小时）。不把 HL 小时费率 ×8 当成锁定收入。持仓仍是 24h/48h | 0 笔。样本里这笔已知收入最大约 1.18 bps，门槛 27 bps。事后把未来 24 小时资金费全加总，最大也只有约 3.32 bps |
| `patient_funding_carry` | 同样的结算记账，但允许用 30 天复核/翻向时钟，而不是 24h/48h。2x/3x、5%/8%/4%、0.8% 盯市止损仍然有效，可以更早平仓 | 0 笔。最近 7 日事后静态净额约 0.23 bps/天，按这个速度 30 天也覆盖不了 19 bps taker。全窗口事后静态合计不是成交 |

`grid` 和 `ma_trend` 是单所、有方向的可选插件，不是对冲。报告里写了 Directional。它们用 taker，不用 maker，并且同样经过熔断；小时 K 可能跳过 0.8% 止损。不要把它们的盈亏当成套利结果。

这次没有做 `overlap_carry_screen`（次级仍是 40 bps，`secondaries` 仍为空，黑名单不变），也没有做 `okx_perp_vs_expiry`（没有可核验的到期合约成交序列，不编造成交）。

报告在 `paper/reports/backtest_<策略名>.md` 和同名 `.json`。先看窗口、成本假设、交易笔数、PnL、最大回撤，再看结论里写明样本**不能**支持什么。0 笔是结果，不是没跑完。这不是实盘，也不支持 30% 年化。

锁定缓存 `backtest/data/btc_30d.json` 的小时 mid 仍是均值 -1.13767、中位 -1.07024、最小 -7.94392、最大 +4.94665 bps、0 笔。另一次公共拉取写在 `backtest/data/btc_30d_refresh.json`，报告里单列，不覆盖锁定缓存。那次窗口的均值和中位不同，最小和最大仍是 -7.94392 与 +4.94665，basis 与两条 funding 策略仍是 0 笔。

其它币对各自一份缓存，例如 `backtest/data/eth_30d.json`，窗口写在文件的 `window_bjt` 里。命令：

```bash
python -m paper.cli backtest --strategy hl_okx_basis --coin ETH
python -m paper.cli backtest-universe
```

`backtest-universe` 跑 BTC、ETH、SOL、XRP、DOGE、SUI 以及其它两边都有公共数据的线性永续（AAVE、ADA、ARB、AVAX、BCH、BNB、DOT、HYPE、LINK、LTC、NEAR、OP）。门槛没有放宽：主力 32 bps，其余 40 bps，资金费仍是下一笔结算对 27 bps。30 日样本里跨所策略全部 0 笔。总表在 `paper/reports/MULTI_PAIR.md`。

更长窗口是新文件 `backtest/data/<coin>_90d.json` 和 `<coin>_180d.json`，不覆盖任何 30 日缓存。90 日约 2026-08-30 18:00 至 2026-11-28 17:00 北京时间；180 日约 2026-06-01 18:00 至 2026-11-28 17:00。命令 `python -m paper.cli backtest-universe --days 90` 和 `--days 180`。总表是 `paper/reports/MULTI_PAIR_90D.md` 与 `MULTI_PAIR_180D.md`。资金费策略在这两段里仍是 0 笔。少数山寨的负向价差穿过了 40 bps，所以 basis 有个别平仓；正向极值仍低于 40 bps。这不是 30% 年化。

这几笔平仓的压力测试写在 `paper/reports/stress_alt_basis_close_fills.md`，不改原来的 30/90/180 报告，也不把小时收盘写成订单簿。匹配上的小时 K 是 90 日 2160 根、180 日 4320 根。缓存里的 `coverage.overlap_hours` 是首尾时间相减，所以会显示 2159 / 4319，那是跨度不是根数。NEAR、OP、AAVE、DOGE 的成交都是负向收盘穿过 40 bps，1 到 2 根小时 K 后以 `stop_adverse` 平仓；同一根 K 的开盘价差没有过 40 bps。缓存没有 bid/ask/L2，做不了盘口相对中间价的实测扣减。把滑点从模拟器实际预留的 8 bps 放到配置里的 16 bps，八月的 NEAR 和 AAVE 就不再为正；OP 若改用下一小时开盘成交则为亏。`confirmed_hl_okx_basis` 仍走原来的 Intent 接口，要求连续两根收盘都越过 32/40 bps 才进场，门槛和止损没有放宽。180 日里只有 AAVE 一笔，价差盈亏盖不住 27 bps 费用，净额靠持仓内实际结算的资金费才到约 +0.64 USD，把滑点按 16 bps 计则为负。其余币对 0 笔。默认策略仍是 `hl_okx_basis`。

同一五笔成交的 1 分钟 / 5 分钟检查写在 `paper/reports/stress_alt_basis_intrabar.md`，不改上面的压力测试数字。OKX `history-candles` 在这些窗口有连续 1m 和 5m。同一窗口的 Hyperliquid `candleSnapshot` 1m 和 5m 返回 0 根，所以没有计算 OKX 减 HL 的分钟价差，也没有把缺的 K 线编出来。这仍不是订单簿。

`overlap_carry_screen` 只做筛选，不下单，价差旗标保持 40 bps。`okx_perp_vs_expiry` 用 `BTC-USDT-SWAP` 对 `BTC-USD_UM-261225` 的小时收盘，不是 HL 对冲，也不是反向 `BTC-USD` 交割。它在 32 bps 和 24h/48h 下有成交，结果是亏损并触发熔断，不能当成可成交优势。`grid` / `ma_trend` 仍是方向策略，不是套利。

---

## 3. 命令一览（无活进程时）

```bash
# 在仓库根目录
paper/run.sh test                 # 离线单测
paper/run.sh list-strategies
paper/run.sh backtest --strategy hl_okx_basis
paper/run.sh backtest --strategy funding_carry
paper/run.sh backtest --strategy patient_funding_carry
paper/run.sh backtest-btc --days 30   # 旧的单策略报告；默认会重新下载公共数据
paper/run.sh accept               # 第 9.4 节验收；会写 RTT 报告并打公共 API
paper/run.sh rtt                  # 只测公共 API RTT，覆盖 api_rtt.*
paper/run.sh paper --strategy hl_okx_basis --duration-seconds N --interval-seconds S
paper/run.sh help
```

`backtest` 默认读已有的 `backtest/data/btc_30d.json`，不重新下载。`--refresh` 才会再拉公共 K 线。`--strategy` 覆盖 `paper/config.yaml` 里的 `strategy`。这是纸面回测，不是实盘。

等价：在仓库根目录 `export PYTHONPATH=.` 后 `venv/bin/python -m paper.cli {test 以外的子命令}`。`test` 走 pytest。

### 3.1 单测

`paper/run.sh test` 使用 `research/` 快照和临时目录，不读密钥、不启纸面。复审后记录为 **19 passed**（黑名单、资金费单位、信号与 SOL 深度、相加缓冲缩仓、熔断粘性、一腿平残、未实现权益、0.8% 止损、5s 新鲜度等）。

### 3.2 BTC 30 日回测

`paper/run.sh backtest-btc --days 30` 下载公共 1 小时 K 线与资金费到 `backtest/data/btc_30d.json`，写出：

- `paper/reports/BTC_BACKTEST_30D.md`
- `paper/reports/BTC_BACKTEST_30D.json`

已跑过的样本：交易次数 **0**，最大 |小时收盘 raw mid| 约 **7.94 bps**，现有公开数据 **支撑不了 30% 年化**。读报告时一并看假设与缺口（小时收盘 ≠ 可成交价）。不要改门槛去「做出交易」。

### 3.3 验收（9.4）

`paper/run.sh accept` 写 `paper/reports/ACCEPTANCE.md`、`ACCEPTANCE.json` 和 `paper/reports/acceptance_runs/`，并测量、覆盖 `paper/reports/api_rtt.*`。看总评是否「通过」。空仓心跳是 120 个加速分钟节拍，不是墙上 2 小时，也不是 24 小时纸面。

### 3.4 RTT

`paper/run.sh rtt` 对下列端点各测 5 次，写 `paper/reports/api_rtt.md` 与 `.json`：OKX ticker、OKX books、HL `l2Book`、HL `allMids`、HL `meta`、HL `metaAndAssetCtxs`。看 min / 中位 / max 与错误列。这条网络到 HL REST 本身常约 1.6–2 秒。启动纸面时也会先测一轮并覆盖同一文件。

---

## 4. 纸面启停（仅在确认没有现存纸面进程之后）

先确认：

```bash
# 不要在已有 24h 进程时执行启动命令
pgrep -af "paper.cli paper" || true
```

短时前台（例如 2 分钟）：

```bash
paper/run.sh paper --duration-seconds 120 --interval-seconds 15
```

24 小时墙上时钟后台示例：

```bash
mkdir -p paper/logs paper/state
nohup paper/run.sh paper --duration-seconds 86400 --interval-seconds 15 \
  >> paper/logs/paper_24h.stdout 2>&1 &
echo "$!" > paper/state/paper_24h.pid
```

启动时会先测 RTT，再写 `paper_start` 并按墙钟循环到 `duration-seconds`。`interval-seconds` 是 **每轮 poll 返回之后** 的睡眠，不是心跳的全部间隔（还需加上拉行情与落盘）。到期后写 `paper_stop` 退出；一轮进行中的拉取或最后一次睡眠可能让退出稍晚。

查看：

```bash
pid=$(cat paper/state/paper_24h.pid)
ps -p "$pid" -o pid=,lstart=,etime=,args=
tail -n 20 paper/logs/events.jsonl
tail -n 10 paper/logs/equity.csv
```

前台提前结束用 Ctrl-C。后台若必须提前停：先核对 PID、启动时刻和命令行确实是目标进程，再 `kill -TERM "$pid"`，并用 `ps -p "$pid"` 确认退出。PID 文件可能残留。手动终止不一定有 `paper_stop`。当前实现在正常结束或手动终止时 **不会自动清仓**，结束后检查 `state.json` 与最后一条权益/事件。

**不要** 为了「心跳空了」就重启：先看宿主机是否卡住或 VM fork。应用层超时解释不了这类空档。

---

## 5. 怎么读日志和报告

### 纸面日志

- `events.jsonl`：`paper_start`、`heartbeat`、`paper_stop`、`open`、`close`、熔断、一腿平残、`hl_meta_refreshed`、`snapshot_failed`、`poll_empty`、`poll_failed`。用相邻 `heartbeat` 的时间差判断空档。
- `signals.csv`：方向、可执行价差、计入资金费后的边际、门槛、拒绝原因。`flat / below_threshold_stay_flat` 表示未达 32/40 bps。真正开仓看事件里的 `open`，不是单条 `enter_*`（还要过确认与风控）。
- `equity.csv`：总权益，以及 `fees`、`funding`、`spread_pnl`、`unrealized`、两所钱包、`usdc_usdt`、持仓数、熔断标志。空仓时权益随 FX 微调。总权益把 HL 钱包按 `usdc_usdt` 折算；但 `funding` 列是 OKX 的 USDT 与 HL 的 USDC **直接相加、没有先做 FX**。持仓级 `pos["funding"]` 才把 HL 乘了汇率。不要把这一列当成已折算的交易盈亏。这是已锁定的非阻塞遗留。
- `state.json`：最近一次落盘的钱包、持仓、风控标志。

### 已有报告（只读即可，不必重跑）

| 文件 | 内容 |
| --- | --- |
| `paper/reports/ACCEPTANCE.md` | 第 9.4 节验收（后轮还含相加缓冲、0.8% 止损、新鲜度回归） |
| `paper/reports/BTC_BACKTEST_30D.md` | 旧的 BTC ≥30 日回测。价差最小约 -7.94 bps 是负侧，正侧最大约 +4.95 bps |
| `paper/reports/backtest_<策略>.md` | 可切换插件的回测：窗口、成本、笔数、PnL、最大回撤、样本不能支持的结论 |
| `paper/reports/api_rtt.md` | 公共 API RTT（活纸面启动时写过一轮）；`api_rtt_accept_round.*` 是验收阶段备份 |
| `IMPLEMENTATION_REPORT.md` | 首轮实现与验收/回测汇报 |
| `REVIEW_FIX_REPORT.md` | 复审修改（相加缓冲、缓存并行、新鲜度、0.8% 止损）与 24h 启动证据 |
| `pending/AFTER_24H.md` | 必须等本轮 24h 结束后才能改活代码的缺口与计划 |

---

## 6. 不要做什么

- 不要读取、打印或写入任何 API 密钥；不要申请提币权限；不要下真钱单。
- 不要查询或改动 OKX 上的 `SKHYNIX-USDT-SWAP` 实盘仓，不要对其设策略报警。
- 不要改动作者本机上的 `/workspace/okx-paper`（不在本仓库内），不要重启 TREND-2 或其看门 routine。
- 不要在活纸面还在跑时把改动推到远程，也不要用 CloudAgent 在跑途中改活代码。
- 不要放宽 32/40 bps，不要把 maker 费当作可执行成本，不要把杠杆加到 3x 以上或用加杠杆追 30% 年化。
- 硬熔断不要写自动复位（实现里故意没有 `reset_hard()`）。软熔断不要在未经主BOT 复盘确认时清掉。软熔断复位 **没有 CLI**，只有 `RiskState.reset_soft_after_review(confirm=True)`；`confirm=False` 或硬熔断已举起时会拒绝。活着的 24h 期间 **不能改** `paper/state/state.json` 来清标志（活进程会覆盖，也违反不改活状态的约束）。24h 结束后若主BOT 复盘同意，再调用该方法。

24 小时结束后若要补轮询耗时记录、给 `as_completed` 加硬截止等，按 `pending/AFTER_24H.md` 做，不要在活进程还在跑时改这些模块。
