//! Maintenance margin from public venue tiers. No hardcoded MMR constant.
//!
//! Liquidation buffer is additive:
//! `equity / notional >= 1/leverage + multiple * current MMR`.
//! It is not `max(1/L, multiple * MMR)`.

use anyhow::{bail, Result};
use serde_json::Value;
use std::collections::BTreeMap;

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

pub fn okx_mmr_for_contracts(
    tiers: &[Value],
    contracts: f64,
) -> Result<BTreeMap<&'static str, f64>> {
    if tiers.is_empty() {
        bail!("missing OKX position tiers; refuse to open");
    }
    let mut rows: Vec<&Value> = tiers.iter().collect();
    rows.sort_by(|a, b| {
        let am = a.get("minSz").and_then(num).unwrap_or(0.0);
        let bm = b.get("minSz").and_then(num).unwrap_or(0.0);
        am.partial_cmp(&bm).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut chosen = None;
    for r in &rows {
        let mn = r.get("minSz").and_then(num).unwrap_or(0.0);
        let mx = r.get("maxSz").and_then(num).unwrap_or(f64::INFINITY);
        if contracts + 1e-12 >= mn && contracts <= mx + 1e-12 {
            chosen = Some(*r);
            break;
        }
    }
    let chosen = chosen.unwrap_or(rows[rows.len() - 1]);
    let mmr = chosen
        .get("mmr")
        .and_then(num)
        .ok_or_else(|| anyhow::anyhow!("tier missing mmr"))?;
    let mut out = BTreeMap::new();
    out.insert("mmr", mmr);
    out.insert("imr", chosen.get("imr").and_then(num).unwrap_or(0.0));
    out.insert("tier", chosen.get("tier").and_then(num).unwrap_or(0.0));
    out.insert(
        "max_lever",
        chosen.get("maxLever").and_then(num).unwrap_or(0.0),
    );
    out.insert("min_sz", chosen.get("minSz").and_then(num).unwrap_or(0.0));
    out.insert("max_sz", chosen.get("maxSz").and_then(num).unwrap_or(0.0));
    Ok(out)
}

pub struct HlMaint {
    pub mmr: f64,
    pub maintenance_deduction: f64,
    pub maintenance_margin: f64,
    pub effective_mmr: f64,
    pub tier_index: usize,
    pub max_leverage_at_tier: i64,
}

pub fn hl_maintenance(notional: f64, tiers: &[Value]) -> Result<HlMaint> {
    if tiers.is_empty() {
        bail!("missing HL margin tiers; refuse to open");
    }
    let mut parsed = Vec::new();
    for t in tiers {
        let lb = t
            .get("lowerBound")
            .and_then(num)
            .ok_or_else(|| anyhow::anyhow!("tier missing lowerBound"))?;
        let lev = t
            .get("maxLeverage")
            .and_then(num)
            .ok_or_else(|| anyhow::anyhow!("tier missing maxLeverage"))? as i64;
        parsed.push((lb, lev));
    }
    parsed.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut idx = 0usize;
    for (i, (lb, _)) in parsed.iter().enumerate() {
        if notional + 1e-12 >= *lb {
            idx = i;
        }
    }
    let mmrs: Vec<f64> = parsed
        .iter()
        .map(|(_, l)| 1.0 / (2.0 * *l as f64))
        .collect();
    let mut ded = 0.0;
    for n in 1..=idx {
        let lb_n = parsed[n].0;
        ded += lb_n * (mmrs[n] - mmrs[n - 1]);
    }
    let mmr = mmrs[idx];
    let maint = notional * mmr - ded;
    let effective = if notional > 0.0 {
        maint / notional
    } else {
        mmr
    };
    Ok(HlMaint {
        mmr,
        maintenance_deduction: ded,
        maintenance_margin: maint,
        effective_mmr: effective,
        tier_index: idx,
        max_leverage_at_tier: parsed[idx].1,
    })
}

pub fn buffer_ok(
    equity: f64,
    notional: f64,
    leverage: f64,
    mmr: f64,
    multiple: f64,
) -> (bool, f64, f64) {
    if !notional.is_finite() || notional <= 0.0 || !equity.is_finite() {
        return (false, 0.0, 0.0);
    }
    let required = (1.0 / leverage) + multiple * mmr;
    let actual = equity / notional;
    (actual + 1e-15 >= required, actual, required)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn additive_and_tier_boundaries() -> Result<()> {
        let (ok, actual, required) = buffer_ok(560., 1000., 2., 0.02, 3.);
        assert!(ok);
        assert_eq!((actual, required), (0.56, 0.56));
        assert!(!buffer_ok(559.99, 1000., 2., 0.02, 3.).0);
        for n in [0., -1., f64::NAN, f64::INFINITY] {
            assert!(!buffer_ok(1000., n, 2., 0.02, 3.).0);
        }
        let tiers = [
            json!({"minSz":101,"maxSz":200,"mmr":"0.02"}),
            json!({"minSz":1,"maxSz":100,"mmr":"0.01"}),
        ];
        for (qty, mmr) in [
            (1., 0.01),
            (50., 0.01),
            (100., 0.01),
            (101., 0.02),
            (150., 0.02),
            (200., 0.02),
            (201., 0.02),
        ] {
            assert_eq!(okx_mmr_for_contracts(&tiers, qty)?["mmr"], mmr);
        }
        assert!(okx_mmr_for_contracts(&[], 1.).is_err());
        let tiers = [
            json!({"lowerBound":0,"maxLeverage":50}),
            json!({"lowerBound":1000,"maxLeverage":25}),
        ];
        let at = hl_maintenance(1000., &tiers)?;
        let above = hl_maintenance(1500., &tiers)?;
        assert_eq!(
            (
                at.maintenance_margin,
                above.maintenance_deduction,
                above.maintenance_margin
            ),
            (10., 10., 20.)
        );
        Ok(())
    }

    #[test]
    fn combined_open_hedges_respect_three_times_cap() -> Result<()> {
        use crate::paper::{acceptance::fixture, engine::Engine};
        let mut cfg = crate::config::load_config(None)?;
        cfg.leverage = 3.;
        let mut engine = Engine::new(cfg, None, 60000)?;
        for ts in [60000, 70000] {
            let mut markets = fixture(ts, 99.5, 100.);
            let mut eth = fixture(ts, 99.5, 100.).remove("BTC").unwrap();
            eth.snap.coin = "ETH".into();
            markets.insert("ETH".into(), eth);
            engine.step(&markets, ts)?;
        }
        let w = &engine.state.portfolio;
        assert_eq!(w.positions.len(), 2);
        assert!(
            w.positions
                .values()
                .map(|p| p.qty * p.okx_entry_px)
                .sum::<f64>()
                / w.okx_usdt
                <= 3.
        );
        assert!(
            w.positions
                .values()
                .map(|p| p.qty * p.hl_entry_px)
                .sum::<f64>()
                / w.hl_usdc
                <= 3.
        );
        Ok(())
    }
}
