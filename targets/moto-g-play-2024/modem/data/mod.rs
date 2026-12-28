//! Mobile data: packets to the modem and from it, through the phone's data path (IPA). Radio's
//! network hands packets in, and gets what arrives.
use super::handoff::Ipa;
use super::{capped, page, text::Text, Radio};
use core::cell::{RefCell, RefMut};
use delays::Delays;
use frames::{Flow, Frame};
use rings::{Commands, Piece, Receiver, Sender, BUFFER};
use talk::{Heard, Talk};

mod chip;
mod delays;
mod filters;
mod frames;
mod rings;
mod talk;
pub use talk::{DPM_PORT, DRIVER, DRIVER_PORT, WDA_PORT};

/// The connection packets belong to if nothing else is said.
const CONNECTION: u8 = 1;

/// What ends when the modem is gone.
struct Now {
    /// The hardware's setting up began, and went to its end; its four rings and the modem's that
    /// run; and all of it does.
    begun: bool,
    set_up: bool,
    channels: u32,
    modem_channels: u32,
    runs: bool,
    /// The last step of it.
    step: u8,
    filtered: bool,
    talk: Talk,
}
impl Now {
    const NEW: Self =
        Now { begun: false, set_up: false, channels: 0, modem_channels: 0, runs: false, step: 0, filtered: false, talk: Talk::NEW };
}
/// What the hardware's registers said last, as USB shows it.
struct Seen {
    errors: u32,
    places: [u32; 4],
    states: u32,
}
struct Data {
    /// The modem is gone. It comes back with a restart of the phone.
    lost: bool,
    /// The data path runs. Its registers must not be touched otherwise.
    clock: bool,
    /// What the modem was told of that.
    signal: u32,
    /// The modem has no room for packets.
    full: bool,
    now: Now,
    sender: Sender,
    commands: Commands,
    others: Receiver,
    receiver: Receiver,
    delays: Delays,
    heard: Heard,
    memory_register: u32,
    bcr: u32,
    seen: Seen,
    packets_sent: u32,
    packets_received: u32,
    dropped: u32,
    /// How often it was shown since the registers were read, and each word as it was the last time.
    shows: u8,
    shown: Option<[u32; 24]>,
}

/// Radio is one thread, but a packet that is handed on may bring forth an answer at once: nothing
/// is held while that happens.
pub struct MobileData {
    data: RefCell<Data>,
    piece: RefCell<Piece>,
}
impl MobileData {
    /// All zeros, so that it takes no room in the image.
    pub const NEW: Self = MobileData {
        data: RefCell::new(Data {
            lost: false,
            clock: false,
            signal: 0,
            full: false,
            now: Now::NEW,
            sender: Sender::NEW,
            commands: Commands::NEW,
            others: Receiver::NEW,
            receiver: Receiver::NEW,
            delays: Delays::NEW,
            heard: Heard::NONE,
            memory_register: 0,
            bcr: 0,
            seen: Seen { errors: 0, places: [0; 4], states: 0 },
            packets_sent: 0,
            packets_received: 0,
            dropped: 0,
            shows: 0,
            shown: None,
        }),
        piece: RefCell::new(Piece([0; BUFFER])),
    };
    fn there(&self) -> Option<RefMut<'_, Data>> {
        self.data.try_borrow_mut().ok().filter(|data| !data.lost)
    }

    /// Once, before the modem is spoken to.
    pub fn start(&self, radio: &impl Radio) {
        if let Some(mut data) = self.there() {
            rings::clear(0, rings::BYTES);
            data.show(radio);
        }
    }
    /// The data path's clocks are on, or go off now.
    pub fn clock(&self, on: bool, radio: &impl Radio) {
        let Some(mut data) = self.there() else { return };
        data.clock = on;
        if on {
            data.set_up(radio);
        }
        data.signal(on, radio);
        data.open();
        data.show(radio);
    }
    /// The modem is gone. Nothing here touches it or the data path any more.
    pub fn lost(&self, radio: &impl Radio) {
        let Some(mut data) = self.there() else { return };
        (data.lost, data.clock, data.now) = (true, false, Now::NEW);
        data.signal(false, radio);
        data.show(radio);
    }
    /// A service of the modem's is there, or is gone.
    pub fn service(&self, service: u32, at: Option<super::Address>, radio: &impl Radio) {
        if let Some(mut data) = self.there() {
            data.service(service, at, radio);
        }
    }
    /// A message to `DRIVER_PORT`, `WDA_PORT` or `DPM_PORT`.
    pub fn hear(&self, port: u32, from: super::Address, message: &[u8], radio: &impl Radio) {
        if let Some(mut data) = self.there() {
            data.hear(port, from, message, radio);
            data.open();
        }
    }
    /// Packets can go.
    pub fn ready(&self) -> bool {
        self.there().is_some_and(|data| data.ready())
    }
    /// Some that went are still on their way.
    pub fn busy(&self) -> bool {
        self.there().is_some_and(|data| data.ready() && data.sender.ring.busy() != 0)
    }
    /// Several packets follow each other: the hardware is told at the end.
    pub fn together(&self, begin: bool) {
        let Some(mut data) = self.there() else { return };
        data.sender.together = begin;
        if !begin && data.clock && data.now.runs {
            data.sender.tell();
        }
    }
    /// Send a packet over a connection. False if it cannot go now.
    pub fn send(&self, connection: u8, packet: &[u8], radio: &impl Radio) -> bool {
        let Some(mut data) = self.there() else { return false };
        let data = &mut *data;
        if !data.ready() || data.full || !data.sender.room() || !frames::whole(packet) {
            return false;
        }
        let connection = if connection == 0 { CONNECTION } else { connection };
        let Some(bytes) = frames::write(connection, packet, data.sender.piece()) else { return false };
        // It counts even if it does not get there.
        if !radio.may_send(packet.len()) {
            return false;
        }
        let place = data.sender.send(bytes);
        data.delays.sent(place, Some(packet));
        data.packets_sent = data.packets_sent.wrapping_add(1);
        true
    }

    /// What there is to do now.
    pub fn poll(&self, radio: &impl Radio) {
        let Some(mut data) = self.there() else { return };
        let ready = data.ready();
        data.delays.look(ready);
        if data.clock {
            data.set_up(radio);
            data.say(radio);
            data.open();
        }
        if data.clock && data.now.runs {
            data.settle(radio);
            drop(data);
            self.receive(radio);
        } else {
            drop(data);
        }
        if let Some(mut data) = self.there() {
            data.open();
            data.show(radio);
        }
    }
    fn receive(&self, radio: &impl Radio) {
        let Ok(mut piece) = self.piece.try_borrow_mut() else { return };
        for _ in 0..128 {
            let Some((bytes, agreed)) = self.there().and_then(|mut data| {
                let agreed = data.now.talk.together.clamp(1, 0xff) as usize;
                Some((data.receiver.next(Some(&mut piece))?, agreed))
            }) else {
                break;
            };
            match piece.0.get(..bytes).filter(|piece| !piece.is_empty()) {
                Some(piece) => frames::read(piece, agreed).for_each(|frame| self.take(frame, radio)),
                None => self.take(None, radio),
            }
        }
        if let Some(mut data) = self.there() {
            data.receiver.settle();
        }
    }
    /// One frame, or None for one that is broken.
    fn take(&self, frame: Option<Frame>, radio: &impl Radio) {
        let taken = match &frame {
            Some(frame) if frame.command => self.there().and_then(|mut data| data.flow(frame)).is_some(),
            Some(frame) if !frame.strange => radio.take(frame.connection, frame.packet),
            _ => false,
        };
        let Some(mut data) = self.there() else { return };
        match frame {
            Some(frame) if taken && !frame.command => {
                data.packets_received = data.packets_received.wrapping_add(1);
                if let Some((text, numbers)) = data.delays.received(frame.packet) {
                    radio.note(text.as_str(), numbers);
                }
            }
            _ if taken => {}
            _ => data.dropped = data.dropped.wrapping_add(1),
        }
    }
}

impl Data {
    fn ready(&self) -> bool {
        self.clock && self.now.runs && self.now.talk.format && self.now.talk.ready
    }
    /// The modem is told whether the data path runs.
    fn signal(&mut self, on: bool, radio: &impl Radio) {
        self.signal = if on { 3 } else { 1 };
        radio.data_clock(on);
    }
    /// The hardware may fill the buffers, once the modem is ready.
    fn open(&mut self) {
        if self.clock && self.now.runs && self.now.talk.ready {
            self.others.open();
            self.receiver.open();
        }
    }
    /// What the hardware is done with. Nobody wants what it had no place for.
    fn settle(&mut self, radio: &impl Radio) {
        self.sender.tell();
        let before = self.delays.longest();
        self.sender.settle(|place| self.delays.done(place));
        if let Some((text, numbers)) = self.delays.slow(before) {
            radio.note(text.as_str(), numbers);
        }
        self.commands.settle();
        for _ in 0..16 {
            if self.others.next(None).is_none() {
                break;
            }
        }
        self.others.settle();
    }
    /// The modem has no room for packets, or has some again.
    fn flow(&mut self, frame: &Frame) -> Option<()> {
        let Flow { stop, answer } = Flow::read(frame)?;
        self.full = stop.unwrap_or(self.full);
        if let Some(answer) = answer.filter(|_| self.sender.room()) {
            self.sender.piece()[..answer.len()].copy_from_slice(&answer);
            let place = self.sender.send(answer.len());
            self.delays.sent(place, None);
        }
        Some(())
    }

    /// A step of the setting up. The last one shows if the phone stops in it.
    fn step(&mut self, step: u8, radio: &impl Radio) {
        self.now.step = step;
        self.tell(0x100 | step as u32, radio);
        radio.note("ipa: hw step ", step as u64);
    }
    fn show(&mut self, radio: &impl Radio) {
        let talk = &self.now.talk;
        let state = match () {
            _ if self.ready() => 4,
            _ if talk.begun || talk.format_asked => 3,
            _ if self.now.set_up => 2,
            _ => 1,
        };
        // Reading the registers takes its time.
        let new = state != 4 || self.shown.is_none_or(|shown| shown[0] != state);
        self.shows = if new { 0 } else { self.shows.wrapping_add(1) };
        if self.shows == 0 && self.clock && self.now.set_up {
            self.look();
        }
        self.tell(state, radio);
    }
    fn tell(&mut self, state: u32, radio: &impl Radio) {
        let (now, talk, seen) = (&self.now, &self.now.talk, &self.seen);
        let agreed = [
            talk.driver.is_some(),
            talk.begun,
            talk.begun_ok,
            talk.told,
            talk.ready,
            talk.wda.is_some(),
            talk.format_asked,
            talk.format,
        ];
        let agreed = agreed.into_iter().enumerate().fold(talk.driver.map_or(0, |_| DRIVER), |word, (i, bit)| word | (bit as u32) << (8 + i));
        let dropped = self.dropped.wrapping_add(self.receiver.lost);
        let [kind, number] = talk.end();
        let listener = talk.listener.map_or(0, |at| at.port & 0xffff);
        let counts = [self.sender.done, self.others.events, self.receiver.events, self.commands.done];
        let to: &Ipa = &page().ipa;
        let words = [
            (&to.state, state),
            (&to.clock_active, self.clock as u32),
            (&to.modem_resetting, self.lost as u32),
            (&to.wda_done, talk.format as u32),
            (&to.ipa_qmi_done, talk.ready as u32),
            (&to.gsi_ready, now.runs as u32),
            (&to.tx_ok, self.packets_sent),
            (&to.rx_ok, self.packets_received),
            (&to.errors, dropped),
            (&to.last_qmi_err, (talk.format_error as u32) << 16 | talk.driver_error as u32),
            (&to.wda_mode, kind << 16 | number),
            (&to.rpm_diag, radio.data_power()),
            (&to.smem_reg, self.memory_register),
            (&to.bcr_val, self.bcr),
            (&to.qmi_diag, (now.step as u32) << 24 | now.channels << 20 | now.modem_channels << 16 | agreed),
            (&to.hw_diag, seen.errors),
            (&to.smp2p_diag, self.signal << 16 | radio.data_signal() & 0xffff),
            (&to.qmi_rx_diag, listener << 16 | self.heard.word() | (now.filtered as u32) << 7),
            (&to.gsi_ch_rp, seen.places[0]),
            (&to.gsi_ch_wp, seen.places[1]),
            (&to.gsi_ev_rp, seen.places[2]),
            (&to.gsi_ev_wp, seen.places[3]),
            (&to.gsi_ch_state, seen.states),
            (&to.gsi_rx_diag, counts.into_iter().fold(0, |word, count| word << 8 | capped(count))),
        ];
        let before = self.shown.replace(words.each_ref().map(|(_, value)| *value));
        for (i, (place, value)) in words.iter().enumerate() {
            if before.is_none_or(|before| before[i] != *value) {
                place.set(*value);
            }
        }
        if before.is_none() {
            super::machine::barrier();
            to.magic.set(super::handoff::IPA);
        }
    }
}
