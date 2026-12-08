use anyhow::{bail, Result};

use super::spec::{VenueSpec, BITGET, BYBIT, DYDX, GATE, HL, KRAKEN, OKX, SKIPPED_BINANCE_REASON};

const VENUES: &[&VenueSpec] = &[&OKX, &HL, &BITGET, &GATE, &KRAKEN, &DYDX, &BYBIT];

pub fn get_venue(name: &str) -> Result<&'static VenueSpec> {
    let key = name.trim().to_lowercase();
    VENUES
        .iter()
        .copied()
        .find(|v| v.name == key)
        .ok_or_else(|| {
            let known: Vec<&str> = VENUES.iter().map(|v| v.name).collect();
            anyhow::anyhow!("unknown venue {name:?}; known: {}", known.join(", "))
        })
}

pub fn list_venues() -> Vec<&'static VenueSpec> {
    let mut rows: Vec<&VenueSpec> = VENUES.to_vec();
    rows.sort_by_key(|v| v.name);
    rows
}

pub fn skipped_venues() -> Vec<(&'static str, &'static str)> {
    vec![("binance", SKIPPED_BINANCE_REASON)]
}

pub fn is_locked_hl_okx(left: &str, right: &str) -> bool {
    let a = left.trim().to_lowercase();
    let b = right.trim().to_lowercase();
    (a == "hl" && b == "okx") || (a == "okx" && b == "hl")
}

pub fn require_not_locked(left: &str, right: &str) -> Result<()> {
    if is_locked_hl_okx(left, right) {
        bail!("HL+OKX stays on the locked plugins; this host will not reprice that pair");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn venue_lookup_normalizes_case_and_reports_unknown_names() {
        assert_eq!(get_venue("  BiTgEt ").unwrap().name, "bitget");
        assert_eq!(
            list_venues()
                .into_iter()
                .map(|v| v.name)
                .collect::<Vec<_>>(),
            ["bitget", "bybit", "dydx", "gate", "hl", "kraken", "okx"]
        );
        assert_eq!(skipped_venues(), vec![("binance", SKIPPED_BINANCE_REASON)]);
        for name in ["binance", "", "unlisted"] {
            assert!(get_venue(name)
                .unwrap_err()
                .to_string()
                .contains("unknown venue"));
        }
    }

    #[test]
    fn locked_pair_is_symmetric_and_exclusive() {
        for a in list_venues() {
            for b in list_venues() {
                let locked = matches!((a.name, b.name), ("hl", "okx") | ("okx", "hl"));
                assert_eq!(is_locked_hl_okx(a.name, b.name), locked);
                assert_eq!(require_not_locked(a.name, b.name).is_err(), locked);
            }
        }
        assert!(is_locked_hl_okx(" HL ", " OKX "));
        assert!(!is_locked_hl_okx("hyperliquid", "okx"));
    }
}
