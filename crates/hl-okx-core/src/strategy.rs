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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_config;

    #[test]
    fn registry_metadata_and_factory_cover_all_strategies() -> Result<()> {
        let cfg = load_config(None)?;
        let names = known_names();
        assert_eq!(names.len(), 10);
        assert!(names.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(names.contains(&DEFAULT_STRATEGY));
        let list = list_strategies();
        assert_eq!(list.iter().map(|info| info.name).collect::<Vec<_>>(), names);
        let defaults: Vec<_> = list
            .iter()
            .filter(|info| info.default)
            .map(|info| info.name)
            .collect();
        assert_eq!(defaults, ["hl_okx_basis"]);
        let mut excessive_leverage = cfg.clone();
        excessive_leverage.leverage = 3.5;
        let mut loosened_risk = cfg.clone();
        loosened_risk.risk.hard_drawdown_pct = 9.0;
        for info in list {
            assert!(!info.summary.trim().is_empty());
            assert_eq!(info.directional, matches!(info.name, "grid" | "ma_trend"));
            let strategy = create_strategy(info.name, &cfg)?;
            assert_eq!(strategy.name(), info.name);
            assert_eq!(strategy.directional(), info.directional);
            for (invalid, diagnostic) in [
                (&excessive_leverage, "hard cap"),
                (&loosened_risk, "hard_drawdown_pct"),
            ] {
                let error = create_strategy(info.name, invalid)
                    .err()
                    .expect("shared cap refusal");
                assert!(
                    error.to_string().contains(diagnostic),
                    "{}: {error}",
                    info.name
                );
            }
        }
        Ok(())
    }

    #[test]
    fn resolution_trims_defaults_and_lists_known_names() -> Result<()> {
        let mut cfg = load_config(None)?;
        cfg.strategy = " grid ".into();
        assert_eq!(
            resolve_strategy_name(&cfg, Some("  funding_carry  "))?,
            "funding_carry"
        );
        for blank in [None, Some(""), Some("   ")] {
            assert_eq!(resolve_strategy_name(&cfg, blank)?, "grid");
        }
        cfg.strategy.clear();
        assert_eq!(resolve_strategy_name(&cfg, Some(" "))?, DEFAULT_STRATEGY);
        let error = resolve_strategy_name(&cfg, Some("bogus"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown strategy \"bogus\""));
        assert!(error.contains(&known_names().join(", ")));
        Ok(())
    }
}
