//! Public reference FX prices for USD depth conversion.
use crate::http::PublicClient;
use std::{collections::BTreeMap, time::Duration};

pub(in crate::global) fn usd_reference_rates(
    http: &PublicClient,
    needs_stablecoin_rates: bool,
) -> BTreeMap<String, f64> {
    let mut rates = BTreeMap::from([("USD".into(), 1.)]);
    if !needs_stablecoin_rates {
        return rates;
    }
    let url = "https://api.kraken.com/0/public/Ticker?pair=USDTZUSD,USDCUSD";
    if let Ok(doc) = http.get_json(url, Duration::from_secs(10)) {
        if let Some(rows) = doc["result"].as_object() {
            for (pair, row) in rows {
                let currency = match pair.as_str() {
                    "USDTZUSD" | "USDTUSD" => "USDT",
                    "USDCZUSD" | "USDCUSD" => "USDC",
                    _ => continue,
                };
                let side = |k| {
                    row.get(k)?
                        .get(0)?
                        .as_str()?
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v > 0.)
                };
                if let Some((bid, ask)) = side("b").zip(side("a")).filter(|(b, a)| b <= a) {
                    rates.insert(currency.into(), bid / 2. + ask / 2.);
                }
            }
        }
    }
    rates
}
