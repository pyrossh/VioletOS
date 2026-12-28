//! What Radio says of itself on the page that it shares with the supervisor, which shows it over
//! USB: the last thing that happened, how far Wi-Fi is, and what happened to it.
use super::handoff::{Handoff, Wifi};
use super::machine::{self, barrier};
use super::shared::Shared;

/// The page the loader, Radio and the supervisor share.
pub fn page() -> &'static Handoff {
    // SAFETY: it is mapped as long as Radio runs, and all in it is `Shared`.
    unsafe { machine::page(0xc680_2000) }
}
/// Milliseconds since the phone started.
pub fn now_ms() -> u64 {
    machine::ticks() / (machine::frequency() / 1000)
}

const CRASH: &[u8] = b"CRASH: ";

fn show(parts: &[&[u8]], detail: u64) {
    let page = page();
    let text = parts.iter().copied().flatten().copied().take_while(|c| *c != 0).take(63);
    page.last_event.iter().zip(text.chain([0])).for_each(|(to, c)| to.set(c));
    page.detail.set(detail);
}
/// The last thing that happened. Why the modem crashed stays that, whatever comes after it.
pub fn note(what: &str, detail: u64) {
    let crashed = page().last_event.iter().zip(CRASH).all(|(there, c)| there.get() == *c);
    if !crashed {
        show(&[what.as_bytes()], detail);
    }
}
pub fn note_crash(why: &[u8]) {
    show(&[CRASH, why], 0x421);
}

/// How far Wi-Fi is: 1 nothing, 2 ready, 4 joining, 5 an address is missing, 6 connected.
pub fn stage(stage: u32) {
    page().stage.set(stage);
}
/// What happened to Wi-Fi, by its number on the page.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(u32)]
pub enum Event {
    ScanDone = 1,
    ScanFailed = 2,
    LinkLost = 3,
    StopTimeout = 4,
    /// Its answer about a new key for the group is on its way.
    GroupAnswered = 5,
    WrongKey = 6,
    Address = 7,
    NoAddress = 8,
    /// Nothing comes from the modem any more, and why (link.rs).
    ModemLost = 9,
}
fn more(count: &Shared<u32>) {
    count.set(count.get().wrapping_add(1));
}
pub fn event(what: Event, detail: u32) {
    let (page, head) = (page(), page().wifi_head.get());
    let place = &page.wifi_events[head as usize % 16];
    place.ms.set(now_ms() as u32);
    place.code.set(what as u32);
    place.detail.set(detail);
    let all = &page.wifi;
    match what {
        Event::ScanDone => more(&all.scan_ok),
        Event::ScanFailed => more(&all.scan_fail),
        Event::LinkLost => {
            more(&all.link_lost);
            page.wifi_reason.set(detail);
        }
        Event::StopTimeout => more(&page.wifi_stop_failures),
        Event::WrongKey => more(&all.auth_fail),
        Event::Address => more(&all.dhcp_ok),
        Event::NoAddress => more(&all.dhcp_fail),
        Event::ModemLost => more(&all.transport_lost),
        Event::GroupAnswered => more(&page.wifi_rekeys),
    }
    barrier();
    page.wifi_head.set(head.wrapping_add(1));
}
/// One of the counts of Wi-Fi goes up.
pub fn count(which: impl FnOnce(&'static Wifi) -> &'static Shared<u32>) {
    more(which(&page().wifi));
}
/// The channel of the access point, and how strong it is (dBm, 0: nobody knows).
pub fn signal(channel: u32, dbm: i32) {
    let weak = if (-128..0).contains(&dbm) { -dbm as u32 } else { 0 };
    page().wifi.link_sample.set(weak << 8 | channel);
}
/// How many new keys the group got, why the last link was lost, and whether the program ever took
/// a new key.
pub fn counts() -> (u32, u32, bool) {
    let page = page();
    (page.wifi_rekeys.get(), page.wifi_reason.get(), page.wifi.gtk_install_seen.get() != 0)
}
