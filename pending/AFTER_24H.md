# 24 小时纸面结束后再做的改动

Rust 入口已实现每轮开始和结束事件、抓取与整轮耗时、10 秒并发等待上限。参见 [Rust 运行说明](../README.md#rust-主入口)。下文保留原 Python 运行交接记录，原机 24 小时运行仍需由原机日志确认。

**现在不要应用这些改动。** 它们涉及活进程会 import 的模块或会读的配置（`paper/cli.py`、`paper/engine/*`、`paper/data/httputil.py`、`paper/config.yaml` 等）。等 PID 1431372 这一轮确认退出、日志与 RTT 已归档之后再改。

归档建议：复制 `paper/logs/`、`paper/state/`、`paper/reports/api_rtt.*` 到例如 `paper/reports/run_24h_20261128/`（新目录，不要覆盖正在写的文件——那是结束后的事）。按 `paper_start` 到 `paper_stop`（若缺失则记录实际退出证据）核对窗口与心跳空档。

下面两项是结束后的第一优先，按复审要求列在这里：**本轮故意没有实现** 轮询耗时记录和 `as_completed` 等待硬上限。

---

## 1. 记录每一轮 poll 的耗时（结束后第一优先之一）

现状：`paper/cli.py` 的 `cmd_paper` 在 `poll_live` 返回后 `sleep(interval)`；成功轮次写 `heartbeat`，空快照写 `poll_empty`，异常写 `poll_failed`。没有统一的「本轮墙钟 / 单调时钟耗时」事件，也没有把「拉取 / 元数据刷新 / 引擎 / 落盘 / 睡眠」拆开。

计划：

- 用单调时钟测量整轮 `poll_live`，在成功、部分成功、空快照、异常路径都记下耗时与结果。
- 分开记录：HL meta 刷新、OKX 档位刷新、并发请求等待、`step_snapshots`、落盘。记录失败或超时的端点、缺失币种、有效快照数。
- 轮次开始也写一条事件，以便识别「只有开始、没有结束」的卡住轮次。
- 对照相邻心跳，验证正常轮次间隔 ≈ 轮询耗时 + 配置睡眠。

涉及文件（结束后再改）：`paper/cli.py`、`paper/engine/runner.py`、可能 `paper/engine/snapshots.py`。

**硬上限或耗时日志都解释不了宿主机 balloon / VM fork。** 本轮只读日志已经出现多段 10–33 分钟级心跳空档（例如 2026-11-28 09:43:56 → 10:17:10 北京时间，约 1994 秒）。那种空档需要对照同一时间窗的宿主机 / 来宾机指标（内存、调度、是否 fork）。重启纸面进程解不了宿主机卡住。

---

## 2. 给并发拉取的 as_completed 加等待硬上限（结束后第一优先之二）

现状：`paper/engine/snapshots.py` 里 `as_completed(jobs)` 没有超时；`with ThreadPoolExecutor` 退出时默认等工作线程结束。`httputil.request_json` 默认 `urlopen(..., timeout=15)` 只是单请求层超时。meta / 档位刷新在并发批次之前串行发生，也不在批次截止之内。本轮已出现少量 SSL/读超时（`snapshot_failed`：OKX ticker/mark/index、HL l2Book）。

计划：

- 用单调时钟给整轮设预算，刷新与并发等待使用剩余时间。`as_completed(..., timeout=...)` 到期后记录尚未收回的端点，只使用按时到达且通过 5 秒新鲜度检查的行情；缺关键盘口的币种跳过并记原因。
- 注意：`Future.cancel()` 取消不了已在跑的阻塞 I/O；`with ThreadPoolExecutor` 退出仍可能被卡住的线程拖住。若要避免跨轮迟到结果或线程积压，需要有界回收/隔离设计，并验证进程退出路径。
- 回归：行情新鲜度仍为 5 秒，一腿发送/成交仍为 2s/3s，32/40 bps 门槛不变。用受控的慢请求、部分失败验证「预算到了就返回、下一轮还能继续、迟到数据不能开仓」。

涉及文件（结束后再改）：`paper/engine/snapshots.py`、`paper/data/httputil.py`。

同样：这个硬上限 **不能** 解释宿主机级卡住或 VM fork。

---

## 3. 确认窗口与轮询节奏错配

现状：`confirm_min_gap_ms=3000`、`confirm_max_gap_ms=15000`，需要两次同向达标快照。默认纸面是 poll 结束后再睡 15 秒，启动样本心跳约 17 秒，已经大于 15 秒上限，确认会被 `confirm_reset`。本轮平均心跳间隔更被宿主机空档拉长到约 53 秒。

`step_snapshots` 只把进场候选推进确认缓冲；中间的 `flat` / `reject` / 缺快照会清空或中断确认（`enter_*` 以外会清空缓冲）。即使出现 32 bps 边，按当前节奏也很难完成确认。

结束后：在 **不放宽 32/40 bps 门槛** 的前提下，由主BOT 审阅后二选一或组合：略微提高 `confirm_max_gap_ms`（例如与「interval + 典型拉取耗时」匹配），或缩短 `interval-seconds`。改 `paper/config.yaml` 或启动参数即可，但仍须等活进程退出再改配置文件。

---

## 4. 缺行情时的硬熔断平仓与盯市

现状：硬熔断路径只在 **新触发** 时，对 **本轮有快照的** 持仓发起平仓。之后如果标志已经是 hard，不会每轮重试。没有快照的币无法在当轮标记未实现或平仓。资金费也依赖当轮快照。

结束后：补上「硬熔断已举起、但上次没平掉」的重试与日志（待平列表、失败原因、恢复后的结果）。明确持仓跨越缺行情轮次时，未实现是跳过还是用上一次标记（不得发明价格）。

涉及：`paper/engine/runner.py`。

---

## 5. 入场资金费是否「会持有跨过结算点」

`committed_funding_8h_bps` 的文档写了 caller 应判断是否持有穿过 `fundingTime`，实现却总是把当期 OKX 费率 + 1 小时 HL 费率加进边际。也没有在 OKX 因 cap/floor 加密结算频率时单独禁开。

结束后：按 PLAN 补齐「只有计划持仓跨过该时点才计入该笔资金费」的判断，并核对结算间隔字段。不要用外推多期资金费来降低 32 bps 门槛。

涉及：`paper/engine/signals.py`。

---

## 6. 次级品种 XRP / DOGE / SUI（仅当主BOT 要求启用）

规格中的次级观察池尚未写入 `specs`，且 `secondaries: []`。启用需要在配置中补合约规格、深度规则（更严）并走 40 bps 门槛，补单测。不得为了多成交把门槛降到 32 或改用 maker。等 24h 结束且有明确需求再改 `paper/config.yaml`。

---

## 7. 正常结束 / 手动停止时的持仓处理

现状：循环到期只写 `paper_stop`，没有自动清仓。手动 `kill` 也可能没有 `paper_stop`。结束后是否要在停机路径上「若有仓则按可执行价平掉并落盘」，请主BOT 决定后再改 `paper/cli.py` / `runner.py`。
