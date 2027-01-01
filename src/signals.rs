//! Read-only Linux signal collection. What `Counters::since` fills is an interval
//! between two samples, not a value from a single snapshot: keep one sampler per
//! polling loop, and expect none of it in the first sample.

use crate::{
    BatteryState, Event, Samples, Source,
    daylight::{self, Location},
};
use std::cell::LazyCell;
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

/// The running totals that interval readings compare between two samples. One
/// that no listed source needs stays empty, and so does its reading.
struct Counters {
    time: Instant,
    cpu: Option<[u64; 8]>,
    cores: BTreeMap<String, [u64; 8]>,
    forks: Option<u64>,
    keyboard: Option<u64>,
    /// Milliseconds spent doing I/O, by device.
    disks: BTreeMap<String, u64>,
    interface: Option<String>,
    rx: Option<u64>,
    tx: Option<u64>,
}

impl Counters {
    fn since(&self, old: &Self, s: &mut Samples) {
        let cpu = old.cpu.zip(self.cpu);
        s.cpu = cpu.and_then(|(old, new)| cpu_percent(old, new));

        s.cpu_peak = self
            .cores
            .iter()
            .filter_map(|(core, ticks)| cpu_percent(*old.cores.get(core)?, *ticks))
            .reduce(f64::max);

        let seconds = self.time.saturating_duration_since(old.time).as_secs_f64();
        let rate = |old: Option<u64>, new: Option<u64>, unit: f64| {
            let total = new?.checked_sub(old?)?;
            (seconds > 0.).then(|| total as f64 * unit / seconds)
        };
        s.forks = rate(old.forks, self.forks, 1.);
        // A press and a release each raise one interrupt.
        s.typing = rate(old.keyboard, self.keyboard, 0.5);
        // A thousand milliseconds per second make 100 %.
        s.disk_io = self
            .disks
            .iter()
            .filter_map(|(disk, ms)| rate(old.disks.get(disk).copied(), Some(*ms), 0.1))
            .reduce(f64::max)
            .map(|n| n.min(100.));
        if self.interface == old.interface {
            s.download = rate(old.rx, self.rx, 8e-6);
            s.upload = rate(old.tx, self.tx, 8e-6);
        }
    }
}

pub struct Sampler {
    root: PathBuf,
    counters: Option<Counters>,
    /// The last known charger state: `OnBattery` or `Plugged`, nothing else.
    charger: Option<BatteryState>,
    location: Option<Location>,
    /// The sources and events to sample. `None` is all of them.
    sources: Option<Vec<Source>>,
    events: Option<Vec<Event>>,
}

impl Default for Sampler {
    fn default() -> Self {
        let mut sampler = Self::rooted(Path::new("/"));
        sampler.location = daylight::config_location(
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
            std::env::var_os("HOME").map(PathBuf::from),
        );
        sampler
    }
}

impl Sampler {
    fn rooted(root: &Path) -> Self {
        Self {
            root: root.into(),
            counters: None,
            charger: None,
            location: None,
            sources: None,
            events: None,
        }
    }

    /// Sample only what these sources and events need. Any other reading is `None`
    /// and its files stay closed.
    #[must_use]
    pub fn only(mut self, sources: &[Source], events: &[Event]) -> Self {
        self.sources = Some(sources.into());
        self.events = Some(events.into());
        self
    }

    fn wants(&self, source: Source) -> bool {
        self.sources
            .as_ref()
            .is_none_or(|all| all.contains(&source))
    }

    fn wants_event(&self, event: Event) -> bool {
        self.events.as_ref().is_none_or(|all| all.contains(&event))
    }

    /// What `read` gives if the source is wanted, else nothing.
    fn when<T: Default>(&self, source: Source, read: impl FnOnce() -> T) -> T {
        self.wants(source).then(read).unwrap_or_default()
    }

    pub fn sample(&mut self) -> Samples {
        let mut samples = if cfg!(target_os = "linux") {
            self.sample_at(Instant::now())
        } else {
            Samples::default()
        };
        self.sky(SystemTime::now(), &mut samples);
        samples
    }

    fn sky(&self, now: SystemTime, s: &mut Samples) {
        let Ok(since_epoch) = now.duration_since(SystemTime::UNIX_EPOCH) else {
            return;
        };
        let unix = since_epoch.as_secs_f64();
        let location = self.location.as_ref();
        s.moon = self.when(Source::Moon, || Some(daylight::moon(unix)));
        s.daylight = self.when(Source::Daylight, || Some(location?.at(unix)));
        s.sun_arc = self.when(Source::SunArc, || location?.sun_arc(unix));
        s.season = self.when(Source::Season, || Some(location?.season(unix)));
    }

    fn count(&self, time: Instant) -> Counters {
        use Source::*;
        let root = &self.root;
        // What several sources share is read once, if any of them is listed.
        let stat = LazyCell::new(|| fs::read_to_string(root.join("proc/stat")).unwrap_or_default());
        let interface = if self.wants(Download) || self.wants(Upload) {
            default_interface(root)
        } else {
            None
        };
        let bytes = |counter| {
            let net = root.join("sys/class/net").join(interface.as_ref()?);
            number(&net.join("statistics").join(counter))
        };
        Counters {
            time,
            cpu: self.when(Cpu, || {
                let mut ticks = stat.lines().filter_map(cpu_ticks);
                Some(ticks.find(|(label, _)| *label == "cpu")?.1)
            }),
            cores: self.when(CpuPeak, || {
                let ticks = stat.lines().filter_map(cpu_ticks);
                ticks
                    .filter(|(label, _)| *label != "cpu")
                    .map(|(label, ticks)| (label.into(), ticks))
                    .collect()
            }),
            forks: self.when(Forks, || {
                stat.lines()
                    .find_map(|line| line.strip_prefix("processes ")?.parse().ok())
            }),
            keyboard: self.when(Typing, || {
                keyboard_interrupts(&root.join("proc/interrupts"))
            }),
            disks: self.when(DiskIo, || disks(&root.join("proc/diskstats"))),
            rx: self.when(Download, || bytes("rx_bytes")),
            tx: self.when(Upload, || bytes("tx_bytes")),
            interface,
        }
    }

    fn sample_at(&mut self, now: Instant) -> Samples {
        use Source::*;
        let mut s = Samples::default();
        let counters = self.count(now);
        if let Some(old) = &self.counters {
            counters.since(old, &mut s);
        }
        self.counters = Some(counters);

        let proc = self.root.join("proc");
        let meminfo =
            LazyCell::new(|| fs::read_to_string(proc.join("meminfo")).unwrap_or_default());
        s.ram = self.when(Ram, || used_percent(&meminfo, "MemTotal:", "MemAvailable:"));
        s.swap = self.when(Swap, || used_percent(&meminfo, "SwapTotal:", "SwapFree:"));
        s.pressure = self.when(Pressure, || pressure(&proc.join("pressure")));
        s.uptime = self.when(Uptime, || uptime(&proc.join("uptime")));
        s.wifi = self.when(Wifi, || wifi(&proc.join("net/wireless")));
        let pcms = LazyCell::new(|| pcms(&proc.join("asound")));
        s.sound = self.when(Sound, || Some(streaming(pcms.as_ref()?, "p")));
        s.mic = self.when(Mic, || Some(streaming(pcms.as_ref()?, "c")));

        let class = self.root.join("sys/class");
        let charger =
            self.wants(Battery) || self.wants_event(Event::Plug) || self.wants_event(Event::Unplug);
        let power_supply = LazyCell::new(|| battery(&class.join("power_supply"), charger));
        if charger {
            s.battery_state = power_supply.0;
        }
        let battery = || power_supply.1.as_deref();
        s.battery_charge = self.when(Battery, || charge(battery()?));
        s.battery_health = self.when(BatteryHealth, || health(battery()?));
        s.power = self.when(Power, || power(battery()?));
        let event = match (self.charger, s.battery_state) {
            (Some(BatteryState::OnBattery), Some(BatteryState::Plugged)) => Some(Event::Plug),
            (Some(BatteryState::Plugged), Some(BatteryState::OnBattery)) => Some(Event::Unplug),
            _ => None,
        };
        s.events
            .extend(event.filter(|event| self.wants_event(*event)));
        if let Some(BatteryState::OnBattery | BatteryState::Plugged) = s.battery_state {
            self.charger = s.battery_state;
        }

        let drm = LazyCell::new(|| entries(&class.join("drm")));
        s.gpu = self.when(Gpu, || gpu(drm.as_ref()?));
        s.displays = self.when(Displays, || Some(displays(drm.as_ref()?)));
        s.brightness = self.when(Brightness, || brightness(&class.join("backlight")));
        let chips = LazyCell::new(|| chips(&class.join("hwmon")));
        s.temperature = self.when(Temperature, || temperature(&chips, &class.join("thermal")));
        s.fan = self.when(Fan, || fan(&chips));
        s
    }
}

fn text(path: &Path) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().into())
}
fn number(path: &Path) -> Option<u64> {
    text(path)?.parse().ok()
}
fn amount(text: &str) -> Option<f64> {
    let n: f64 = text.parse().ok()?;
    (n.is_finite() && n >= 0.).then_some(n)
}
fn pct(path: &Path) -> Option<f64> {
    amount(&text(path)?)
}
fn percent(part: u64, whole: u64) -> Option<f64> {
    (whole > 0).then(|| (part as f64 * 100. / whole as f64).min(100.))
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

fn cpu_ticks(line: &str) -> Option<(&str, [u64; 8])> {
    let mut fields = line.split_whitespace();
    let label = fields.next().filter(|label| label.starts_with("cpu"))?;
    let mut ticks = [0; 8]; // guest and guest_nice already appear in user and nice
    for t in &mut ticks {
        *t = fields.next()?.parse().ok()?;
    }
    Some((label, ticks))
}

fn cpu_percent(old: [u64; 8], new: [u64; 8]) -> Option<f64> {
    let mut total = 0u64;
    let mut idle = 0;
    for i in 0..8 {
        // Linux iowait can decrease between otherwise usable snapshots.
        let delta = new[i].saturating_sub(old[i]);
        total = total.checked_add(delta)?;
        if i == 3 || i == 4 {
            idle += delta;
        }
    }
    percent(total - idle, total)
}

/// Interrupts of the PS/2 keyboard, summed over the CPUs.
fn keyboard_interrupts(path: &Path) -> Option<u64> {
    // Rows follow a header in ascending order, so `1:` is the second or third line. The
    // kernel formats what is asked for: a small buffer keeps it from doing them all.
    let file = BufReader::with_capacity(512, fs::File::open(path).ok()?);
    let lines = file.lines().take(3);
    lines.map_while(Result::ok).find_map(|line| {
        let mut fields = line.split_whitespace();
        (fields.next()? == "1:" && fields.next_back()? == "i8042")
            .then(|| fields.map_while(|n| n.parse::<u64>().ok()).sum())
    })
}

/// Partitions have rows too, which never exceed that of their disk.
fn disks(diskstats: &Path) -> BTreeMap<String, u64> {
    let stats = text(diskstats).unwrap_or_default();
    let busy = stats.lines().filter_map(|line| {
        let mut fields = line.split_whitespace().skip(2);
        Some((fields.next()?.into(), fields.nth(9)?.parse().ok()?))
    });
    busy.collect()
}

fn used_percent(meminfo: &str, total: &str, free: &str) -> Option<f64> {
    let kb = |key| {
        meminfo.lines().find_map(|line| {
            let mut fields = line.strip_prefix(key)?.split_whitespace();
            let n = fields.next()?.parse::<u64>().ok()?;
            (fields.next()? == "kB").then_some(n)
        })
    };
    let total = kb(total)?;
    percent(total.checked_sub(kb(free)?)?, total)
}

/// The share of the last ten seconds in which some task was stalled.
fn pressure(dir: &Path) -> Option<f64> {
    let stalls = ["cpu", "memory", "io"].into_iter().filter_map(|resource| {
        let stalls = text(&dir.join(resource))?;
        let some = stalls
            .lines()
            .find_map(|line| line.strip_prefix("some avg10="))?;
        amount(some.split_whitespace().next()?)
    });
    stalls.reduce(f64::max).map(|n| n.min(100.))
}

fn uptime(path: &Path) -> Option<f64> {
    Some(amount(text(path)?.split_whitespace().next()?)? / 3600.)
}

fn wifi(path: &Path) -> Option<f64> {
    let quality = text(path)?
        .lines()
        .skip(2) // headers
        .filter_map(|link| {
            let quality = link.split_whitespace().nth(2)?;
            quality.trim_end_matches('.').parse().ok()
        })
        .max()?;
    // ponytail: 70 is the scale of cfg80211's wireless-extensions layer. A driver's
    // real maximum needs netlink, which the dependency rule forbids.
    percent(quality, 70)
}

/// What every sound card can stream: `pcm<N>p` for playback, `pcm<N>c` for capture.
fn pcms(asound: &Path) -> Option<Vec<PathBuf>> {
    let cards = entries(asound)?;
    let cards = cards.iter().filter(|card| indexed(name(card), "card"));
    Some(cards.filter_map(|card| entries(card)).flatten().collect())
}

/// 100 if a stream of this direction runs, else 0.
fn streaming(pcms: &[PathBuf], direction: &str) -> f64 {
    let running = pcms
        .iter()
        .filter(|pcm| {
            name(pcm)
                .strip_suffix(direction)
                .is_some_and(|n| indexed(n, "pcm"))
        })
        .filter_map(|pcm| entries(pcm))
        .flatten()
        .filter(|stream| indexed(name(stream), "sub"))
        .any(|stream| {
            let status = text(&stream.join("status")).unwrap_or_default();
            status.lines().next() == Some("state: RUNNING")
        });
    if running { 100. } else { 0. }
}

/// First use an up, non-reject IPv4 default route, then try IPv6. Within
/// each family pick lowest metric, breaking ties by interface name.
fn default_interface(root: &Path) -> Option<String> {
    'family: for (file, ipv6) in [("proc/net/route", false), ("proc/net/ipv6_route", true)] {
        let Ok(file) = fs::File::open(root.join(file)) else {
            continue;
        };
        let mut routes = BufReader::new(file);
        let mut line = String::new();
        let mut best: Option<(u32, String)> = None;
        loop {
            line.clear();
            match routes.read_line(&mut line) {
                Ok(0) => break,
                Err(_) => continue 'family,
                Ok(_) => (),
            }
            if let Some((metric, iface)) = default_route(&line, ipv6)
                && best
                    .as_ref()
                    .is_none_or(|(m, name)| (metric, iface) < (*m, name.as_str()))
            {
                best = Some((metric, iface.into()));
            }
        }
        if let Some((_, iface)) = best {
            return Some(iface);
        }
    }
    None
}

fn default_route(line: &str, ipv6: bool) -> Option<(u32, &str)> {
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
}

/// The first present system battery in lexicographic sysfs name order is primary.
/// The state only means something with `charger`: without it, the files that tell
/// stay closed, because asking the charger can take milliseconds.
fn battery(dir: &Path, charger: bool) -> (Option<BatteryState>, Option<PathBuf>) {
    let Some(supplies) = entries(dir) else {
        return (None, None);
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
            Some(_) if !charger => (),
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
        return ((!unknown_battery).then_some(BatteryState::NoBattery), None);
    };
    let state = if !charger {
        None
    } else if online {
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
    (state, Some(p))
}

fn ratio(dir: &Path, part: &str, whole: &str) -> Option<f64> {
    percent(number(&dir.join(part))?, number(&dir.join(whole))?)
}

fn charge(battery: &Path) -> Option<f64> {
    ratio(battery, "energy_now", "energy_full")
        .or_else(|| ratio(battery, "charge_now", "charge_full"))
        .or_else(|| Some(pct(&battery.join("capacity"))?.min(100.)))
}

fn health(battery: &Path) -> Option<f64> {
    ratio(battery, "energy_full", "energy_full_design")
        .or_else(|| ratio(battery, "charge_full", "charge_full_design"))
}

fn power(battery: &Path) -> Option<f64> {
    if text(&battery.join("status"))? != "Discharging" {
        return Some(0.);
    }
    // Some drivers count a discharge as negative.
    let micro = |file| {
        let n: i64 = text(&battery.join(file))?.parse().ok()?;
        Some(n.unsigned_abs() as f64)
    };
    micro("power_now")
        .map(|microwatts| microwatts / 1e6)
        .or_else(|| Some(micro("current_now")? * micro("voltage_now")? / 1e12))
}

fn indexed(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix)
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
}

fn gpu(drm: &[PathBuf]) -> Option<f64> {
    drm.iter()
        .filter(|p| indexed(name(p), "card"))
        .find_map(|p| pct(&p.join("device/gpu_busy_percent")).filter(|n| *n <= 100.))
}

fn displays(drm: &[PathBuf]) -> f64 {
    let connected = drm.iter().filter(|p| {
        name(p)
            .split_once('-')
            .is_some_and(|(card, connector)| indexed(card, "card") && !connector.is_empty())
            && text(&p.join("status")).as_deref() == Some("connected")
    });
    connected.count() as f64
}

fn brightness(backlights: &Path) -> Option<f64> {
    let backlights = entries(backlights)?;
    backlights
        .iter()
        .find_map(|p| ratio(p, "brightness", "max_brightness"))
}

/// Every hwmon chip with its files.
fn chips(hwmon: &Path) -> Vec<(PathBuf, Vec<PathBuf>)> {
    let chips = entries(hwmon).unwrap_or_default().into_iter();
    chips
        .filter_map(|chip| {
            let files = entries(&chip)?;
            Some((chip, files))
        })
        .collect()
}

/// The `<kind><N>_input` files of a chip, faulty channels left out.
fn channels<'a>(files: &'a [PathBuf], kind: &'a str) -> impl Iterator<Item = &'a PathBuf> {
    files.iter().filter(move |p| {
        let Some(channel) = name(p).strip_suffix("_input").filter(|c| indexed(c, kind)) else {
            return false;
        };
        // Drivers need not expose a fault flag. If they do, require a clear flag.
        match fs::read_to_string(p.with_file_name(format!("{channel}_fault"))) {
            Ok(flag) => flag.trim() == "0",
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        }
    })
}

/// Dell's driver asks the firmware: milliseconds, during which every core stalls.
fn fan(chips: &[(PathBuf, Vec<PathBuf>)]) -> Option<f64> {
    let fans = chips.iter().flat_map(|(_, files)| channels(files, "fan"));
    Some(fans.filter_map(|p| number(p)).max()? as f64)
}

fn temperature(chips: &[(PathBuf, Vec<PathBuf>)], thermal: &Path) -> Option<f64> {
    let mut sensors = Vec::new();
    for (chip, files) in chips {
        let driver = text(&chip.join("name")).unwrap_or_default();
        for p in channels(files, "temp") {
            let label = p.with_file_name(name(p).replace("_input", "_label"));
            let label = text(&label).unwrap_or_default();
            let rank = if label == "Tdie" {
                -1 // Tctl may include a fan-control offset.
            } else if label.starts_with("Package id") || label == "Tctl" {
                0
            } else if matches!(
                driver.as_str(),
                "coretemp" | "k10temp" | "zenpower" | "cpu_thermal"
            ) {
                2
            } else {
                3
            };
            sensors.push((rank, p.clone()));
        }
    }
    for zone in entries(thermal)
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
        sensors.push((rank, zone.join("temp")));
    }
    sensors.sort();
    sensors
        .into_iter()
        .find_map(|(_, path)| Some(text(&path)?.parse::<i64>().ok()? as f64 / 1000.))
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
    fn the_sky_needs_a_clock_and_the_sun_a_location() {
        let f = Fixture::new("sky");
        f.put("location.json", r#"{"latitude":0,"longitude":0}"#);
        let mut sampler = Sampler::rooted(&f.0);
        let read = |s: Samples| [s.moon, s.daylight, s.sun_arc, s.season].map(|r| r.is_some());
        assert_eq!(read(sampler.sample()), [true, false, false, false]);
        sampler.location = Location::load(&f.0.join("location.json"));
        assert_eq!(read(sampler.sample()), [true; 4]);
        let mut before_epoch = Samples::default();
        sampler.sky(
            SystemTime::UNIX_EPOCH - Duration::from_secs(1),
            &mut before_epoch,
        );
        assert_eq!(read(before_epoch), [false; 4]);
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
        assert_eq!(tick(1), (None, None));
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
            "eth0 00000000 00000000 0201 0 0 0 00000000\n\
             eth1 00000000 00000000 0001 0 0 0 000000FF\n\
             eth2 01000000 00000000 0001 0 0 0 00000000",
        );
        let zero = "00000000000000000000000000000000";
        f.put(
            "proc/net/ipv6_route",
            &format!(
                "{zero} 00 {zero} 40 {zero} 00000001 0 0 00000001 src\n\
                      {zero} 40 {zero} 00 {zero} 00000001 0 0 00000001 subnet\n\
                      {zero} 00 {zero} 00 {zero} 00000258 0 0 00000001 eth6"
            ),
        );
        assert_eq!(default_interface(&f.0).as_deref(), Some("eth6"));
    }

    #[test]
    fn default_route_uses_metric_then_name_across_a_large_table() {
        let f = Fixture::new("route-order");
        let mut routes = "eth0 00000000 00000000 0001 0 0 99 00000000\n".repeat(1000);
        routes.push_str(
            "eth2 00000000 00000000 0001 0 0 1 00000000\n\
                         eth1 00000000 00000000 0001 0 0 1 00000000",
        );
        f.put("proc/net/route", &routes);
        assert_eq!(default_interface(&f.0).as_deref(), Some("eth1"));
    }

    #[test]
    fn cpu_ignores_a_decrease_in_iowait() {
        let old = [100, 0, 50, 1000, 20, 0, 0, 0];
        let new = [110, 0, 55, 1080, 19, 0, 0, 0];
        assert_eq!(cpu_percent(old, new), Some(1500. / 95.));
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
        f.put("proc/meminfo", "MemTotal: 0 kB\nMemAvailable: 0 kB");
        let missing = read();
        assert_eq!((missing.cpu, missing.ram), (None, None));
        f.put("proc/meminfo", "MemTotal: 10 kB\nMemAvailable: 11 kB");
        assert_eq!(read().ram, None);
        f.put("proc/stat", "cpu 10 10 10 10 10 10 10 10");
        assert_eq!(read().cpu, None);
    }

    #[test]
    fn battery_tracks_presence_external_power_and_fractional_primary_charge() {
        let f = Fixture::new("power");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || {
            let s = sampler.sample_at(Instant::now());
            (s.battery_state, s.battery_charge)
        };
        let put = |path, value| f.put(&format!("sys/class/power_supply/{path}"), value);
        use BatteryState::*;
        assert_eq!(read(), (None, None));
        put("AC/type", "Mains");
        put("AC/online", "1");
        put("BAT0/type", "Battery");
        put("BAT0/present", "0");
        assert_eq!(read(), (Some(NoBattery), None));
        put("BAT2/type", "Battery");
        put("BAT2/capacity", "8");
        put("BAT0/present", "1");
        put("BAT0/energy_now", "625");
        put("BAT0/energy_full", "1000");
        put("BAT0/capacity", "62");
        assert_eq!(read(), (Some(Plugged), Some(62.5)));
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
        assert_eq!(read(), (Some(OnBattery), Some(62.5)));
        f.remove("sys/class/power_supply/BAT0/charge_now");
        assert_eq!(read().1, Some(62.));
    }

    #[test]
    fn charger_events_mark_changes_of_the_last_known_state() {
        let f = Fixture::new("charger");
        let mut sampler = Sampler::rooted(&f.0);
        let put = |path, value| f.put(&format!("sys/class/power_supply/{path}"), value);
        put("AC/type", "Mains");
        put("BAT/type", "Battery");
        let mut tick = |online, present| {
            put("AC/online", online);
            put("BAT/present", present);
            let s = sampler.sample_at(Instant::now());
            (s.battery_state, Vec::from_iter(s.events))
        };
        use BatteryState::*;
        use Event::*;
        assert_eq!(tick("?", "1"), (None, vec![]));
        assert_eq!(tick("0", "1"), (Some(OnBattery), vec![])); // first known state
        assert_eq!(tick("1", "1"), (Some(Plugged), vec![Plug]));
        assert_eq!(tick("1", "1"), (Some(Plugged), vec![])); // never twice in a row
        assert_eq!(tick("0", "1"), (Some(OnBattery), vec![Unplug]));
        assert_eq!(tick("0", "1"), (Some(OnBattery), vec![]));
        // Neither an unreadable state nor an absent battery hides or fakes a change.
        for (online, present, gap) in [("?", "1", None), ("1", "0", Some(NoBattery))] {
            assert_eq!(tick(online, present), (gap, vec![]));
            assert_eq!(tick("0", "1"), (Some(OnBattery), vec![]));
            assert_eq!(tick(online, present), (gap, vec![]));
            assert_eq!(tick("1", "1"), (Some(Plugged), vec![Plug]));
            assert_eq!(tick(online, present), (gap, vec![]));
            assert_eq!(tick("0", "1"), (Some(OnBattery), vec![Unplug]));
        }
    }

    #[test]
    fn event_names_are_snake_case() {
        let events: Vec<Event> = serde_json::from_str(r#"["plug","unplug"]"#).unwrap();
        assert_eq!(events, [Event::Plug, Event::Unplug]);
    }

    #[test]
    fn battery_distinguishes_optional_attributes_from_failed_or_invalid_reads() {
        let f = Fixture::new("optional-battery");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || sampler.sample_at(Instant::now());
        let put = |path, value| f.put(&format!("sys/class/power_supply/{path}"), value);
        put("BAT/type", "Battery");
        put("BAT/status", "Charging");
        put("BAT/energy_now", "1");
        put("BAT/energy_full", "0");
        put("BAT/capacity", "85");
        put("AC/type", "Mains");
        put("AC/online", "0");
        put("USB/type", "USB"); // unknown online state: use the battery status
        let s = read();
        assert_eq!(
            (s.battery_state, s.battery_charge),
            (Some(BatteryState::Plugged), Some(85.))
        );
        for invalid in ["-1", "inf", "NaN"] {
            put("BAT/capacity", invalid);
            assert_eq!(read().battery_charge, None);
        }
        for (capacity, expected) in [("0", 0.), ("62.5", 62.5), ("101", 100.)] {
            put("BAT/capacity", capacity);
            assert_eq!(read().battery_charge, Some(expected));
        }
        put("BAT/energy_now", "105");
        put("BAT/energy_full", "100");
        assert_eq!(read().battery_charge, Some(100.));
        put("BAT/present", "invalid");
        assert_eq!(read().battery_state, None);
        f.remove("sys/class/power_supply/BAT/present");
        put("BAT/present/child", ""); // directory: read error, not NotFound
        assert_eq!(read().battery_state, None);
    }

    #[test]
    fn named_sensors_distinguish_zero_missing_and_preferred_package() {
        let f = Fixture::new("sensors");
        let mut sampler = Sampler::rooted(&f.0);
        f.put("sys/class/drm/card0/device/mem_info_vram_used", "0");
        assert_eq!(sampler.sample_at(Instant::now()).gpu, None);
        f.put("sys/class/drm/card/device/gpu_busy_percent", "66");
        f.put("sys/class/drm/card0-HDMI/device/gpu_busy_percent", "77");
        f.put("sys/class/drm/card0/device/gpu_busy_percent", "101");
        f.put("sys/class/drm/card1/device/gpu_busy_percent", "0");
        f.put("sys/class/hwmon/hwmon0/name", "acpitz");
        f.put("sys/class/hwmon/hwmon0/temp1_input", "38000");
        f.put("sys/class/thermal/thermal_zone0/type", "x86_pkg_temp");
        f.put("sys/class/thermal/thermal_zone0/temp", "43250");
        let s = sampler.sample_at(Instant::now());
        assert_eq!((s.gpu, s.temperature), (Some(0.), Some(43.25)));
        f.put("sys/class/hwmon/hwmon1/name", "coretemp");
        f.put("sys/class/hwmon/hwmon1/temp2_label", "Package id 0");
        f.put("sys/class/hwmon/hwmon1/temp2_input", "61750");
        assert_eq!(sampler.sample_at(Instant::now()).temperature, Some(61.75));
    }

    #[test]
    fn temperature_prefers_tdie_over_offset_tctl() {
        let f = Fixture::new("ryzen");
        let put = |path, value| f.put(&format!("sys/class/hwmon/hwmon0/{path}"), value);
        put("name", "k10temp");
        put("temp1_label", "Tctl");
        put("temp1_input", "60000");
        put("temp2_label", "Tdie");
        put("temp2_input", "50000");
        let mut sampler = Sampler::rooted(&f.0);
        assert_eq!(sampler.sample_at(Instant::now()).temperature, Some(50.));
        f.put("sys/class/thermal/thermal_zone0/type", "x86_pkg_temp");
        f.put("sys/class/thermal/thermal_zone0/temp", "43000");
        put("temp2_fault/child", "");
        assert_eq!(sampler.sample_at(Instant::now()).temperature, Some(60.));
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

    #[test]
    fn pressure_is_the_worst_recent_stall() {
        let f = Fixture::new("pressure");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || sampler.sample_at(Instant::now()).pressure;
        let put = |file, avg10| {
            f.put(
                &format!("proc/pressure/{file}"),
                &format!(
                    "some avg10={avg10} avg60=98.00 avg300=98.00 total=9\n\
                     full avg10=99.00 avg60=99.00 avg300=99.00 total=9"
                ),
            );
        };
        assert_eq!(read(), None);
        for invalid in ["-1", "inf", "NaN", "?"] {
            put("cpu", invalid);
            assert_eq!(read(), None);
        }
        put("memory", "0.00");
        assert_eq!(read(), Some(0.));
        put("io", "4.87");
        assert_eq!(read(), Some(4.87));
        put("cpu", "7.50");
        assert_eq!(read(), Some(7.5));
        put("memory", "100.01");
        assert_eq!(read(), Some(100.));
        for file in ["cpu", "memory", "io"] {
            f.put(&format!("proc/pressure/{file}"), "full avg10=1.00");
        }
        assert_eq!(read(), None);
    }

    #[test]
    fn fan_is_the_fastest_channel_without_a_fault() {
        let f = Fixture::new("fan");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || {
            let s = sampler.sample_at(Instant::now());
            (s.fan, s.temperature)
        };
        let put = |path, value| f.put(&format!("sys/class/hwmon/{path}"), value);
        put("hwmon0/temp1_input", "9000");
        put("hwmon0/fan1_max", "9000");
        put("hwmon0/fan_input", "9000");
        assert_eq!(read(), (None, Some(9.)));
        put("hwmon0/fan1_input", "0");
        assert_eq!(read(), (Some(0.), Some(9.)));
        put("hwmon0/fan2_input", "900");
        put("hwmon1/fan1_input", "2500");
        put("hwmon1/fan2_input", "1200");
        assert_eq!(read(), (Some(2500.), Some(9.)));
        put("hwmon1/fan1_fault", "1");
        assert_eq!(read().0, Some(1200.));
        put("hwmon1/fan1_fault", "0");
        assert_eq!(read().0, Some(2500.));
    }

    #[test]
    fn disk_io_is_the_busiest_disk_over_the_interval() {
        let f = Fixture::new("disk");
        let mut sampler = Sampler::rooted(&f.0);
        let start = Instant::now();
        let mut tick = |secs| sampler.sample_at(start + Duration::from_secs(secs)).disk_io;
        // The thirteenth field is the time spent doing I/O; its neighbours are decoys.
        let put = |disks: &[(&str, u64)]| {
            let row = |(disk, ms): &(&str, u64)| {
                format!(
                    "   8       0 {disk} 1 2 3 4 5 6 7 8 {} {ms} {} 12\n",
                    ms * 3,
                    ms * 5
                )
            };
            f.put("proc/diskstats", &disks.iter().map(row).collect::<String>());
        };
        put(&[("sda", 1000), ("sdb", 5000)]);
        assert_eq!(tick(0), None);
        put(&[("sda", 1500), ("sdb", 5100)]);
        assert_eq!(tick(0), None); // no time elapsed
        put(&[("sda", 2000), ("sdb", 5300)]);
        assert_eq!(tick(2), Some(25.));
        // A reset, a disk that still counts, and a new one with nothing to compare with.
        put(&[("sda", 0), ("sdb", 5400), ("sdc", 900)]);
        assert_eq!(tick(3), Some(10.));
        assert_eq!(tick(4), Some(0.));
        put(&[("sdb", 9000)]);
        assert_eq!(tick(5), Some(100.));
        f.put("proc/diskstats", "8 0 sdb 1 2 3");
        assert_eq!(tick(6), None);
        put(&[("sdb", 9000)]);
        assert_eq!(tick(7), None);
    }

    #[test]
    fn swap_needs_a_swap_area() {
        let f = Fixture::new("swap");
        let mut sampler = Sampler::rooted(&f.0);
        for (meminfo, expected) in [
            (
                "SwapCached: 9 kB\nSwapTotal: 400 kB\nSwapFree: 100 kB",
                Some(75.),
            ),
            ("SwapTotal: 400 kB\nSwapFree: 400 kB", Some(0.)),
            ("SwapTotal: 0 kB\nSwapFree: 0 kB", None),
            ("SwapTotal: 10 kB\nSwapFree: 11 kB", None),
            ("SwapFree: 10 kB", None),
            ("SwapTotal: 10 kB", None),
            ("SwapTotal: 10\nSwapFree: 5", None),
        ] {
            f.put("proc/meminfo", meminfo);
            let s = sampler.sample_at(Instant::now());
            assert_eq!((s.swap, s.ram), (expected, None), "{meminfo}");
        }
    }

    #[test]
    fn forks_and_cpu_peak_compare_two_samples() {
        let f = Fixture::new("stat");
        let mut sampler = Sampler::rooted(&f.0);
        let start = Instant::now();
        let mut tick = |secs| {
            let s = sampler.sample_at(start + Duration::from_secs(secs));
            (s.cpu, s.cpu_peak, s.forks)
        };
        let put = |stat| f.put("proc/stat", stat);
        put("cpu 0 0 0 0 0 0 0 0\ncpu0 0 0 0 0 0 0 0 0\ncpu2 0 0 0 0 0 0 0 0\nprocesses 100");
        assert_eq!(tick(0), (None, None, None));
        // All cores together are never the busiest one. cpu1 came online just now.
        put(
            "cpu 9 0 0 1 0 0 0 0\ncpu0 1 0 0 3 0 0 0 0\ncpu1 7 0 0 0 0 0 0 0\n\
             cpu2 3 0 0 1 0 0 0 0\nintr 5 6\nprocesses 130\nprocs_running 4",
        );
        assert_eq!(tick(2), (Some(90.), Some(75.), Some(15.)));
        put(
            "cpu 10 0 0 2 0 0 0 0\ncpu0 1 0 0 3 0 0 0 0\ncpu1 8 0 0 1 0 0 0 0\n\
             cpu2 3 0 0 1 0 0 0 0\nprocesses 100",
        );
        assert_eq!(tick(3), (Some(50.), Some(50.), None)); // fewer processes: a reset
        put("cpu 11 0 0 3 0 0 0 0\ncpu1 9 0 0 1 0 0 0 0\nprocesses 110");
        assert_eq!(tick(3), (Some(50.), Some(100.), None)); // no time elapsed, ticks did
        assert_eq!(tick(4), (None, None, Some(0.))); // no ticks elapsed
        put("cpu 11 0 0 4 0 0 0 0");
        assert_eq!(tick(5), (Some(0.), None, None));
        put("cpu 11 0 0 5 0 0 0 0\ncpu1 9 0 0 1 0 0 0 0\nprocesses 110");
        assert_eq!(tick(6), (Some(0.), None, None));
    }

    #[test]
    fn power_is_what_the_primary_battery_gives() {
        let f = Fixture::new("watts");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || sampler.sample_at(Instant::now()).power;
        let put = |path, value| f.put(&format!("sys/class/power_supply/{path}"), value);
        put("AC/type", "Mains");
        put("AC/status", "Discharging");
        put("AC/power_now", "1000000");
        put("BAT0/type", "Battery");
        put("BAT0/present", "0");
        put("BAT0/status", "Discharging");
        put("BAT0/power_now", "1000000");
        assert_eq!(read(), None); // no battery
        put("BAT1/type", "Battery");
        put("BAT2/type", "Battery");
        put("BAT2/status", "Discharging");
        put("BAT2/power_now", "1000000");
        assert_eq!(read(), None); // unknown status
        for idle in ["Charging", "Full", "Not charging", "Unknown"] {
            put("BAT1/status", idle);
            assert_eq!(read(), Some(0.));
        }
        put("BAT1/status", "Discharging\n");
        assert_eq!(read(), None); // no usable figure
        put("BAT1/current_now", "-1250000");
        assert_eq!(read(), None);
        put("BAT1/voltage_now", "16000000");
        assert_eq!(read(), Some(20.));
        put("BAT1/power_now", "?");
        assert_eq!(read(), Some(20.));
        for power in ["7500000", "-7500000"] {
            put("BAT1/power_now", power);
            assert_eq!(read(), Some(7.5));
        }
    }

    #[test]
    fn battery_health_compares_full_charge_with_the_design() {
        let f = Fixture::new("health");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || sampler.sample_at(Instant::now()).battery_health;
        let put = |path, value| f.put(&format!("sys/class/power_supply/{path}"), value);
        put("BAT0/type", "Battery");
        put("BAT0/energy_full", "40");
        put("BAT0/charge_full", "30");
        assert_eq!(read(), None);
        put("BAT0/charge_full_design", "0");
        assert_eq!(read(), None);
        put("BAT0/charge_full_design", "40");
        assert_eq!(read(), Some(75.));
        put("BAT0/energy_full_design", "50");
        assert_eq!(read(), Some(80.));
        put("BAT0/energy_full_design", "39"); // a new battery can exceed its design
        assert_eq!(read(), Some(100.));
        put("BAT0/present", "0");
        assert_eq!(read(), None);
    }

    #[test]
    fn uptime_is_in_hours() {
        let f = Fixture::new("uptime");
        let mut sampler = Sampler::rooted(&f.0);
        for (uptime, expected) in [
            ("5400.00 9999.99\n", Some(1.5)),
            ("0.00 0.00\n", Some(0.)),
            ("-1 0", None),
            ("", None),
        ] {
            f.put("proc/uptime", uptime);
            assert_eq!(sampler.sample_at(Instant::now()).uptime, expected);
        }
    }

    #[test]
    fn wifi_is_the_best_link_out_of_seventy() {
        let f = Fixture::new("wifi");
        let mut sampler = Sampler::rooted(&f.0);
        let header = "Inter-| sta-|   Quality        |   Discarded packets\n \
                      face | tus | link level noise |  nwid  crypt   frag\n";
        for (links, expected) in [
            ("", None),
            ("wlan0: 0000    0.    0.    0.  0 0 0", Some(0.)),
            (
                "wlan0: 0000   35.  -75.  -256  0 0\n wlan1: 0000  14  -90.  -256  0 0",
                Some(50.),
            ),
            ("wlan0: 0000   14.\nwlan1: 0000  56.  -54.", Some(80.)),
            ("wlan0: 0000   99.  -11.  -256", Some(100.)),
            ("wlan0: 0000   ?  -11.  -256", None),
        ] {
            f.put("proc/net/wireless", &format!("{header}{links}"));
            assert_eq!(sampler.sample_at(Instant::now()).wifi, expected, "{links}");
        }
    }

    #[test]
    fn brightness_reads_the_first_complete_backlight() {
        let f = Fixture::new("brightness");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || sampler.sample_at(Instant::now()).brightness;
        let put = |path, value| f.put(&format!("sys/class/backlight/{path}"), value);
        assert_eq!(read(), None);
        put("a/brightness", "1"); // no maximum: not this one
        put("b/brightness", "30");
        put("b/max_brightness", "120");
        put("c/brightness", "9");
        put("c/max_brightness", "10");
        assert_eq!(read(), Some(25.));
        put("b/brightness", "121");
        assert_eq!(read(), Some(100.));
        put("b/max_brightness", "0"); // no full level to compare with: the next one
        assert_eq!(read(), Some(90.));
    }

    #[test]
    fn displays_counts_connected_connectors() {
        let f = Fixture::new("displays");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || sampler.sample_at(Instant::now()).displays;
        let put = |path, value| f.put(&format!("sys/class/drm/{path}/status"), value);
        assert_eq!(read(), None);
        put("card0", "connected");
        put("card-DP-1", "connected");
        put("card0-", "connected");
        put("renderD128", "connected");
        put("card0-DP-1", "disconnected\n");
        assert_eq!(read(), Some(0.));
        put("card0-eDP-1", "connected\n");
        put("card1-HDMI-A-1", "connected\n");
        assert_eq!(read(), Some(2.));
    }

    #[test]
    fn sound_and_mic_tell_running_streams_by_direction() {
        let f = Fixture::new("streams");
        let mut sampler = Sampler::rooted(&f.0);
        let mut read = || {
            let s = sampler.sample_at(Instant::now());
            (s.sound, s.mic)
        };
        let put = |path, value| f.put(&format!("proc/asound/{path}"), value);
        let running = "state: RUNNING\nowner_pid   : 1234\n";
        assert_eq!(read(), (None, None));
        put("version", "ALSA");
        put("card0/pcm0p/sub0/status", "closed\n");
        put(
            "card0/pcm0c/sub0/status",
            "state: PREPARED\nstate: RUNNING\n",
        );
        put("PCH/pcm0p/sub0/status", running);
        put("card0/codec0p/sub0/status", running);
        put("card0/pcm0p/info/status", running);
        assert_eq!(read(), (Some(0.), Some(0.)));
        put("card1/pcm31p/sub2/status", running);
        assert_eq!(read(), (Some(100.), Some(0.)));
        put("card1/pcm31p/sub2/status", "closed\n");
        put("card0/pcm6c/sub0/status", running);
        assert_eq!(read(), (Some(0.), Some(100.)));
    }

    #[test]
    fn typing_halves_the_keyboard_interrupts() {
        let f = Fixture::new("typing");
        let mut sampler = Sampler::rooted(&f.0);
        let start = Instant::now();
        let mut tick = |secs| sampler.sample_at(start + Duration::from_secs(secs)).typing;
        let put = |first, second, device| {
            f.put(
                "proc/interrupts",
                &format!(
                    "            CPU0       CPU1\n   0:  7 7  IR-IO-APIC  2-edge  timer\n   \
                     1:  {first}  {second}  IR-IO-APIC  1-edge  {device}\n  \
                     12:  {first}  999  IR-IO-APIC  12-edge  i8042\n"
                ),
            );
        };
        put(100, 10, "i8042");
        assert_eq!(tick(0), None);
        put(108, 14, "i8042");
        assert_eq!(tick(0), None); // no time elapsed
        put(120, 22, "i8042");
        assert_eq!(tick(2), Some(5.));
        assert_eq!(tick(3), Some(0.));
        put(0, 1, "i8042");
        assert_eq!(tick(4), None); // reset
        put(0, 3, "other");
        assert_eq!(tick(5), None);
        put(0, 5, "i8042");
        assert_eq!(tick(6), None);
        f.remove("proc/interrupts");
        assert_eq!(tick(7), None);
    }

    /// Every variant, in order: serde numbers them.
    fn every<T: serde::de::DeserializeOwned>() -> Vec<T> {
        use serde::de::value::{Error, U32Deserializer};
        let variant = |i| T::deserialize(U32Deserializer::<Error>::new(i)).ok();
        (0..).map_while(variant).collect()
    }

    /// A path, its content at the first and the second sample, and who needs it.
    type File = (&'static str, [&'static str; 2], &'static [Source]);

    /// A machine where every source reads and the charger gets connected.
    const MACHINE: &[File] = {
        use Source::*;
        const SUPPLY: &[Source] = &[Battery, BatteryHealth, Power];
        &[
            (
                "proc/stat",
                [
                    "cpu 0 0 0 0 0 0 0 0\ncpu0 0 0 0 0 0 0 0 0\nprocesses 1",
                    "cpu 1 0 0 1 0 0 0 0\ncpu0 1 0 0 1 0 0 0 0\nprocesses 2",
                ],
                &[Cpu, CpuPeak, Forks],
            ),
            (
                "proc/meminfo",
                ["MemTotal: 2 kB\nMemAvailable: 1 kB\nSwapTotal: 2 kB\nSwapFree: 1 kB"; 2],
                &[Ram, Swap],
            ),
            ("proc/pressure/io", ["some avg10=1.00"; 2], &[Pressure]),
            ("proc/uptime", ["3600.00 1.00"; 2], &[Uptime]),
            (
                "proc/net/wireless",
                ["face\nface\nwlan0: 0000 35."; 2],
                &[Wifi],
            ),
            (
                "proc/net/route",
                ["eth0 00000000 00000000 0001 0 0 1 00000000"; 2],
                &[Upload, Download],
            ),
            (
                "sys/class/net/eth0/statistics/rx_bytes",
                ["1", "2"],
                &[Download],
            ),
            (
                "sys/class/net/eth0/statistics/tx_bytes",
                ["1", "2"],
                &[Upload],
            ),
            ("proc/interrupts", ["1: 1 i8042", "1: 3 i8042"], &[Typing]),
            (
                "proc/diskstats",
                ["8 0 sda 0 0 0 0 0 0 0 0 0 1", "8 0 sda 0 0 0 0 0 0 0 0 0 2"],
                &[DiskIo],
            ),
            (
                "proc/asound/card0/pcm0p/sub0/status",
                ["closed"; 2],
                &[Sound],
            ),
            ("proc/asound/card0/pcm0c/sub0/status", ["closed"; 2], &[Mic]),
            ("sys/class/power_supply/AC/type", ["Mains"; 2], SUPPLY),
            ("sys/class/power_supply/AC/online", ["0", "1"], &[Battery]),
            ("sys/class/power_supply/BAT/type", ["Battery"; 2], SUPPLY),
            (
                "sys/class/power_supply/BAT/status",
                ["Discharging"; 2],
                &[Power],
            ),
            ("sys/class/power_supply/BAT/power_now", ["1"; 2], &[Power]),
            (
                "sys/class/power_supply/BAT/energy_now",
                ["1"; 2],
                &[Battery],
            ),
            (
                "sys/class/power_supply/BAT/energy_full",
                ["2"; 2],
                &[Battery, BatteryHealth],
            ),
            (
                "sys/class/power_supply/BAT/energy_full_design",
                ["3"; 2],
                &[BatteryHealth],
            ),
            (
                "sys/class/drm/card0/device/gpu_busy_percent",
                ["1"; 2],
                &[Gpu],
            ),
            (
                "sys/class/drm/card0-DP-1/status",
                ["connected"; 2],
                &[Displays],
            ),
            (
                "sys/class/backlight/lcd/brightness",
                ["1"; 2],
                &[Brightness],
            ),
            (
                "sys/class/backlight/lcd/max_brightness",
                ["2"; 2],
                &[Brightness],
            ),
            (
                "sys/class/hwmon/hwmon0/name",
                ["k10temp"; 2],
                &[Temperature],
            ),
            (
                "sys/class/hwmon/hwmon0/temp1_input",
                ["1000"; 2],
                &[Temperature],
            ),
            (
                "sys/class/hwmon/hwmon0/temp1_fault",
                ["0"; 2],
                &[Temperature],
            ),
            (
                "sys/class/hwmon/hwmon0/temp1_label",
                ["Tctl"; 2],
                &[Temperature],
            ),
            ("sys/class/hwmon/hwmon0/fan1_input", ["1"; 2], &[Fan]),
            ("sys/class/hwmon/hwmon0/fan1_fault", ["0"; 2], &[Fan]),
            (
                "sys/class/thermal/thermal_zone0/type",
                ["acpitz"; 2],
                &[Temperature],
            ),
        ]
    };

    /// Sample that machine twice, a second apart. The sky is fixed too.
    fn sample_machine(root: &Path, mut sampler: Sampler, needed: &[&File]) -> [Samples; 2] {
        let start = Instant::now();
        [0, 1].map(|tick| {
            for (path, contents, _) in needed {
                fs::write(root.join(path), contents[tick]).unwrap();
            }
            let mut s = sampler.sample_at(start + Duration::from_secs(tick as u64));
            let noon = SystemTime::UNIX_EPOCH + Duration::from_secs(1_718_884_800);
            sampler.sky(noon, &mut s);
            s
        })
    }

    fn machine(name: &str) -> (Fixture, Sampler) {
        let f = Fixture::new(name);
        for (path, contents, _) in MACHINE {
            f.put(path, contents[0]);
        }
        f.put("location.json", r#"{"latitude":1,"longitude":2}"#);
        let mut sampler = Sampler::rooted(&f.0);
        sampler.location = Location::load(&f.0.join("location.json"));
        (f, sampler)
    }

    #[test]
    fn asking_for_everything_is_the_default() {
        let (f, default) = machine("everything");
        let listed = machine("everything-listed");
        let everything = listed.1.only(&every(), &every());
        let all: Vec<_> = MACHINE.iter().collect();
        let [first, second] = sample_machine(&f.0, default, &all);
        for source in every::<Source>() {
            assert!(second.reading(source).is_some(), "{source:?}");
        }
        assert_eq!(Vec::from_iter(second.events.clone()), [Event::Plug]);
        let same = sample_machine(&listed.0.0, everything, &all);
        assert_eq!(format!("{same:?}"), format!("{:?}", [first, second]));
    }

    /// Every file the source does not need is a FIFO nobody writes to: opening one
    /// blocks, so this fails on a wasted read and not just on a wrong reading.
    #[cfg(unix)]
    #[test]
    fn a_restricted_sampler_opens_only_the_files_it_needs() {
        for source in every().into_iter().map(Some).chain([None]) {
            let (f, sampler) = machine(&format!("only-{source:?}"));
            let sampler = sampler.only(source.as_slice(), &[]);
            let (needed, others): (Vec<&File>, Vec<&File>) = MACHINE
                .iter()
                .partition(|(_, _, readers)| source.is_some_and(|s| readers.contains(&s)));
            let others = others.iter().map(|(path, ..)| f.0.join(path));
            let others: Vec<_> = others.inspect(|p| fs::remove_file(p).unwrap()).collect();
            let mkfifo = std::process::Command::new("mkfifo").args(others).status();
            assert!(mkfifo.unwrap().success());

            let root = f.0.clone();
            let (done, result) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = done.send(sample_machine(&root, sampler, &needed));
            });
            let [_, s] = result
                .recv_timeout(Duration::from_secs(5))
                .unwrap_or_else(|_| panic!("{source:?} read a file it does not need"));
            for other in every::<Source>() {
                let wanted = source == Some(other);
                assert_eq!(s.reading(other).is_some(), wanted, "{source:?}: {other:?}");
            }
            let wanted = source == Some(Source::Battery);
            assert_eq!(s.battery_state.is_some(), wanted, "{source:?}");
            assert!(s.events.is_empty(), "{source:?}"); // although the charger was connected
        }
    }

    #[test]
    fn a_restricted_rate_still_notices_another_interface() {
        for source in [Source::Download, Source::Upload] {
            let f = Fixture::new("only-rate");
            let mut sampler = Sampler::rooted(&f.0).only(&[source], &[]);
            let start = Instant::now();
            let mut tick = |secs, interface: &str| {
                let route = format!("{interface} 00000000 00000000 0001 0 0 1 00000000");
                f.put("proc/net/route", &route);
                let s = sampler.sample_at(start + Duration::from_secs(secs));
                s.reading(source)
            };
            f.counters("eth0", "1", "1");
            f.counters("eth1", "9", "9");
            assert_eq!(tick(0, "eth0"), None);
            assert_eq!(tick(1, "eth0"), Some(0.));
            assert_eq!(tick(2, "eth1"), None);
            assert_eq!(tick(3, "eth1"), Some(0.));
        }
    }

    #[test]
    fn events_are_reported_when_listed_whatever_the_sources() {
        use Event::*;
        for sources in [&[][..], &[Source::Battery], &[Source::Power]] {
            for events in [&[][..], &[Plug], &[Unplug], &[Plug, Unplug]] {
                let (f, sampler) = machine("events");
                let mut sampler = sampler.only(sources, events);
                let mut tick = |online| {
                    f.put("sys/class/power_supply/AC/online", online);
                    let mut s = sampler.sample_at(Instant::now());
                    sampler.sky(SystemTime::now(), &mut s);
                    for source in every::<Source>() {
                        let listed = sources.contains(&source);
                        assert_eq!(s.reading(source).is_some(), listed, "{source:?}");
                    }
                    (s.battery_state, Vec::from_iter(s.events))
                };
                let reported = |event| Vec::from_iter(events.contains(&event).then_some(event));
                // Events compare the battery state, so listing one fills it.
                let known = !events.is_empty() || sources == [Source::Battery];
                let state = |state| known.then_some(state);
                let (battery, plugged) =
                    (state(BatteryState::OnBattery), state(BatteryState::Plugged));
                assert_eq!(tick("0"), (battery, vec![])); // first known state
                assert_eq!(tick("1"), (plugged, reported(Plug)));
                assert_eq!(tick("1"), (plugged, vec![]));
                assert_eq!(tick("0"), (battery, reported(Unplug)));
            }
        }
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
    }
}
