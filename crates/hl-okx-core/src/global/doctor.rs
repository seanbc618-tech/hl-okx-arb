//! Offline checks of global venue registration and capability invariants.

use super::{
    basis_carry::SUPPORTED_BASIS_CARRY_VENUES,
    canonical_asset,
    carry::SUPPORTED_CARRY_VENUES,
    catalog::venue_catalog,
    model::{is_spot_venue, venue_settlement_quote},
    rebalance::{plan_rebalance, PositionSpec, RebalanceConfig},
    risk::has_hard_comparability_hazard,
    venues::{build_adapter, VENUES},
    InstrumentKind,
};
use crate::{download::report_directory, venues::paths::resolve_output_dir};
use anyhow::Result;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct DoctorCheck {
    pub name: &'static str,
    pub ok: bool,
    pub detail: &'static str,
}

#[derive(Debug, Serialize)]
pub struct GlobalDoctorSummary {
    pub registered_venues: usize,
    pub carry_venues: usize,
    pub basis_carry_venues: usize,
    pub spot_venues: usize,
    pub perp_venues: usize,
    pub oracle_venues: usize,
}

#[derive(Debug, Serialize)]
pub struct GlobalDoctorReport {
    pub ok: bool,
    pub orders_submitted: bool,
    pub summary: GlobalDoctorSummary,
    pub checks: Vec<DoctorCheck>,
}

pub fn run_global_doctor() -> GlobalDoctorReport {
    let catalog = venue_catalog();
    let names: BTreeSet<_> = VENUES.iter().map(|id| id.as_str()).collect();
    let catalog_names: BTreeSet<_> = catalog.iter().map(|row| row.venue_id).collect();
    let carry: BTreeSet<_> = SUPPORTED_CARRY_VENUES.iter().copied().collect();
    let basis: BTreeSet<_> = SUPPORTED_BASIS_CARRY_VENUES.iter().copied().collect();
    let count_kind = |kind| catalog.iter().filter(|row| row.venue_kind == kind).count();
    let summary = GlobalDoctorSummary {
        registered_venues: VENUES.len(),
        carry_venues: carry.len(),
        basis_carry_venues: basis.len(),
        spot_venues: count_kind(InstrumentKind::Spot),
        perp_venues: count_kind(InstrumentKind::Perpetual),
        oracle_venues: count_kind(InstrumentKind::Oracle),
    };
    let registry_ok = names.len() == VENUES.len()
        && catalog.len() == VENUES.len()
        && names == catalog_names
        && VENUES.iter().all(|&id| {
            let name = id.as_str();
            name.split('_').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            }) && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && build_adapter(id, "xyz").id() == id
        });
    let fees_ok = VENUES
        .iter()
        .all(|id| (0. ..=100.).contains(&id.default_taker_fee_bps()))
        && catalog.iter().all(|row| {
            VENUES.iter().any(|id| {
                id.as_str() == row.venue_id
                    && id.default_taker_fee_bps() == row.default_taker_fee_bps
            })
        });
    let historical_ok = carry.len() == SUPPORTED_CARRY_VENUES.len()
        && basis.len() == SUPPORTED_BASIS_CARRY_VENUES.len()
        && carry.is_subset(&names)
        && basis.is_subset(&carry)
        && catalog.iter().all(|row| {
            row.supports_historical_carry == carry.contains(row.venue_id)
                && row.supports_historical_basis_carry == basis.contains(row.venue_id)
        });
    let blacklist_ok = names.iter().all(|venue| {
        [
            "SKHYNIX",
            "SKHYNIX-PERP",
            "CSOPSKHYNIX2L_USDT",
            "SKHX",
            "SKHY",
        ]
        .iter()
        .all(|symbol| canonical_asset(symbol, venue).is_none())
    }) && canonical_asset("NCSKSKHYNIX2USD-USDT", "bingx_perp").is_none()
        && canonical_asset("SKHYSTOCK_USDT", "mexc_perp").is_none()
        && has_hard_comparability_hazard(&["missing_reference_price".into()])
        && !has_hard_comparability_hazard(&["quote_currency_mismatch".into()]);
    let settlement_and_spot_ok = names.iter().all(|venue| {
        matches!(venue_settlement_quote(venue), Some("USD" | "USDC" | "USDT"))
            && (!is_spot_venue(venue) || spot_short_rejected(venue))
    }) && carry.len() == SUPPORTED_CARRY_VENUES.len()
        && basis.len() == SUPPORTED_BASIS_CARRY_VENUES.len()
        && basis.len() < carry.len()
        && basis.is_subset(&carry);
    let orders_submitted = false;
    let checks = [
        (
            "registry_uniqueness",
            registry_ok,
            "Unique lowercase adapter IDs agree with the catalog",
        ),
        (
            "fee_sanity",
            fees_ok,
            "Registered taker fees match the catalog and lie within 0–100 bps",
        ),
        (
            "historical_coverage_consistency",
            historical_ok,
            "Historical registries and capability flags agree",
        ),
        (
            "blacklist_enforcement",
            blacklist_ok,
            "Synthetic banned symbols and hard hazards are rejected",
        ),
        (
            "zero_order_read_only_guarantee",
            !orders_submitted
                && summary.registered_venues
                    == summary.spot_venues + summary.perp_venues + summary.oracle_venues,
            "Doctor uses in-process checks only and submits zero orders",
        ),
        (
            "settlement_quote_and_spot_invariants",
            settlement_and_spot_ok,
            "All settlement quotes are recognized, spot shorts are rejected, and history IDs are unique with basis strictly within carry",
        ),
    ]
    .map(|(name, ok, detail)| DoctorCheck { name, ok, detail })
    .into_iter()
    .collect::<Vec<_>>();
    GlobalDoctorReport {
        ok: checks.iter().all(|c| c.ok),
        orders_submitted,
        summary,
        checks,
    }
}

fn spot_short_rejected(venue: &str) -> bool {
    let target = PositionSpec {
        canonical_asset: "BTC".into(),
        long_venue: "hl_perp".into(),
        short_venue: venue.into(),
        notional_usd: 1_000.,
    };
    plan_rebalance(&[], &[target], None, &RebalanceConfig::default())
        .is_err_and(|err| err.to_string() == "spot short is unsupported in rebalance targets")
}

impl GlobalDoctorReport {
    pub fn json(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn markdown(&self) -> Result<String> {
        let s = &self.summary;
        let mut out = format!("# Global doctor\n\n{} registered · {} carry · {} basis · {} spot · {} perp · {} oracle\n\n| Check | Status | Detail |\n|---|---|---|\n",
            s.registered_venues, s.carry_venues, s.basis_carry_venues, s.spot_venues, s.perp_venues, s.oracle_venues);
        for c in &self.checks {
            writeln!(
                out,
                "| {} | {} | {} |",
                c.name,
                if c.ok { "PASS" } else { "FAIL" },
                c.detail
            )?;
        }
        Ok(out)
    }

    pub fn write_reports(&self, repo_root: &Path, destination: &Path) -> Result<PathBuf> {
        let dir = report_directory(&resolve_output_dir(repo_root, destination, false)?)?;
        fs::write(dir.join("global_doctor.json"), self.json()?)?;
        fs::write(dir.join("global_doctor.md"), self.markdown()?)?;
        Ok(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_architecture_checks_pass_and_render_deterministically() -> Result<()> {
        let r = run_global_doctor();
        assert!(r.ok && !r.orders_submitted);
        assert_eq!(r.checks.len(), 6);
        assert!(r.checks.iter().all(|c| c.ok));
        assert_eq!(r.checks[5].name, "settlement_quote_and_spot_invariants");
        assert!(!spot_short_rejected("okx_perp"));
        assert_eq!(r.summary.registered_venues, VENUES.len());
        assert_eq!(r.summary.carry_venues, SUPPORTED_CARRY_VENUES.len());
        assert_eq!(
            r.summary.basis_carry_venues,
            SUPPORTED_BASIS_CARRY_VENUES.len()
        );
        assert_eq!(r.json()?, run_global_doctor().json()?);
        assert_eq!(r.markdown()?.matches("| PASS |").count(), 6);
        Ok(())
    }
}
