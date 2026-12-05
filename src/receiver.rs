//! The receiver on its serial port: queries and commands, each answered by
//! a message with the same ID, and the messages it streams.

use std::io;
use std::time::{Duration, Instant};

use smartclock_gps::oncore::{Deframer, Lengths, MessageId, encode};
use thiserror::Error;

use crate::events::Events;
use crate::m12::{self, CJ, HA, HN, MAX_FRAME, PositionStatus, SAVE_ALL, SAVED, SM, Setting, TraimStatus};
use crate::wire::DecodeError;

/// How long an answer, or a streamed message, may take.
pub(crate) const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
const READ_SIZE: usize = 256;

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
}

impl<P: Port> Receiver<P> {
    pub(crate) fn new(port: P, events: Events) -> Self {
        Self { port, deframer: Deframer::new(m12::frame_length), events, timeout: ANSWER_TIMEOUT }
    }

    #[cfg(test)]
    pub(crate) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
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

    pub(crate) fn status(&mut self) -> Result<PositionStatus, ReceiverError> {
        Ok(PositionStatus::decode(&self.next(HA, self.timeout)?)?)
    }

    /// The next `@@Ha` and `@@Hn` the receiver streams; not necessarily
    /// the same second's, as `@@Hn` carries no time.
    pub(crate) fn status_and_traim(&mut self) -> Result<(PositionStatus, TraimStatus), ReceiverError> {
        let [ha, hn] = self.next_each([HA, HN], self.timeout)?;
        Ok((PositionStatus::decode(&ha)?, TraimStatus::decode(&hn)?))
    }

    pub(crate) fn identity(&mut self) -> Result<String, ReceiverError> {
        Ok(m12::receiver_id(&self.transact(CJ, &[])?))
    }
}

#[cfg(test)]
pub(crate) mod fake {
    //! A scripted receiver: answers queries from its settings, applies
    //! commands, saves, and streams `@@Ha` and `@@Hn`.  Its `@@Gd` reads 0
    //! until set, whatever its mode, as the CNS's does after a power cycle.

    use std::collections::HashMap;

    use super::{CJ, HA, HN, MAX_FRAME, MessageId, Port, SAVE_ALL, SM, encode, io};
    use crate::m12::tests::{HELD_STATUS, NAVIGATING_STATUS, SURVEYING_STATUS, ha_data, hn_data};
    use crate::m12::{AS, GD, HoldPosition, Position, PositionControl, QUERY_BYTE, Setting};

    /// `@@` and the ID before a frame's data; checksum, CR and LF after.
    const HEADER: usize = 4;
    const TRAILER: usize = 3;
    const ID_AT: usize = 2;

    /// How the fake fails one message's commands.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Fault {
        /// No answer, though the command was received.
        Silent,
    }

    #[derive(Debug)]
    pub(crate) struct FakePort {
        pub(crate) values: HashMap<MessageId, Vec<u8>>,
        pub(crate) holding: bool,
        pub(crate) surveying: bool,
        pub(crate) held: Position,
        pub(crate) commands: Vec<MessageId>,
        pub(crate) saved: bool,
        pub(crate) fault: Option<(MessageId, Fault)>,
        pending: Vec<u8>,
    }

    impl FakePort {
        pub(crate) fn new(values: HashMap<MessageId, Vec<u8>>, holding: bool, held: Position) -> Self {
            Self {
                values,
                holding,
                surveying: false,
                held,
                commands: Vec::new(),
                saved: false,
                fault: None,
                pending: Vec::new(),
            }
        }

        fn push(&mut self, id: MessageId, data: &[u8]) {
            let mut out = [0; MAX_FRAME];
            let length = encode(id, data, &mut out).expect("fits");
            self.pending.extend_from_slice(&out[..length]);
        }

        fn apply(&mut self, id: MessageId, body: &[u8]) {
            if id == GD {
                let mode = PositionControl::decode(body).expect("good @@Gd");
                self.holding = mode == PositionControl::Hold;
                self.surveying = mode == PositionControl::Survey;
            }
            if id == AS {
                self.held = HoldPosition::decode(body).expect("good @@As").0;
            }
            self.values.insert(id, body.to_vec());
        }
    }

    impl Port for FakePort {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.pending.is_empty() {
                let status = match (self.holding, self.surveying) {
                    (true, _) => HELD_STATUS,
                    (false, true) => SURVEYING_STATUS,
                    (false, false) => NAVIGATING_STATUS,
                };
                let held = self.held;
                self.push(HA, &ha_data(status, held));
                self.push(HN, &hn_data());
            }
            let count = buffer.len().min(self.pending.len());
            buffer[..count].copy_from_slice(&self.pending[..count]);
            self.pending.drain(..count);
            Ok(count)
        }

        fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
            let id = MessageId::new([data[ID_AT], data[ID_AT + 1]]);
            let body = &data[HEADER..data.len() - TRAILER];
            if id == CJ {
                self.push(id, &[b'X'; MAX_FRAME - HEADER - TRAILER]);
                return Ok(());
            }
            let query = !body.is_empty() && body.iter().all(|&b| b == QUERY_BYTE);
            if !query {
                self.commands.push(id);
                match self.fault {
                    Some((faulty, Fault::Silent)) if faulty == id => return Ok(()),
                    _ if id == SM => self.saved = body == [SAVE_ALL],
                    _ => self.apply(id, body),
                }
            }
            let answer = if id == SM { vec![u8::from(self.saved)] } else { self.values[&id].clone() };
            self.push(id, &answer);
            Ok(())
        }

        fn discard_input(&mut self) -> io::Result<()> {
            self.pending.clear();
            Ok(())
        }
    }
}
