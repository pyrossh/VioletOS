//! One word of memory that something else writes too: the loader, another program or a device.
use core::cell::UnsafeCell;

#[repr(transparent)]
pub struct Shared<T>(UnsafeCell<T>);
// SAFETY: only `get` and `set` reach it, one volatile access each. What has to be seen together
// has a sequence number or a barrier where it is used.
unsafe impl<T: Copy> Sync for Shared<T> {}
#[allow(dead_code)]
impl<T: Copy> Shared<T> {
    #[inline(always)]
    pub fn get(&self) -> T {
        unsafe { self.0.get().read_volatile() }
    }
    #[inline(always)]
    pub fn set(&self, value: T) {
        unsafe { self.0.get().write_volatile(value) }
    }
}
/// Text in such memory: up to its first zero, or all of it.
#[allow(dead_code)]
pub fn characters(text: &[Shared<u8>]) -> impl Iterator<Item = u8> + '_ {
    text.iter().map(Shared::get).take_while(|c| *c != 0)
}
/// Puts text there, with zeros behind it.
#[allow(dead_code)]
pub fn write(text: &[u8], to: &[Shared<u8>]) {
    to.iter().zip(text.iter().chain(core::iter::repeat(&0))).for_each(|(to, c)| to.set(*c));
}
/// From such memory into a program's own, as much as both have room for.
#[allow(dead_code)]
pub fn load(from: &[Shared<u8>], to: &mut [u8]) {
    let bytes = from.len().min(to.len());
    // SAFETY: a word of `Shared` bytes is shared as they are.
    let (first, words, last) = unsafe { from[..bytes].align_to::<Shared<u32>>() };
    let (start, rest) = to[..bytes].split_at_mut(first.len());
    let (middle, end) = rest.split_at_mut(4 * words.len());
    start.iter_mut().zip(first).for_each(|(to, from)| *to = from.get());
    middle.chunks_exact_mut(4).zip(words).for_each(|(to, from)| to.copy_from_slice(&from.get().to_ne_bytes()));
    end.iter_mut().zip(last).for_each(|(to, from)| *to = from.get());
}
/// And the other way.
#[allow(dead_code)]
pub fn store(from: &[u8], to: &[Shared<u8>]) {
    let bytes = from.len().min(to.len());
    // SAFETY: as in `load`.
    let (first, words, last) = unsafe { to[..bytes].align_to::<Shared<u32>>() };
    let (start, rest) = from[..bytes].split_at(first.len());
    let (middle, end) = rest.split_at(4 * words.len());
    first.iter().zip(start).for_each(|(to, from)| to.set(*from));
    words.iter().zip(middle.chunks_exact(4)).for_each(|(to, from)| to.set(u32::from_ne_bytes([from[0], from[1], from[2], from[3]])));
    last.iter().zip(end).for_each(|(to, from)| to.set(*from));
}
/// As much as both have room for. The memory may be uncached, where every access takes its time
/// however wide it is, so this goes by words where it can.
#[allow(dead_code)]
pub fn copy(from: &[Shared<u8>], to: &[Shared<u8>]) {
    let bytes = from.len().min(to.len());
    let (from, to) = (&from[..bytes], &to[..bytes]);
    let single = |from: &[Shared<u8>], to: &[Shared<u8>]| from.iter().zip(to).for_each(|(from, to)| to.set(from.get()));
    // SAFETY: a word of `Shared` bytes is shared as they are.
    let ((a, words, y), (b, places, z)) = unsafe { (from.align_to::<Shared<u64>>(), to.align_to::<Shared<u64>>()) };
    if a.len() != b.len() {
        return single(from, to);
    }
    single(a, b);
    words.iter().zip(places).for_each(|(from, to)| to.set(from.get()));
    single(y, z);
}
