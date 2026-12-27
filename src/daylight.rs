use serde::Deserialize;
use std::{
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
    time::SystemTime,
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

    pub(crate) fn at(&self, now: SystemTime) -> Option<f64> {
        let unix = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()?
            .as_secs_f64();
        Some(percent(elevation(unix, self.latitude, self.longitude)))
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

fn elevation(unix: f64, lat: f64, lon: f64) -> f64 {
    let d = (unix - 946_728_000.) / 86_400.; // days since J2000 noon
    let g = (357.529 + 0.98560028 * d).to_radians();
    let q = 280.459 + 0.98564736 * d;
    let l = (q + 1.915 * g.sin() + 0.020 * (2. * g).sin()).to_radians();
    let e = (23.439 - 0.00000036 * d).to_radians();
    let ra = (e.cos() * l.sin()).atan2(l.cos());
    let dec = (e.sin() * l.sin()).asin();
    let hours = (18.697375 + 24.065709824279 * d).rem_euclid(24.);
    let h = (hours * 15. + lon).to_radians() - ra;
    let p = lat.to_radians();
    let up = p.sin() * dec.sin() + p.cos() * dec.cos() * h.cos();
    up.clamp(-1., 1.).asin().to_degrees()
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

    #[test]
    fn location_samples_at_fixed_timestamp() {
        let location = Location {
            latitude: 0.,
            longitude: 0.,
        };
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_710_914_400);
        assert!((34.0..35.2).contains(&location.at(now).unwrap()));
        assert!(
            location
                .at(SystemTime::UNIX_EPOCH - std::time::Duration::from_secs(1))
                .is_none()
        );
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
}
