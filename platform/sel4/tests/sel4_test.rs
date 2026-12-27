//! Every call of sel4.rs beside libsel4's own stub for it (stubs.c), over a kernel that notes
//! what reaches it and answers from a script: the two must ask for the same, and take the same
//! from the answer. Then what runtime/transport.rs makes of those calls. Run by test_sel4.py.
#![allow(clashing_extern_declarations)] // sel4.rs is here twice: transport.rs takes its own.
#[path = "../sel4.rs"]
mod sel4;
#[path = "../../../runtime/transport.rs"]
#[allow(dead_code)]
mod transport;
use sel4::{Buffer, Regs, Slot, Tag};
use std::cell::RefCell;

/// What the kernel sees of one entry: only what the message says it has.
#[derive(Debug, PartialEq, Clone, Default)]
struct Asked {
    call: i64,
    x0: u64,
    tag: u64,
    words: Vec<u64>,
    caps: Vec<u64>,
}
struct Kernel {
    asked: Vec<Asked>,
    /// The ticks in the timekeeper's page at each entry.
    ticks: Vec<u32>,
    /// The answer: badge, tag, and the message's words.
    badge: u64,
    tag: u64,
    words: [u64; 120],
}
thread_local!(static KERNEL: RefCell<Kernel> = const { RefCell::new(Kernel { asked: Vec::new(), ticks: Vec::new(), badge: 0, tag: 0, words: [0; 120] }) });

/// The buffer's words as the kernel lays them out: tag, 120 words, user data, 3 capabilities.
const RAW: usize = 1 + 120 + 1 + 3 + 3;
const CAPS: usize = 1 + 120 + 1;

#[no_mangle]
extern "C" fn sel4_traced(call: i64, x0: &mut u64, tag: &mut u64, regs: &mut Regs, buffer: *mut Buffer) {
    let raw = unsafe { &mut *buffer.cast::<[u64; RAW]>() };
    let (length, caps) = ((*tag & 0x7f) as usize, (*tag >> 7 & 3) as usize);
    KERNEL.with_borrow_mut(|k| {
        k.ticks.push(unsafe { (*std::ptr::addr_of!(test_page))[0] });
        k.asked.push(Asked {
            call,
            x0: *x0,
            tag: *tag,
            words: (0..length).map(|i| if i < 4 { regs[i] } else { raw[1 + i] }).collect(),
            caps: raw[CAPS..CAPS + caps].to_vec(),
        });
        // Only a call that waits for something gets an answer.
        if [sel4::SYS_CALL, sel4::SYS_RECV, sel4::SYS_NBRECV].contains(&call) {
            (*x0, *tag) = (k.badge, k.tag);
            regs.copy_from_slice(&k.words[..4]);
            raw[1 + 4..1 + 120].copy_from_slice(&k.words[4..]);
        }
    });
}

/// A small generator of test words: whole ones, small ones and the edges.
struct Words(u64);
impl Words {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        let w = self.0;
        match w >> 60 {
            0 => 0,
            1 => u64::MAX,
            2..=8 => w & 0xffff,
            _ => w,
        }
    }
}

type C = unsafe extern "C" fn(*const u64, *mut u64) -> u64;
type Rust = fn(&[u64], &mut [u64; 6]) -> i32;
fn slot(a: &[u64]) -> Slot {
    Slot { root: a[0], index: a[1], depth: a[2] as u32 }
}
fn kept(out: &mut [u64; 6], badge: u64, tag: Tag, regs: Regs) -> i32 {
    // SAFETY: a Tag is its word.
    (out[0], out[1]) = (badge, unsafe { std::mem::transmute::<Tag, u64>(tag) });
    out[2..].copy_from_slice(&regs);
    0
}

macro_rules! calls {
    ($($name:literal $c:ident $rust:expr;)*) => {{
        extern "C" { $(fn $c(a: *const u64, out: *mut u64) -> u64;)* }
        [$(($name, $c as C, $rust as Rust)),*]
    }};
}

/// Arguments that C narrows are given to both as they fit: `depth` is 8 bits wide there.
fn fit(name: &str, a: &mut [u64; 40]) {
    let mask = |a: &mut [u64; 40], i: usize, bits: u32| a[i] &= (1 << bits) - 1;
    match name {
        "call" | "send" => { mask(a, 1, 40); a[2] %= 121 }
        "reply" => { mask(a, 0, 40); a[1] %= 121 }
        "retype" | "retype_many" => { mask(a, 1, 32); mask(a, 2, 32); mask(a, 4, 32) }
        "irq_handler" => { mask(a, 1, 32); mask(a, 4, 8) }
        "irq_handler_trigger" => { mask(a, 1, 32); mask(a, 2, 1); mask(a, 5, 8); mask(a, 6, 32) }
        "cnode_copy" | "cnode_mint" | "cnode_move" => { mask(a, 2, 8); mask(a, 5, 8); mask(a, 6, 4) }
        "cnode_delete" | "cnode_revoke" | "cnode_save_caller" => mask(a, 2, 8),
        "page_map" => { mask(a, 3, 4); mask(a, 4, 3) }
        "tcb_set_affinity" => mask(a, 1, 32),
        "tcb_set_priority" | "tcb_set_max_priority" => mask(a, 2, 32),
        _ => {}
    }
}

/// The IPC buffer's place, the timekeeper's page and the served flag are one each, as in a process.
static PROCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[no_mangle]
static mut test_page: [u32; 8] = [0; 8];
#[no_mangle]
extern "C" fn component_main(_identity: u32) {}

#[test]
fn every_call_asks_and_answers_as_libsel4() {
    let _alone = PROCESS.lock();
    let calls = calls! {
        "call" c_call |a, o| unsafe { let (t, r) = sel4::call(a[0], Tag::new(a[1], 0, a[2] as usize), a[3..7].try_into().unwrap()); kept(o, 0, t, r) };
        "receive" c_receive |a, o| unsafe { let (b, t, r) = sel4::receive(a[0]); kept(o, b, t, r) };
        "try_receive" c_try_receive |a, o| unsafe { let (b, t, r) = sel4::try_receive(a[0]); kept(o, b, t, r) };
        "reply" c_reply |a, _| unsafe { sel4::reply(Tag::new(a[0], 0, a[1] as usize), a[2..6].try_into().unwrap()); 0 };
        "send" c_send |a, _| unsafe { sel4::send(a[0], Tag::new(a[1], 0, a[2] as usize), a[3..7].try_into().unwrap()); 0 };
        "signal" c_signal |a, _| unsafe { sel4::signal(a[0]); 0 };
        "try_signal" c_try_signal |a, _| unsafe { sel4::try_signal(a[0]); 0 };
        "yield" c_yield |_, _| unsafe { sel4::yield_now(); 0 };
        "retype" c_retype |a, _| unsafe { sel4::retype(a[0], a[1] as u32, a[2] as u32, a[3], a[4]) };
        "retype_many" c_retype_many |a, _| unsafe { sel4::retype_many(a[0], a[1] as u32, a[2] as u32, a[3], a[4], a[5] as usize) };
        "cnode_copy" c_cnode_copy |a, _| unsafe { sel4::cnode_copy(slot(a), slot(&a[3..]), a[6] as u32) };
        "cnode_mint" c_cnode_mint |a, _| unsafe { sel4::cnode_mint(slot(a), slot(&a[3..]), a[6] as u32, a[7]) };
        "cnode_move" c_cnode_move |a, _| unsafe { sel4::cnode_move(slot(a), slot(&a[3..])) };
        "cnode_delete" c_cnode_delete |a, _| unsafe { sel4::cnode_delete(slot(a)) };
        "cnode_revoke" c_cnode_revoke |a, _| unsafe { sel4::cnode_revoke(slot(a)) };
        "cnode_save_caller" c_cnode_save_caller |a, _| unsafe { sel4::cnode_save_caller(slot(a)) };
        "page_map" c_page_map |a, _| unsafe { sel4::page_map(a[0], a[1], a[2], a[3] as u32, a[4] as u32) };
        "page_unmap" c_page_unmap |a, _| unsafe { sel4::page_unmap(a[0]) };
        "page_invalidate" c_page_invalidate |a, _| unsafe { sel4::page_invalidate(a[0], a[1], a[2]) };
        "page_clean_invalidate" c_page_clean_invalidate |a, _| unsafe { sel4::page_clean_invalidate(a[0], a[1], a[2]) };
        "page_unify" c_page_unify |a, _| unsafe { sel4::page_unify(a[0], a[1], a[2]) };
        "page_address" c_page_address |a, o| unsafe { match sel4::page_address(a[0]) { Ok(at) => { o[0] = at; 0 } Err(e) => e } };
        "page_table_map" c_page_table_map |a, _| unsafe { sel4::page_table_map(a[0], a[1], a[2]) };
        "page_table_unmap" c_page_table_unmap |a, _| unsafe { sel4::page_table_unmap(a[0]) };
        "asid_assign" c_asid_assign |a, _| unsafe { sel4::asid_assign(a[0], a[1]) };
        "tcb_configure" c_tcb_configure |a, _| unsafe { sel4::tcb_configure(a[0], a[1], a[2], a[3], a[4], a[5], a[6]) };
        "tcb_write_registers" c_tcb_write_registers |a, _| unsafe { sel4::tcb_write_registers(a[0], a[1] & 1 != 0, a[2..38].try_into().unwrap()) };
        "tcb_set_priority" c_tcb_set_priority |a, _| unsafe { sel4::tcb_set_priority(a[0], a[1], a[2] as u32) };
        "tcb_set_max_priority" c_tcb_set_max_priority |a, _| unsafe { sel4::tcb_set_max_priority(a[0], a[1], a[2] as u32) };
        "tcb_set_affinity" c_tcb_set_affinity |a, _| unsafe { sel4::tcb_set_affinity(a[0], a[1] as u32) };
        "tcb_bind_notification" c_tcb_bind_notification |a, _| unsafe { sel4::tcb_bind_notification(a[0], a[1]) };
        "tcb_unbind_notification" c_tcb_unbind_notification |a, _| unsafe { sel4::tcb_unbind_notification(a[0]) };
        "tcb_suspend" c_tcb_suspend |a, _| unsafe { sel4::tcb_suspend(a[0]) };
        "tcb_resume" c_tcb_resume |a, _| unsafe { sel4::tcb_resume(a[0]) };
        "tcb_set_flags" c_tcb_set_flags |a, o| unsafe { match sel4::tcb_set_flags(a[0], a[1], a[2]) { Ok(flags) => { o[0] = flags; 0 } Err(e) => e } };
        "irq_handler" c_irq_handler |a, _| unsafe { sel4::irq_handler(a[0], a[1] as u32, slot(&a[2..])) };
        "irq_handler_trigger" c_irq_handler_trigger |a, _| unsafe { sel4::irq_handler_trigger(a[0], a[1] as u32, a[2] != 0, slot(&a[3..]), a[6] as u32) };
        "smc" c_smc |a, o| unsafe { let (e, r) = sel4::smc(a[0], a[1..9].try_into().unwrap()); *o = [r[0], r[1], r[2], r[3], r[4] ^ r[5], r[6] ^ r[7]]; e };
        "irq_ack" c_irq_ack |a, _| unsafe { sel4::irq_ack(a[0]) };
        "irq_set_notification" c_irq_set_notification |a, _| unsafe { sel4::irq_set_notification(a[0], a[1]) };
    };
    // None of sel4.rs's calls is missing from the list (a call is a pub unsafe fn that is not
    // `buffer`, nor `map`, whose rights test_page_rights.py runs, nor `debug_put`: this kernel has no console).
    let named = include_str!("../sel4.rs").matches("pub unsafe fn ").count();
    assert_eq!(named, calls.len() + 3, "a call of sel4.rs is not compared here");

    let mut words = Words(0x9e37_79b9_7f4a_7c15);
    let mut buffer = [0u64; RAW];
    unsafe { *std::ptr::addr_of_mut!(sel4::__sel4_ipc_buffer) = buffer.as_mut_ptr().cast() };
    for (name, c, rust) in calls {
        for round in 0..400 {
            let mut a = [0; 40];
            a.fill_with(|| words.next());
            fit(name, &mut a);
            // The kernel answers a call on an object with an error number, half of them none.
            let label = if round % 2 == 0 { 0 } else { words.next() % 11 };
            let (badge, tag) = (words.next(), label << 12 | words.next() % 121);
            let (mut script, mut stale) = ([0; 120], [0; RAW]);
            script.fill_with(|| words.next());
            stale.fill_with(|| words.next());
            let mut run = |f: &mut dyn FnMut(&mut [u64; 6]) -> i32| {
                buffer = stale;
                KERNEL.with_borrow_mut(|k| *k = Kernel { asked: Vec::new(), ticks: Vec::new(), badge, tag, words: script });
                let mut out = [0; 6];
                let error = f(&mut out);
                (error, out, KERNEL.with_borrow(|k| k.asked.clone()), buffer[1 + 4..1 + 120].to_vec())
            };
            let theirs = run(&mut |out| unsafe { c(a.as_ptr(), out.as_mut_ptr()) as i32 });
            let ours = run(&mut |out| rust(&a, out));
            assert_eq!(theirs.2.len(), if name == "tcb_set_affinity" && sel4::TCB_SET_AFFINITY == 0 { 0 } else { 1 }, "{name}");
            assert_eq!(ours.2, theirs.2, "{name}{a:x?}: what the kernel is asked");
            assert_eq!((ours.0, ours.1), (theirs.0, theirs.1), "{name}{a:x?}: what the caller gets");
            // The words past the registers, which a caller reads from the buffer.
            if ["call", "receive", "try_receive"].contains(&name) {
                assert_eq!(ours.3, theirs.3, "{name}: the buffer");
            }
        }
    }
}

#[test]
fn a_cnode_guard_is_libsel4s() {
    extern "C" {
        fn c_cnode_guard(bits: u64) -> u64;
    }
    for bits in 1..=28 {
        assert_eq!(sel4::cnode_guard(bits), unsafe { c_cnode_guard(bits as u64) }, "{bits} bits");
    }
}

/// transport.rs, by the names the processes call it.
mod c {
    extern "C" {
        pub static mut tk_on: u32;
        pub static mut ticks_per_ms: u32;
        pub fn ipc_call(endpoint: u32, words: *mut u32);
        pub fn ipc_receive(endpoint: u32, words: *mut u32) -> u32;
        pub fn ipc_try_receive(endpoint: u32, words: *mut u32) -> u32;
        pub fn ipc_reply(words: *mut u32);
        pub fn clock_init();
        pub fn ticks() -> u32;
        pub fn delay_ms(ms: u32);
        pub fn hold_cpu(on: u32);
        pub fn system_wake(reason: u32);
        pub fn timekeeper_arm_ms(ms: u32);
        pub fn timekeeper_command(operation: u32, argument: u32);
    }
}
/// "TIK1": the supervisor's timekeeper serves this process.
const LIVE: u32 = 0x314b_4954;

/// Run `body` as a process whose kernel answers `badge`, `length` words of `100 + i`; what it asked.
fn process(served: u32, badge: u64, length: u64, body: impl FnOnce()) -> (Vec<Asked>, Vec<u32>) {
    let mut buffer = [0u64; RAW];
    let words = std::array::from_fn(|i| 100 + i as u64);
    KERNEL.with_borrow_mut(|k| *k = Kernel { asked: Vec::new(), ticks: Vec::new(), badge, tag: length, words });
    unsafe {
        *std::ptr::addr_of_mut!(sel4::__sel4_ipc_buffer) = buffer.as_mut_ptr().cast();
        (c::tk_on, test_page) = (served, [0; 8]);
        c::clock_init();
    }
    body();
    KERNEL.with_borrow_mut(|k| (std::mem::take(&mut k.asked), std::mem::take(&mut k.ticks)))
}

#[test]
fn a_message_is_fourteen_words_and_what_did_not_come_is_zero() {
    let _alone = PROCESS.lock();
    let sent: [u32; 14] = std::array::from_fn(|i| 0x8000_0000 + i as u32);
    for length in [14, 5, 4, 3, 0, 20] {
        let expected: [u32; 14] = std::array::from_fn(|i| if (i as u64) < length { 100 + i as u32 } else { 0 });
        let mut m = sent;
        let (asked, _) = process(LIVE, 7, length, || unsafe { c::ipc_call(9, m.as_mut_ptr()) });
        assert_eq!(m, expected, "the answer to a call, {length} words");
        assert_eq!(asked, [Asked { call: sel4::SYS_CALL, x0: 9, tag: 14, words: sent.map(u64::from).to_vec(), caps: vec![] }]);
        m = sent;
        process(LIVE, 7, length, || assert_eq!(unsafe { c::ipc_receive(9, m.as_mut_ptr()) }, 7));
        assert_eq!(m, expected, "a received message, {length} words");
        // Without waiting, only a whole message is one; the words stay as they were otherwise.
        m = sent;
        process(LIVE, 7, length, || assert_eq!(unsafe { c::ipc_try_receive(9, m.as_mut_ptr()) }, (length == 14) as u32));
        assert_eq!(m, if length == 14 { expected } else { sent }, "a message that may not be there, {length} words");
    }
    let mut m = sent;
    let (asked, _) = process(LIVE, 0, 0, || unsafe { c::ipc_reply(m.as_mut_ptr()) });
    assert_eq!(asked, [Asked { call: sel4::SYS_REPLY, x0: 0, tag: 14, words: sent.map(u64::from).to_vec(), caps: vec![] }]);
}

#[test]
fn a_delay_sleeps_on_the_timekeeper_or_yields() {
    let _alone = PROCESS.lock();
    for (served, sleeps) in [(LIVE, true), (0, false), (LIVE | 1, false)] {
        let (mut start, mut end) = (0, 0);
        let (asked, ticks) = process(served, 0, 0, || unsafe {
            start = c::ticks();
            c::delay_ms(2);
            end = c::ticks();
        });
        let span = 2 * unsafe { c::ticks_per_ms };
        assert!(end.wrapping_sub(start) >= span, "back before its time");
        if sleeps {
            // What is left is asked for, never more than before, then the kick and the wait.
            assert!(asked.chunks(2).all(|two| (two[0].call, two[0].x0, two[1].call, two[1].x0) == (sel4::SYS_SEND, 30, sel4::SYS_RECV, 29)));
            assert!(ticks[0] <= span && ticks.windows(2).all(|t| t[1] <= t[0] && t[1] > 0));
        } else {
            assert!(!asked.is_empty() && asked.iter().all(|a| a.call == sel4::SYS_YIELD));
        }
    }
    let (asked, _) = process(LIVE, 0, 0, || unsafe { c::delay_ms(0) });
    assert_eq!(asked, [], "no time, no wait");
}

#[test]
fn the_timekeeper_is_asked_only_by_a_process_it_serves() {
    let _alone = PROCESS.lock();
    let all = || unsafe {
        c::timekeeper_arm_ms(3);
        c::timekeeper_command(1, 0x18);
        c::system_wake(4);
    };
    let (asked, _) = process(0, 0, 0, all);
    assert_eq!((asked, unsafe { test_page }), (vec![], [0; 8]));
    let (asked, _) = process(LIVE, 0, 0, all);
    assert!(asked.len() == 3 && asked.iter().all(|a| (a.call, a.x0) == (sel4::SYS_SEND, 30)));
    // A second command of the same kind is told apart by the count above the low byte.
    assert_eq!(unsafe { test_page }, [3 * unsafe { c::ticks_per_ms }, 4, 0x101, 0x18, 0, 0, 0, 0]);
    unsafe { c::timekeeper_command(1, 0x18) };
    assert_eq!(unsafe { test_page[2] }, 0x201);
    // No time asks for one tick (0 would be no signal), a very long one for the most a request holds.
    process(LIVE, 0, 0, || unsafe { c::timekeeper_arm_ms(0) });
    assert_eq!(unsafe { test_page[0] }, 1);
    process(LIVE, 0, 0, || unsafe { c::timekeeper_arm_ms(u32::MAX) });
    assert_eq!(unsafe { test_page[0] }, u32::MAX);
}

#[test]
fn radio_holds_the_cpu_and_its_delays_spin_meanwhile() {
    let _alone = PROCESS.lock();
    for (served, on, then, priority) in [(LIVE, 1, LIVE | 1, 160), (LIVE | 1, 0, LIVE, 100), (0, 1, 0, 160)] {
        let (asked, _) = process(served, 0, 0, || unsafe { c::hold_cpu(on) });
        assert_eq!(unsafe { c::tk_on }, then);
        // Its own thread, capability 12, which is also the authority.
        assert_eq!(asked, [Asked { call: sel4::SYS_CALL, x0: 12, tag: sel4::TCB_SET_PRIORITY << 12 | 1 << 7 | 1, words: vec![priority], caps: vec![12] }]);
    }
}
