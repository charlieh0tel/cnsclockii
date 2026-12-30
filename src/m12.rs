//! What cnsclockii makes of the M12+ messages gps-wire's `motorola-oncore`
//! encodes and decodes: how each value is shown, the position as cnsclockii
//! holds it, and what it reads from `@@Ha`, `@@Hn` and `@@Cj`.  Pages are
//! the M12+ User's Guide rev 6.X's (09FEB05,
//! `third_party/motorola/m12plus-users-guide.pdf`), as printed.

use std::fmt;
use std::ops::RangeInclusive;

use gps_types::codec::NoRoom;
use gps_types::units::{Centimeters, MilliArcSeconds, PRNS, Prn, PrnSet, Seconds};
use gps_types::values::{Position as ReportedPosition, TimeBase};
use motorola_oncore::m12::Coded;
use motorola_oncore::m12::constellation::ConstellationMode;
use motorola_oncore::m12::message::{M12_MAX_COMMAND, M12_MAX_RESPONSE};
use motorola_oncore::m12::setting::{
    AtmosphericCorrectionSelect, CableDelay, CombinedTime, HeightType, HoldPosition, MaskAngle,
    PositionControl, PulseControl, PulseOffset, Setting, TimeMode, TimeRaimAlarm, TimeRaimSelect,
};
use motorola_oncore::m12::status::{
    AntennaSense, FixStatus, GmtSign, PositionStatus, ReceiverStatus, TimeModeStatus,
};
use motorola_oncore::m12::time_raim::PulseStatus;
use motorola_oncore::units::{HalfDegreesCelsius, OffsetHertz};
use motorola_oncore::values::{AtmosphericCorrection, PulseMode, RaimAbility, RaimSolution};

/// Room for any frame cnsclockii sends or reads.
const FRAME_ROOM: usize = if M12_MAX_COMMAND > M12_MAX_RESPONSE { M12_MAX_COMMAND } else { M12_MAX_RESPONSE };

/// The frame one of gps-wire's encoders writes.
pub(crate) fn frame(encode: impl FnOnce(&mut [u8]) -> Result<usize, NoRoom>) -> Result<Vec<u8>, NoRoom> {
    let mut out = [0; FRAME_ROOM];
    let length = encode(&mut out)?;
    Ok(out[..length].to_vec())
}

/// After a code or value the guide gives no meaning.
pub(crate) const UNDEFINED: &str = "(not a defined value)";

/// How cnsclockii shows a value in its output and the events log.
pub(crate) trait Show {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result;

    fn shown(&self) -> Shown<'_, Self>
    where
        Self: Sized,
    {
        Shown(self)
    }
}

/// A value [`Show`]n, for `format!`.
#[derive(Debug)]
pub(crate) struct Shown<'a, T>(&'a T);

impl<T: Show> fmt::Display for Shown<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.show(f)
    }
}

/// A setting as cnsclockii checks and sets it, with what it is for its output.
pub(crate) trait Described: Setting + Show + PartialEq {
    const MEANING: &'static str;
}

/// Implements [`Show`] by each value's text.
macro_rules! show_by_value {
    ($type:ty { $($value:pat => $text:literal,)+ }) => {
        impl Show for $type {
            fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(match self { $($value => $text,)+ })
            }
        }
    };
}

/// Implements [`Described`], each setting with its meaning.
macro_rules! described {
    ($($type:ty: $meaning:literal;)+) => {
        $(impl Described for $type {
            const MEANING: &'static str = $meaning;
        })+
    };
}

described!(
    PulseOffset: "1 PPS offset";
    CableDelay: "1 PPS cable delay";
    TimeMode: "time mode";
    MaskAngle: "satellite mask angle";
    AtmosphericCorrectionSelect: "atmospheric models";
    PulseControl: "1 PPS control";
    PositionControl: "position control";
    TimeRaimSelect: "Time RAIM";
    TimeRaimAlarm: "Time RAIM alarm limit";
    CombinedTime: "date and time";
    HoldPosition: "position-hold position";
    ConstellationMode: "constellations";
);

/// Each `@@Sc` constellation bit as shown (CNS manual, p. 74).
const CONSTELLATION_TEXT: [(ConstellationMode, &str); 8] = [
    (ConstellationMode::GPS, "GPS"),
    (ConstellationMode::GLONASS, "GLONASS"),
    (ConstellationMode::GALILEO, "Galileo"),
    (ConstellationMode::BEIDOU, "BeiDou"),
    (ConstellationMode::QZSS, "QZSS"),
    (ConstellationMode::OTHER_1, "other 1"),
    (ConstellationMode::OTHER_2, "other 2"),
    (ConstellationMode::SBAS, "SBAS"),
];

impl Show for ConstellationMode {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<&str> =
            CONSTELLATION_TEXT.iter().filter(|(bit, _)| self.contains(*bit)).map(|(_, text)| *text).collect();
        f.write_str(&names.join(", "))
    }
}

/// One second, in `@@Ay`'s unit.
const NANOSECONDS_PER_SECOND: u32 = 1_000_000_000;

/// The 1 PPS `@@Ay` puts past half a second after the second is shown as
/// early by the rest: 999999000 ns is 1000 ns before the next second.
impl Show for PulseOffset {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let offset = self.get().0;
        let half = NANOSECONDS_PER_SECOND / 2;
        match offset {
            0 => write!(f, "0 ns (1 PPS on the second)"),
            late if late <= half => write!(f, "{late} ns (1 PPS {late} ns late)"),
            _ => write!(f, "{offset} ns (1 PPS {} ns early)", NANOSECONDS_PER_SECOND - offset),
        }
    }
}

impl Show for CableDelay {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ns", self.get().0)
    }
}

impl Show for TimeMode {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.show(f)
    }
}

impl Show for MaskAngle {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} degrees", self.get().0)
    }
}

/// `@@Gf`'s unit, 100 ns (p. 150).
pub(crate) const NANOSECONDS_PER_HUNDRED: u32 = 100;

impl Show for TimeRaimAlarm {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ns", u32::from(self.get().0) * NANOSECONDS_PER_HUNDRED)
    }
}

impl Show for CombinedTime {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let t = self.date_time();
        let o = self.gmt_offset();
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}, GMT offset {}{:02}:{:02}",
            t.year,
            t.month,
            t.day,
            t.hour,
            t.minute,
            t.second,
            if o.sign == Coded::Known(GmtSign::Negative) { '-' } else { '+' },
            o.hours,
            o.minutes
        )
    }
}

impl Show for HoldPosition {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&Position::from(*self), f)
    }
}

show_by_value!(TimeBase { TimeBase::Gps => "GPS", TimeBase::Utc => "UTC", });

show_by_value!(AtmosphericCorrectionSelect {
    AtmosphericCorrectionSelect(AtmosphericCorrection { ionospheric: false, tropospheric: false }) => "none",
    AtmosphericCorrectionSelect(AtmosphericCorrection { ionospheric: true, tropospheric: false }) =>
        "ionospheric",
    AtmosphericCorrectionSelect(AtmosphericCorrection { ionospheric: false, tropospheric: true }) =>
        "tropospheric",
    AtmosphericCorrectionSelect(AtmosphericCorrection { ionospheric: true, tropospheric: true }) =>
        "ionospheric and tropospheric",
});

show_by_value!(PulseControl {
    PulseControl(PulseMode::Off) => "off",
    PulseControl(PulseMode::Always) => "on continuously",
    PulseControl(PulseMode::Tracking) => "on while tracking",
    PulseControl(PulseMode::Confirmed) => "on while Time RAIM's conditions are met",
});

show_by_value!(PositionControl {
    PositionControl::ThreeDimensional => "3-D navigation",
    PositionControl::PositionHold => "position hold",
    PositionControl::TwoDimensional => "2-D navigation",
    PositionControl::AutoSurvey => "auto-survey",
});

show_by_value!(TimeRaimSelect { TimeRaimSelect::Disabled => "off", TimeRaimSelect::Enabled => "on", });

show_by_value!(FixStatus {
    FixStatus::ThreeDimensional => "3-D fix",
    FixStatus::TwoDimensional => "2-D fix",
    FixStatus::Propagate => "propagate",
    FixStatus::PositionHold => "position hold",
    FixStatus::Acquiring => "acquiring satellites",
    FixStatus::BadGeometry => "bad geometry",
});

show_by_value!(AntennaSense {
    AntennaSense::Ok => "OK",
    AntennaSense::Overcurrent => "over current",
    AntennaSense::Undercurrent => "under current",
    AntennaSense::NoBiasVoltage => "no voltage",
});

show_by_value!(RaimSolution {
    RaimSolution::Ok => "within the alarm limit",
    RaimSolution::Alarm => "ALARM",
    RaimSolution::Unknown => "unknown",
});

show_by_value!(RaimAbility {
    RaimAbility::Isolation => "detection and isolation possible",
    RaimAbility::Detection => "detection only",
    RaimAbility::Neither => "neither detection nor isolation",
});

// Whether the 1 PPS is put out.
show_by_value!(PulseStatus { PulseStatus::On => "yes", PulseStatus::Off => "NO", });

/// A status code the guide gives no meaning is shown as sent.
impl<T: Show> Show for Coded<T> {
    fn show(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Known(value) => value.show(f),
            Self::Unknown(code) => write!(f, "{code} {UNDEFINED}"),
        }
    }
}

/// A position as cnsclockii holds it: latitude and longitude in mas, north and
/// east positive, and GPS (ellipsoid) height (pp. 94, 157).  Its `Debug`
/// and `Display` never show the coordinates, unlike gps-wire's types.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Position {
    pub(crate) latitude: MilliArcSeconds,
    pub(crate) longitude: MilliArcSeconds,
    pub(crate) height: Centimeters,
}

impl fmt::Debug for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Position(withheld)")
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(position withheld)")
    }
}

/// The most a position answered or held differs from the one sent, by
/// rounding.
const ROUNDING_MAS: i32 = 1;
const ROUNDING_CM: i32 = 1;

impl Position {
    /// `@@As` for it, GPS height; `None` outside the receiver's ranges
    /// (p. 94).
    pub(crate) fn hold(self) -> Option<HoldPosition> {
        HoldPosition::new(self.latitude, self.longitude, self.height, HeightType::Gps)
    }

    /// Whether every coordinate is within the receiver's ranges (p. 94).
    pub(crate) fn in_range(self) -> bool {
        self.hold().is_some()
    }

    /// Within the receiver's rounding of `other`: an M12+ answers `@@As`
    /// with the height a centimeter off.
    pub(crate) fn near(&self, other: &Self) -> bool {
        (self.latitude.0 - other.latitude.0).abs() <= ROUNDING_MAS
            && (self.longitude.0 - other.longitude.0).abs() <= ROUNDING_MAS
            && (self.height.0 - other.height.0).abs() <= ROUNDING_CM
    }
}

impl From<HoldPosition> for Position {
    fn from(hold: HoldPosition) -> Self {
        Self { latitude: hold.latitude(), longitude: hold.longitude(), height: hold.height() }
    }
}

/// `@@Ha`'s position, its GPS height.
impl From<ReportedPosition> for Position {
    fn from(reported: ReportedPosition) -> Self {
        Self { latitude: reported.latitude, longitude: reported.longitude, height: reported.ellipsoid }
    }
}

/// In position hold (mode 100).  Position lock (bit 5) is the positioning
/// receivers' `@@AS` (p. 96), not part of the hold: an M12+ holds with it
/// clear.
pub(crate) fn holding(status: ReceiverStatus) -> bool {
    status.fix() == Coded::Known(FixStatus::PositionHold)
}

/// `@@Ha`'s channels used for the time solution.
pub(crate) fn used_for_time(status: &PositionStatus) -> usize {
    status.channels.iter().filter(|channel| channel.status.used_for_time()).count()
}

/// `@@Ha`'s channels used for the position fix.
pub(crate) fn used_for_position(status: &PositionStatus) -> usize {
    status.channels.iter().filter(|channel| channel.status.used_for_position()).count()
}

/// `@@Ha`'s oscillator offset and temperature ranges (p. 159).
const OSCILLATOR_OFFSET_MAX: OffsetHertz = OffsetHertz(250_000);
const OSCILLATOR_TEMPERATURE_RANGE: RangeInclusive<i16> = -110..=250;

/// Whether the oscillator offset is within the manual's 0 to 250,000 Hz;
/// the CNS's receiver fills it with something else.
pub(crate) fn oscillator_offset_in_range(status: &PositionStatus) -> bool {
    status.oscillator_offset <= OSCILLATOR_OFFSET_MAX
}

/// Whether the oscillator temperature is within the manual's -55 to +125
/// C; the CNS's receiver fills it with something else.
pub(crate) fn temperature_in_range(status: &PositionStatus) -> bool {
    let HalfDegreesCelsius(half_degrees) = status.oscillator_temperature;
    OSCILLATOR_TEMPERATURE_RANGE.contains(&half_degrees)
}

/// GPS less UTC, once decoded (p. 159).
pub(crate) fn utc_offset(mode: TimeModeStatus) -> Option<Seconds<i8>> {
    mode.utc_offset_decoded().then(|| mode.utc_offset())
}

/// The satellites in `set`, by ID.
pub(crate) fn satellites(set: PrnSet) -> Vec<u8> {
    (1..=PRNS).filter_map(Prn::new).filter(|&prn| set.contains(prn)).map(Prn::get).collect()
}

/// `@@Cj`'s text as cnsclockii shows it: its lines, trimmed, the blank ones left
/// out (p. 128).
pub(crate) fn id_lines(text: &[u8]) -> String {
    String::from_utf8_lossy(text)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
pub(crate) mod tests {
    use gps_types::units::{Centimeters, MilliArcSeconds, Nanoseconds, PrnSet, Seconds};
    use motorola_oncore::framing::OVERHEAD;
    use motorola_oncore::m12::message::{HA_POSITION_STATUS, HN_TIME_RAIM, response_length};
    use motorola_oncore::m12::setting::{
        AtmosphericCorrectionSelect, CableDelay, HoldPosition, MaskAngle, PositionControl, PulseControl,
        PulseOffset, Setting, TimeMode, TimeRaimAlarm, TimeRaimSelect,
    };
    use motorola_oncore::m12::status::{PositionStatus, ReceiverStatus};

    use super::{
        Coded, Position, RaimSolution, Show, UNDEFINED, frame, holding, id_lines, satellites,
        used_for_position, used_for_time, utc_offset,
    };

    fn query<S: Setting>() -> Vec<u8> {
        frame(S::encode_query).expect("fits")
    }

    /// The manual's complete query strings; `@@Gc`'s with its 0xFF, which
    /// the manual's string leaves out (checked on the CNS).
    #[test]
    fn queries_match_the_manual() {
        assert_eq!(
            query::<PulseOffset>(),
            [0x40, 0x40, 0x41, 0x79, 0xFF, 0xFF, 0xFF, 0xFF, 0x38, 0x0D, 0x0A]
        );
        assert_eq!(query::<CableDelay>(), [0x40, 0x40, 0x41, 0x7A, 0xFF, 0xFF, 0xFF, 0xFF, 0x3B, 0x0D, 0x0A]);
        assert_eq!(query::<TimeMode>(), [0x40, 0x40, 0x41, 0x77, 0xFF, 0xC9, 0x0D, 0x0A]);
        assert_eq!(query::<MaskAngle>(), [0x40, 0x40, 0x41, 0x67, 0xFF, 0xD9, 0x0D, 0x0A]);
        assert_eq!(query::<AtmosphericCorrectionSelect>(), [0x40, 0x40, 0x41, 0x71, 0xFF, 0xCF, 0x0D, 0x0A]);
        assert_eq!(query::<PulseControl>(), [0x40, 0x40, 0x47, 0x63, 0xFF, 0xDB, 0x0D, 0x0A]);
        assert_eq!(query::<PositionControl>(), [0x40, 0x40, 0x47, 0x64, 0xFF, 0xDC, 0x0D, 0x0A]);
        assert_eq!(query::<TimeRaimSelect>(), [0x40, 0x40, 0x47, 0x65, 0xFF, 0xDD, 0x0D, 0x0A]);
        assert_eq!(query::<TimeRaimAlarm>(), [0x40, 0x40, 0x47, 0x66, 0xFF, 0xFF, 0x21, 0x0D, 0x0A]);
    }

    /// `@@As`'s query bytes, `@@As` itself.
    const AS_HEADER: [u8; 4] = [0x40, 0x40, 0x41, 0x73];
    /// Out of every coordinate's range: `i32::MAX`.
    const QUERY_COORDINATE: [u8; 4] = [0x7F, 0xFF, 0xFF, 0xFF];
    const COORDINATES: usize = 3;
    /// The height type's query byte, the checksum worked out, CR LF.
    const AS_TRAILER: [u8; 4] = [0xFF, 0x4D, 0x0D, 0x0A];

    /// The M12 Oncore supplement's query (p. 25), not the guide's thirteen
    /// 0xFF (p. 95): an M12+ takes those as a position and holds there.
    #[test]
    fn the_hold_position_query_is_out_of_range() {
        let mut expected = AS_HEADER.to_vec();
        (0..COORDINATES).for_each(|_| expected.extend(QUERY_COORDINATE));
        expected.extend(AS_TRAILER);
        assert_eq!(query::<HoldPosition>(), expected);
    }

    #[test]
    fn positions_never_print() {
        let position =
            Position { latitude: MilliArcSeconds(1), longitude: MilliArcSeconds(2), height: Centimeters(3) };
        assert_eq!(format!("{position:?} {position}"), "Position(withheld) (position withheld)");
    }

    /// `@@Ha` receiver status: position hold with position lock.
    pub(crate) const HELD_STATUS: u16 = 0x8020;
    /// A 3-D fix in a cold start.
    const COLD_START_STATUS: u16 = 0xE080;
    /// GPS less UTC in [`ha_data`]'s UTC parameters.
    pub(crate) const GPS_LESS_UTC_S: i8 = 18;
    /// UTC mode, offset decoded, [`GPS_LESS_UTC_S`] (p. 159).
    const UTC_PARAMETERS: u8 = 0b1101_0010;
    /// Bit 7 of the UTC parameters: UTC mode.
    const UTC_MODE: u8 = 1 << 7;
    /// GPS mode, offset decoded, [`GPS_LESS_UTC_S`].
    pub(crate) const GPS_PARAMETERS: u8 = UTC_PARAMETERS & !UTC_MODE;

    /// [`ha_data`]'s date and time, and its other fields.
    const YEAR: u16 = 2026;
    const MONTH: u8 = 12;
    const DAY: u8 = 5;
    const HOUR: u8 = 3;
    const MINUTE: u8 = 15;
    const SECOND: u8 = 20;
    const DOP_TENTHS: u16 = 12;
    const VISIBLE: u8 = 11;
    const TRACKED: u8 = 10;
    const CHANNELS: u8 = 12;
    /// The channels, from the first, used for time and position.
    const USED: u8 = 9;
    /// Available for position (p. 158).
    const CHANNEL_MODE: u8 = 8;
    const SIGNAL: u8 = 40;
    /// A channel's status bits 11 and 7: used for time and for position.
    const CHANNEL_USED: u16 = 1 << 11 | 1 << 7;
    const CLOCK_BIAS_NS: i16 = -12;
    const OSCILLATOR_OFFSET_HZ: u32 = 12_345;
    const OSCILLATOR_HALF_DEGREES: i16 = 83;
    const ID_TAG: [u8; 6] = *b"      ";
    /// `@@Hn`'s pulse status on, its other codes 0 (p. 167).
    const PULSE_ON: u8 = 1;
    const SIGMA_NS: u16 = 4;

    /// A message's data, field by field: gps-wire encodes no answer.
    #[derive(Debug, Default)]
    struct Fields(Vec<u8>);

    impl Fields {
        fn put<const N: usize>(&mut self, bytes: [u8; N]) -> &mut Self {
            self.0.extend(bytes);
            self
        }

        fn position(&mut self, position: Position) -> &mut Self {
            self.put(position.latitude.0.to_be_bytes())
                .put(position.longitude.0.to_be_bytes())
                .put(position.height.0.to_be_bytes())
                .put(0_i32.to_be_bytes())
        }
    }

    /// `@@Ha`'s data (pp. 157 to 160).
    pub(crate) fn ha_data(status: u16, position: Position) -> Vec<u8> {
        ha_data_tracking(status, position, TRACKED, USED)
    }

    /// [`ha_data`] with `tracked` channels, the first `used` of them
    /// used for time and position.
    pub(crate) fn ha_data_tracking(status: u16, position: Position, tracked: u8, used: u8) -> Vec<u8> {
        let mut f = Fields::default();
        f.put([MONTH, DAY]).put(YEAR.to_be_bytes()).put([HOUR, MINUTE, SECOND]).put(0_u32.to_be_bytes());
        f.position(position).position(position);
        f.put(0_u16.to_be_bytes()).put(0_u16.to_be_bytes()).put(0_u16.to_be_bytes());
        f.put(DOP_TENTHS.to_be_bytes()).put([VISIBLE, tracked]);
        for svid in 1..=CHANNELS {
            let channel_status = if svid <= used { CHANNEL_USED } else { 0 };
            f.put([svid, CHANNEL_MODE, SIGNAL, 0]).put(channel_status.to_be_bytes());
        }
        f.put(status.to_be_bytes()).put(0_u16.to_be_bytes()).put(CLOCK_BIAS_NS.to_be_bytes());
        f.put(OSCILLATOR_OFFSET_HZ.to_be_bytes()).put(OSCILLATOR_HALF_DEGREES.to_be_bytes());
        f.put([UTC_PARAMETERS, 0, 0, 0]).put(ID_TAG);
        f.0
    }

    /// `@@Hn`'s data (p. 167): the 1 PPS on and UTC, Time RAIM within its
    /// limit, nothing removed, every channel empty.
    pub(crate) fn hn_data() -> Vec<u8> {
        let mut f = Fields::default();
        f.put([PULSE_ON, 0, 0, 0]).put(0_u32.to_be_bytes()).put(SIGMA_NS.to_be_bytes()).put([0]);
        for _ in 0..CHANNELS {
            f.put([0]).put(0_u32.to_be_bytes());
        }
        f.0
    }

    #[test]
    fn the_fixtures_are_the_guides_lengths() {
        assert_eq!(Some(ha_data(HELD_STATUS, NOWHERE).len() + OVERHEAD), response_length(HA_POSITION_STATUS));
        assert_eq!(Some(hn_data().len() + OVERHEAD), response_length(HN_TIME_RAIM));
    }

    const NOWHERE: Position =
        Position { latitude: MilliArcSeconds(0), longitude: MilliArcSeconds(0), height: Centimeters(0) };

    #[test]
    fn reads_the_hold_the_channels_and_the_utc_offset() {
        let status = PositionStatus::decode_data(&ha_data(HELD_STATUS, NOWHERE)).expect("decodes");
        assert!(holding(status.receiver_status));
        assert!(!holding(ReceiverStatus(COLD_START_STATUS)));
        assert_eq!(used_for_time(&status), usize::from(USED));
        assert_eq!(used_for_position(&status), usize::from(USED));
        assert_eq!(utc_offset(status.time_mode), Some(Seconds(GPS_LESS_UTC_S)));
    }

    /// Bits 0 and 2: satellites 1 and 3.
    const REMOVED_BITS: u32 = 0b101;
    const REMOVED: [u8; 2] = [1, 3];

    #[test]
    fn removed_satellites_by_id() {
        assert_eq!(satellites(PrnSet::from_bits(REMOVED_BITS)), REMOVED);
        assert!(satellites(PrnSet::EMPTY).is_empty());
    }

    /// A code `@@Hn`'s solution does not define (p. 167).
    const UNDEFINED_CODE: u8 = 7;

    #[test]
    fn undefined_codes_show_as_sent() {
        let solution: Coded<RaimSolution> = Coded::Unknown(UNDEFINED_CODE);
        assert_eq!(solution.shown().to_string(), format!("{UNDEFINED_CODE} {UNDEFINED}"));
        assert_eq!(Coded::Known(RaimSolution::Alarm).shown().to_string(), "ALARM");
    }

    #[test]
    fn receiver_id_lines() {
        let text = b"\r\nCOPYRIGHT 2021\r\nSFTW P/N # 160S1287-SW\r\n   \r\n";
        assert_eq!(id_lines(text), "COPYRIGHT 2021\nSFTW P/N # 160S1287-SW");
    }

    #[test]
    fn a_pulse_offset_shows_how_early_or_late_the_pulse_is() {
        /// The CNS clock's `@@Ay`: 1000 ns before the second.
        const CNS_OFFSET: Nanoseconds<u32> = Nanoseconds(999_999_000);
        const LATE: Nanoseconds<u32> = Nanoseconds(100);
        let shown = |offset| PulseOffset::new(offset).expect("in range").shown().to_string();
        assert_eq!(shown(CNS_OFFSET), "999999000 ns (1 PPS 1000 ns early)");
        assert_eq!(shown(LATE), "100 ns (1 PPS 100 ns late)");
        assert_eq!(shown(Nanoseconds(0)), "0 ns (1 PPS on the second)");
    }
}
