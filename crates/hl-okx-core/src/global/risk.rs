//! Pure cross-venue comparability and carry diagnostics.

use super::{scoring::Opportunity, AssetClass, InstrumentKind};
use serde::Serialize;

pub const DEFAULT_MAX_INDEX_DIVERGE_BPS: f64 = 50.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferencePriceSource {
    Index,
    Mark,
    SpotMid,
    Mixed,
    Missing,
}

#[derive(Debug, Serialize)]
pub struct RiskAssessment {
    pub index_divergence_bps: Option<f64>,
    pub reference_divergence_bps: Option<f64>,
    pub reference_price_source: ReferencePriceSource,
    pub warnings: Vec<String>,
    pub has_comparability_hazard: bool,
}

/// Quote currency differences are informational after FX normalization.
pub fn is_hard_comparability_warning(warning: &str) -> bool {
    warning != "quote_currency_mismatch"
}

pub fn has_hard_comparability_hazard(warnings: &[String]) -> bool {
    warnings
        .iter()
        .any(|warning| is_hard_comparability_warning(warning))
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
    let positive = |price: f64| price.is_finite() && price > 0.0;
    let divergence = |(a, b): (f64, f64)| {
        if !comparable_units
            || long.quote_currency.trim().is_empty()
            || !positive(a)
            || !positive(b)
        {
            return None;
        }
        let result = (a - b).abs() / (a / 2.0 + b / 2.0) * 10_000.0;
        result.is_finite().then_some(result)
    };
    let reference = |leg: &super::MarketQuote| {
        use ReferencePriceSource::*;
        if let Some(value) = leg.index_price.filter(|v| positive(*v)) {
            Some((value, Index))
        } else if let Some(value) = leg.mark_price.filter(|v| positive(*v)) {
            Some((value, Mark))
        } else if leg.instrument_kind == InstrumentKind::Spot
            && positive(leg.bid)
            && positive(leg.ask)
            && leg.ask >= leg.bid
        {
            Some((leg.bid / 2.0 + leg.ask / 2.0, SpotMid))
        } else {
            None
        }
    };
    let index_divergence_bps = long.index_price.zip(short.index_price).and_then(divergence);
    let (reference_divergence_bps, reference_price_source) =
        match reference(long).zip(reference(short)) {
            Some(((a, source_a), (b, source_b))) => {
                let measured = divergence((a, b));
                let source = if measured.is_none() {
                    ReferencePriceSource::Missing
                } else if source_a == source_b {
                    source_a
                } else {
                    ReferencePriceSource::Mixed
                };
                (measured, source)
            }
            None => (None, ReferencePriceSource::Missing),
        };
    let diverged = index_divergence_bps.is_some_and(|d| d > max_index_diverge_bps);
    let missing = reference_divergence_bps.is_none();
    let fallback_diverged = index_divergence_bps.is_none()
        && reference_divergence_bps.is_some_and(|d| d > max_index_diverge_bps);
    let pre_ipo = opportunity.asset_class == AssetClass::PreIpo;
    let commodity = opportunity.asset_class == AssetClass::Commodity;
    // One entry per condition, in lexical order.
    let warnings: Vec<String> = [
        ("commodity_roll_risk", commodity),
        ("index_oracle_diverged", diverged),
        ("missing_reference_price", missing),
        ("pre_ipo_contract", pre_ipo),
        (
            "quote_currency_mismatch",
            opportunity.quote_currency_mismatch,
        ),
        ("reference_price_diverged", fallback_diverged),
        ("rwa_market_hours", opportunity.market_hours_warning),
    ]
    .into_iter()
    .filter(|(_, active)| *active)
    .map(|(code, _)| code.to_owned())
    .collect();
    RiskAssessment {
        index_divergence_bps,
        reference_divergence_bps,
        reference_price_source,
        has_comparability_hazard: has_hard_comparability_hazard(&warnings),
        warnings,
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
    fn only_quote_currency_mismatch_is_informational() {
        let mut warnings = vec!["quote_currency_mismatch".into()];
        assert!(!has_hard_comparability_hazard(&warnings));
        for warning in [
            "missing_reference_price",
            "reference_price_diverged",
            "rwa_market_hours",
            "unknown_warning",
        ] {
            warnings.push(warning.into());
            assert!(has_hard_comparability_hazard(&warnings));
            warnings.pop();
        }
    }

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
        o.short_leg.mark_price = None;
        o.asset_class = AssetClass::PreIpo;
        o.market_hours_warning = true;
        let pre_ipo = assess_opportunity(&o, 0.);
        assert!(pre_ipo.has_comparability_hazard && is_rwa_class(AssetClass::PreIpo));
        assert_eq!(
            pre_ipo.warnings,
            [
                "missing_reference_price",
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
                "missing_reference_price",
                "quote_currency_mismatch",
                "rwa_market_hours"
            ]
        );
        assert!(commodity.has_comparability_hazard);
        Ok(())
    }

    #[test]
    fn clean_only_rejects_divergent_marks_and_missing_perp_references() -> Result<()> {
        let cfg = load_config(None)?;
        let mut long = quote(OkxPerp, "ZETA", 100., 0., 1., Some(5.));
        let mut short = quote(BybitPerp, "ZETA", 124., 0., 1., Some(5.));
        long.index_price = None;
        short.index_price = None;
        long.mark_price = Some(100.);
        short.mark_price = Some(124.);
        let default = GlobalScanConfig::default();
        let clean = GlobalScanConfig {
            clean_only: true,
            ..default.clone()
        };
        for (mark, source, warning) in [
            (
                Some(124.),
                ReferencePriceSource::Mark,
                "reference_price_diverged",
            ),
            (
                None,
                ReferencePriceSource::Missing,
                "missing_reference_price",
            ),
        ] {
            short.mark_price = mark;
            let quotes = vec![long.clone(), short.clone()];
            let stage = score(&cfg, quotes.clone(), &default, 0);
            assert_eq!(stage.spread_opportunities.len(), 2);
            for opportunity in stage.spread_opportunities {
                assert_eq!(opportunity.index_divergence_bps, None);
                assert_eq!(opportunity.reference_price_source, source);
                assert!(opportunity
                    .comparability_warnings
                    .iter()
                    .any(|w| w == warning));
            }
            assert!(score(&cfg, quotes, &clean, 0)
                .spread_opportunities
                .is_empty());
        }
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
            long.index_price = (asset != "NVDA").then_some(100.);
            if asset == "NVDA" {
                long.mark_price = None;
            }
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
        assert_eq!(nvda.reference_price_source, ReferencePriceSource::Mixed);
        assert!(nvda
            .reference_divergence_bps
            .is_some_and(|value| value < 50.));
        assert!(!assess_opportunity(nvda, 50.).has_comparability_hazard);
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
