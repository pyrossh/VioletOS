// Radio's loop and what the apps ask of it: Wi-Fi's networks and joining them, the mobile network,
// and the packets of both. The driver (processors.rs) does what these need of the modem.
#[path = "meter.rs"]
pub mod meter;
#[path = "scan.rs"]
pub mod scan;
#[path = "../../moto-g-pure/station.rs"]
pub mod station;

use crate::protocol::*;
use core::ptr::addr_of_mut;
// A test has its own (service_host.rs).
#[cfg(not(test))]
use super::processors;
use processors::network::{self, Status, Wanted};
use processors::{report, Link, DRIVER};
use scan::passive_scan::AccessPoint;
use scan::Results;
use scan::{scan_entry, select};
// station.rs uses the same scanner's AccessPoint type.
use scan::passive_scan;

const SOCKETS: *mut u8 = 0x0b00_0000 as *mut u8;
static mut RESULTS: Results = unsafe { core::mem::zeroed() };
static mut PREVIOUS: [scan::ScanIdentity; 64] = unsafe { core::mem::zeroed() };
static mut PREVIOUS_COUNT: usize = 0;
static mut SELECTED: AccessPoint = unsafe { core::mem::zeroed() };

extern "C" {
    fn ipc_try_receive(slot: u32, message: *mut Message) -> u32;
    fn open_sockets_poll(base: *mut u8, online: u32);
    fn station_net_begin_join(mac: *const u8) -> i32;
    fn station_net_join_step() -> i32;
    fn station_net_close();
    fn station_net_has_address() -> i32;
    // The joined link's addresses (ip/client.c; runtime/protocol.rs PROFILE_LINK).
    fn station_net_link(out: *mut u8) -> i32;
    fn station_net_poll();
    // Frames the last station_net_poll took (ip/client.c).
    fn station_net_frames() -> u32;
    fn yield_cpu();
    fn station_net_uuid(out: *mut u8) -> i32;
    fn cell_netif_apply_config(cfg: *const CellBearerCfg) -> i32;
    fn cell_netif_close();
    fn cell_netif_sync_route(wifi_online: i32, wifi_hosting: i32) -> i32;
    fn cell_netif_poll();
    fn cell_netif_is_online() -> i32;
    fn cell_netif_is_default() -> i32;
    fn cell_netif_clat_active() -> i32;
    fn cell_netif_rx_frames() -> u32;
    fn cell_netif_tx_frames() -> u32;
    fn open_sockets_active() -> u32;
    fn cell_netif_active_ipv4_host() -> u32;
    fn cell_netif_get_clat_cfg(out: *mut Clat464Cfg);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CellBearerCfg {
    wds_up: u8,
    mux_id: u8,
    has_v4: u8,
    has_v6: u8,
    v6_prefix_len: u8,
    pco_nat64_valid: u8,
    pco_nat64_prefix_len: u8,
    pad0: u8,
    mtu: u16,
    pad1: u16,
    v4_addr_host: u32,
    v4_mask_host: u32,
    v4_gw_host: u32,
    v4_dns1_host: u32,
    v4_dns2_host: u32,
    v6_addr: [u8; 16],
    v6_gw: [u8; 16],
    v6_dns1: [u8; 16],
    v6_dns2: [u8; 16],
    pco_nat64_prefix: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Clat464Cfg {
    active: u8,
    prefix_len: u8,
    shared_src_v6: u8,
    pad0: u8,
    nat64_prefix: [u8; 16],
    src_v6: [u8; 16],
    src_v4_be: u32,
    mtu: u16,
    pad1: u16,
}

fn c_zero_init<T>() -> T {
    unsafe { core::mem::zeroed() }
}

/// The connection's addresses, for the network stack.
fn bearer(st: &Status) -> CellBearerCfg {
    let mut cfg: CellBearerCfg = c_zero_init();
    cfg.wds_up = st.up;
    // The modem has one, of both kinds.
    cfg.mux_id = 1;
    cfg.has_v4 = (st.up & 1 != 0 && st.v4.address != 0) as u8;
    cfg.has_v6 = (st.up & 2 != 0 && st.v6.address != [0; 16]) as u8;
    cfg.v6_prefix_len = if st.v6.prefix != 0 { st.v6.prefix } else { 64 };
    cfg.pco_nat64_prefix_len = 96;
    cfg.mtu = st.mtu;
    cfg.v4_addr_host = st.v4.address;
    cfg.v4_gw_host = st.v4.gateway;
    [cfg.v4_dns1_host, cfg.v4_dns2_host] = st.v4.dns;
    cfg.v6_addr = st.v6.address;
    cfg.v6_gw = st.v6.gateway;
    [cfg.v6_dns1, cfg.v6_dns2] = st.v6.dns;
    if let Some(prefix) = st.v6.nat64 {
        cfg.pco_nat64_valid = 1;
        cfg.pco_nat64_prefix[..12].copy_from_slice(&prefix);
    }
    cfg
}
/// Text from there on, as much of it as there is room for.
fn put(to: &mut [u8], text: &[u8], from: usize) {
    let text = text.get(from..).unwrap_or(&[]);
    let bytes = text.len().min(to.len());
    to[..bytes].copy_from_slice(&text[..bytes]);
}

/// The networks that the driver hears. Radio is one thread, and only this module has the table.
pub mod networks {
    use super::*;
    /// `joined`: the access point that the phone is with stays in the table.
    pub fn heard(frame: &[u8], dbm: i32, joined: Option<[u8; 6]>) {
        if (36..=768).contains(&frame.len()) {
            unsafe { (*addr_of_mut!(RESULTS)).frame_with_signal(frame, dbm as i8, joined) };
        }
    }
    /// As many as Settings lists.
    pub fn count() -> u8 {
        unsafe { (*addr_of_mut!(RESULTS)).ap_count as u8 }
    }
    /// A new look begins. Who was there before stays known: an app may still name one of them.
    pub fn forget() {
        unsafe {
            let results = &mut *addr_of_mut!(RESULTS);
            PREVIOUS_COUNT = results.ap_count;
            for (slot, ap) in (*addr_of_mut!(PREVIOUS)).iter_mut().zip(&results.aps[..results.ap_count]) {
                *slot = scan::ScanIdentity::from_ap(ap);
            }
            results.clear();
        }
    }
}

struct ActiveKey([u8; 32]);

impl Drop for ActiveKey {
    fn drop(&mut self) {
        for byte in &mut self.0 {
            unsafe { core::ptr::write_volatile(byte, 0) };
        }
    }
}

#[no_mangle]
extern "C" fn radio_unix_time() -> u32 {
    let r = Message::new(GET, 0x405e, 0).call(7);
    if r.op == OK {
        r.value
    } else {
        0
    }
}

fn join_error(op: u32, reason: u32) -> Message {
    let mut reply = Message::error(op);
    reply.value = reason;
    reply
}

/// Why it was not joined. USB counts the wrong keys.
fn link_error(link: Link) -> u32 {
    match link {
        Link::WrongKey => {
            report::event(report::Event::WrongKey, 0);
            JOIN_AUTH
        }
        Link::Lost => JOIN_NO_ANSWER,
        _ => JOIN_HANDSHAKE_TIMEOUT,
    }
}

fn elapsed(start: u32, now: u32, ms: u32) -> bool {
    now.wrapping_sub(start) >= ms * unsafe { ticks_per_ms }
}

struct Profile {
    id: u32,
    ap: AccessPoint,
    key: ActiveKey,
}

enum Purpose {
    Switch { previous: Option<Profile>, attempts: u8 },
    Rollback(Message),
    Recover(usize),
}

enum Phase { Drain, Link, Address }

enum Operation {
    Leave,
    Scan { started: bool, scanning: bool },
    Join { profile: Profile, purpose: Purpose, phase: Phase },
}

struct Job { op: Operation, since: u32 }

struct Radio {
    available: bool,
    enabled: bool,
    connected: u32,
    key: Option<ActiveKey>,
    recovery: Option<(Profile, usize, u32)>,
    draining: bool,
    job: Option<Job>,
    token: u32,
    waiting: bool,
    result: Option<Message>,
    cell_gen: u32,
}

impl Radio {
    // Preserve the last measured signal for the active radio if a later scan
    // omits it. Publish exactly the same sample to Settings and USB.
    fn publish_signal(&self) -> (u8, i8) {
        let sample = if self.connected == 0 {
            (0, 0)
        } else {
            let ap = unsafe { &mut *addr_of_mut!(SELECTED) };
            let results = unsafe { &*addr_of_mut!(RESULTS) };
            if let Some(row) = results.aps[..results.ap_count].iter().find(|row| row.bssid == ap.bssid && row.rssi < 0) {
                ap.rssi = row.rssi;
            }
            (ap.channel, ap.rssi)
        };
        report::signal(sample.0.into(), sample.1.into());
        sample
    }

    fn sync_transport_available(&mut self, transport_up: bool) -> bool {
        let was_available = self.available;
        self.available = transport_up;
        if was_available && !self.available {
            self.recovery = None;
            if self.connected != 0 {
                self.close_link();
            } else {
                report::stage(1);
            }
            unsafe {
                if cell_netif_is_online() != 0 {
                    cell_netif_close();
                    cell_netif_sync_route(0, 0);
                }
            }
        }
        was_available && !self.available
    }

    fn close_link(&mut self) {
        self.connected = 0;
        self.publish_signal();
        self.key = None;
        self.draining = true;
        unsafe {
            station_net_close();
            cell_netif_sync_route(0, 0);
            let cell_up = (self.available && cell_netif_is_online() != 0) as u32;
            open_sockets_poll(SOCKETS, cell_up);
        }
        report::stage(if self.available { 2 } else { 1 });
    }

    fn sync_cellular(&mut self) {
        if meter::resumes() {
            DRIVER.want(Wanted::On);
        }
        DRIVER.poll_mobile();
        let st = DRIVER.status();
        unsafe {
            if meter::stop_if_full(st.wanted == Wanted::On) {
                DRIVER.want(Wanted::Off);
                cell_netif_close();
                cell_netif_sync_route((self.connected != 0 && station_net_has_address() != 0) as i32, 0);
                return;
            }
            if !self.available || st.state == network::State::Failed {
                if cell_netif_is_online() != 0 {
                    cell_netif_close();
                }
                self.cell_gen = st.generation;
            } else if st.generation != self.cell_gen {
                cell_netif_apply_config(&bearer(&st));
                self.cell_gen = st.generation;
            }
            if self.connected == 0 && cell_netif_is_online() != 0 {
                cell_netif_poll();
            }
            let wifi_up = (self.connected != 0 && station_net_has_address() != 0) as i32;
            cell_netif_sync_route(wifi_up, 0);
        }
    }

    fn handle_cellular(&mut self, m: &Message) -> Message {
        if m.op == EXECUTE {
            match m.value {
                CELL_CMD_METER => return meter::command(m),
                CELL_CMD_SET_ENABLED if m.arg <= 2 => {
                    DRIVER.want(match meter::enable(m.arg) {
                        0 => Wanted::Off,
                        1 => Wanted::On,
                        _ => Wanted::Look,
                    });
                    self.sync_cellular();
                    return Message::result(m.arg);
                }
                CELL_CMD_SET_APN => {
                    let text = m.text();
                    let name = text.split(|b| *b == 0).next().unwrap_or_default();
                    let fam = match m.arg { 4 => 4, 6 => 6, _ => 46 };
                    DRIVER.access_point(&name[..name.len().min(39)], fam);
                    self.sync_cellular();
                    return Message::result(fam.into());
                }
                CELL_CMD_SET_PIN => {
                    DRIVER.pin(m.data[..15].split(|b| *b == 0).next().unwrap_or_default());
                    return Message::result(1);
                }
                _ => return Message::error(INVALID),
            }
        }
        let st = DRIVER.status();
        match m.value {
            0 => {
                let fam_bits = match st.family { 4 => 1u32, 6 => 2, 46 => 3, _ => 0 };
                let clat = unsafe { cell_netif_clat_active() != 0 };
                let cell_def = unsafe { cell_netif_is_default() != 0 };
                let v4_active = unsafe { cell_netif_active_ipv4_host() };
                let flags = st.sim as u32
                    | (u32::from(st.bars.min(4)) << 4)
                    | CELL_FLAG_AVAILABLE
                    | if st.wanted == Wanted::On { CELL_FLAG_ENABLED } else { 0 }
                    | if st.registered == 1 { CELL_FLAG_NAS_REG } else { 0 }
                    | if st.attached { CELL_FLAG_PS } else { 0 }
                    | if st.up & 1 != 0 { CELL_FLAG_WDS_V4 } else { 0 }
                    | if st.up & 2 != 0 { CELL_FLAG_WDS_V6 } else { 0 }
                    | if clat { CELL_FLAG_CLAT } else { 0 }
                    | if cell_def { CELL_FLAG_DEFAULT } else { 0 }
                    | if st.wanted == Wanted::Look { CELL_FLAG_PROBE_ONLY } else { 0 }
                    | (fam_bits << 16)
                    | ((st.state as u32) << 18)
                    | (u32::from(st.technology & 0xf) << 22)
                    | if st.roaming { 1 << 26 } else { 0 }
                    | if st.slot_used { 1 << 27 } else { 0 }
                    | if st.sim_known { CELL_FLAG_SIM_KNOWN } else { 0 };
                let mut r = Message::result(flags);
                r.arg = u32::from(st.signal.rsrp as u16) | (u32::from(st.mtu) << 16);
                put(&mut r.data[0..3], st.mcc.get(), 0);
                r.data[3] = st.mnc.get().len() as u8;
                put(&mut r.data[4..7], st.mnc.get(), 0);
                r.data[7] = st.registered;
                put(&mut r.data[8..32], st.operator.get(), 0);
                let ip4 = if v4_active != 0 { v4_active } else { st.v4.address };
                r.tail[0..4].copy_from_slice(&ip4.to_le_bytes());
                r.tail[4..6].copy_from_slice(&st.signal.rssi.to_le_bytes());
                r.tail[6..8].copy_from_slice(&st.refused.to_le_bytes());
                r
            }
            1 => {
                let mut r = Message::result(u32::from(st.mode) | (u32::from(st.pin_tries) << 8));
                r.arg = u32::from(st.profiles)
                    | (u32::from(st.profile_chosen) << 16)
                    | (u32::from(st.profile_fits) << 17);
                put(&mut r.data, st.apn.get(), 0);
                put(&mut r.tail, st.apn.get(), 32);
                r
            }
            2 => {
                let v = u32::from(!st.iccid.get().is_empty())
                    | (u32::from(!st.imsi.get().is_empty()) << 1)
                    | (u32::from(st.imei_fits()) << 2)
                    | ((st.sim as u32) << 8);
                let mut r = Message::result(v);
                put(&mut r.data[0..24], st.iccid.get(), 0);
                put(&mut r.data[24..32], st.imsi.get(), 0);
                put(&mut r.tail, st.imsi.get(), 8);
                r
            }
            3 => {
                let clat = unsafe { cell_netif_clat_active() != 0 };
                let v = u32::from(st.up)
                    | (u32::from(st.v6.prefix) << 8)
                    | (u32::from(clat as u8) << 16)
                    | (u32::from(st.v6.nat64.is_some()) << 17);
                let mut r = Message::result(v).with_arg(st.v4.dns[0]);
                r.data[0..16].copy_from_slice(&st.v6.address);
                r.data[16..32].copy_from_slice(&st.v6.dns[0]);
                r.tail[0..4].copy_from_slice(&st.v4.gateway.to_le_bytes());
                r.tail[4..8].copy_from_slice(&st.v4.dns[1].to_le_bytes());
                r
            }
            4 => {
                let mut clat: Clat464Cfg = c_zero_init();
                unsafe { cell_netif_get_clat_cfg(&mut clat) };
                let v = u32::from(clat.active)
                    | (u32::from(clat.prefix_len) << 8)
                    | (u32::from(clat.shared_src_v6) << 16);
                let mut r = Message::result(v).with_arg(clat.src_v4_be);
                if clat.active != 0 {
                    r.data[0..16].copy_from_slice(&clat.nat64_prefix);
                } else {
                    r.data[0..12].copy_from_slice(&st.v6.nat64.unwrap_or_default());
                }
                r.data[16..32].copy_from_slice(&clat.src_v6);
                put(&mut r.tail, st.operator.get(), 24);
                r
            }
            _ => Message::error(INVALID),
        }
    }

    fn active_profile(&mut self) -> Option<Profile> {
        self.key.take().map(|key| Profile {
            id: self.connected, ap: unsafe { *addr_of_mut!(SELECTED) }, key,
        })
    }

    fn lost_link(&mut self, now: u32) {
        self.recovery = self.active_profile().map(|profile| (profile, 0, now));
        self.close_link();
    }

    fn schedule(&mut self, op: Operation, now: u32) {
        self.job = Some(Job { op, since: now });
    }

    fn start(&mut self, op: Operation) -> Message {
        self.token = self.token.wrapping_add(1).max(1);
        self.waiting = true;
        self.result = None;
        self.schedule(op, unsafe { ticks() });
        Message::new(RADIO_PENDING, 0, self.token)
    }

    fn finish(&mut self, reply: Message) {
        if self.waiting { self.result = Some(reply); }
    }

    fn preempt_recovery(&mut self) {
        if !matches!(&self.job, Some(Job { op: Operation::Join { purpose: Purpose::Recover(_), .. }, .. })) { return; }
        if let Some(Job { op: Operation::Join { profile, purpose: Purpose::Recover(n), .. }, .. }) = self.job.take() {
            self.recovery = Some((profile, n, unsafe { ticks() }));
            self.close_link();
        }
    }

    fn join(&mut self, id: u32, pmk: &[u8; 32]) -> Message {
        let (results, previous) = unsafe { (&*addr_of_mut!(RESULTS), &(&*addr_of_mut!(PREVIOUS))[..PREVIOUS_COUNT]) };
        let Some((ap, id)) = select(results, previous, id) else { return join_error(OFFLINE, JOIN_NOT_FOUND) };
        if ap.open != (*pmk == [0; 32]) { return join_error(INVALID, JOIN_NO_KEY); }
        self.preempt_recovery();
        let previous = self.active_profile().or_else(|| self.recovery.take().map(|r| r.0));
        self.close_link();
        self.start(Operation::Join {
            profile: Profile { id, ap, key: ActiveKey(*pmk) },
            purpose: Purpose::Switch { previous, attempts: 1 }, phase: Phase::Drain,
        })
    }

    fn retry_recovery(&mut self, mut profile: Profile, attempt: usize, now: u32) {
        let results = unsafe { &*addr_of_mut!(RESULTS) };
        if let Some(ap) = scan::relink_candidate(results, &profile.ap) { profile.ap = ap; }
        self.recovery = Some((profile, attempt, now));
    }

    fn failed_attempt(&mut self, mut profile: Profile, purpose: Purpose, code: u32, now: u32) {
        self.close_link();
        let error = join_error(OFFLINE, code);
        let results = unsafe { &*addr_of_mut!(RESULTS) };
        match purpose {
            Purpose::Switch { previous, attempts } => {
                if attempts < 3 && matches!(code, JOIN_NO_ANSWER | JOIN_HANDSHAKE_TIMEOUT | JOIN_NO_ADDRESS) {
                    if let Some(ap) = scan::next_candidate(results, &profile.ap, Some(&profile.ap)) {
                        profile.ap = ap;
                        self.schedule(Operation::Join { profile, purpose: Purpose::Switch { previous, attempts: attempts + 1 }, phase: Phase::Drain }, now);
                        return;
                    }
                }
                if let Some(profile) = previous {
                    self.schedule(Operation::Join { profile, purpose: Purpose::Rollback(error), phase: Phase::Drain }, now);
                } else { self.finish(error); }
            }
            Purpose::Rollback(original) => {
                // The saved AP may have moved or stopped answering during the switch.
                // Return the target's error now and give its old network the remaining
                // two ordinary recovery attempts. An explicit leave still cancels them.
                if code != JOIN_AUTH { self.retry_recovery(profile, 1, now); }
                self.finish(original);
            }
            Purpose::Recover(n) if n < 2 && code != JOIN_AUTH => {
                self.retry_recovery(profile, n + 1, now);
            }
            Purpose::Recover(_) => {}
        }
    }

    fn advance(&mut self, now: u32) {
        if self.draining {
            let gone = DRIVER.leave();
            self.draining = self.available && !gone;
        }
        if !self.available {
            self.recovery = None;
            if self.connected != 0 {
                self.close_link();
            }
        }
        if self.job.is_none() && !self.waiting && !self.draining && self.available {
            if let Some((_, n, since)) = &self.recovery {
                if elapsed(*since, now, [500, 2000, 4000][*n]) {
                    let (profile, n, _) = self.recovery.take().unwrap();
                    self.schedule(Operation::Join { profile, purpose: Purpose::Recover(n), phase: Phase::Drain }, now);
                }
            }
        }
        let Some(Job { op, mut since }) = self.job.take() else { return };
        let next = match op {
            Operation::Leave => {
                if !self.draining { return self.finish(Message::result(0)); }
                if elapsed(since, now, 2000) { return self.finish(Message::error(OFFLINE)); }
                Operation::Leave
            }
            Operation::Scan { mut started, mut scanning } => {
                if !self.draining {
                    let done = DRIVER.look(!started);
                    started = true;
                    match done {
                        Some(true) => {
                            self.publish_signal();
                            return self.finish(Message::result(1));
                        }
                        Some(false) => {}
                        None => return self.finish(Message::error(OFFLINE)),
                    }
                    if !scanning && DRIVER.looks() {
                        scanning = true;
                        since = now;
                    }
                }
                if !self.available || elapsed(since, now, if scanning { 12000 } else { 24000 }) {
                    return self.finish(Message::error(OFFLINE));
                }
                Operation::Scan { started, scanning }
            }
            Operation::Join { mut profile, purpose, phase } => {
                let phase = match phase {
                    Phase::Drain if self.draining => {
                        if elapsed(since, now, 2000) {
                            // Firmware still owns the previous buffers. Preserve the known-good
                            // profile and spend no association attempts until STOPPED arrives.
                            let error = match purpose {
                                Purpose::Switch { previous, .. } => {
                                    self.recovery = previous.map(|p| (p, 0, now));
                                    join_error(OFFLINE, JOIN_NO_ANSWER)
                                }
                                Purpose::Rollback(error) => {
                                    self.recovery = Some((profile, 0, now));
                                    error
                                }
                                Purpose::Recover(attempt) => {
                                    self.recovery = Some((profile, attempt, now));
                                    return;
                                }
                            };
                            return self.finish(error);
                        }
                        Phase::Drain
                    }
                    Phase::Drain => {
                        profile.ap.mfp = 0;
                        unsafe { *addr_of_mut!(SELECTED) = profile.ap; }
                        if !DRIVER.join(&profile.ap, &profile.key.0) {
                            return self.failed_attempt(profile, purpose, JOIN_NO_ANSWER, now);
                        }
                        report::stage(4);
                        since = now;
                        Phase::Link
                    }
                    Phase::Link => {
                        let link = DRIVER.state();
                        if link == Link::Up {
                            report::stage(5);
                            if unsafe { station_net_begin_join(DRIVER.own().as_ptr()) } == 0 {
                                report::event(report::Event::NoAddress, 0);
                                return self.failed_attempt(profile, purpose, JOIN_NO_ADDRESS, now);
                            }
                            since = now;
                            Phase::Address
                        } else if link != Link::Joins || elapsed(since, now, 16000) {
                            let code = link_error(link);
                            return self.failed_attempt(profile, purpose, code, now);
                        } else { Phase::Link }
                    }
                    Phase::Address => {
                        let status = unsafe { station_net_join_step() };
                        // Polling DHCP can also process a link-loss event on the receive
                        // path. Only commit the target while the association is still up.
                        let link = DRIVER.state();
                        if link != Link::Up {
                            let code = if link == Link::Joins { JOIN_NO_ANSWER } else { link_error(link) };
                            return self.failed_attempt(profile, purpose, code, now);
                        }
                        if status == 1 {
                            self.connected = profile.id;
                            self.key = Some(profile.key);
                            self.publish_signal();
                            unsafe { cell_netif_sync_route(1, 0) };
                            report::event(report::Event::Address, 0);
                            report::stage(6);
                            let mut reply = Message::result(self.connected);
                            reply.data[0] = if profile.ap.open { 0 } else { 2 };
                            return self.finish(match purpose { Purpose::Rollback(original) => original, _ => reply });
                        }
                        if status < 0 || elapsed(since, now, 30000) {
                            report::event(report::Event::NoAddress, 0);
                            return self.failed_attempt(profile, purpose, JOIN_NO_ADDRESS, now);
                        }
                        Phase::Address
                    }
                };
                Operation::Join { profile, purpose, phase }
            }
        };
        self.schedule(next, since);
    }

    fn dispatch(&mut self, m: &Message) -> Message {
        if matches!(m.op, RADIO_PENDING | RADIO_CANCEL) {
            if !self.waiting || m.value != self.token { return Message::error(INVALID); }
            if let Some(reply) = self.result.take() {
                self.waiting = false;
                return reply;
            }
            if m.op == RADIO_CANCEL {
                if !matches!(&self.job, Some(Job { op: Operation::Join { .. }, .. })) {
                    return Message::error(INVALID);
                }
                if let Some(Job { op: Operation::Join { profile, purpose, .. }, .. }) = self.job.take() {
                    let now = unsafe { ticks() };
                    self.recovery = match purpose {
                        Purpose::Switch { previous, .. } => previous.map(|p| (p, 0, now)),
                        Purpose::Rollback(_) => Some((profile, 0, now)),
                        Purpose::Recover(attempt) => Some((profile, attempt, now)),
                    };
                }
                self.close_link();
                self.waiting = false;
                return Message::error(OFFLINE);
            }
            return Message::new(RADIO_PENDING, 0, self.token);
        }
        if m.op == EXECUTE && self.waiting { return Message::error(OFFLINE); }
        match (m.op, m.key) {
            (GET, LOCATION_FIX) => {
                let mut fix = Message::result(0);
                let Some(place) = DRIVER.place(m.value) else { return Message::error(OFFLINE) };
                if let Some(place) = place {
                    fix.value = 1;
                    fix.data[..16].copy_from_slice(&place);
                }
                fix
            }
            (GET, RADIO) => {
                let mut r = Message::result((self.available && self.enabled) as u32);
                let label: &[u8] = match self.job.as_ref().map(|job| &job.op) {
                    _ if !self.available => b"MODEM UNAVAILABLE",
                    Some(Operation::Leave) => b"WIFI DISCONNECTING",
                    _ if !self.enabled => b"WIFI OFF",
                    Some(Operation::Scan { .. }) => b"WIFI SCANNING",
                    Some(Operation::Join { purpose: Purpose::Recover(_) | Purpose::Rollback(_), .. }) => b"WIFI RECONNECTING",
                    Some(Operation::Join { phase: Phase::Address, .. }) => b"WIFI ACQUIRING ADDRESS",
                    Some(Operation::Join { .. }) => b"WIFI CONNECTING",
                    None if self.draining => b"WIFI WAITING FOR FIRMWARE",
                    None if self.recovery.is_some() => b"WIFI RECONNECTING",
                    None if self.connected != 0 => b"WIFI CONNECTED",
                    None => b"WIFI IDLE",
                };
                r.put_text(label);
                r
            }
            (GET, PROFILE) => {
                let mut r = Message::result(self.connected).with_arg(self.enabled as u32 | PROFILE_SWITCH);
                let (channel, rssi) = self.publish_signal();
                r.data[0] = channel;
                r.data[1] = rssi as u8;
                r.data[2] = (self.recovery.is_some() || matches!(self.job.as_ref().map(|j| &j.op),
                    Some(Operation::Join { purpose: Purpose::Recover(_) | Purpose::Rollback(_), .. }))) as u8;
                r.data[3] = self.available as u8;
                let (rekeys, reason, new_key) = report::counts();
                r.data[12] = new_key as u8;
                r.data[4..8].copy_from_slice(&rekeys.to_le_bytes());
                r.data[8..12].copy_from_slice(&reason.to_le_bytes());
                // The link's addresses for Settings' page, once there is a lease.
                let mut net = [0u8; 19];
                if self.connected != 0 && unsafe { station_net_link(net.as_mut_ptr()) } == 1 {
                    r = r.with_link(&net, &[0; 6], [0; 2]);
                }
                r
            }
            (GET, NETWORK) => {
                Message::result((self.connected != 0) as u32).with_arg(self.enabled as u32)
            }
            (EXECUTE, RADIO | PROFILE) if m.value == 0 => {
                self.preempt_recovery();
                self.recovery = None;
                self.close_link();
                if m.key == RADIO { self.enabled = false; }
                self.start(Operation::Leave)
            }
            (EXECUTE, RADIO) if m.value == 1 && self.available => {
                self.preempt_recovery();
                self.enabled = true;
                self.start(Operation::Scan { started: false, scanning: false })
            }
            (GET, SCAN) if self.available && self.enabled => {
                let results = unsafe { &*addr_of_mut!(RESULTS) };
                scan_entry(results, m.value as usize)
            }
            (EXECUTE, PROFILE) if self.enabled && m.value == self.connected => {
                Message::result(self.connected)
            }
            (EXECUTE, PROFILE) if self.available && self.enabled => self.join(m.value, &m.data),
            (GET | EXECUTE, CELLULAR) => self.handle_cellular(m),
            (EXECUTE, RADIO_TEST) if self.connected != 0 || unsafe { cell_netif_is_online() != 0 } => {
                let mut uuid = [0; 36];
                if unsafe { station_net_uuid(uuid.as_mut_ptr()) } == 0 {
                    return Message::result(2);
                }
                let mut reply = Message::result(1);
                reply.put_text(&uuid);
                reply
            }
            _ => Message::error(OFFLINE),
        }
    }
}

struct ActiveBurstGate {
    active: bool,
    last_active: u32,
}

impl ActiveBurstGate {
    const fn new() -> Self {
        Self { active: false, last_active: 0 }
    }

    fn should_yield(&mut self, busy_now: bool, now: u32, grace_ticks: u32) -> bool {
        if busy_now {
            self.active = true;
            self.last_active = now;
            return true;
        }
        if self.active && now.wrapping_sub(self.last_active) < grace_ticks {
            return true;
        }
        self.active = false;
        false
    }
}

pub fn run() -> ! {
    let ready = DRIVER.prepare();
    report::stage(1);
    processors::connect();
    let available = ready && DRIVER.start();
    if available {
        report::stage(2);
    }
    let mut state = Radio {
        available,
        enabled: available,
        connected: 0,
        key: None,
        recovery: None, draining: false, job: None, token: 0, waiting: false, result: None,
        cell_gen: 0,
    };
    let one_ms_ticks = unsafe { ticks_per_ms }.max(1);
    let burst_grace_ticks = one_ms_ticks.saturating_mul(3);
    let mut last_qmi_ticks = unsafe { ticks() };
    let mut burst_gate = ActiveBurstGate::new();
    loop {
        let now = unsafe { ticks() };
        let cell_online = unsafe {
            DRIVER.poll();
            state.sync_transport_available(available && DRIVER.available());
            if state.connected != 0 {
                if DRIVER.state() == Link::Up {
                    station_net_poll();
                    if station_net_has_address() == 0 {
                        state.lost_link(now);
                    }
                } else {
                    state.lost_link(now);
                }
            }
            let cell_up_before = cell_netif_is_online() != 0;
            if state.connected == 0
                && state.available
                && cell_up_before
                && DRIVER.data().ready()
                && DRIVER.status().generation == state.cell_gen
                && now.wrapping_sub(last_qmi_ticks) < one_ms_ticks
            {
                DRIVER.data().poll(&DRIVER);
                cell_netif_poll();
            } else {
                state.sync_cellular();
                last_qmi_ticks = now;
            }
            state.advance(now);
            let cell_up = state.available && cell_netif_is_online() != 0;
            let online = state.available && (state.connected != 0 || cell_up);
            if cell_up {
                DRIVER.data().together(true);
            }
            open_sockets_poll(SOCKETS, online as u32);
            if cell_up {
                DRIVER.data().together(false);
            }
            cell_up
        };
        let mut request = Message::default();
        if unsafe { ipc_try_receive(SERVER, &mut request) } == 0 {
            let cell_rx = if cell_online { unsafe { cell_netif_rx_frames() } } else { 0 };
            let cell_tx = if cell_online { unsafe { cell_netif_tx_frames() } } else { 0 };
            let sock_act = unsafe { open_sockets_active() };
            if cell_tx != 0 {
                DRIVER.data().poll(&DRIVER);
            }
            let busy_now = (state.connected != 0 && (unsafe { station_net_frames() } != 0 || DRIVER.ready()))
                || cell_rx != 0
                || cell_tx != 0
                || sock_act != 0
                || (cell_online && DRIVER.data().busy());
            // Keep polling across short active-traffic bursts (TX completions, 1 ms LTE TTIs,
            // and immediate app follow-ups) without burning CPU when idle.
            if burst_gate.should_yield(busy_now, unsafe { ticks() }, burst_grace_ticks) {
                unsafe { yield_cpu() };
            } else {
                unsafe { delay_ms(1) };
            }
        } else {
            let response = state.dispatch(&request);
            for byte in &mut request.data {
                unsafe { core::ptr::write_volatile(byte, 0) };
            }
            response.reply();
        }
    }
}
