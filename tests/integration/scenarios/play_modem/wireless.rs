//! Single parts of Wi-Fi, with the values that its program knows, and the GPU's supplies.
use super::phone::*;
use super::shared::{copy, load, store, Shared};
use super::wifi::frames::{protection, Protection::*};
use super::wifi::keys::Group;
use super::wifi::scan::Times;
use super::whole::joined;

/// The words of the one command for a search, but the channels: those have to be all of them.
fn search() -> Vec<u32> {
    CHIP.with_borrow_mut(|chip| chip.commands.clear());
    driver().look(true);
    until("the end of it", || driver().look(false) == Some(true));
    let sent = CHIP.with_borrow_mut(|chip| std::mem::take(&mut chip.commands));
    let mut all: Vec<_> = sent.iter().filter(|command| command.0 == 0x3001).map(|command| words(&command.1)).collect();
    assert_eq!((all.len(), all[0][27] & 0xffff), (1, 4 * 36));
    let mut channels = all[0].split_off(27)[1..37].to_vec();
    (channels.sort(), channels.dedup());
    assert_eq!((channels.len(), channels[0], channels[35]), (36, 2412, 5825));
    all.remove(0)
}
fn expected(number: u32, ms: u32) -> [u32; 27] {
    [0x3001, 0x4d << 16 | 100, number, 0xa001, 0, 1, 0x17f, 50, ms, 50, 500, 0, 0, 0, 20000, 5, 0x31, 0, 36, 1, 0, 0, 0, 0, 0, 0, 0]
}
/// A search goes over all channels, a little shorter on each while the phone is in a network.
#[test]
fn a_search_without_a_network() {
    start_wifi();
    let (first, second) = (search(), search());
    assert_eq!((&first[..], &second[..]), (&expected(first[2], 150)[..], &expected(second[2], 150)[..]));
    assert_ne!(first[2], second[2]);
}
#[test]
fn a_search_from_within_a_network() {
    joined("Home");
    let words = search();
    assert_eq!(words, expected(words[2], 120));
}

#[test]
fn how_long_a_search_takes() {
    const BEGUN: u32 = 1;
    const DONE: u32 = 2;
    const HOME: u32 = 4;
    const THERE: u32 = 8;
    const PREEMPTED: u32 = 32;
    const LEFT: u32 = 256;
    let mut times = Times::NONE;
    let mut see = |all: &[(u32, u32)]| {
        all.iter().for_each(|(what, ms)| times.see(*what, *ms));
        let sample = times.sample(64);
        assert_eq!(sample >> 8 & 0xff, 64);
        [sample & 1, sample >> 16 & 0xffff, sample >> 32 & 0xffff, sample >> 48]
    };
    // Without a beginning nothing counts.
    assert_eq!(see(&[(THERE, 5), (LEFT, 8), (DONE, 9)]), [0; 4]);
    // The clock goes over its end. A channel that it never left does not count, nor the last one.
    let whole = [(BEGUN, u32::MAX - 9), (THERE, u32::MAX - 3), (LEFT, 12), (HOME, 14), (THERE, 20), (THERE, 22), (HOME, 25), (THERE, 30), (DONE, 45)];
    assert_eq!(see(&whole), [1, 55, 2, 16]);
    assert_eq!(see(&[(BEGUN, 20), (THERE, 20), (LEFT, 80_000), (DONE, 90_000)]), [1, 0xffff, 1, 0xffff]);
    assert_eq!(see(&[(BEGUN, 0), (THERE, 10), (PREEMPTED, 27), (DONE, 30)]), [0; 4]);
}

/// Whether a frame came with the network's key: what the hardware's description of it says.
#[test]
fn frames_with_the_wrong_keys() {
    const DONE: u32 = 1 << 31;
    const IN_CLEAR: u32 = 1 << 24;
    const WHOLE: u32 = 1 << 14 | 1 << 15;
    const FROM_AIR: u32 = 1 << 8;
    let key = |kind: u32, protected: bool| kind << 28 | (protected as u32) << 13;
    let [good, none, other] = [key(6, true), key(7, false), key(4, true)];
    let says = |attention: u32, mpdu: u32| protection(true, attention, mpdu, FROM_AIR, WHOLE);
    assert_eq!(says(DONE, good), Good);
    for (attention, mpdu) in [(DONE, none), (DONE | IN_CLEAR, key(6, false)), (DONE, other), (DONE | 1 << 29, good)] {
        assert_eq!(says(attention, mpdu), Refused, "{attention:x} {mpdu:x}");
    }
    // It is not sure, says two things, or nothing that is known.
    let two = [(DONE, key(6, false)), (DONE, key(7, true)), (DONE | IN_CLEAR, good), (DONE | 1 << 28, good), (DONE, key(15, true)), (0, none)];
    assert!(two.iter().all(|(attention, mpdu)| says(*attention, *mpdu) == Unknown));
    assert!([3, 4, 7, 8, 9, 13, 16, 17, 26, 27, 30].iter().all(|bit| says(DONE | 1 << bit, other) == Unknown));
    // A part of a frame, one in another form, or not an ordinary one.
    for (ordinary, form, end) in [(false, FROM_AIR, WHOLE), (true, 0, WHOLE), (true, FROM_AIR, 1 << 14), (true, FROM_AIR, 1 << 15), (true, FROM_AIR, WHOLE | 1 << 18)] {
        assert_eq!(protection(ordinary, DONE, none, form, end), Unknown);
    }
}

/// USB shows whether the program ever took a new key for the group.
#[test]
fn the_first_new_key_for_everybody() {
    // The key's number, for everybody, once the network's first keys are there.
    let mut group = Group::NEW;
    let heard = |group: &mut Group, number: u32| group.installed(number, 1, 0, true);
    group.given(1, true, false);
    group.given(0, false, true);
    assert!(!heard(&mut group, 1) && !heard(&mut group, 0));
    // The first one's number again: its answer may be that of the first.
    group.given(1, true, true);
    assert!(!heard(&mut group, 1));
    // Two at once: each has its own. Not another device's, another access point's or kind.
    group.given(2, true, true);
    group.given(3, true, true);
    assert!(!group.installed(2, 0, 0, true) && !group.installed(2, 1, 1, true) && !group.installed(2, 1, 0, false) && !heard(&mut group, 4));
    assert!(heard(&mut group, 3) && heard(&mut group, 2) && !heard(&mut group, 2));
    // Twice with one number before the first answer: nobody knows which it is.
    group.given(0, true, true);
    group.given(0, true, true);
    assert!(!heard(&mut group, 0));
}

/// Between memory that others see and a program's own, by words where it can: no byte beside it
/// changes, whatever the places are.
#[test]
fn copies_at_all_places() {
    let pattern: Vec<u8> = (0..1600).map(|i| (i * 31) as u8).collect();
    let shared = |bytes: &[u8]| -> &'static [Shared<u8>] { super::machine::shared(bytes) };
    let (from, there) = (shared(&pattern), shared(&[0; 1600]));
    for bytes in (0..80).chain([1499, 1514, 1518]) {
        for (a, b) in (0..9).flat_map(|a| (0..9).map(move |b| (a, b))) {
            let good = |to: &[u8]| {
                let beside = |bytes: &[u8]| bytes.iter().all(|byte| *byte == 0xa5);
                to[b..b + bytes] == pattern[a..a + bytes] && beside(&to[..b]) && beside(&to[b + bytes..])
            };
            let clear = || there.iter().for_each(|byte| byte.set(0xa5));
            let seen = || there[..bytes + 20].iter().map(Shared::get).collect::<Vec<_>>();
            let mut own = vec![0xa5; bytes + 20];
            load(&from[a..a + bytes], &mut own[b..b + bytes]);
            assert!(good(&own));
            clear();
            store(&pattern[a..a + bytes], &there[b..b + bytes]);
            assert!(good(&seen()));
            clear();
            copy(&from[a..a + bytes], &there[b..b + bytes]);
            assert!(good(&seen()), "{bytes} from {a} to {b}");
        }
    }
}

/// The GPU's top speed needs four supplies. The supervisor asks for them on the page.
#[test]
#[cfg(fogona_gpu_governor)]
fn supplies_for_the_gpu() {
    use super::modem::network::Wanted;
    const ALL: [(&str, u64); 4] = [("rwmx", 128), ("rwcx", 416), ("clk2", 2_042_969), ("bslv", 4_185_000_000)];
    let now = || ALL.map(|(what, _)| POWER.with_borrow(|power| power.now(what, 0)));
    let up = || now() == ALL.map(|(_, value)| Some(value));
    let asked = || POWER.with_borrow(|power| power.votes.iter().filter(|vote| vote.number == 0 && !vote.asleep && ALL.iter().any(|all| all.0 == vote.what)).count());
    let (driver, out) = (start(), &page().votes);
    let want = |value: u32| page().votes_wanted.set(value);
    // Nothing goes before it is asked for.
    for value in [0, 2, 3, 4] {
        want(value);
        turns(10);
    }
    assert_eq!((asked(), out.magic.get()), (0, 0));
    want(1);
    turn();
    assert!(up());
    assert_eq!((asked(), out.status.get(), out.serial.get() & 1, out.magic.get()), (4, 3, 0, super::handoff::VOTES));
    let first = out.sent[0].sequence.get();
    assert!(out.sent.iter().zip(first..).all(|(sent, number)| (sent.sequence.get(), sent.status.get()) == (number, 1) && sent.end.get() > sent.begin.get()));
    turns(10_000);
    assert_eq!(asked(), 4);

    // The mobile data path needs less of two of them, and later nothing: they stay up.
    driver.want(Wanted::On);
    until("the data path", || driver.data().ready());
    assert!(up() && asked() > 4 && out.status.get() == 3);
    driver.want(Wanted::Off);
    until("no data path", || !POWER.with_borrow(|power| power.data_path()));
    assert!(up() && out.status.get() == 3);
    // One of those votes is refused. Nobody knows what the supply is now: up again, a bit later.
    POWER.with_borrow_mut(|power| power.refuses = vec!["clk2"]);
    driver.want(Wanted::On);
    until("a refusal", || {
        assert_ne!(out.status.get() & 6, 6, "ready, and not");
        out.status.get() & 6 == 4
    });
    POWER.with_borrow_mut(|power| power.refuses.clear());
    until("another try", || out.status.get() == 3);
    assert!(up());
    driver.want(Wanted::Off);
    until("no data path", || !POWER.with_borrow(|power| power.data_path()));

    want(0);
    turns(6000);
    if !cfg!(fogona_gpu_vote_release) {
        assert!(up() && out.status.get() == 3);
        return;
    }
    // Back to what Radio itself wanted last, and the other way round.
    assert_eq!((now(), out.status.get()), ([0, 0, 200_000, 0].map(Some), 0));
    let last = POWER.with_borrow(|power| power.votes.iter().rev().take(4).map(|vote| vote.what.clone()).collect::<Vec<_>>());
    assert_eq!(last, ["rwmx", "rwcx", "clk2", "bslv"]);

    // The power processor says nothing: three tries, for the first of them alone, and not ready.
    let silent = |what: Vec<&'static str>| POWER.with_borrow_mut(|power| power.ignores = what);
    let before = asked();
    (silent(vec!["rwmx", "bslv"]), want(1));
    turns(30_000);
    assert_eq!((asked(), out.status.get() & 2), (before + 3, 0));
    silent(vec![]);
    turns(6000);
    assert_eq!((asked(), out.status.get() & 2), (before + 3, 0), "until Radio starts again");
}
/// The same with a power processor that forgets to answer on the way down.
#[test]
#[cfg(all(fogona_gpu_governor, fogona_gpu_vote_release))]
fn supplies_that_the_gpu_no_longer_needs() {
    start();
    let out = &page().votes;
    let state = || POWER.with_borrow(|power| (power.votes.len(), power.now("rwmx", 0)));
    page().votes_wanted.set(1);
    turn();
    assert_eq!(out.status.get(), 3);
    POWER.with_borrow_mut(|power| power.ignores = vec!["clk2"]);
    page().votes_wanted.set(0);
    let before = state().0;
    turns(40_000);
    // Three tries, two votes each, and it counts as held: but not as ready.
    assert_eq!((state(), out.status.get() & 2), ((before + 6, Some(128)), 0));
    POWER.with_borrow_mut(|power| power.ignores.clear());
    page().votes_wanted.set(1);
    turns(6000);
    assert_eq!(out.status.get(), 3);
    page().votes_wanted.set(0);
    turns(6000);
    assert_eq!((out.status.get(), state().1), (0, Some(0)));
}
