//! The modem itself (QMI's device management): who it is, and whether it is on the air.
use super::{result, Desk, Line, Status, Wanted};
use super::{handoff, handoff::Handoff, names, Address, Message, Radio};
use super::super::qmi::{u16_at, u64_at};

pub const SERVICE: u32 = 2;
pub const PORT: u32 = 0x7004;

const ABILITIES: u16 = 0x20;
const NUMBERS: u16 = 0x25;
const MODE: u16 = 0x2d;
const SET_MODE: u16 = 0x2e;
const ACTIVATION: u16 = 0x31;
const BANDS: u16 = 0x45;

/// Its modes: on the air, off it, and off it until it is started again. From 2 on it is no phone:
/// switched off, under test, starting.
const ONLINE: u8 = 0;
const OFFLINE: u8 = 1;
const ONLY_OFFLINE: u8 = 7;
/// It refuses to go from the mode it is in to that one.
const NO_WAY: u16 = 0x3c;

pub struct Device {
    pub line: Line,
    /// Nothing is asked before then.
    retry: u64,
    numbers: bool,
    mode_known: bool,
    look_again: Option<u64>,
    /// It is on the air because it was told to here.
    raised: bool,
    asked_mode: u8,
    refuses_offline: bool,
    refuses_only_offline: bool,
    failures: u8,

    // For the diagnosis.
    error: u16,
    tried: u8,
    why_off: Option<u16>,
    restricted: Option<u8>,
    /// What it can carry, whether it has cards, and how many technologies.
    abilities: Option<Option<[u8; 3]>>,
    activation: Option<Result<u16, u16>>,
    bands: Option<Option<[u64; 2]>>,
}
impl Device {
    pub const NEW: Self = Device {
        line: Line::new(PORT),
        retry: 0,
        numbers: false,
        mode_known: false,
        look_again: None,
        raised: false,
        asked_mode: ONLINE,
        refuses_offline: false,
        refuses_only_offline: false,
        failures: 0,
        error: 0,
        tried: 0,
        why_off: None,
        restricted: None,
        abilities: None,
        activation: None,
        bands: None,
    };

    pub fn ask<R: Radio>(&mut self, to: Address, status: &Status, desk: &mut Desk<R>) {
        let now = desk.now;
        if !self.line.free(now, 3000) || now < self.retry {
            return;
        }
        let period = if status.mode >= 2 { 1500 } else { 5000 };
        if self.mode_known {
            self.look_again.get_or_insert(now + period);
        }
        let puzzling = status.mode >= 2 && (status.wanted == Wanted::Look || self.failures >= 2);
        let (question, pause) = match status.wanted {
            _ if !self.numbers => (NUMBERS, 1500),
            _ if !self.mode_known => (MODE, 1500),
            _ if puzzling && self.abilities.is_none() => (ABILITIES, 500),
            _ if puzzling && self.activation.is_none() => (ACTIVATION, 500),
            _ if puzzling && self.bands.is_none() => (BANDS, 500),
            Wanted::On if status.mode != ONLINE => {
                self.asked_mode = self.way_online(status.mode);
                self.raised |= self.asked_mode == ONLINE;
                self.tried |= match self.asked_mode {
                    ONLINE => 1,
                    OFFLINE => 2,
                    _ => 8,
                };
                (SET_MODE, if self.failures >= 6 { 5000 } else { 2000 })
            }
            Wanted::Off if self.raised && status.mode == ONLINE && status.up == 0 => {
                self.asked_mode = OFFLINE;
                (SET_MODE, 2000)
            }
            _ if self.look_again.is_some_and(|then| now >= then) => {
                self.look_again = Some(now + period);
                (MODE, 0)
            }
            _ => return,
        };
        self.retry = now + pause;
        let mode = self.asked_mode;
        let sent = self.line.ask(to, desk, question, |m| if question == SET_MODE { m.value(1, &[mode]) } else { m });
        if sent && question == SET_MODE && status.wanted == Wanted::Off {
            self.raised = false;
        }
    }
    /// From being switched off or under test it may go on the air by way of another mode only.
    fn way_online(&self, mode: u8) -> u8 {
        match mode {
            2 | 3 if !self.refuses_offline => OFFLINE,
            2 | 3 if !self.refuses_only_offline && self.failures == 2 && self.error == NO_WAY => ONLY_OFFLINE,
            _ => ONLINE,
        }
    }

    pub fn hear<R: Radio>(&mut self, m: &Message, status: &mut Status, desk: &mut Desk<R>) {
        if self.line.answered(m).is_none() {
            return;
        }
        let result = result(m).unwrap_or(Err(0));
        let find = |wanted: u8, least: usize| m.values.filter(|(number, value)| *number == wanted && value.len() >= least).last();
        let value = |wanted: u8, least: usize| find(wanted, least).map(|found| found.1);
        match m.id {
            NUMBERS => match result {
                Ok(()) => {
                    status.imei = names::ascii(value(0x11, 0).unwrap_or(&[]));
                    self.numbers = status.imei_fits();
                    if self.numbers {
                        desk.note("cell: DMS IMEI valid ", 1u32);
                    }
                }
                Err(error) => {
                    self.error = error;
                    desk.failed("cell: DMS GET_IDS err ", error);
                }
            },
            MODE => match result.and_then(|()| value(1, 1).ok_or(0)) {
                Ok(mode) => {
                    if !self.mode_known || status.mode != mode[0] {
                        desk.note("cell: DMS op_mode ", mode[0]);
                    }
                    (status.mode, self.mode_known, self.look_again) = (mode[0], true, None);
                    self.why_off = value(0x10, 1).map(|why| u16_at(why, 0).unwrap_or(why[0] as u16)).or(self.why_off);
                    self.restricted = value(0x11, 1).map(|value| value[0]).or(self.restricted);
                }
                Err(error) => {
                    self.error = error;
                    desk.failed("cell: DMS GET_OP_MODE err ", error);
                }
            },
            SET_MODE => {
                // What it is in now is read before anything else is tried.
                self.mode_known = false;
                match result {
                    Ok(()) => {
                        (self.failures, self.error, self.retry) = (0, 0, 0);
                        if self.asked_mode == ONLINE {
                            (self.refuses_offline, self.refuses_only_offline) = (false, false);
                        }
                        desk.note("cell: DMS SET_OPERATING_MODE ok ", 1u32);
                    }
                    Err(error) => {
                        self.error = error;
                        self.failures = self.failures.saturating_add(1);
                        let never = matches!(error, NO_WAY | 1);
                        self.refuses_offline |= never && self.asked_mode == OFFLINE;
                        self.refuses_only_offline |= never && self.asked_mode == ONLY_OFFLINE;
                        desk.failed("cell: DMS SET_OP_MODE err ", (status.mode as u32) << 16 | error as u32);
                    }
                }
            }
            ABILITIES => {
                // Behind how fast it is in each direction.
                let value = result.and_then(|()| m.values.clone().find(|(n, value)| *n == 1 && value.len() >= 10).ok_or(0));
                self.abilities = Some(value.ok().map(|(_, value)| [value[8], value[9], value.get(10).map_or(0, |n| *n)]));
                match (value, self.abilities) {
                    (Ok(_), Some(Some([data, card, _]))) => desk.note("cell: DMS cap data/sim ", (data as u32) << 8 | card as u32),
                    (value, _) => desk.failed("cell: DMS GET_CAP err ", value.err().unwrap_or(0)),
                }
            }
            ACTIVATION => {
                let first = m.values.clone().find(|(n, value)| *n == 1 && !value.is_empty()).ok_or(0);
                let state = result.and(first).map(|(_, value)| u16_at(value, 0).unwrap_or(value[0] as u16));
                self.activation = Some(state);
                match state {
                    Ok(state) => desk.note("cell: DMS act_state ", state),
                    Err(error) => desk.failed("cell: DMS GET_ACT err ", error),
                }
            }
            _ => {
                let both = [1, 0x10].map(|number| value(number, 8).and_then(|value| u64_at(value, 0)));
                let bands = result.and_then(|()| if both == [None; 2] { Err(0) } else { Ok(both.map(|value| value.unwrap_or(0))) });
                self.bands = Some(bands.ok());
                match bands {
                    Ok([_, lte]) => desk.note("cell: DMS lte_bands ", lte),
                    Err(error) => desk.failed("cell: DMS GET_BAND_CAP err ", error),
                }
            }
        }
    }

    pub fn show(&self, status: &Status, page: &Handoff) {
        let to = &page.cell;
        to.dms_mode.set((self.error as u32) << 16 | (self.failures as u32) << 8 | status.mode as u32);
        let activation = match self.activation {
            None => 0,
            Some(Ok(state)) => state as u32 & 0x7fff | 1 << 15,
            Some(Err(0)) => 0x7fff,
            Some(Err(error)) => error as u32 & 0x7fff,
        };
        let abilities = self.abilities.flatten().map_or(0, |[data, card, technologies]| {
            (card as u32 & 0x7f) << 16 | 1 << 23 | (data as u32 & 15) << 24 | (technologies as u32).min(15) << 28
        });
        to.dms_cap_diag.set(activation | abilities);
        let [all, lte] = self.bands.flatten().unwrap_or([0; 2]);
        to.dms_band_cap.set(all);
        to.dms_lte_bands.set(lte);

        let to = &page.cell_diagnosis;
        to.offline_reason.set(self.why_off.unwrap_or(0));
        to.offline_reason_valid.set(self.why_off.is_some() as u8);
        to.hw_restricted_mode.set(self.restricted.unwrap_or(0));
        to.hw_restricted_valid.set(self.restricted.is_some() as u8);
        to.imei_valid.set(status.imei_fits() as u8);
        to.dms_set_mask.set(self.tried);
        to.magic.set(handoff::CELL_DIAGNOSIS);
    }
    /// Whether its bands were asked for, and whether it said.
    pub fn bands(&self) -> [bool; 2] {
        [self.bands.is_some(), self.bands.flatten().is_some()]
    }
}
