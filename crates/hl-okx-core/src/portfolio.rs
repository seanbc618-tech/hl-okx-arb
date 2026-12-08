//! Isolated wallets and the additive liquidation-buffer size shrink.
//! Size is reduced until both venues pass. Leverage and capital are not raised.

use anyhow::Result;
use serde_json::Value;

use crate::config::{planned_notional, symbol_spec, Config};
use crate::margin::{buffer_ok, hl_maintenance, okx_mmr_for_contracts, HlMaint};

pub struct LiqInfo {
    pub okx_ok: bool,
    pub hl_ok: bool,
    pub okx_required: f64,
    pub hl_required: f64,
    pub okx_actual: f64,
    pub hl_actual: f64,
    pub okx_mmr: f64,
    pub hl_effective_mmr: f64,
    pub hl: HlMaint,
    pub qty: f64,
}

pub struct Portfolio {
    pub okx_usdt: f64,
    pub hl_usdc: f64,
    cfg_leverage: f64,
    cfg_leverage_cap: f64,
    mmr_multiple: f64,
    specs_min_base: std::collections::BTreeMap<String, f64>,
    specs_ct: std::collections::BTreeMap<String, f64>,
}

impl Portfolio {
    pub fn new(cfg: &Config) -> Self {
        let mut specs_min_base = std::collections::BTreeMap::new();
        let mut specs_ct = std::collections::BTreeMap::new();
        for (coin, spec) in &cfg.specs {
            specs_min_base.insert(coin.clone(), spec.min_base);
            specs_ct.insert(coin.clone(), spec.okx_ct_val);
        }
        Self {
            okx_usdt: cfg.capital_usd / 2.0,
            hl_usdc: cfg.capital_usd / 2.0,
            cfg_leverage: cfg.leverage,
            cfg_leverage_cap: cfg.leverage_cap,
            mmr_multiple: cfg.risk.mmr_buffer_multiple,
            specs_min_base,
            specs_ct,
        }
    }

    pub fn round_qty(&self, coin: &str, qty: f64) -> f64 {
        let step = self.specs_min_base.get(coin).copied().unwrap_or(1e-8);
        if step <= 0.0 {
            return 0.0;
        }
        let n = (qty / step + 1e-12).floor() * step;
        (n / step).round() * step
    }

    pub fn size_from_notional(&self, coin: &str, mid: f64, notional: f64) -> f64 {
        if mid <= 0.0 {
            return 0.0;
        }
        self.round_qty(coin, notional / mid)
    }

    pub fn check_liq_buffer(
        &self,
        coin: &str,
        qty: f64,
        okx_mark: f64,
        hl_oracle: f64,
        okx_tiers: &[Value],
        hl_tiers: &[Value],
    ) -> Result<(bool, LiqInfo)> {
        if self.cfg_leverage > self.cfg_leverage_cap {
            anyhow::bail!("leverage_above_cap");
        }
        let ct = self.specs_ct.get(coin).copied().unwrap_or(0.01);
        let contracts = if ct == 0.0 { 0.0 } else { qty / ct };
        let okx = okx_mmr_for_contracts(okx_tiers, contracts)?;
        let hl = hl_maintenance(qty * hl_oracle, hl_tiers)?;
        let okx_mmr = okx.get("mmr").copied().unwrap_or(0.0);
        let okx_ntl = qty * okx_mark;
        let hl_ntl = qty * hl_oracle;
        let (okx_ok, okx_act, okx_req) = buffer_ok(
            self.okx_usdt,
            okx_ntl,
            self.cfg_leverage,
            okx_mmr,
            self.mmr_multiple,
        );
        let (hl_ok, hl_act, hl_req) = buffer_ok(
            self.hl_usdc,
            hl_ntl,
            self.cfg_leverage,
            hl.effective_mmr,
            self.mmr_multiple,
        );
        Ok((
            okx_ok && hl_ok,
            LiqInfo {
                okx_ok,
                hl_ok,
                okx_required: okx_req,
                hl_required: hl_req,
                okx_actual: okx_act,
                hl_actual: hl_act,
                okx_mmr,
                hl_effective_mmr: hl.effective_mmr,
                hl,
                qty,
            },
        ))
    }

    pub fn size_for_hedge(
        &self,
        coin: &str,
        okx_mark: f64,
        hl_oracle: f64,
        okx_tiers: &[Value],
        hl_tiers: &[Value],
        planned: f64,
    ) -> Result<(f64, LiqInfo)> {
        let px = okx_mark.max(hl_oracle);
        if px <= 0.0 {
            anyhow::bail!("bad_mark");
        }
        let mut qty = self.size_from_notional(coin, px, planned);
        let mut last = None;
        for _ in 0..12 {
            if qty <= 0.0 {
                anyhow::bail!("qty_zero");
            }
            let (ok, mut info) =
                self.check_liq_buffer(coin, qty, okx_mark, hl_oracle, okx_tiers, hl_tiers)?;
            info.qty = qty;
            if ok {
                return Ok((qty, info));
            }
            let mut shrink: f64 = 1.0;
            if !info.okx_ok && info.okx_required > 0.0 {
                let max_ntl = self.okx_usdt / info.okx_required * 0.999;
                let cur = qty * okx_mark;
                if cur > 0.0 {
                    shrink = shrink.min((max_ntl / cur).max(0.0));
                }
            }
            if !info.hl_ok && info.hl_required > 0.0 {
                let max_ntl = self.hl_usdc / info.hl_required * 0.999;
                let cur = qty * hl_oracle;
                if cur > 0.0 {
                    shrink = shrink.min((max_ntl / cur).max(0.0));
                }
            }
            if shrink >= 0.999999 {
                shrink = 0.99;
            }
            let mut nxt = self.round_qty(coin, qty * shrink);
            if nxt >= qty {
                let step = self.specs_min_base.get(coin).copied().unwrap_or(1e-8);
                nxt = self.round_qty(coin, qty - step);
            }
            if nxt <= 0.0 || nxt >= qty {
                return Ok((0.0, info));
            }
            last = Some(info);
            qty = nxt;
        }
        Ok((0.0, last.expect("loop ran")))
    }
}

pub fn default_planned(cfg: &Config) -> Result<f64> {
    let _ = symbol_spec;
    planned_notional(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paper::{acceptance::fixture, engine::Engine};

    #[test]
    fn both_hedges_mark_and_close_in_wallet_currencies() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let fx = 1.0005;
        let close = |actual: f64, expected: f64| {
            assert!((actual - expected).abs() < 1e-8, "{actual} != {expected}")
        };
        for (okx, hl, sign, direction) in [(99.5, 100., 1., "losh"), (100., 99.5, -1., "lhso")] {
            let mut engine = Engine::new(cfg.clone(), None, 60000)?;
            for ts in [60000, 70000] {
                let mut m = fixture(ts, okx, hl);
                m.get_mut("BTC").unwrap().snap.usdc_usdt_mid = Some(fx);
                engine.step(&m, ts)?;
            }
            let initial = cfg.capital_usd / 2. * (1. + fx);
            let w = &engine.state.portfolio;
            let p = &w.positions["BTC"];
            assert_eq!(p.direction, direction);
            let opening = fixture(70000, okx, hl);
            let favorable = fixture(75000, okx + sign, hl - sign);
            let adverse = fixture(75000, okx - sign, hl + sign);
            let open_mark = engine.unreal(&opening).unwrap();
            assert!(engine.unreal(&favorable).unwrap() > open_mark);
            assert!(engine.unreal(&adverse).unwrap() < open_mark);
            close(
                engine.equity(&opening).unwrap(),
                initial - w.fees + open_mark,
            );
            let mut shifted = Engine::new(
                cfg.clone(),
                Some(serde_json::from_value(serde_json::to_value(
                    &engine.state,
                )?)?),
                70000,
            )?;
            shifted.fx = 1.001;
            let s = &opening["BTC"].snap;
            let hl_close = if sign > 0. { s.hl_ask } else { s.hl_bid };
            let hl_unreal = (p.hl_entry_px - hl_close) * p.qty * sign;
            close(
                shifted.equity(&opening).unwrap() - engine.equity(&opening).unwrap(),
                (1.001 - fx) * (w.hl_usdc + hl_unreal),
            );
            let mut exit = fixture(80000, 99.75, 99.75);
            exit.get_mut("BTC").unwrap().snap.usdc_usdt_mid = Some(fx);
            engine.step(&exit, 80000)?;
            let w = &engine.state.portfolio;
            assert!(w.positions.is_empty());
            assert!(w.spread_pnl > 0.);
            close(
                engine.equity(&exit).unwrap(),
                initial + w.spread_pnl + w.funding - w.fees,
            );
        }
        Ok(())
    }
}
