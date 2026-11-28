# 公共 API 往返延迟

- 本轮实测时间：2026-11-28 03:28:15 北京时间 UTC+8 / 2026-11-27 11:28:15 太平洋时间 PST
- 说明：RTT to public APIs. One-leg timeouts remain 2s send / 3s fill and were not changed. Quote freshness is a separate ~5s network allowance, not a looser entry threshold. This host's path to HL REST itself is typically ~1.6–2s, including light endpoints.

## 本轮执行器实测（各 5 次）

### okx_ticker_btc
- URL: `https://www.okx.com/api/v5/market/ticker?instId=BTC-USDT-SWAP`
- 成功次数: 5; 错误: 0
- min/median/max ms: 203.26428599946667 / 272.50487099809106 / 320.89915800315794

### okx_books_btc
- URL: `https://www.okx.com/api/v5/market/books?instId=BTC-USDT-SWAP&sz=25`
- 成功次数: 5; 错误: 0
- min/median/max ms: 226.24157199606998 / 247.4553990032291 / 251.04704800469335

### hl_l2Book_btc
- URL: `https://api.hyperliquid.xyz/info`
- 成功次数: 5; 错误: 0
- min/median/max ms: 1386.975118999544 / 1767.977103998419 / 1949.1327249997994

### hl_allMids
- URL: `https://api.hyperliquid.xyz/info`
- 成功次数: 5; 错误: 0
- min/median/max ms: 1378.0556279962184 / 1714.9264060062706 / 1986.1732220015256

### hl_meta
- URL: `https://api.hyperliquid.xyz/info`
- 成功次数: 5; 错误: 0
- min/median/max ms: 1280.1105510006892 / 1864.7997709995252 / 2417.905561000225

### hl_metaAndAssetCtxs
- URL: `https://api.hyperliquid.xyz/info`
- 成功次数: 5; 错误: 0
- min/median/max ms: 1610.5673199999728 / 1761.4104109961772 / 2220.718324002519

## 附录：主BOT 同机测量（不是本轮执行器实测）

- 时间：2026-11-28 03:17 北京时间 UTC+8 / 2026-11-27 11:17 太平洋时间 PST
- 来源：主BOT 从同一台电脑测到，各 5 次。下列数字由其复审消息提供，此处只附录，不冒充为本轮现测。

| 端点 | min / 中位 / max（ms） |
| --- | --- |
| OKX ticker | 196.5 / 202.0 / 209.1 |
| OKX books | 215.1 / 251.3 / 252.5 |
| HL l2Book BTC | 1210.9 / 1797.9 / 3528.9 |
| HL allMids | 1811.0 / 1941.8 / 2135.2 |
| HL meta | 1586.6 / 1812.5 / 2209.5 |
| HL metaAndAssetCtxs | 1581.8 / 1849.7 / 2138.2 |

## 结论

不只是 `metaAndAssetCtxs` 这类重端点慢。这条网络到 HL REST 本身（含 `l2Book`、`allMids`、`meta`）就大约 1.6–2 秒，偶发更长。
因此行情新鲜度窗口与一腿 2s/3s 超时必须分开：纸面把数据过期窗放到约 5 秒，是网络安排，**不是**放宽 32/40 bps 进场门槛。一腿超时仍为发送 2 秒 / 成交 3 秒。
