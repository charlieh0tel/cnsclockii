//! The receiver on its serial port: queries and commands, each answered by
//! a message with the same ID, and the messages it streams or is polled for.

use std::io;
use std::time::{Duration, Instant};

use smartclock_gps::oncore::{Deframer, Lengths, MessageId, encode};
use thiserror::Error;

use crate::events::Events;
use crate::m12::{
    self, CF, CJ, HA, HN, MAX_FRAME, PositionStatus, SAVE_ALL, SAVED, SM, Setting, TraimStatus,
};
use crate::wire::DecodeError;

/// How long an answer, or a streamed message, may take.
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
const READ_SIZE: usize = 256;
/// `@@Ha` and `@@Hn` once a second, as streamed: each is new once a second.
const POLL_EVERY: Duration = Duration::from_secs(1);
/// `@@Ha`'s and `@@Hn`'s rate 0: output once (M12+ guide, pp. 157, 167),
/// and from then on only when asked (p. 32, table 3.7).  Never sent to an
/// SSR-M8, whose stream the CNS clock may use.
const POLL_ONCE: u8 = 0;
/// The streams `set --reset` restores after `@@Cf`, each with a one-byte
/// rate (M12+ guide, pp. 157, 167).
pub(crate) const RESTORABLE: [MessageId; 2] = [HA, HN];
/// `@@Ha`'s and `@@Hn`'s rate 1: once a second (pp. 157, 167).
const EVERY_SECOND: u8 = 1;
/// In `@@Cj`'s model line, the receivers with `@@Sm` (CNS manual, p. 73).
const SSR_M8_MODEL: &str = "SSR-M8";
const MODEL_LINE: &str = "MODEL";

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
    fn of(identity: &str) -> Self {
        let model = identity.lines().find(|line| line.starts_with(MODEL_LINE)).unwrap_or_default();
        if model.contains(SSR_M8_MODEL) { Self::SsrM8 } else { Self::Other }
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
    deframer: Deframer<MAX_FRAME, Lengths>,
    events: Events,
    timeout: Duration,
    /// From `@@Cj`, once asked.
    kind: Option<Kind>,
    last_poll: Option<Instant>,
    poll_every: Duration,
}

impl<P: Port> Receiver<P> {
    pub(crate) fn new(port: P, events: Events) -> Self {
        Self {
            port,
            deframer: Deframer::new(m12::frame_length),
            events,
            timeout: ANSWER_TIMEOUT,
            kind: None,
            last_poll: None,
            poll_every: POLL_EVERY,
        }
    }

    /// A shorter timeout, and polls as fast as answered.
    #[cfg(test)]
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self.poll_every = Duration::ZERO;
        self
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

    fn transact(&mut self, id: MessageId, data: &[u8]) -> Result<Vec<u8>, ReceiverError> {
        let mut frame = [0; MAX_FRAME];
        let length = encode(id, data, &mut frame).map_err(io::Error::other)?;
        self.port.discard_input()?;
        self.deframer.reset();
        self.port.write_all(&frame[..length])?;
        self.next(id, self.timeout)
    }

    pub(crate) fn query<S: Setting>(&mut self) -> Result<S, ReceiverError> {
        let answer = self.transact(S::ID, &S::query())?;
        Ok(S::decode(&answer)?)
    }

    /// Sends `value` and returns the receiver's answer.  Logged whatever
    /// comes of it: a command may change the receiver without an answer.
    pub(crate) fn set<S: Setting>(&mut self, value: &S) -> Result<S, ReceiverError> {
        let answer = self.transact(S::ID, &value.encode()).and_then(|data| Ok(S::decode(&data)?));
        self.record(&format!("{} {} ({value})", S::ID, S::MEANING), &answer, |answer| {
            format!("answered {answer}")
        })?;
        answer
    }

    /// `@@Sm` 1: every setting to nonvolatile memory.  True if saved.
    pub(crate) fn save(&mut self) -> Result<bool, ReceiverError> {
        let saved = self.transact(SM, &[SAVE_ALL]).map(|answer| answer == [SAVED]);
        self.record(&format!("{SM} save all"), &saved, |&saved| {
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
        let answer = self.transact(CF, &[]);
        self.last_poll = None;
        self.record(&format!("{CF} set to defaults"), &answer, |_| "done".to_owned())?;
        answer.map(drop)
    }

    /// The messages it streams unasked, each once, as first seen within
    /// an answer's timeout.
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
                {
                    seen.push(frame.id());
                }
            }
        }
        Ok(seen)
    }

    /// `id` streamed once a second again.
    pub(crate) fn stream(&mut self, id: MessageId) -> Result<(), ReceiverError> {
        let answer = self.transact(id, &[EVERY_SECOND]);
        self.record(&format!("{id} once a second"), &answer, |_| "streaming".to_owned())?;
        answer.map(drop)
    }

    /// The next second's `@@Ha`, streamed or polled.
    pub(crate) fn status(&mut self) -> Result<PositionStatus, ReceiverError> {
        let ha = match self.kind()? {
            Kind::SsrM8 => self.next(HA, self.timeout)?,
            Kind::Other => self.poll_status()?,
        };
        Ok(PositionStatus::decode(&ha)?)
    }

    /// The next `@@Ha` and `@@Hn`, streamed or polled; not necessarily the
    /// same second's, as `@@Hn` carries no time.
    pub(crate) fn status_and_traim(&mut self) -> Result<(PositionStatus, TraimStatus), ReceiverError> {
        let [ha, hn] = match self.kind()? {
            Kind::SsrM8 => self.next_each([HA, HN], self.timeout)?,
            Kind::Other => [self.poll_status()?, self.transact(HN, &[POLL_ONCE])?],
        };
        Ok((PositionStatus::decode(&ha)?, TraimStatus::decode(&hn)?))
    }

    /// `@@Ha` polled, no sooner than a second after the last.
    fn poll_status(&mut self) -> Result<Vec<u8>, ReceiverError> {
        if let Some(last) = self.last_poll {
            std::thread::sleep((last + self.poll_every).saturating_duration_since(Instant::now()));
        }
        self.last_poll = Some(Instant::now());
        self.transact(HA, &[POLL_ONCE])
    }

    pub(crate) fn identity(&mut self) -> Result<String, ReceiverError> {
        Ok(m12::receiver_id(&self.transact(CJ, &[])?))
    }

    pub(crate) fn kind(&mut self) -> Result<Kind, ReceiverError> {
        if let Some(kind) = self.kind {
            return Ok(kind);
        }
        let kind = Kind::of(&self.identity()?);
        self.kind = Some(kind);
        Ok(kind)
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted receiver: answers queries from its settings, applies
    //! commands, and, as an SSR-M8, saves and streams `@@Ha` and `@@Hn`;
    //! as an M12+, answers polls for them and ignores `@@Sm`.

    use std::collections::HashMap;

    use super::{CF, CJ, HA, HN, MAX_FRAME, MessageId, POLL_ONCE, Port, SAVE_ALL, SM, encode, io};
    use crate::m12::{AS, GD, HoldPosition, Position, PositionControl, QUERY_BYTE, Setting, tests::ha_data};

    const HELD: u16 = 0x8020;
    /// A 3-D fix in auto-survey.
    const SURVEYING: u16 = 0xE010;
    /// An M12+ in hold: mode 100, no position lock.
    const M12_HELD: u16 = 0x8400;

    const NAVIGATING: u16 = 0xE080;
    const SSR_M8_IDENTITY: &str = "COPYRIGHT 2021\r\nMODEL #    SSR-M8F+ X\r\n";
    const M12_IDENTITY: &str = "COPYRIGHT 1991-2004 MOTOROLA INC.\r\nMODEL #    P273T12T17\r\n";
    /// `@@Cj`'s data, less its frame.
    const CJ_DATA: usize = MAX_FRAME - 7;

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
                _ if self.surveying => SURVEYING,
                (true, true) => M12_HELD,
                (true, false) => HELD,
                (false, _) => NAVIGATING,
            };
            let held = self.held;
            self.push(HA, &ha_data(status, held));
        }

        fn push_traim(&mut self) {
            let mut hn = vec![1, 0, 0, 0, 0, 0, 0, 0, 0, 4, 0];
            hn.extend([0; 60]);
            self.push(HN, &hn);
        }

        fn push(&mut self, id: MessageId, data: &[u8]) {
            let mut out = [0; MAX_FRAME];
            let length = encode(id, data, &mut out).expect("fits");
            self.pending.extend_from_slice(&out[..length]);
        }
    }

    impl Port for FakePort {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.pending.is_empty() && self.streams {
                self.push_status();
                self.push_traim();
            }
            let count = buffer.len().min(self.pending.len());
            buffer[..count].copy_from_slice(&self.pending[..count]);
            self.pending.drain(..count);
            Ok(count)
        }

        fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
            let id = MessageId::new([data[2], data[3]]);
            let body = &data[4..data.len() - 3];
            let query = !body.is_empty() && body.iter().all(|&b| b == QUERY_BYTE)
                || id == AS && body == HoldPosition::query();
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
            if id == SM {
                self.commands.push(id);
                if !self.polled {
                    self.saved = body == [SAVE_ALL];
                    self.push(id, &[u8::from(self.saved)]);
                }
            } else if id == CF {
                self.commands.push(id);
                self.streams = false;
                self.holding = false;
                self.push(id, &[]);
            } else if !self.polled && body == [1] && (id == HA || id == HN) {
                self.commands.push(id);
                self.streams = true;
            } else if id == CJ {
                let identity = if self.polled { M12_IDENTITY } else { SSR_M8_IDENTITY };
                let mut data = identity.as_bytes().to_vec();
                data.resize(CJ_DATA, b' ');
                self.push(id, &data);
            } else if self.polled && body == [POLL_ONCE] && id == HA {
                self.push_status();
            } else if self.polled && body == [POLL_ONCE] && id == HN {
                self.push_traim();
            } else if self.polled && query && id == AS {
                let held = self.held;
                self.push(id, &HoldPosition(held).encode());
            } else {
                if !query {
                    self.commands.push(id);
                    if id == GD {
                        let mode = PositionControl::decode(body).expect("good @@Gd");
                        self.holding = mode == PositionControl::Hold;
                        self.surveying = mode == PositionControl::Survey;
                    }
                    if id == AS {
                        self.held = HoldPosition::decode(body).expect("good @@As").0;
                        if self.polled {
                            // An M12+ answers with the height a centimeter off.
                            let mut answer = self.held;
                            answer.height.0 += 1;
                            self.push(id, &HoldPosition(answer).encode());
                            return Ok(());
                        }
                    }
                    self.values.insert(id, body.to_vec());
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
    use super::Kind;

    #[test]
    fn the_kind_is_the_model_line() {
        let ssr = "COPYRIGHT 2021 Synergy Sys. LLC\nMODEL #    SSR-M8F+ X\nSERIAL #   1";
        let m12 = "COPYRIGHT 1991-2004 MOTOROLA INC.\nMODEL #    P273T12T17";
        let named_elsewhere = "SSR-M8 COMPATIBLE\nMODEL #    P273T12T17";
        assert_eq!(Kind::of(ssr), Kind::SsrM8);
        assert_eq!(Kind::of(m12), Kind::Other);
        assert_eq!(Kind::of(named_elsewhere), Kind::Other);
        assert_eq!(Kind::of(""), Kind::Other);
    }
}
