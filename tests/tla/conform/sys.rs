//! The kernel, as far as the process manager and the Open Runtime use it: capabilities, what they are
//! made from, mappings, and threads with their messages.
use super::*;
pub const PAGE_BITS: u32 = 12;
pub const PAGE: usize = 1 << PAGE_BITS;
/// (each harness gives the pool as many of them as it needs)
pub const POOL_PAGES: usize = 32;
pub const POOL_BITS: &[u32] = &[];
pub const POOL_CNODE_BITS: u32 = 1;
pub const fn slots_needed(_: usize, _: usize) -> usize {
    0
}
pub const PAGE_OBJECT: Object = Object::SmallPage;
pub const POOL_VA: usize = 0;
pub const SLOTS: u32 = 1 << 20;
pub const SLOT_DYNAMIC: u32 = 64;
pub const SLOT_KERNEL: u32 = 6;
pub const SLOT_PD: u32 = 4;
pub const SLOT_POOL: u32 = 16;
pub const SLOT_REPLY: u32 = 31;
pub const FAILED_LOOKUP: i32 = 6;
pub const SCHED_CONTEXT_BITS: u32 = 8;
const IN_USE: i32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Object {
    PageDirectory,
    PageTable,
    SmallPage,
    CNode,
    Tcb,
    Reply,
    SchedContext,
}
/// What a thread is at. `Asks`: its message waits for the Open Runtime, with this badge; how it was
/// sent, as Calls.tla has it. `Waits`: for the answer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Is {
    Stopped,
    Runs,
    Asks { badge: u32, how: &'static str },
    Waits,
}
#[derive(Clone, Copy, Debug)]
pub struct Thread {
    /// Its app's capability table, and where in it its fault endpoint is.
    pub cnode: u32,
    pub number: u32,
    pub is: Is,
}
#[derive(Default)]
pub struct Hardware {
    /// Objects by slot, and the untyped memory each was made from.
    pub made: BTreeMap<u32, (Object, u32)>,
    /// The copies of pages' capabilities: which page.
    pub frames: BTreeMap<u32, u32>,
    /// How they are mapped: address space, address, writable.
    pub mapped: BTreeMap<u32, (u32, u64, bool)>,
    /// Pages the Open Runtime sees.
    pub seen: BTreeSet<u32>,
    /// The badge on each fault endpoint, by app's capability table and place in it.
    pub endpoints: BTreeMap<(u32, u32), u32>,
    pub threads: BTreeMap<u32, Thread>,
    /// The Open Runtime's capabilities to threads, and to answer the calls it saved.
    pub given: BTreeMap<u32, u32>,
    pub saved: BTreeMap<u32, u32>,
    /// The thread whose call it serves.
    pub caller: Option<u32>,
}
impl Hardware {
    /// Thread `number` of the app whose kernel memory is `slice`.
    pub fn thread(&self, slice: u32, number: u32) -> Option<u32> {
        self.threads.iter().find(|(tcb, t)| self.made[tcb].1 == slice && t.number == number).map(|(tcb, _)| *tcb)
    }
    /// An answer for thread `t`.
    pub fn answer(&mut self, t: Option<u32>) {
        if let Some(t) = t.and_then(|t| self.threads.get_mut(&t)) {
            assert_eq!(t.is, Is::Waits);
            t.is = Is::Runs;
        }
    }
    /// Nobody can answer a call that thread `t` made before.
    pub fn uncall(&mut self, t: u32) {
        self.saved.retain(|_, s| *s != t);
        self.caller = self.caller.filter(|c| *c != t);
    }
}
thread_local! {
    pub static HW: RefCell<Hardware> = RefCell::default();
    static MEMORY: *mut u8 = Box::leak(vec![[0u64; 512]; POOL_PAGES].into_boxed_slice()).as_mut_ptr() as *mut u8;
}
fn hw<T>(f: impl FnOnce(&mut Hardware) -> T) -> T {
    HW.with_borrow_mut(f)
}
pub fn pool_base() -> usize {
    MEMORY.with(|m| *m as usize)
}
pub fn heap_low() -> bool {
    false
}
pub fn mcs() -> bool {
    false
}
pub fn retype(untyped: u32, o: Object, _bits: u32, slot: u32) -> Result<(), i32> {
    hw(|h| if h.made.insert(slot, (o, untyped)).is_some() { Err(IN_USE) } else { Ok(()) })
}
pub fn revoke(untyped: u32) {
    hw(|h| {
        h.made.retain(|_, (_, from)| *from != untyped);
        let made = &h.made;
        h.mapped.retain(|_, (pd, _, _)| made.contains_key(pd));
        h.endpoints.retain(|(cnode, _), _| made.contains_key(cnode));
        h.threads.retain(|t, _| made.contains_key(t));
        h.given.retain(|_, t| made.contains_key(t));
        h.saved.retain(|_, t| made.contains_key(t));
        h.caller = h.caller.filter(|t| made.contains_key(t));
    });
}
pub fn asid_assign(_: u32) -> Result<(), i32> {
    Ok(())
}
pub fn pt_map(_: u32, _: u32, _: u64) -> Result<(), i32> {
    Ok(())
}
pub fn pt_unmap(_: u32) -> Result<(), i32> {
    Ok(())
}
pub fn copy(dest: u32, src: u32) -> Result<(), i32> {
    hw(|h| if h.frames.insert(dest, src).is_some() { Err(IN_USE) } else { Ok(()) })
}
pub fn move_cap(_: u32, _: u32) -> Result<(), i32> {
    unreachable!("only for replies")
}
pub fn delete(slot: u32) {
    hw(|h| {
        h.mapped.remove(&slot);
        h.frames.remove(&slot);
    });
}
pub fn page_map(frame: u32, pd: u32, va: u64, writable: bool, exec: bool) -> Result<(), i32> {
    assert!(!(writable && exec));
    hw(|h| {
        assert!(h.made.get(&pd).is_some_and(|o| o.0 == Object::PageDirectory), "an address space that is gone");
        assert!(h.frames.contains_key(&frame));
        h.mapped.insert(frame, (pd, va, writable));
        Ok(())
    })
}
pub fn page_unmap(frame: u32) {
    hw(|h| h.mapped.remove(&frame));
}
pub fn page_unify(_: u32) {}
pub fn mint_fault_ep(cnode: u32, slot: u32, _: u32, badge: u32, _: u32) -> Result<(), i32> {
    hw(|h| if h.endpoints.insert((cnode, slot), badge).is_some() { Err(IN_USE) } else { Ok(()) })
}
pub fn tcb_configure(tcb: u32, fault_ep: u32, cnode: u32, _: u32, _: u32) -> Result<(), i32> {
    hw(|h| {
        assert!(h.made[&tcb].0 == Object::Tcb && h.endpoints.contains_key(&(cnode, fault_ep)));
        h.threads.insert(tcb, Thread { cnode, number: fault_ep, is: Is::Stopped });
        Ok(())
    })
}
pub fn give_runtime(dest: u32, tcb: u32) -> Result<(), i32> {
    hw(|h| if h.given.insert(dest, tcb).is_some() { Err(IN_USE) } else { Ok(()) })
}
pub fn runtime_show(_: &mut pool::Kernel, _: &pool::Pool, index: u32) -> bool {
    hw(|h| h.seen.insert(index))
}
pub fn runtime_hide(_: &pool::Pool, index: u32) {
    hw(|h| h.seen.remove(&index));
}
