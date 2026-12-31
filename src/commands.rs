//! What each subcommand does, on a [`Receiver`].  Output is ASCII, a line
//! per item; positions are shown only as distances.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use gps_types::codec::Coded;
use gps_types::units::{Hours, Minutes, Nanoseconds};
use gps_types::values::{DateTime, TimeBase};
use motorola_oncore::m12::DecodeError;
use motorola_oncore::m12::constellation::ConstellationMode;
use motorola_oncore::m12::setting::{
    AtmosphericCorrectionSelect, CableDelay, CombinedTime, HoldPosition, MaskAngle, PositionControl,
    PulseControl, PulseOffset, Setting, TimeMode, TimeRaimAlarm, TimeRaimSelect,
};
use motorola_oncore::m12::status::{AntennaSense, GmtSign, PositionStatus, ReceiverStatus};
use motorola_oncore::m12::time_raim::TimeRaimStatus;
use motorola_oncore::values::RaimSolution;

use crate::config::{Antenna, CableDelays, InternalDelay, Settings, SettingsTable, Wanted};
use crate::geo::offset_m;
use crate::m12::{
    Described, Position, Show, UNDEFINED, frame, holding, oscillator_offset_in_range, satellites,
    temperature_in_range, used_for_position, used_for_time, utc_offset,
};
use crate::receiver::{Kind, Port, Receiver, ReceiverError, Stream};

/// How long a mode set with `@@Gd` may take to show in `@@Ha`.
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

/// The command `setting` sets, in hex.
fn frame_hex<S: Described>(setting: &S) -> Result<String> {
    let command = frame(|out| setting.encode(out)).with_context(|| format!("encoding {}", S::ID))?;
    Ok(command.iter().fold(String::new(), |mut text, byte| {
        if !text.is_empty() {
            text.push(' ');
        }
        let _ = write!(text, "{byte:02x}");
        text
    }))
}

/// Checks one setting; returns 1 if it differs and was not set.
fn one<S: Described, P: Port>(receiver: &mut Receiver<P>, wanted: S, apply: Apply) -> Result<Outcome> {
    // A value the guide does not define is shown raw and set like any other.
    let current = match receiver.query::<S>() {
        Ok(current) if current == wanted => {
            println!("{} {}: {} ok", S::ID, S::MEANING, current.shown());
            return Ok(Outcome::Same);
        }
        Ok(current) => current.shown().to_string(),
        Err(ReceiverError::Decode(DecodeError::OutOfRange { value, .. })) => format!("{value} {UNDEFINED}"),
        Err(error) => return Err(error.into()),
    };
    println!("{} {}: {current} DIFFERS, want {}", S::ID, S::MEANING, wanted.shown());
    match apply {
        Apply::Report => Ok(Outcome::Differs),
        Apply::Show => {
            println!("  would send {}", frame_hex(&wanted)?);
            Ok(Outcome::Differs)
        }
        Apply::Send => {
            let answer = receiver.set(&wanted)?;
            ensure!(answer == wanted, "{} answered {}, not {}", S::ID, answer.shown(), wanted.shown());
            println!("  set to {}", answer.shown());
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
    if let Some(constellations) = wanted.constellations {
        outcomes.push(match receiver.kind()? {
            Kind::SsrM8 => one(receiver, constellations, apply)?,
            Kind::Other => {
                println!("{} {}: not on an M12+", ConstellationMode::ID, ConstellationMode::MEANING);
                Outcome::Same
            }
        });
    }
    Ok(outcomes)
}

fn count(outcomes: &[Outcome], which: Outcome) -> usize {
    outcomes.iter().filter(|&&outcome| outcome == which).count()
}

/// An antenna's name and its position, converted.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sited<'a> {
    pub(crate) antenna: &'a str,
    pub(crate) position: Position,
}

fn print_offset(what: &str, a: Position, b: Position) {
    let (horizontal, vertical) = offset_m(a, b);
    println!("{what}: {horizontal:.3} m horizontally, {vertical:+.3} m vertically");
}

fn print_hold(status: &PositionStatus) {
    let s = status.receiver_status;
    let lock = if s.position_lock() { "position lock" } else { "no position lock" };
    let verdict = match (holding(s), status.tracked) {
        (true, _) => "ok",
        (false, 0) => "NOT HOLDING: no satellites tracked",
        (false, _) => "NOT HOLDING",
    };
    println!("@@Ha {}, {lock}: {verdict}", s.fix().shown());
}

/// `check`: every setting, the hold and, if there is an antenna, its
/// position.  True if all are as wanted.
pub(crate) fn check<P: Port>(
    receiver: &mut Receiver<P>,
    wanted: &Wanted,
    sited: Option<Sited<'_>>,
) -> Result<bool> {
    let differ = count(&settings(receiver, wanted, Apply::Report)?, Outcome::Differs);
    let status = receiver.status()?;
    print_hold(&status);
    let position_ok = match sited {
        Some(sited) => placed_at(receiver, sited, &status)?,
        None => {
            println!("@@As position-hold position: no antenna, not checked");
            true
        }
    };
    Ok(differ == 0 && holding(status.receiver_status) && position_ok)
}

/// Whether `@@As` is the antenna's position, said with how far the
/// receiver holds from it.
fn placed_at<P: Port>(receiver: &mut Receiver<P>, sited: Sited<'_>, status: &PositionStatus) -> Result<bool> {
    let Sited { antenna, position } = sited;
    let hold = Position::from(receiver.query::<HoldPosition>()?);
    let placed = hold.near(&position);
    println!(
        "@@As position-hold position: {} antenna {antenna}'s",
        if placed { "as" } else { "DIFFERS from" }
    );
    if !placed {
        print_offset(&format!("  @@As from antenna {antenna}"), hold, position);
    }
    print_offset(&format!("held position from antenna {antenna}"), status.unfiltered.into(), position);
    Ok(placed)
}

/// The host's time now, as `@@Gb` takes it: UTC.
fn host_time() -> Result<CombinedTime> {
    let now = jiff::tz::TimeZone::UTC.to_datetime(jiff::Timestamp::now());
    let byte = |value: i8| u8::try_from(value).context("a negative date or time field");
    let date_time = DateTime {
        year: u16::try_from(now.year()).context("a year before 0")?,
        month: byte(now.month())?,
        day: byte(now.day())?,
        hour: byte(now.hour())?,
        minute: byte(now.minute())?,
        second: byte(now.second())?,
    };
    CombinedTime::new(date_time, GmtSign::Positive, Hours(0), Minutes(0))
        .context("the host's time is outside @@Gb's range")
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
        streams.iter().filter(|&&id| Stream::of(id).is_none()).map(ToString::to_string).collect();
    ensure!(
        unknown.is_empty(),
        "--reset: it streams {}, which cnsclockii cannot stream again; nothing sent",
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
    println!("@@Cf set to defaults: done; position hold is off");
    let time = host_time()?;
    let answer = receiver.set(&time)?;
    let (id, meaning) = (CombinedTime::ID, CombinedTime::MEANING);
    if answer == time {
        println!("{id} {meaning}: {}", answer.shown());
    } else {
        println!("{id} {meaning}: answered {}, not {}: NOT TAKEN", answer.shown(), time.shown());
    }
    for stream in streams.into_iter().filter_map(Stream::of) {
        receiver.stream(stream)?;
        println!("{}: streamed once a second again", stream.id());
    }
    Ok(())
}

/// `set`: the settings that differ, and, if there is an antenna, its
/// position unless the receiver holds there, shown or sent; saved if any
/// were sent.  With `reset`, the receiver is reset first, and its date
/// set.  False if sent but not holding.
pub(crate) fn set<P: Port>(
    receiver: &mut Receiver<P>,
    wanted: &Wanted,
    sited: Option<Sited<'_>>,
    send: bool,
    with_reset: bool,
) -> Result<bool> {
    if with_reset {
        reset(receiver, send)?;
    }
    let apply = if send { Apply::Send } else { Apply::Show };
    let outcomes = settings(receiver, wanted, apply)?;
    // After `@@Cf` the defaults are kept too: it cleared what was saved.
    let mut sent = count(&outcomes, Outcome::Sent) > 0 || send && with_reset;
    let mut differ = count(&outcomes, Outcome::Differs);
    let mut held = true;
    if let Some(sited) = sited {
        let status = receiver.status()?;
        print_hold(&status);
        if !(placed_at(receiver, sited, &status)? && holding(status.receiver_status)) {
            if send {
                held = hold_at(receiver, sited.position)?;
                sent = true;
            } else {
                println!("  would send {HOLD_SEQUENCE}");
                differ += 1;
            }
        }
    }
    if sent {
        return Ok(keep(receiver)? && held);
    }
    match differ {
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
/// `like` and `antenna` split it; what is left for the antenna cable, a
/// comment, since it is the antenna's.
pub(crate) fn dump<P: Port>(
    receiver: &mut Receiver<P>,
    internal: InternalDelay,
    like: &Settings,
    antenna: Option<&Antenna>,
) -> Result<String> {
    let removed = antenna.and_then(Antenna::cable_delay).is_some();
    let measurement = Nanoseconds(like.measurement_cable_delay_ns);
    let wanted = Wanted {
        pulse_offset: receiver.query::<PulseOffset>()?,
        cable_delays: CableDelays::split(receiver.query::<CableDelay>()?, internal, measurement, removed)?,
        time_mode: receiver.query::<TimeMode>()?,
        mask_angle: receiver.query::<MaskAngle>()?,
        atmospheric_correction: receiver.query::<AtmosphericCorrectionSelect>()?,
        pulse_control: receiver.query::<PulseControl>()?,
        traim: receiver.query::<TimeRaimSelect>()?,
        traim_alarm_limit: receiver.query::<TimeRaimAlarm>()?,
        constellations: match receiver.kind()? {
            Kind::SsrM8 => Some(receiver.query::<ConstellationMode>()?),
            Kind::Other => None,
        },
    };
    let settings = toml::to_string(&SettingsTable { settings: Settings::from_wanted(&wanted) })?;
    Ok(match wanted.cable_delays.antenna {
        Some(delay) => format!("{settings}\n# [[antenna]] cable_delay_ns = {}: what @@Az leaves\n", delay.0),
        None => settings,
    })
}

/// `position show`: the mode, and distances between `@@As`, the held
/// position and the antenna's.
pub(crate) fn position_show<P: Port>(receiver: &mut Receiver<P>, sited: Option<Sited<'_>>) -> Result<()> {
    let status = receiver.status()?;
    print_hold(&status);
    let hold = Position::from(receiver.query::<HoldPosition>()?);
    let held = Position::from(status.unfiltered);
    print_offset("held position from @@As", held, hold);
    if let Some(Sited { antenna, position }) = sited {
        print_offset(&format!("@@As from antenna {antenna}"), hold, position);
        print_offset(&format!("held position from antenna {antenna}"), held, position);
    }
    Ok(())
}

/// `position set`: hold off, `@@As`, hold on, wait for the hold, save.
pub(crate) fn position_set<P: Port>(
    receiver: &mut Receiver<P>,
    position: Position,
    send: bool,
) -> Result<bool> {
    if !send {
        println!("would send {HOLD_SEQUENCE}, then @@Sm 1");
        println!("--yes sends them");
        return Ok(true);
    }
    let held = hold_at(receiver, position)?;
    Ok(keep(receiver)? && held)
}

/// What [`hold_at`] sends.
const HOLD_SEQUENCE: &str =
    "@@Gd 0 (hold off; @@As is taken only then), @@As (the position, GPS height), @@Gd 1";

/// Hold off, `@@As`, hold on, and wait for the hold; false if no
/// satellite is tracked to show it.
fn hold_at<P: Port>(receiver: &mut Receiver<P>, position: Position) -> Result<bool> {
    let hold = position.hold().context("position outside the receiver's ranges")?;
    // `@@Gd`'s answers are not trusted: after a power cycle the CNS's
    // receiver reads 0 while it holds.  The mode is read from `@@Ha`.
    // Hold is sent once hold is off, whether or not `@@As` took, so a
    // failure leaves it holding where it was.
    receiver.set(&PositionControl::ThreeDimensional)?;
    let placed = place(receiver, hold);
    let on = receiver.set(&PositionControl::PositionHold);
    placed?;
    on?;
    let status = match await_status(receiver, settled_hold)? {
        Waited::Reached(status) => status,
        // With none tracked a receiver shows acquiring, held or not.
        Waited::TimedOut(status) if status.tracked == 0 => {
            print_hold(&status);
            println!("@@Gd answered position hold: it holds once it tracks satellites");
            return Ok(false);
        }
        Waited::TimedOut(status) => bail!(no_status(receiver, "position hold", &status)),
    };
    print_hold(&status);
    print_offset("held position from @@As", status.unfiltered.into(), position);
    Ok(true)
}

/// `@@As`, checked against its answer.
fn place<P: Port>(receiver: &mut Receiver<P>, hold: HoldPosition) -> Result<()> {
    let answer = Position::from(receiver.set(&hold)?);
    ensure!(answer.near(&hold.into()), "@@As answered a different position");
    Ok(())
}

/// In position hold, the auto-survey, if any, over.
fn settled_hold(status: ReceiverStatus) -> bool {
    holding(status) && !status.autosurvey()
}

/// What [`await_status`] ended with: an `@@Ha`.
#[derive(Debug)]
enum Waited {
    /// The first whose status was the one wanted.
    Reached(PositionStatus),
    /// The last, at the receiver's mode timeout.
    TimedOut(PositionStatus),
}

/// The first `@@Ha` whose status is `wanted`, or the last within the
/// receiver's mode timeout.
fn await_status<P: Port>(
    receiver: &mut Receiver<P>,
    wanted: impl Fn(ReceiverStatus) -> bool,
) -> Result<Waited> {
    let deadline = Instant::now() + receiver.mode_timeout();
    loop {
        let status = receiver.status()?;
        if wanted(status.receiver_status) {
            return Ok(Waited::Reached(status));
        }
        if Instant::now() >= deadline {
            return Ok(Waited::TimedOut(status));
        }
    }
}

fn no_status<P: Port>(receiver: &Receiver<P>, what: &str, status: &PositionStatus) -> String {
    format!("no {what} within {:?}: {}", receiver.mode_timeout(), status.receiver_status.fix().shown())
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
    receiver.set(&PositionControl::AutoSurvey)?;
    if let Waited::TimedOut(status) = await_status(receiver, ReceiverStatus::autosurvey)? {
        bail!(no_status(receiver, "auto-survey", &status));
    }
    if !wait {
        println!("surveying; `status` follows it, `save --yes` once it holds");
        return Ok(true);
    }
    let start = Instant::now();
    let mut reported = start;
    loop {
        let status = receiver.status()?;
        if settled_hold(status.receiver_status) {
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
                status.receiver_status.fix().shown(),
                status.receiver_status.autosurvey()
            );
        }
    }
}

/// The receiver's time of a message, as UTC: GPS time less GPS-UTC when
/// it keeps GPS time; none until it has decoded GPS-UTC.
fn receiver_utc(status: &PositionStatus) -> Option<jiff::Timestamp> {
    let t = status.date_time;
    let civil = jiff::civil::DateTime::new(
        i16::try_from(t.year).ok()?,
        i8::try_from(t.month).ok()?,
        i8::try_from(t.day).ok()?,
        i8::try_from(t.hour).ok()?,
        i8::try_from(t.minute).ok()?,
        i8::try_from(t.second).ok()?,
        i32::try_from(status.fraction.0).ok()?,
    )
    .ok()?;
    let time = jiff::tz::TimeZone::UTC.to_timestamp(civil).ok()?;
    if status.time_mode.time_base() == TimeBase::Utc {
        return Some(time);
    }
    time.checked_sub(jiff::SignedDuration::from_secs(i64::from(utc_offset(status.time_mode)?.0))).ok()
}

/// The receiver's time of a message less the host's, seconds; the message
/// comes after its second, so the receiver reads early by the delay.
fn receiver_less_host(status: &PositionStatus) -> Option<f64> {
    Some(receiver_utc(status)?.duration_since(jiff::Timestamp::now()).as_secs_f64())
}

fn describe(status: &PositionStatus, traim: &TimeRaimStatus) -> String {
    let s = status.receiver_status;
    let mut lines = Vec::new();
    let t = status.date_time;
    let clock = receiver_less_host(status)
        .map_or_else(|| "?".to_owned(), |seconds| format!("{:+.0} ms", seconds * MILLISECONDS_PER_SECOND));
    lines.push(format!(
        "time      {:04}-{:02}-{:02} {:02}:{:02}:{:02} {}; receiver less host at receipt {clock}",
        t.year,
        t.month,
        t.day,
        t.hour,
        t.minute,
        t.second,
        status.time_mode.time_base().shown()
    ));
    lines.push(format!(
        "mode      {}, {}{}{}",
        s.fix().shown(),
        if s.position_lock() { "position lock" } else { "no position lock" },
        if s.autosurvey() { ", auto-survey" } else { "" },
        if s.cold_start() { ", cold start" } else { "" },
    ));
    lines.push(format!(
        "antenna   {}{}",
        s.antenna().shown(),
        if s.insufficient_visible_satellites() { "; insufficient visible satellites" } else { "" }
    ));
    lines.push(format!(
        "sats      {} visible, {} tracked, {} for time, {} for position, DOP {:.1}{}",
        status.visible,
        status.tracked,
        used_for_time(status),
        used_for_position(status),
        f64::from(status.dop.0) * DOP_PER_TENTH,
        if s.narrow_band_tracking() { ", narrow band" } else { "" }
    ));
    let removed = satellites(traim.removed);
    lines.push(format!(
        "traim     {}, {}, accuracy {} ns, sawtooth {} ns, removed {}",
        traim.solution.shown(),
        traim.status.shown(),
        traim.sigma.0,
        traim.sawtooth.0,
        if removed.is_empty() { "none".to_owned() } else { format!("{removed:?}") }
    ));
    lines.push(format!("pulse     {}, on {}", traim.pulse_sync.shown(), traim.pulse.shown()));
    let outside = |in_range: bool| if in_range { "" } else { " (outside the manual's range)" };
    lines.push(format!(
        "clock     bias {} ns, oscillator offset {} Hz{}, temperature {:.1} C{}",
        status.clock_bias.0,
        status.oscillator_offset.0,
        outside(oscillator_offset_in_range(status)),
        f64::from(status.oscillator_temperature.0) / HALF_DEGREES_PER_DEGREE,
        outside(temperature_in_range(status)),
    ));
    lines.push(format!(
        "utc       offset {}",
        utc_offset(status.time_mode)
            .map_or_else(|| "not decoded".to_owned(), |seconds| format!("{} s", seconds.0))
    ));
    lines.join("\n")
}

/// `status`: one `@@Ha` and one `@@Hn`, described.
pub(crate) fn status<P: Port>(receiver: &mut Receiver<P>) -> Result<bool> {
    let (status, traim) = receiver.status_and_traim()?;
    println!("{}", describe(&status, &traim));
    Ok(holding(status.receiver_status) && traim.solution == Coded::Known(RaimSolution::Ok))
}

/// `watch`: a line a second, flagging the hold lost or regained, a Time
/// RAIM alarm and an antenna fault.  Runs `count` seconds, or until stopped.
pub(crate) fn watch<P: Port>(receiver: &mut Receiver<P>, count: Option<u64>) -> Result<bool> {
    let mut last_holding = None;
    let mut seen = 0;
    let mut ok = true;
    while count.is_none_or(|n| seen < n) {
        let (status, traim) = receiver.status_and_traim()?;
        let s = status.receiver_status;
        let held = holding(s);
        let t = status.date_time;
        let mut flags = Vec::new();
        if last_holding.is_some_and(|was| was != held) {
            flags.push(if held { "HOLD REGAINED" } else { "HOLD LOST" });
        }
        if traim.solution == Coded::Known(RaimSolution::Alarm) {
            flags.push("TRAIM ALARM");
        }
        if s.antenna() != AntennaSense::Ok {
            flags.push("ANTENNA");
        }
        ok &= held && flags.is_empty();
        last_holding = Some(held);
        println!(
            "{:02}:{:02}:{:02} {} lock {} sats {}/{} time {} traim {} acc {} ns saw {:+} ns{}",
            t.hour,
            t.minute,
            t.second,
            s.fix().shown(),
            u8::from(s.position_lock()),
            status.tracked,
            status.visible,
            used_for_time(&status),
            traim.solution.shown(),
            traim.sigma.0,
            traim.sawtooth.0,
            flags.iter().fold(String::new(), |line, flag| line + " " + flag)
        );
        seen += 1;
    }
    Ok(ok)
}

/// The antenna and its position, converted, or why not.
pub(crate) fn sited(antenna: Option<&Antenna>) -> Result<Option<Sited<'_>>> {
    antenna
        .map(|a| {
            let position =
                a.geodetic().to_position().with_context(|| format!("antenna {}'s position", a.name))?;
            Ok(Sited { antenna: &a.name, position })
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use gps_types::units::{Centimeters, HundredNanoseconds, MilliArcSeconds, Nanoseconds};
    use motorola_oncore::framing::MessageId;
    use motorola_oncore::m12::constellation::ConstellationMode;
    use motorola_oncore::m12::message::{
        GB_COMBINED_TIME, GC_PULSE_CONTROL, GD_POSITION_CONTROL, GE_TIME_RAIM_SELECT, GF_TIME_RAIM_ALARM,
        HA_POSITION_STATUS, HN_TIME_RAIM, SC_SET_CONSTELLATION, SM_SAVE_CONFIGURATION,
    };
    use motorola_oncore::m12::setting::{CableDelay, PositionControl, PulseOffset, Setting, TimeRaimAlarm};
    use motorola_oncore::m12::status::{PositionStatus, TimeModeStatus};
    use motorola_oncore::message::{
        AG_MASK_ANGLE, AQ_ATMOSPHERIC_CORRECTION, AS_HOLD_POSITION, AW_TIME_MODE, AY_PULSE_OFFSET,
        AZ_CABLE_DELAY, CF_SET_TO_DEFAULTS,
    };

    use super::{
        Antenna, Duration, InternalDelay, Position, Receiver, Settings, SettingsTable, Sited, Wanted, check,
        dump, position_set, position_show, receiver_utc, save, set, status, survey, watch,
    };
    use crate::events::Events;
    use crate::m12::tests::{GPS_LESS_UTC_S, GPS_PARAMETERS, HELD_STATUS, ha_data};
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
    const UNDEFINED_ALARM_LIMIT: u16 = 29_685;
    /// A `@@Gf` other than [`wanted`]'s, in range.
    const OTHER_ALARM_LIMIT: HundredNanoseconds = HundredNanoseconds(7);
    /// A `@@Ay` other than [`wanted`]'s.
    const OTHER_PULSE_OFFSET: Nanoseconds<u32> = Nanoseconds(0);
    /// A `@@Az` other than [`wanted`]'s.
    const OTHER_CABLE_DELAY: Nanoseconds<u32> = Nanoseconds(0);

    /// A setting's data, as the receiver answers with it.
    fn data<S: Setting>(setting: &S) -> Vec<u8> {
        setting.to_data().as_ref().to_vec()
    }

    fn other_pulse_offset() -> Vec<u8> {
        data(&PulseOffset::new(OTHER_PULSE_OFFSET).expect("in range"))
    }

    fn settings() -> Settings {
        let text = r#"
            pulse_offset_ns = 999999000
            measurement_cable_delay_ns = 5
            time_mode = "utc"
            mask_angle_deg = 5
            atmospheric_correction = "both"
            pulse_control = "continuous"
            traim = "on"
            traim_alarm_limit_ns = 500
            constellations = ["gps"]
        "#;
        toml::from_str::<Settings>(text).expect("parses")
    }

    /// [`antenna`]'s name.
    const ANTENNA_NAME: &str = "roof";
    /// [`antenna`]'s cable delay.
    const ANTENNA_CABLE: Nanoseconds<u32> = Nanoseconds(60);

    /// Cabled with [`ANTENNA_CABLE`]; its position is never read here.
    fn antenna() -> Antenna {
        toml::from_str(&format!(
            "name = \"{ANTENNA_NAME}\"\nlatitude_deg = 0.0\nlongitude_deg = 0.0\nellipsoid_height_m = 0.0\ncable_delay_ns = {}",
            ANTENNA_CABLE.0
        ))
        .expect("parses")
    }

    /// At [`antenna`].
    fn at(position: Position) -> Option<Sited<'static>> {
        Some(Sited { antenna: ANTENNA_NAME, position })
    }

    fn wanted() -> Wanted {
        settings().wanted(internal(), Some(ANTENNA_CABLE)).expect("valid")
    }

    fn values(w: &Wanted) -> HashMap<MessageId, Vec<u8>> {
        HashMap::from([
            (AY_PULSE_OFFSET, data(&w.pulse_offset)),
            (AZ_CABLE_DELAY, data(&w.cable_delays.total())),
            (AW_TIME_MODE, data(&w.time_mode)),
            (AG_MASK_ANGLE, data(&w.mask_angle)),
            (AQ_ATMOSPHERIC_CORRECTION, data(&w.atmospheric_correction)),
            (GC_PULSE_CONTROL, data(&w.pulse_control)),
            (GE_TIME_RAIM_SELECT, data(&w.traim)),
            (GF_TIME_RAIM_ALARM, data(&w.traim_alarm_limit)),
            (GD_POSITION_CONTROL, data(&PositionControl::ThreeDimensional)),
            (AS_HOLD_POSITION, data(&HELD.hold().expect("in range"))),
            (SC_SET_CONSTELLATION, data(&w.constellations.expect("configured"))),
        ])
    }

    /// `@@Sc` 0x13, as one SSR-M8F+ answered: GPS, GLONASS and QZSS.
    fn other_constellations() -> Vec<u8> {
        let mode = ConstellationMode::GPS.union(ConstellationMode::GLONASS).expect("settable");
        data(&mode.union(ConstellationMode::QZSS).expect("settable"))
    }

    fn receiver(values: HashMap<MessageId, Vec<u8>>, holding: bool) -> Receiver<FakePort> {
        logging_receiver(values, holding, Events::none(), None)
    }

    fn logging_receiver(
        values: HashMap<MessageId, Vec<u8>>,
        holding: bool,
        events: Events,
        fault: Option<(MessageId, Fault)>,
    ) -> Receiver<FakePort> {
        let mut port = FakePort::new(values, holding, HELD);
        port.fault = fault;
        Receiver::new(port, events).with_timeout(SHORT)
    }

    fn m12(values: HashMap<MessageId, Vec<u8>>, holding: bool) -> Receiver<FakePort> {
        Receiver::new(FakePort::m12(values, holding, HELD), Events::none()).with_timeout(SHORT)
    }

    #[test]
    fn an_m12_is_polled_and_not_saved() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY_PULSE_OFFSET, other_pulse_offset());
        let mut r = m12(v, true);
        assert!(set(&mut r, &w, None, true, false).expect("runs"));
        assert_eq!(r.port().commands, [AY_PULSE_OFFSET]);
        assert!(check(&mut r, &w, at(HELD)).expect("runs"));
        assert!(status(&mut r).expect("runs"));
        assert!(watch(&mut r, Some(2)).expect("runs"));
        assert!(!save(&mut r).expect("runs"));
        assert_eq!(r.port().commands, [AY_PULSE_OFFSET]);
    }

    #[test]
    fn reset_sets_defaults_the_date_the_streams_then_what_differs() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY_PULSE_OFFSET, other_pulse_offset());
        let mut r = m12(v.clone(), true);
        assert!(set(&mut r, &w, None, false, true).expect("runs"));
        assert!(r.port().commands.is_empty());
        assert!(set(&mut r, &w, None, true, true).expect("runs"));
        assert_eq!(r.port().commands, [CF_SET_TO_DEFAULTS, GB_COMBINED_TIME, AY_PULSE_OFFSET]);
        let mut ssr = receiver(v, true);
        assert!(set(&mut ssr, &w, None, false, true).expect("runs"));
        assert!(ssr.port().commands.is_empty());
        assert!(set(&mut ssr, &w, None, true, true).expect("runs"));
        assert_eq!(
            ssr.port().commands,
            [
                CF_SET_TO_DEFAULTS,
                GB_COMBINED_TIME,
                HA_POSITION_STATUS,
                HN_TIME_RAIM,
                AY_PULSE_OFFSET,
                SM_SAVE_CONFIGURATION
            ]
        );
        assert!(ssr.port().saved);
        assert!(status(&mut ssr).is_ok(), "streams again");
    }

    #[test]
    fn an_m12_holds_its_as_rounded_and_reads_it_back() {
        let w = wanted();
        assert!(check(&mut m12(values(&w), true), &w, at(HELD)).expect("runs"));
        let elsewhere = Position { height: Centimeters(0), ..HELD };
        assert!(!check(&mut m12(values(&w), true), &w, at(elsewhere)).expect("runs"));
        assert!(!check(&mut m12(values(&w), false), &w, at(HELD)).expect("runs"));
        assert!(position_show(&mut m12(values(&w), true), at(HELD)).is_ok());
        let target = Position { height: Centimeters(HELD.height.0 + 1), ..HELD };
        let mut r = m12(values(&w), false);
        assert!(position_set(&mut r, target, true).expect("runs"));
        assert!(check(&mut r, &w, at(target)).expect("runs"));
    }

    #[test]
    fn an_m12_holds_without_saving() {
        let target =
            Position { latitude: MilliArcSeconds(1), longitude: MilliArcSeconds(2), height: Centimeters(3) };
        let mut r = m12(values(&wanted()), false);
        assert!(position_set(&mut r, target, true).expect("runs"));
        assert_eq!(r.port().commands, [GD_POSITION_CONTROL, AS_HOLD_POSITION, GD_POSITION_CONTROL]);
        assert!(r.port().holding);
    }

    #[test]
    fn check_passes_when_all_match_and_holding() {
        let w = wanted();
        assert!(check(&mut receiver(values(&w), true), &w, at(HELD)).expect("runs"));
    }

    #[test]
    fn check_fails_on_a_difference_on_no_hold_or_another_position() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AZ_CABLE_DELAY, data(&CableDelay::new(OTHER_CABLE_DELAY).expect("in range")));
        assert!(!check(&mut receiver(v, true), &w, None).expect("runs"));
        assert!(!check(&mut receiver(values(&w), false), &w, None).expect("runs"));
        let elsewhere = Position { height: Centimeters(0), ..HELD };
        assert!(!check(&mut receiver(values(&w), true), &w, at(elsewhere)).expect("runs"));
    }

    #[test]
    fn set_without_yes_changes_nothing() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY_PULSE_OFFSET, other_pulse_offset());
        let mut r = receiver(v, true);
        assert!(set(&mut r, &w, None, false, false).expect("runs"));
        assert!(r.port().commands.is_empty());
    }

    #[test]
    fn set_sends_only_what_differs_then_saves() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY_PULSE_OFFSET, other_pulse_offset());
        v.insert(GF_TIME_RAIM_ALARM, data(&TimeRaimAlarm::new(OTHER_ALARM_LIMIT).expect("in range")));
        let mut r = receiver(v, true);
        assert!(set(&mut r, &w, None, true, false).expect("runs"));
        assert_eq!(r.port().commands, [AY_PULSE_OFFSET, GF_TIME_RAIM_ALARM, SM_SAVE_CONFIGURATION]);
        assert!(r.port().saved);
    }

    #[test]
    fn set_overwrites_a_value_the_guide_does_not_define() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(GF_TIME_RAIM_ALARM, UNDEFINED_ALARM_LIMIT.to_be_bytes().to_vec());
        let mut r = receiver(v.clone(), true);
        assert!(!check(&mut r, &w, None).expect("runs"));
        assert!(r.port().commands.is_empty());
        assert!(set(&mut r, &w, None, true, false).expect("runs"));
        assert_eq!(r.port().commands, [GF_TIME_RAIM_ALARM, SM_SAVE_CONFIGURATION]);
        assert!(check(&mut r, &w, None).expect("runs"));
    }

    #[test]
    fn set_with_nothing_to_set_does_not_save() {
        let w = wanted();
        let mut r = receiver(values(&w), true);
        assert!(set(&mut r, &w, None, true, false).expect("runs"));
        assert!(r.port().commands.is_empty());
    }

    #[test]
    fn a_command_without_an_answer_is_logged() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(AY_PULSE_OFFSET, other_pulse_offset());
        let dir = std::env::temp_dir().join(format!("cnsclockii-commands-{}", std::process::id()));
        let path = dir.join("events.log");
        let mut r =
            logging_receiver(v, true, Events::to_file(path.clone()), Some((AY_PULSE_OFFSET, Fault::Silent)));
        assert!(set(&mut r, &w, None, true, false).is_err());
        let text = std::fs::read_to_string(&path).expect("reads");
        assert!(text.contains("@@Ay") && text.contains("FAILED"), "{text}");
        std::fs::remove_dir_all(dir).expect("cleans up");
    }

    #[test]
    fn set_holds_at_the_antenna_unless_it_holds_there() {
        let w = wanted();
        let mut there = receiver(values(&w), true);
        assert!(set(&mut there, &w, at(HELD), true, false).expect("runs"));
        assert!(there.port().commands.is_empty());
        let target =
            Position { latitude: MilliArcSeconds(1), longitude: MilliArcSeconds(2), height: Centimeters(3) };
        let mut shown = receiver(values(&w), true);
        assert!(set(&mut shown, &w, at(target), false, false).expect("runs"));
        assert!(shown.port().commands.is_empty());
        let mut r = receiver(values(&w), true);
        assert!(set(&mut r, &w, at(target), true, false).expect("runs"));
        assert_eq!(
            r.port().commands,
            [GD_POSITION_CONTROL, AS_HOLD_POSITION, GD_POSITION_CONTROL, SM_SAVE_CONFIGURATION]
        );
        assert_eq!(r.port().held, target);
        let mut not_holding = receiver(values(&w), false);
        assert!(set(&mut not_holding, &w, at(HELD), true, false).expect("runs"));
        assert!(not_holding.port().holding);
    }

    #[test]
    fn position_set_holds_there_and_saves() {
        let w = wanted();
        let target =
            Position { latitude: MilliArcSeconds(1), longitude: MilliArcSeconds(2), height: Centimeters(3) };
        let mut r = receiver(values(&w), false);
        assert!(position_set(&mut r, target, true).expect("runs"));
        assert_eq!(
            r.port().commands,
            [GD_POSITION_CONTROL, AS_HOLD_POSITION, GD_POSITION_CONTROL, SM_SAVE_CONFIGURATION]
        );
        assert_eq!(r.port().held, target);
        assert!(r.port().holding);
    }

    /// `@@As` refused: hold is sent again, at the old position, unsaved.
    #[test]
    fn position_set_failing_leaves_it_holding() {
        let target = Position { height: Centimeters(0), ..HELD };
        let mut r = logging_receiver(
            values(&wanted()),
            true,
            Events::none(),
            Some((AS_HOLD_POSITION, Fault::Refuse)),
        );
        assert!(position_set(&mut r, target, true).is_err());
        assert_eq!(r.port().commands, [GD_POSITION_CONTROL, AS_HOLD_POSITION, GD_POSITION_CONTROL]);
        assert!(r.port().holding);
        assert_eq!(r.port().held, HELD);
        assert!(!r.port().saved);
    }

    #[test]
    fn survey_starts_and_shows_in_the_status() {
        let mut r = receiver(values(&wanted()), true);
        assert!(survey(&mut r, true, false).expect("runs"));
        assert_eq!(r.port().commands, [GD_POSITION_CONTROL]);
        assert!(r.port().surveying);
    }

    #[test]
    fn gps_time_is_converted_to_utc() {
        let utc = PositionStatus::decode_data(&ha_data(HELD_STATUS, HELD)).expect("decodes");
        let mut gps = utc;
        gps.time_mode = TimeModeStatus(GPS_PARAMETERS);
        let offset = jiff::SignedDuration::from_secs(i64::from(GPS_LESS_UTC_S));
        assert_eq!(receiver_utc(&gps), receiver_utc(&utc).map(|time| time - offset));
    }

    /// No satellites: hold is set and saved, but not yet held.
    #[test]
    fn position_set_with_no_satellites_sets_hold_and_says_so() {
        let w = wanted();
        let target = Position { height: Centimeters(0), ..HELD };
        let mut port = FakePort::new(values(&w), false, HELD);
        port.sky = false;
        let mut r = Receiver::new(port, Events::none()).with_timeout(SHORT);
        assert!(!position_set(&mut r, target, true).expect("runs"));
        assert_eq!(
            r.port().commands,
            [GD_POSITION_CONTROL, AS_HOLD_POSITION, GD_POSITION_CONTROL, SM_SAVE_CONFIGURATION]
        );
        assert!(r.port().holding);
        assert_eq!(r.port().held, target);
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
        let text =
            dump(&mut receiver(values(&w), true), internal(), &settings(), Some(&antenna())).expect("runs");
        let table = toml::from_str::<SettingsTable>(&text).expect("parses");
        assert_eq!(table.settings.wanted(internal(), Some(ANTENNA_CABLE)).expect("valid"), w);
        assert!(text.contains(&format!("cable_delay_ns = {}", ANTENNA_CABLE.0)));
    }

    #[test]
    fn constellations_are_set_on_an_ssr_m8_only() {
        let w = wanted();
        let mut v = values(&w);
        v.insert(SC_SET_CONSTELLATION, other_constellations());
        let mut ssr = receiver(v.clone(), true);
        assert!(!check(&mut ssr, &w, at(HELD)).expect("runs"));
        assert!(set(&mut ssr, &w, None, true, false).expect("runs"));
        assert_eq!(ssr.port().commands, [SC_SET_CONSTELLATION, SM_SAVE_CONFIGURATION]);
        assert!(check(&mut ssr, &w, at(HELD)).expect("runs"));
        let mut r = m12(v, true);
        assert!(check(&mut r, &w, at(HELD)).expect("runs"));
        assert!(set(&mut r, &w, None, true, false).expect("runs"));
        assert!(r.port().commands.is_empty());
        let text = dump(&mut r, internal(), &settings(), Some(&antenna())).expect("runs");
        assert!(!text.contains("constellations"));
    }

    #[test]
    fn status_and_watch_run() {
        let mut r = receiver(values(&wanted()), true);
        assert!(status(&mut r).expect("runs"));
        assert!(watch(&mut r, Some(2)).expect("runs"));
    }
}
