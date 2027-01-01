use serde::Deserialize;
use std::{
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
};

const LOCATION_LIMIT: u64 = 4096;

#[derive(Deserialize)]
pub(crate) struct Location {
    latitude: f64,
    longitude: f64,
}

impl Location {
    pub(crate) fn load(path: &Path) -> Option<Self> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // O_NOFOLLOW and O_NONBLOCK prevent links and FIFO startup hangs.
            #[cfg(target_os = "macos")]
            let (nofollow, nonblock) = (0x100, 0x4);
            #[cfg(target_os = "linux")]
            let (nofollow, nonblock) = if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
                (0x8000, 0x800)
            } else {
                (0x20000, 0x800)
            };
            options.custom_flags(nofollow | nonblock);
        }
        let file = options.open(path).ok()?;
        if !file.metadata().ok()?.is_file() {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(LOCATION_LIMIT + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > LOCATION_LIMIT || bytes.trim_ascii_start().first() != Some(&b'{') {
            return None;
        }
        let location: Self = serde_json::from_slice(&bytes).ok()?;
        ((-90. ..=90.).contains(&location.latitude)
            && (-180. ..=180.).contains(&location.longitude))
        .then_some(location)
    }

    pub(crate) fn at(&self, unix: f64) -> f64 {
        percent(elevation(unix, self.latitude, self.longitude))
    }

    /// 0 at sunrise, 50 at solar noon, 100 at sunset, held through the night. No
    /// reading while the sun does not rise; a sun that does not set spans 24 hours.
    pub(crate) fn sun_arc(&self, unix: f64) -> Option<f64> {
        let sun = sun(unix, self.longitude);
        let cos_sunset = -self.latitude.to_radians().tan() * sun.declination.tan();
        if cos_sunset >= 1. {
            return None;
        }
        let sunset = cos_sunset.max(-1.).acos().to_degrees();
        let angle = (sun.hour_angle.to_degrees() + 180.).rem_euclid(360.) - 180.;
        Some((50. + 50. * angle / sunset).clamp(0., 100.))
    }

    /// 0 at the local winter solstice, 25 at the spring equinox, 50 at the summer
    /// solstice, 75 at the autumn equinox. The equator counts as northern.
    pub(crate) fn season(&self, unix: f64) -> f64 {
        let from_winter = if self.latitude < 0. { 270. } else { 90. };
        let longitude = sun(unix, self.longitude).ecliptic_longitude.to_degrees();
        (longitude + from_winter).rem_euclid(360.) / 3.6
    }
}

pub(crate) fn config_location(xdg: Option<PathBuf>, home: Option<PathBuf>) -> Option<Location> {
    let base = xdg.filter(|path| path.is_absolute()).or_else(|| {
        home.filter(|path| path.is_absolute())
            .map(|home| home.join(".config"))
    })?;
    Location::load(&base.join("wallpaper/location.json"))
}

fn percent(deg: f64) -> f64 {
    100. * ((deg + 6.) / 12.).clamp(0., 1.)
}

/// Where the sun stands, in radians.
struct Sun {
    ecliptic_longitude: f64,
    declination: f64,
    /// Zero when the sun crosses the observer's meridian, growing westwards.
    hour_angle: f64,
}

fn sun(unix: f64, lon: f64) -> Sun {
    let d = (unix - 946_728_000.) / 86_400.; // days since J2000 noon
    let g = (357.529 + 0.98560028 * d).to_radians();
    let q = 280.459 + 0.98564736 * d;
    let l = (q + 1.915 * g.sin() + 0.020 * (2. * g).sin()).to_radians();
    let e = (23.439 - 0.00000036 * d).to_radians();
    let ra = (e.cos() * l.sin()).atan2(l.cos());
    let hours = (18.697375 + 24.065709824279 * d).rem_euclid(24.);
    Sun {
        ecliptic_longitude: l,
        declination: (e.sin() * l.sin()).asin(),
        hour_angle: (hours * 15. + lon).to_radians() - ra,
    }
}

fn elevation(unix: f64, lat: f64, lon: f64) -> f64 {
    let sun = sun(unix, lon);
    let (dec, p) = (sun.declination, lat.to_radians());
    let up = p.sin() * dec.sin() + p.cos() * dec.cos() * sun.hour_angle.cos();
    up.clamp(-1., 1.).asin().to_degrees()
}

/// 0 at the new moon, 50 at the full moon.
// ponytail: mean phase, up to about 14 hours off the true one. Add Meeus's
// periodic terms if an artwork ever needs the exact instant.
pub(crate) fn moon(unix: f64) -> f64 {
    // Counted from the mean new moon of 2000-01-06 (JDE 2451550.09766).
    let lunations = (unix - 947_168_438.) / (29.530588861 * 86_400.);
    100. * lunations.rem_euclid(1.)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_location_uses_absolute_xdg_or_home_config() {
        let f = crate::signals::tests::Fixture::new("config-location");
        f.put("wallpaper/location.json", r#"{"latitude":1,"longitude":2}"#);
        f.put(
            ".config/wallpaper/location.json",
            r#"{"latitude":3,"longitude":4}"#,
        );
        let load = |xdg| config_location(xdg, Some(f.0.clone())).unwrap().latitude;
        assert_eq!(load(Some(f.0.clone())), 1.);
        assert_eq!(load(Some("relative".into())), 3.);
        assert_eq!(load(None), 3.);
    }

    #[test]
    fn location_load_requires_valid_coordinate_object() {
        let f = crate::signals::tests::Fixture::new("location");
        assert!(Location::load(&f.0.join("location.json")).is_none());
        for (contents, valid) in [
            ("not json", false),
            (r#"{"latitude":1}"#, false),
            (r#"{"latitude":"1","longitude":2}"#, false),
            (r#"{"latitude":91,"longitude":0}"#, false),
            (r#"{"latitude":0,"longitude":-181}"#, false),
            (r#"{"latitude":1,"latitude":2,"longitude":3}"#, false),
            (r#"[0,0]"#, false),
            (r#"{"latitude":90,"longitude":-180}"#, true),
            (r#"{"latitude":-90,"longitude":180}"#, true),
        ] {
            f.put("location.json", contents);
            assert_eq!(
                Location::load(&f.0.join("location.json")).is_some(),
                valid,
                "{contents}"
            );
        }
    }

    #[test]
    fn location_load_rejects_links_special_files_and_oversize() {
        let f = crate::signals::tests::Fixture::new("location-file-types");
        let regular = f.0.join("location.json");
        let linked = f.0.join("linked.json");
        f.put("location.json", r#"{"latitude":1,"longitude":2}"#);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&regular, &linked).unwrap();
            assert!(Location::load(&linked).is_none());
            let fifo = f.0.join("fifo");
            assert!(
                std::process::Command::new("mkfifo")
                    .arg(&fifo)
                    .status()
                    .unwrap()
                    .success()
            );
            let path = fifo.clone();
            let (done, result) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = done.send(Location::load(&path).is_none());
            });
            assert!(
                result
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
            );
        }
        let json = r#"{"latitude":1,"longitude":2}"#;
        let exact = format!("{json}{}", " ".repeat(4096 - json.len()));
        assert_eq!(exact.len(), 4096);
        f.put("location.json", &exact);
        assert!(Location::load(&regular).is_some());
        f.put("location.json", &format!("{exact} "));
        assert!(Location::load(&regular).is_none());
    }

    fn place(latitude: f64, longitude: f64) -> Location {
        Location {
            latitude,
            longitude,
        }
    }

    #[test]
    fn location_samples_at_fixed_timestamp() {
        assert!((34.0..35.2).contains(&place(0., 0.).at(1_710_914_400.)));
    }

    #[test]
    fn daylight_curve_and_geometry() {
        for (a, expected) in [
            (-90., 0.),
            (-6., 0.),
            (-3., 25.),
            (0., 50.),
            (3., 75.),
            (6., 100.),
            (90., 100.),
        ] {
            assert_eq!(percent(a), expected);
        }
        // NREL SPA example: 2003-10-17 19:30:30 UTC, before refraction.
        let e = elevation(1_066_419_030., 39.742476, -105.1786);
        assert!((e - 39.87).abs() < 0.1);
        // 80° north: summer midnight and winter noon.
        // Regression value for this solar approximation, before percent clamps it.
        assert!((elevation(1_718_928_000., 80., 0.) - 13.436016).abs() < 0.00001);
        assert_eq!(percent(elevation(1_718_928_000., 80., 0.)), 100.);
        assert_eq!(percent(elevation(1_734_782_400., 80., 0.)), 0.);
        // Equinox at 06:00 UTC. Swapping longitude sign reverses these.
        let t = 1_710_914_400.;
        assert!((elevation(t, 0., 0.) + 1.847305).abs() < 0.00001);
        assert_eq!(percent(elevation(t, 0., 90.)), 100.);
        assert_eq!(percent(elevation(t, 0., -90.)), 0.);
        assert!((34.0..35.2).contains(&percent(elevation(t, 0., 0.))));
    }

    fn near(actual: f64, expected: f64, tolerance: f64) {
        assert!((actual - expected).abs() < tolerance, "{actual} {expected}");
    }

    #[test]
    fn sun_arc_runs_from_sunrise_to_sunset() {
        // 2024-03-20, equinox: up from about 06:07 to 18:07 UTC at 0°, 0°.
        let midnight = 1_710_892_800.;
        let arc = |hour: f64, lat, lon| place(lat, lon).sun_arc(midnight + hour * 3600.).unwrap();
        for (hour, expected) in [(0.5, 0.), (6.124, 0.), (12.124, 50.), (18.124, 100.)] {
            near(arc(hour, 0., 0.), expected, 0.1);
        }
        near(arc(9.124, 0., 0.), 25., 0.1);
        assert_eq!((arc(3., 0., 0.), arc(21., 0., 0.)), (0., 100.)); // held overnight
        // East is ahead of Greenwich, and the hour angle wraps at the date line.
        near(arc(6.124, 0., 90.), 50., 0.1);
        near(arc(0.124, 0., 180.), 50., 0.1);
        near(arc(0.124, 0., -180.), 50., 0.1);
    }

    #[test]
    fn sun_arc_follows_the_length_of_the_day() {
        // 2024-06-20 12:00 UTC: the day lasts longer in the north than in the south.
        let noon = 1_718_884_800.;
        let arc = |hours: f64, lat| place(lat, 0.).sun_arc(noon + hours * 3600.);
        // At 50° N the geometric day is 16.1 h, at 50° S 7.9 h: six hours after noon.
        near(arc(6., 50.).unwrap(), 86.9, 0.3);
        assert_eq!(arc(6., -50.), Some(100.));
        // Polar day spans the whole turn; polar night has no arc at all.
        near(arc(6., 80.).unwrap(), 74.9, 0.3);
        near(arc(-6., 80.).unwrap(), 24.9, 0.3);
        assert_eq!(arc(0., -80.), None);
    }

    #[test]
    fn moon_follows_the_mean_phase() {
        assert_eq!(moon(947_168_438.), 0.);
        near(moon(947_168_438. + 29.530588861 * 86_400. / 4.), 25., 1e-9);
        // New 2024-01-11 11:57 UTC, full 2024-01-25 17:54 UTC, and a phase before 2000:
        // full 1999-12-22 17:31 UTC.
        near((moon(1_704_974_220.) + 50.) % 100., 50., 3.);
        near(moon(1_706_205_240.), 50., 3.);
        near(moon(945_883_860.), 50., 3.);
    }

    #[test]
    fn season_starts_at_the_local_winter_solstice() {
        let season = |unix, lat| place(lat, 0.).season(unix);
        // The 2024 equinoxes and solstices, UTC.
        for (unix, north) in [
            (1_710_903_960., 25.), // 03-20 03:06
            (1_718_916_660., 50.), // 06-20 20:51
            (1_727_009_040., 75.), // 09-22 12:44
        ] {
            near(season(unix, 45.), north, 0.02);
            near(season(unix, 0.), north, 0.02);
            near(season(unix, -45.), (north + 50.) % 100., 0.02);
        }
        // Around 12-21 09:20 the year wraps.
        assert!(season(1_734_772_800. - 86_400., 45.) > 99.);
        assert!(season(1_734_772_800. + 86_400., 45.) < 1.);
    }
}
