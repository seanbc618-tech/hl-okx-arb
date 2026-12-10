mod analytics;
mod live;
mod ops;
mod research;

pub(crate) use analytics::*;
pub(crate) use live::*;
pub(crate) use ops::*;
pub(crate) use research::*;

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum MinRegime {
    Structural,
    Persistent,
    MeanReverting,
    Spiky,
}

impl From<MinRegime> for hl_okx_core::global::regime::RegimeClass {
    fn from(value: MinRegime) -> Self {
        match value {
            MinRegime::Structural => Self::Structural,
            MinRegime::Persistent => Self::Persistent,
            MinRegime::MeanReverting => Self::MeanReverting,
            MinRegime::Spiky => Self::Spiky,
        }
    }
}

mod paper;
pub(crate) use paper::*;
