//! The private config: the events log, the clocks it may be run on, the
//! settings they should have and the antennas, each with its position and
//! cable delay.  It is kept outside every repository (default
//! `~/.config/cnsclockii/config.toml`).

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use gps_types::units::{Degrees, HundredNanoseconds, Nanoseconds};
use gps_types::values::TimeBase;
use motorola_oncore::m12::constellation::ConstellationMode;
use motorola_oncore::m12::setting::{
    AtmosphericCorrectionSelect, CableDelay, MaskAngle, PulseControl, PulseOffset, TimeMode, TimeRaimAlarm,
    TimeRaimSelect,
};
use motorola_oncore::values::{AtmosphericCorrection, PulseMode};
use serde::{Deserialize, Serialize};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

use crate::geo::Geodetic;
use crate::m12::Position;
use crate::m12::{NANOSECONDS_PER_HUNDRED, Show};
use crate::revision::{Revision, by_serial};

/// The config file, as written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    /// Where each command that changes the receiver is logged; none if left out.
    pub(crate) events: Option<PathBuf>,
    /// The clocks, `[[clock]]` each; the one plugged in is used.
    #[serde(rename = "clock")]
    pub(crate) clocks: Vec<Clock>,
    pub(crate) settings: Settings,
    /// The antennas, `[[antenna]]` each, named by a `[[clock]]` or `--antenna`.
    #[serde(default, rename = "antenna")]
    pub(crate) antennas: Vec<Antenna>,
}

/// One antenna: its position and the delay of its cable to the clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Antenna {
    pub(crate) name: String,
    pub(crate) latitude_deg: f64,
    pub(crate) longitude_deg: f64,
    pub(crate) ellipsoid_height_m: f64,
    /// Left out, it is not removed: the 1PPS is timed at the antenna input.
    pub(crate) cable_delay_ns: Option<u32>,
}

impl Antenna {
    pub(crate) fn geodetic(&self) -> Geodetic {
        Geodetic {
            latitude_deg: self.latitude_deg,
            longitude_deg: self.longitude_deg,
            ellipsoid_height_m: self.ellipsoid_height_m,
        }
    }

    pub(crate) fn cable_delay(&self) -> Option<Nanoseconds<u32>> {
        self.cable_delay_ns.map(Nanoseconds)
    }
}

/// The receiver settings, in a person's units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub(crate) pulse_offset_ns: u32,
    /// From the 1PPS connector to the instrument; 0 if left out.
    #[serde(default)]
    pub(crate) measurement_cable_delay_ns: u32,
    pub(crate) time_mode: TimeModeName,
    pub(crate) mask_angle_deg: u8,
    pub(crate) atmospheric_correction: AtmosphericCorrectionName,
    pub(crate) pulse_control: PulseControlName,
    pub(crate) traim: TraimName,
    /// A multiple of 100 ns, 300 to 1,000,000.
    pub(crate) traim_alarm_limit_ns: u32,
    /// `@@Sc`, an SSR-M8's only; left out, it is left alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) constellations: Option<Vec<ConstellationName>>,
}

/// One of `@@Sc`'s constellations (CNS manual, p. 74), as the config names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ConstellationName {
    Gps,
    Glonass,
    Galileo,
    Beidou,
    Qzss,
    Other1,
    Other2,
    Sbas,
}

/// Each constellation name with its `@@Sc` bit.
const CONSTELLATIONS: [(ConstellationName, ConstellationMode); 8] = [
    (ConstellationName::Gps, ConstellationMode::GPS),
    (ConstellationName::Glonass, ConstellationMode::GLONASS),
    (ConstellationName::Galileo, ConstellationMode::GALILEO),
    (ConstellationName::Beidou, ConstellationMode::BEIDOU),
    (ConstellationName::Qzss, ConstellationMode::QZSS),
    (ConstellationName::Other1, ConstellationMode::OTHER_1),
    (ConstellationName::Other2, ConstellationMode::OTHER_2),
    (ConstellationName::Sbas, ConstellationMode::SBAS),
];

/// The `@@Sc` mode of `names`: none if empty or all eight, which `@@Sc`
/// takes as a query.
fn constellation_mode(names: &[ConstellationName]) -> Option<ConstellationMode> {
    let bits = CONSTELLATIONS.iter().filter(|(name, _)| names.contains(name)).map(|(_, mode)| mode.bits());
    ConstellationMode::new(bits.fold(0, |all, bit| all | bit))
}

/// The names of `mode`'s constellations.
fn constellation_names(mode: ConstellationMode) -> Vec<ConstellationName> {
    CONSTELLATIONS.iter().filter(|(_, bit)| mode.contains(*bit)).map(|(name, _)| *name).collect()
}

/// Declares a setting's values as the config names them, kebab-case, each
/// with the setting it is.
macro_rules! setting_names {
    ($(#[$doc:meta])* $name:ident, $setting:ty, { $($variant:ident = [$($value:tt)+],)+ }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub(crate) enum $name {
            $($variant,)+
        }

        impl From<$name> for $setting {
            fn from(name: $name) -> Self {
                match name {
                    $($name::$variant => $($value)+,)+
                }
            }
        }

        impl From<$setting> for $name {
            fn from(setting: $setting) -> Self {
                match setting {
                    $($($value)+ => Self::$variant,)+
                }
            }
        }
    };
}

setting_names!(
    /// `@@Aw`.
    TimeModeName, TimeMode, {
        Gps = [TimeMode(TimeBase::Gps)],
        Utc = [TimeMode(TimeBase::Utc)],
    }
);

setting_names!(
    /// `@@Aq`.
    AtmosphericCorrectionName, AtmosphericCorrectionSelect, {
        None = [AtmosphericCorrectionSelect(AtmosphericCorrection { ionospheric: false, tropospheric: false })],
        Ionospheric =
            [AtmosphericCorrectionSelect(AtmosphericCorrection { ionospheric: true, tropospheric: false })],
        Tropospheric =
            [AtmosphericCorrectionSelect(AtmosphericCorrection { ionospheric: false, tropospheric: true })],
        Both = [AtmosphericCorrectionSelect(AtmosphericCorrection { ionospheric: true, tropospheric: true })],
    }
);

setting_names!(
    /// `@@Gc`.
    PulseControlName, PulseControl, {
        Off = [PulseControl(PulseMode::Off)],
        Continuous = [PulseControl(PulseMode::Always)],
        Tracking = [PulseControl(PulseMode::Tracking)],
        Traim = [PulseControl(PulseMode::Confirmed)],
    }
);

setting_names!(
    /// `@@Ge`.
    TraimName, TimeRaimSelect, {
        Off = [TimeRaimSelect::Disabled],
        On = [TimeRaimSelect::Enabled],
    }
);

/// Which `[[clock]]` the command line names.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Named<'a> {
    /// Neither: the one whose device is there.
    Neither,
    /// `--device`: the one with this device.
    Device(&'a Path),
    /// `--serial`: the one with this serial number.
    Serial(u32),
}

/// One CNS clock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Clock {
    /// The clock's own serial number, not `@@Cj`'s: its revision and
    /// internal receiver delay (manual, p. 124).
    pub(crate) serial: u32,
    /// Its receiver's serial port: best a path naming this clock only,
    /// such as `/dev/serial/by-id/...`.
    pub(crate) device: PathBuf,
    /// In place of the revision's internal delay, e.g. one measured.
    pub(crate) internal_delay_ns: Option<u32>,
    /// The `[[antenna]]` it is cabled to; left out, its position and
    /// antenna cable are left alone.
    pub(crate) antenna: Option<String>,
}

/// A file holding only `[settings]`: what `dump` writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SettingsTable {
    pub(crate) settings: Settings,
}

/// The clock's internal receiver delay, antenna input to 1PPS connector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InternalDelay {
    serial: u32,
    revision: &'static Revision,
    /// The config's `internal_delay_ns`, in place of the revision's.
    configured: Option<Nanoseconds<u32>>,
}

impl InternalDelay {
    pub(crate) fn new(serial: u32, configured_ns: Option<u32>) -> Result<Self> {
        let revision = by_serial(serial)
            .with_context(|| format!("serial {serial} is not in the manual's table (p. 124)"))?;
        Ok(Self { serial, revision, configured: configured_ns.map(Nanoseconds) })
    }

    pub(crate) fn delay(&self) -> Nanoseconds<u32> {
        self.configured.unwrap_or(self.revision.internal_delay)
    }
}

impl fmt::Display for InternalDelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let r = self.revision;
        let estimated = if r.estimated { ", estimated" } else { "" };
        match self.configured {
            Some(delay) => {
                write!(
                    f,
                    "internal {} ns (clock {}, configured; {}: {} ns{estimated})",
                    delay.0, self.serial, r.name, r.internal_delay.0
                )
            }
            None => {
                write!(f, "internal {} ns (clock {}, {}{estimated})", r.internal_delay.0, self.serial, r.name)
            }
        }
    }
}

/// What `@@Az` removes from the 1PPS: their sum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CableDelays {
    pub(crate) internal: InternalDelay,
    pub(crate) measurement: Nanoseconds<u32>,
    /// None: not removed.
    pub(crate) antenna: Option<Nanoseconds<u32>>,
    total: CableDelay,
}

impl CableDelays {
    fn new(
        internal: InternalDelay,
        measurement: Nanoseconds<u32>,
        antenna: Option<Nanoseconds<u32>>,
    ) -> Result<Self> {
        let total = [measurement, antenna.unwrap_or(Nanoseconds(0))]
            .iter()
            .try_fold(internal.delay().0, |sum, delay| sum.checked_add(delay.0))
            .context("the cable delays overflow")?;
        let total = CableDelay::new(Nanoseconds(total))
            .with_context(|| format!("@@Az {total} ns is above {} ns", CableDelay::MOST.0))?;
        Ok(Self { internal, measurement, antenna, total })
    }

    /// The receiver's `@@Az` split as the config splits it: what is left
    /// after the internal and measurement delays is the antenna cable's,
    /// shown if `removed` (the config removes it) or if it is not 0.
    pub(crate) fn split(
        total: CableDelay,
        internal: InternalDelay,
        measurement: Nanoseconds<u32>,
        removed: bool,
    ) -> Result<Self> {
        let antenna = total
            .get()
            .0
            .checked_sub(internal.delay().0)
            .and_then(|rest| rest.checked_sub(measurement.0))
            .with_context(|| {
                format!("@@Az {} is less than the internal and measurement delays", total.shown())
            })?;
        let antenna = (removed || antenna != 0).then_some(Nanoseconds(antenna));
        Self::new(internal, measurement, antenna)
    }

    pub(crate) fn total(&self) -> CableDelay {
        self.total
    }
}

impl fmt::Display for CableDelays {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@@Az {} = {} + measurement {} ns", self.total.shown(), self.internal, self.measurement.0)?;
        match self.antenna {
            Some(delay) => write!(f, " + antenna cable {} ns", delay.0),
            None => f.write_str("; antenna cable not removed: 1PPS at the antenna input"),
        }
    }
}

/// The settings as the receiver's messages carry them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Wanted {
    pub(crate) pulse_offset: PulseOffset,
    pub(crate) cable_delays: CableDelays,
    pub(crate) time_mode: TimeMode,
    pub(crate) mask_angle: MaskAngle,
    pub(crate) atmospheric_correction: AtmosphericCorrectionSelect,
    pub(crate) pulse_control: PulseControl,
    pub(crate) traim: TimeRaimSelect,
    pub(crate) traim_alarm_limit: TimeRaimAlarm,
    pub(crate) constellations: Option<ConstellationMode>,
}

impl Clock {
    pub(crate) fn internal_delay(&self) -> Result<InternalDelay> {
        InternalDelay::new(self.serial, self.internal_delay_ns)
    }
}

impl Config {
    /// The settings `clock` should have, cabled to `antenna`.
    pub(crate) fn wanted(&self, clock: &Clock, antenna: Option<&Antenna>) -> Result<Wanted> {
        self.settings.wanted(clock.internal_delay()?, antenna.and_then(Antenna::cable_delay))
    }

    /// The `[[antenna]]` named `name`.
    pub(crate) fn antenna(&self, name: &str) -> Result<&Antenna> {
        self.antennas
            .iter()
            .find(|a| a.name == name)
            .with_context(|| format!("no [[antenna]] is named {name}"))
    }

    /// The antenna `--antenna` names, else the one `clock` names, if any.
    pub(crate) fn antenna_of(&self, named: Option<&str>, clock: Option<&Clock>) -> Result<Option<&Antenna>> {
        named.or_else(|| clock.and_then(|c| c.antenna.as_deref())).map(|name| self.antenna(name)).transpose()
    }

    /// The clock the command line names, else the one whose device is there.
    pub(crate) fn clock(&self, named: Named<'_>) -> Result<&Clock> {
        self.choose(named, Path::exists, same_file)
    }

    fn choose(
        &self,
        named: Named<'_>,
        present: impl Fn(&Path) -> bool,
        same: impl Fn(&Path, &Path) -> bool,
    ) -> Result<&Clock> {
        let is_named = |clock: &&Clock| match named {
            Named::Neither => true,
            Named::Device(device) => same(device, &clock.device),
            Named::Serial(serial) => clock.serial == serial,
        };
        let candidates: Vec<&Clock> =
            self.clocks.iter().filter(is_named).filter(|c| present(&c.device)).collect();
        match candidates.as_slice() {
            [clock] => Ok(clock),
            [] => match named {
                Named::Neither => anyhow::bail!("no [[clock]]'s device is there"),
                Named::Device(device) => anyhow::bail!("{} is no [[clock]]'s device", device.display()),
                Named::Serial(serial) => match self.clocks.iter().find(|c| c.serial == serial) {
                    Some(clock) => {
                        anyhow::bail!("clock {serial}'s device {} is not there", clock.device.display())
                    }
                    None => anyhow::bail!("no [[clock]] has serial {serial}"),
                },
            },
            more => {
                let serials: Vec<String> = more.iter().map(|c| c.serial.to_string()).collect();
                let (last, rest) = serials.split_last().expect("two or more");
                anyhow::bail!(
                    "clocks {} and {last} are plugged in: pick one with --serial or --device",
                    rest.join(", ")
                )
            }
        }
    }

    fn check(&self) -> Result<()> {
        anyhow::ensure!(!self.clocks.is_empty(), "no [[clock]]");
        for (i, antenna) in self.antennas.iter().enumerate() {
            anyhow::ensure!(
                self.antennas[..i].iter().all(|a| a.name != antenna.name),
                "two [[antenna]]s are named {}",
                antenna.name
            );
            // Checked once here, not by each command that converts it.
            antenna.geodetic().to_position().with_context(|| format!("antenna {}", antenna.name))?;
        }
        for (i, clock) in self.clocks.iter().enumerate() {
            anyhow::ensure!(
                self.clocks[..i].iter().all(|c| c.serial != clock.serial && c.device != clock.device),
                "clock {} repeats a serial or a device",
                clock.serial
            );
            let context = || format!("clock {}", clock.serial);
            let antenna = self.antenna_of(None, Some(clock)).with_context(context)?;
            self.wanted(clock, antenna).with_context(context)?;
        }
        // Each antenna with each clock, as `--antenna` may pair them.
        for antenna in &self.antennas {
            for clock in &self.clocks {
                self.wanted(clock, Some(antenna))
                    .with_context(|| format!("clock {} on antenna {}", clock.serial, antenna.name))?;
            }
        }
        Ok(())
    }
}

/// The same path, or two links to one device.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

impl Settings {
    /// With `antenna_cable`, the antenna's cable delay; none: not removed.
    pub(crate) fn wanted(
        &self,
        internal: InternalDelay,
        antenna_cable: Option<Nanoseconds<u32>>,
    ) -> Result<Wanted> {
        anyhow::ensure!(
            self.traim_alarm_limit_ns.is_multiple_of(NANOSECONDS_PER_HUNDRED),
            "traim_alarm_limit_ns {} is not a multiple of 100",
            self.traim_alarm_limit_ns
        );
        let traim_alarm_limit = u16::try_from(self.traim_alarm_limit_ns / NANOSECONDS_PER_HUNDRED)
            .ok()
            .and_then(|hundreds| TimeRaimAlarm::new(HundredNanoseconds(hundreds)))
            .context("traim_alarm_limit_ns is outside 300 to 1,000,000")?;
        let constellations = match &self.constellations {
            Some(names) => Some(
                constellation_mode(names)
                    .context("constellations names none or all eight, which @@Sc cannot set")?,
            ),
            None => None,
        };
        Ok(Wanted {
            pulse_offset: PulseOffset::new(Nanoseconds(self.pulse_offset_ns))
                .with_context(|| format!("pulse_offset_ns is above {}", PulseOffset::MOST.0))?,
            cable_delays: CableDelays::new(
                internal,
                Nanoseconds(self.measurement_cable_delay_ns),
                antenna_cable,
            )?,
            time_mode: self.time_mode.into(),
            mask_angle: MaskAngle::new(Degrees(self.mask_angle_deg))
                .with_context(|| format!("mask_angle_deg is above {}", MaskAngle::MOST.0))?,
            atmospheric_correction: self.atmospheric_correction.into(),
            pulse_control: self.pulse_control.into(),
            traim: self.traim.into(),
            traim_alarm_limit,
            constellations,
        })
    }

    pub(crate) fn from_wanted(wanted: &Wanted) -> Self {
        Self {
            pulse_offset_ns: wanted.pulse_offset.get().0,
            measurement_cable_delay_ns: wanted.cable_delays.measurement.0,
            time_mode: wanted.time_mode.into(),
            mask_angle_deg: wanted.mask_angle.get().0,
            atmospheric_correction: wanted.atmospheric_correction.into(),
            pulse_control: wanted.pulse_control.into(),
            traim: wanted.traim.into(),
            traim_alarm_limit_ns: u32::from(wanted.traim_alarm_limit.get().0) * NANOSECONDS_PER_HUNDRED,
            constellations: wanted.constellations.map(constellation_names),
        }
    }
}

/// `$XDG_CONFIG_HOME/cnsclockii/config.toml`, else `~/.config/cnsclockii/config.toml`.
pub(crate) fn default_path() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(base.join("cnsclockii").join("config.toml"))
}

/// What `antenna set` did to the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edited {
    Added,
    Moved { from: Position, to: Position },
}

/// `antenna set`: `name`'s position, and its cable delay if given, written
/// into the config at `path`, a new `[[antenna]]` if none has that name.
/// Comments and layout are kept; the config is checked before it is
/// written, and replaced whole.
pub(crate) fn set_antenna(
    path: &Path,
    name: &str,
    at: Geodetic,
    cable_delay_ns: Option<u32>,
) -> Result<Edited> {
    let old = load(path)?;
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut doc: DocumentMut = text.parse().with_context(|| format!("parsing {}", path.display()))?;
    let antennas = doc
        .entry("antenna")
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()))
        .as_array_of_tables_mut()
        .context("antenna is not [[antenna]]")?;
    let named = |table: &Table| table.get("name").and_then(Item::as_str) == Some(name);
    if !antennas.iter().any(named) {
        let mut table = Table::new();
        table["name"] = value(name);
        antennas.push(table);
    }
    let table = antennas.iter_mut().find(|table| named(table)).context("the [[antenna]] just added")?;
    table["latitude_deg"] = value(at.latitude_deg);
    table["longitude_deg"] = value(at.longitude_deg);
    table["ellipsoid_height_m"] = value(at.ellipsoid_height_m);
    if let Some(delay) = cable_delay_ns {
        table["cable_delay_ns"] = value(i64::from(delay));
    }
    let edited = doc.to_string();
    let new: Config = toml::from_str(&edited).context("the edited config")?;
    new.check().with_context(|| format!("antenna {name}"))?;
    let temporary = path.with_extension("toml.new");
    std::fs::write(&temporary, edited).with_context(|| format!("writing {}", temporary.display()))?;
    std::fs::set_permissions(&temporary, std::fs::metadata(path)?.permissions())?;
    std::fs::rename(&temporary, path).with_context(|| format!("replacing {}", path.display()))?;
    let to = new.antenna(name)?.geodetic().to_position()?;
    Ok(match old.antenna(name) {
        Ok(antenna) => Edited::Moved { from: antenna.geodetic().to_position()?, to },
        Err(_) => Edited::Added,
    })
}

pub(crate) fn load(path: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let config: Config = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    config.check().with_context(|| format!("checking {}", path.display()))?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use motorola_oncore::m12::constellation::ConstellationMode;

    use super::{
        AtmosphericCorrection, AtmosphericCorrectionSelect, CONSTELLATIONS, CableDelay, CableDelays, Config,
        ConstellationName, HundredNanoseconds, InternalDelay, Named, Nanoseconds, PulseOffset, Settings,
        TimeRaimAlarm, constellation_mode, constellation_names,
    };
    use super::{Edited, Geodetic, set_antenna};

    fn cable_delay(ns: u32) -> CableDelay {
        CableDelay::new(Nanoseconds(ns)).expect("in range")
    }

    /// Rev M's first serial (manual, p. 124), 48 ns.
    const REV_M_SERIAL: u32 = 404_426;
    const REV_M_INTERNAL_NS: u32 = 48;
    const MEASUREMENT_NS: u32 = 5;
    const ANTENNA_NS: u32 = 60;
    const MEASURED_INTERNAL_NS: u32 = 40;
    const NOT_A_SERIAL: u32 = 1;
    /// Rev E's first serial (manual, p. 124).
    const REV_E_SERIAL: u32 = 404_056;
    const REV_M_DEVICE: &str = "/dev/serial/by-id/m";
    /// [`EXAMPLE`]'s `pulse_offset_ns` and `traim_alarm_limit_ns`.
    const PULSE_OFFSET_NS: u32 = 999_999_000;
    const ALARM_LIMIT_HUNDREDS: u16 = 5;
    const REV_E_DEVICE: &str = "/dev/serial/by-id/e";

    const EXAMPLE: &str = r#"
events = "/var/tmp/cnsclockii-events.log"

[[clock]]
serial = 404426
device = "/dev/serial/by-id/m"
antenna = "roof"

[[clock]]
serial = 404056
device = "/dev/serial/by-id/e"
internal_delay_ns = 40

[settings]
pulse_offset_ns = 999999000
measurement_cable_delay_ns = 5
time_mode = "utc"
mask_angle_deg = 5
atmospheric_correction = "both"
pulse_control = "continuous"
traim = "on"
traim_alarm_limit_ns = 500

[[antenna]]
name = "roof"
latitude_deg = 10.0
longitude_deg = 20.0
ellipsoid_height_m = 30.0
cable_delay_ns = 60

[[antenna]]
name = "mast"
latitude_deg = 11.0
longitude_deg = 21.0
ellipsoid_height_m = 31.0
"#;

    /// [`EXAMPLE`]'s antennas.
    const ROOF: &str = "roof";
    const MAST: &str = "mast";

    fn first_wanted(text: &str) -> super::Wanted {
        let config: Config = toml::from_str(text).expect("parses");
        let clock = &config.clocks[0];
        config.wanted(clock, config.antenna_of(None, Some(clock)).expect("named")).expect("valid")
    }

    fn without_antenna() -> String {
        EXAMPLE.replace("\ncable_delay_ns = 60\n", "\n")
    }

    #[test]
    fn parses_the_example() {
        let config: Config = toml::from_str(EXAMPLE).expect("parses");
        config.check().expect("valid");
        let wanted = first_wanted(EXAMPLE);
        assert_eq!(Some(wanted.pulse_offset), PulseOffset::new(Nanoseconds(PULSE_OFFSET_NS)));
        assert_eq!(
            Some(wanted.traim_alarm_limit),
            TimeRaimAlarm::new(HundredNanoseconds(ALARM_LIMIT_HUNDREDS))
        );
        let both = AtmosphericCorrection { ionospheric: true, tropospheric: true };
        assert_eq!(wanted.atmospheric_correction, AtmosphericCorrectionSelect(both));
        assert_eq!(wanted.cable_delays.total(), cable_delay(REV_M_INTERNAL_NS + MEASUREMENT_NS + ANTENNA_NS));
        assert_eq!(config.antennas.len(), 2);
        assert_eq!(Settings::from_wanted(&wanted), config.settings);
    }

    #[test]
    fn check_rejects_a_position_out_of_range() {
        let far = EXAMPLE.replace("latitude_deg = 10.0", "latitude_deg = 91.0");
        assert!(toml::from_str::<Config>(&far).expect("parses").check().is_err());
        assert!(toml::from_str::<Config>(EXAMPLE).expect("parses").check().is_ok());
    }

    #[test]
    fn antennas_may_be_left_out() {
        let text =
            EXAMPLE.split("[[antenna]]").next().expect("has settings").replace("antenna = \"roof\"\n", "");
        let config: Config = toml::from_str(&text).expect("parses");
        config.check().expect("valid");
        assert!(config.antennas.is_empty());
        assert!(config.antenna_of(None, Some(&config.clocks[0])).expect("none named").is_none());
    }

    #[test]
    fn the_antenna_is_the_one_named_else_the_clocks() {
        let config: Config = toml::from_str(EXAMPLE).expect("parses");
        let [rev_m, rev_e] = [&config.clocks[0], &config.clocks[1]];
        let name = |named: Option<&str>, clock| {
            config.antenna_of(named, clock).expect("there").map(|antenna| antenna.name.as_str())
        };
        assert_eq!(name(None, Some(rev_m)), Some(ROOF));
        assert_eq!(name(Some(MAST), Some(rev_m)), Some(MAST));
        assert_eq!(name(None, Some(rev_e)), None);
        assert_eq!(name(Some(ROOF), None), Some(ROOF));
        assert!(config.antenna_of(Some(ATTIC), Some(rev_m)).is_err());
        let mast = config.antenna(MAST).expect("there");
        assert_eq!(
            config.wanted(rev_m, Some(mast)).expect("valid").cable_delays.total(),
            cable_delay(REV_M_INTERNAL_NS + MEASUREMENT_NS)
        );
    }

    #[test]
    fn antennas_must_be_named_once_and_exist() {
        let unknown = EXAMPLE.replace("antenna = \"roof\"", "antenna = \"attic\"");
        assert!(toml::from_str::<Config>(&unknown).expect("parses").check().is_err());
        let twice = EXAMPLE.replace("name = \"mast\"", "name = \"roof\"");
        assert!(toml::from_str::<Config>(&twice).expect("parses").check().is_err());
    }

    #[test]
    fn rejects_unknown_keys_and_odd_alarm_limits() {
        assert!(
            toml::from_str::<Config>(&EXAMPLE.replace("measurement_cable_delay_ns", "cable_delay_ns"))
                .is_err()
        );
        let old_position = format!("{EXAMPLE}\n[position]\nlatitude_deg = 0.0\n");
        assert!(toml::from_str::<Config>(&old_position).is_err());
        let config: Config = toml::from_str(&EXAMPLE.replace("= 500", "= 550")).expect("parses");
        assert!(config.check().is_err());
    }

    /// Each one past its guide's range: `@@Ay` p. 101, `@@Ag` p. 75, `@@Gf`
    /// p. 151, `@@Az` p. 103.
    #[test]
    fn rejects_settings_outside_the_guides_ranges() {
        let outside = [
            ("pulse_offset_ns = 999999000", "pulse_offset_ns = 1000000000"),
            ("mask_angle_deg = 5", "mask_angle_deg = 90"),
            ("traim_alarm_limit_ns = 500", "traim_alarm_limit_ns = 200"),
            ("cable_delay_ns = 60", "cable_delay_ns = 999999"),
        ];
        for (inside, beyond) in outside {
            let config: Config = toml::from_str(&EXAMPLE.replace(inside, beyond)).expect("parses");
            assert!(config.check().is_err(), "{beyond}");
        }
    }

    #[test]
    fn the_antenna_and_measurement_cables_may_be_left_out() {
        let text = without_antenna().replace("measurement_cable_delay_ns = 5\n", "");
        let wanted = first_wanted(&text);
        assert_eq!(wanted.cable_delays.total(), cable_delay(REV_M_INTERNAL_NS));
        assert!(wanted.cable_delays.to_string().ends_with("1PPS at the antenna input"));
    }

    #[test]
    fn the_serial_must_be_in_the_table() {
        let text = EXAMPLE.replace(&REV_M_SERIAL.to_string(), &NOT_A_SERIAL.to_string());
        assert!(toml::from_str::<Config>(&text).expect("parses").check().is_err());
        assert!(toml::from_str::<Config>(&EXAMPLE.replace("serial = 404426\n", "")).is_err());
        let repeated = EXAMPLE.replace(&REV_E_SERIAL.to_string(), &REV_M_SERIAL.to_string());
        assert!(toml::from_str::<Config>(&repeated).expect("parses").check().is_err());
    }

    #[test]
    fn a_configured_internal_delay_replaces_the_table() {
        let internal = InternalDelay::new(REV_M_SERIAL, Some(MEASURED_INTERNAL_NS)).expect("in the table");
        assert_eq!(internal.delay(), Nanoseconds(MEASURED_INTERNAL_NS));
        assert!(internal.to_string().contains("configured"));
    }

    #[test]
    fn split_gives_the_rest_to_the_antenna_cable() {
        let internal = InternalDelay::new(REV_M_SERIAL, None).expect("in the table");
        let measurement = Nanoseconds(MEASUREMENT_NS);
        let at_input = cable_delay(REV_M_INTERNAL_NS + MEASUREMENT_NS);
        assert_eq!(CableDelays::split(at_input, internal, measurement, false).expect("splits").antenna, None);
        let removed = CableDelays::split(at_input, internal, measurement, true).expect("splits");
        assert_eq!(removed.antenna, Some(Nanoseconds(0)));
        let more = cable_delay(REV_M_INTERNAL_NS + MEASUREMENT_NS + ANTENNA_NS);
        let split = CableDelays::split(more, internal, measurement, false).expect("splits");
        assert_eq!(split.antenna, Some(Nanoseconds(ANTENNA_NS)));
        assert!(CableDelays::split(cable_delay(MEASUREMENT_NS), internal, measurement, false).is_err());
    }

    #[test]
    fn the_clock_used_is_the_one_there_or_named() {
        let config: Config = toml::from_str(EXAMPLE).expect("parses");
        let same = |a: &Path, b: &Path| a == b;
        let serial = |named: Named<'_>, there: &[&str]| {
            let present = |path: &Path| there.iter().any(|d| path == Path::new(d));
            config.choose(named, present, same).map(|clock| clock.serial)
        };
        let both = [REV_M_DEVICE, REV_E_DEVICE];
        let rev_m = Named::Device(Path::new(REV_M_DEVICE));
        assert_eq!(serial(Named::Neither, &[REV_E_DEVICE]).expect("one there"), REV_E_SERIAL);
        assert_eq!(serial(rev_m, &both).expect("named"), REV_M_SERIAL);
        assert_eq!(serial(Named::Serial(REV_E_SERIAL), &both).expect("named"), REV_E_SERIAL);
        let error = config.choose(Named::Neither, |_| true, same).expect_err("both there");
        assert_eq!(
            error.to_string(),
            format!(
                "clocks {REV_M_SERIAL} and {REV_E_SERIAL} are plugged in: pick one with --serial or --device"
            )
        );
        assert!(serial(Named::Neither, &[]).is_err());
        assert!(serial(rev_m, &[REV_E_DEVICE]).is_err());
        assert!(serial(Named::Serial(REV_M_SERIAL), &[REV_E_DEVICE]).is_err());
        assert!(serial(Named::Serial(NOT_A_SERIAL), &both).is_err());
    }

    /// An antenna `antenna set` adds.
    const ATTIC: &str = "attic";
    /// A comment `antenna set` must keep.
    const COMMENT: &str = "# kept by antenna set";
    /// A cable delay other than [`EXAMPLE`]'s.
    const NEW_CABLE_NS: u32 = 75;
    /// Past `@@As`'s 90 degrees (p. 94).
    const NOT_A_LATITUDE: f64 = 91.0;

    #[test]
    fn antenna_set_moves_or_adds_one_and_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("cnsclockii-antenna-set-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("makes a directory");
        let path = dir.join("config.toml");
        std::fs::write(&path, format!("{COMMENT}\n{EXAMPLE}")).expect("writes");
        let moved = Geodetic { latitude_deg: 10.5, longitude_deg: 20.0, ellipsoid_height_m: 30.0 };
        assert!(matches!(set_antenna(&path, ROOF, moved, None).expect("edits"), Edited::Moved { .. }));
        let attic = Geodetic { latitude_deg: 1.0, longitude_deg: 2.0, ellipsoid_height_m: 3.0 };
        assert_eq!(set_antenna(&path, ATTIC, attic, Some(NEW_CABLE_NS)).expect("edits"), Edited::Added);
        let text = std::fs::read_to_string(&path).expect("reads");
        assert!(text.starts_with(COMMENT));
        let config: Config = toml::from_str(&text).expect("parses");
        assert_eq!(config.antennas.len(), 3);
        let roof = config.antenna(ROOF).expect("there");
        assert_eq!(roof.geodetic(), moved);
        assert_eq!(roof.cable_delay_ns, Some(ANTENNA_NS));
        assert_eq!(config.antenna(ATTIC).expect("added").cable_delay_ns, Some(NEW_CABLE_NS));
        let far = Geodetic { latitude_deg: NOT_A_LATITUDE, ..moved };
        assert!(set_antenna(&path, ROOF, far, None).is_err());
        assert_eq!(std::fs::read_to_string(&path).expect("reads"), text);
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn constellations_name_sc_bits() {
        use super::ConstellationName::{Glonass, Gps, Qzss};
        let gps_glonass_qzss = ConstellationMode::GPS
            .union(ConstellationMode::GLONASS)
            .and_then(|mode| mode.union(ConstellationMode::QZSS));
        assert_eq!(constellation_mode(&[Gps]), Some(ConstellationMode::GPS));
        assert_eq!(constellation_mode(&[Qzss, Gps, Glonass]), gps_glonass_qzss);
        assert_eq!(constellation_names(gps_glonass_qzss.expect("settable")), [Gps, Glonass, Qzss]);
        assert_eq!(constellation_mode(&[]), None);
        let all: Vec<ConstellationName> = CONSTELLATIONS.iter().map(|(name, _)| *name).collect();
        assert_eq!(constellation_mode(&all), None);
    }
}
