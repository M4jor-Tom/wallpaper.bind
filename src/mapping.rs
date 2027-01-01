use crate::{
    BatteryState, Samples, Source,
    color::{Color, mix},
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cable {
    pub source: Source,
    pub map: Mapping,
    pub bounds: Option<[f64; 2]>,
    #[serde(default)]
    pub overrides: BTreeMap<BatteryState, Value>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Mapping {
    Range { out: [f64; 2] },
    ColorRamp { stops: Vec<Stop<String>> },
    Threshold { stops: Vec<Stop<Value>> },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop<T> {
    pub at: f64,
    pub value: T,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Number(serde_json::Number),
    Color(Color),
}

impl Mapping {
    fn validate_input(&self, bounds: [f64; 2]) -> Result<(), String> {
        if !(bounds[0].is_finite() && bounds[1].is_finite() && bounds[0] < bounds[1]) {
            return Err("bounds must be finite and increasing".into());
        }
        self.validate()
    }

    pub fn resolve_input(
        &self,
        x: Option<f64>,
        bounds: [f64; 2],
    ) -> Result<Option<Output>, String> {
        self.validate_input(bounds)?;
        x.filter(|n| n.is_finite())
            .map(|n| self.apply(n, bounds))
            .transpose()
    }

    fn literal(&self, value: &Value) -> Result<Output, String> {
        match self {
            Self::Range { .. } | Self::Threshold { .. } => Ok(Output::Number(
                value.as_number().ok_or("expected number")?.clone(),
            )),
            Self::ColorRamp { .. } => {
                Color::new(value.as_str().ok_or("expected color")?).map(Output::Color)
            }
        }
    }

    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Range { out } if out.iter().all(|n| n.is_finite()) => Ok(()),
            Self::Range { .. } => Err("range endpoints must be finite".into()),
            Self::ColorRamp { stops } => {
                positions(stops)?;
                if stops.len() < 2 {
                    return Err("a color ramp needs two or more stops".into());
                }
                stops
                    .iter()
                    .try_for_each(|s| Color::new(&s.value).map(drop))
            }
            Self::Threshold { stops } => {
                positions(stops)?;
                if stops[0].at != 0. {
                    return Err("thresholds must start at zero".into());
                }
                for stop in stops {
                    self.literal(&stop.value)?;
                }
                Ok(())
            }
        }
    }

    fn apply(&self, x: f64, bounds: [f64; 2]) -> Result<Output, String> {
        match self {
            Self::Range { out } => serde_json::Number::from_f64(map_range(x, bounds, *out))
                .map(Output::Number)
                .ok_or_else(|| "mapped number is not finite".into()),
            Self::Threshold { stops } => {
                let t = fraction(x, bounds);
                self.literal(&stops[stops.partition_point(|s| s.at <= t) - 1].value)
            }
            Self::ColorRamp { stops } => {
                let t = fraction(x, bounds);
                let end = stops.partition_point(|s| s.at <= t);
                if end == 0 {
                    return Color::new(&stops[0].value).map(Output::Color);
                }
                if end == stops.len() {
                    return Color::new(&stops[end - 1].value).map(Output::Color);
                }
                let (a, b) = (&stops[end - 1], &stops[end]);
                let f = fraction(t, [a.at, b.at]);
                Ok(Output::Color(mix(
                    &Color::new(&a.value)?,
                    &Color::new(&b.value)?,
                    f,
                )))
            }
        }
    }
}

impl Cable {
    fn checked_bounds(&self) -> Result<[f64; 2], String> {
        let bounds = match self.source {
            Source::Upload
            | Source::Download
            | Source::Temperature
            | Source::Fan
            | Source::Forks
            | Source::Power
            | Source::Uptime
            | Source::Displays
            | Source::Typing => self.bounds.ok_or("missing input bounds")?,
            Source::Battery
            | Source::Cpu
            | Source::Ram
            | Source::Gpu
            | Source::Daylight
            | Source::SunArc
            | Source::Moon
            | Source::Season
            | Source::Pressure
            | Source::DiskIo
            | Source::Swap
            | Source::CpuPeak
            | Source::BatteryHealth
            | Source::Wifi
            | Source::Brightness
            | Source::Sound
            | Source::Mic => {
                if self.bounds.is_some_and(|b| b != [0., 100.]) {
                    return Err("percent bounds must be 0–100".into());
                }
                [0., 100.]
            }
        };
        self.map.validate_input(bounds)?;
        if !self.overrides.is_empty() && self.source != Source::Battery {
            return Err("state overrides require a battery source".into());
        }
        for value in self.overrides.values() {
            self.map.literal(value)?;
        }
        Ok(bounds)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.checked_bounds().map(drop)
    }

    pub fn resolve(&self, samples: &Samples) -> Result<Option<Output>, String> {
        let input = self.checked_bounds()?;
        if let Some(value) = samples
            .battery_state
            .and_then(|state| self.overrides.get(&state))
        {
            return self.map.literal(value).map(Some);
        }
        let Some(x) = samples.reading(self.source) else {
            return Ok(None);
        };
        self.map.apply(x, input).map(Some)
    }
}

// Finite endpoints can still overflow when subtracted.
fn fraction(x: f64, [lo, hi]: [f64; 2]) -> f64 {
    let x = x.clamp(lo, hi);
    if (hi - lo).is_infinite() {
        (x * 0.5 - lo * 0.5) / (hi * 0.5 - lo * 0.5)
    } else {
        (x - lo) / (hi - lo)
    }
}
fn map_range(x: f64, [lo, hi]: [f64; 2], [a, b]: [f64; 2]) -> f64 {
    if x <= lo {
        return a;
    }
    if x >= hi {
        return b;
    }
    if (b - a).is_infinite() {
        let t = fraction(x, [lo, hi]);
        return a * (1. - t) + b * t;
    }
    let span = hi - lo;
    let scaled = (x - lo) * (b - a);
    let n = if scaled.is_normal() && span.is_finite() {
        a + scaled / span
    } else {
        a + fraction(x, [lo, hi]) * (b - a)
    };
    n.clamp(a.min(b), a.max(b))
}
fn positions<T>(stops: &[Stop<T>]) -> Result<(), String> {
    if stops.is_empty()
        || stops.iter().any(|s| !(0.0..=1.0).contains(&s.at))
        || stops.windows(2).any(|p| p[0].at >= p[1].at)
    {
        return Err("stops must be strictly increasing positions in 0–1".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_input() {
        let m = Mapping::Range { out: [1., 0.] };
        let input = |x| m.resolve_input(x, [0., 4.]).unwrap();
        assert_eq!(input(None), None);
        assert_eq!(input(Some(f64::NAN)), None);
        let Some(Output::Number(n)) = input(Some(3.)) else {
            panic!()
        };
        assert_eq!(n.as_f64(), Some(0.25));
        assert!(m.resolve_input(None, [1., 1.]).is_err());
        let bad = Mapping::Threshold { stops: vec![] };
        assert!(bad.resolve_input(None, [0., 1.]).is_err());
    }

    #[test]
    fn bounds_depend_on_source_and_range_endpoints_must_be_finite() {
        let mut cable: Cable =
            serde_json::from_str(r#"{"source":"temperature","map":{"kind":"range","out":[1,9]}}"#)
                .unwrap();
        assert!(cable.validate().is_err());
        cable.bounds = Some([10., 50.]);
        let s = Samples {
            temperature: Some(20.),
            ..Samples::default()
        };
        assert_eq!(
            cable.resolve(&s).unwrap(),
            Some(Output::Number(serde_json::Number::from_f64(3.).unwrap()))
        );
        cable.source = Source::Ram;
        assert!(cable.validate().is_err());
        cable.bounds = Some([0., 100.]);
        assert!(cable.validate().is_ok());
        cable.map = Mapping::Range {
            out: [1., f64::INFINITY],
        };
        assert!(cable.validate().is_err());
    }

    #[test]
    fn every_source_reads_its_own_field_and_only_raw_units_need_bounds() {
        // One distinct value per field, so a source wired to its neighbour shows.
        let s = Samples {
            sun_arc: Some(1.),
            moon: Some(2.),
            season: Some(3.),
            pressure: Some(4.),
            fan: Some(5.),
            disk_io: Some(6.),
            swap: Some(7.),
            forks: Some(8.),
            cpu_peak: Some(9.),
            power: Some(10.),
            uptime: Some(11.),
            battery_health: Some(12.),
            wifi: Some(13.),
            brightness: Some(14.),
            displays: Some(15.),
            sound: Some(16.),
            mic: Some(17.),
            typing: Some(18.),
            upload: Some(19.),
            download: Some(20.),
            temperature: Some(21.),
            ..Samples::default()
        };
        for (source, value, bounded) in [
            ("sun_arc", 1., false),
            ("moon", 2., false),
            ("season", 3., false),
            ("pressure", 4., false),
            ("fan", 5., true),
            ("disk_io", 6., false),
            ("swap", 7., false),
            ("forks", 8., true),
            ("cpu_peak", 9., false),
            ("power", 10., true),
            ("uptime", 11., true),
            ("battery_health", 12., false),
            ("wifi", 13., false),
            ("brightness", 14., false),
            ("displays", 15., true),
            ("sound", 16., false),
            ("mic", 17., false),
            ("typing", 18., true),
            ("upload", 19., true),
            ("download", 20., true),
            ("temperature", 21., true),
        ] {
            let mut cable: Cable = serde_json::from_value(serde_json::json!({
                "source": source, "map": {"kind": "range", "out": [0, 100]}
            }))
            .unwrap();
            assert_eq!(cable.validate().is_err(), bounded, "{source}");
            cable.bounds = Some([0., 50.]);
            assert_eq!(cable.validate().is_ok(), bounded, "{source}");
            cable.bounds = Some([0., 100.]);
            let want = Output::Number(serde_json::Number::from_f64(value).unwrap());
            assert_eq!(cable.resolve(&s).unwrap(), Some(want), "{source}");
            assert_eq!(cable.resolve(&Samples::default()).unwrap(), None);
        }
    }

    #[test]
    fn map_range_avoids_overflow_in_intermediate_results() {
        let max = f64::MAX;
        // A wide input span, a wide output span, then an overflowing product.
        assert_eq!(map_range(-max / 2., [-max, max], [2., 2.5]), 2.125);
        assert!((map_range(3., [2., 6.], [-max, max]) / max + 0.5).abs() < 1e-15);
        assert_eq!(map_range(5., [2., 6.], [1., max / 2.]), 0.375 * max);
    }

    #[test]
    fn daylight_keeps_zero_distinct_from_absence() {
        let c: Cable =
            serde_json::from_str(r#"{"source":"daylight","map":{"kind":"range","out":[0,1]}}"#)
                .unwrap();
        for (daylight, want) in [
            (None, None),
            (Some(0.), Some(0.)),
            (Some(50.), Some(0.5)),
            (Some(100.), Some(1.)),
        ] {
            let s = Samples {
                daylight,
                ..Samples::default()
            };
            assert_eq!(
                c.resolve(&s).unwrap(),
                want.map(|n| Output::Number(serde_json::Number::from_f64(n).unwrap()))
            );
        }
    }

    #[test]
    fn precision_absence_and_override_are_distinct() {
        use serde_json::json;
        let mut c: Cable =
            serde_json::from_value(json!({"source":"cpu","map":{"kind":"range","out":[0,25]}}))
                .unwrap();
        for (cpu, want) in [
            (None, None),
            (Some(f64::NAN), None),
            (Some(0.), Some(0.)),
            (Some(58.), Some(14.5)),
            (Some(110.), Some(25.)),
        ] {
            let s = Samples {
                cpu,
                ..Samples::default()
            };
            assert_eq!(
                c.resolve(&s).unwrap(),
                want.map(|n| Output::Number(serde_json::Number::from_f64(n).unwrap()))
            );
        }
        c.source = Source::Battery;
        let s = Samples {
            battery_state: Some(BatteryState::NoBattery),
            battery_charge: Some(50.),
            ..Samples::default()
        };
        assert_eq!(c.resolve(&s).unwrap(), None);
        c.overrides.insert(BatteryState::NoBattery, json!(2));
        assert_eq!(c.resolve(&s).unwrap(), Some(Output::Number(2.into())));
        c.overrides.insert(BatteryState::Plugged, json!({"bad":1}));
        assert!(c.resolve(&s).is_err());
    }

    #[test]
    fn thresholds_switch_at_the_stop_and_validate_every_branch() {
        use serde_json::json;
        let mut c: Cable = serde_json::from_value(json!({"source":"cpu","map":{"kind":"threshold","stops":[{"at":0,"value":0},{"at":0.5,"value":1}]}})).unwrap();
        let s = Samples {
            cpu: Some(50.),
            ..Samples::default()
        };
        assert_eq!(c.resolve(&s).unwrap(), Some(Output::Number(1.into())));
        let Mapping::Threshold { stops } = &mut c.map else {
            unreachable!()
        };
        stops[1].at = 0.;
        assert!(c.resolve(&Samples::default()).is_err());
    }

    #[test]
    fn thresholds_require_numbers_in_stops_and_overrides() {
        use serde_json::json;
        let mut cable: Cable = serde_json::from_value(json!({
            "source": "battery",
            "map": {"kind": "threshold", "stops": [
                {"at": 0, "value": 0},
                {"at": 1, "value": 1}
            ]},
            "overrides": {"NO_BATTERY": true}
        }))
        .unwrap();
        assert!(cable.validate().is_err());
        assert!(
            cable
                .resolve(&Samples {
                    battery_state: Some(BatteryState::NoBattery),
                    ..Samples::default()
                })
                .is_err()
        );

        cable.overrides.insert(BatteryState::NoBattery, json!(2));
        assert!(cable.validate().is_ok());
        for value in [json!(true), json!("choice")] {
            let map = Mapping::Threshold {
                stops: vec![Stop { at: 0., value }],
            };
            assert!(map.resolve_input(None, [0., 100.]).is_err());
        }
    }

    #[test]
    fn color_ramp_requires_two_stops_and_preserves_canonical_endpoints() {
        let mut stops = vec![Stop {
            at: 0.25,
            value: "#FF0000".into(),
        }];
        assert!(
            Mapping::ColorRamp {
                stops: stops.clone()
            }
            .validate()
            .is_err()
        );
        stops.push(Stop {
            at: 0.75,
            value: "#00FF00".into(),
        });
        let map = Mapping::ColorRamp { stops };
        for (x, expected) in [(0., "#ff0000"), (50., "#808000"), (100., "#00ff00")] {
            let Some(Output::Color(color)) = map.resolve_input(Some(x), [0., 100.]).unwrap() else {
                panic!()
            };
            assert_eq!(color.as_str(), expected);
        }
    }

    #[test]
    fn color_ties_and_optional_alpha() {
        for (a, b, want) in [
            ("#ff0000", "#00ff00", "#808000"),
            ("#000000", "#050505", "#020202"),
            ("#00000000", "#ffffff", "#80808080"),
            ("#00000001", "#00000022", "#00000011"),
        ] {
            let c: Cable = serde_json::from_value(serde_json::json!({"source":"battery","map":{"kind":"color_ramp","stops":[{"at":0,"value":a},{"at":1,"value":b}]}})).unwrap();
            let s = Samples {
                battery_charge: Some(50.),
                ..Samples::default()
            };
            let Some(Output::Color(v)) = c.resolve(&s).unwrap() else {
                panic!("missing color")
            };
            assert_eq!(v.as_str(), want);
        }
    }
}
