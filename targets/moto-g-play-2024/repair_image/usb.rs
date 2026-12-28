//! The repair images' cable: the phone as a USB 2 device, 1209:0001, that is polled, with nothing
//! but requests on endpoint 0. Whoever is on the other end reads what the image says (0x51), and
//! what else the image answers itself (`Requests`). The bootloader left the PHY and the clocks on.
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_volatile};

/// The phone under it: its registers, by their offset from the controller's, and its clock.
pub trait Machine {
    fn get(&self, register: usize) -> u32;
    /// After everything that was written before it, and before what is written next.
    fn put(&self, register: usize, value: u32);
    /// What the controller wrote is there to read.
    fn barrier(&self);
    fn now(&self) -> u64;
    fn hz(&self) -> u64;
    fn restart(&self) -> !;
}

/// What one of the images answers.
pub trait Requests {
    /// What it is called: a tool on the computer knows its session by this.
    const PRODUCT: &'static str;
    /// 4 KiB of what the image shows.
    fn read(&mut self, block: u32, out: &mut [u8; BLOCK]) -> bool;
    /// Whether the phone may restart now.
    fn restart(&mut self, request: &Request) -> bool;
}
pub const BLOCK: usize = 4096;

/// A request, as the USB standard has it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Request {
    pub kind: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}
/// Vendor requests, to the phone and from it.
pub const WRITE: u8 = 0x40;
pub const READ: u8 = 0xc0;
const LOG: [u8; 2] = [0x51, 0x52];
const SHOW: u8 = 0x60;
pub const RESTART_TO_BOOTLOADER: u8 = 0x5e;
pub const RESTART: u8 = 0x5f;

// The controller's registers (the DWC3 databook's names).
const GCTL: usize = 0xc110;
const GSNPSID: usize = 0xc120;
const GUSB2PHYCFG: usize = 0xc200;
const GUSB3PIPECTL: usize = 0xc2c0;
const GEVNTADRLO: usize = 0xc400;
const GEVNTADRHI: usize = 0xc404;
const GEVNTSIZ: usize = 0xc408;
const GEVNTCOUNT: usize = 0xc40c;
const DCFG: usize = 0xc700;
const DCTL: usize = 0xc704;
const DEVTEN: usize = 0xc708;
const DSTS: usize = 0xc70c;
const DALEPENA: usize = 0xc720;
/// Each endpoint's parameters 2, 1 and 0, and its command.
const DEPCMD: usize = 0xc800;
const RUN: u32 = 1 << 31;
const CORE_RESET: u32 = 1 << 30;
const HALTED: u32 = 1 << 22;
const ADDRESS: u32 = 0x7f << 3;
// Qualcomm's wrapper: what the controller is told about the cable's voltage.
const GENERAL: usize = 0xf_8808;
const HS_PHY_CTRL: usize = 0xf_8810;
const SS_PHY_CTRL: usize = 0xf_8830;

// Commands for an endpoint.
const CONFIGURE: u32 = 1;
const RESOURCES: u32 = 2;
const STALL: u32 = 4;
const CLEAR_STALL: u32 = 5;
const START_TRANSFER: u32 = 6;
const END_TRANSFER: u32 = 8 | 1 << 11;
const NEW_CONFIGURATION: u32 = 9;
const BUSY: u32 = 1 << 10;
/// A command that the controller never finished.
const NO_ANSWER: u32 = u32::MAX;

// Transfer blocks: what a control one is.
const SETUP_PACKET: u32 = 2;
const STATUS_ALONE: u32 = 3;
const STATUS_AFTER_DATA: u32 = 4;
const CONTROL_DATA: u32 = 5;

/// Endpoint 0, out and in: numbers 0 and 1 to the controller.
const OUT: usize = 0;
const IN: usize = 1;

const DEVICE: [u8; 18] = [18, 1, 0, 2, 0xff, 0, 0, 64, 0x09, 0x12, 1, 0, 0, 1, 1, 2, 3, 1];
const CONFIGURATION: [u8; 18] = [9, 2, 18, 0, 1, 1, 0, 0xc0, 50, 9, 4, 0, 0, 0, 0xff, 0, 0, 0];
const QUALIFIER: [u8; 10] = [10, 6, 0, 2, 0xff, 0, 0, 64, 1, 0];
const LANGUAGES: [u8; 4] = [4, 3, 0x09, 0x04];

const EVENTS: usize = 1024;
/// What the controller reads and writes by itself.
#[repr(C, align(4096))]
pub struct Shared {
    events: [u32; EVENTS],
    data: [u8; BLOCK],
    setup: Aligned<[u8; 64]>,
    blocks: Aligned<[[u32; 4]; 2]>,
}
#[repr(C, align(64))]
struct Aligned<T>(T);
/// All that was said.
pub struct Log {
    text: [u8; 65535],
    length: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    /// Waiting for a request.
    Idle,
    Sending,
    /// A request without data: its status stage is still to come.
    Accepted,
    /// Sent; the computer's status stage is still to come.
    Sent,
}
pub struct Usb<M, R> {
    machine: M,
    pub image: R,
    shared: Shared,
    log: Log,
    event: usize,
    stage: Stage,
    /// How long the answer is, and how much was asked for.
    length: u32,
    asked: u32,
    /// Each direction's transfer: its number, and whether it is under way.
    resources: [u32; 2],
    active: [bool; 2],
    restarting: bool,
    /// There is a cable to say something on.
    pub live: bool,
}
impl<M: Machine, R: Requests> Usb<M, R> {
    pub const fn new(machine: M, image: R) -> Self {
        Usb {
            machine,
            image,
            shared: Shared { events: [0; EVENTS], data: [0; BLOCK], setup: Aligned([0; 64]), blocks: Aligned([[0; 4]; 2]) },
            log: Log { text: [0; 65535], length: 0 },
            event: 0,
            stage: Stage::Idle,
            length: 0,
            asked: 0,
            resources: [0; 2],
            active: [false; 2],
            restarting: false,
            live: false,
        }
    }

    // ---- What it says ----

    pub fn say(&mut self, text: &[u8]) {
        for &byte in text {
            if let Some(place) = self.log.text.get_mut(self.log.length) {
                *place = byte;
                self.log.length += 1;
            }
        }
    }
    pub fn hex(&mut self, value: u64) {
        self.say(b"0x");
        let digits = (67 - (value | 1).leading_zeros()) / 4;
        for i in (0..digits).rev() {
            self.say(&[b"0123456789abcdef"[(value >> (i * 4)) as usize & 15]]);
        }
    }
    /// A line, and time for the computer to read it.
    pub fn line(&mut self, text: &[u8], value: u64) {
        self.say(text);
        self.hex(value);
        self.say(b"\n");
        self.serve(self.hz() / 90);
    }
    /// The controller, for the first lines.
    pub fn describe(&mut self) {
        for (name, register) in [("DWC3 GSNPSID=", GSNPSID), (" GCTL=", GCTL), (" DSTS=", DSTS)] {
            self.say(name.as_bytes());
            self.hex(self.machine.get(register).into());
        }
        self.say(b"\n");
    }

    // ---- Time ----

    pub fn hz(&self) -> u64 {
        match self.machine.hz() {
            0 => 19_200_000,
            hz => hz,
        }
    }
    /// Answer the computer for so many ticks.
    pub fn serve(&mut self, ticks: u64) {
        let until = self.machine.now() + ticks;
        while self.machine.now() < until {
            self.poll();
        }
    }
    /// Leave the cable, and start the phone again.
    pub fn restart(&mut self) -> ! {
        self.change(DCTL, RUN, 0);
        // The computer must see that it is gone.
        let until = self.machine.now() + self.hz() / 4;
        while self.machine.now() < until {}
        self.machine.restart()
    }

    // ---- The controller ----

    fn change(&self, register: usize, mask: u32, value: u32) {
        self.machine.put(register, self.machine.get(register) & !mask | value);
    }
    fn wait(&self, turns: u32, register: usize, mask: u32, value: u32) {
        for _ in 0..turns {
            if self.machine.get(register) & mask == value {
                break;
            }
        }
    }
    fn command(&self, endpoint: usize, command: u32, parameters: [u32; 3]) -> u32 {
        let at = DEPCMD + endpoint * 16;
        let [first, second, third] = parameters;
        for (i, value) in [third, second, first, command | BUSY].into_iter().enumerate() {
            self.machine.put(at + i * 4, value);
        }
        (0..1_000_000).map(|_| self.machine.get(at + 12)).find(|answer| answer & BUSY == 0).unwrap_or(NO_ANSWER)
    }
    /// Packets of so many bytes; an endpoint that is there already is changed.
    fn configure(&self, packet: u32, change: bool) {
        for endpoint in [OUT, IN] {
            let events = 1 << 8 | 1 << 10;
            self.command(endpoint, CONFIGURE, [packet << 3 | (change as u32) << 31, events | (endpoint as u32) << 25, 0]);
        }
    }
    /// Set the controller up from the start, and be there for the computer.
    pub fn start(&mut self) {
        self.change(DCTL, RUN, 0);
        self.wait(100_000, DSTS, HALTED, HALTED);
        self.machine.put(DCTL, CORE_RESET);
        self.wait(1_000_000, DCTL, CORE_RESET, 0);
        // A device, whose clock and PHYs do not sleep.
        self.change(GCTL, 3 << 12, 2 << 12 | 1);
        self.change(GUSB2PHYCFG, 1 << 6, 0);
        self.change(GUSB3PIPECTL, 1 << 17, 0);
        // There is voltage, whatever the PHY thinks.
        for (name, register) in [("QSCRATCH before: HS_PHY=", HS_PHY_CTRL), (" SS_PHY=", SS_PHY_CTRL), (" GEN=", GENERAL)] {
            self.say(name.as_bytes());
            self.hex(self.machine.get(register).into());
        }
        self.say(b"\n");
        self.change(HS_PHY_CTRL, 0, 1 << 20 | 1 << 28);
        self.change(SS_PHY_CTRL, 0, 1 << 24);

        let events = addr_of!(self.shared.events) as u64;
        self.machine.put(GEVNTADRLO, events as u32);
        self.machine.put(GEVNTADRHI, (events >> 32) as u32);
        self.machine.put(GEVNTSIZ, (EVENTS * 4) as u32);
        let old = self.machine.get(GEVNTCOUNT) & 0xffff;
        if old != 0 {
            self.machine.put(GEVNTCOUNT, old);
        }
        self.event = 0;

        // High speed; the events are: gone, reset, connected.
        self.machine.put(DCFG, 1 << 17);
        self.machine.put(DEVTEN, 7);
        self.command(OUT, NEW_CONFIGURATION, [0; 3]);
        self.configure(64, false);
        self.command(OUT, RESOURCES, [1, 0, 0]);
        self.command(IN, RESOURCES, [1, 0, 0]);
        self.machine.put(DALEPENA, 3);
        self.idle();
        self.change(DCTL, 0, RUN);
        self.live = true;
    }

    // ---- Endpoint 0 ----

    fn transfer(&mut self, endpoint: usize, address: u64, length: u32, kind: u32) {
        let block = addr_of_mut!(self.shared.blocks.0[endpoint]);
        // Owned by the controller, the last, whole or short, with an event.
        let control = 1 | 1 << 1 | 1 << 10 | 1 << 11 | kind << 4;
        // SAFETY: the block is this one's, and the controller has none under way in this direction.
        unsafe { write_volatile(block, [address as u32, (address >> 32) as u32, length, control]) };
        self.machine.barrier();
        let block = block as u64;
        let answer = self.command(endpoint, START_TRANSFER, [(block >> 32) as u32, block as u32, 0]);
        self.resources[endpoint] = answer >> 16 & 0x7f;
        self.active[endpoint] = true;
    }
    fn end(&mut self, endpoint: usize) {
        if self.active[endpoint] {
            self.command(endpoint, END_TRANSFER | self.resources[endpoint] << 16, [0; 3]);
            self.active[endpoint] = false;
        }
    }
    /// Wait for the next request.
    fn idle(&mut self) {
        self.stage = Stage::Idle;
        self.transfer(OUT, addr_of!(self.shared.setup) as u64, 8, SETUP_PACKET);
    }
    fn data(&self) -> u64 {
        addr_of!(self.shared.data) as u64
    }
    /// Send so much of `data`.
    fn send(&mut self, length: usize) {
        self.length = length as u32;
        self.stage = Stage::Sending;
        self.transfer(IN, self.data(), self.length, CONTROL_DATA);
    }
    fn descriptor(&mut self, kind: u8, number: u8) -> usize {
        let text = match (kind, number) {
            (1, _) => return self.copy(&DEVICE),
            (2, _) => return self.copy(&CONFIGURATION),
            (6, _) => return self.copy(&QUALIFIER),
            (3, 0) => return self.copy(&LANGUAGES),
            (3, 1) => "VioletOS",
            (3, 2) => R::PRODUCT,
            (3, 3) => "FOGONA01",
            _ => return 0,
        };
        let length = 2 + text.len() * 2;
        self.shared.data[..2].copy_from_slice(&[length as u8, 3]);
        for (place, byte) in self.shared.data[2..].chunks_exact_mut(2).zip(text.bytes()) {
            place.copy_from_slice(&[byte, 0]);
        }
        length
    }
    fn copy(&mut self, from: &[u8]) -> usize {
        self.shared.data[..from.len()].copy_from_slice(from);
        from.len()
    }
    fn request(&mut self) {
        // SAFETY: the controller has written it, and does not again before `idle`.
        let [kind, request, a, b, c, d, e, f] = unsafe { read_volatile(addr_of!(self.shared.setup).cast::<[u8; 8]>()) };
        let r = Request { kind, request, value: u16::from_le_bytes([a, b]), index: u16::from_le_bytes([c, d]), length: u16::from_le_bytes([e, f]) };
        let asked = usize::from(r.length);
        self.length = 0;
        self.asked = r.length.into();
        match (kind & 0x60, request) {
            // Its address: from the status stage on. And its one configuration.
            (0, 5) => self.change(DCFG, ADDRESS, u32::from(r.value & 0x7f) << 3),
            (0, 9) => {}
            (0, 6) => {
                let length = self.descriptor((r.value >> 8) as u8, r.value as u8);
                if length != 0 {
                    return self.send(length.min(asked));
                }
                return self.refuse();
            }
            // How it is: it has power of its own.
            (0, 0) if asked == 2 => {
                self.copy(&[1, 0]);
                return self.send(2);
            }
            (0x40, SHOW) if kind == READ && asked == BLOCK && self.image.read(u32::from(r.index) << 16 | u32::from(r.value), &mut self.shared.data) => {
                return self.send(BLOCK);
            }
            (0x40, _) if LOG.contains(&request) => {
                let said = &self.log.text[..self.log.length];
                let said = said.get(usize::from(r.value) * 256..).unwrap_or(&[]);
                let length = said.len().min(asked).min(BLOCK);
                self.shared.data[..length].copy_from_slice(&said[..length]);
                return self.send(length);
            }
            (0x40, RESTART | RESTART_TO_BOOTLOADER) if self.image.restart(&r) => self.restarting = true,
            _ => return self.refuse(),
        }
        self.stage = Stage::Accepted;
    }
    fn refuse(&mut self) {
        self.command(OUT, STALL, [0; 3]);
        self.idle();
    }

    /// What has happened since the last call.
    pub fn poll(&mut self) {
        let mut bytes = self.machine.get(GEVNTCOUNT) & 0xfffc;
        while bytes >= 4 {
            self.machine.barrier();
            // SAFETY: the controller has written it, and the count says so.
            let event = unsafe { read_volatile(addr_of!(self.shared.events[self.event])) };
            self.event = (self.event + 1) % EVENTS;
            self.machine.put(GEVNTCOUNT, 4);
            bytes -= 4;
            if event & 1 != 0 {
                self.device_event(event >> 8 & 15);
            } else {
                self.endpoint_event((event >> 1 & 31) as usize, event >> 6 & 15, event >> 12 & 3);
            }
        }
    }
    fn device_event(&mut self, kind: u32) {
        match kind {
            // Reset by the computer.
            1 => {
                self.end(IN);
                if self.stage != Stage::Idle {
                    self.end(OUT);
                }
                self.change(DCFG, ADDRESS, 0);
                self.command(OUT, CLEAR_STALL, [0; 3]);
                if !self.active[OUT] {
                    self.idle();
                }
            }
            // Connected, at some speed.
            2 => self.configure(if self.machine.get(DSTS) & 7 == 4 { 512 } else { 64 }, true),
            _ => {}
        }
    }
    fn endpoint_event(&mut self, endpoint: usize, kind: u32, status: u32) {
        match (kind, endpoint, self.stage) {
            // A transfer has ended.
            (1, ..) => {
                if let Some(active) = self.active.get_mut(endpoint) {
                    *active = false;
                }
                match (endpoint, self.stage) {
                    (OUT, Stage::Idle) => self.request(),
                    // Shorter than asked, and it fills its last packet: an empty one ends it, or
                    // the computer waits for the rest.
                    (IN, Stage::Sending) if self.length != 0 && self.length < self.asked && self.length % 64 == 0 => self.send(0),
                    (IN, Stage::Sending) => self.stage = Stage::Sent,
                    (IN, Stage::Accepted) | (OUT, Stage::Sent) if self.restarting => self.restart(),
                    (IN, Stage::Accepted) | (OUT, Stage::Sent) => self.idle(),
                    _ => {}
                }
            }
            // The computer waits for a status stage.
            (3, IN, Stage::Accepted) if status == 2 => self.transfer(IN, self.data(), 0, STATUS_ALONE),
            (3, OUT, Stage::Sent) if status == 2 => self.transfer(OUT, self.data(), 0, STATUS_AFTER_DATA),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};

    /// The controller, and a computer that asks one request after the other.
    #[derive(Default)]
    struct Controller {
        registers: RefCell<HashMap<usize, u32>>,
        /// The blocks under way, out and in.
        blocks: Cell<[Option<[u32; 4]>; 2]>,
        events: RefCell<VecDeque<u32>>,
        written: Cell<usize>,
        now: Cell<u64>,
        stalls: Cell<u32>,
        got: RefCell<Vec<u8>>,
        packets: RefCell<Vec<u32>>,
    }
    impl Machine for Controller {
        fn get(&self, register: usize) -> u32 {
            let at = |r| self.registers.borrow().get(&r).copied().unwrap_or(0);
            match register {
                GEVNTCOUNT => {
                    self.now.set(self.now.get() + 1);
                    let Some(event) = self.events.borrow_mut().pop_front() else { return 0 };
                    let ring = (u64::from(at(GEVNTADRHI)) << 32 | u64::from(at(GEVNTADRLO))) as *mut u32;
                    // SAFETY: the ring it was given.
                    unsafe { ring.add(self.written.get() % EVENTS).write_volatile(event) };
                    self.written.set(self.written.get() + 1);
                    4
                }
                DSTS => HALTED | 4,
                DCTL => at(DCTL) & !CORE_RESET,
                _ => at(register) & if register >= DEPCMD { !BUSY } else { u32::MAX },
            }
        }
        fn put(&self, register: usize, value: u32) {
            self.registers.borrow_mut().insert(register, value);
            if !(DEPCMD..DEPCMD + 32).contains(&register) || register % 16 != 12 {
                return;
            }
            let endpoint = (register - DEPCMD) / 16;
            let parameter = |i: usize| u64::from(self.registers.borrow()[&(register - 4 * i)]);
            match value & 15 {
                START_TRANSFER => {
                    let block = (parameter(1) << 32 | parameter(2)) as *const [u32; 4];
                    let mut blocks = self.blocks.get();
                    assert!(blocks[endpoint].is_none(), "one at a time in each direction");
                    // SAFETY: the block it was given, and the data that is in it.
                    blocks[endpoint] = Some(unsafe { block.read_volatile() });
                    let [low, high, length, kind] = blocks[endpoint].unwrap();
                    if endpoint == IN && kind >> 4 & 63 == CONTROL_DATA {
                        let from = (u64::from(high) << 32 | u64::from(low)) as *const u8;
                        self.got.borrow_mut().extend(unsafe { std::slice::from_raw_parts(from, length as usize) });
                        self.packets.borrow_mut().push(length);
                    }
                    self.blocks.set(blocks);
                }
                STALL => self.stalls.set(self.stalls.get() + 1),
                _ => {}
            }
        }
        fn barrier(&self) {}
        fn now(&self) -> u64 {
            self.now.set(self.now.get() + 1);
            self.now.get()
        }
        fn hz(&self) -> u64 {
            90
        }
        fn restart(&self) -> ! {
            panic!("the phone restarts")
        }
    }
    struct Image;
    impl Requests for Image {
        const PRODUCT: &'static str = "VioletOS Test";
        fn read(&mut self, block: u32, out: &mut [u8; BLOCK]) -> bool {
            out.fill(block as u8);
            block < 0x2_0000
        }
        fn restart(&mut self, r: &Request) -> bool {
            r.kind == WRITE && r.request == RESTART
        }
    }
    type Phone = Box<Usb<Controller, Image>>;
    fn phone() -> Phone {
        let mut usb = Box::new(Usb::new(Controller::default(), Image));
        usb.start();
        usb
    }
    fn complete(usb: &mut Phone, endpoint: usize) {
        let mut blocks = usb.machine.blocks.get();
        assert!(blocks[endpoint].take().is_some(), "nothing is under way");
        usb.machine.blocks.set(blocks);
        usb.machine.events.borrow_mut().push_back((endpoint as u32) << 1 | 1 << 6);
        usb.poll();
    }
    fn status(usb: &mut Phone, endpoint: usize) {
        usb.machine.events.borrow_mut().push_back((endpoint as u32) << 1 | 3 << 6 | 2 << 12);
        usb.poll();
        complete(usb, endpoint);
    }
    /// What the phone answers, or None when it refuses.
    fn ask(usb: &mut Phone, kind: u8, request: u8, value: u16, index: u16, length: u16) -> Option<Vec<u8>> {
        let [low, high, 8, _] = usb.machine.blocks.get()[OUT].expect("it waits for a request") else { panic!("not for one") };
        let (value, index, size) = (value.to_le_bytes(), index.to_le_bytes(), length.to_le_bytes());
        let packet = [kind, request, value[0], value[1], index[0], index[1], size[0], size[1]];
        // SAFETY: where the phone wants its request.
        unsafe { ((u64::from(high) << 32 | u64::from(low)) as *mut [u8; 8]).write_volatile(packet) };
        let before = usb.machine.stalls.get();
        usb.machine.got.borrow_mut().clear();
        usb.machine.packets.borrow_mut().clear();
        complete(usb, OUT);
        if usb.machine.stalls.get() != before {
            return None;
        }
        if kind & 0x80 == 0 {
            status(usb, IN);
        } else {
            while usb.machine.blocks.get()[IN].is_some() {
                complete(usb, IN);
            }
            status(usb, OUT);
        }
        Some(usb.machine.got.take())
    }

    #[test]
    fn a_computer_finds_out_what_it_is() {
        let mut usb = phone();
        assert_eq!(ask(&mut usb, 0x80, 6, 0x100, 0, 8), Some(DEVICE[..8].to_vec()));
        assert_eq!(ask(&mut usb, 0, 5, 77, 0, 0), Some(vec![]));
        assert_eq!(usb.machine.get(DCFG) & ADDRESS, 77 << 3);
        let name: Vec<u8> = ask(&mut usb, 0x80, 6, 0x302, 0x409, 255).unwrap();
        assert_eq!((name[0], name[1]), (28, 3));
        assert_eq!(name[2..].iter().step_by(2).copied().collect::<Vec<_>>(), b"VioletOS Test");
        assert_eq!(ask(&mut usb, 0x80, 6, 0x304, 0x409, 255), None);
        assert_eq!(ask(&mut usb, 0, 9, 1, 0, 0), Some(vec![]));
        assert_eq!(ask(&mut usb, 0x80, 0, 0, 0, 2), Some(vec![1, 0]));
        // A reset takes its address away.
        usb.machine.events.borrow_mut().push_back(1 | 1 << 8);
        usb.poll();
        assert_eq!(usb.machine.get(DCFG) & ADDRESS, 0);
        assert!(ask(&mut usb, 0x80, 6, 0x200, 0, 9).is_some());
    }
    #[test]
    fn it_shows_its_blocks_and_nothing_beyond() {
        let mut usb = phone();
        assert_eq!(ask(&mut usb, READ, SHOW, 7, 1, 4096), Some(vec![7; 4096]));
        assert_eq!(ask(&mut usb, READ, SHOW, 7, 2, 4096), None);
        // Whole blocks, and only to read.
        assert_eq!(ask(&mut usb, READ, SHOW, 7, 1, 512), None);
        assert_eq!(ask(&mut usb, WRITE, SHOW, 7, 1, 4096), None);
    }
    #[test]
    fn what_it_said_can_be_read_in_parts() {
        let mut usb = phone();
        usb.log.length = 0;
        usb.line(b"reset result ", 0x1f0);
        usb.line(b"", 0);
        usb.say(&[b'x'; 233]);
        assert_eq!(usb.log.length, 256);
        assert!(ask(&mut usb, READ, 0x51, 0, 0, 100).unwrap().starts_with(b"reset result 0x1f0\n0x0\nxxx"));
        // Four whole packets of what could be more: an empty one says that it was all.
        assert_eq!(ask(&mut usb, READ, 0x51, 0, 0, 4096).unwrap().len(), 256);
        assert_eq!(*usb.machine.packets.borrow(), [256, 0]);
        assert_eq!(ask(&mut usb, READ, 0x51, 0, 0, 256).unwrap().len(), 256);
        assert_eq!(*usb.machine.packets.borrow(), [256]);
        assert_eq!(ask(&mut usb, READ, 0x51, 1, 0, 4096), Some(vec![]));
        for _ in 0..300 {
            usb.say(&[b'y'; 256]);
        }
        assert_eq!(ask(&mut usb, READ, 0x51, 255, 0, 4096).unwrap().len(), 255);
        assert_eq!(ask(&mut usb, READ, 0x51, 256, 0, 4096), Some(vec![]));
    }
    #[test]
    #[should_panic(expected = "the phone restarts")]
    fn it_restarts_once_the_computer_knows() {
        let mut usb = phone();
        assert_eq!(ask(&mut usb, WRITE, RESTART_TO_BOOTLOADER, 0, 0, 0), None);
        assert!(!usb.restarting);
        ask(&mut usb, WRITE, RESTART, 0, 0, 0);
    }
}
