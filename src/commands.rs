//! What each subcommand does, on a [`Receiver`].  Output is ASCII, a line
//! per item; positions are shown only as distances.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use smartclock_gps::oncore::{MessageId, encode};

use crate::config::{CableDelays, InternalDelay, Settings, SettingsTable, Wanted};
use crate::geo::offset_m;
use crate::m12::{
    AtmosphericCorrection, CableDelay, CombinedTime, GmtOffset, HoldPosition, MAX_FRAME, MaskAngle, Position,
    PositionControl, PositionStatus, PulseControl, PulseOffset, ReceiverStatus, Setting, TimeMode, Traim,
    TraimAlarmLimit, TraimSolution, TraimStatus,
};
use crate::receiver::{Kind, Port, RESTORABLE, Receiver, ReceiverError};
use crate::wire::DecodeError;

/// How long a mode set with `@@Gd` may take to show in `@@Ha`.
const MODE_TIMEOUT: Duration = Duration::from_secs(30);
/// An auto-survey's 10,000 fixes take slightly over 2.5 h (p. 13); this
/// allows for lost fixes.
const SURVEY_TIMEOUT: Duration = Duration::from_secs(4 * 3600);
const SURVEY_REPORT_EVERY: Duration = Duration::from_secs(60);
const HALF_DEGREES_PER_DEGREE: f64 = 2.0;
const MILLISECONDS_PER_SECOND: f64 = 1000.0;
const DOP_PER_TENTH: f64 = 0.1;
const NO_SAVE: &str = "@@Sm: none on this receiver (not an SSR-M8)";

/// What became of one setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Same,
    Differs,
    Sent,
}

/// What to do with a setting that differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Apply {
    Report,
    Show,
    Send,
}

fn frame_hex(id: MessageId, data: &[u8]) -> Result<String> {
    let mut out = [0; MAX_FRAME];
    let length = encode(id, data, &mut out).with_context(|| format!("encoding {id}"))?;
    Ok(out[..length].iter().fold(String::new(), |mut text, byte| {
        if !text.is_empty() {
            text.push(' ');
        }
        let _ = write!(text, "{byte:02x}");
        text
    }))
}

/// Checks one setting; returns 1 if it differs and was not set.
fn one<S: Setting, P: Port>(receiver: &mut Receiver<P>, wanted: S, apply: Apply) -> Result<Outcome> {
    // A value the guide does not define is shown raw and set like any other.
    let current = match receiver.query::<S>() {
        Ok(current) if current == wanted => {
            println!("{} {}: {current} ok", S::ID, S::MEANING);
            return Ok(Outcome::Same);
        }
        Ok(current) => current.to_string(),
        Err(ReceiverError::Decode(DecodeError::Value { value, .. })) => {
            format!("{value} (not a defined value)")
        }
        Err(error) => return Err(error.into()),
    };
    println!("{} {}: {current} DIFFERS, want {wanted}", S::ID, S::MEANING);
    match apply {
        Apply::Report => Ok(Outcome::Differs),
        Apply::Show => {
            println!("  would send {}", frame_hex(S::ID, &wanted.encode())?);
            Ok(Outcome::Differs)
        }
        Apply::Send => {
            let answer = receiver.set(&wanted)?;
            ensure!(answer == wanted, "{} answered {answer}, not {wanted}", S::ID);
            println!("  set to {answer}");
            Ok(Outcome::Sent)
        }
    }
}

/// Every setting checked against `wanted`.
fn settings<P: Port>(receiver: &mut Receiver<P>, wanted: &Wanted, apply: Apply) -> Result<Vec<Outcome>> {
    let before =
        [one(receiver, wanted.pulse_offset, apply)?, one(receiver, wanted.cable_delays.total(), apply)?];
    println!("  {}", wanted.cable_delays);
    let mut outcomes = before.to_vec();
    outcomes.extend([
        one(receiver, wanted.time_mode, apply)?,
        one(receiver, wanted.mask_angle, apply)?,
        one(receiver, wanted.atmospheric_correction, apply)?,
        one(receiver, wanted.pulse_control, apply)?,
        one(receiver, wanted.traim, apply)?,
        one(receiver, wanted.traim_alarm_limit, apply)?,
    ]);
    Ok(outcomes)
}

fn count(outcomes: &[Outcome], which: Outcome) -> usize {
    outcomes.iter().filter(|&&outcome| outcome == which).count()
}

fn print_offset(what: &str, a: Position, b: Position) {
    let (horizontal, vertical) = offset_m(a, b);
    println!("{what}: {horizontal:.3} m horizontally, {vertical:+.3} m vertically");
}

fn print_hold(status: &PositionStatus) {
    let s = status.status;
    let lock = if s.position_lock() { "position lock" } else { "no position lock" };
    let verdict = if s.holding() { "ok" } else { "NOT HOLDING" };
    println!("@@Ha {}, {lock}: {verdict}", s.mode());
}

/// `check`: every setting, the hold and, if configured, the position.
/// True if all are as wanted.
pub(crate) fn check<P: Port>(
    receiver: &mut Receiver<P>,
    wanted: &Wanted,
    position: Option<Position>,
) -> Result<bool> {
    let differ = count(&settings(receiver, wanted, Apply::Report)?, Outcome::Differs);
    let status = receiver.status()?;
    print_hold(&status);
    let mut position_ok = true;
    if let Some(position) = position {
        let hold = receiver.query::<HoldPosition>()?.0;
        position_ok = hold.near(&position);
        println!(
            "@@As position-hold position: {}",
            if position_ok { "as configured" } else { "DIFFERS from the config" }
        );
        if !position_ok {
            print_offset("  @@As from the config", hold, position);
        }
        print_offset("held position from the config", status.unfiltered, position);
    }
    Ok(differ == 0 && status.status.holding() && position_ok)
}

/// The host's time now, as `@@Gb` takes it: UTC.
fn host_time() -> Result<CombinedTime> {
    let now = jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now());
    let byte = |value: i8| u8::try_from(value).context("a negative date or time field");
    Ok(CombinedTime {
        year: u16::try_from(now.year()).context("a year before 0")?,
        month: byte(now.month())?,
        day: byte(now.day())?,
        hour: byte(now.hour())?,
        minute: byte(now.minute())?,
        second: byte(now.second())?,
        gmt_offset: GmtOffset::default(),
    })
}

/// `set --reset`: `@@Cf`, then `@@Gb` with the host's UTC, which the
/// receiver takes as it tracks nothing yet: from that date it counts GPS
/// weeks, past a 1024-week rollover its firmware may not know.  `@@Cf`
/// sets every message to polled and, on an SSR-M8, clears what `@@Sm`
/// saved (CNS manual, p. 141), so what an SSR-M8 streamed is streamed
/// again; any other receiver is polled, and its streams stop.
fn reset<P: Port>(receiver: &mut Receiver<P>, send: bool) -> Result<()> {
    let streams = match receiver.kind()? {
        Kind::SsrM8 => receiver.streaming()?,
        Kind::Other => Vec::new(),
    };
    let unknown: Vec<String> =
        streams.iter().filter(|id| !RESTORABLE.contains(id)).map(ToString::to_string).collect();
    ensure!(
        unknown.is_empty(),
        "--reset: it streams {}, which cns cannot stream again; nothing sent",
        unknown.join(", ")
    );
    let restored: Vec<String> = streams.iter().map(ToString::to_string).collect();
    if !send {
        println!(
            "would send @@Cf (defaults; almanac, ephemeris, time and date cleared; hold off), @@Gb (the host's UTC), {}then every setting",
            if restored.is_empty() {
                String::new()
            } else {
                format!("{} once a second, ", restored.join(" and "))
            }
        );
        return Ok(());
    }
    receiver.reset()?;
    println!("@@Cf set to defaults: done; position hold is off until `position set`");
    let time = host_time()?;
    let answer = receiver.set(&time)?;
    if answer == time {
        println!("{} {}: {answer}", CombinedTime::ID, CombinedTime::MEANING);
    } else {
        println!("{} {}: answered {answer}, not {time}: NOT TAKEN", CombinedTime::ID, CombinedTime::MEANING);
    }
    for &id in &streams {
        receiver.stream(id)?;
        println!("{id}: streamed once a second again");
    }
    Ok(())
}

/// `set`: the settings that differ, shown or sent; saved if any were sent.
/// With `reset`, the receiver is reset first, and its date set.
pub(crate) fn set<P: Port>(
    receiver: &mut Receiver<P>,
    wanted: &Wanted,
    send: bool,
    with_reset: bool,
) -> Result<bool> {
    if with_reset {
        reset(receiver, send)?;
    }
    let apply = if send { Apply::Send } else { Apply::Show };
    let outcomes = settings(receiver, wanted, apply)?;
    // After `@@Cf` the defaults are kept too: it cleared what was saved.
    if count(&outcomes, Outcome::Sent) > 0 || send && with_reset {
        return keep(receiver);
    }
    match count(&outcomes, Outcome::Differs) {
        0 => println!("nothing to set"),
        differ => println!("{differ} to set; --yes sends them and saves"),
    }
    Ok(true)
}

/// After a change: saved if the receiver has `@@Sm`, else said to last
/// only as long as its power.
fn keep<P: Port>(receiver: &mut Receiver<P>) -> Result<bool> {
    match receiver.kind()? {
        Kind::SsrM8 => save(receiver),
        Kind::Other => {
            println!("{NO_SAVE}; the change lasts while it has power or backup power");
            Ok(true)
        }
    }
}

/// `save`: `@@Sm` 1; false if not saved or the receiver has no `@@Sm`.
pub(crate) fn save<P: Port>(receiver: &mut Receiver<P>) -> Result<bool> {
    if receiver.kind()? == Kind::Other {
        println!("{NO_SAVE}");
        return Ok(false);
    }
    let saved = receiver.save()?;
    println!("@@Sm save: {}", if saved { "saved" } else { "NOT SAVED" });
    Ok(saved)
}

/// `dump`: the receiver's settings as the config's, `@@Az` split as
/// `like` splits it.
pub(crate) fn dump<P: Port>(
    receiver: &mut Receiver<P>,
    internal: InternalDelay,
    like: &Settings,
) -> Result<String> {
    let wanted = Wanted {
        pulse_offset: receiver.query::<PulseOffset>()?,
        cable_delays: CableDelays::split(receiver.query::<CableDelay>()?, internal, like)?,
        time_mode: receiver.query::<TimeMode>()?,
        mask_angle: receiver.query::<MaskAngle>()?,
        atmospheric_correction: receiver.query::<AtmosphericCorrection>()?,
        pulse_control: receiver.query::<PulseControl>()?,
        traim: receiver.query::<Traim>()?,
        traim_alarm_limit: receiver.query::<TraimAlarmLimit>()?,
    };
    Ok(toml::to_string(&SettingsTable { settings: Settings::from_wanted(&wanted) })?)
}

/// `position show`: the mode, and distances between `@@As`, the held
/// position and the configured one.
pub(crate) fn position_show<P: Port>(receiver: &mut Receiver<P>, configured: Option<Position>) -> Result<()> {
    let status = receiver.status()?;
    print_hold(&status);
    let hold = receiver.query::<HoldPosition>()?.0;
    print_offset("held position from @@As", status.unfiltered, hold);
    if let Some(position) = configured {
        print_offset("@@As from the config", hold, position);
        print_offset("held position from the config", status.unfiltered, position);
    }
    Ok(())
}

/// `position set`: hold off, `@@As`, hold on, wait for the hold, save.
pub(crate) fn position_set<P: Port>(
    receiver: &mut Receiver<P>,
    position: Position,
    send: bool,
) -> Result<bool> {
    ensure!(position.in_range(), "position outside the receiver's ranges");
    if !send {
        println!(
            "would send @@Gd 0 (hold off; @@As is taken only then), @@As (the position, GPS height), @@Gd 1, then @@Sm 1"
        );
        println!("--yes sends them");
        return Ok(true);
    }
    // `@@Gd`'s answers are not trusted: after a power cycle the CNS's
    // receiver reads 0 while it holds.  The mode is read from `@@Ha`.
    // Hold is sent once hold is off, whether or not `@@As` took, so a
    // failure leaves it holding where it was.
    receiver.set(&PositionControl::Navigate3d)?;
    let placed = place(receiver, position);
    let on = receiver.set(&PositionControl::Hold);
    placed?;
    on?;
    let status = await_status(receiver, settled_hold, "position hold")?;
    print_hold(&status);
    print_offset("held position from @@As", status.unfiltered, position);
    keep(receiver)
}

/// `@@As`, checked against its answer.
fn place<P: Port>(receiver: &mut Receiver<P>, position: Position) -> Result<()> {
    let answer = receiver.set(&HoldPosition(position))?;
    ensure!(answer.0.near(&position), "@@As answered a different position");
    Ok(())
}

/// In position hold, the auto-survey, if any, over.
fn settled_hold(status: ReceiverStatus) -> bool {
    status.holding() && !status.surveying()
}

/// The first `@@Ha` whose status is `wanted`, within [`MODE_TIMEOUT`].
fn await_status<P: Port>(
    receiver: &mut Receiver<P>,
    wanted: impl Fn(ReceiverStatus) -> bool,
    what: &str,
) -> Result<PositionStatus> {
    let deadline = Instant::now() + MODE_TIMEOUT;
    loop {
        let status = receiver.status()?;
        if wanted(status.status) {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            bail!("no {what} within {MODE_TIMEOUT:?}: {}", status.status.mode());
        }
    }
}

/// `survey`: start an auto-survey; with `wait`, follow it to the hold and save.
pub(crate) fn survey<P: Port>(receiver: &mut Receiver<P>, send: bool, wait: bool) -> Result<bool> {
    if !send {
        println!(
            "would send @@Gd 3 (auto-survey: 10,000 fixes, about 2.8 h, then position hold){}",
            if wait { ", wait, then @@Sm 1" } else { "" }
        );
        println!("--yes sends it");
        return Ok(true);
    }
    // `@@Gd`'s answer is not trusted; see `position_set`.
    receiver.set(&PositionControl::Survey)?;
    await_status(receiver, ReceiverStatus::surveying, "auto-survey")?;
    if !wait {
        println!("surveying; `status` follows it, `save --yes` once it holds");
        return Ok(true);
    }
    let start = Instant::now();
    let mut reported = start;
    loop {
        let status = receiver.status()?;
        if settled_hold(status.status) {
            print_hold(&status);
            return keep(receiver);
        }
        if start.elapsed() >= SURVEY_TIMEOUT {
            bail!("survey not finished after {SURVEY_TIMEOUT:?}");
        }
        if reported.elapsed() >= SURVEY_REPORT_EVERY {
            reported = Instant::now();
            println!(
                "{} min: {}, surveying {}",
                start.elapsed().as_secs() / 60,
                status.status.mode(),
                status.status.surveying()
            );
        }
    }
}

/// The receiver's time of a message, as UTC: GPS time less GPS-UTC when
/// it keeps GPS time; none until it has decoded GPS-UTC.
fn receiver_utc(status: &PositionStatus) -> Option<jiff::Timestamp> {
    let t = status.time;
    let civil = jiff::civil::DateTime::new(
        i16::try_from(t.year).ok()?,
        i8::try_from(t.month).ok()?,
        i8::try_from(t.day).ok()?,
        i8::try_from(t.hour).ok()?,
        i8::try_from(t.minute).ok()?,
        i8::try_from(t.second).ok()?,
        i32::try_from(t.fraction.0).ok()?,
    )
    .ok()?;
    let time = jiff::tz::TimeZone::UTC.to_timestamp(civil).ok()?;
    if status.utc.utc() {
        return Some(time);
    }
    time.checked_sub(jiff::SignedDuration::from_secs(i64::from(status.utc.offset()?))).ok()
}

/// The receiver's time of a message less the host's, seconds; the message
/// comes after its second, so the receiver reads early by the delay.
fn receiver_less_host(status: &PositionStatus) -> Option<f64> {
    Some(receiver_utc(status)?.duration_since(jiff::Timestamp::now()).as_secs_f64())
}

fn describe(status: &PositionStatus, traim: &TraimStatus) -> String {
    let s = status.status;
    let mut lines = Vec::new();
    let t = status.time;
    let clock = receiver_less_host(status)
        .map_or_else(|| "?".to_owned(), |seconds| format!("{:+.0} ms", seconds * MILLISECONDS_PER_SECOND));
    let scale = if status.utc.utc() { "UTC" } else { "GPS" };
    lines.push(format!(
        "time      {:04}-{:02}-{:02} {:02}:{:02}:{:02} {scale}; receiver less host at receipt {clock}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    ));
    lines.push(format!(
        "mode      {}, {}{}{}",
        s.mode(),
        if s.position_lock() { "position lock" } else { "no position lock" },
        if s.surveying() { ", auto-survey" } else { "" },
        if s.cold_start() { ", cold start" } else { "" },
    ));
    lines.push(format!(
        "antenna   {}{}",
        s.antenna(),
        if s.insufficient_satellites() { "; insufficient visible satellites" } else { "" }
    ));
    lines.push(format!(
        "sats      {} visible, {} tracked, {} for time, {} for position, DOP {:.1}{}",
        status.visible,
        status.tracked,
        status.used_for_time(),
        status.used_for_position(),
        f64::from(status.dop.0) * DOP_PER_TENTH,
        if s.narrow_band() { ", narrow band" } else { "" }
    ));
    let removed = traim.removed_svids();
    lines.push(format!(
        "traim     {}, {}, accuracy {} ns, sawtooth {} ns, removed {}",
        traim.solution,
        traim.detection,
        traim.accuracy.0,
        traim.sawtooth.0,
        if removed.is_empty() { "none".to_owned() } else { format!("{removed:?}") }
    ));
    lines.push(format!(
        "pulse     {}, on {}",
        if traim.pulse_gps { "GPS" } else { "UTC" },
        if traim.pulse_on { "yes" } else { "NO" }
    ));
    let outside = |in_range: bool| if in_range { "" } else { " (outside the manual's range)" };
    lines.push(format!(
        "clock     bias {} ns, oscillator offset {} Hz{}, temperature {:.1} C{}",
        status.clock_bias.0,
        status.oscillator_offset_hz,
        outside(status.oscillator_offset_in_range()),
        f64::from(status.oscillator_temperature) / HALF_DEGREES_PER_DEGREE,
        outside(status.temperature_in_range()),
    ));
    lines.push(format!(
        "utc       offset {}",
        status.utc.offset().map_or_else(|| "not decoded".to_owned(), |seconds| format!("{seconds} s"))
    ));
    lines.join("\n")
}

/// `status`: one `@@Ha` and one `@@Hn`, described.
pub(crate) fn status<P: Port>(receiver: &mut Receiver<P>) -> Result<bool> {
    let (status, traim) = receiver.status_and_traim()?;
    println!("{}", describe(&status, &traim));
    Ok(status.status.holding() && traim.solution == TraimSolution::Ok)
}

/// `watch`: a line a second, flagging the hold lost or regained, a Time
/// RAIM alarm and an antenna fault.  Runs `count` seconds, or until stopped.
pub(crate) fn watch<P: Port>(receiver: &mut Receiver<P>, count: Option<u64>) -> Result<bool> {
    let mut last_holding = None;
    let mut seen = 0;
    let mut ok = true;
    while count.is_none_or(|n| seen < n) {
        let (status, traim) = receiver.status_and_traim()?;
        let s = status.status;
        let t = status.time;
        let mut flags = Vec::new();
        if last_holding.is_some_and(|was| was != s.holding()) {
            flags.push(if s.holding() { "HOLD REGAINED" } else { "HOLD LOST" });
        }
        if traim.solution == TraimSolution::Alarm {
            flags.push("TRAIM ALARM");
        }
        if s.antenna() != crate::m12::Antenna::Ok {
            flags.push("ANTENNA");
        }
        ok &= s.holding() && flags.is_empty();
        last_holding = Some(s.holding());
        println!(
            "{:02}:{:02}:{:02} {} lock {} sats {}/{} time {} traim {} acc {} ns saw {:+} ns{}",
            t.hour,
            t.minute,
            t.second,
            s.mode(),
            u8::from(s.position_lock()),
            status.tracked,
            status.visible,
            status.used_for_time(),
            traim.solution,
            traim.accuracy.0,
            traim.sawtooth.0,
            flags.iter().fold(String::new(), |line, flag| line + " " + flag)
        );
        seen += 1;
    }
    Ok(ok)
}

/// The config's position, converted, or why not.
pub(crate) fn configured_position(config: Option<&crate::config::Config>) -> Result<Option<Position>> {
    config
        .and_then(|c| c.position)
        .map(|geodetic| geodetic.to_position().context("the config's position"))
        .transpose()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use smartclock_gps::units::{Centimeters, MilliArcSeconds};

    use super::{
        Duration, InternalDelay, Position, Receiver, Settings, SettingsTable, Wanted, check, dump,
        position_set, position_show, receiver_utc, save, set, status, survey, watch,
    };
    use crate::events::Events;
    use crate::m12::tests::{GPS_LESS_UTC_S, GPS_PARAMETERS, HELD_STATUS, ha_data};
    use crate::m12::{AG, AQ, AS, AW, AY, AZ, CF, GB, GC, GD, GE, GF, HA, HN, SM};
    use crate::m12::{HoldPosition, PositionStatus, Setting, UtcParameters};
    use crate::receiver::fake::{FakePort, Fault};

    const SHORT: Duration = Duration::from_millis(200);
    /// Rev M's first serial (manual, p. 124).
    const SERIAL: u32 = 404_426;
    const HELD: Position = Position {
        latitude: MilliArcSeconds(123_456_789),
        longitude: MilliArcSeconds(-98_765_432),
        height: Centimeters(4_321),
    };

    fn internal() -> InternalDelay {
        InternalDelay::new(SERIAL, None).expect("in the table")
    }

    /// `@@Gf` 29685, as one M12+ reads after a cold start: above the
    /// guide's 10,000 (p. 151).
    const UNDEFINED_ALARM_LIMIT: [u8; 2] = [0x73, 0xF5];

    fn settings() -> Settings {
        let text = r#"
            pulse_offset_ns = 999999000
            measurement_cable_delay_ns = 5
            antenna_cable_delay_ns = 60
            time_mode = "utc"
            mask_angle_deg = 5
            atmospheric_correction = "both"
            pulse_control = "continuous"
            traim = "on"
            traim_alarm_limit_ns = 500
        "#;
        toml::from_str::<Settings>(text).expect("parses")
    }

    fn wanted() -> Wanted {
        settings().wanted(internal()).expect("valid")
    }

    fn values(w: &Wanted) -> HashMap<smartclock_gps::oncore::MessageId, Vec<u8>> {
        HashMap::from([
            (AY, w.pulse_offset.encode()),
            (AZ, w.cable_delays.total().encode()),
            (AW, w.time_mode.encode()),
            (AG, w.mask_angle.encode()),
            (AQ, w.atmospheric_correction.encode()),
            (GC, w.pulse_control.encode()),
            (GE, w.traim.encode()),
            (GF, w.traim_alarm_limit.encode()),
            (GD, vec![0]),
            (AS, HoldPosition(HELD).encode()),
        ])
    }

    fn receiver(
        values: HashMap<smartclock_gps::oncore::MessageId, Vec<u8>>,
        holding: bool,
    ) -> Receiver<FakePort> {
        logging_receiver(values, holding, Events::none(), None)
    }

    fn logging_receiver(
        values: HashMap<smartclock_gps::oncore::MessageId, Vec<u8>>,
        holding: bool,
        events: Events,
        fault: Option<(smartclock_gps::oncore::MessageId, Fault)>,
    ) -> Receiver<FakePort> {
        let mut port = FakePort::new(values, holding, HELD);
        port.fault = fault;
        Receiver::new(port, events).with_timeout(SHORT)
    }

    fn m12(values: HashMap<smartclock_gps::oncore::MessageId, Vec<u8>>, holding: bool) -> Receiver<FakePort> {
        Receiver::new(FakePort::m12(values, holding, HELD), Events::none()).with_timeout(SHORT)
    }

    #[test]
    fn an_m12_is_polled_and_not_saved() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY, vec![0, 0, 0, 0]);
        let mut r = m12(v, true);
        assert!(set(&mut r, &w, true, false).expect("runs"));
        assert_eq!(r.port().commands, [AY]);
        assert!(check(&mut r, &w, Some(HELD)).expect("runs"));
        assert!(status(&mut r).expect("runs"));
        assert!(watch(&mut r, Some(2)).expect("runs"));
        assert!(!save(&mut r).expect("runs"));
        assert_eq!(r.port().commands, [AY]);
    }

    #[test]
    fn reset_sets_defaults_the_date_the_streams_then_what_differs() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY, vec![0, 0, 0, 0]);
        let mut r = m12(v.clone(), true);
        assert!(set(&mut r, &w, false, true).expect("runs"));
        assert!(r.port().commands.is_empty());
        assert!(set(&mut r, &w, true, true).expect("runs"));
        assert_eq!(r.port().commands, [CF, GB, AY]);
        let mut ssr = receiver(v, true);
        assert!(set(&mut ssr, &w, false, true).expect("runs"));
        assert!(ssr.port().commands.is_empty());
        assert!(set(&mut ssr, &w, true, true).expect("runs"));
        assert_eq!(ssr.port().commands, [CF, GB, HA, HN, AY, SM]);
        assert!(ssr.port().saved);
        assert!(status(&mut ssr).is_ok(), "streams again");
    }

    #[test]
    fn an_m12_holds_its_as_rounded_and_reads_it_back() {
        let w = wanted();
        assert!(check(&mut m12(values(&w), true), &w, Some(HELD)).expect("runs"));
        let elsewhere = Position { height: Centimeters(0), ..HELD };
        assert!(!check(&mut m12(values(&w), true), &w, Some(elsewhere)).expect("runs"));
        assert!(!check(&mut m12(values(&w), false), &w, Some(HELD)).expect("runs"));
        assert!(position_show(&mut m12(values(&w), true), Some(HELD)).is_ok());
        let target = Position { height: Centimeters(HELD.height.0 + 1), ..HELD };
        let mut r = m12(values(&w), false);
        assert!(position_set(&mut r, target, true).expect("runs"));
        assert!(check(&mut r, &w, Some(target)).expect("runs"));
    }

    #[test]
    fn an_m12_holds_without_saving() {
        let target =
            Position { latitude: MilliArcSeconds(1), longitude: MilliArcSeconds(2), height: Centimeters(3) };
        let mut r = m12(values(&wanted()), false);
        assert!(position_set(&mut r, target, true).expect("runs"));
        assert_eq!(r.port().commands, [GD, AS, GD]);
        assert!(r.port().holding);
    }

    #[test]
    fn check_passes_when_all_match_and_holding() {
        let w = wanted();
        assert!(check(&mut receiver(values(&w), true), &w, Some(HELD)).expect("runs"));
    }

    #[test]
    fn check_fails_on_a_difference_on_no_hold_or_another_position() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AZ, vec![0, 0, 0, 0]);
        assert!(!check(&mut receiver(v, true), &w, None).expect("runs"));
        assert!(!check(&mut receiver(values(&w), false), &w, None).expect("runs"));
        let elsewhere = Position { height: Centimeters(0), ..HELD };
        assert!(!check(&mut receiver(values(&w), true), &w, Some(elsewhere)).expect("runs"));
    }

    #[test]
    fn set_without_yes_changes_nothing() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY, vec![0, 0, 0, 0]);
        let mut r = receiver(v, true);
        assert!(set(&mut r, &w, false, false).expect("runs"));
        assert!(r.port().commands.is_empty());
    }

    #[test]
    fn set_sends_only_what_differs_then_saves() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY, vec![0, 0, 0, 0]);
        v.insert(GF, vec![0, 7]);
        let mut r = receiver(v, true);
        assert!(set(&mut r, &w, true, false).expect("runs"));
        assert_eq!(r.port().commands, [AY, GF, SM]);
        assert!(r.port().saved);
    }

    #[test]
    fn set_overwrites_a_value_the_guide_does_not_define() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(GF, UNDEFINED_ALARM_LIMIT.to_vec());
        let mut r = receiver(v.clone(), true);
        assert!(!check(&mut r, &w, None).expect("runs"));
        assert!(r.port().commands.is_empty());
        assert!(set(&mut r, &w, true, false).expect("runs"));
        assert_eq!(r.port().commands, [GF, SM]);
        assert!(check(&mut r, &w, None).expect("runs"));
    }

    #[test]
    fn set_with_nothing_to_set_does_not_save() {
        let w = wanted();
        let mut r = receiver(values(&w), true);
        assert!(set(&mut r, &w, true, false).expect("runs"));
        assert!(r.port().commands.is_empty());
    }

    #[test]
    fn a_command_without_an_answer_is_logged() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY, vec![0, 0, 0, 0]);
        let dir = std::env::temp_dir().join(format!("cns-commands-{}", std::process::id()));
        let path = dir.join("events.log");
        let mut r = logging_receiver(v, true, Events::to_file(path.clone()), Some((AY, Fault::Silent)));
        assert!(set(&mut r, &w, true, false).is_err());
        let text = std::fs::read_to_string(&path).expect("reads");
        assert!(text.contains("@@Ay") && text.contains("FAILED"), "{text}");
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn position_set_holds_there_and_saves() {
        let w = wanted();
        let target =
            Position { latitude: MilliArcSeconds(1), longitude: MilliArcSeconds(2), height: Centimeters(3) };
        let mut r = receiver(values(&w), false);
        assert!(position_set(&mut r, target, true).expect("runs"));
        assert_eq!(r.port().commands, [GD, AS, GD, SM]);
        assert_eq!(r.port().held, target);
        assert!(r.port().holding);
    }

    /// `@@As` refused: hold is sent again, at the old position, unsaved.
    #[test]
    fn position_set_failing_leaves_it_holding() {
        let target = Position { height: Centimeters(0), ..HELD };
        let mut r = logging_receiver(values(&wanted()), true, Events::none(), Some((AS, Fault::Refuse)));
        assert!(position_set(&mut r, target, true).is_err());
        assert_eq!(r.port().commands, [GD, AS, GD]);
        assert!(r.port().holding);
        assert_eq!(r.port().held, HELD);
        assert!(!r.port().saved);
    }

    #[test]
    fn survey_starts_and_shows_in_the_status() {
        let mut r = receiver(values(&wanted()), true);
        assert!(survey(&mut r, true, false).expect("runs"));
        assert_eq!(r.port().commands, [GD]);
        assert!(r.port().surveying);
    }

    #[test]
    fn gps_time_is_converted_to_utc() {
        let utc = PositionStatus::decode(&ha_data(HELD_STATUS, HELD)).expect("decodes");
        let gps = PositionStatus { utc: UtcParameters(GPS_PARAMETERS), ..utc.clone() };
        let offset = jiff::SignedDuration::from_secs(i64::from(GPS_LESS_UTC_S));
        assert_eq!(receiver_utc(&gps), receiver_utc(&utc).map(|time| time - offset));
    }

    #[test]
    fn position_set_without_yes_sends_nothing() {
        let mut r = receiver(values(&wanted()), false);
        assert!(position_set(&mut r, HELD, false).expect("runs"));
        assert!(r.port().commands.is_empty());
    }

    #[test]
    fn dump_round_trips_through_the_config() {
        let w = wanted();
        let text = dump(&mut receiver(values(&w), true), internal(), &settings()).expect("runs");
        let table = toml::from_str::<SettingsTable>(&text).expect("parses");
        assert_eq!(table.settings.wanted(internal()).expect("valid"), w);
    }

    #[test]
    fn status_and_watch_run() {
        let mut r = receiver(values(&wanted()), true);
        assert!(status(&mut r).expect("runs"));
        assert!(watch(&mut r, Some(2)).expect("runs"));
    }
}
