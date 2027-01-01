mod color;
mod daylight;
mod mapping;
mod signals;
pub use color::Color;
pub use mapping::{Cable, Mapping, Output, Stop};
use serde::Deserialize;
pub use signals::Sampler;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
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
    SunArc,
    Moon,
    Season,
    Pressure,
    Fan,
    DiskIo,
    Swap,
    Forks,
    CpuPeak,
    Power,
    Uptime,
    BatteryHealth,
    Wifi,
    Brightness,
    Displays,
    Sound,
    Mic,
    Typing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BatteryState {
    OnBattery,
    Plugged,
    NoBattery,
}

/// An instant, as opposed to a reading: the charger was connected or removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Plug,
    Unplug,
}

#[derive(Clone, Debug, Default)]
pub struct Samples {
    /// What happened since the previous sample.
    pub events: BTreeSet<Event>,
    pub battery_state: Option<BatteryState>,
    pub battery_charge: Option<f64>,
    pub cpu: Option<f64>,
    pub ram: Option<f64>,
    pub gpu: Option<f64>,
    /// Mbit/s sent over the default route.
    pub upload: Option<f64>,
    /// Mbit/s received over the default route.
    pub download: Option<f64>,
    /// °C, of the CPU where a sensor tells which one it is.
    pub temperature: Option<f64>,
    pub daylight: Option<f64>,
    /// The sun's way across the sky: 0 at sunrise, 50 at solar noon, 100 at sunset.
    pub sun_arc: Option<f64>,
    /// The lunar phase: 0 new, 50 full, 100 new again.
    pub moon: Option<f64>,
    /// The local year: 0 at the winter solstice, 50 at the summer solstice.
    pub season: Option<f64>,
    /// The share of time some task waited for the CPU, memory or I/O, whichever is worst.
    pub pressure: Option<f64>,
    /// The fastest fan, in RPM.
    pub fan: Option<f64>,
    /// The share of time the busiest disk was at work.
    pub disk_io: Option<f64>,
    pub swap: Option<f64>,
    /// Processes created per second.
    pub forks: Option<f64>,
    /// The load of the busiest core.
    pub cpu_peak: Option<f64>,
    /// Watts drawn from the battery, 0 unless it is discharging.
    pub power: Option<f64>,
    /// Hours since boot.
    pub uptime: Option<f64>,
    /// What a full charge holds, against the battery's design.
    pub battery_health: Option<f64>,
    /// The quality of the best wireless link.
    pub wifi: Option<f64>,
    pub brightness: Option<f64>,
    /// How many displays are connected.
    pub displays: Option<f64>,
    /// 100 while anything plays, else 0.
    pub sound: Option<f64>,
    /// 100 while anything records, else 0.
    pub mic: Option<f64>,
    /// Keys per second on the built-in keyboard.
    pub typing: Option<f64>,
}

impl Samples {
    fn reading(&self, source: Source) -> Option<f64> {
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
            Source::SunArc => self.sun_arc,
            Source::Moon => self.moon,
            Source::Season => self.season,
            Source::Pressure => self.pressure,
            Source::Fan => self.fan,
            Source::DiskIo => self.disk_io,
            Source::Swap => self.swap,
            Source::Forks => self.forks,
            Source::CpuPeak => self.cpu_peak,
            Source::Power => self.power,
            Source::Uptime => self.uptime,
            Source::BatteryHealth => self.battery_health,
            Source::Wifi => self.wifi,
            Source::Brightness => self.brightness,
            Source::Displays => self.displays,
            Source::Sound => self.sound,
            Source::Mic => self.mic,
            Source::Typing => self.typing,
        }
        .filter(|x| x.is_finite())
    }
}
