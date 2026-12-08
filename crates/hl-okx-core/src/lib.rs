#![allow(clippy::too_many_arguments, clippy::type_complexity)]

//! Paper and backtest core for the Hyperliquid x OKX program.
//!
//! Public market data only. Strategies return intents. The shared risk wrapper
//! is the only path that can open a simulated position. Nothing here sends an
//! order or attaches an API key.

pub mod compare;
pub mod config;
pub mod config_check;
pub mod doctor;
pub mod download;
pub mod expiry;
pub mod funding;
pub mod global;
pub mod http;
pub mod intrabar;
pub mod margin;
pub mod paper;
pub mod plugins;
pub mod portfolio;
pub mod research;
pub mod risk;
pub mod signals;
pub mod sim;
pub mod stats;
pub mod strategy;
pub mod stress;
pub mod timeutil;
pub mod types;
pub mod universe;
pub mod universe_run;
pub mod venues;

pub use config::Config;
pub use strategy::{create_strategy, list_strategies, resolve_strategy_name, DEFAULT_STRATEGY};
pub mod inspect;
