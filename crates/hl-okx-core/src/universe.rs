//! Symbol mapping and blacklist. Full ticker or a delimiter-bounded prefix only.
//! `SKHY` inside an unrelated token is not a ban.

use crate::config::Config;

const SUFFIXES: &[&str] = &["SWAP", "PERP", "USDT", "USDC", "USD"];
const DEFAULT_EXACT: &[&str] = &["SKHY", "SKHX", "SKHYNIX"];
const DEFAULT_PREFIXES: &[&str] = &["SKHYNIX"];

fn is_delim(c: char) -> bool {
    matches!(c, '-' | ':' | '/' | '_')
}

pub fn split_tokens(symbol: &str) -> Vec<String> {
    let raw = symbol.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in raw.chars() {
        if is_delim(c) {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur).to_uppercase());
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur.to_uppercase());
    }
    out
}

fn compact(symbol: &str) -> String {
    symbol
        .chars()
        .filter(|c| !is_delim(*c))
        .collect::<String>()
        .to_uppercase()
}

pub fn peel_suffixes(token: &str) -> String {
    let mut t = token.to_uppercase();
    loop {
        let mut changed = false;
        for s in SUFFIXES {
            if t.ends_with(s) && t.len() > s.len() {
                t.truncate(t.len() - s.len());
                changed = true;
            }
        }
        if !changed || t.is_empty() {
            break;
        }
    }
    t
}

fn token_banned(token: &str, exact: &[String], prefixes: &[String]) -> bool {
    let t = token.to_uppercase();
    if exact.iter().any(|e| e == &t) {
        return true;
    }
    if prefixes
        .iter()
        .any(|p| t == *p || t.starts_with(p.as_str()))
    {
        return true;
    }
    let peeled = peel_suffixes(&t);
    if peeled != t {
        if exact.iter().any(|e| e == &peeled) {
            return true;
        }
        if prefixes
            .iter()
            .any(|p| peeled == *p || peeled.starts_with(p.as_str()))
        {
            return true;
        }
    }
    false
}

pub fn is_banned(
    symbol: &str,
    exact_tokens: Option<&[String]>,
    prefixes: Option<&[String]>,
) -> bool {
    let owned_exact: Vec<String>;
    let owned_pref: Vec<String>;
    let exact: &[String] = if let Some(e) = exact_tokens {
        e
    } else {
        owned_exact = DEFAULT_EXACT.iter().map(|s| (*s).to_string()).collect();
        &owned_exact
    };
    let prefs: &[String] = if let Some(p) = prefixes {
        p
    } else {
        owned_pref = DEFAULT_PREFIXES.iter().map(|s| (*s).to_string()).collect();
        &owned_pref
    };
    if symbol.trim().is_empty() {
        return false;
    }
    if token_banned(&compact(symbol), exact, prefs) {
        return true;
    }
    split_tokens(symbol)
        .iter()
        .any(|tok| token_banned(tok, exact, prefs))
}

pub fn is_banned_from_cfg(symbol: &str, cfg: &Config) -> bool {
    is_banned(
        symbol,
        Some(&cfg.blacklist.exact_tokens),
        Some(&cfg.blacklist.prefixes),
    )
}

pub fn same_underlying_ok(
    okx_inst_id: &str,
    hl_coin: &str,
    expected_base: &str,
    cfg: &Config,
) -> bool {
    if is_banned_from_cfg(okx_inst_id, cfg) || is_banned_from_cfg(hl_coin, cfg) {
        return false;
    }
    let base = expected_base.to_uppercase();
    hl_coin.to_uppercase() == base && okx_inst_id.to_uppercase() == format!("{base}-USDT-SWAP")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_config;

    #[test]
    fn configured_blacklist_preserves_exact_and_prefix_boundaries() {
        let cfg = load_config(None).unwrap();
        assert_eq!(cfg.blacklist.exact_tokens, ["SKHY", "SKHX", "SKHYNIX"]);
        assert_eq!(cfg.blacklist.prefixes, ["SKHYNIX"]);
        for banned in [
            "SKHY",
            "SKHX",
            "SKHYNIX",
            "SKHYNIX-USDT-SWAP",
            "skhynix_perp",
            " xyz:SkHx ",
            "SKHYUSDTPERP",
            "SkHyNiX2",
        ] {
            assert!(is_banned_from_cfg(banned, &cfg), "{banned}");
        }
        for allowed in [
            "SOL", "BTC", "HYPE", "SUI", "SKY", "XSKHY", "SKHX2", "XSKHYNIX", "",
        ] {
            assert!(!is_banned_from_cfg(allowed, &cfg), "{allowed}");
        }
    }

    #[test]
    fn underlying_match_requires_identical_base_including_multiplier() {
        let cfg = load_config(None).unwrap();
        for (okx, hl, base, expected) in [
            ("BTC-USDT-SWAP", "BTC", "btc", true),
            ("1000pepe-usdt-swap", "1000PEPE", "1000PEPE", true),
            ("1000PEPE-USDT-SWAP", "PEPE", "PEPE", false),
            ("BTC-USDT-SWAP", "ETH", "BTC", false),
            ("BTC-USDC-SWAP", "BTC", "BTC", false),
            ("SKHYNIX-USDT-SWAP", "SKHYNIX", "SKHYNIX", false),
        ] {
            assert_eq!(same_underlying_ok(okx, hl, base, &cfg), expected);
        }
    }
}
