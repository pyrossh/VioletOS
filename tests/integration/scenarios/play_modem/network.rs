//! The mobile network's part of the driver alone, with a modem that answers at once. What the
//! modem says here is what real ones said.
use super::handoff::{self, Handoff};
use super::hex;
use super::modem::network::{Network, Sim, State, Wanted};
use super::modem::{Address, Radio};
use super::phone::network::{self as other, Card, Lists, ACCESS, CARD, CONNECTIONS, DEVICE, PROFILES};
use super::phone::{text, value};
use super::qmi::Message;
use std::cell::{Cell, RefCell};

const SERVICES: [u32; 5] = [2, 0xb, 0x24, 3, 1];

/// The way to the modem, and the modem.
#[derive(Default)]
struct Air {
    modem: RefCell<other::Network>,
    answers: RefCell<Vec<(u32, Vec<u8>)>>,
    there: Cell<u8>,
}
impl Radio for Air {
    fn note(&self, _: &str, _: u64) {}
    fn send(&self, from: u32, _: Address, message: &[u8]) -> bool {
        let answers = self.modem.borrow_mut().answer(from, message);
        self.answers.borrow_mut().extend(answers.into_iter().map(|answer| (from, answer)));
        true
    }
    fn service(&self, service: u32) -> Option<Address> {
        let place = SERVICES.iter().position(|known| *known == service)?;
        (self.there.get() >> place & 1 != 0).then_some(Address { node: 0, port: 0x2000 + service })
    }
    fn data_clock(&self, _: bool) {}
    fn data_signal(&self) -> u32 {
        0
    }
    fn data_power(&self) -> u32 {
        0
    }
    fn may_send(&self, _: usize) -> bool {
        true
    }
    fn take(&self, _: u8, _: &[u8]) -> bool {
        true
    }
}
struct Talk {
    air: Air,
    ours: Network,
    now: u64,
    page: &'static Handoff,
}
impl Talk {
    /// `services`: which of the modem's are there, a bit for each of `SERVICES`.
    fn with(services: u8, modem: other::Network) -> Self {
        let air = Air { modem: RefCell::new(modem), there: Cell::new(services), ..Air::default() };
        // SAFETY: the page is words that may be zero.
        Talk { air, ours: Network::NEW, now: 60_000, page: Box::leak(unsafe { Box::new_zeroed().assume_init() }) }
    }
    fn new(modem: other::Network) -> Self {
        Self::with(0x1f, modem)
    }
    fn pass(&mut self, ms: u64) {
        for _ in 0..ms / 50 {
            self.now += 50;
            for (port, answer) in self.air.answers.take() {
                self.ours.hear(port, &answer, self.now, &self.air);
            }
            self.ours.poll(self.now, &self.air);
        }
        self.ours.show(self.page, 0, self.now, &self.air);
    }
    fn on(&mut self) {
        self.ours.want(Wanted::On, &self.air);
    }
    fn gone(&mut self, place: usize) {
        self.air.there.set(self.air.there.get() & !(1 << place));
        self.ours.service(SERVICES[place], Address { node: 0, port: 0x2000 + SERVICES[place] }, false, &self.air);
    }
    fn count(&self, port: u32, id: u16, first: Option<u8>) -> usize {
        self.air.modem.borrow().count(port, id, first)
    }
    fn modem(&self) -> std::cell::RefMut<'_, other::Network> {
        self.air.modem.borrow_mut()
    }
}
fn text_of<const N: usize>(text: &super::text::Text<N>) -> &str {
    std::str::from_utf8(text.get()).unwrap()
}

#[test]
fn looking_reads_everything_and_changes_nothing() {
    let mut talk = Talk::new(other::Network::default());
    talk.pass(24_000);
    let status = &talk.ours.status;
    assert_eq!((status.state, status.wanted, text_of(&status.imei)), (State::Looking, Wanted::Look, "354999110011223"));
    assert_eq!((status.sim, status.sim_known, status.slot_used), (Sim::Ready, true, true));
    assert_eq!((text_of(&status.iccid), text_of(&status.imsi)), ("8901260021436587091", "310260123456789"));
    assert_eq!((text_of(&status.mcc), text_of(&status.mnc)), ("310", "260"));
    assert_eq!((status.profile_chosen, status.profile_fits, status.profiles), (true, true, 1));
    assert_eq!((status.registered, status.technology, status.signal.rsrp, status.bars), (1, 8, -92, 3));
    assert_eq!(status.up, 0);
    let active = [(DEVICE, 0x2e), (ACCESS, 0x33), (CONNECTIONS[0], 0xa2), (CONNECTIONS[1], 0xa2), (CONNECTIONS[0], 0x20)];
    assert_eq!(active.map(|(port, id)| talk.count(port, id, None)), [0; 5]);
    let shown = &talk.page.cell;
    assert_eq!((shown.magic.get(), shown.state.get(), shown.wds_up.get()), (handoff::CELL, State::Looking as u32, 0));
    assert_eq!((shown.flags.get() & 0x7f, shown.flags.get() & 0x1f00, text(&shown.imei)), (0x7f, 0x1f00, "354999110011223".into()));
}

#[test]
fn a_pin_and_a_network_with_ipv6_alone() {
    let mut talk = Talk::with(0x1b, other::Network { card: Card::Locked, ..Default::default() });
    // The network has no IPv4: it says so once, and is not asked again.
    talk.modem().refuses = |modem, port, m| (m.id == 0x20 && port == CONNECTIONS[1] && modem.family(port) == 4).then_some(14);
    talk.ours.access_point(b"fast.t-mobile.com", 46);
    talk.on();
    talk.pass(9_600);
    assert_eq!((talk.ours.status.sim, talk.ours.status.state), (Sim::Pin, State::Pin));
    talk.ours.pin(b"1234");
    talk.pass(24_000);
    let status = talk.ours.status;
    assert_eq!((status.sim, status.mode, status.state, status.up, status.refused), (Sim::Ready, 0, State::Online, 2, 0));
    assert_eq!((talk.count(DEVICE, 0x2e, Some(0)), talk.count(ACCESS, 0x33, None)), (1, 1));
    assert_eq!((status.mtu, status.v6.prefix, status.v6.address[15]), (1420, 64, 5));
    assert_eq!(status.v6.nat64.unwrap()[..3], [0x26, 0x07, 0x77]);
    talk.pass(36_000);
    assert_eq!(talk.count(CONNECTIONS[1], 0x20, None), 1);

    // Another access point, with IPv4 only: the first connection ends, and the other comes.
    talk.modem().refuses = |_, _, _| None;
    talk.modem().mtu = Some(1440);
    talk.ours.access_point(b"wholesale", 4);
    assert_eq!((talk.ours.status.up, talk.ours.status.v6.prefix, talk.ours.status.v6.nat64), (0, 0, None));
    talk.pass(21_000);
    let status = talk.ours.status;
    assert_eq!((talk.count(CONNECTIONS[0], 0x21, None), status.up, status.refused, status.mtu), (1, 1, 0, 1420));
    assert_eq!((status.v4.address, status.v4.gateway, status.v4.dns), (0x0a2b_0c01, 0x0a2b_0c02, [0x0808_0808, 0]));
    let started: Vec<_> = talk.modem().asked.iter().filter(|(_, m)| m[3] == 0x20 && m[4] == 0).map(|(_, m)| m.clone()).collect();
    assert_eq!(value(started.last().unwrap(), 0x14), Some(&b"wholesale"[..]));

    // The modem's programs end, one after the other.
    [4, 3, 0].into_iter().for_each(|place| talk.gone(place));
    let status = talk.ours.status;
    assert_eq!((status.up, status.v4.address, status.registered, status.mtu), (0, 0, 0, 0));
}

/// A modem that is switched off goes on the air only by way of another mode, wants the kinds of
/// settings in one byte, and has no card at first.
#[test]
fn a_modem_that_is_off_and_a_card_that_comes_later() {
    let modem = other::Network { mode: 3, card: Card::Broken, chosen: false, operator: 0x42, ..Default::default() };
    let mut talk = Talk::new(modem);
    talk.modem().refuses = |modem, port, m| match (port, m.id) {
        (DEVICE, 0x2e) => (modem.mode == 3 && m.values.clone().any(|v| v == (1, &[0]))).then_some(0x3c),
        (PROFILES, 0x22) => m.values.clone().all(|(number, value)| number != 1 || value.len() != 1).then_some(1),
        (PROFILES, 0x24) => m.values.clone().all(|(number, value)| number != 0x11 || value.len() != 1).then_some(1),
        _ => None,
    };
    talk.pass(6_000);
    let status = talk.ours.status;
    assert_eq!((status.mode, status.sim, status.slot_used, status.attached), (3, Sim::Failed, false, false));
    assert_eq!((status.profile_chosen, status.profiles), (false, 1));
    let shown = &talk.page.cell;
    // One is listed, it said so, and in the third way of asking.
    assert_eq!((shown.pdc_info.get() & 0xffff, shown.pdc_info.get() >> 18 & 1, shown.pdc_info.get() >> 21 & 7), (1, 1, 3));
    assert_eq!(shown.dms_cap_diag.get() & 0x80ff_ffff, 0x0082_8001);
    // Its mode changes by itself, and that is seen.
    talk.modem().mode = 1;
    talk.pass(6_000);
    assert_eq!(talk.ours.status.mode, 1);

    talk.modem().mode = 3;
    talk.on();
    talk.pass(15_000);
    // Refused at first, as it was no longer in the mode it had said.
    assert_eq!((talk.ours.status.mode, talk.count(DEVICE, 0x2e, Some(1)), talk.count(DEVICE, 0x2e, Some(0))), (0, 1, 2));
    assert_eq!(talk.count(CONNECTIONS[0], 0x20, None) + talk.count(CONNECTIONS[1], 0x20, None), 0, "no card yet");

    // The card comes, and the network has no IPv6 now.
    talk.modem().card = Card::Ready;
    talk.modem().refuses = |modem, port, m| (port >= CONNECTIONS[0] && m.id == 0x20 && modem.family(port) == 6).then_some(14);
    talk.pass(12_000);
    let status = talk.ours.status;
    assert_eq!((status.sim, status.slot_used, text_of(&status.mcc), text_of(&status.mnc)), (Sim::Ready, true, "310", "240"));
    assert_eq!((text_of(&status.apn), status.up, status.refused), ("fast.t-mobile.com", 1, 0));
    // An access point that has neither, and then one that has IPv6.
    talk.modem().refuses = |modem, port, m| (port >= CONNECTIONS[0] && m.id == 0x20 && modem.family(port) == 4).then_some(14);
    talk.ours.access_point(b"wholesale", 4);
    talk.pass(12_000);
    assert_eq!((talk.ours.status.up, talk.ours.status.refused), (0, 14));
    talk.ours.access_point(b"fast.t-mobile.com", 6);
    talk.pass(15_000);
    assert_eq!((talk.ours.status.up, talk.ours.status.refused), (2, 0));
}

#[test]
fn a_modem_that_stays_off_says_why() {
    let modem = other::Network { mode: 3, card: Card::Seen, ..Default::default() };
    let mut talk = Talk::with(7, modem);
    // This one reads only settings' kinds of four bytes.
    talk.modem().refuses = |_, port, m| match (port, m.id) {
        (DEVICE, 0x2e) => Some(0x1a),
        (PROFILES, 0x22) => m.values.clone().any(|(number, value)| !matches!(number, 1 | 0x10) || value.len() != 4).then_some(1),
        (PROFILES, 0x24) => m.values.clone().any(|(number, value)| !matches!(number, 0x10 | 0x11) || value.len() != 4).then_some(1),
        _ => None,
    };
    let why = [(1, vec![3]), (0x10, vec![2, 0]), (0x11, vec![1])];
    talk.modem().says.insert((DEVICE, 0x2d), why.to_vec());
    talk.on();
    talk.pass(20_000);
    let status = talk.ours.status;
    // The card is not ready, but says who it is.
    assert_eq!((status.mode, status.sim, status.state), (3, Sim::Present, State::Attaching));
    assert_eq!((status.iccid.get().len(), text_of(&status.imsi), text_of(&status.mnc)), (19, "310260123456789", "260"));
    assert_eq!((status.profile_chosen, status.profile_fits, status.profiles), (true, true, 1));
    let (shown, more) = (&talk.page.cell, &talk.page.cell_diagnosis);
    let mode = shown.dms_mode.get();
    assert_eq!((mode & 0xff, mode >> 16), (3, 0x1a));
    assert!(mode >> 8 & 0xff >= 1);
    // Which card, the program's state and lock, and its kind.
    assert_eq!(shown.sim_state.get(), Sim::Present as u32 | 1 << 8 | 2 << 20 | 2 << 24);
    assert_eq!((shown.pdc_info.get() >> 24, shown.pdc_info.get() >> 19 & 3), (0, 3));
    assert_eq!((more.offline_reason.get(), more.offline_reason_valid.get(), more.hw_restricted_mode.get(), more.imei_valid.get()), (2, 1, 1, 1));
    assert_eq!((shown.dms_band_cap.get(), shown.dms_lte_bands.get()), (0x3_ffff, 0x185a));
}

/// The phone's own modem: the first page of the settings only says that there are more.
#[test]
fn a_modem_with_settings_in_pages() {
    let mut talk = Talk::with(5, other::Network { mode: 3, lists: Lists::Pages, ..Default::default() });
    talk.modem().refuses = |modem, port, m| {
        let set = |mode: u8| port == DEVICE && m.id == 0x2e && m.values.clone().any(|v| v == (1, &[mode]));
        let tried = modem.count(DEVICE, 0x2e, Some(0));
        if set(1) { Some(0x3c) } else { (set(0) && tried == 1).then_some(0x34) }
    };
    talk.on();
    talk.pass(21_000);
    let several = |m: &Vec<u8>| m[3] == 0x24 && value(m, 0x12).is_some() && value(m, 0x11) == Some(&[1, 0, 0, 0]);
    assert_eq!(talk.modem().asked.iter().filter(|(port, m)| *port == PROFILES && several(m)).count(), 1);
    let status = talk.ours.status;
    assert_eq!((status.profiles, status.profile_fits, text_of(&status.profile)), (2, true, "TMO-USA-Commercial"));
    assert_eq!((status.mode, talk.count(DEVICE, 0x2e, Some(1)), talk.count(DEVICE, 0x2e, Some(0))), (0, 1, 2));
    assert_eq!(text(&talk.page.cell.pdc_label), "TMO-USA-Commercial");
}

/// The modem has no settings in use. That it said so stays, whatever it lists afterwards.
#[test]
fn a_refusal_stays_in_the_diagnosis() {
    let mut talk = Talk::with(5, other::Network { chosen: false, ..Default::default() });
    talk.pass(16_000);
    let shown = talk.page.cell.pdc_diag2.get();
    assert_eq!((shown & 0xff, shown >> 8 & 0xff, shown >> 19 & 1), (0x4a, 0x4a, 1));
    assert!(shown >> 24 >= 1);
}

#[test]
fn a_generation_for_each_connection() {
    let mut talk = Talk::new(other::Network::default());
    let first = talk.ours.status.generation;
    talk.ours.access_point(b"wholesale", 4);
    let second = talk.ours.status.generation;
    talk.ours.access_point(b"wholesale", 4);
    assert!(first != 0 && first != second && talk.ours.status.generation == second);
    // The largest packet: as the network says, but not more than gets through.
    for (says, mtu) in [(None, 1420), (Some(1500), 1420), (Some(1380), 1380), (Some(500), 1420)] {
        let mut talk = Talk::with(0x1b, other::Network { mtu: says, ..Default::default() });
        talk.on();
        talk.pass(12_000);
        assert_eq!((talk.ours.status.up, talk.ours.status.mtu, talk.page.cell.mtu.get()), (3, mtu, mtu as u32));
    }
}

#[test]
fn how_fast_and_on_which_band() {
    let mut talk = Talk::new(other::Network::default());
    talk.on();
    talk.pass(24_000);
    let shown = &talk.page.cell;
    let signal = talk.ours.status.signal;
    assert_eq!((signal.rsrp, signal.rsrq, signal.snr, signal.rssi), (-92, -8, 160, -69));
    assert_eq!((shown.rsrp_dbm.get() as i32, shown.rf_qual_diag.get()), (-92, 160 << 16 | 0xf8bb));
    let band = |talk: &Talk| talk.ours.status.band.map(|band| (band.number, band.name, band.channel, band.width));
    assert_eq!(band(&talk), Some((66, 161, 66786, 200)));
    assert_eq!((shown.lte_band_info.get(), shown.lte_bw_flags.get(), shown.lte_earfcn.get()), (66 | 161 << 16, 200 | 3 << 8, 66786));
    let rates = [25_000_000, 75_000_000, 50_000_000, 150_000_000];
    assert_eq!(talk.ours.status.rate, Some(rates));
    assert_eq!([&shown.wds_cur_tx_bps, &shown.wds_cur_rx_bps, &shown.wds_max_tx_bps, &shown.wds_max_rx_bps].map(|rate| rate.get()), rates);

    // Another way to say it: only the rates of now, and the channel in two bytes or four, among
    // other technologies.
    let bands = [
        (vec![(1, hex("01 08 7900 7e04"))], (2, 121, 1150)),
        (vec![(1, hex("02 0c c800 3412 08 a100 ffff")), (0x11, hex("02 0c c800 78563412 08 a100 e2040100")), (0x12, hex("02 0c 05000000 08 05000000"))], (66, 161, 66786)),
        (vec![(0x11, hex("01 08 a800 800c0100")), (1, hex("01 08 a800 ffff")), (0x12, hex("01 08 03000000"))], (71, 168, 68736)),
    ];
    talk.modem().says.insert((CONNECTIONS[0], 0x23), vec![(1, [12_345_678u32, 87_654_321].map(u32::to_le_bytes).concat())]);
    for (says, expected) in bands {
        talk.modem().says.insert((ACCESS, 0x31), says);
        talk.pass(6_000);
        assert_eq!(band(&talk).map(|(number, name, channel, _)| (number, name, channel)), Some(expected));
    }
    assert_eq!(band(&talk).unwrap().3, 100);
    assert_eq!(talk.ours.status.rate, Some([12_345_678, 87_654_321, 0, 0]));
    talk.gone(4);
    assert_eq!(talk.ours.status.rate, None);
    talk.gone(3);
    assert!(talk.ours.status.band.is_none());
}

#[test]
fn an_operators_name_in_many_ways() {
    let mut talk = Talk::with(8, other::Network::default());
    let names = [
        (b"T-Mobile".to_vec(), "T-Mobile"),
        // Packed as in short messages: 7 bits a letter.
        (hex("d456f32d4eb3cb"), "T-Mobile"),
        (hex("d6b23cad7fbb01"), "Verizon"),
        (hex("41aa890a"), "AT&T"),
        // Two bytes a letter, in both orders.
        (b"T-Mobile".iter().flat_map(|c| [0, *c]).collect(), "T-Mobile"),
        (b"Orange".iter().flat_map(|c| [*c, 0]).collect(), "Orange"),
        (b"Name\0\0".to_vec(), "Name"),
    ];
    let serving = |name: &[u8]| {
        let name = [&310u16.to_le_bytes()[..], &260u16.to_le_bytes(), &[name.len() as u8], name].concat();
        vec![(1, vec![1, 1, 1, 0, 1, 8]), (0x10, vec![1]), (0x12, name)]
    };
    for (name, expected) in names {
        talk.modem().says.insert((ACCESS, 0x24), serving(&name));
        talk.pass(3_000);
        let status = &talk.ours.status;
        assert_eq!((text_of(&status.operator), status.registered, status.attached, status.roaming), (expected, 1, true, false));
    }
    // 2 for the packets is "not attached".
    talk.modem().says.insert((ACCESS, 0x24), vec![(1, vec![0, 2, 2, 0, 0, 0]), (0x10, vec![0])]);
    talk.pass(3_000);
    let status = talk.ours.status;
    assert_eq!((status.registered, status.attached, status.roaming, status.bars), (0, false, true, 0));
}

/// A card with two programs: the second is the phone's. Its place is said in three ways.
#[test]
fn a_card_with_several_programs() {
    let programs = "01 01 00000000 02 05010200030002a001 00 03030a 000000 02070200030002a002 00 03030a 000000";
    for first in ["ffff", "0100", "0001"] {
        let mut talk = Talk::with(2, other::Network::default());
        let status = hex(&format!("{first} ffffffffffff {programs}"));
        talk.modem().says.insert((CARD, 0x2f), vec![(0x10, status)]);
        talk.pass(3_000);
        assert_eq!((talk.ours.status.sim, talk.page.cell.sim_state.get() >> 24), (Sim::Ready, 2), "{first}");
    }
}

/// Messages that are cut off, or that nobody asked for, change nothing.
#[test]
fn answers_that_make_no_sense() {
    let mut talk = Talk::new(other::Network { mode: 3, ..Default::default() });
    talk.modem().says.insert((DEVICE, 0x20), vec![(1, vec![0; 8])]);
    talk.modem().says.insert((DEVICE, 0x31), vec![(1, vec![])]);
    talk.pass(10_000);
    let shown = talk.page.cell.dms_cap_diag.get();
    assert_eq!(shown, 0x7fff, "neither is known");
    let before = talk.ours.status;
    let good = super::phone::message(2, 0x7777, 0x2d, &[super::phone::GOOD, (1, &[5])]);
    for message in [&good[..], &good[..good.len() - 1], &good[..3], &[]] {
        talk.ours.hear(DEVICE, message, talk.now, &talk.air);
    }
    assert_eq!((talk.ours.status.mode, talk.ours.status.generation), (before.mode, before.generation));
    assert!(Message::exactly(&good).is_some());
}
