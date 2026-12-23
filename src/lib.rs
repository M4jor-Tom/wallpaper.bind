pub mod color;
mod daylight;
mod mapping;
mod signals;
pub use color::Color;
pub use mapping::{Cable, Mapping, Output, Stop};
use serde::{Deserialize, Serialize};
pub use signals::{Descriptions, Sampler};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Battery,
    Cpu,
    Ram,
    Gpu,
    Upload,
    Download,
    Temperature,
    Daylight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BatteryState {
    OnBattery,
    Plugged,
    NoBattery,
}

#[derive(Clone, Debug, Default)]
pub struct Samples {
    pub battery_state: Option<BatteryState>,
    pub battery_charge: Option<f64>,
    pub cpu: Option<f64>,
    pub ram: Option<f64>,
    pub gpu: Option<f64>,
    pub upload: Option<f64>,
    pub download: Option<f64>,
    pub temperature: Option<f64>,
    pub daylight: Option<f64>,
}

impl Samples {
    pub fn reading(&self, source: Source) -> Option<f64> {
        match source {
            Source::Battery if self.battery_state == Some(BatteryState::NoBattery) => None,
            Source::Battery => self.battery_charge,
            Source::Cpu => self.cpu,
            Source::Ram => self.ram,
            Source::Gpu => self.gpu,
            Source::Upload => self.upload,
            Source::Download => self.download,
            Source::Temperature => self.temperature,
            Source::Daylight => self.daylight,
        }
        .filter(|x| x.is_finite())
    }
}
