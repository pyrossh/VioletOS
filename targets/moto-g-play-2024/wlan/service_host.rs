//! Exercise the shipped Fogona dispatcher and transitions against a controllable
//! firmware/clock edge. No radio frames, devices or real profiles are involved.
#![allow(dead_code)]
#[path = "../../../runtime/protocol.rs"]
mod protocol;
#[path = "../../../runtime/router.rs"]
mod router;
include!("service.rs");

#[path = "../text.rs"]
mod text;
use text::Text;
#[path = "../modem/network/status.rs"]
pub mod status;

/// The driver, as the service sees it.
mod processors {
    use super::hardware::with;
    use super::{AccessPoint, Status, Text, Wanted};
    pub use super::status as network;

    #[derive(Clone, Copy, PartialEq, Debug)]
    pub enum Link {
        Joins,
        Up,
        Lost,
        NoKeys,
        WrongKey,
    }
    pub mod report {
        use super::with;
        #[derive(Clone, Copy, PartialEq, Debug)]
        pub enum Event {
            WrongKey,
            Address,
            NoAddress,
        }
        pub fn stage(stage: u32) {
            with(|h| h.stage = stage);
        }
        pub fn signal(channel: u32, dbm: i32) {
            with(|h| h.signal = (channel, dbm));
        }
        pub fn counts() -> (u32, u32, bool) {
            with(|h| (0, 0, h.gtk_install_seen))
        }
        pub fn event(what: Event, _: u32) {
            with(|h| h.events.push(what));
        }
    }
    pub struct Data;
    impl Data {
        pub fn ready(&self) -> bool { false }
        pub fn busy(&self) -> bool { false }
        pub fn together(&self, _: bool) {}
        pub fn poll(&self, _: &Driver) {}
    }
    pub struct Driver(Data);
    pub static DRIVER: Driver = Driver(Data);
    impl Driver {
        pub fn prepare(&self) -> bool { true }
        pub fn start(&self) -> bool { true }
        pub fn available(&self) -> bool { true }
        pub fn poll(&self) {}
        pub fn poll_mobile(&self) {}
        pub fn ready(&self) -> bool { false }
        pub fn data(&self) -> &Data { &self.0 }
        pub fn place(&self, _: u32) -> Option<Option<[u8; 16]>> { None }
        pub fn own(&self) -> [u8; 6] { [0; 6] }
        pub fn leave(&self) -> bool { with(|h| h.stopped) }
        pub fn join(&self, ap: &AccessPoint, _: &[u8; 32]) -> bool {
            with(|h| h.attempts.push(ap.bssid[5]));
            true
        }
        pub fn look(&self, _: bool) -> Option<bool> { Some(false) }
        pub fn looks(&self) -> bool { with(|h| h.scanning) }
        pub fn state(&self) -> Link { with(|h| h.link) }
        pub fn status(&self) -> Status { with(|h| h.cell) }
        pub fn want(&self, wanted: Wanted) { with(|h| h.cell.wanted = wanted) }
        pub fn access_point(&self, name: &[u8], family: u8) {
            with(|h| (h.cell.apn, h.cell.family) = (Text::cut(name.iter().copied()), family));
        }
        pub fn pin(&self, pin: &[u8]) { with(|h| h.pin = pin.to_vec()) }
    }
    pub fn connect() {}
}

mod hardware {
    use super::*;
    use std::cell::RefCell;
    pub struct Fake {
        pub link: Link,
        pub dhcp: i32,
        pub scanning: bool,
        pub stopped: bool,
        pub attempts: Vec<u8>,
        pub stage: u32,
        pub signal: (u32, i32),
        pub gtk_install_seen: bool,
        pub now: u32,
        pub cell: Status,
        pub pin: Vec<u8>,
        pub events: Vec<report::Event>,
        pub cell_online: bool,
        pub cell_default: bool,
        pub cell_clat: bool,
        pub cell_sync_calls: u32,
        pub cell_route_calls: Vec<i32>,
        pub sockets_online_calls: Vec<u32>,
    }
    impl Default for Fake {
        fn default() -> Self {
            Self {
                link: Link::Joins, dhcp: 0, scanning: false, stopped: false,
                attempts: Vec::new(), stage: 0, signal: (0, 0), gtk_install_seen: false,
                now: 0, cell: Status { generation: 1, ..Status::NEW }, pin: Vec::new(), events: Vec::new(), cell_online: false, cell_default: false,
                cell_clat: false, cell_sync_calls: 0, cell_route_calls: Vec::new(),
                sockets_online_calls: Vec::new(),
            }
        }
    }
    thread_local! { static HW: RefCell<Fake> = RefCell::new(Fake::default()); }
    pub fn with<T>(f: impl FnOnce(&mut Fake) -> T) -> T {
        HW.with(|h| f(&mut h.borrow_mut()))
    }
    #[no_mangle]
    static ticks_per_ms: u32 = 1;
    #[no_mangle]
    extern "C" fn ticks() -> u32 {
        with(|h| h.now)
    }
    #[no_mangle]
    extern "C" fn station_net_begin_join(_: *const u8) -> i32 {
        1
    }
    #[no_mangle]
    extern "C" fn station_net_join_step() -> i32 {
        with(|h| h.dhcp)
    }
    #[no_mangle]
    extern "C" fn station_net_has_address() -> i32 {
        with(|h| (h.dhcp == 1) as i32)
    }
    #[no_mangle]
    extern "C" fn station_net_close() {}
    /// A lease as ip/client.c reports it: 192.168.7.23/24, router and DNS .1, the station's address.
    #[no_mangle]
    unsafe extern "C" fn station_net_link(out: *mut u8) -> i32 {
        if with(|h| h.dhcp) != 1 {
            return 0;
        }
        let net: [u8; 19] = [24, 192, 168, 7, 23, 192, 168, 7, 1, 192, 168, 7, 1, 2, 0, 0, 0, 0, 9];
        core::ptr::copy_nonoverlapping(net.as_ptr(), out, net.len());
        1
    }
    #[no_mangle]
    extern "C" fn station_net_uuid(_: *mut u8) -> i32 {
        0
    }
    #[no_mangle]
    extern "C" fn open_sockets_poll(_: *mut u8, online: u32) {
        with(|h| h.sockets_online_calls.push(online));
    }
    #[no_mangle]
    extern "C" fn open_sockets_active() -> u32 { 0 }
    #[no_mangle]
    extern "C" fn cell_netif_apply_config(_: *const CellBearerCfg) -> i32 { 0 }
    #[no_mangle]
    extern "C" fn cell_netif_close() {
        with(|h| {
            h.cell_online = false;
            h.cell_default = false;
            h.cell_clat = false;
        });
    }
    #[no_mangle]
    extern "C" fn cell_netif_sync_route(wifi_online: i32, _: i32) -> i32 {
        with(|h| {
            h.cell_sync_calls += 1;
            h.cell_route_calls.push(wifi_online);
            h.cell_default = wifi_online == 0 && h.cell_online;
            0
        })
    }
    #[no_mangle]
    extern "C" fn cell_netif_poll() {}
    #[no_mangle]
    extern "C" fn cell_netif_is_online() -> i32 { with(|h| h.cell_online as i32) }
    #[no_mangle]
    extern "C" fn cell_netif_is_default() -> i32 { with(|h| h.cell_default as i32) }
    #[no_mangle]
    extern "C" fn cell_netif_clat_active() -> i32 { with(|h| h.cell_clat as i32) }
    #[no_mangle]
    extern "C" fn cell_netif_rx_frames() -> u32 { 0 }
    #[no_mangle]
    extern "C" fn cell_netif_tx_frames() -> u32 { 0 }
    #[no_mangle]
    extern "C" fn cell_netif_active_ipv4_host() -> u32 {
        with(|h| if h.cell_clat { 0xc0000004 } else { h.cell.v4.address })
    }
    #[no_mangle]
    unsafe extern "C" fn cell_netif_get_clat_cfg(out: *mut Clat464Cfg) {
        if !out.is_null() { *out = c_zero_init(); }
    }
}

static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
fn ap(id: u8, name: u8, channel: u8) -> AccessPoint {
    let mut ssid = [0; 32];
    ssid[0] = name;
    AccessPoint {
        bssid: [2, 0, 0, 0, 0, id],
        ssid,
        ssid_len: 1,
        channel,
        akm: 2,
        wpa2_psk_ccmp: true,
        ..AccessPoint::default()
    }
}

#[test]
fn full_scan_admits_the_observed_active_radio_and_keeps_switch_targets() {
    for open in [false, true] {
        let mut results = Results::default();
        let active = AccessPoint { open, rssi: -90, ..ap(1, 11, 6) };
        let pin = Some(active.bssid);
        // Other radios sharing the name fill the entire table before the active one.
        for id in 2..66 {
            let neighbor = AccessPoint { open, rssi: if id == 9 { -75 } else { -55 }, ..ap(id, 11, 36) };
            results.record(neighbor, pin);
        }
        assert_eq!(results.ap_count, 64);
        assert!(!results.aps.iter().any(|p| p.bssid == active.bssid));
        results.record(active, pin);
        assert!(results.aps.iter().any(|p| p.bssid == active.bssid));
        assert!(!results.aps.iter().any(|p| p.bssid == ap(9, 11, 36).bssid));
        assert!(select(&results, &[], active.profile_id()).is_some());

        let other = AccessPoint { rssi: -30, ..ap(66, 12, 36) };
        results.record(other, pin);
        assert!(results.aps.iter().any(|p| p.bssid == active.bssid));
        assert!(select(&results, &[], other.profile_id()).is_some());
        assert_eq!(results.ap_count, 64);

        // Later observations still update the active row's signal and eligibility.
        let unsupported = AccessPoint { channel: 169, rssi: -86, ..active };
        results.record(unsupported, pin);
        assert!(results.aps.iter().any(|p| p.bssid == active.bssid && p.rssi == -86));
        assert!(select(&results, &[], active.profile_id()).is_none());
    }
}

#[test]
fn disconnected_scan_ranks_all_radios_and_g_pure_keeps_its_ssid_preference() {
    use scan::passive_scan::ScanResults;
    let weak = AccessPoint { rssi: -90, ..ap(1, 11, 6) };
    let known = AccessPoint { rssi: -80, ..ap(2, 11, 6) };
    let strong = AccessPoint { rssi: -30, ..ap(3, 12, 36) };
    let mut results = ScanResults::<2>::default();
    for entry in [weak, known, strong] { results.record(entry, None); }
    assert!(!results.aps.iter().any(|p| p.bssid == weak.bssid));
    assert!(results.aps.iter().any(|p| p.bssid == strong.bssid));

    results.clear();
    results.preferred_ssid = weak.ssid;
    results.preferred_len = weak.ssid_len;
    for entry in [weak, strong, known] { results.record(entry, None); }
    assert!(results.aps.iter().all(|p| p.ssid == weak.ssid));
}

fn radio(aps: &[AccessPoint]) -> Radio {
    hardware::with(|h| {
        *h = hardware::Fake {
            stopped: true,
            ..Default::default()
        }
    });
    unsafe {
        let results = &mut *addr_of_mut!(RESULTS);
        results.clear();
        results.aps[..aps.len()].copy_from_slice(aps);
        results.ap_count = aps.len();
        PREVIOUS_COUNT = 0;
    }
    Radio {
        available: true,
        enabled: true,
        connected: 0,
        key: None,
        recovery: None,
        draining: false,
        job: None,
        token: 0,
        waiting: false,
        result: None,
        cell_gen: 0,
    }
}
fn join(r: &mut Radio, ap: AccessPoint) -> Message {
    let mut m = Message::new(EXECUTE, PROFILE, ap.profile_id());
    m.data = [1; 32];
    r.dispatch(&m)
}
fn advance(r: &mut Radio, t: u32) {
    hardware::with(|h| h.now = t);
    r.advance(t);
}
fn complete(r: &mut Radio, t: u32) {
    hardware::with(|h| {
        h.link = Link::Up;
        h.dhcp = 1;
    });
    for dt in 0..3 {
        advance(r, t + dt);
    }
}

#[test]
fn pending_scan_remains_queryable_and_has_separate_bringup_and_scan_deadlines() {
    let _lock = SERIAL.lock().unwrap();
    let mut r = radio(&[]);
    let token = r.dispatch(&Message::new(EXECUTE, RADIO, 1));
    assert_eq!(token.op, RADIO_PENDING);
    advance(&mut r, 23_000);
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).op, OK);
    hardware::with(|h| h.scanning = true);
    advance(&mut r, 23_999);
    advance(&mut r, 35_000);
    assert_eq!(r.dispatch(&token).op, RADIO_PENDING);
    advance(&mut r, 36_000);
    assert_eq!(r.dispatch(&token).op, OFFLINE);
    assert_eq!(r.dispatch(&token).op, INVALID);
}
#[test]
fn failed_switch_tries_an_alternate_and_returns_original_error_after_rollback() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 6);
    let b = ap(2, 2, 36);
    let c = ap(3, 2, 6);
    let mut r = radio(&[a, b, c]);
    let first = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&first).value, a.profile_id());
    let token = join(&mut r, b);
    hardware::with(|h| h.stopped = false);
    advance(&mut r, 5);
    assert_eq!(r.dispatch(&token).op, RADIO_PENDING);
    hardware::with(|h| {
        h.stopped = true;
        h.link = Link::Lost;
    });
    advance(&mut r, 6);
    advance(&mut r, 7);
    advance(&mut r, 8);
    hardware::with(|h| h.link = Link::WrongKey);
    advance(&mut r, 9);
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).data[2], 1);
    assert!(r.dispatch(&Message::new(GET, RADIO, 0)).text().starts_with(b"WIFI RECONNECTING"));
    assert_eq!(r.dispatch(&token).op, RADIO_PENDING);
    complete(&mut r, 10);
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).data[2], 0);
    let response = r.dispatch(&token);
    assert_eq!((response.op, response.value), (OFFLINE, JOIN_AUTH));
    assert_eq!(
        r.dispatch(&Message::new(GET, PROFILE, 0)).value,
        a.profile_id()
    );
    hardware::with(|h| assert_eq!(h.attempts, [1, 2, 3, 1]));
}
#[test]
fn rollback_recovers_the_old_network_on_another_ap_after_returning_the_target_error() {
    let _lock = SERIAL.lock().unwrap();
    let old = ap(1, 1, 36);
    let other_radio = ap(2, 1, 6);
    let target = ap(3, 2, 36);
    let mut r = radio(&[old, other_radio, target]);
    let first = join(&mut r, old);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&first).value, old.profile_id());

    let ticket = join(&mut r, target);
    advance(&mut r, 4);
    hardware::with(|h| h.link = Link::WrongKey);
    advance(&mut r, 5); // The requested profile refuses authentication.
    advance(&mut r, 6);
    hardware::with(|h| h.link = Link::Lost);
    advance(&mut r, 7); // The previously connected AP is unavailable.
    let reply = r.dispatch(&ticket);
    assert_eq!((reply.op, reply.value), (OFFLINE, JOIN_AUTH));
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).data[2], 1);
    hardware::with(|h| assert_eq!(h.attempts, [1, 3, 1]));

    // Only a different AP on the same saved network receives the recovery join.
    advance(&mut r, 2_006);
    hardware::with(|h| assert_eq!(h.attempts, [1, 3, 1]));
    complete(&mut r, 2_007);
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).value, old.profile_id());
    hardware::with(|h| assert_eq!(h.attempts, [1, 3, 1, 2]));
}

#[test]
fn dhcp_timeout_and_status_read_while_acquiring() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 6);
    let mut r = radio(&[a]);
    let token = join(&mut r, a);
    hardware::with(|h| h.link = Link::Up);
    advance(&mut r, 1);
    advance(&mut r, 2);
    advance(&mut r, 30_001);
    assert_eq!(r.dispatch(&Message::new(GET, NETWORK, 0)).value, 0);
    assert_eq!(r.dispatch(&token).op, RADIO_PENDING);
    advance(&mut r, 30_002);
    assert_eq!(r.dispatch(&token).value, JOIN_NO_ADDRESS);
}
#[test]
fn relink_falls_back_to_another_radio_without_an_external_ticket() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 36);
    let b = ap(2, 1, 6);
    let mut r = radio(&[a, b]);
    let token = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&token).op, OK);
    r.lost_link(5);
    hardware::with(|h| h.link = Link::Lost);
    advance(&mut r, 505);
    advance(&mut r, 506);
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).data[2], 1);
    complete(&mut r, 2506);
    assert_eq!(r.connected, a.profile_id());
    hardware::with(|h| assert_eq!(h.attempts, [1, 1, 2]));
}

#[test]
fn late_stop_unblocks_the_next_request_after_a_foreground_timeout() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 6);
    let mut r = radio(&[a]);
    let token = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&token).op, OK);
    hardware::with(|h| h.stopped = false);
    let leave = r.dispatch(&Message::new(EXECUTE, PROFILE, 0));
    advance(&mut r, 2003);
    assert_eq!(r.dispatch(&leave).op, OFFLINE);
    let next = join(&mut r, a);
    advance(&mut r, 2004);
    hardware::with(|h| assert_eq!(h.attempts.len(), 1));
    hardware::with(|h| h.stopped = true);
    complete(&mut r, 2005);
    assert_eq!(r.dispatch(&next).op, OK);
}

#[test]
fn stalled_switch_keeps_the_previous_profile_until_a_late_stop() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 6);
    let b = ap(2, 2, 36);
    let mut r = radio(&[a, b]);
    let first = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&first).op, OK);
    hardware::with(|h| h.stopped = false);
    let next = join(&mut r, b);
    for t in [2_004, 4_005, 8_006] {
        advance(&mut r, t);
    }
    assert_eq!(r.dispatch(&next).value, JOIN_NO_ANSWER);
    // Even a stop later than every backoff interval must preserve recovery.
    for t in [12_007, 20_008, 30_009, 40_010, 50_011] {
        advance(&mut r, t);
    }
    hardware::with(|h| assert_eq!(h.attempts, [1]));
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).data[2], 1);
    hardware::with(|h| h.stopped = true);
    complete(&mut r, 50_012);
    assert_eq!(r.connected, a.profile_id());
    hardware::with(|h| assert_eq!(h.attempts, [1, 1]));
}

#[test]
fn a_dhcp_offer_at_link_loss_does_not_complete_a_switch() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 6);
    let b = ap(2, 2, 36);
    let mut r = radio(&[a, b]);
    let first = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&first).op, OK);
    let next = join(&mut r, b);
    advance(&mut r, 4);
    advance(&mut r, 5);
    hardware::with(|h| {
        h.link = Link::Lost;
        h.dhcp = 1;
    });
    advance(&mut r, 6);
    assert_eq!(r.dispatch(&next).op, RADIO_PENDING);
    complete(&mut r, 7);
    let reply = r.dispatch(&next);
    assert_eq!((reply.op, reply.value), (OFFLINE, JOIN_NO_ANSWER));
    assert_eq!(r.connected, a.profile_id());
}

#[test]
fn user_disconnect_cancels_a_deferred_rollback_after_target_failure() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 6);
    let b = ap(2, 2, 36);
    let mut r = radio(&[a, b]);
    let first = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&first).op, OK);
    let next = join(&mut r, b);
    advance(&mut r, 4);
    hardware::with(|h| {
        h.link = Link::WrongKey;
        h.stopped = false;
    });
    advance(&mut r, 5);
    advance(&mut r, 2_005);
    let error = r.dispatch(&next);
    assert_eq!((error.op, error.value), (OFFLINE, JOIN_AUTH));
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).data[2], 1);
    let leave = r.dispatch(&Message::new(EXECUTE, PROFILE, 0));
    hardware::with(|h| h.stopped = true);
    advance(&mut r, 2_006);
    assert_eq!(r.dispatch(&leave).op, OK);
    complete(&mut r, 10_000);
    assert_eq!(r.connected, 0);
    hardware::with(|h| assert_eq!(h.attempts, [1, 2]));
}

#[test]
fn completed_scan_count_uses_the_current_access_point_table() {
    let _lock = SERIAL.lock().unwrap();
    let _r = radio(&[ap(1, 1, 6), ap(2, 1, 36)]);
    assert_eq!(networks::count(), 2);
    networks::forget();
    assert_eq!(networks::count(), 0);
}

#[test]
fn usb_and_profile_share_the_last_connected_signal_until_disconnect() {
    let _lock = SERIAL.lock().unwrap();
    let a = AccessPoint {
        rssi: -63,
        ..ap(1, 1, 6)
    };
    let mut r = radio(&[a]);
    let token = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&token).op, OK);
    hardware::with(|h| assert_eq!(h.signal, (6, -63)));
    assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).data[12], 0);
    hardware::with(|h| h.gtk_install_seen = true);
    unsafe {
        (*addr_of_mut!(RESULTS)).aps[0].rssi = -51;
    }
    let profile = r.dispatch(&Message::new(GET, PROFILE, 0));
    assert_eq!((profile.data[0], profile.data[1] as i8), (6, -51));
    assert_eq!(profile.data[12], 1);
    // The joined link's addresses ride in the same answer, beside the diagnostic it already had.
    let link = profile.link().expect("the answer of a joined radio with a lease carries its addresses");
    assert_eq!((link.address, link.prefix, link.router, link.dns), ([192, 168, 7, 23], 24, [192, 168, 7, 1], [192, 168, 7, 1]));
    assert_eq!((link.station, link.ap, link.mode), ([2, 0, 0, 0, 0, 9], [0; 6], [0; 2]));
    assert_eq!(profile.arg & PROFILE_SWITCH, PROFILE_SWITCH);
    unsafe {
        (*addr_of_mut!(RESULTS)).clear();
    }
    assert_eq!(r.publish_signal(), (6, -51));
    hardware::with(|h| assert_eq!(h.signal, (6, -51)));
    r.dispatch(&Message::new(EXECUTE, PROFILE, 0));
    hardware::with(|h| assert_eq!(h.signal, (0, 0)));
}

// Run the worker cell transitions alongside the actual Radio dispatcher.
#[path = "../../../runtime/lanes.rs"]
mod lanes;

#[test]
fn cancel_a_pending_join_during_association_or_dhcp_and_fence_the_next_one() {
    let _lock = SERIAL.lock().unwrap();
    for advance_to_dhcp in [false, true] {
        let a = ap(1, 1, 6);
        let b = ap(2, 2, 36);
        let mut r = radio(&[a, b]);
        let first = join(&mut r, a);
        complete(&mut r, 1);
        assert_eq!(r.dispatch(&first).op, OK);
        let pending = join(&mut r, b);
        advance(&mut r, 4);
        if advance_to_dhcp {
            advance(&mut r, 5);
        }
        let cancel = Message::new(RADIO_CANCEL, 0, pending.value);
        assert_eq!(r.dispatch(&Message::new(RADIO_CANCEL, 0, first.value)).op, INVALID);
        assert_eq!(r.dispatch(&cancel).op, OFFLINE);
        assert_eq!(r.dispatch(&pending).op, INVALID);
        assert_eq!(r.dispatch(&Message::new(GET, PROFILE, 0)).data[2], 1);
        hardware::with(|h| h.stopped = false);
        let next = join(&mut r, a);
        advance(&mut r, 7);
        hardware::with(|h| assert_eq!(h.attempts, [1, 2]));
        assert_eq!(r.dispatch(&cancel).op, INVALID);
        hardware::with(|h| h.stopped = true);
        complete(&mut r, 8);
        assert_eq!(r.dispatch(&next).value, a.profile_id());
    }
}

#[test]
fn cellular_ipc_and_wifi_failover_keep_sockets_online() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 6);
    let mut r = radio(&[a]);
    hardware::with(|h| {
        h.cell = Status {
            wanted: Wanted::On,
            sim: network::Sim::Ready,
            registered: 1,
            attached: true,
            technology: 8,
            bars: 3,
            up: 2,
            family: 6,
            mtu: 1420,
            signal: network::Signal { rsrp: -95, rssi: -72, ..network::Signal::NONE },
            mcc: Text::of(b"310"),
            mnc: Text::of(b"260"),
            operator: Text::of(b"T-Mobile USA by any other name."),
            apn: Text::of(b"fast.t-mobile.com"),
            iccid: Text::of(b"89012600000000000001"),
            imsi: Text::of(b"310260123456789"),
            ..Status::NEW
        };
        h.cell_online = true;
        h.cell_default = true;
        h.cell_clat = true;
        h.sockets_online_calls.clear();
        h.cell_route_calls.clear();
    });

    let p0 = r.dispatch(&Message::new(GET, CELLULAR, 0));
    assert_eq!(p0.op, OK);
    assert_ne!(p0.value & CELL_FLAG_AVAILABLE, 0);
    assert_ne!(p0.value & CELL_FLAG_ENABLED, 0);
    assert_ne!(p0.value & CELL_FLAG_CLAT, 0);
    assert_ne!(p0.value & CELL_FLAG_DEFAULT, 0);
    assert_eq!((p0.value >> 4) & 7, 3);
    assert_eq!(p0.arg as i16, -95);
    assert_eq!((p0.arg >> 16) as u16, 1420);
    assert_eq!(&p0.data[0..3], b"310");
    assert_eq!(&p0.data[4..7], b"260");
    assert_eq!(&p0.data[8..16], b"T-Mobile");
    assert_eq!(u32::from_le_bytes(p0.tail[0..4].try_into().unwrap()), 0xc0000004);

    let p1 = r.dispatch(&Message::new(GET, CELLULAR, 1));
    assert_eq!(p1.op, OK);
    assert_eq!(&p1.data[0..17], b"fast.t-mobile.com");

    let p2 = r.dispatch(&Message::new(GET, CELLULAR, 2));
    assert_eq!(p2.op, OK);
    assert_eq!(&p2.data[0..24], b"89012600000000000001\0\0\0\0");
    assert_eq!((&p2.data[24..32], &p2.tail[..]), (&b"31026012"[..], &b"3456789\0"[..]));
    // The rest of the operator's name.
    assert_eq!(&r.dispatch(&Message::new(GET, CELLULAR, 4)).tail[..], b"r name.\0");

    let mut set_apn = Message::new(EXECUTE, CELLULAR, CELL_CMD_SET_APN).with_arg(6);
    set_apn.put_text(b"wholesale");
    assert_eq!(r.dispatch(&set_apn).op, OK);
    let p1_after = r.dispatch(&Message::new(GET, CELLULAR, 1));
    assert_eq!(&p1_after.data[0..9], b"wholesale");

    // Join Wi-Fi -> switches default away from cell; close_link() fails back over to cell online=1.
    let token = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&token).op, OK);
    hardware::with(|h| assert_eq!(h.cell_route_calls.last().copied(), Some(1)));
    r.dispatch(&Message::new(EXECUTE, PROFILE, 0));
    hardware::with(|h| {
        assert_eq!(h.cell_route_calls.last().copied(), Some(0));
        assert_eq!(h.sockets_online_calls.last().copied(), Some(1));
    });
}

#[test]
fn active_burst_gate_yields_through_grace_window_and_idles_after() {
    let mut gate = ActiveBurstGate::new();
    let grace = 3;
    assert!(!gate.should_yield(false, 100, grace));
    assert!(gate.should_yield(true, 100, grace));
    assert!(gate.should_yield(false, 101, grace));
    assert!(gate.should_yield(false, 102, grace));
    assert!(!gate.should_yield(false, 103, grace));
    assert!(!gate.should_yield(false, 500, grace));

    // Verify u32 tick wraparound preserves exact grace duration.
    let start = u32::MAX - 1;
    assert!(gate.should_yield(true, start, grace));
    assert!(gate.should_yield(false, start.wrapping_add(2), grace));
    assert!(!gate.should_yield(false, start.wrapping_add(3), grace));
}

#[test]
fn modem_fatal_ssr_tears_down_wifi_and_cellular_to_offline() {
    let _lock = SERIAL.lock().unwrap();
    let a = ap(1, 1, 6);
    let mut r = radio(&[a]);
    hardware::with(|h| {
        h.cell = Status { wanted: Wanted::On, state: network::State::Online, up: 2, ..Status::NEW };
        h.cell_online = true;
        h.cell_default = false;
        h.cell_clat = true;
        h.sockets_online_calls.clear();
        h.cell_route_calls.clear();
    });
    let token = join(&mut r, a);
    complete(&mut r, 1);
    assert_eq!(r.dispatch(&token).op, OK);
    assert_eq!(r.connected, a.profile_id());

    // Simulate MPSS fatal SSR while both Wi-Fi was connected and Cellular was online:
    // transport becomes unavailable, leave_step succeeds cleanly (no permanent drain wedge),
    // cellular netif closes, and sockets transition to offline (0 -> ENETUNREACH).
    r.recovery = Some((r.active_profile().unwrap(), 0, 2));
    hardware::with(|h| {
        h.stopped = false;
        (h.cell.state, h.cell.up) = (network::State::Failed, 0);
    });
    assert!(r.sync_transport_available(false));
    assert!(!r.available);
    assert_eq!(r.connected, 0);
    assert!(r.recovery.is_none());
    hardware::with(|h| assert_eq!(h.stage, 1));

    // Draining must finish cleanly without returning to an endless wedge even with stopped == false.
    r.advance(10);
    assert!(!r.draining);
    assert!(r.recovery.is_none());

    // Simulate Radio::run socket online arbitration once transport is dead.
    let cell_up = r.available && unsafe { cell_netif_is_online() } != 0;
    let online = r.available && (r.connected != 0 || cell_up);
    assert!(!cell_up);
    assert!(!online);
    unsafe { open_sockets_poll(SOCKETS, online as u32) };
    hardware::with(|h| {
        assert!(!h.cell_online);
        assert_eq!(h.sockets_online_calls.last().copied(), Some(0));
    });
    r.sync_cellular();
    hardware::with(|h| assert!(!h.cell_online));
}

#[test]
fn daily_cellular_limit_stops_the_bearer_and_respects_manual_off() {
    let _lock = SERIAL.lock().unwrap();
    let mut r = radio(&[]);
    hardware::with(|h| {
        (h.cell.wanted, h.cell.sim, h.cell.state) = (Wanted::On, network::Sim::Ready, network::State::Online);
        h.cell_online = true;
        h.cell_default = true;
    });
    let budget = |day: u32, ceiling: u32| {
        let mut m = Message::new(EXECUTE, CELLULAR, CELL_CMD_METER).with_arg(ceiling);
        m.data[..4].copy_from_slice(&day.to_le_bytes());
        m
    };
    // Exhaust each durable reservation before extending it. Only the final one can stop LTE.
    for step in 1..=200 {
        let m = budget(100, step * 500_000);
        assert_eq!(r.dispatch(&m).op, OK);
        for _ in 0..499 {
            assert!(meter::admit(750, false));
            assert!(meter::admit(250, true));
        }
        if step == 200 {
            break;
        }
        assert!(meter::admit(1000, true));
        assert!(!meter::admit(1, false));
        assert_eq!(r.dispatch(&m).data[0], 0);
    }
    let m = budget(100, 100_000_000);
    // A packet larger than the balance is rejected whole.
    let before = r.dispatch(&m);
    assert_eq!(before.value + before.arg, 99_999_000);
    assert!(!meter::admit(1001, false));
    assert!(!meter::admit(1, true));
    r.sync_cellular();
    let paused = r.dispatch(&m);
    assert_eq!(paused.value + paused.arg, 99_999_000);
    assert_eq!(paused.data[0], 1);
    hardware::with(|h| {
        assert_eq!(h.cell.wanted, Wanted::Off);
        assert!(!h.cell_online)
    });
    let enable = Message::new(EXECUTE, CELLULAR, CELL_CMD_SET_ENABLED).with_arg(1);
    r.dispatch(&enable);
    hardware::with(|h| assert_eq!(h.cell.wanted, Wanted::Off));
    // An automatic stop resumes tomorrow. A manual stop stays off.
    r.dispatch(&budget(101, 100_000_000));
    r.sync_cellular();
    hardware::with(|h| assert_eq!(h.cell.wanted, Wanted::On));
    for _ in 0..100_000 {
        assert!(meter::admit(1000, true));
    }
    r.sync_cellular();
    let exact = r.dispatch(&budget(101, 100_000_000));
    assert_eq!(exact.value + exact.arg, 100_000_000);
    assert!(!meter::admit(1, false));
    hardware::with(|h| assert_eq!(h.cell.wanted, Wanted::Off));
    r.dispatch(&Message::new(EXECUTE, CELLULAR, CELL_CMD_SET_ENABLED).with_arg(0));
    r.dispatch(&budget(102, 500_000));
    r.sync_cellular();
    hardware::with(|h| assert_eq!(h.cell.wanted, Wanted::Off));
}
