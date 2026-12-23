//! Read-only Linux signal collection. Keep one sampler per polling loop: CPU
//! and network observations are intervals, not values from a single snapshot.

use crate::{
    BatteryState, Samples,
    daylight::{self, Location},
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Default)]
pub struct Descriptions {
    pub battery: Option<String>,
    pub gpu: Option<String>,
    pub temperature: Option<String>,
    pub interface: Option<String>,
}

struct Counters {
    interface: String,
    time: Instant,
    rx: Option<u64>,
    tx: Option<u64>,
}

pub struct Sampler {
    root: PathBuf,
    cpu: Option<[u64; 8]>,
    network: Option<Counters>,
    pub descriptions: Descriptions,
    location: Option<Location>,
}

impl Default for Sampler {
    fn default() -> Self {
        let mut sampler = Self::rooted(Path::new("/"));
        sampler.location = daylight::config_location();
        sampler
    }
}

impl Sampler {
    fn rooted(root: &Path) -> Self {
        Self {
            root: root.into(),
            cpu: None,
            network: None,
            descriptions: Descriptions::default(),
            location: None,
        }
    }

    pub fn sample(&mut self) -> Samples {
        let mut samples = if cfg!(target_os = "linux") {
            self.sample_at(Instant::now())
        } else {
            Samples::default()
        };
        samples.daylight = self
            .location
            .as_ref()
            .and_then(|loc| loc.at(std::time::SystemTime::now()));
        samples
    }

    fn sample_at(&mut self, now: Instant) -> Samples {
        let ticks = cpu_ticks(&self.root.join("proc/stat"));
        let cpu = self
            .cpu
            .zip(ticks)
            .and_then(|(old, new)| cpu_percent(old, new));
        self.cpu = ticks;

        let network = default_interface(&self.root).map(|interface| {
            let stats = self
                .root
                .join("sys/class/net")
                .join(&interface)
                .join("statistics");
            Counters {
                interface,
                time: now,
                rx: number(&stats.join("rx_bytes")),
                tx: number(&stats.join("tx_bytes")),
            }
        });
        let mut s = Samples {
            cpu,
            ram: ram_percent(&self.root.join("proc/meminfo")),
            ..Default::default()
        };
        if let (Some(a), Some(b)) = (&self.network, &network)
            && a.interface == b.interface
        {
            let seconds = b.time.saturating_duration_since(a.time).as_secs_f64();
            if seconds > 0. {
                let rate = |old: Option<u64>, new: Option<u64>| {
                    Some(new?.checked_sub(old?)? as f64 * 8e-6 / seconds)
                };
                s.download = rate(a.rx, b.rx);
                s.upload = rate(a.tx, b.tx);
            }
        }
        self.descriptions.interface = network.as_ref().map(|n| n.interface.clone());
        self.network = network;

        (s.battery_state, s.battery_charge, self.descriptions.battery) =
            battery(&self.root.join("sys/class/power_supply"));
        (self.descriptions.gpu, s.gpu) = gpu(&self.root.join("sys/class/drm")).unzip();
        (self.descriptions.temperature, s.temperature) =
            temperature(&self.root.join("sys/class")).unzip();
        s
    }
}

fn text(path: &Path) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().into())
}
fn number(path: &Path) -> Option<u64> {
    text(path)?.parse().ok()
}
fn pct(path: &Path) -> Option<f64> {
    let n = text(path)?.parse().ok()?;
    (0.0..=100.0).contains(&n).then_some(n)
}
fn entries(dir: &Path) -> Option<Vec<PathBuf>> {
    let mut paths = fs::read_dir(dir)
        .ok()?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    paths.sort();
    Some(paths)
}
fn name(path: &Path) -> &str {
    path.file_name().and_then(|s| s.to_str()).unwrap_or("")
}

fn cpu_ticks(path: &Path) -> Option<[u64; 8]> {
    let stat = fs::read_to_string(path).ok()?;
    let mut fields = stat.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let mut ticks = [0; 8]; // guest and guest_nice already appear in user and nice
    for t in &mut ticks {
        *t = fields.next()?.parse().ok()?;
    }
    Some(ticks)
}

fn cpu_percent(old: [u64; 8], new: [u64; 8]) -> Option<f64> {
    let mut total = 0u64;
    let mut idle = 0;
    for i in 0..8 {
        let delta = new[i].checked_sub(old[i])?;
        total = total.checked_add(delta)?;
        if i == 3 || i == 4 {
            idle += delta;
        }
    }
    (total != 0).then(|| (total - idle) as f64 * 100. / total as f64)
}

fn ram_percent(path: &Path) -> Option<f64> {
    let info = fs::read_to_string(path).ok()?;
    let kb = |key| {
        info.lines().find_map(|line| {
            let mut fields = line.strip_prefix(key)?.split_whitespace();
            let n = fields.next()?.parse::<u64>().ok()?;
            (fields.next()? == "kB").then_some(n)
        })
    };
    let (total, available) = (kb("MemTotal:")?, kb("MemAvailable:")?);
    (total > 0 && available <= total).then(|| (total - available) as f64 * 100. / total as f64)
}

/// First use an up, non-reject IPv4 default route, then try IPv6. Within
/// each family pick lowest metric, breaking ties by interface name.
fn default_interface(root: &Path) -> Option<String> {
    for (file, ipv6) in [("proc/net/route", false), ("proc/net/ipv6_route", true)] {
        let Ok(routes) = fs::read_to_string(root.join(file)) else {
            continue;
        };
        let best = routes
            .lines()
            .filter_map(|line| {
                let f: Vec<_> = line.split_whitespace().collect();
                let (metric, flags, iface) = if ipv6 {
                    if *f.first()? != "00000000000000000000000000000000"
                        || *f.get(1)? != "00"
                        || *f.get(3)? != "00"
                    {
                        return None;
                    }
                    (
                        u32::from_str_radix(f.get(5)?, 16).ok()?,
                        f.get(8)?,
                        f.get(9)?,
                    )
                } else {
                    if *f.get(1)? != "00000000" || *f.get(7)? != "00000000" {
                        return None;
                    }
                    (f.get(6)?.parse().ok()?, f.get(3)?, f.first()?)
                };
                let flags = u32::from_str_radix(flags, 16).ok()?;
                (flags & 0x201 == 1 && name(Path::new(iface)) == *iface).then_some((metric, *iface))
            })
            .min();
        if let Some((_, iface)) = best {
            return Some(iface.into());
        }
    }
    None
}

/// The first present system battery in lexicographic sysfs name order is primary.
fn battery(dir: &Path) -> (Option<BatteryState>, Option<f64>, Option<String>) {
    let Some(supplies) = entries(dir) else {
        return (None, None, None);
    };
    let mut primary = None;
    let mut unknown_battery = false;
    let (mut online, mut offline, mut unknown_supply) = (false, false, false);
    for supply in supplies {
        if text(&supply.join("scope")).as_deref() == Some("Device") {
            continue;
        }
        match text(&supply.join("type")).as_deref() {
            Some("Battery") => {
                // Drivers without the optional present attribute expose the battery itself.
                match fs::read_to_string(supply.join("present")) {
                    Ok(s) if s.trim() == "1" => {
                        primary.get_or_insert(supply);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        primary.get_or_insert(supply);
                    }
                    Ok(s) if s.trim() == "0" => (),
                    _ => unknown_battery = true,
                }
            }
            Some(_) => match number(&supply.join("online")) {
                Some(1 | 2) => online = true, // fixed or programmable online supply
                Some(0) => offline = true,
                _ => unknown_supply = true,
            },
            None => {
                unknown_battery = true;
                unknown_supply = true;
            }
        }
    }
    let Some(p) = primary else {
        return (
            (!unknown_battery).then_some(BatteryState::NoBattery),
            None,
            None,
        );
    };
    let state = if online {
        Some(BatteryState::Plugged)
    } else if offline && !unknown_supply {
        Some(BatteryState::OnBattery)
    } else {
        match text(&p.join("status")).as_deref() {
            Some("Charging") => Some(BatteryState::Plugged),
            Some("Discharging") => Some(BatteryState::OnBattery),
            _ => None,
        }
    };
    let ratio = |now, full| {
        let (now, full) = (number(&p.join(now))?, number(&p.join(full))?);
        (full > 0).then(|| (now as f64 * 100. / full as f64).min(100.))
    };
    let charge = ratio("energy_now", "energy_full")
        .or_else(|| ratio("charge_now", "charge_full"))
        .or_else(|| pct(&p.join("capacity")));
    (state, charge, Some(name(&p).into()))
}

fn indexed(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

fn gpu(dir: &Path) -> Option<(String, f64)> {
    entries(dir)?
        .into_iter()
        .filter(|p| indexed(name(p), "card"))
        .find_map(|p| Some((name(&p).into(), pct(&p.join("device/gpu_busy_percent"))?)))
}

fn temperature(class: &Path) -> Option<(String, f64)> {
    let mut sensors = Vec::new();
    for chip in entries(&class.join("hwmon")).unwrap_or_default() {
        let driver = text(&chip.join("name")).unwrap_or_default();
        for p in entries(&chip).unwrap_or_default() {
            let Some(channel) = name(&p)
                .strip_suffix("_input")
                .filter(|c| indexed(c, "temp"))
            else {
                continue;
            };
            // Drivers need not expose a fault flag. If they do, require a clear flag.
            match fs::read_to_string(chip.join(format!("{channel}_fault"))) {
                Ok(flag) if flag.trim() == "0" => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                _ => continue,
            }
            let label = text(&chip.join(format!("{channel}_label"))).unwrap_or_default();
            let rank =
                if label.starts_with("Package id") || matches!(label.as_str(), "Tdie" | "Tctl") {
                    0
                } else if matches!(
                    driver.as_str(),
                    "coretemp" | "k10temp" | "zenpower" | "cpu_thermal"
                ) {
                    2
                } else {
                    3
                };
            sensors.push((
                rank,
                format!("{} {driver} {channel} {label}", name(&chip))
                    .trim_end()
                    .to_owned(),
                p,
            ));
        }
    }
    for zone in entries(&class.join("thermal"))
        .unwrap_or_default()
        .into_iter()
        .filter(|p| indexed(name(p), "thermal_zone"))
    {
        let kind = text(&zone.join("type")).unwrap_or_default();
        let rank = if matches!(
            kind.as_str(),
            "x86_pkg_temp" | "cpu-thermal" | "cpu_thermal"
        ) {
            1
        } else {
            3
        };
        sensors.push((rank, format!("{} {kind}", name(&zone)), zone.join("temp")));
    }
    sensors.sort();
    sensors.into_iter().find_map(|(_, label, path)| {
        Some((label, text(&path)?.parse::<i64>().ok()? as f64 / 1000.))
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;

    pub(crate) struct Fixture(pub(crate) PathBuf);

    impl Fixture {
        pub(crate) fn new(name: &str) -> Self {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join(format!("target/signals-{}-{name}", std::process::id()));
            fs::create_dir_all(root.parent().unwrap()).unwrap();
            fs::create_dir(&root).unwrap();
            Self(root)
        }
        pub(crate) fn put(&self, path: &str, value: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, value).unwrap();
        }
        fn remove(&self, path: &str) {
            fs::remove_file(self.0.join(path)).unwrap();
        }
        fn counters(&self, iface: &str, rx: &str, tx: &str) {
            for (counter, value) in [("rx_bytes", rx), ("tx_bytes", tx)] {
                self.put(
                    &format!("sys/class/net/{iface}/statistics/{counter}"),
                    value,
                );
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn daylight_is_private_to_the_sampler_location() {
        let f = Fixture::new("daylight");
        f.put("location.json", r#"{"latitude":0,"longitude":0}"#);
        let mut sampler = Sampler::rooted(&f.0);
        sampler.location = Location::load(&f.0.join("location.json"));
        assert!(sampler.sample().daylight.is_some());
        sampler.location = None;
        assert_eq!(sampler.sample().daylight, None);
    }

    #[test]
    fn default_route_rates_need_two_consecutive_counters() {
        let f = Fixture::new("rates");
        let mut sampler = Sampler::rooted(&f.0);
        let start = Instant::now();
        let mut tick = |secs| {
            let s = sampler.sample_at(start + Duration::from_secs(secs));
            (s.download, s.upload)
        };
        let route = "eth1 00000000 00000000 0001 0 0 99 00000000\neth0 00000000 00000000 0001 0 0 1 00000000";
        f.put("proc/net/route", route);
        f.counters("eth0", "50", "10");
        assert_eq!(tick(0), (None, None));
        f.counters("eth0", "1000050", "250010");
        assert_eq!(tick(1), (Some(8.), Some(2.)));
        assert_eq!(tick(2), (Some(0.), Some(0.)));
        f.counters("eth0", "0", "750010"); // RX reset; TX over two seconds
        assert_eq!(tick(4), (None, Some(2.)));
        f.remove("sys/class/net/eth0/statistics/tx_bytes");
        assert_eq!(tick(5), (Some(0.), None));
        f.counters("eth0", "0", "800000");
        assert_eq!(tick(6), (Some(0.), None));
        f.counters("eth1", "300", "500");
        f.put("proc/net/route", route.lines().next().unwrap());
        assert_eq!(tick(7), (None, None));
        assert_eq!(tick(8), (Some(0.), Some(0.)));
        f.remove("proc/net/route");
        assert_eq!(tick(9), (None, None));
        f.put("proc/net/route", route.lines().next().unwrap());
        assert_eq!(tick(10), (None, None));
    }
    #[test]
    fn ipv6_default_used_when_ipv4_has_no_usable_default() {
        let f = Fixture::new("ipv6");
        f.put(
            "proc/net/route",
            "eth0 00000000 00000000 0201 0 0 0 00000000",
        );
        let zero = "00000000000000000000000000000000";
        f.put(
            "proc/net/ipv6_route",
            &format!("{zero} 00 {zero} 00 {zero} 00000258 0 0 00000001 eth6"),
        );
        assert_eq!(default_interface(&f.0).as_deref(), Some("eth6"));
    }

    #[test]
    fn cpu_counts_iowait_as_idle_and_guest_only_once() {
        let f = Fixture::new("cpu");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || sampler.sample_at(Instant::now());
        f.put("proc/stat", "cpu 1 1 1 1 1 1 1 1 1 1\ncpu0 0");
        f.put(
            "proc/meminfo",
            "MemTotal: 400 kB\nMemFree: 1 kB\nMemAvailable: 100 kB\n",
        );
        let first = read();
        assert_eq!((first.cpu, first.ram), (None, Some(75.)));
        f.put("proc/stat", "cpu 3 2 2 4 2 1 1 1 3 2");
        assert_eq!(read().cpu, Some(50.));
        f.put("proc/stat", "cpu 3 2 2 5 2 1 1 1 3 2");
        assert_eq!(read().cpu, Some(0.));
        assert_eq!(read().cpu, None); // no elapsed ticks
        f.remove("proc/stat");
        f.put("proc/meminfo", "MemTotal: 0 kB");
        let missing = read();
        assert_eq!((missing.cpu, missing.ram), (None, None));
        f.put("proc/stat", "cpu 10 10 10 10 10 10 10 10");
        assert_eq!(read().cpu, None);
    }

    #[test]
    fn battery_tracks_presence_external_power_and_fractional_primary_charge() {
        let f = Fixture::new("power");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || {
            let s = sampler.sample_at(Instant::now());
            (
                s.battery_state,
                s.battery_charge,
                sampler.descriptions.battery.clone(),
            )
        };
        let put = |path, value| f.put(&format!("sys/class/power_supply/{path}"), value);
        use BatteryState::*;
        assert_eq!(read(), (None, None, None));
        put("AC/type", "Mains");
        put("AC/online", "1");
        put("BAT0/type", "Battery");
        put("BAT0/present", "0");
        assert_eq!(read(), (Some(NoBattery), None, None));
        put("BAT2/type", "Battery");
        put("BAT2/capacity", "8");
        put("BAT0/present", "1");
        put("BAT0/energy_now", "625");
        put("BAT0/energy_full", "1000");
        put("BAT0/capacity", "62");
        assert_eq!(read(), (Some(Plugged), Some(62.5), Some("BAT0".into())));
        put("BAT0/energy_now", "1000");
        put("BAT0/status", "Full");
        assert_eq!(read().0, Some(Plugged));
        put("AC/online", "0");
        assert_eq!(read().0, Some(OnBattery));
        f.remove("sys/class/power_supply/AC/online");
        assert_eq!(read().0, None); // full alone does not establish AC state
        put("BAT0/status", "Discharging");
        f.remove("sys/class/power_supply/BAT0/energy_full");
        put("BAT0/charge_now", "5");
        put("BAT0/charge_full", "8");
        assert_eq!(read(), (Some(OnBattery), Some(62.5), Some("BAT0".into())));
        f.remove("sys/class/power_supply/BAT0/charge_now");
        assert_eq!(read().1, Some(62.));
    }

    #[test]
    fn named_sensors_distinguish_zero_missing_and_preferred_package() {
        let f = Fixture::new("sensors");
        let mut sampler = Sampler::rooted(&f.0);
        f.put("sys/class/drm/card0/device/mem_info_vram_used", "0");
        assert_eq!(sampler.sample_at(Instant::now()).gpu, None);
        f.put("sys/class/drm/card1/device/gpu_busy_percent", "0");
        f.put("sys/class/hwmon/hwmon0/name", "acpitz");
        f.put("sys/class/hwmon/hwmon0/temp1_input", "38000");
        f.put("sys/class/thermal/thermal_zone0/type", "x86_pkg_temp");
        f.put("sys/class/thermal/thermal_zone0/temp", "43250");
        let s = sampler.sample_at(Instant::now());
        assert_eq!((s.gpu, s.temperature), (Some(0.), Some(43.25)));
        assert_eq!(sampler.descriptions.gpu.as_deref(), Some("card1"));
        assert!(
            sampler
                .descriptions
                .temperature
                .as_ref()
                .unwrap()
                .contains("x86_pkg_temp")
        );
        f.put("sys/class/hwmon/hwmon1/name", "coretemp");
        f.put("sys/class/hwmon/hwmon1/temp2_label", "Package id 0");
        f.put("sys/class/hwmon/hwmon1/temp2_input", "61750");
        assert_eq!(sampler.sample_at(Instant::now()).temperature, Some(61.75));
        assert!(
            sampler
                .descriptions
                .temperature
                .as_ref()
                .unwrap()
                .contains("Package id 0")
        );
    }

    #[test]
    fn hwmon_fault_skips_channel_until_cleared() {
        let f = Fixture::new("temperature-fault");
        let mut sampler = Sampler::rooted(&f.0);
        f.put("sys/class/hwmon/hwmon0/name", "coretemp");
        f.put("sys/class/hwmon/hwmon0/temp1_label", "Package id 0");
        f.put("sys/class/hwmon/hwmon0/temp1_input", "0");
        let fault = "sys/class/hwmon/hwmon0/temp1_fault";
        let fallback = "sys/class/hwmon/hwmon0/temp2_input";
        f.put(fault, "1\n");
        f.put(fallback, "42500");
        assert_eq!(sampler.sample_at(Instant::now()).temperature, Some(42.5));
        f.remove(fallback);
        assert_eq!(sampler.sample_at(Instant::now()).temperature, None);
        f.put(fault, "0\n");
        assert_eq!(sampler.sample_at(Instant::now()).temperature, Some(0.));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_sensor_does_not_reuse_last_reading() {
        use std::os::unix::fs::PermissionsExt;
        let f = Fixture::new("permissions");
        let path = "sys/class/drm/card0/device/gpu_busy_percent";
        f.put(path, "77");
        let mut sampler = Sampler::rooted(&f.0);
        assert_eq!(sampler.sample_at(Instant::now()).gpu, Some(77.));
        fs::set_permissions(f.0.join(path), fs::Permissions::from_mode(0o000)).unwrap();
        // Privileged CI can bypass mode bits. In that case force a failed read instead.
        if fs::read(f.0.join(path)).is_ok() {
            f.remove(path);
        }
        assert_eq!(sampler.sample_at(Instant::now()).gpu, None);
        assert_eq!(sampler.descriptions.gpu, None);
    }
}
