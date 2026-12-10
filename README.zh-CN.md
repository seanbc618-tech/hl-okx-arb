# Meridian（`meridian-arb`）

[English](README.md) | **简体中文**

**Meridian** 是一套纯 Rust 实现的只读 **全球多资产套利操作系统**——集跨市场机会发现、小时级盯市（MTM）回测、零前视滚动样本外（Walk-Forward OOS）研究、机构级评分与实盘 L2 盘口预检于一体，覆盖全球 **40 家加密与 RWA（代币化美股、ETF、大宗商品、外汇）交易场所**。

> **零风险红线**：仅调用公开行情 API · 零 API 密钥 · 零真钱下单（`orders_submitted: false`） · 生产代码零 `.unwrap()` / `.expect()` · `343/343` 项离线测试全通过。

---

## 核心亮点

- **40 家全球交易所（~21,400+ 实时报价）**：统一接入法币 USD 现货、主流 CEX 现货与永续、链上永续 DEX 与 RWA 代币化股票/大宗商品场所，全部收敛于单一 `GlobalVenueAdapter` trait 与声明式 `venue_registry!`。
- **真实小时级基差 + 已结算资金费 MTM 回测**：支持 **35 家历史资金费场所** 与 **32 家小时级基差 MTM 场所**（60–90 天全覆盖分页），全面覆盖 **13 所加密现货期现套利（含 5 bps 超低费率 `mexc_spot`、`bingx_spot` 与法币 USD `coinbase_spot` / `bitfinex_spot` / `cryptocom_spot`，全所现货严格禁裸空）** 与跨所永续/RWA 套利。
- **零前视 Walk-Forward、逆波动率风险平价（`inv-vol`）与半衰期状态诊断**：支持滚动样本外组合评估（`--carry-over` 增量换手费 + 精确注水 `--weight-mode inv-vol` + 严格因果 `--min-entry-basis-bps`、`--min-persistence-pct` 与 `--max-pair-corr` 门禁）、AR(1) 资金费均值回归半衰期与状态分类（`global-regime`）、小时 MTM 相关性（`global-correlation`）及四维 Tier A / B / C 评级。
- **一键闭环交易台总控（`global-cycle`）与自动化监控告警（`global-alerts`）**：单条命令串联评分卡 → 样本外 OOS → 组合配置 → 情景与稳定币脱锚压测（`global-stress`）→ 相关性与 `N_eff`（`global-correlation`）→ 实时 L2 预检 → 双门禁调仓计划 → 六维简报 → 阈值告警（`global-alerts --fail-on-critical`），产出 **19 份原子文件**并支持 `--offline-preflight` 逐字节离线重放。
- **严格隔离锁定基线**：完整保留经 24 小时真实墙钟验证的 Hyperliquid × OKX 纸面交易、L2 回放与压力测试套件，互不耦合。

---

## 模块化架构

严格单向分层与低耦合设计——新增一家交易所仅需**一个独立适配器文件**与 **`venue_registry!` 一行注册**：

```mermaid
flowchart LR
    subgraph Adapters["40 家全球交易所适配器 (crates/hl-okx-core/src/global/venues/)"]
        SPOT["加密现货 (13 — 仅多头期现套利)\n法币 USD: Coinbase · Kraken · Bitfinex · Crypto.com\nUSDT: MEXC (5 bps) · Binance · OKX · Bybit · Gate · Bitget · KuCoin · BingX · HTX"]
        CEX["CEX 永续 (16)\nBinance · OKX · Bybit · Bitget · Gate · HTX\nKraken · KuCoin · MEXC · BingX · Crypto.com · WOO X\nDeribit · Bitfinex · WhiteBIT · WEEX"]
        DEX["链上永续 DEX (7)\nHyperliquid · Lighter · Extended · dYdX\nParadex · Aster · Backpack"]
        RWA["RWA 与代币化美股 (4)\nOndo Perp · Ondo Spot\nHL HIP-3 (xyz) · Ostium"]
    end

    subgraph Core["纯零 IO 领域模型与风控"]
        Model["model.rs\n统一标的映射与黑名单"]
        Risk["risk.rs & scoring.rs\n可比性硬门槛与 L2 净边际"]
    end

    subgraph Engines["解耦研究与执行规划引擎"]
        Live["scan · watch · shadow\n实时扫描与 L2 影子回放"]
        Hist["carry · basis_carry · *_matrix\n60–90 天资金费 + 小时级 MTM"]
        Port["portfolio · basis_portfolio · walk_forward\n分边上限配置与滚动 OOS"]
        Ops["scorecard · preflight · rebalance\nTier A/B/C 与实盘 L2 门禁"]
    end

    CLI["薄层 CLI (hl-okx-cli)\nglobal-* 与经典纸面/回放套件"]

    Adapters --> Model --> Risk
    Risk --> Live & Hist
    Hist --> Port --> Ops
    Live & Ops --> CLI
```

详细工程设计与完整参数见 [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) 与 [docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md)。

---

## 快速开始

需要 **Rust 1.88+**（已于 `rustc 1.100.1` 验证）。以下所有命令均在仓库根目录执行。

```bash
# 1. 离线全量校验（343 项测试，不碰外网、不覆盖冻结归档）
cargo test --workspace --locked
cargo run -p hl-okx-arb --locked -- global-doctor
./paper/run.sh doctor

# 2. 查看 40 家已注册交易所能力矩阵（加 --probe-rtt 可并发探测实时延迟）
cargo run -p hl-okx-arb --locked -- global-venues

# 3. 实时 40 所跨市场价差扫描 + 顶部候选 L2 深度验证
cargo run -p hl-okx-arb --locked -- global-scan --verify-top 15 --notional-usd 10000 --reports-dir /tmp/global-scan

# 4. 60 天小时级基差 MTM + 已结算资金费矩阵回测（支持加密或 RWA 标的）
cargo run -p hl-okx-arb --locked -- global-basis-matrix \
  --assets BTC,ETH,SOL --days 60 --notional-usd 10000 --reports-dir /tmp/basis-60d

# 5. 离线滚动 Walk-Forward OOS 检验 + Tier A/B/C 机构评分卡
cargo run -p hl-okx-arb --locked -- global-walk-forward \
  --archive-file /tmp/basis-60d/global_basis_matrix.json \
  --train-days 14 --test-days 14 --carry-over --rank-by funding-apr --reports-dir /tmp/wf-60d
cargo run -p hl-okx-arb --locked -- global-scorecard \
  --archive-file /tmp/basis-60d/global_basis_matrix.json --reports-dir /tmp/scorecard-60d

# 6. 一键实盘闭环总控（评分卡 -> OOS -> 组合 -> 压力测试 -> 相关性 -> 实时 L2 预检 -> 双门禁调仓 -> 六维简报）
cargo run -p hl-okx-arb --locked -- global-cycle \
  --archive-file /tmp/basis-60d/global_basis_matrix.json \
  --capital-usd 100000 --max-long-venue-pct 35 --max-short-venue-pct 25 \
  --min-persistence-pct 75 --min-entry-basis-bps 0.0 \
  --min-live-apr-pct 2.0 --min-live-exec-spread-bps -3.0 \
  --reports-dir /tmp/global-cycle
```

---

## 交易所覆盖矩阵

| 类别 | 交易所列表 | 实时报价与 L2 | 历史资金费 (35) | 历史基差 MTM (32) |
| --- | --- | :---: | :---: | :---: |
| **法币 USD 加密现货** | `coinbase_spot`, `bitfinex_spot`, `cryptocom_spot`, `kraken_spot` | 支持 | 支持 (4，零资金费) | 支持 (3：`coinbase`、`bitfinex`、`cryptocom`；Kraken OHLC 限 ~30 天) |
| **离岸 USDT 加密现货** | `mexc_spot` (5 bps), `binance_spot`, `okx_spot`, `bybit_spot`, `gate_spot`, `bitget_spot`, `kucoin_spot`, `bingx_spot`, `htx_spot` | 支持 | 支持 (9，零资金费) | 支持 (9，HTX Spot 限 ≤83 天) |
| **CEX 永续** | `binance_perp`, `okx_perp`, `bybit_perp`, `bitget_perp`, `gate_perp`, `htx_perp`, `cryptocom_perp`, `woo_perp`, `kraken_perp`, `kucoin_perp`, `mexc_perp`, `bingx_perp`, `deribit_perp` | 支持 | 支持 (13) | 支持 (12，Deribit 仅资金费) |
| **CEX 永续（实时发现）** | `bitfinex_perp`, `whitebit_perp`, `weex_perp` | 支持 | — | — |
| **链上永续 DEX** | `hl_perp`, `lighter`, `extended_perp`, `dydx_perp`, `backpack_perp`, `aster` | 支持 | 支持 (6) | 支持 (6) |
| **链上永续 DEX（实时发现）** | `paradex` | 支持 | — | — |
| **RWA / 代币化美股** | `ondo_spot`, `ondo_perp`, `hl_hip3_xyz`, `ostium` | 支持 | 支持 (3：`ondo_spot`, `ondo_perp`, `hl_hip3_xyz`) | 支持 (2：`ondo_spot`, `hl_hip3_xyz`) |

---

## 核心 CLI 命令速查

### 全球套利引擎（`cargo run -p hl-okx-arb --locked -- <命令>`）

| 命令 | 模式 | 功能说明 |
| --- | :---: | --- |
| `global-doctor` | 离线 | 6 项离线架构自检，覆盖结算币种与现货禁止做空约束 |
| `global-venues` | 离线 / 实时 | 输出 40 所能力清单；可选 `--probe-rtt` 并发测速 |
| `global-scan` | 实时 | 全网跨所价差发现与顶部候选 L2 盘口深度核验 |
| `global-watch` / `global-watch-report` | 实时 / 离线 | 持续录制实时 L2 机会持续性 JSONL 并离线汇总 |
| `global-shadow` | 离线 | 确定性 L2 影子组合回放（分边上限 + 粘性回撤熔断） |
| `global-carry` / `global-carry-matrix` / `global-portfolio` | 实时 / 离线 | 历史已结算资金费回测、矩阵排序与分边上限组合配置 |
| `global-basis-carry` / `global-basis-matrix` / `global-basis-portfolio` | 实时 / 离线 | 小时级价格基差 MTM + 已结算资金费联合回测与组合配置 |
| `global-walk-forward` | 离线 | 零前视滚动训练/测试样本外检验（含 `--carry-over` 换手费） |
| `global-scorecard` | 离线 | 四维 Tier A / B / C 机构级综合质量评分 |
| `global-preflight` | 实时 | 按目标仓位精确金额执行实时 L2 盘口交易前预检 |
| `global-rebalance` | 离线 | 「先减仓后开仓」只读调仓规划器，内置实时 APR、回本与 L2 入场基差门禁 |
| `global-stress` | 离线 | 机构级组合压力测试（资金费腰斩/反转、50–200 bps 基差爆仓、50–200 bps 跨计价稳定币脱锚、2–3× 成本、单所违约与 1h/24h/168h 尾部） |
| `global-correlation` | 离线 | 同步小时 MTM 收益相关性矩阵、`N_eff` 有效独立押注数与高相关冗余告警 |
| `global-regime` | 离线 | 已结算资金费 AR(1) 半衰期、符号翻转率、回本安全比与 Structural/Persistent/Spiky 状态诊断 |
| `global-desk-brief` | 离线 | 离线汇总评分卡、OOS、压力测试、相关性、实时预检与调仓计划为六维交易台简报 |
| `global-alerts` | 离线 | 面向自动化监控与 CI 的阈值告警评估器（`ok`/`warn`/`critical`，支持 `--fail-on-critical` 非零退出码） |
| `global-paper` / `global-paper-report` | 实时 / 离线 | 7×24 全球多所只读纸面交易守护进程（PID 锁、原子断点续跑、双向 L2 VWAP、8% 粘性硬熔断、逐字节 `--replay-snapshots` 回放）与离线诊断简报 |
| `global-cycle` | 实时 / 离线 | 一键执行全套 9 阶段机构交易台闭环（19 份文件），支持 `--offline-preflight` 逐字节重放 |

### 经典 Hyperliquid × OKX 纸面与回放套件（`./paper/run.sh <命令>`）

| 命令 | 功能说明 |
| --- | --- |
| `doctor` / `config-check` / `accept` / `stress-l2` | 五项离线体检、配置校验、确定性纸面验收与六项 L2 极端压测 |
| `paper` / `paper-report` | 经 24 小时真实墙钟验证的锁定 HL × OKX 纸面回路与逐小时诊断报告 |
| `snapshots-inspect` / `snapshots-pack` / `replay-l2` | 离线 L2 录制帧巡检、打包裁剪与多策略/门槛网格回放 |
| `backtest-*` / `backtest-compare` / `archive-inspect` | 基于冻结历史归档（`backtest/data/`）的多策略对照回测 |

详细参数、锁定门槛口径与设计文档请参阅 [docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md)、[STRATEGY.md](STRATEGY.md) 与 [PLAN.md](PLAN.md)。

---

## 安全红线

- **只读公开接口**：绝不读取、打印或存储任何 API 密钥；绝不下真钱单。
- **全所硬编码黑名单**：在所有 40 家交易所适配器中硬编码拒绝 `SKHYNIX` / `SKHX` / `SKHY` 及其包装别名（`CSOP*2L/2S`、`NCSK*2USD`、`*STOCK`）。
- **绝不伪造历史数据**：缺乏干净固定周期结算历史的场所不会被强行估算，只纳入经核验的真实结算源。
- **Fail-Closed 风控门禁**：陈旧盘口、重复配对键、缺失实时资金费或触发 `8%` 硬熔断（无程序自动复位）时一律安全拦截。
- **冻结基线保护**：`backtest/data/`、`paper/reports/`、`research/*.json` 与 `paper/config.yaml` 严禁覆盖。

Meridian 的场所范围冻结在 **42 个**，离线测试 **333 项通过**。`--max-quote-mismatch-pct` 按总资本限制跨报价币种敞口，`--min-regime` 按资金费率状态筛选。
