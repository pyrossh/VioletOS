//! The mobile network: the modem's identity and mode (device.rs), the card (card.rs), the operator's
//! settings for the modem (profiles.rs), the network it is in (access.rs) and the connections there
//! (connections.rs). Each is one of the modem's services, asked one thing at a time.
use super::{handoff, handoff::Handoff, qmi, result, shared::write, text::Text, Address, Radio};
use access::Access;
use card::Card;
use connections::Connections;
use device::Device;
use profiles::Profiles;
use qmi::{Message, Writer};
pub use status::{Sim, State, Status, Wanted};
use status::{Band, Signal, BOTH, UNKNOWN, V4, V6};

mod access;
mod card;
mod connections;
mod device;
mod names;
mod profiles;
mod status;

/// Counted since the phone started; and the number of the last question.
struct Counts {
    transaction: u16,
    sent: u32,
    heard: u32,
    failed: u32,
}
/// What the parts share.
struct Desk<'a, R> {
    radio: &'a R,
    /// In ms.
    now: u64,
    counts: &'a mut Counts,
}
impl<R: Radio> Desk<'_, R> {
    fn note(&self, what: &str, detail: impl Into<u64>) {
        self.radio.note(what, detail.into());
    }
    /// The modem did not do what it was asked.
    fn failed(&mut self, what: &str, detail: impl Into<u64>) {
        self.counts.failed += 1;
        self.note(what, detail);
    }
}

/// One question at a time to one of the modem's services.
struct Line {
    /// The port here that asks.
    port: u32,
    asked: Option<Asked>,
}
struct Asked {
    transaction: u16,
    id: u16,
    when: u64,
}
impl Line {
    const fn new(port: u32) -> Self {
        Line { port, asked: None }
    }
    /// No answer is awaited, or no longer.
    fn free(&mut self, now: u64, patience: u64) -> bool {
        if self.asked.as_ref().is_some_and(|asked| now.wrapping_sub(asked.when) >= patience) {
            self.asked = None;
        }
        self.asked.is_none()
    }
    /// False if the question cannot go now.
    fn ask<R: Radio>(&mut self, to: Address, desk: &mut Desk<R>, id: u16, write: impl FnOnce(Writer) -> Writer) -> bool {
        let transaction = desk.counts.transaction.checked_add(1).unwrap_or(1);
        desk.counts.transaction = transaction;
        let mut out = [0; 256];
        let bytes = write(Writer::new(&mut out, qmi::REQUEST, transaction, id)).finish();
        let sent = bytes.is_some_and(|bytes| desk.radio.send(self.port, to, &out[..bytes]));
        if sent {
            self.asked = Some(Asked { transaction, id, when: desk.now });
            desk.counts.sent += 1;
        }
        sent
    }
    /// If this is the answer that is awaited: when the question was asked.
    fn answered(&mut self, m: &Message) -> Option<u64> {
        let fits = |asked: &mut Asked| {
            m.kind == qmi::RESPONSE && (m.transaction, m.id) == (asked.transaction, asked.id)
        };
        self.asked.take_if(fits).map(|asked| asked.when)
    }
}

const SERVICES: [u32; 5] = [device::SERVICE, card::SERVICE, profiles::SERVICE, access::SERVICE, connections::SERVICE];

pub struct Network {
    pub status: Status,
    /// The modem is gone. It comes back with a restart of the phone.
    lost: bool,
    /// Where each of `SERVICES` is.
    at: [Option<Address>; 5],
    device: Device,
    card: Card,
    profiles: Profiles,
    access: Access,
    connections: Connections,
    counts: Counts,
    /// Something is not as it was shown at that time.
    changed: bool,
    shown: u64,
}
impl Network {
    pub const NEW: Self = Network {
        status: Status::NEW,
        lost: false,
        at: [None; 5],
        device: Device::NEW,
        card: Card::NEW,
        profiles: Profiles::NEW,
        access: Access::NEW,
        connections: Connections::NEW,
        counts: Counts { transaction: 0, sent: 0, heard: 0, failed: 0 },
        changed: true,
        shown: 0,
    };

    pub fn want(&mut self, wanted: Wanted, radio: &impl Radio) {
        if self.status.wanted == wanted {
            return;
        }
        self.status.wanted = wanted;
        if wanted == Wanted::On {
            self.connections.try_again();
            self.access.preferred = false;
        } else {
            self.status.refused = 0;
        }
        self.update();
        radio.note("cell: mode set ", wanted as u64);
    }
    /// No name: the network decides.
    pub fn access_point(&mut self, name: &[u8], family: u8) {
        let name = Text::cut(name.iter().copied());
        let family = if matches!(family, 4 | 6) { family } else { BOTH };
        if (self.status.apn, self.status.family) != (name, family) {
            (self.status.apn, self.status.family, self.status.refused) = (name, family, 0);
            self.connections.try_again();
            self.connections.restart(&mut self.status);
        }
        self.update();
    }
    /// It is tried once: a card that gets a wrong one too often is of no use any more.
    pub fn pin(&mut self, pin: &[u8]) {
        self.card.pin(Text::cut(pin.iter().copied()));
    }

    /// A service of the modem's is there, or is gone from there.
    pub fn service(&mut self, service: u32, at: Address, there: bool, radio: &impl Radio) {
        let Some(place) = SERVICES.iter().position(|known| *known == service).filter(|_| !self.lost) else { return };
        if there {
            self.at[place] = Some(at);
            radio.note("cell: QMI service up ", (service as u64) << 32 | at.port as u64);
        } else if self.at[place] == Some(at) {
            self.at[place] = None;
            radio.note("cell: QMI service down ", service as u64);
            match service {
                device::SERVICE => self.device.line.asked = None,
                card::SERVICE => self.card.line.asked = None,
                profiles::SERVICE => self.profiles.line.asked = None,
                access::SERVICE => self.access.gone(&mut self.status),
                _ => self.connections.gone(&mut self.status),
            }
        }
        self.update();
    }
    /// A message for one of the ports here.
    pub fn hear(&mut self, port: u32, message: &[u8], now: u64, radio: &impl Radio) {
        let Some(m) = Message::exactly(message).filter(|_| !self.lost) else { return };
        self.counts.heard += 1;
        let (status, desk) = (&mut self.status, &mut Desk { radio, now, counts: &mut self.counts });
        match port {
            device::PORT => self.device.hear(&m, status, desk),
            card::PORT => self.card.hear(&m, status, desk),
            profiles::PORT => self.profiles.hear(&m, status, desk),
            access::PORT => self.access.hear(&m, status, desk),
            _ => self.connections.hear(port, &m, status, desk),
        }
        self.update();
    }
    /// The modem is gone.
    pub fn lost(&mut self) {
        (self.lost, self.at) = (true, [None; 5]);
        self.connections.gone(&mut self.status);
        self.access.gone(&mut self.status);
        (self.status.mode, self.status.roaming, self.status.signal) = (UNKNOWN, false, Signal::NONE);
        self.update();
    }

    /// Asks what is to be asked now.
    pub fn poll(&mut self, now: u64, radio: &impl Radio) {
        if self.lost {
            return;
        }
        let sent = self.counts.sent;
        let (status, desk) = (&mut self.status, &mut Desk { radio, now, counts: &mut self.counts });
        for (service, at) in SERVICES.into_iter().zip(&mut self.at) {
            *at = at.or_else(|| radio.service(service));
            let Some(to) = *at else { continue };
            match service {
                device::SERVICE => self.device.ask(to, status, desk),
                card::SERVICE => self.card.ask(to, status, desk),
                profiles::SERVICE => self.profiles.ask(to, status, desk),
                access::SERVICE => self.access.ask(to, status, desk),
                _ => self.connections.ask(to, status, desk),
            }
        }
        self.changed |= self.counts.sent != sent;
        self.update();
    }
    /// Whether packets can come and go: the data path is to run, or not. None: as it is.
    pub fn data(&self) -> Option<bool> {
        match self.status.wanted {
            _ if self.lost => Some(false),
            Wanted::On => Some(true),
            Wanted::Off if self.status.up == 0 => Some(false),
            _ => None,
        }
    }

    fn update(&mut self) {
        let status = &mut self.status;
        status.state = match (status.wanted, status.sim) {
            _ if self.lost => State::Failed,
            _ if status.up != 0 => State::Online,
            (Wanted::Look, _) if self.at[0].or(self.at[1]).or(self.at[3]).is_some() => State::Looking,
            (Wanted::Look | Wanted::Off, _) => State::Idle,
            (_, Sim::Pin) => State::Pin,
            (_, Sim::Blocked | Sim::Failed) => State::Failed,
            _ if status.registered == 1 && status.attached => State::Connecting,
            _ => State::Attaching,
        };
        status.bars = if status.registered == 1 { status.signal.bars() } else { 0 };
        self.changed = true;
    }

    /// The words USB shows of it, when there is something new or it is some time ago.
    /// `link`: what the way to the modem adds to the flags.
    pub fn show(&mut self, page: &Handoff, link: u32, now: u64, radio: &impl Radio) -> bool {
        if !self.changed && now.wrapping_sub(self.shown) < 250 {
            return false;
        }
        (self.changed, self.shown) = (false, now);
        let (to, status, counts) = (&page.cell, &self.status, &self.counts);
        let bits = |bits: &[bool]| bits.iter().rev().fold(0, |word, bit| word << 1 | *bit as u32);
        to.state.set(status.state as u32);
        to.nas_reg.set(status.registered as u32);
        to.rat.set(status.technology as u32);
        to.rsrp_dbm.set(status.signal.rsrp as i32 as u32);
        to.signal_bars.set(status.bars as u32);
        to.wds_up.set(status.up as u32);
        to.ipv4_addr.set(status.v4.address);
        let others = [0x1a, 0x31, 0x10, 0x45].map(|service| radio.service(service).is_some());
        let known = [status.imei_fits(), !status.iccid.get().is_empty(), !status.imsi.get().is_empty()];
        let more = [status.wanted == Wanted::Look, status.slot_used, status.attached, status.profile_fits, false];
        to.flags.set(
            bits(&known) | bits(&more) << 3 | bits(&self.at.map(|at| at.is_some())) << 8 | bits(&others) << 13
                | counts.failed.min(15) << 20 | link,
        );
        to.tx_rx.set(counts.sent << 16 | counts.heard & 0xffff);
        to.last_wds_err.set(status.refused as u32);
        to.mtu.set(status.mtu as u32);
        let Signal { rssi, rsrq, snr, .. } = status.signal;
        to.rf_qual_diag.set(u32::from_le_bytes([rssi as u8, rsrq as u8, snr as u8, (snr >> 8) as u8]));
        let band = status.band.unwrap_or(Band { number: 0, name: 0, channel: 0, width: 0 });
        to.lte_band_info.set(band.number as u32 | (band.name as u32) << 16);
        to.lte_bw_flags.set(band.width as u32 | bits(&[status.band.is_some(), status.rate.is_some()]) << 8);
        to.lte_earfcn.set(band.channel);
        let rates = [&to.wds_cur_tx_bps, &to.wds_cur_rx_bps, &to.wds_max_tx_bps, &to.wds_max_rx_bps];
        rates.into_iter().zip(status.rate.unwrap_or([0; 4])).for_each(|(to, rate)| to.set(rate));
        write(status.imei.get(), &to.imei);
        write(status.iccid.get(), &to.iccid);
        write(status.mcc.get(), &to.mcc);
        write(status.mnc.get(), &to.mnc);
        write(status.profile.get(), &to.pdc_label);
        self.device.show(status, page);
        self.card.show(status, to);
        self.profiles.show(self.device.bands(), status, to);
        to.magic.set(handoff::CELL);
        true
    }
}
