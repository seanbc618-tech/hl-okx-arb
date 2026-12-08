//! Load `paper/config.yaml`. Paths resolve from the repository root.
//! Locked defaults stay in the YAML. This loader does not loosen them.

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Fees {
    pub okx_taker_bps: f64,
    pub hl_taker_bps: f64,
    pub min_slip_bps_per_leg: f64,
    pub major_slip_buffer_bps: f64,
    pub alt_slip_buffer_bps: f64,
    pub extra_buffer_bps: f64,
    pub major_entry_threshold_bps: f64,
    pub alt_entry_threshold_bps: f64,
}

#[derive(Clone, Debug)]
pub struct RiskCfg {
    pub stop_adverse_major_bps: f64,
    pub stop_adverse_alt_bps: f64,
    pub take_profit_converge_major_bps: f64,
    pub take_profit_converge_alt_bps: f64,
    pub soft_drawdown_pct: f64,
    pub hard_drawdown_pct: f64,
    pub daily_loss_pct: f64,
    pub max_hold_hours: f64,
    pub hard_hold_hours: f64,
    pub single_trade_loss_pct_of_capital: f64,
    pub max_concurrent_symbols: i64,
    pub second_leg_send_deadline_ms: i64,
    pub second_leg_fill_deadline_ms: i64,
    pub quote_freshness_ms: i64,
    pub book_stale_ms: i64,
    pub hl_meta_refresh_ms: i64,
    pub okx_tiers_refresh_ms: i64,
    pub usdc_usdt_halt_bps: f64,
    pub okx_funding_blackout_seconds: f64,
    pub hl_funding_blackout_seconds: f64,
    pub confirm_snapshots: i64,
    pub confirm_min_gap_ms: i64,
    pub confirm_max_gap_ms: i64,
    pub depth_multiple_general: f64,
    pub sol_depth_2bps_multiple: f64,
    pub mmr_buffer_multiple: f64,
    pub mark_mid_diverge_halt_bps: f64,
    pub local_exec_conflict_abort_bps: f64,
    pub funding_reversal_8h_bps: f64,
}

#[derive(Clone, Debug)]
pub struct Blacklist {
    pub exact_tokens: Vec<String>,
    pub prefixes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct SymbolSpec {
    pub okx_inst_id: String,
    pub hl_coin: String,
    pub okx_ct_val: f64,
    pub okx_min_sz_contracts: f64,
    pub min_base: f64,
    pub hl_sz_decimals: i64,
    pub bucket: String,
    pub enforce_2bps_depth_multiple: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub strategy: String,
    pub capital_usd: f64,
    pub leverage: f64,
    pub leverage_cap: f64,
    pub margin_mode: String,
    pub majors: Vec<String>,
    pub secondaries: Vec<String>,
    pub fees: Fees,
    pub risk: RiskCfg,
    pub blacklist: Blacklist,
    pub specs: BTreeMap<String, SymbolSpec>,
    pub strategy_params: BTreeMap<String, Map<String, Value>>,
    pub repo_root: PathBuf,
    pub config_path: PathBuf,
}

impl Config {
    pub fn params(&self, name: &str) -> Map<String, Value> {
        self.strategy_params.get(name).cloned().unwrap_or_default()
    }

    pub fn params_mut(&mut self, name: &str) -> &mut Map<String, Value> {
        self.strategy_params.entry(name.to_string()).or_default()
    }
}

fn num(v: &Value) -> Result<f64> {
    let number = match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| anyhow!("number out of range"))?,
        Value::String(s) => s.parse::<f64>().context("numeric string")?,
        other => bail!("expected number, got {other}"),
    };
    ensure!(number.is_finite(), "expected finite number, got {v}");
    Ok(number)
}

fn integer(value: &Value) -> Result<i64> {
    if let Some(value) = value.as_i64() {
        return Ok(value);
    }
    if let Some(value) = value.as_u64() {
        return i64::try_from(value).context("integer out of i64 range");
    }
    if let Some(text) = value.as_str() {
        let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
        if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return text.parse::<i64>().context("integer out of i64 range");
        }
    }
    let number = num(value)?;
    // i64::MAX rounds up to 2^63 as f64, so this upper bound is exclusive.
    ensure!(
        number.fract() == 0.0 && (i64::MIN as f64..-(i64::MIN as f64)).contains(&number),
        "expected integer in i64 range, got {value}"
    );
    Ok(number as i64)
}

fn req_f(obj: &Map<String, Value>, key: &str) -> Result<f64> {
    num(obj.get(key).ok_or_else(|| anyhow!("missing {key}"))?)
        .with_context(|| format!("invalid {key}: expected finite number"))
}

fn req_i(obj: &Map<String, Value>, key: &str) -> Result<i64> {
    integer(obj.get(key).ok_or_else(|| anyhow!("missing {key}"))?)
        .with_context(|| format!("invalid {key}: expected finite integer in i64 range"))
}

fn req_s(obj: &Map<String, Value>, key: &str) -> Result<String> {
    match obj.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(other) => Ok(other.to_string()),
        None => bail!("missing {key}"),
    }
}

fn str_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(xs)) => xs
            .iter()
            .map(|x| match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn as_map(v: &Value) -> Result<&Map<String, Value>> {
    v.as_object().ok_or_else(|| anyhow!("expected mapping"))
}

pub fn yaml_to_json(v: &serde_yaml::Value) -> Value {
    match v {
        serde_yaml::Value::Null => Value::Null,
        serde_yaml::Value::Bool(b) => Value::Bool(*b),
        serde_yaml::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Number(i.into())
            } else if let Some(u) = n.as_u64() {
                Value::Number(u.into())
            } else if let Some(f) = n.as_f64() {
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            }
        }
        serde_yaml::Value::String(s) => Value::String(s.clone()),
        serde_yaml::Value::Sequence(xs) => Value::Array(xs.iter().map(yaml_to_json).collect()),
        serde_yaml::Value::Mapping(m) => {
            let mut map = Map::new();
            for (k, val) in m {
                let key = match k {
                    serde_yaml::Value::String(s) => s.clone(),
                    other => {
                        let rendered = serde_yaml::to_string(other).unwrap_or_default();
                        rendered.trim().to_string()
                    }
                };
                map.insert(key, yaml_to_json(val));
            }
            Value::Object(map)
        }
        serde_yaml::Value::Tagged(t) => yaml_to_json(&t.value),
    }
}

fn repo_root_from_config(path: &Path) -> PathBuf {
    if let Some(parent) = path.parent() {
        if parent.file_name().and_then(|s| s.to_str()) == Some("paper") {
            if let Some(root) = parent.parent() {
                return if root.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    root.to_path_buf()
                };
            }
        }
    }
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn reject_non_finite_yaml(value: &serde_yaml::Value) -> Result<()> {
    use serde_yaml::Value as Yaml;
    match value {
        Yaml::Number(number) => ensure!(
            number.as_f64().is_none_or(f64::is_finite),
            "non-finite YAML number: {number}"
        ),
        Yaml::Sequence(values) => {
            for (index, value) in values.iter().enumerate() {
                reject_non_finite_yaml(value)
                    .with_context(|| format!("invalid YAML sequence item {index}"))?;
            }
        }
        Yaml::Mapping(values) => {
            for (key, value) in values {
                reject_non_finite_yaml(key)?;
                reject_non_finite_yaml(value)
                    .with_context(|| format!("invalid YAML field {key:?}"))?;
            }
        }
        Yaml::Tagged(value) => reject_non_finite_yaml(&value.value)?,
        _ => {}
    }
    Ok(())
}

pub fn load_config(path: Option<&Path>) -> Result<Config> {
    let path = match path {
        Some(p) => p.to_path_buf(),
        None => find_default_config()?,
    };
    let text = fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let yaml: serde_yaml::Value = serde_yaml::from_str(&text).context("parse config yaml")?;
    reject_non_finite_yaml(&yaml)?;
    let json = yaml_to_json(&yaml);
    let obj = as_map(&json)?;
    parse_config(obj, path)
}

/// Locate the repository for the default configuration without parsing it.
pub fn default_repo_root() -> Result<PathBuf> {
    find_default_config().map(|path| repo_root_from_config(&path))
}

fn find_default_config() -> Result<PathBuf> {
    if let Ok(root) = std::env::var("HL_OKX_ROOT") {
        let p = PathBuf::from(root).join("paper/config.yaml");
        if p.exists() {
            return Ok(p);
        }
    }
    let mut cur = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    loop {
        let candidate = cur.join("paper/config.yaml");
        if candidate.exists() {
            return Ok(candidate);
        }
        if !cur.pop() {
            break;
        }
    }
    bail!("paper/config.yaml not found from the working directory; set HL_OKX_ROOT")
}

fn parse_config(obj: &Map<String, Value>, path: PathBuf) -> Result<Config> {
    let fees_v = as_map(obj.get("fees").ok_or_else(|| anyhow!("missing fees"))?)?;
    let risk_v = as_map(obj.get("risk").ok_or_else(|| anyhow!("missing risk"))?)?;
    let bl_v = obj
        .get("blacklist")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut specs = BTreeMap::new();
    if let Some(Value::Object(raw)) = obj.get("specs") {
        for (coin, spec) in raw {
            let m = as_map(spec)?;
            specs.insert(
                coin.clone(),
                SymbolSpec {
                    okx_inst_id: req_s(m, "okx_inst_id")
                        .unwrap_or_else(|_| format!("{coin}-USDT-SWAP")),
                    hl_coin: req_s(m, "hl_coin").unwrap_or_else(|_| coin.clone()),
                    okx_ct_val: m.get("okx_ct_val").map(num).transpose()?.unwrap_or(1.0),
                    okx_min_sz_contracts: m
                        .get("okx_min_sz_contracts")
                        .map(num)
                        .transpose()?
                        .unwrap_or(0.01),
                    min_base: m.get("min_base").map(num).transpose()?.unwrap_or(1e-8),
                    hl_sz_decimals: m.get("hl_sz_decimals").map(integer).transpose()
                        .with_context(|| format!("invalid specs.{coin}.hl_sz_decimals: expected integer in i64 range"))?.unwrap_or(4),
                    bucket: req_s(m, "bucket").unwrap_or_else(|_| "alt".into()),
                    enforce_2bps_depth_multiple: m
                        .get("enforce_2bps_depth_multiple")
                        .map(num)
                        .transpose()?,
                },
            );
        }
    }
    let mut strategy_params = BTreeMap::new();
    if let Some(value) = obj.get("strategy_params").filter(|value| !value.is_null()) {
        let raw = as_map(value).context("strategy_params must be a mapping")?;
        for (name, params) in raw {
            match params {
                Value::Object(m) => {
                    strategy_params.insert(name.clone(), m.clone());
                }
                Value::Null => {}
                _ => bail!("strategy_params.{name} must be a mapping"),
            }
        }
    }
    Ok(Config {
        strategy: req_s(obj, "strategy").unwrap_or_else(|_| "hl_okx_basis".into()),
        capital_usd: req_f(obj, "capital_usd")?,
        leverage: req_f(obj, "leverage")?,
        leverage_cap: req_f(obj, "leverage_cap")?,
        margin_mode: req_s(obj, "margin_mode").unwrap_or_else(|_| "isolated".into()),
        majors: str_list(obj.get("majors")),
        secondaries: str_list(obj.get("secondaries")),
        fees: Fees {
            okx_taker_bps: req_f(fees_v, "okx_taker_bps")?,
            hl_taker_bps: req_f(fees_v, "hl_taker_bps")?,
            min_slip_bps_per_leg: req_f(fees_v, "min_slip_bps_per_leg")?,
            major_slip_buffer_bps: req_f(fees_v, "major_slip_buffer_bps")?,
            alt_slip_buffer_bps: req_f(fees_v, "alt_slip_buffer_bps")?,
            extra_buffer_bps: req_f(fees_v, "extra_buffer_bps")?,
            major_entry_threshold_bps: req_f(fees_v, "major_entry_threshold_bps")?,
            alt_entry_threshold_bps: req_f(fees_v, "alt_entry_threshold_bps")?,
        },
        risk: RiskCfg {
            stop_adverse_major_bps: req_f(risk_v, "stop_adverse_major_bps")?,
            stop_adverse_alt_bps: req_f(risk_v, "stop_adverse_alt_bps")?,
            take_profit_converge_major_bps: req_f(risk_v, "take_profit_converge_major_bps")?,
            take_profit_converge_alt_bps: req_f(risk_v, "take_profit_converge_alt_bps")?,
            soft_drawdown_pct: req_f(risk_v, "soft_drawdown_pct")?,
            hard_drawdown_pct: req_f(risk_v, "hard_drawdown_pct")?,
            daily_loss_pct: req_f(risk_v, "daily_loss_pct")?,
            max_hold_hours: req_f(risk_v, "max_hold_hours")?,
            hard_hold_hours: req_f(risk_v, "hard_hold_hours")?,
            single_trade_loss_pct_of_capital: req_f(risk_v, "single_trade_loss_pct_of_capital")?,
            max_concurrent_symbols: req_i(risk_v, "max_concurrent_symbols")?,
            second_leg_send_deadline_ms: req_i(risk_v, "second_leg_send_deadline_ms")?,
            second_leg_fill_deadline_ms: req_i(risk_v, "second_leg_fill_deadline_ms")?,
            quote_freshness_ms: req_i(risk_v, "quote_freshness_ms")?,
            book_stale_ms: req_i(risk_v, "book_stale_ms")?,
            hl_meta_refresh_ms: req_i(risk_v, "hl_meta_refresh_ms")?,
            okx_tiers_refresh_ms: req_i(risk_v, "okx_tiers_refresh_ms")?,
            usdc_usdt_halt_bps: req_f(risk_v, "usdc_usdt_halt_bps")?,
            okx_funding_blackout_seconds: req_f(risk_v, "okx_funding_blackout_seconds")?,
            hl_funding_blackout_seconds: req_f(risk_v, "hl_funding_blackout_seconds")?,
            confirm_snapshots: req_i(risk_v, "confirm_snapshots")?,
            confirm_min_gap_ms: req_i(risk_v, "confirm_min_gap_ms")?,
            confirm_max_gap_ms: req_i(risk_v, "confirm_max_gap_ms")?,
            depth_multiple_general: req_f(risk_v, "depth_multiple_general")?,
            sol_depth_2bps_multiple: req_f(risk_v, "sol_depth_2bps_multiple")?,
            mmr_buffer_multiple: req_f(risk_v, "mmr_buffer_multiple")?,
            mark_mid_diverge_halt_bps: req_f(risk_v, "mark_mid_diverge_halt_bps")?,
            local_exec_conflict_abort_bps: req_f(risk_v, "local_exec_conflict_abort_bps")?,
            funding_reversal_8h_bps: req_f(risk_v, "funding_reversal_8h_bps")?,
        },
        blacklist: Blacklist {
            exact_tokens: str_list(bl_v.get("exact_tokens"))
                .into_iter()
                .map(|s| s.to_uppercase())
                .collect(),
            prefixes: str_list(bl_v.get("prefixes"))
                .into_iter()
                .map(|s| s.to_uppercase())
                .collect(),
        },
        specs,
        strategy_params,
        repo_root: repo_root_from_config(&path),
        config_path: path,
    })
}

pub fn planned_notional(cfg: &Config) -> Result<f64> {
    for (key, value) in [
        ("capital_usd", cfg.capital_usd),
        ("leverage", cfg.leverage),
        ("leverage_cap", cfg.leverage_cap),
    ] {
        ensure!(
            value.is_finite() && value >= 0.0,
            "{key} must be finite and non-negative"
        );
    }
    if cfg.leverage > cfg.leverage_cap + 1e-12 {
        bail!("configured leverage exceeds hard cap");
    }
    let notional = (cfg.capital_usd / 2.0) * cfg.leverage;
    ensure!(notional.is_finite(), "planned notional must be finite");
    Ok(notional)
}

pub fn is_major(cfg: &Config, coin: &str) -> bool {
    cfg.majors.iter().any(|c| c == coin)
}

pub fn entry_threshold_bps(cfg: &Config, coin: &str) -> f64 {
    if is_major(cfg, coin) {
        cfg.fees.major_entry_threshold_bps
    } else {
        cfg.fees.alt_entry_threshold_bps
    }
}

pub fn stop_adverse_bps(cfg: &Config, coin: &str) -> f64 {
    if coin == "SOL" {
        return cfg.risk.stop_adverse_alt_bps;
    }
    if is_major(cfg, coin) {
        cfg.risk.stop_adverse_major_bps
    } else {
        cfg.risk.stop_adverse_alt_bps
    }
}

pub fn converge_bps(cfg: &Config, coin: &str) -> f64 {
    if coin == "SOL" || is_major(cfg, coin) {
        cfg.risk.take_profit_converge_major_bps
    } else {
        cfg.risk.take_profit_converge_alt_bps
    }
}

pub fn active_coins(cfg: &Config) -> Vec<String> {
    let mut coins = Vec::new();
    for c in cfg.majors.iter().chain(&cfg.secondaries) {
        if !coins.iter().any(|x| x == c) {
            coins.push(c.clone());
        }
    }
    coins
}

pub fn symbol_spec<'a>(cfg: &'a Config, coin: &str) -> Result<&'a SymbolSpec> {
    cfg.specs
        .get(coin)
        .ok_or_else(|| anyhow!("unknown symbol {coin}"))
}

pub fn venue_symbol(cfg: &Config, coin: &str, venue: &str) -> Result<String> {
    let spec = symbol_spec(cfg, coin)?;
    match venue {
        "okx" => Ok(spec.okx_inst_id.clone()),
        "hl" => Ok(spec.hl_coin.clone()),
        _ => bail!("unknown venue {venue} for linear symbol {coin}"),
    }
}

pub fn quote_freshness_ms(cfg: &Config) -> i64 {
    cfg.risk.quote_freshness_ms
}

pub fn ensure_coin_spec(cfg: &mut Config, coin: &str) {
    if cfg.specs.contains_key(coin) {
        return;
    }
    let bucket = if is_major(cfg, coin) { "major" } else { "alt" };
    cfg.specs.insert(
        coin.to_string(),
        SymbolSpec {
            okx_inst_id: format!("{coin}-USDT-SWAP"),
            hl_coin: coin.to_string(),
            okx_ct_val: 1.0,
            okx_min_sz_contracts: 0.01,
            min_base: 1e-8,
            hl_sz_decimals: 4,
            bucket: bucket.into(),
            enforce_2bps_depth_multiple: None,
        },
    );
}

pub fn param_f64(params: &Map<String, Value>, key: &str) -> Option<f64> {
    params.get(key).and_then(|v| num(v).ok())
}

pub fn param_str(params: &Map<String, Value>, key: &str) -> Option<String> {
    match params.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

pub fn param_i64(params: &Map<String, Value>, key: &str) -> Option<i64> {
    params.get(key).and_then(|v| integer(v).ok())
}

pub fn param_present(params: &Map<String, Value>, key: &str) -> bool {
    params.get(key).is_some_and(|v| !v.is_null())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use serde_yaml::Value as Yaml;

    #[test]
    fn default_config_and_linear_helpers() -> Result<()> {
        let mut cfg = load_config(None)?;
        assert_eq!(cfg.config_path, cfg.repo_root.join("paper/config.yaml"));
        assert!(cfg.repo_root.join("Cargo.toml").is_file());
        assert_eq!(
            repo_root_from_config(Path::new("paper/config.yaml")),
            Path::new(".")
        );
        assert_eq!(
            repo_root_from_config(Path::new("config.yaml")),
            Path::new(".")
        );
        assert_eq!(planned_notional(&cfg)?, 10_000.0);
        for (coin, entry, stop, converge) in [
            ("BTC", 32., 15., 4.),
            ("SOL", 32., 20., 4.),
            ("DOGE", 40., 20., 6.),
        ] {
            assert_eq!(entry_threshold_bps(&cfg, coin), entry);
            assert_eq!(stop_adverse_bps(&cfg, coin), stop);
            assert_eq!(converge_bps(&cfg, coin), converge);
        }
        cfg.majors.extend(["BTC".into(), "XRP".into()]);
        cfg.secondaries = ["SOL", "DOGE", "ETH", "DOGE", "SUI"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            active_coins(&cfg),
            ["BTC", "ETH", "SOL", "XRP", "DOGE", "SUI"]
        );
        ensure_coin_spec(&mut cfg, "BTC");
        assert_eq!(symbol_spec(&cfg, "BTC")?.okx_ct_val, 0.01);
        ensure_coin_spec(&mut cfg, "XRP");
        ensure_coin_spec(&mut cfg, "DOGE");
        assert_eq!(symbol_spec(&cfg, "XRP")?.bucket, "major");
        assert_eq!(symbol_spec(&cfg, "DOGE")?.bucket, "alt");
        cfg.majors.push("DOGE".into());
        ensure_coin_spec(&mut cfg, "DOGE");
        assert_eq!(symbol_spec(&cfg, "DOGE")?.bucket, "alt");
        assert_eq!(venue_symbol(&cfg, "DOGE", "okx")?, "DOGE-USDT-SWAP");
        assert_eq!(venue_symbol(&cfg, "DOGE", "hl")?, "DOGE");
        assert!(venue_symbol(&cfg, "UNLISTED", "hl").is_err());
        assert!(venue_symbol(&cfg, "DOGE", "unknown").is_err());
        Ok(())
    }

    #[test]
    fn yaml_loading_rejects_invalid_numeric_fields_and_sections() -> Result<()> {
        let cfg = load_config(None)?;
        let original: Yaml = serde_yaml::from_str(&fs::read_to_string(cfg.config_path)?)?;
        let root = crate::download::report_directory(&std::env::temp_dir())?;
        let path = root.join("config.yaml");
        let load = |doc: &Yaml| -> Result<Config> {
            fs::write(&path, serde_yaml::to_string(doc)?)?;
            load_config(Some(&path))
        };
        for key in ["fees", "risk", "capital_usd"] {
            let mut doc = original.clone();
            doc.as_mapping_mut().unwrap().remove(Yaml::from(key));
            assert!(load(&doc)
                .unwrap_err()
                .to_string()
                .contains(&format!("missing {key}")));
        }
        for raw in [
            "\"NaN\"",
            "\"inf\"",
            "\"-inf\"",
            "\"infinity\"",
            ".nan",
            ".inf",
        ] {
            let mut doc = original.clone();
            doc["capital_usd"] = serde_yaml::from_str(raw)?;
            let error = format!("{:#}", load(&doc).unwrap_err());
            assert!(
                error.contains("capital_usd") && error.contains("finite"),
                "{error}"
            );
        }
        for raw in ["2.5", "1e80", "9223372036854775808", "\"NaN\""] {
            let mut doc = original.clone();
            doc["risk"]["confirm_snapshots"] = serde_yaml::from_str(raw)?;
            assert!(format!("{:#}", load(&doc).unwrap_err()).contains("confirm_snapshots"));
        }
        let mut doc = original.clone();
        doc["specs"]["BTC"]["hl_sz_decimals"] = serde_yaml::from_str("2.5")?;
        assert!(load(&doc)
            .unwrap_err()
            .to_string()
            .contains("hl_sz_decimals"));
        doc = original;
        doc["strategy_params"]["grid"] = Yaml::Bool(true);
        assert!(load(&doc)
            .unwrap_err()
            .to_string()
            .contains("strategy_params.grid"));
        doc["strategy_params"]["grid"] = Yaml::Null;
        doc["risk"]["confirm_snapshots"] = serde_yaml::from_str("2.0")?;
        doc["blacklist"] =
            serde_yaml::from_str("{exact_tokens: [skhy, skhx], prefixes: [skhynix]}")?;
        let edited = load(&doc)?;
        assert_eq!(edited.risk.confirm_snapshots, 2);
        assert!(!edited.strategy_params.contains_key("grid"));
        assert_eq!(edited.blacklist.exact_tokens, ["SKHY", "SKHX"]);
        assert_eq!(edited.blacklist.prefixes, ["SKHYNIX"]);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn yaml_conversion_and_parameter_boundaries() -> Result<()> {
        let yaml = serde_yaml::from_str("root: [true, null, {7: !custom value}, [1, false]]")?;
        assert_eq!(
            yaml_to_json(&yaml),
            json!({"root":[true,null,{"7":"value"},[1,false]]})
        );
        let params = json!({"nan":"NaN","inf":"inf","fractional":2.5,"whole":2.0,"numeric":"12",
            "max":i64::MAX,"min":i64::MIN,"max_string":"9223372036854775807","overflow":1e50,
            "upper_float":9223372036854775808.0,"below_min":"-9223372036854775809","negative_overflow":-1e50,"nil":null,"flag":true});
        let p = params.as_object().unwrap();
        for key in ["nan", "inf", "nil", "flag", "missing"] {
            assert_eq!(param_f64(p, key), None);
        }
        for key in [
            "fractional",
            "overflow",
            "negative_overflow",
            "upper_float",
            "below_min",
            "nan",
            "missing",
        ] {
            assert_eq!(param_i64(p, key), None, "{key}");
        }
        assert_eq!(param_f64(p, "numeric"), Some(12.0));
        assert_eq!(param_i64(p, "whole"), Some(2));
        assert_eq!(param_i64(p, "max"), Some(i64::MAX));
        assert_eq!(param_i64(p, "min"), Some(i64::MIN));
        assert_eq!(param_i64(p, "max_string"), Some(i64::MAX));
        assert_eq!(param_str(p, "numeric").as_deref(), Some("12"));
        assert_eq!(param_str(p, "flag").as_deref(), Some("true"));
        assert_eq!(param_str(p, "nil"), None);
        assert_eq!(param_str(p, "missing"), None);
        assert!(param_present(p, "flag"));
        assert!(!param_present(p, "nil") && !param_present(p, "missing"));
        Ok(())
    }

    #[test]
    fn planned_notional_enforces_valid_inputs_and_cap() -> Result<()> {
        let cfg = load_config(None)?;
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
            for field in ["capital_usd", "leverage", "leverage_cap"] {
                let mut modified = cfg.clone();
                match field {
                    "capital_usd" => modified.capital_usd = invalid,
                    "leverage" => modified.leverage = invalid,
                    _ => modified.leverage_cap = invalid,
                }
                assert!(planned_notional(&modified)
                    .unwrap_err()
                    .to_string()
                    .contains(field));
            }
        }
        let mut cfg = cfg;
        cfg.leverage = cfg.leverage_cap + 5e-13;
        assert!(planned_notional(&cfg).is_ok());
        cfg.leverage = cfg.leverage_cap + 2e-12;
        assert!(planned_notional(&cfg).is_err());
        cfg.leverage = cfg.leverage_cap;
        assert_eq!(planned_notional(&cfg)?, 15_000.0);
        cfg.capital_usd = f64::MAX;
        assert!(planned_notional(&cfg).is_err());
        Ok(())
    }
}
