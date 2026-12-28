//! Radio's driver: the modem and what its programs want (modem/), mobile data, and Wi-Fi, whose
//! own program runs on the modem too (wifi/). Radio's loop comes here often, from its one thread.
//!
//! The parts call each other. Outside code (the network stack, the exchange of keys) calls back in
//! the middle of something too. So each part has a cell of its own, and is held only for a moment.
use super::handoff::{self, Handoff, Wifi as WifiCounts};
use super::machine::{bytes, frequency, ticks};
use super::modem::crash::{self, End};
use super::modem::data::MobileData;
use super::modem::files::Files;
use super::modem::link::{Inbox, Link};
use super::modem::location::Location;
use super::modem::memshare::Memory;
use super::modem::network::{Network, Status, Wanted};
use super::modem::packets::Services;
use super::modem::rmtfs::{Storage, WINDOW};
use super::modem::rooms::Rooms;
use super::modem::signals::{self, Signals};
use super::modem::{Address, Radio};
use super::outside;
use super::report::{event, note, now_ms, page, Event};
use super::rpm::Rpm;
use super::scan::passive_scan::AccessPoint;
use super::shared::Shared;
use super::wifi::{self, firmware, firmware::Firmware, keys::Mail, State, Wifi};
use core::cell::{Cell, RefCell};

mod post;
mod show;

/// The copies of the modem's file systems, the firmware's files, and those the loader found.
const EFS: usize = 0xc6a0_0000;
const FS_BYTES: usize = 0x28_0000;
const FSC_BYTES: usize = 0x2_0000;
const FIRMWARE: usize = 0xc700_0000;
const FIRMWARE_BYTES: usize = 0x80_0000;
const FOUND: usize = 0xc6f2_0000;
const FOUND_BYTES: usize = 0xe_0000;
const WINDOW_BYTES: usize = 0x20_0000;

/// The mobile data path's supplies: on, or when to try again, in ms.
#[derive(Clone, Copy, PartialEq)]
enum Power {
    Off { retry: u64 },
    On,
}

/// The driver's large parts. All of them are zeros at first, and then take no place in the image.
pub struct Room {
    inbox: Inbox,
    files: Files,
    firmware: Firmware,
    packets: wifi::frames::Queue,
    message: [u8; wifi::LONGEST],
}
impl Room {
    pub const NONE: Self = Room {
        inbox: Inbox::NEW,
        files: Files::NEW,
        firmware: Firmware::NEW,
        packets: wifi::frames::EMPTY,
        message: [0; wifi::LONGEST],
    };
}

pub struct Driver {
    rpm: RefCell<Rpm>,
    // The way to the modem.
    link: RefCell<Link>,
    inbox: RefCell<&'static mut Inbox>,
    rooms: RefCell<Rooms>,
    signals: RefCell<Signals>,
    services: RefCell<Services>,
    /// What was said to it so far, and what it said.
    said: Said,
    end: RefCell<End>,
    // What its programs ask for.
    storage: RefCell<Storage<'static>>,
    memory: RefCell<Memory>,
    files: RefCell<&'static mut Files>,
    // What this side asks for.
    network: RefCell<Network>,
    location: RefCell<Location>,
    data: MobileData,
    data_power: Cell<Power>,
    // Wi-Fi.
    firmware: RefCell<&'static mut Firmware>,
    wifi: RefCell<Wifi>,
    mail: RefCell<Mail>,
    message: RefCell<&'static mut [u8; wifi::LONGEST]>,
}
struct Said {
    /// It was greeted, and heard of so many of this side's services.
    hello: Cell<bool>,
    services: Cell<usize>,
    /// Where it tells of its programs, and that it was asked to.
    notifier: Cell<Option<u32>>,
    listens: Cell<bool>,
    /// It asked which programs there are, told of one, and wanted to know when a packet was read.
    asked: Cell<bool>,
    told: Cell<bool>,
    confirms: Cell<bool>,
}
// SAFETY: Radio is one thread.
unsafe impl Sync for Driver {}

impl Driver {
    pub const fn new(room: &'static mut Room) -> Self {
        Driver {
            rpm: RefCell::new(Rpm::new()),
            link: RefCell::new(Link::NEW),
            inbox: RefCell::new(&mut room.inbox),
            rooms: RefCell::new(Rooms::NEW),
            signals: RefCell::new(Signals::NEW),
            services: RefCell::new(Services::NONE),
            said: Said {
                hello: Cell::new(false),
                services: Cell::new(0),
                notifier: Cell::new(None),
                listens: Cell::new(false),
                asked: Cell::new(false),
                told: Cell::new(false),
                confirms: Cell::new(false),
            },
            end: RefCell::new(End::NONE),
            storage: RefCell::new(Storage::NONE),
            memory: RefCell::new(Memory::NONE),
            files: RefCell::new(&mut room.files),
            network: RefCell::new(Network::NEW),
            location: RefCell::new(Location::NEW),
            data: MobileData::NEW,
            data_power: Cell::new(Power::Off { retry: 0 }),
            firmware: RefCell::new(&mut room.firmware),
            wifi: RefCell::new(Wifi::new(&mut room.packets)),
            mail: RefCell::new(Mail::EMPTY),
            message: RefCell::new(&mut room.message),
        }
    }

    /// What the loader left is whole. False: Radio has no modem.
    pub fn prepare(&self) -> bool {
        let page = page();
        if page.ready.get() != handoff::READY {
            return false;
        }
        let blob = |[at, size]: &[Shared<u32>; 2]| {
            let (at, size) = (at.get() as usize, size.get() as usize);
            let good = size != 0 && at < FIRMWARE_BYTES && size <= FIRMWARE_BYTES - at;
            good.then(|| bytes(FIRMWARE + at, size))
        };
        let [Some(factory), Some(program), Some(board), Some(country)] = page.blobs.each_ref().map(blob) else {
            return false;
        };
        let file = |i: usize| {
            let size = page.efs_bytes[i].get() as usize;
            let most = if i == 2 { FSC_BYTES } else { FS_BYTES };
            (1..=most).contains(&size).then(|| bytes(EFS + i * FS_BYTES, size))
        };
        let [Some(first), Some(second), Some(third)] = [0, 1, 2].map(file) else { return false };
        outside::seed(core::array::from_fn(|i| page.seed[i].get()));
        page.seed.iter().for_each(|byte| byte.set(0));
        clear(page);
        let mut storage = self.storage.borrow_mut();
        (storage.window, storage.files) = (bytes(WINDOW as usize, WINDOW_BYTES), [first, second, third, factory]);
        let mut files = self.files.borrow_mut();
        files.server.wifi = Some(program);
        files.server.take(&page.files, bytes(FOUND, FOUND_BYTES));
        self.firmware.borrow_mut().files = Some([country, board]);
        true
    }
    /// Speak to the modem. False if it does not answer.
    pub fn start(&self) -> bool {
        if page().ready.get() != handoff::READY {
            return false;
        }
        self.end.borrow().begin();
        self.show(now_ms());
        self.data.start(self);
        let mut link = self.link.borrow_mut();
        let Some(signals) = link.begin(signals::OURS) else { return false };
        self.signals.borrow_mut().begin(signals);
        link.open()
    }
    /// The headphones' amplifier gets its supply, or not.
    pub fn headphones(&self, on: bool) -> bool {
        self.rpm.borrow_mut().headphones(on)
    }

    /// What there is to do now for the modem and Wi-Fi.
    pub fn poll(&self) {
        outside::sound();
        let page = page();
        if !self.runs() {
            let mut end = self.end.borrow_mut();
            if end.wants() {
                end.look();
            }
            return;
        }
        page.poll_enter.set(page.poll_enter.get().wrapping_add(1));
        if self.stopped() {
            self.lost(crash::SIGNAL);
        } else {
            // The modem hears of all that goes in this step at its end.
            self.link.borrow_mut().wait();
            let step = self.step();
            self.link.borrow_mut().ring();
            match step {
                Ok(()) => self.wifi.borrow_mut().stay(),
                Err(Some(how)) => self.lost(how),
                Err(None) => self.lost(if page.modem_state.get() & 1 != 0 { crash::SIGNAL } else { crash::CHANNEL }),
            }
        }
        page.poll_exit.set(page.poll_enter.get());
    }
    /// The modem said with its signals that it stopped.
    fn stopped(&self) -> bool {
        let mut signals = self.signals.borrow_mut();
        let theirs = signals.due().then(|| self.link.borrow().item(signals::THEIRS)).flatten();
        theirs.is_some_and(|item| signals.look(item))
    }
    /// The modem is gone, and all that it had. It comes back with a restart of the phone.
    fn lost(&self, how: u32) {
        self.link.borrow_mut().close();
        self.end.borrow_mut().came(how);
        self.services.borrow_mut().clear();
        self.said.notifier.set(None);
        self.said.asked.set(false);
        self.said.told.set(false);
        self.location.borrow_mut().service(None);
        self.network.borrow_mut().lost();
        self.power(now_ms());
        self.data.lost(self);
        self.inbox.borrow_mut().clear();
        self.files.borrow_mut().restart();
        let mut firmware = self.firmware.borrow_mut();
        (firmware.at, firmware.stage) = (None, firmware::Stage::Failed);
        self.wifi.borrow_mut().lost();
        event(Event::ModemLost, how);
    }
    fn runs(&self) -> bool {
        self.link.borrow().runs()
    }

    // Mobile data.

    pub fn poll_mobile(&self) {
        let now = now_ms();
        self.network.borrow_mut().poll(now, self);
        self.rpm.borrow_mut().gpu(now);
        self.power(now);
        self.data.poll(self);
        self.show(now);
    }
    /// The data path gets its supplies while it is wanted.
    fn power(&self, now: u64) {
        let wanted = self.network.borrow().data();
        match (wanted, self.data_power.get()) {
            (Some(true), Power::Off { retry }) if now >= retry => {
                let on = self.rpm.borrow_mut().data_path(true);
                note("cell: IPA clock vote ", on as u64);
                self.data_power.set(if on { Power::On } else { Power::Off { retry: now + 2000 } });
                if on {
                    self.data.clock(true, self);
                }
            }
            (Some(false), Power::On) => {
                self.data.clock(false, self);
                self.rpm.borrow_mut().data_path(false);
                self.data_power.set(Power::Off { retry: 0 });
            }
            _ => {}
        }
    }
    /// How the mobile network is.
    pub fn status(&self) -> Status {
        self.network.borrow().status
    }
    pub fn want(&self, wanted: Wanted) {
        self.network.borrow_mut().want(wanted, self);
    }
    pub fn access_point(&self, name: &[u8], family: u8) {
        self.network.borrow_mut().access_point(name, family);
    }
    pub fn pin(&self, pin: &[u8]) {
        self.network.borrow_mut().pin(pin);
    }
    /// The way of the packets.
    pub fn data(&self) -> &MobileData {
        &self.data
    }
    pub fn send_mobile(&self, connection: u8, packet: &[u8]) -> bool {
        self.data.send(connection, packet, self)
    }

    /// An app wants to know where the phone is: `Location::query`.
    pub fn place(&self, app: u32) -> Option<Option<[u8; 16]>> {
        self.location.borrow_mut().query(app, ticks(), frequency())
    }

    // Wi-Fi.

    /// There is a Wi-Fi to speak of.
    pub fn available(&self) -> bool {
        self.runs() && self.firmware.borrow().stage != firmware::Stage::Failed
    }
    /// Something came that nobody looked at.
    pub fn ready(&self) -> bool {
        self.runs() && self.wifi.borrow().ready()
    }
    /// Look for networks, or see whether that is done: `Wifi::look`.
    pub fn look(&self, begin: bool) -> Option<bool> {
        if self.available() { self.wifi.borrow_mut().look(begin) } else { None }
    }
    pub fn looks(&self) -> bool {
        self.wifi.borrow().looks()
    }
    pub fn join(&self, ap: &AccessPoint, secret: &[u8; 32]) -> bool {
        self.runs() && self.wifi.borrow_mut().join(ap, secret)
    }
    pub fn state(&self) -> State {
        match self.wifi.borrow().state() {
            State::Joins | State::Up if !self.runs() => State::Lost,
            state => state,
        }
    }
    pub fn leave(&self) -> bool {
        self.wifi.borrow_mut().leave(self.runs(), &self.mail)
    }
    pub fn own(&self) -> wifi::Address {
        self.wifi.borrow().own()
    }
    pub fn send(&self, packet: &[u8]) -> bool {
        self.wifi.borrow_mut().send(packet)
    }
    /// The next packet: how long it is, 0 if there is none. None: there is no network.
    pub fn take(&self, to: &mut [u8]) -> Option<usize> {
        if self.wifi.borrow().online() && !self.wifi.borrow().has_packets() {
            self.poll();
        }
        let mut wifi = self.wifi.borrow_mut();
        if !wifi.online() {
            return None;
        }
        let Some(packet) = wifi.take() else { return Some(0) };
        to.get_mut(..packet.len())?.copy_from_slice(packet);
        Some(packet.len())
    }
    /// The exchange of keys has something for the access point, or for Wi-Fi's program.
    pub fn mail(&self) -> &RefCell<Mail> {
        &self.mail
    }
}

/// What the parts of the modem need of the rest.
impl Radio for Driver {
    fn note(&self, what: &str, detail: u64) {
        note(what, detail);
    }
    fn send(&self, from: u32, to: Address, message: &[u8]) -> bool {
        let mut link = self.link.borrow_mut();
        self.said.hello.get() && link.runs() && link.send_or_ask(from, to, message)
    }
    fn service(&self, service: u32) -> Option<Address> {
        self.services.borrow().find(service)
    }
    fn data_clock(&self, on: bool) {
        self.signals.borrow_mut().data_clock(on);
    }
    fn data_signal(&self) -> u32 {
        self.signals.borrow().theirs
    }
    fn data_power(&self) -> u32 {
        self.rpm.borrow().shown()
    }
    fn may_send(&self, bytes: usize) -> bool {
        outside::admit(bytes, true)
    }
    fn take(&self, connection: u8, packet: &[u8]) -> bool {
        outside::admit(packet.len(), false) && outside::packet(connection, packet)
    }
}

/// What this Radio counts begins at nothing.
fn clear(page: &Handoff) {
    // SAFETY: all of it is `Shared`, and as long as so many words.
    let counts = unsafe {
        let words = core::ptr::from_ref(&page.wifi).cast::<Shared<u32>>();
        core::slice::from_raw_parts(words, size_of::<WifiCounts>() / 4)
    };
    let more = [&page.wifi_head, &page.wifi_rekeys, &page.wifi_reason, &page.wifi_stop_failures, &page.poll_enter, &page.poll_exit];
    let modem = [&page.modem_sampled, &page.modem_state, &page.modem_changes];
    counts.iter().chain(more).chain(modem).for_each(|word| word.set(0));
}
