//! Strategy registry. Names are stable. `hl_okx_basis` stays the default.
//! Creating a strategy always runs the shared-cap check first.

use anyhow::{bail, Result};
use serde_json::Value;

use crate::config::Config;
use crate::plugins::{
    ConfirmedHlOkxBasis, CrossVenueBasis, CrossVenueFunding, FundingCarry, Grid, HlOkxBasis,
    MaTrend, OkxPerpVsExpiry, OverlapCarryScreen, PatientFundingCarry,
};
use crate::types::{Intent, StrategyContext};

pub const DEFAULT_STRATEGY: &str = "hl_okx_basis";

pub struct StrategyInfo {
    pub name: &'static str,
    pub summary: &'static str,
    pub directional: bool,
    pub default: bool,
}

pub trait Strategy {
    fn name(&self) -> &'static str;
    fn summary(&self) -> &'static str;
    fn directional(&self) -> bool {
        false
    }
    fn on_start(&mut self, ctx: &StrategyContext);
    fn on_bar(&mut self, ctx: &StrategyContext) -> Vec<Intent>;
    fn on_stop(&mut self, ctx: &StrategyContext) -> Vec<Intent>;
    fn hold_ms(&self) -> Option<i64> {
        None
    }
    fn diagnostics(&self) -> Option<Value> {
        None
    }
}

pub fn known_names() -> [&'static str; 10] {
    [
        "confirmed_hl_okx_basis",
        "cross_venue_basis",
        "cross_venue_funding",
        "funding_carry",
        "grid",
        "hl_okx_basis",
        "ma_trend",
        "okx_perp_vs_expiry",
        "overlap_carry_screen",
        "patient_funding_carry",
    ]
}

pub fn list_strategies() -> Vec<StrategyInfo> {
    known_names()
        .into_iter()
        .map(|name| {
            let (summary, directional) = match name {
                "hl_okx_basis" => (HlOkxBasis::SUMMARY, false),
                "funding_carry" => (FundingCarry::SUMMARY, false),
                "patient_funding_carry" => (PatientFundingCarry::SUMMARY, false),
                "overlap_carry_screen" => (OverlapCarryScreen::SUMMARY, false),
                "okx_perp_vs_expiry" => (OkxPerpVsExpiry::SUMMARY, false),
                "grid" => (Grid::SUMMARY, true),
                "ma_trend" => (MaTrend::SUMMARY, true),
                "confirmed_hl_okx_basis" => (ConfirmedHlOkxBasis::SUMMARY, false),
                "cross_venue_basis" => (CrossVenueBasis::SUMMARY, false),
                "cross_venue_funding" => (CrossVenueFunding::SUMMARY, false),
                _ => ("", false),
            };
            StrategyInfo {
                name,
                summary,
                directional,
                default: name == DEFAULT_STRATEGY,
            }
        })
        .collect()
}

pub fn resolve_strategy_name(cfg: &Config, override_name: Option<&str>) -> Result<String> {
    let name = override_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.strategy.trim());
    let name = if name.is_empty() {
        DEFAULT_STRATEGY
    } else {
        name
    };
    if !known_names().contains(&name) {
        bail!(
            "unknown strategy {name:?}; known: {}",
            known_names().join(", ")
        );
    }
    Ok(name.to_string())
}

pub fn create_strategy(name: &str, cfg: &Config) -> Result<Box<dyn Strategy>> {
    crate::risk::assert_shared_caps(cfg)?;
    let resolved = resolve_strategy_name(cfg, Some(name))?;
    let boxed: Box<dyn Strategy> = match resolved.as_str() {
        "hl_okx_basis" => Box::new(HlOkxBasis::new(cfg)?),
        "confirmed_hl_okx_basis" => Box::new(ConfirmedHlOkxBasis::new(cfg)?),
        "funding_carry" => Box::new(FundingCarry::new(cfg)?),
        "patient_funding_carry" => Box::new(PatientFundingCarry::new(cfg)?),
        "overlap_carry_screen" => Box::new(OverlapCarryScreen::new(cfg)),
        "grid" => Box::new(Grid::new(cfg)?),
        "ma_trend" => Box::new(MaTrend::new(cfg)?),
        "okx_perp_vs_expiry" => Box::new(OkxPerpVsExpiry::new(cfg)),
        "cross_venue_basis" => Box::new(CrossVenueBasis::new(cfg)?),
        "cross_venue_funding" => Box::new(CrossVenueFunding::new(cfg)?),
        other => bail!("unknown strategy {other}"),
    };
    Ok(boxed)
}
