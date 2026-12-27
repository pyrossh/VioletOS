//! The supervisor's calls to Storage, and the bank of the catalog that runs.
//!
//! Before its request loop Storage can be busy for minutes: on the handset's first boot after
//! userdata is claimed (moto-flash --take-userdata) it copies the installed apps from boot_b to
//! userdata, 12 MiB at single-sector speed, and makes the data volume. A call then would wait
//! all that time, the heartbeat would stop and the watchdog's gate would reset the phone before
//! the copy ends, every boot. So every call goes through `call`, which makes none until
//! Storage says that it serves (services/storage/storage.rs READY_PAGE).
//!
//! These are the supervisor's own statics, not fields: the package manager calls back into them
//! (`ask`, a board's `store`) while the supervisor is borrowed.

use crate::board::Board;
use crate::hooks::Hooks;
use crate::layout::{STORAGE, STORAGE_READY_VA, STORAGE_SERVING};
use crate::memory::Words;
use crate::sel4::{Cap, Tag};
use crate::{set_word, word, WATCH_BACK, WATCH_CALL};

/// Its endpoint in this group; 0: there is none.
static mut ENDPOINT: Cap = 0;
/// The page it says so in is mapped here.
static mut READY: bool = false;
/// The bank the running catalog came from: 1 or 2; 0: it is not an installed one.
#[no_mangle]
#[allow(non_upper_case_globals)]
static mut volume_bank: u32 = 0;

pub fn connect(endpoint: Cap, ready: bool) {
    unsafe { (ENDPOINT, READY) = (endpoint, ready) }
}
/// Whether Storage takes requests yet.
pub fn serving() -> bool {
    ready_page().is_some_and(|page| unsafe { page.get(0) } == STORAGE_SERVING)
}
pub fn ready_page() -> Option<Words> {
    // SAFETY: a flag, also looked at from other threads.
    unsafe { (&raw const READY).read_volatile() }.then_some(Words::at(STORAGE_READY_VA))
}
pub fn bank() -> u32 {
    unsafe { volume_bank }
}
pub fn set_bank(bank: u32) {
    unsafe { volume_bank = bank }
}
/// Call Storage with the first `words` message words, or, while it does not serve yet, answer
/// at once with none, which every caller takes as a failure.
pub fn call(words: usize) -> Tag {
    if !serving() {
        return Tag::new(0, 0, 0);
    }
    Board::watch(WATCH_CALL, STORAGE as u32, word(0) << 24 | (word(1) & 0xffff) << 8);
    let answer = crate::call(unsafe { ENDPOINT }, Tag::new(0, 0, words));
    Board::watch(WATCH_BACK, STORAGE as u32, 0);
    answer
}
/// One request of a full-system update (system/package-manager/ota.rs): the operation, a value
/// and 32 bytes; back come a value, an argument and 40 bytes.
///
/// Storage (services/storage/slotwrite.rs) writes the inactive boot slot for Settings or the
/// Agent and hashes what it reads back; only the supervisor may make that slot the next one
/// booted, after checking the manifest's signature, target and version and that Storage's digest
/// is the signed one.
pub unsafe extern "C" fn ask(op: u32, value: u32, data: *const [u32; 8], answer: *mut [u32; 12]) -> bool {
    if ENDPOINT == 0 {
        return false;
    }
    crate::clear_words();
    set_word(0, op);
    set_word(2, value);
    if let Some(data) = data.as_ref() {
        for (i, w) in data.iter().enumerate() {
            set_word(4 + i, *w);
        }
    }
    if call(14).words() != 14 || word(0) != 0 {
        return false;
    }
    if let Some(answer) = answer.as_mut() {
        for (i, w) in answer.iter_mut().enumerate() {
            *w = word(2 + i);
        }
    }
    true
}
