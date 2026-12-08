//! Pure cross-venue comparability and carry diagnostics.

use super::{scoring::Opportunity, AssetClass};
use serde::Serialize;

pub const DEFAULT_MAX_INDEX_DIVERGE_BPS: f64 = 50.0;

#[derive(Debug, Serialize)]
pub struct RiskAssessment {
    pub index_divergence_bps: Option<f64>,
    pub warnings: Vec<String>,
    pub has_comparability_hazard: bool,
}

/// Hours of positive funding carry needed to offset the fee-adjusted spread deficit.
pub fn fee_breakeven_hours(
    net_spread_bps: Option<f64>,
    funding_edge_per_hour_bps: Option<f64>,
) -> Option<f64> {
    let net = net_spread_bps.filter(|v| v.is_finite())?;
    let funding = funding_edge_per_hour_bps.filter(|v| v.is_finite() && *v > 0.0)?;
    let hours = if net >= 0.0 { 0.0 } else { -net / funding };
    hours.is_finite().then_some(hours)
}

/// Compare raw reference prices for matching quote currencies or USD/stablecoin crosses.
/// This comparison does not apply an FX conversion.
pub fn assess_opportunity(opportunity: &Opportunity, max_index_diverge_bps: f64) -> RiskAssessment {
    let long = &opportunity.long_leg;
    let short = &opportunity.short_leg;
    let usd_like = |currency: &str| {
        ["USD", "USDC", "USDT"]
            .iter()
            .any(|unit| currency.eq_ignore_ascii_case(unit))
    };
    let comparable_units = long
        .quote_currency
        .eq_ignore_ascii_case(&short.quote_currency)
        || (usd_like(&long.quote_currency) && usd_like(&short.quote_currency));
    let index_divergence_bps = long
        .index_price
        .zip(short.index_price)
        .filter(|&(a, b)| comparable_units && a.is_finite() && b.is_finite() && a > 0.0 && b > 0.0)
        .map(|(a, b)| (a - b).abs() / (a / 2.0 + b / 2.0) * 10_000.0)
        .filter(|v| v.is_finite());
    let diverged = index_divergence_bps.is_some_and(|d| d > max_index_diverge_bps);
    let pre_ipo = opportunity.asset_class == AssetClass::PreIpo;
    let commodity = opportunity.asset_class == AssetClass::Commodity;
    // One entry per condition, in lexical order.
    let warnings = [
        ("commodity_roll_risk", commodity),
        ("index_oracle_diverged", diverged),
        ("pre_ipo_contract", pre_ipo),
        (
            "quote_currency_mismatch",
            opportunity.quote_currency_mismatch,
        ),
        ("rwa_market_hours", opportunity.market_hours_warning),
    ]
    .into_iter()
    .filter(|(_, active)| *active)
    .map(|(code, _)| code.to_owned())
    .collect();
    RiskAssessment {
        index_divergence_bps,
        warnings,
        has_comparability_hazard: diverged || pre_ipo || commodity,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::load_config,
        global::{
            is_rwa_class,
            model::GlobalScanConfig,
            scoring::tests::{quote, score},
            GlobalVenueId::*,
        },
    };
    use anyhow::{Context, Result};

    #[test]
    fn reference_index_units_and_threshold_are_explicit() -> Result<()> {
        let cfg = load_config(None)?;
        let mut spot = quote(OndoSpot, "NVDA", 100., 0., 1., Some(6.));
        let mut perp = quote(HlHip3, "NVDA", 101., 0.0001, 1., Some(4.5));
        spot.index_price = Some(100.);
        perp.index_price = Some(102.);
        let mut o = score(&cfg, vec![spot, perp], &GlobalScanConfig::default(), 0)
            .cash_and_carry_opportunities
            .pop()
            .context("missing opportunity")?;
        let exact = 2. / 101. * 10_000.;
        let boundary = assess_opportunity(&o, exact);
        assert_eq!(boundary.index_divergence_bps, Some(exact));
        assert_eq!(boundary.warnings, ["quote_currency_mismatch"]);
        assert!(!boundary.has_comparability_hazard);
        let exceeded = assess_opportunity(&o, exact - 0.01);
        assert_eq!(
            exceeded.warnings,
            ["index_oracle_diverged", "quote_currency_mismatch"]
        );
        assert!(exceeded.has_comparability_hazard);
        o.short_leg.quote_currency = "EUR".into();
        assert_eq!(assess_opportunity(&o, 0.).index_divergence_bps, None);
        o.short_leg.quote_currency = "USDT".into();
        for index in [
            None,
            Some(0.),
            Some(-1.),
            Some(f64::NAN),
            Some(f64::INFINITY),
        ] {
            o.short_leg.index_price = index;
            assert_eq!(assess_opportunity(&o, 0.).index_divergence_bps, None);
        }
        o.asset_class = AssetClass::PreIpo;
        o.market_hours_warning = true;
        let pre_ipo = assess_opportunity(&o, 0.);
        assert!(pre_ipo.has_comparability_hazard && is_rwa_class(AssetClass::PreIpo));
        assert_eq!(
            pre_ipo.warnings,
            [
                "pre_ipo_contract",
                "quote_currency_mismatch",
                "rwa_market_hours"
            ]
        );
        o.asset_class = AssetClass::Commodity;
        let commodity = assess_opportunity(&o, 0.);
        assert_eq!(
            commodity.warnings,
            [
                "commodity_roll_risk",
                "quote_currency_mismatch",
                "rwa_market_hours"
            ]
        );
        assert!(commodity.has_comparability_hazard);
        Ok(())
    }

    #[test]
    fn breakeven_requires_positive_finite_carry() {
        assert_eq!(fee_breakeven_hours(Some(10.), Some(2.)), Some(0.));
        assert_eq!(fee_breakeven_hours(Some(0.), Some(2.)), Some(0.));
        assert_eq!(fee_breakeven_hours(Some(-12.5), Some(2.5)), Some(5.));
        assert_eq!(fee_breakeven_hours(None, Some(2.)), None);
        assert_eq!(fee_breakeven_hours(Some(f64::NAN), Some(2.)), None);
        for funding in [
            None,
            Some(0.),
            Some(-1.),
            Some(f64::INFINITY),
            Some(f64::NAN),
        ] {
            assert_eq!(fee_breakeven_hours(Some(-10.), funding), None);
            assert_eq!(fee_breakeven_hours(Some(10.), funding), None);
        }
    }

    #[test]
    fn clean_only_keeps_clean_cash_and_carry_and_excludes_known_hazards() -> Result<()> {
        let cfg = load_config(None)?;
        let mut quotes = Vec::new();
        for (asset, short_reference) in [
            ("NVDA", 100.1),
            ("ZETA", 124.),
            ("OPENAI", 100.),
            ("NATGAS", 100.),
        ] {
            let mut long = quote(
                if asset == "NVDA" { OndoSpot } else { OndoPerp },
                asset,
                100.,
                0.,
                1.,
                Some(5.),
            );
            let mut short = quote(HlHip3, asset, 101., 0.0001, 1., Some(4.5));
            long.index_price = Some(100.);
            short.index_price = Some(short_reference);
            quotes.extend([long, short]);
        }
        let default = GlobalScanConfig::default();
        let all = score(&cfg, quotes.clone(), &default, 0);
        assert_eq!(all.spread_opportunities.len(), 7);
        let zeta = all
            .spread_opportunities
            .iter()
            .find(|o| o.canonical_asset == "ZETA")
            .context("missing ZETA")?;
        assert!(zeta.index_divergence_bps.is_some_and(|v| v > 2000.));
        assert!(zeta
            .comparability_warnings
            .iter()
            .any(|w| w == "index_oracle_diverged"));
        let openai = all
            .spread_opportunities
            .iter()
            .find(|o| o.canonical_asset == "OPENAI")
            .context("missing OPENAI")?;
        assert_eq!(openai.asset_class, AssetClass::PreIpo);
        let clean = GlobalScanConfig {
            clean_only: true,
            ..default
        };
        let filtered = score(&cfg, quotes.clone(), &clean, 0);
        let [nvda] = filtered.spread_opportunities.as_slice() else {
            anyhow::bail!("expected only NVDA")
        };
        assert_eq!(nvda.canonical_asset, "NVDA");
        assert_eq!(nvda.fee_breakeven_hours, Some(19.));
        assert_eq!(filtered.cash_and_carry_opportunities.len(), 1);
        let book = crate::types::Book {
            bids: vec![crate::types::Level {
                px: 100.,
                sz_base: 100.,
            }],
            asks: vec![crate::types::Level {
                px: 100.,
                sz_base: 100.,
            }],
            ts_ms: None,
            request_sent_ms: None,
        };
        let rates = std::collections::BTreeMap::from([("USD".into(), 1.), ("USDC".into(), 1.)]);
        let l2 =
            crate::global::scoring::verify_books(nvda.clone(), Ok(&book), Ok(&book), &rates, 1000.);
        assert!(l2.l2_verified);
        assert_eq!(l2.l2_fee_breakeven_hours, Some(19.));
        let weekend = score(&cfg, quotes, &clean, 2 * crate::timeutil::DAY_MS);
        assert!(weekend.spread_opportunities.is_empty());
        Ok(())
    }
}
