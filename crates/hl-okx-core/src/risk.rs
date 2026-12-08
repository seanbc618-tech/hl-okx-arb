//! Shared risk caps and circuit breakers.
//!
//! A strategy parameter may be tighter. It may not be looser. There is no
//! automatic hard-circuit reset. `patient_funding_carry` may use a 30-day
//! review clock; that exception does not raise leverage or the circuits.

use anyhow::{bail, Result};
use serde_json::Value;

use crate::config::{param_f64, Config};
use crate::types::Intent;
use crate::universe::is_banned_from_cfg;

pub const LOCKED_LEVERAGE_CAP: f64 = 3.0;
pub const LOCKED_SOFT_PCT: f64 = 5.0;
pub const LOCKED_HARD_PCT: f64 = 8.0;
pub const LOCKED_DAILY_PCT: f64 = 4.0;
pub const LOCKED_SINGLE_TRADE_PCT: f64 = 0.8;
pub const LOCKED_MAX_HOLD_H: f64 = 24.0;
pub const LOCKED_HARD_HOLD_H: f64 = 48.0;

const FORBIDDEN: &[&str] = &[
    "use_maker",
    "maker_fee_bps",
    "maker_bps",
    "disable_circuit",
    "disable_risk",
    "ignore_caps",
    "bypass_risk",
];

fn too_high(value: f64, limit: f64) -> bool {
    value > limit + 1e-9
}

pub fn assert_shared_caps(cfg: &Config) -> Result<()> {
    if too_high(cfg.leverage_cap, LOCKED_LEVERAGE_CAP) {
        bail!("leverage_cap cannot exceed 3");
    }
    if too_high(cfg.leverage, cfg.leverage_cap) || too_high(cfg.leverage, LOCKED_LEVERAGE_CAP) {
        bail!("leverage exceeds the 3x hard cap");
    }
    let checks = [
        (
            "soft_drawdown_pct",
            cfg.risk.soft_drawdown_pct,
            LOCKED_SOFT_PCT,
        ),
        (
            "hard_drawdown_pct",
            cfg.risk.hard_drawdown_pct,
            LOCKED_HARD_PCT,
        ),
        ("daily_loss_pct", cfg.risk.daily_loss_pct, LOCKED_DAILY_PCT),
        (
            "single_trade_loss_pct_of_capital",
            cfg.risk.single_trade_loss_pct_of_capital,
            LOCKED_SINGLE_TRADE_PCT,
        ),
        ("max_hold_hours", cfg.risk.max_hold_hours, LOCKED_MAX_HOLD_H),
        (
            "hard_hold_hours",
            cfg.risk.hard_hold_hours,
            LOCKED_HARD_HOLD_H,
        ),
    ];
    for (key, value, limit) in checks {
        if too_high(value, limit) {
            bail!("risk.{key} cannot be loosened above {limit}");
        }
    }
    if too_high(cfg.risk.soft_drawdown_pct, cfg.risk.hard_drawdown_pct) {
        bail!("soft circuit cannot sit above the hard circuit");
    }
    let (taker, slip) = taker_leg_bps(cfg);
    for (name, params) in &cfg.strategy_params {
        if let Some(cover) = param_f64(params, "min_cover_bps") {
            if !cover.is_finite() || cover + 1e-9 < taker + slip {
                bail!("{name} min_cover_bps cannot be set below taker plus slip buffer");
            }
        }
        for bad in FORBIDDEN {
            if params.contains_key(*bad) {
                bail!("{name} cannot set {bad}");
            }
        }
        if let Some(v) = param_f64(params, "leverage") {
            if too_high(v, LOCKED_LEVERAGE_CAP) {
                bail!("{name} leverage cannot exceed 3");
            }
        }
        if let Some(v) = param_f64(params, "max_leverage") {
            if too_high(v, LOCKED_LEVERAGE_CAP) {
                bail!("{name} max_leverage cannot exceed 3");
            }
        }
        if let Some(v) = param_f64(params, "leverage_cap") {
            if too_high(v, LOCKED_LEVERAGE_CAP) {
                bail!("{name} cannot raise leverage_cap");
            }
        }
        for (key, _value, limit) in checks {
            if let Some(v) = param_f64(params, key) {
                if too_high(v, limit) {
                    bail!("{name} cannot loosen {key} above {limit}");
                }
            }
        }
        if let Some(v) = param_f64(params, "review_days") {
            if too_high(v, 30.0) {
                bail!("{name} review_days cannot exceed 30");
            }
        }
    }
    Ok(())
}

pub fn effective_leverage(
    cfg: &Config,
    params: Option<&serde_json::Map<String, Value>>,
) -> Result<f64> {
    assert_shared_caps(cfg)?;
    let mut lev = cfg.leverage;
    let cap = cfg.leverage_cap.min(LOCKED_LEVERAGE_CAP);
    if let Some(params) = params {
        if let Some(req) = param_f64(params, "max_leverage") {
            if too_high(req, cap) {
                bail!("strategy max_leverage exceeds the hard cap");
            }
            lev = lev.min(req);
        }
    }
    if too_high(lev, cap) {
        bail!("leverage exceeds the hard cap");
    }
    Ok(lev)
}

pub fn per_venue_notional(
    cfg: &Config,
    params: Option<&serde_json::Map<String, Value>>,
) -> Result<f64> {
    Ok(cfg.capital_usd / 2.0 * effective_leverage(cfg, params)?)
}

pub fn taker_leg_bps(cfg: &Config) -> (f64, f64) {
    let taker = 2.0 * (cfg.fees.okx_taker_bps + cfg.fees.hl_taker_bps);
    let slip = cfg.fees.major_slip_buffer_bps;
    (taker, slip)
}

pub fn round_trip_hurdle_bps(
    cfg: &Config,
    params: Option<&serde_json::Map<String, Value>>,
) -> Result<f64> {
    assert_shared_caps(cfg)?;
    let (taker, slip) = taker_leg_bps(cfg);
    let floor = taker + slip;
    if let Some(params) = params {
        if let Some(asked) = param_f64(params, "min_cover_bps") {
            if !asked.is_finite() || asked + 1e-9 < floor {
                bail!("min_cover_bps cannot be set below taker plus slip buffer");
            }
            return Ok(asked);
        }
    }
    Ok(floor)
}

pub fn single_trade_loss_usd(cfg: &Config) -> f64 {
    cfg.capital_usd * cfg.risk.single_trade_loss_pct_of_capital / 100.0
}

pub fn hold_cap_ms(strategy_name: &str, cfg: &Config) -> Option<i64> {
    if strategy_name == "patient_funding_carry" {
        return None;
    }
    let hard_h = cfg.risk.hard_hold_hours.min(LOCKED_HARD_HOLD_H);
    Some((hard_h * 3_600_000.0) as i64)
}

pub fn intent_is_banned(cfg: &Config, intent: &Intent) -> bool {
    is_banned_from_cfg(&intent.symbol, cfg) || is_banned_from_cfg(&intent.reason, cfg)
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RiskState {
    pub peak_equity: f64,
    pub day_start_equity: f64,
    pub day_key: String,
    pub soft_circuit: bool,
    pub hard_circuit: bool,
    pub hard_reason: String,
    pub soft_reason: String,
    #[serde(skip)]
    capital_usd: f64,
    #[serde(skip)]
    soft_pct: f64,
    #[serde(skip)]
    hard_pct: f64,
    #[serde(skip)]
    daily_pct: f64,
}

impl RiskState {
    pub fn new(cfg: &Config) -> Self {
        Self {
            peak_equity: cfg.capital_usd,
            day_start_equity: cfg.capital_usd,
            day_key: String::new(),
            soft_circuit: false,
            hard_circuit: false,
            hard_reason: String::new(),
            soft_reason: String::new(),
            capital_usd: cfg.capital_usd,
            soft_pct: cfg.risk.soft_drawdown_pct / 100.0,
            hard_pct: cfg.risk.hard_drawdown_pct / 100.0,
            daily_pct: cfg.risk.daily_loss_pct / 100.0,
        }
    }

    pub(crate) fn configure(&mut self, cfg: &Config) {
        let current = Self::new(cfg);
        self.capital_usd = current.capital_usd;
        self.soft_pct = current.soft_pct;
        self.hard_pct = current.hard_pct;
        self.daily_pct = current.daily_pct;
    }

    pub fn roll_day(&mut self, day_key: &str, equity: f64) {
        if day_key != self.day_key {
            self.day_key = day_key.to_string();
            self.day_start_equity = equity;
        }
    }

    pub fn observe_equity(&mut self, equity: f64) -> Vec<String> {
        let mut events = Vec::new();
        if equity > self.peak_equity {
            self.peak_equity = equity;
        }
        let dd = if self.peak_equity > 0.0 {
            (self.peak_equity - equity) / self.peak_equity
        } else {
            0.0
        };
        if !self.soft_circuit && dd >= self.soft_pct {
            self.soft_circuit = true;
            self.soft_reason = format!(
                "drawdown {:.3}% >= {:.1}%",
                dd * 100.0,
                self.soft_pct * 100.0
            );
            events.push("soft_circuit".into());
        }
        if !self.hard_circuit && dd >= self.hard_pct {
            self.hard_circuit = true;
            self.hard_reason = format!(
                "drawdown {:.3}% >= {:.1}%",
                dd * 100.0,
                self.hard_pct * 100.0
            );
            events.push("hard_circuit_drawdown".into());
        }
        let day_loss = if self.capital_usd != 0.0 {
            (self.day_start_equity - equity) / self.capital_usd
        } else {
            0.0
        };
        if !self.hard_circuit && day_loss >= self.daily_pct {
            self.hard_circuit = true;
            self.hard_reason = format!(
                "daily loss {:.3}% >= {:.1}%",
                day_loss * 100.0,
                self.daily_pct * 100.0
            );
            events.push("hard_circuit_daily_loss".into());
        }
        events
    }

    pub fn can_open(&self) -> (bool, &'static str) {
        if self.hard_circuit {
            (false, "hard_circuit")
        } else if self.soft_circuit {
            (false, "soft_circuit")
        } else {
            (true, "ok")
        }
    }

    pub fn reset_soft_after_review(&mut self, confirm: bool) -> Result<()> {
        if !confirm {
            bail!("soft circuit reset refused: confirm flag is false");
        }
        if self.hard_circuit {
            bail!("hard circuit is set; soft reset is not allowed");
        }
        self.soft_circuit = false;
        self.soft_reason = "cleared_after_explicit_review".into();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn all_locked_caps_and_forbidden_parameters() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        assert_shared_caps(&cfg)?;
        for key in FORBIDDEN {
            let mut tuned = cfg.clone();
            tuned
                .params_mut("funding_carry")
                .insert((*key).into(), json!(false));
            assert!(assert_shared_caps(&tuned).is_err(), "{key}");
        }
        for (key, value) in [
            ("leverage", 3.01),
            ("max_leverage", 3.01),
            ("leverage_cap", 3.01),
            ("soft_drawdown_pct", 5.01),
            ("hard_drawdown_pct", 8.01),
            ("daily_loss_pct", 4.01),
            ("single_trade_loss_pct_of_capital", 0.81),
            ("max_hold_hours", 24.01),
            ("hard_hold_hours", 48.01),
            ("min_cover_bps", 26.99),
        ] {
            let mut tuned = cfg.clone();
            tuned
                .params_mut("funding_carry")
                .insert(key.into(), json!(value));
            assert!(assert_shared_caps(&tuned).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn circuits_trigger_at_boundary_and_remain_sticky() -> Result<()> {
        let cfg = crate::config::load_config(None)?;
        let mut risk = RiskState::new(&cfg);
        risk.roll_day("day1", 9500.);
        assert!(risk.observe_equity(9500.01).is_empty());
        assert_eq!(risk.observe_equity(9500.), ["soft_circuit"]);
        assert!(risk.reset_soft_after_review(false).is_err());
        risk.reset_soft_after_review(true)?;
        assert!(!risk.soft_circuit);
        assert_eq!(
            risk.observe_equity(9200.),
            ["soft_circuit", "hard_circuit_drawdown"]
        );
        risk.roll_day("day2", 10000.);
        assert_eq!(risk.day_start_equity, 10000.);
        assert!(risk.soft_circuit && risk.hard_circuit);
        assert!(risk.reset_soft_after_review(true).is_err());
        let mut daily = RiskState::new(&cfg);
        daily.roll_day("day1", 10000.);
        assert!(daily.observe_equity(9600.01).is_empty());
        assert_eq!(daily.observe_equity(9600.), ["hard_circuit_daily_loss"]);
        Ok(())
    }
}
