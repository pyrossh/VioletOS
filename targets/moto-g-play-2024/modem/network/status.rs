//! How the mobile network is, for Radio's loop, Settings and the status line.
use super::Text;

/// The phone's mode, as long as nobody knows.
pub const UNKNOWN: u8 = 0xff;
/// Of the family of a connection: IPv4 and IPv6.
pub const BOTH: u8 = 46;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Wanted {
    Off,
    On,
    /// The modem is asked what it has, but nothing is changed.
    Look,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum State {
    Idle,
    Looking,
    /// The card wants its PIN.
    Pin,
    Attaching,
    Connecting,
    Online,
    Failed,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Sim {
    Absent,
    /// There is one, but it is not ready.
    Present,
    Pin,
    /// It got a wrong PIN too often.
    Blocked,
    Ready,
    Failed,
}

/// What Settings and the status line show of it, and what the network programs go by.
#[derive(Clone, Copy, Debug)]
pub struct Status {
    pub state: State,
    pub wanted: Wanted,
    /// 0: on the air. 255: not known.
    pub mode: u8,
    pub imei: Text<15>,

    pub sim: Sim,
    /// The card was read once, so that none is known to be none.
    pub sim_known: bool,
    pub slot_used: bool,
    /// 255: not known.
    pub pin_tries: u8,
    pub iccid: Text<23>,
    pub imsi: Text<15>,
    pub mcc: Text<3>,
    pub mnc: Text<3>,

    /// 1: at home in a network. 2: searching. 3: refused.
    pub registered: u8,
    pub attached: bool,
    pub roaming: bool,
    /// 8: LTE.
    pub technology: u8,
    pub operator: Text<31>,
    pub signal: Signal,
    /// 0 to 4.
    pub bars: u8,
    pub band: Option<Band>,

    /// Bit 0: IPv4. Bit 1: IPv6.
    pub up: u8,
    /// Another number whenever what is below it, or the access point, is another.
    pub generation: u32,
    pub mtu: u16,
    /// Why a connection did not come about, in QMI's numbers.
    pub refused: u16,
    pub v4: V4,
    pub v6: V6,
    pub rate: Option<[u32; 4]>,
    pub apn: Text<63>,
    /// 4, 6, or 46 for both.
    pub family: u8,

    pub profiles: u16,
    pub profile_chosen: bool,
    pub profile_fits: bool,
    pub profile: Text<31>,
}
/// In dBm, dB and tenths of dB.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Signal {
    pub rssi: i16,
    pub rsrp: i16,
    pub rsrq: i8,
    pub snr: i16,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Band {
    pub number: u16,
    /// The modem's own number for it.
    pub name: u16,
    pub channel: u32,
    /// In tenths of a MHz.
    pub width: u8,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct V4 {
    pub address: u32,
    pub gateway: u32,
    pub dns: [u32; 2],
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct V6 {
    pub address: [u8; 16],
    pub prefix: u8,
    pub gateway: [u8; 16],
    pub dns: [[u8; 16]; 2],
    /// Where the network keeps IPv4, if it said so.
    pub nat64: Option<[u8; 12]>,
}

impl Signal {
    pub const NONE: Self = Signal { rssi: 0, rsrp: 0, rsrq: 0, snr: 0 };
    pub fn bars(&self) -> u8 {
        let steps = |value: i16, least: i16, steps: [i16; 4]| {
            (least..0).contains(&value).then(|| steps.into_iter().filter(|step| value >= *step).count() as u8)
        };
        steps(self.rsrp, -140, [-115, -105, -95, -85]).or(steps(self.rssi, -120, [-95, -85, -75, -65])).unwrap_or(0)
    }
}
impl V4 {
    pub const NONE: Self = V4 { address: 0, gateway: 0, dns: [0; 2] };
}
impl V6 {
    pub const NONE: Self = V6 { address: [0; 16], prefix: 0, gateway: [0; 16], dns: [[0; 16]; 2], nat64: None };
}
impl Status {
    /// Nothing is changed before somebody says so.
    pub const NEW: Self = Status {
        state: State::Idle,
        wanted: Wanted::Look,
        mode: UNKNOWN,
        imei: Text::EMPTY,
        sim: Sim::Absent,
        sim_known: false,
        slot_used: false,
        pin_tries: 255,
        iccid: Text::EMPTY,
        imsi: Text::EMPTY,
        mcc: Text::EMPTY,
        mnc: Text::EMPTY,
        registered: 0,
        attached: false,
        roaming: false,
        technology: 0,
        operator: Text::EMPTY,
        signal: Signal::NONE,
        bars: 0,
        band: None,
        up: 0,
        generation: 1,
        mtu: 0,
        refused: 0,
        v4: V4::NONE,
        v6: V6::NONE,
        rate: None,
        apn: Text::EMPTY,
        family: BOTH,
        profiles: 0,
        profile_chosen: false,
        profile_fits: false,
        profile: Text::EMPTY,
    };
    pub fn changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
    pub fn imei_fits(&self) -> bool {
        self.imei.get().len() >= 14 && self.imei.get().iter().all(u8::is_ascii_digit)
    }
}
