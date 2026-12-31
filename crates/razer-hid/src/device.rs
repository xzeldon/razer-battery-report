//! One USB interface of a mouse and the queries it answers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::catalog::{self, Entry, Link, Support};
use crate::error::{Error, Result};
use crate::report::{ARGUMENTS_LEN, Command, REPORT_LEN, Report, Status};
use crate::transport::Transport;

/// How many times a command is sent before giving up on a busy or silent mouse; the same count
/// as openrazer's `razer_send_payload`.
const MAX_TRIES: u32 = 5;
/// Pause between two tries; the same 10 ms as openrazer's `razer_send_payload`.
const RETRY_DELAY: Duration = Duration::from_millis(10);
/// Raw battery byte that stands for 100 percent.
const RAW_BATTERY_FULL: u16 = 255;
/// Highest valid percentage.
const PERCENT_MAX: u8 = 100;
/// Index of the argument that carries the battery and charging value.
const VALUE_ARGUMENT: usize = 1;
/// Transaction id of [`Command::PAIRED_SLOTS`], as in openrazer PR #2817. Commands that a dock
/// relays to the mouse use the entry's `tid` instead.
const PAIRED_SLOTS_TID: u8 = 0x3F;
/// Bytes per slot in a [`Command::PAIRED_SLOTS`] reply.
const SLOT_LEN: usize = 3;
/// Product id of an empty slot.
const EMPTY_SLOT: u16 = 0xFFFF;
/// Model name of a mouse on a dock that did not say which mouse it is, or named a mouse that is
/// not in the catalog.
const UNKNOWN_MODEL: &str = "Unknown Razer mouse";

/// Held for one request and its answer, so concurrent `Hid` instances never read each other's
/// answers.
static EXCHANGE: Mutex<()> = Mutex::new(());

/// A percentage between 0 and 100.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Percent(u8);

impl Percent {
    /// The value, 0..=100.
    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Percent {
    type Error = PercentOutOfRange;

    fn try_from(value: u8) -> std::result::Result<Self, Self::Error> {
        match value <= PERCENT_MAX {
            true => Ok(Self(value)),
            false => Err(PercentOutOfRange(value)),
        }
    }
}

/// The error of converting a number above 100 into a [`Percent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0} is not a percentage between 0 and 100")]
pub struct PercentOutOfRange(pub u8);

/// A battery reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    /// Charge level.
    pub level: Percent,
    /// Whether the mouse is charging; `None` when the model cannot report it.
    pub charging: Option<bool>,
}

/// A mouse dock's answer to the paired slots command (class `0x00`, id `0xBF`): a slot count,
/// then three bytes per slot: an availability flag and the product id of the paired mouse, big
/// endian, `0xFFFF` when the slot is empty. The dock relays commands only to the mouse in
/// slot 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairedSlots {
    arguments: Vec<u8>,
}

impl PairedSlots {
    /// The argument bytes as the dock sent them, for diagnostics.
    pub fn raw(&self) -> &[u8] {
        &self.arguments
    }

    /// Product id of the mouse in slot 1, even when the catalog does not know it; `None` when
    /// the slot is empty or the dock has no slots.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidResponse`] when the reply is shorter than its slot count says.
    pub fn pid(&self) -> Result<Option<u16>> {
        let Some((&count, slots)) = self.arguments.split_first() else {
            return Err(Error::InvalidResponse("empty paired slots reply"));
        };
        if slots.len() < usize::from(count) * SLOT_LEN {
            return Err(Error::InvalidResponse("paired slots reply is too short"));
        }
        let first = match count {
            0 => None,
            _ => slots.first_chunk::<SLOT_LEN>(),
        };
        let Some(&[_, high, low]) = first else {
            return Ok(None);
        };
        let pid = u16::from_be_bytes([high, low]);
        Ok((pid != EMPTY_SLOT).then_some(pid))
    }
}

/// One USB interface of a mouse, known from the catalog and reachable through one or more
/// HID collections.
#[derive(Debug)]
pub struct Endpoint {
    entry: &'static Entry,
    path: String,
    paired_pid: Option<u16>,
    transports: Vec<Box<dyn Transport>>,
    /// Index of the transport that answered last; tried first next time.
    active: AtomicUsize,
    retry_delay: Duration,
}

impl Endpoint {
    /// Creates an endpoint over the candidate transports, most likely one first. The transport
    /// that answers is remembered, so a wrong HID collection is skipped only once.
    pub(crate) fn new(
        entry: &'static Entry,
        path: String,
        transports: Vec<Box<dyn Transport>>,
    ) -> Self {
        Self {
            entry,
            path,
            paired_pid: None,
            transports,
            active: AtomicUsize::new(0),
            retry_delay: RETRY_DELAY,
        }
    }

    /// USB product id of this endpoint.
    pub fn pid(&self) -> u16 {
        self.entry.pid
    }

    /// Kind of connection of this endpoint.
    pub fn link(&self) -> Link {
        self.entry.link
    }

    /// Catalog name of this product id, including the connection suffix.
    pub fn name(&self) -> &'static str {
        self.entry.name
    }

    /// The catalog entry of this endpoint.
    pub fn entry(&self) -> &'static Entry {
        self.entry
    }

    /// OS path of the endpoint, unique per endpoint and stable while it stays plugged in.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Product id of the mouse paired to this receiver, as discovery last read it. Always
    /// `None` for an entry without `paired_pid` support.
    pub fn paired_pid(&self) -> Option<u16> {
        self.paired_pid
    }

    pub(crate) fn set_paired_pid(&mut self, pid: Option<u16>) {
        self.paired_pid = pid;
    }

    /// Model name of the mouse behind this endpoint, without the connection suffix. For a
    /// receiver that reports its paired mouse, the name of that mouse, or `UNKNOWN_MODEL`.
    pub fn model(&self) -> &'static str {
        match self.entry.paired_pid {
            Support::Unsupported => self.entry.model_name(),
            Support::Query => self
                .paired_pid
                .and_then(catalog::find)
                .map_or(UNKNOWN_MODEL, Entry::model_name),
        }
    }

    /// Reads the battery level and, where the model supports it, the charging state.
    ///
    /// # Errors
    ///
    /// A sleeping mouse gives [`Error::Timeout`]; see [`Error`] for the rest.
    pub fn battery(&self) -> Result<Battery> {
        let response = self.query(Command::BATTERY, self.entry.tid)?;
        let level = percent_from_raw(response.arguments[VALUE_ARGUMENT]);
        let charging = match self.entry.charging {
            Support::Query => Some(self.charging()?),
            Support::Unsupported => None,
        };
        Ok(Battery { level, charging })
    }

    /// Reads whether the mouse is charging.
    ///
    /// # Errors
    ///
    /// Same as [`Endpoint::battery`].
    pub fn charging(&self) -> Result<bool> {
        let response = self.query(Command::CHARGING, self.entry.tid)?;
        Ok(response.arguments[VALUE_ARGUMENT] != 0)
    }

    /// Reads the serial number the mouse reports over the protocol.
    ///
    /// # Errors
    ///
    /// [`Error::NotSupported`] when the catalog says the model has none,
    /// [`Error::InvalidResponse`] when the answer is not a plain `[0-9A-Z]+` string, and the
    /// errors of [`Endpoint::battery`] otherwise.
    pub fn serial(&self) -> Result<String> {
        if self.entry.serial == Support::Unsupported {
            return Err(Error::NotSupported);
        }
        let tid = self.entry.serial_tid.unwrap_or(self.entry.tid);
        let response = self.query(Command::SERIAL, tid)?;
        parse_serial(&response.arguments[..usize::from(Command::SERIAL.size)])
            .ok_or(Error::InvalidResponse("malformed serial number"))
    }

    /// Asks a mouse dock which mice are paired to it. The dock answers itself, so this works
    /// while the mouse sleeps.
    ///
    /// # Errors
    ///
    /// [`Error::NotSupported`] when the catalog says the endpoint is not such a receiver, and the
    /// errors of [`Endpoint::battery`] otherwise.
    pub fn paired_slots(&self) -> Result<PairedSlots> {
        if self.entry.paired_pid == Support::Unsupported {
            return Err(Error::NotSupported);
        }
        let response = self.query(Command::PAIRED_SLOTS, PAIRED_SLOTS_TID)?;
        let size = usize::from(response.data_size).min(ARGUMENTS_LEN);
        Ok(PairedSlots {
            arguments: response.arguments[..size].to_vec(),
        })
    }

    /// Sends `command` until the mouse answers with success, retrying like openrazer while it is
    /// busy, silent or garbled (a pairing dongle sends garbage).
    fn query(&self, command: Command, tid: u8) -> Result<Report> {
        let request = Report::request(tid, command);
        let mut garbled = None;
        for attempt in 1..=MAX_TRIES {
            if attempt > 1 {
                thread::sleep(self.retry_delay);
            }
            let response = match self.exchange(&request) {
                Ok(response) => response,
                Err(error @ Error::InvalidResponse(_)) => {
                    log::debug!("hid: {} answered garbage: {error}", self.entry.name);
                    garbled = Some(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if response.remaining_packets != request.remaining_packets
                || response.command_class != request.command_class
                || response.command_id != request.command_id
            {
                log::debug!(
                    "hid: {} answered {:#04x}/{:#04x} (tid {:#04x}, {:?}, packets {}) to {:#04x}/{:#04x} (tid {:#04x})",
                    self.entry.name,
                    response.command_class,
                    response.command_id,
                    response.transaction_id,
                    response.status,
                    response.remaining_packets,
                    request.command_class,
                    request.command_id,
                    request.transaction_id
                );
                garbled = Some(Error::InvalidResponse("response does not match request"));
                continue;
            }
            garbled = None;
            match response.status {
                Status::Successful => return Ok(response),
                Status::NotSupported => return Err(Error::NotSupported),
                Status::Failure => return Err(Error::Failure),
                Status::New => return Err(Error::InvalidResponse("response has a new status")),
                // openrazer treats Busy as success; we retry, because a busy reply to a read
                // carries no guaranteed payload and could read as 0% and fire a false alert.
                status @ (Status::Busy | Status::NoResponse) => {
                    log::debug!(
                        "hid: {} answered {status:?} to {:#04x}/{:#04x} (try {attempt} of {MAX_TRIES})",
                        self.entry.name,
                        request.command_class,
                        request.command_id
                    );
                }
            }
        }
        Err(garbled.unwrap_or(Error::Timeout))
    }

    /// One request and one response. On a transport failure the other HID collections of the
    /// interface are tried; the one that works is remembered.
    fn exchange(&self, request: &Report) -> Result<Report> {
        let _turn = EXCHANGE.lock().unwrap_or_else(PoisonError::into_inner);
        let bytes = request.encode();
        let count = self.transports.len();
        let first = self.active.load(Ordering::Relaxed);
        let mut last_error = None;
        for offset in 0..count {
            let index = (first + offset) % count;
            match self.round_trip(&*self.transports[index], &bytes) {
                Ok(response) => {
                    self.active.store(index, Ordering::Relaxed);
                    return Ok(response);
                }
                Err(error @ Error::Transport(_)) => {
                    log::debug!(
                        "hid: {} collection {index} of {} failed: {error}",
                        self.entry.name,
                        self.path
                    );
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or(Error::InvalidResponse("endpoint has no transport")))
    }

    /// Sends a request, waits the catalog's response time and decodes the answer.
    fn round_trip(&self, transport: &dyn Transport, bytes: &[u8; REPORT_LEN]) -> Result<Report> {
        transport.send(bytes)?;
        thread::sleep(Duration::from_micros(u64::from(self.entry.wait_us)));
        Report::decode(&transport.receive()?)
    }
}

/// Converts the raw 0..=255 battery byte into a rounded percentage.
fn percent_from_raw(raw: u8) -> Percent {
    // Integer form of round(raw / 255 * 100); exact halves cannot occur.
    let rounded =
        (u16::from(raw) * u16::from(PERCENT_MAX) + RAW_BATTERY_FULL / 2) / RAW_BATTERY_FULL;
    Percent(u8::try_from(rounded).unwrap_or(PERCENT_MAX))
}

/// Extracts a serial from the argument bytes: ASCII up to the first NUL, `[0-9A-Z]+` only.
fn parse_serial(arguments: &[u8]) -> Option<String> {
    let end = arguments
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(arguments.len());
    let serial = &arguments[..end];
    let valid = !serial.is_empty()
        && serial
            .iter()
            .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase());
    match valid {
        true => String::from_utf8(serial.to_vec()).ok(),
        false => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog;
    use crate::report::fixtures::{DOCK_EMPTY, DOCK_PAIRED, DOCK_UNPAIRED, SERIAL_ARGUMENTS};
    use crate::transport::mock::{Behavior, MockTransport};

    /// `DeathAdder` V4 Pro, wired: tid 0x1f, charging and serial supported.
    const WIRED_PID: u16 = 0x00BE;
    /// Mouse Dock Pro, the dock of the captured replies.
    const DOCK_PID: u16 = 0x00A4;

    fn dock(paired_slots: [u8; REPORT_LEN]) -> Endpoint {
        let behavior = Behavior {
            paired_slots: Some(paired_slots),
            ..Behavior::default()
        };
        endpoint(DOCK_PID, vec![mock(behavior)])
    }

    fn endpoint(pid: u16, transports: Vec<Box<dyn Transport>>) -> Endpoint {
        let entry = catalog::find(pid).expect("pid is in the catalog");
        let mut endpoint = Endpoint::new(entry, "mock".to_owned(), transports);
        endpoint.retry_delay = Duration::ZERO;
        endpoint
    }

    fn mock(behavior: Behavior) -> Box<dyn Transport> {
        Box::new(MockTransport::new(behavior))
    }

    #[test]
    fn battery_rounding() {
        assert_eq!(percent_from_raw(0).get(), 0);
        assert_eq!(percent_from_raw(255).get(), 100);
        assert_eq!(percent_from_raw(128).get(), 50);
        for raw in 0..=255u8 {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            // The float formula of the old app; the integer one must agree everywhere.
            let expected = (f32::from(raw) / 255.0 * 100.0).round() as u8;
            assert_eq!(percent_from_raw(raw).get(), expected, "raw {raw}");
        }
    }

    #[test]
    fn parses_real_serial() {
        assert_eq!(
            parse_serial(&[SERIAL_ARGUMENTS.as_slice(), &[0; 7]].concat()).as_deref(),
            Some("PM2542H35104898")
        );
    }

    #[test]
    fn rejects_malformed_serials() {
        assert_eq!(parse_serial(&[0; 22]), None);
        assert_eq!(parse_serial(b"abc123"), None);
        assert_eq!(parse_serial(b"AB-12"), None);
        assert_eq!(parse_serial(&[0xC3, 0xA9]), None);
    }

    #[test]
    fn reads_the_paired_mouse_from_a_captured_dock_reply() {
        let slots = dock(DOCK_PAIRED).paired_slots().unwrap();
        assert_eq!(slots.pid().unwrap(), Some(0x00AB));
        assert_eq!(slots.raw()[..7], [0x02, 0x01, 0x00, 0xab, 0x00, 0xff, 0xff]);
    }

    #[test]
    fn empty_first_slot_has_no_paired_mouse() {
        for reply in [DOCK_UNPAIRED, DOCK_EMPTY] {
            let slots = dock(reply).paired_slots().unwrap();
            assert_eq!(slots.pid().unwrap(), None);
        }
    }

    #[test]
    fn rejects_a_reply_shorter_than_its_slot_count() {
        let full = dock(DOCK_PAIRED).paired_slots().unwrap();
        let cut = PairedSlots {
            arguments: full.raw()[..=SLOT_LEN].to_vec(),
        };
        assert!(matches!(cut.pid(), Err(Error::InvalidResponse(_))));
    }

    #[test]
    fn only_docks_are_asked_for_paired_slots() {
        let endpoint = endpoint(WIRED_PID, vec![mock(Behavior::default())]);
        assert!(matches!(endpoint.paired_slots(), Err(Error::NotSupported)));
        assert_eq!(endpoint.model(), "Razer DeathAdder V4 Pro");
    }

    #[test]
    fn dock_model_is_the_paired_mouse_or_unknown() {
        let mut endpoint = dock(DOCK_PAIRED);
        assert_eq!(endpoint.model(), UNKNOWN_MODEL);
        endpoint.set_paired_pid(Some(0x00AB));
        assert_eq!(endpoint.model(), "Razer Basilisk V3 Pro");
        endpoint.set_paired_pid(Some(0xFFFE));
        assert_eq!(endpoint.model(), UNKNOWN_MODEL);
    }

    #[test]
    fn reads_battery_and_charging() {
        let behavior = Behavior {
            battery: 128,
            charging: 1,
            ..Behavior::default()
        };
        let battery = endpoint(WIRED_PID, vec![mock(behavior)]).battery().unwrap();
        assert_eq!(battery.level.get(), 50);
        assert_eq!(battery.charging, Some(true));
    }

    #[test]
    fn charging_is_none_when_unsupported() {
        let entry = catalog::CATALOG
            .iter()
            .find(|entry| entry.charging == Support::Unsupported)
            .expect("the catalog has a model without charging");
        let endpoint = endpoint(entry.pid, vec![mock(Behavior::default())]);
        assert_eq!(endpoint.battery().unwrap().charging, None);
    }

    #[test]
    fn retries_while_busy() {
        let behavior = Behavior {
            statuses: vec![Status::Busy, Status::NoResponse],
            ..Behavior::default()
        };
        let endpoint = endpoint(WIRED_PID, vec![mock(behavior)]);
        assert_eq!(endpoint.battery().unwrap().level.get(), 100);
    }

    #[test]
    fn times_out_after_all_tries() {
        let behavior = Behavior {
            statuses: vec![Status::NoResponse; 20],
            ..Behavior::default()
        };
        let endpoint = endpoint(WIRED_PID, vec![mock(behavior)]);
        assert!(matches!(endpoint.battery(), Err(Error::Timeout)));
    }

    #[test]
    fn retries_garbled_answers() {
        let behavior = Behavior {
            bad_checksums: 1,
            mismatches: 1,
            ..Behavior::default()
        };
        let endpoint = endpoint(WIRED_PID, vec![mock(behavior)]);
        assert_eq!(endpoint.battery().unwrap().level.get(), 100);
    }

    #[test]
    fn garbled_after_all_tries_is_an_invalid_response() {
        let behavior = Behavior {
            mismatches: 20,
            ..Behavior::default()
        };
        let endpoint = endpoint(WIRED_PID, vec![mock(behavior)]);
        assert!(matches!(endpoint.battery(), Err(Error::InvalidResponse(_))));
    }

    #[test]
    fn falls_back_to_another_collection_and_remembers_it() {
        let broken = Behavior {
            broken: true,
            ..Behavior::default()
        };
        let endpoint = endpoint(WIRED_PID, vec![mock(broken), mock(Behavior::default())]);
        assert!(endpoint.battery().is_ok());
        assert_eq!(endpoint.active.load(Ordering::Relaxed), 1);
    }
}
