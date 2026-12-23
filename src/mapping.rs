use crate::{
    BatteryState, Samples, Source,
    color::{Color, mix},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, mem};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cable {
    pub source: Source,
    pub map: Mapping,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<BatteryState, Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Mapping {
    Range { out: [f64; 2] },
    ColorRamp { stops: Vec<Stop<String>> },
    Threshold { stops: Vec<Stop<Value>> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stop<T> {
    pub at: f64,
    pub value: T,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Number(serde_json::Number),
    Color(Color),
    Flag(bool),
    Choice(String),
}

impl Mapping {
    pub fn validate_input(&self, bounds: [f64; 2]) -> Result<(), String> {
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
        let output = match self {
            Self::Range { .. } => Output::Number(finite_number(value)?),
            Self::ColorRamp { .. } => {
                Output::Color(Color::new(value.as_str().ok_or("expected color")?)?)
            }
            Self::Threshold { .. } => match value {
                Value::Number(_) => Output::Number(finite_number(value)?),
                Value::Bool(v) => Output::Flag(*v),
                Value::String(v) => Output::Choice(v.clone()),
                _ => return Err("threshold value must be a number, boolean, or choice".into()),
            },
        };
        Ok(output)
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
                    .try_for_each(|s| self.literal(&Value::String(s.value.clone())).map(drop))
            }
            Self::Threshold { stops } => {
                positions(stops)?;
                if stops[0].at != 0. {
                    return Err("thresholds must start at zero".into());
                }
                let mut kind = None;
                for stop in stops {
                    let value = self.literal(&stop.value)?;
                    let current = mem::discriminant(&value);
                    if kind.is_some_and(|previous| previous != current) {
                        return Err("threshold values must have one type".into());
                    }
                    kind = Some(current);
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
                    return self.literal(&Value::String(stops[0].value.clone()));
                }
                if end == stops.len() {
                    return self.literal(&Value::String(stops[end - 1].value.clone()));
                }
                let (a, b) = (&stops[end - 1], &stops[end]);
                let f = fraction(t, [a.at, b.at]);
                Ok(Output::Color(Color::new(&mix(
                    &Color::new(&a.value)?,
                    &Color::new(&b.value)?,
                    f,
                ))?))
            }
        }
    }
}

fn finite_number(value: &Value) -> Result<serde_json::Number, String> {
    let number = value.as_number().ok_or("expected number")?;
    if number.as_f64().is_some_and(f64::is_finite) {
        Ok(number.clone())
    } else {
        Err("number must be finite".into())
    }
}

impl Cable {
    fn checked_bounds(&self) -> Result<[f64; 2], String> {
        let bounds = match self.source {
            Source::Upload | Source::Download | Source::Temperature => {
                self.bounds.ok_or("missing input bounds")?
            }
            _ => {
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
        let threshold_kind = match &self.map {
            Mapping::Threshold { stops } => {
                Some(mem::discriminant(&self.map.literal(&stops[0].value)?))
            }
            _ => None,
        };
        for value in self.overrides.values() {
            let output = self.map.literal(value)?;
            if threshold_kind.is_some_and(|kind| kind != mem::discriminant(&output)) {
                return Err("threshold overrides must match the stop value type".into());
            }
        }
        Ok(bounds)
    }

    pub fn validate(&self) -> Result<(), String> {
        self.checked_bounds().map(drop)
    }

    pub fn resolve(&self, samples: &Samples) -> Result<Option<Output>, String> {
        let input = self.checked_bounds()?;
        if self.source == Source::Battery
            && let Some(value) = samples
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

// Keep these arithmetic helpers identical to the former editor implementation.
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
        c.overrides.insert(BatteryState::NoBattery, json!(2));
        let s = Samples {
            battery_state: Some(BatteryState::NoBattery),
            ..Samples::default()
        };
        assert_eq!(c.resolve(&s).unwrap(), Some(Output::Number(2.into())));
        c.overrides.insert(BatteryState::Plugged, json!({"bad":1}));
        assert!(c.resolve(&s).is_err());
    }

    #[test]
    fn thresholds_switch_at_the_stop_and_validate_every_branch() {
        use serde_json::json;
        let mut c: Cable = serde_json::from_value(json!({"source":"cpu","map":{"kind":"threshold","stops":[{"at":0,"value":"COLD"},{"at":0.5,"value":"HOT"}]}})).unwrap();
        let s = Samples {
            cpu: Some(50.),
            ..Samples::default()
        };
        assert_eq!(c.resolve(&s).unwrap(), Some(Output::Choice("HOT".into())));
        let Mapping::Threshold { stops } = &mut c.map else {
            unreachable!()
        };
        stops[1].at = 0.;
        assert!(c.resolve(&Samples::default()).is_err());
    }

    #[test]
    fn threshold_overrides_match_the_stop_output_type() {
        use serde_json::json;
        let mut cable: Cable = serde_json::from_value(json!({
            "source": "battery",
            "map": {"kind": "threshold", "stops": [
                {"at": 0, "value": "ON_BATTERY"},
                {"at": 1, "value": "PLUGGED"}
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

        cable
            .overrides
            .insert(BatteryState::NoBattery, json!("ABSENT"));
        assert!(cable.validate().is_ok());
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
