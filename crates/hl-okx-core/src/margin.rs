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
    if notional <= 0.0 {
        return (true, 0.0, 0.0);
    }
    let required = (1.0 / leverage) + multiple * mmr;
    let actual = equity / notional;
    (actual + 1e-15 >= required, actual, required)
}
