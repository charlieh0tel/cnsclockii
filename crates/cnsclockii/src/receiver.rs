//! The receiver on its serial port: queries and commands, each answered by
//! a message with the same ID, and the messages it streams or is polled for.

use std::io;
use std::num::NonZeroU8;
use std::time::{Duration, Instant};

use gps_types::codec::NoRoom;
use gps_types::units::Seconds;
use motorola_oncore::framing::{Deframer, MessageId};
use motorola_oncore::m12::DecodeError;
use motorola_oncore::m12::defaults::SetToDefaults;
use motorola_oncore::m12::message::{
    HA_POSITION_STATUS, HN_TIME_RAIM, HR_INVERSE_DIFFERENTIAL, M12_MAX_RESPONSE, OutputRate,
    SM_SAVE_CONFIGURATION, WO_UNDOCUMENTED, response_length,
};
use motorola_oncore::m12::receiver_id::{self, ReceiverId};
use motorola_oncore::m12::save::{SaveRequest, SaveResult};
use motorola_oncore::m12::setting::Setting;
use motorola_oncore::m12::status::{self, PositionStatus};
use motorola_oncore::m12::time_raim::{self, TimeRaimStatus};
use motorola_oncore::message::{BB_VISIBLE_SATELLITES, CF_SET_TO_DEFAULTS, CJ_RECEIVER_ID};
use thiserror::Error;

use crate::m12::{Described, frame, id_lines};
use gps_tools_common::events::Events;

/// How long an answer, or a streamed message, may take.
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
const READ_SIZE: usize = 256;
/// `@@Ha` and `@@Hn` once a second, as streamed: each is new once a second.
const POLL_EVERY: Duration = Duration::from_secs(1);
/// How long a change of mode may take to show in `@@Ha`.
const MODE_TIMEOUT: Duration = Duration::from_secs(30);
/// `@@Ha`'s and `@@Hn`'s rate 1: once a second (M12+ guide, pp. 157, 167).
const EVERY_SECOND: OutputRate = OutputRate::Every(Seconds(NonZeroU8::MIN));
/// What a CNS Clock II streams that gps-wire frames for its length alone:
/// not read, and not streamed again after `@@Cf`.
const NOT_READ: [MessageId; 3] = [BB_VISIBLE_SATELLITES, HR_INVERSE_DIFFERENTIAL, WO_UNDOCUMENTED];
/// In `@@Cj`'s model line, the receivers with `@@Sm` (CNS manual, p. 73).
const SSR_M8_MODEL: &str = "SSR-M8";

/// A message `set --reset` streams again after `@@Cf`; on an M12+ it is
/// polled instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stream {
    /// `@@Ha`.
    Status,
    /// `@@Hn`.
    TimeRaim,
}

impl Stream {
    const ALL: [Self; 2] = [Self::Status, Self::TimeRaim];

    pub(crate) fn id(self) -> MessageId {
        match self {
            Self::Status => HA_POSITION_STATUS,
            Self::TimeRaim => HN_TIME_RAIM,
        }
    }

    pub(crate) fn of(id: MessageId) -> Option<Self> {
        Self::ALL.into_iter().find(|stream| stream.id() == id)
    }

    /// The command that asks for it at `rate`.  Rate 0, [`OutputRate::Once`],
    /// is output once, and from then on only when asked (M12+ guide, pp.
    /// 157, 167; p. 32, table 3.7): never sent to an SSR-M8, whose stream
    /// the CNS clock may use.
    fn encode(self, rate: OutputRate, out: &mut [u8]) -> Result<usize, NoRoom> {
        match self {
            Self::Status => status::encode_request(rate, out),
            Self::TimeRaim => time_raim::encode_request(rate, out),
        }
    }
}

/// What the receiver does, by its `@@Cj`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An SSR-M8: in the CNS clock it streams `@@Ha` and `@@Hn`, and saves
    /// its settings with `@@Sm`.
    SsrM8,
    /// Any other, such as the M12+: its messages are polled, and it has no
    /// `@@Sm`; settings last while it has backup power (M12+ guide, p. 13).
    Other,
}

impl Kind {
    /// By `@@Cj`'s model line.
    fn of(identity: &ReceiverId<'_>) -> Self {
        if identity.model.is_some_and(|model| model.contains(SSR_M8_MODEL)) {
            Self::SsrM8
        } else {
            Self::Other
        }
    }
}

/// The receiver's serial port.
pub(crate) trait Port {
    /// Bytes read, 0 if none came within the port's own timeout.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize>;

    fn write_all(&mut self, data: &[u8]) -> io::Result<()>;

    /// Drops what was received but not read, so the next answer is fresh.
    fn discard_input(&mut self) -> io::Result<()>;
}

impl Port for Box<dyn serialport::SerialPort> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match io::Read::read(self, buffer) {
            Err(error) if error.kind() == io::ErrorKind::TimedOut => Ok(0),
            other => other,
        }
    }

    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        io::Write::write_all(self, data)
    }

    fn discard_input(&mut self) -> io::Result<()> {
        self.clear(serialport::ClearBuffer::Input).map_err(io::Error::other)
    }
}

#[derive(Debug, Error)]
pub(crate) enum ReceiverError {
    #[error("serial port: {0}")]
    Io(#[from] io::Error),
    #[error("no {id} within {within:?}")]
    NoAnswer { id: MessageId, within: Duration },
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("events log: {0}")]
    Events(io::Error),
}

/// The receiver, with every command that changes it written to the events
/// log.
pub(crate) struct Receiver<P> {
    port: P,
    deframer: Deframer<M12_MAX_RESPONSE>,
    events: Events,
    timeout: Duration,
    mode_timeout: Duration,
    /// From `@@Cj`, once asked.
    kind: Option<Kind>,
    last_poll: Option<Instant>,
    poll_every: Duration,
}

impl<P: Port> Receiver<P> {
    pub(crate) fn new(port: P, events: Events) -> Self {
        Self {
            port,
            deframer: Deframer::new(response_length),
            events,
            timeout: ANSWER_TIMEOUT,
            mode_timeout: MODE_TIMEOUT,
            kind: None,
            last_poll: None,
            poll_every: POLL_EVERY,
        }
    }

    /// A shorter timeout, for answers and for a change of mode, and
    /// polls as fast as answered.
    #[cfg(test)]
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self.mode_timeout = timeout;
        self.poll_every = Duration::ZERO;
        self
    }

    /// How long [`Self::status`] may take to show a change of mode.
    pub(crate) fn mode_timeout(&self) -> Duration {
        self.mode_timeout
    }

    #[cfg(test)]
    pub(crate) fn port(&self) -> &P {
        &self.port
    }

    /// The data of the next whole message `id`, waiting up to `within`.
    pub(crate) fn next(&mut self, id: MessageId, within: Duration) -> Result<Vec<u8>, ReceiverError> {
        let [data] = self.next_each([id], within)?;
        Ok(data)
    }

    /// The data of the next whole message of each of `ids`, in any order,
    /// waiting up to `within` for all of them.
    fn next_each<const N: usize>(
        &mut self,
        ids: [MessageId; N],
        within: Duration,
    ) -> Result<[Vec<u8>; N], ReceiverError> {
        let deadline = Instant::now() + within;
        let mut found: [Option<Vec<u8>>; N] = std::array::from_fn(|_| None);
        let mut buffer = [0; READ_SIZE];
        while Instant::now() < deadline {
            let count = self.port.read(&mut buffer)?;
            let mut chunk = &buffer[..count];
            while !chunk.is_empty() {
                let (taken, frame) = self.deframer.feed(chunk);
                chunk = &chunk[taken..];
                if let Some(Ok(frame)) = frame
                    && let Some(slot) = ids.iter().position(|&id| id == frame.id())
                {
                    found[slot] = Some(frame.data().to_vec());
                }
            }
            if found.iter().all(Option::is_some) {
                return Ok(found.map(Option::unwrap_or_default));
            }
        }
        let missing = ids.iter().zip(&found).find(|(_, data)| data.is_none()).map_or(ids[0], |(&id, _)| id);
        Err(ReceiverError::NoAnswer { id: missing, within })
    }

    /// Sends the command `encode` writes and returns the data of the next
    /// `id`, its answer.
    fn transact(
        &mut self,
        id: MessageId,
        encode: impl FnOnce(&mut [u8]) -> Result<usize, NoRoom>,
    ) -> Result<Vec<u8>, ReceiverError> {
        let command = frame(encode).map_err(io::Error::other)?;
        self.port.discard_input()?;
        self.deframer.reset();
        self.port.write_all(&command)?;
        self.next(id, self.timeout)
    }

    pub(crate) fn query<S: Setting>(&mut self) -> Result<S, ReceiverError> {
        let answer = self.transact(S::ID, S::encode_query)?;
        Ok(S::decode_data(&answer)?)
    }

    /// Sends `value` and returns the receiver's answer.  Logged whatever
    /// comes of it: a command may change the receiver without an answer.
    pub(crate) fn set<S: Described>(&mut self, value: &S) -> Result<S, ReceiverError> {
        let answer =
            self.transact(S::ID, |out| value.encode(out)).and_then(|data| Ok(S::decode_data(&data)?));
        self.record(&format!("{} {} ({})", S::ID, S::MEANING, value.shown()), &answer, |answer| {
            format!("answered {}", answer.shown())
        })?;
        answer
    }

    /// `@@Sm` 1: every setting to nonvolatile memory.  True if saved, false
    /// if answered no change.
    pub(crate) fn save(&mut self) -> Result<bool, ReceiverError> {
        let saved = self
            .transact(SM_SAVE_CONFIGURATION, |out| SaveRequest::All.encode(out))
            .and_then(|answer| Ok(SaveResult::decode_data(&answer)? == SaveResult::Saved));
        self.record(&format!("{SM_SAVE_CONFIGURATION} save all"), &saved, |&saved| {
            if saved { "saved" } else { "NOT saved" }.to_owned()
        })?;
        saved
    }

    /// Logs `command` with what came of it.
    fn record<T>(
        &self,
        command: &str,
        result: &Result<T, ReceiverError>,
        describe: impl Fn(&T) -> String,
    ) -> Result<(), ReceiverError> {
        let outcome = match result {
            Ok(value) => describe(value),
            Err(error) => format!("FAILED: {error}"),
        };
        self.events.record(&format!("{command}; {outcome}")).map_err(ReceiverError::Events)
    }

    /// `@@Cf`: every setting to its default, and the almanac, ephemeris,
    /// time and date cleared; every message then polled (M12+ guide, p. 124).
    pub(crate) fn reset(&mut self) -> Result<(), ReceiverError> {
        let answer = self
            .transact(CF_SET_TO_DEFAULTS, |out| SetToDefaults.encode(out))
            .and_then(|data| Ok(SetToDefaults::decode_data(&data)?));
        self.last_poll = None;
        self.record(&format!("{CF_SET_TO_DEFAULTS} set to defaults"), &answer, |_| "done".to_owned())?;
        answer.map(drop)
    }

    /// The messages it streams unasked, each once, as first seen within
    /// an answer's timeout; those not read left out.
    pub(crate) fn streaming(&mut self) -> Result<Vec<MessageId>, ReceiverError> {
        self.port.discard_input()?;
        self.deframer.reset();
        let deadline = Instant::now() + self.timeout;
        let mut seen = Vec::new();
        let mut buffer = [0; READ_SIZE];
        while Instant::now() < deadline {
            let count = self.port.read(&mut buffer)?;
            let mut chunk = &buffer[..count];
            while !chunk.is_empty() {
                let (taken, frame) = self.deframer.feed(chunk);
                chunk = &chunk[taken..];
                if let Some(Ok(frame)) = frame
                    && !seen.contains(&frame.id())
                    && !NOT_READ.contains(&frame.id())
                {
                    seen.push(frame.id());
                }
            }
        }
        Ok(seen)
    }

    /// `stream` streamed once a second again.
    pub(crate) fn stream(&mut self, stream: Stream) -> Result<(), ReceiverError> {
        let id = stream.id();
        let answer = self.transact(id, |out| stream.encode(EVERY_SECOND, out));
        self.record(&format!("{id} once a second"), &answer, |_| "streaming".to_owned())?;
        answer.map(drop)
    }

    /// The next second's `@@Ha`, streamed or polled.
    pub(crate) fn status(&mut self) -> Result<PositionStatus, ReceiverError> {
        let ha = match self.kind()? {
            Kind::SsrM8 => self.next(HA_POSITION_STATUS, self.timeout)?,
            Kind::Other => self.poll_status()?,
        };
        Ok(PositionStatus::decode_data(&ha)?)
    }

    /// The next `@@Ha` and `@@Hn`, streamed or polled; not necessarily the
    /// same second's, as `@@Hn` carries no time.
    pub(crate) fn status_and_traim(&mut self) -> Result<(PositionStatus, TimeRaimStatus), ReceiverError> {
        let [ha, hn] = match self.kind()? {
            Kind::SsrM8 => self.next_each([HA_POSITION_STATUS, HN_TIME_RAIM], self.timeout)?,
            Kind::Other => [self.poll_status()?, self.poll(Stream::TimeRaim)?],
        };
        Ok((PositionStatus::decode_data(&ha)?, TimeRaimStatus::decode_data(&hn)?))
    }

    /// `@@Ha` polled, no sooner than a second after the last.
    fn poll_status(&mut self) -> Result<Vec<u8>, ReceiverError> {
        if let Some(last) = self.last_poll {
            std::thread::sleep((last + self.poll_every).saturating_duration_since(Instant::now()));
        }
        self.last_poll = Some(Instant::now());
        self.poll(Stream::Status)
    }

    /// `stream` polled: output once.
    fn poll(&mut self, stream: Stream) -> Result<Vec<u8>, ReceiverError> {
        self.transact(stream.id(), |out| stream.encode(OutputRate::Once, out))
    }

    /// `@@Cj`'s data.
    fn receiver_id(&mut self) -> Result<Vec<u8>, ReceiverError> {
        let data = self.transact(CJ_RECEIVER_ID, receiver_id::encode_query)?;
        ReceiverId::decode_data(&data)?;
        Ok(data)
    }

    /// `@@Cj`'s text, a line each.
    pub(crate) fn identity(&mut self) -> Result<String, ReceiverError> {
        Ok(id_lines(&self.receiver_id()?))
    }

    pub(crate) fn kind(&mut self) -> Result<Kind, ReceiverError> {
        if let Some(kind) = self.kind {
            return Ok(kind);
        }
        let data = self.receiver_id()?;
        let kind = Kind::of(&ReceiverId::decode_data(&data)?);
        self.kind = Some(kind);
        Ok(kind)
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted receiver: answers queries from its settings, applies
    //! commands, and, as an SSR-M8, saves and streams `@@Ha` and `@@Hn`,
    //! with `@@Wo` unasked; as an M12+, answers polls for them and ignores
    //! `@@Sm`.

    use std::collections::HashMap;

    use gps_types::units::Centimeters;
    use motorola_oncore::framing::{Deframer, MessageId, OVERHEAD, encode};
    use motorola_oncore::m12::constellation::ConstellationMode;
    use motorola_oncore::m12::message::{
        GD_POSITION_CONTROL, M12_MAX_COMMAND, OutputRate, SC_SET_CONSTELLATION, SM_SAVE_CONFIGURATION,
        WO_UNDOCUMENTED, command_length, response_length,
    };
    use motorola_oncore::m12::save::SaveRequest;
    use motorola_oncore::m12::setting::{HoldPosition, PositionControl, QUERY, Setting};
    use motorola_oncore::message::{AS_HOLD_POSITION, CF_SET_TO_DEFAULTS, CJ_RECEIVER_ID};

    use super::{EVERY_SECOND, Port, Stream, io};
    use crate::m12::tests::{ha_data_tracking, hn_data};
    use crate::m12::{Position, frame};

    const HELD: u16 = 0x8020;
    /// A 3-D fix in auto-survey.
    const SURVEYING: u16 = 0xE010;
    /// An M12+ in hold: mode 100, no position lock.
    const M12_HELD: u16 = 0x8400;

    const NAVIGATING: u16 = 0xE080;
    /// Acquiring satellites (mode 011), what a receiver shows with none
    /// tracked, in hold or not.
    const ACQUIRING: u16 = 0x6000;
    /// [`ha_data_tracking`]'s satellites in view of an open sky.
    const TRACKED: u8 = 10;
    const USED: u8 = 9;
    const SSR_M8_IDENTITY: &str = "COPYRIGHT 2021\r\nMODEL #    SSR-M8F+ X\r\n";
    const M12_IDENTITY: &str = "COPYRIGHT 1991-2004 MOTOROLA INC.\r\nMODEL #    P273T12T17\r\n";
    /// What pads `@@Cj`'s text to its length.
    const PAD: u8 = b' ';

    /// The length of the data of `id`, as the receiver sends it.
    fn data_length(id: MessageId) -> usize {
        response_length(id).expect("a known message") - OVERHEAD
    }

    /// `@@Cj`'s data: `text`, padded.
    pub(crate) fn identity_data(text: &str) -> Vec<u8> {
        let mut data = text.as_bytes().to_vec();
        data.resize(data_length(CJ_RECEIVER_ID), PAD);
        data
    }

    fn request(stream: Stream, rate: OutputRate) -> Vec<u8> {
        frame(|out| stream.encode(rate, out)).expect("fits")
    }

    /// How the fake fails one message's commands.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Fault {
        /// No answer, though the command was received.
        Silent,
        /// Answered with the old value, not applied.
        Refuse,
    }

    pub(crate) struct FakePort {
        pub(crate) values: HashMap<MessageId, Vec<u8>>,
        pub(crate) holding: bool,
        pub(crate) surveying: bool,
        pub(crate) held: Position,
        pub(crate) commands: Vec<MessageId>,
        pub(crate) saved: bool,
        pub(crate) fault: Option<(MessageId, Fault)>,
        /// Satellites in view; without, it tracks none.
        pub(crate) sky: bool,
        /// An M12+: polled, no `@@Sm`.
        polled: bool,
        /// Streaming `@@Ha` and `@@Hn`: an SSR-M8's, until `@@Cf`.
        streams: bool,
        pending: Vec<u8>,
    }

    impl FakePort {
        /// An SSR-M8.
        pub(crate) fn new(values: HashMap<MessageId, Vec<u8>>, holding: bool, held: Position) -> Self {
            Self {
                values,
                holding,
                surveying: false,
                held,
                commands: Vec::new(),
                saved: false,
                fault: None,
                sky: true,
                polled: false,
                streams: true,
                pending: Vec::new(),
            }
        }

        pub(crate) fn m12(values: HashMap<MessageId, Vec<u8>>, holding: bool, held: Position) -> Self {
            Self { polled: true, streams: false, ..Self::new(values, holding, held) }
        }

        fn push_status(&mut self) {
            let status = match (self.holding, self.polled) {
                _ if !self.sky => ACQUIRING,
                _ if self.surveying => SURVEYING,
                (true, true) => M12_HELD,
                (true, false) => HELD,
                (false, _) => NAVIGATING,
            };
            let held = self.held;
            let (tracked, used) = if self.sky { (TRACKED, USED) } else { (0, 0) };
            self.push(Stream::Status.id(), &ha_data_tracking(status, held, tracked, used));
        }

        fn push_traim(&mut self) {
            self.push(Stream::TimeRaim.id(), &hn_data());
        }

        fn push(&mut self, id: MessageId, data: &[u8]) {
            let answer = frame(|out| encode(id, data, out)).expect("fits");
            self.pending.extend_from_slice(&answer);
        }
    }

    impl Port for FakePort {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.pending.is_empty() && self.streams {
                self.push(WO_UNDOCUMENTED, &vec![0; data_length(WO_UNDOCUMENTED)]);
                self.push_status();
                self.push_traim();
            }
            let count = buffer.len().min(self.pending.len());
            buffer[..count].copy_from_slice(&self.pending[..count]);
            self.pending.drain(..count);
            Ok(count)
        }

        fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
            let mut deframer = Deframer::<M12_MAX_COMMAND>::new(command_length);
            let (_, event) = deframer.feed(data);
            let command = event.expect("a whole frame").expect("a good frame");
            let id = command.id();
            let body = command.data().to_vec();
            let query = !body.is_empty() && body.iter().all(|&b| b == QUERY)
                || id == AS_HOLD_POSITION && body == HoldPosition::query_data()
                || id == SC_SET_CONSTELLATION && body == ConstellationMode::query_data();
            if !query && self.fault == Some((id, Fault::Silent)) {
                self.commands.push(id);
                return Ok(());
            }
            if !query && self.fault == Some((id, Fault::Refuse)) {
                self.commands.push(id);
                let old = self.values[&id].clone();
                self.push(id, &old);
                return Ok(());
            }
            if id == SM_SAVE_CONFIGURATION {
                self.commands.push(id);
                if !self.polled {
                    self.saved = data == frame(|out| SaveRequest::All.encode(out)).expect("fits");
                    // 1 saved, 0 no change (CNS manual, p. 76).
                    self.push(id, &[u8::from(self.saved)]);
                }
            } else if id == CF_SET_TO_DEFAULTS {
                self.commands.push(id);
                self.streams = false;
                self.holding = false;
                self.push(id, &[]);
            } else if !self.polled && Stream::of(id).is_some_and(|s| data == request(s, EVERY_SECOND)) {
                self.commands.push(id);
                self.streams = true;
            } else if id == CJ_RECEIVER_ID {
                let identity = if self.polled { M12_IDENTITY } else { SSR_M8_IDENTITY };
                self.push(id, &identity_data(identity));
            } else if self.polled && data == request(Stream::Status, OutputRate::Once) {
                self.push_status();
            } else if self.polled && data == request(Stream::TimeRaim, OutputRate::Once) {
                self.push_traim();
            } else if self.polled && query && id == AS_HOLD_POSITION {
                let held = self.held.hold().expect("in range");
                self.push(id, &held.to_data());
            } else {
                if !query {
                    self.commands.push(id);
                    if id == GD_POSITION_CONTROL {
                        let mode = PositionControl::decode_data(&body).expect("good @@Gd");
                        self.holding = mode == PositionControl::PositionHold;
                        self.surveying = mode == PositionControl::AutoSurvey;
                    }
                    if id == AS_HOLD_POSITION {
                        self.held = HoldPosition::decode_data(&body).expect("good @@As").into();
                        if self.polled {
                            // An M12+ answers with the height a centimeter off.
                            let answer =
                                Position { height: Centimeters(self.held.height.0 + 1), ..self.held };
                            self.push(id, &answer.hold().expect("in range").to_data());
                            return Ok(());
                        }
                    }
                    self.values.insert(id, body.clone());
                }
                let answer = self.values[&id].clone();
                self.push(id, &answer);
            }
            Ok(())
        }

        fn discard_input(&mut self) -> io::Result<()> {
            self.pending.clear();
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use gps_types::units::{Centimeters, MilliArcSeconds};
    use motorola_oncore::m12::message::{HA_POSITION_STATUS, HN_TIME_RAIM};
    use motorola_oncore::m12::receiver_id::ReceiverId;

    use super::fake::{FakePort, identity_data};
    use super::{Kind, Receiver};
    use crate::m12::Position;
    use gps_tools_common::events::Events;

    fn kind(text: &str) -> Kind {
        Kind::of(&ReceiverId::decode_data(&identity_data(text)).expect("decodes"))
    }

    #[test]
    fn the_kind_is_the_model_line() {
        let ssr = "COPYRIGHT 2021 Synergy Sys. LLC\r\nMODEL #    SSR-M8F+ X\r\nSERIAL #   1\r\n";
        let m12 = "COPYRIGHT 1991-2004 MOTOROLA INC.\r\nMODEL #    P273T12T17\r\n";
        let named_elsewhere = "SSR-M8 COMPATIBLE\r\nMODEL #    P273T12T17\r\n";
        assert_eq!(kind(ssr), Kind::SsrM8);
        assert_eq!(kind(m12), Kind::Other);
        assert_eq!(kind(named_elsewhere), Kind::Other);
        assert_eq!(kind(""), Kind::Other);
    }

    const SHORT: Duration = Duration::from_millis(200);
    const NOWHERE: Position =
        Position { latitude: MilliArcSeconds(0), longitude: MilliArcSeconds(0), height: Centimeters(0) };

    /// An SSR-M8 streams `@@Wo` among `@@Ha` and `@@Hn`: stepped over,
    /// and not counted as a stream.
    #[test]
    fn an_unasked_message_is_stepped_over() {
        let port = FakePort::new(HashMap::new(), true, NOWHERE);
        let mut receiver = Receiver::new(port, Events::none()).with_timeout(SHORT);
        assert!(receiver.status().is_ok());
        assert_eq!(receiver.streaming().expect("reads"), [HA_POSITION_STATUS, HN_TIME_RAIM]);
    }
}
