# HL × OKX 纸面与回测系统操作说明

本仓库是一套可复用的「同标的 OKX USDT 永续 vs Hyperliquid USDC 永续」纸面与回测程序（纯 Rust 实现），**只使用公开行情 API，不读取任何 API 密钥，不下任何真钱单**。策略口径见 [STRATEGY.md](STRATEGY.md)，规格原文见 [PLAN.md](PLAN.md)。

克隆仓库 <https://github.com/seanbc618-tech/hl-okx-arb> 后，所有命令默认在仓库根目录执行。

---

Rust 工程文档见 [架构与风控](docs/ARCHITECTURE.md) 和 [CLI 命令参考](docs/CLI_REFERENCE.md)。

## 1. 环境与快速开始

需要 Rust **1.88 或更新**（本机已用 `rustc 1.100.1` 验证）。行情采集类命令需要可访问相应公开接口的网络。日常命令可直接用 `cargo` 或封装脚本 [paper/run.sh](paper/run.sh) 执行。

```bash
# 离线单测 + 数值一致性回归（35 项测试，不碰外网、不覆盖锁定文件）
paper/run.sh test
# 等价：cargo test --workspace --locked

# 离线确定性纸面验收（合成盘口检查状态恢复、并发保证金、资金费核销、止损、熔断、黑名单）
paper/run.sh accept

# 列出全部策略插件（默认 hl_okx_basis）
paper/run.sh list-strategies

# 回测、扫描、压力测试与公开接口 RTT（新报告自动写入 paper/reports/rust/run_*）
paper/run.sh backtest-btc --days 30
paper/run.sh backtest --strategy funding_carry --coin BTC --days 30
paper/run.sh backtest-universe --days 30
paper/run.sh backtest-venues
paper/run.sh stress-alt-basis
paper/run.sh stress-alt-intrabar
paper/run.sh scan
paper/run.sh scan --watch --duration-seconds 300 --interval-seconds 15 --reports-dir /tmp/hl-okx-watch
paper/run.sh edge-search
paper/run.sh rtt

# 新历史归档与研究快照（单独目录，拒绝写入历史冻结目录）
paper/run.sh download --coin BTC --days 30 --output-dir /tmp/hl-okx-archives
paper/run.sh research-snapshot
paper/run.sh research-snapshot --detailed
```

用 `./paper/run.sh backtest-compare --archive backtest/data/btc_30d.json --reports-dir /tmp/hl-okx-compare` 可对照三种中性策略。可重复指定 `--archive` 和 `--strategy`。默认回测每份归档的完整窗口。显式 `--days` 必须与每份归档声明的天数一致。全部组合通过后生成 JSON 和 Markdown。

跨场所归档可用 `./paper/run.sh backtest-compare --venue-archive-dir /tmp/hl-okx-venue-archives --coin BTC --pair okx:bitget --reports-dir /tmp/hl-okx-compare`。省略币种和场所对筛选时，自动发现归档中可用的组合，跳过锁定的 HL/OKX 对。默认使用 `cross_venue_basis`，也可重复指定 `--strategy` 加入 `cross_venue_funding`。

`paper/run.sh archive-inspect --path backtest/data/btc_30d.json --strict` 只读检查线性、跨所或汇率归档。`--path` 可以指向 JSON 文件或目录。默认向标准输出写 JSON。显式指定 `--reports-dir` 可另存 JSON 和 Markdown。缺少声明窗口的旧归档使用已观测 K 线边界，窗口以外的覆盖情况未知。`--strict` 在任何归档存在问题时返回非零退出码。

`scan --watch` 定时读取公开 L2 盘口，沿用逐档成交量、门槛和新鲜度规则。失败、缺对或未达标的采样都会中断连续达标记录。JSON 和 Markdown 汇总及逐轮 JSONL 写入新的 `run_*` 目录。按 Ctrl+C 或发送 SIGTERM 后，程序会保存已收集的采样。

`watch-report --input /tmp/watch-a/scan_watch_samples.jsonl --input /tmp/watch-b/scan_watch_samples.jsonl --reports-dir /tmp/watch-summary` 离线合并多个采样文件，生成 `watch_report.json` 与 `watch_report.md`。每个文件视为独立会话，达标连段在文件边界重新计数。旧文件缺少逐对明细时，仍汇总轮询数量，缺失的价差和达标统计保留为未知。

---

运行 `./paper/run.sh doctor` 可一次执行配置校验、纸面验收、六个 L2 压力场景、BTC 冻结归档和受保护目录可读性检查。默认离线且只向标准输出打印 JSON，全部检查都会返回结果。存在默认纸面锁时只报告状态。可用 `--reports-dir /tmp/hl-okx-doctor` 另存 JSON 和 Markdown。完整命令与参数见 [CLI 参考](docs/CLI_REFERENCE.md)，也可运行 `./paper/run.sh --help`。

运行 `./paper/run.sh config-check` 可只读校验纸面配置并输出逐项 JSON 结果。使用 `--config /tmp/paper-config.yaml` 可检查配置副本。

运行 `./paper/run.sh stress-l2` 可离线验证纸面引擎的六种极端 L2 场景。默认只输出 JSON，指定 `--reports-dir /tmp/hl-okx-stress` 可生成报告。

## 2. 锁定配置与策略口径

主配置位于 [paper/config.yaml](paper/config.yaml)。以下口径保持锁定（**不要为了「做出交易」放宽任何门槛或加杠杆**）：

- **资本与杠杆**：资本 `10,000 USD`（每边钱包 `5,000`），默认杠杆 `2x`，硬顶 `3x`，逐仓。
- **观察标的**：主力 `BTC / ETH / SOL`；次级 `secondaries` 默认为空（若将来显式启用 `XRP / DOGE / SUI`，需补齐合约规格并按 `40 bps` 门槛独立测试）。
- **进场门槛与成本**：主力 `32 bps`、次级 `40 bps`（四腿按 taker `19 bps` + 滑点 + 缓冲，不用 maker 假设）；资金费套利进场门槛 `27 bps`（仅计入计划持仓窗口内已公布的一笔 OKX + 一小时 HL，绝不外推多期）；OKX 已知结算间隔 `< 8h` 时以 `okx_accelerated_funding_interval` 禁开。
- **风控与清算缓冲**：软熔断 `5%`、硬熔断 `8%`（不可程序复位）、单日亏损 `4%`、单笔盯市止损 `0.8%`；清算缓冲为相加公式 `equity / notional >= 1/L + 3×当时 MMR`，并发开仓按场所扣除已有持仓的初始保证金、MMR 缓冲与浮亏后再为新仓预留费用和买卖价差。
- **延迟与新鲜度**：一腿发送截止 `2000 ms`、成交截止 `3000 ms`；盘口新鲜度 `5000 ms`（按请求发出时刻起算）；每轮并发抓取硬等待上限 `10 秒`；若 60 秒缓存的 Hyperliquid `metaAndAssetCtxs` 与实时 `l2Book` 偏离超过 `15 bps`，自动在当轮预算内按需刷新一次 `meta` 再做判定。
- **已实现资金费核销**：OKX 与 Hyperliquid 均按已公布的历史结算费率（`realizedRate` / `fundingHistory`）与边界标记价/预言机价（距结算不超过 60 秒）入账；延迟公布项目持久化保存在 `state.json` 中，平仓或重启后仍可核销（超过 7 天仍无法取回则记 `INVALID_DECLARED_GAP` 释放）。
- **黑名单**：硬编码拒绝 `SKHYNIX` / `SKHX` / `SKHY` 及其等价别名（按完整 ticker / 分隔 token / 前缀匹配）。

### 2.1 策略插件一览

| 插件 | 用途 | 说明 |
| --- | --- | --- |
| `hl_okx_basis`（默认） | 同标的 OKX/HL 对冲套利 | 主力 32 bps / 次级 40 bps，24h 持仓 / 48h 硬上限 |
| `confirmed_hl_okx_basis` | 连续两根同向确认的 basis 策略 | 门槛与止损不变 |
| `funding_carry` | 资金费套利（24h/48h） | 下一笔已知 OKX + 1h HL 覆盖 27 bps 门槛才进场 |
| `patient_funding_carry` | 长周期复核资金费套利 | 30 天复核/翻向时钟，共享风控与 27 bps 不变 |
| `cross_venue_basis` / `cross_venue_funding` | 跨所小时收盘回测 | 拒绝 HL+OKX 组合，按各对自有 taker 公式算门槛 |
| `okx_perp_vs_expiry` | OKX 永续对线性交割回测 | 仅用于离线回测，不支持 `paper` 实时回路 |
| `overlap_carry_screen` | 筛选器（不下单） | 40 bps 旗标 |
| `grid` / `ma_trend` | 单所有方向可选回测插件 | 非套利；`paper` 实时双腿模式默认拒绝 |

---

## 3. 纸面运行与日志读法

常规测试与长时运行建议使用独立 `--run-dir`（如放在已被 `.gitignore` 忽略的 `paper/logs/...` 下，避免污染历史冻结目录）：

```bash
# 短时前台验证（2 分钟）
paper/run.sh paper --duration-seconds 120 --interval-seconds 10 --run-dir /tmp/hl-okx-paper-run
paper/run.sh paper --duration-seconds 120 --interval-seconds 10 --record-books --run-dir /tmp/hl-okx-record
paper/run.sh snapshots-inspect --input /tmp/hl-okx-record/snapshots.jsonl --strict
paper/run.sh replay-l2 --input /tmp/hl-okx-record/snapshots.jsonl --reports-dir /tmp/hl-okx-replay
paper/run.sh replay-l2 --input /tmp/session-a/snapshots.jsonl --input /tmp/session-b/snapshots.jsonl --start-ms 1796083200000 --end-ms 1796086800000 --reports-dir /tmp/hl-okx-replay
paper/run.sh paper-report --run-dir /tmp/hl-okx-record --reports-dir /tmp/hl-okx-paper-report

# 24 小时墙钟运行示例（macOS 建议套 caffeinate -i 防系统休眠）
caffeinate -i paper/run.sh paper --duration-seconds 86400 --interval-seconds 10 \
  --run-dir paper/logs/rust_24h_$(date +%Y%m%d)
```

`--record-books` 默认关闭。启用后，纸面进程将有效行情帧追加到运行目录中的 `snapshots.jsonl`，默认日志目录为 `paper/logs`。

`snapshots-inspect` 可在回放前离线检查录制完整性、轮询间隔、盘口价差和深度、盘口年龄与标记价偏差。可重复传入 `--input`，每个文件独立统计。默认只输出 JSON。可用 `--reports-dir` 另存 JSON 和 Markdown。加 `--strict` 后，任何文件无效都会返回非零状态，并跳过报告文件输出。

用 `snapshots-pack` 可按时间合并、裁切和筛选录制。例如 `./paper/run.sh snapshots-pack --input /tmp/a.jsonl --input /tmp/b.jsonl --start-ms 1796083200000 --coins BTC,ETH --output /tmp/packed.jsonl`。输出必须是新文件，发布前会验证所有输入帧。打包结果是单一会话。需要保留跨文件开仓确认隔离时，直接使用多输入回放。

`replay-l2` 从初始纸面资本离线重跑录制帧，沿用当前配置及纸面引擎。可用 `--strategy NAME` 选择支持纸面运行的策略。默认在 `paper/reports/rust/run_*` 写入 `replay_l2.json` 和 `replay_l2.md`，并向标准输出打印 JSON 摘要。结束权益使用最近一个非空帧，若该帧缺少所持标的的快照则显示未知。期末持仓按当时盘口盯市。已实现损益为已实现价差加已结算资金费减已付费用。每币资金费差为两所公布费率的原始差值，两个费率各自对应其结算周期。软熔断由回撤触发，日亏损熔断为硬熔断。


可按时间顺序重复传入 `--input`，会话之间不能重叠。可独立指定 `--start-ms` 和 `--end-ms`，单位为 Unix 毫秒，两端均包含。窗口外的帧也会校验。跨会话保留仓位和风控状态，开仓确认重新计数。对照和网格回放也支持这些参数。

加 `--export-csv` 可导出逐帧权益 `replay_equity.csv` 和模拟成交、资金费及结算缺口流水 `replay_trades.csv`。对照和网格回放会为每个策略与门槛写独立文件。资金费金额保留事件的原始结算币种，OKX 为 USDT，HL 为 USDC。

`replay-l2 --compare-strategies` 对照运行 `hl_okx_basis`、`funding_carry` 和 `patient_funding_carry`。可加 `--entry-bps-grid 32,36,40` 扫描各策略的门槛，也可用 `--strategy NAME --entry-bps-grid ...` 单独扫描一个策略。网格值必须达到适用的锁定下限，只可收紧门槛。价差门槛主力至少 32 bps，次级保留至少 40 bps，并随更高的网格值收紧。资金费门槛至少 27 bps，同时受策略自身更高配置约束。比较和扫描生成 `replay_l2_compare.json` 和 `replay_l2_compare.md`。价差扫描沿用引擎规则，资金费反转退出也会使用调整后主力门槛的一半。

`paper-report` 离线读取事件、权益和信号日志，以及可选的最终状态。它将 `paper_report.json` 和 `paper_report.md` 写入新的 `run_*` 目录，并向标准输出打印 JSON。报告根目录默认是 `paper/reports/rust`，可以用 `--reports-dir` 指定独立目录。

单次报告包含按 UTC 整点聚合的轮询、延迟与信号诊断，每行同时显示北京时间。用 `paper-report --run-dir /tmp/run-a --compare-dir /tmp/run-b --reports-dir /tmp/comparison` 对照多个运行。可重复传入 `--compare-dir`。全部日志通过解析后，程序生成 `paper_report_compare.json` 和 `paper_report_compare.md`。


- **节拍与停机**：默认每 `10 秒` 启动一轮（抓取与处理计入该周期），落在 `3–15 秒` 确认窗口内。支持 `Ctrl+C`（`SIGINT`）和 `kill -TERM`（`SIGTERM`）优雅停机——自动写入 `paper_stop` 并删除 `paper.lock`；若历史进程异常强杀遗留失效锁文件，启动时会自动检测 PID 存活状态并回收死锁。停机路径默认**不清仓**，退出后以 `state.json` 与 `events.jsonl` 为准。
- **结构化日志**：
  - `events.jsonl`：`paper_start`、`poll_start`、`heartbeat`、`poll_end`（含 `fetch_ms`/`elapsed_ms`/`snapshots`/`errors`）、`open`、`close`、`funding_okx`、`funding_hl`、`funding_gap`、`hard_circuit_pending_close`、`stale_lock_recovered`、`paper_stop`（含停止原因 `reason`、轮询与抓取错误计数、录制帧数及最终持仓和熔断状态）。
  - `equity.csv`：总权益、`fees`、`funding`（已统一按 `usdc_usdt` 折算）、`spread_pnl`、`unrealized`、两所钱包、`usdc_usdt`、持仓数、软/硬熔断标志。空仓权益约 `10,001–10,005` 是 `5,000 USDT + 5,000 USDC × FX`，不是交易盈亏。
  - `signals.csv`：每轮各币种动作、可执行价差、净边际、门槛与拒绝原因。
  - `state.json`：原子落盘的钱包、持仓、风控状态与待核销资金费队列。

### 3.1 Rust 24 小时真实墙钟验证记录（2026-12-07）

- **窗口**：`2026-12-07 01:42:01` → `2026-12-08 01:42:18` 北京时间（`--duration-seconds 86400 --interval-seconds 10`，`hl_okx_basis`）。
- **稳定性**：`poll_start = poll_end = 8,630`（零卡死轮次），`8,511` 轮（`98.6%`）完整取得 BTC/ETH/SOL 三组公开盘口；心跳间隔中位数 `10.01s`、P95 `10.48s`、均值 `10.15s`；`fetch_ms` 中位数 `625 ms`、最大 `10,450 ms`；到期正常写入 `paper_stop` 并自动删锁。
- **账务与信号**：全程空仓（0 笔成交、无软/硬熔断），期末权益 `10,001.475`（`10,001.025–10,004.225`）；24 小时内最大观测净边际为 BTC `21.54 bps`、ETH `20.97 bps`、SOL `24.04 bps`，均未达 `32 bps` 门槛。

---

## 4. 冻结历史数据与报告（只读，不覆盖）

仓库保留以下锁定数据与历史对照报告（旧版 Python 对照源码已在 Rust 24h 验证闭环后退役；CLI 与测试禁止重写这些目录）：

| 路径 | 说明 |
| --- | --- |
| `backtest/data/` | 锁定的 30/90/180 日线性缓存（含 `btc_30d.json`，git blob `3d5039d2f1756be144566344aa6a266811b3f6fa`）、跨所 `xvenue/` 与分钟级 `alt_basis_intrabar_1m_5m.json` |
| `paper/reports/` | 已落地的历史验收、多币种回测、跨所回测与压力测试报告；新 Rust 报告写入 `paper/reports/rust/run_*` |
| `research/*.json` | 原始公开交易所快照、费率表与 7 日资金费样本 |
| `PLAN.md` / `STRATEGY.md` | 设计规格与锁定策略口径 |
| `IMPLEMENTATION_REPORT.md` / `REVIEW_FIX_REPORT.md` | 首轮实现与复审历史记录 |

---

## 5. 红线清单

- 不读取、打印或写入任何 API 密钥；不申请提币权限；不下真钱单。
- 不查询或改动 OKX 上的 `SKHYNIX-USDT-SWAP` 实盘仓，不对其设策略报警。
- 不放宽 `32/40 bps` 与 `27 bps` 门槛，不用 maker 费率替代 taker，不把杠杆加到 `3x` 以上或用加杠杆追 30% 年化。
- 不重写冻结的历史缓存、研究快照或已落地报告。
- 硬熔断禁止自动复位（无 `reset_hard` 方法）；软熔断须经人工复盘后才可处理。
