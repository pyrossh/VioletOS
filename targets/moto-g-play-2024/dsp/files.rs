//! The files the audio processor asks for. Its programs have no disk: they open, read and write
//! files by remote calls, which Android answers from its own. Here some are part of the image
//! (fixed_files.rs); what is written stays in memory until the phone restarts.
//!
//! A call is a word that says which it is and how many pieces it takes and returns, and a buffer
//! with the pieces. The audio processor can change that memory at any time: every byte of it is
//! read once.
use super::{fixed_files::FIXED, Shared};

/// Whom a call is for.
const OPENER: u32 = 0;
const FILES: u32 = 0x1001;
const MEMORY: u32 = 0x1002;
const MESSAGES: u32 = 0x1003;

/// A call's result, as its caller knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Error {
    NoSuchFile = 2,
    NotOpen = 9,
    NotAllowed = 13,
    BadCall = 14,
    Unknown = 20,
    Full = 28,
}
use Error::*;
type Result<T = ()> = core::result::Result<T, Error>;

const PIECES: usize = 8;
const PATH: usize = 111;
/// Written files and folders keep their path and their bytes in blocks of this size.
const BLOCK: usize = 128;
const BLOCKS: usize = 1536;
/// The memory for them.
pub const MEMORY_BYTES: usize = BLOCK * BLOCKS;
/// Instead of the block after one: it is free, or the last. The first block is never used.
const FREE: u16 = 0;
const END: u16 = u16::MAX;

pub type Memory<'a> = &'a [Shared<u8>];

/// All zeros before `start`, so that it takes no room in the image.
pub struct Files<'a> {
    memory: Option<Memory<'a>>,
    /// The block after each: a file's blocks are a chain.
    next: [u16; BLOCKS],
    written: [Option<File>; 256],
    folders: [Option<u16>; 32],
    open: [Open; 96],
    listed: [Option<Listing>; 8],
    settings: [Option<Setting>; 8],
}
#[derive(Clone, Copy)]
struct File {
    /// The block with its path, and the first with its bytes.
    path: u16,
    first: u16,
    size: u32,
}
#[derive(Clone, Copy)]
struct Open {
    source: Source,
    writable: bool,
    at: u32,
    ended: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Source {
    /// The zero that `NONE` is made of: this is no open file.
    Closed,
    Fixed(u16),
    Written(u16),
    /// Deleted since it was opened.
    Gone,
}
#[derive(Clone, Copy)]
struct Listing {
    folder: Text<PATH>,
    /// How many entries it told of or left out.
    at: u16,
}
#[derive(Clone, Copy)]
struct Setting {
    name: Text<31>,
    value: Text<95>,
}

impl<'a> Files<'a> {
    pub const NONE: Self = Files {
        memory: None,
        next: [FREE; BLOCKS],
        written: [None; 256],
        folders: [None; 32],
        open: [Open { source: Source::Closed, writable: false, at: 0, ended: false }; 96],
        listed: [None; 8],
        settings: [None; 8],
    };
    /// Forgets everything, and keeps files in this memory from now on.
    pub fn start(&mut self, memory: &'a [Shared<u8>; MEMORY_BYTES]) {
        *self = Self::NONE;
        self.memory = Some(memory);
    }

    /// Answers a call. The result's number and how much of `out` the answer takes.
    pub fn answer(&mut self, whom: u32, call: u32, given: Memory, out: Memory) -> (u32, u32) {
        let Some((call, used)) = Call::read(call, given, out) else { return (BadCall as u32, 0) };
        let result = match whom {
            OPENER => self.opener(&call),
            FILES => self.file_call(&call),
            MESSAGES | MEMORY => Ok(()),
            _ => Err(Unknown),
        };
        (result.map_or_else(|error| error as u32, |_| 0), used as u32)
    }

    /// The programs that take calls, by name.
    fn opener(&mut self, call: &Call) -> Result {
        match call.what {
            0 => {
                call.needs(&[8, 0], &[8, 0])?;
                let whom = match call.text::<PATH>(1)?.get() {
                    b"apps_std" => FILES,
                    b"apps_mem" => MEMORY,
                    b"adspmsgd_apps" => MESSAGES,
                    _ => {
                        if call.out[1].len() >= 10 {
                            put(call.out[1], b"not found");
                        }
                        return call.words(&[0, NoSuchFile as u32]);
                    }
                };
                call.words(&[whom, 0])
            }
            1 => Ok(()),
            _ => Err(Unknown),
        }
    }

    fn file_call(&mut self, call: &Call) -> Result {
        match call.what {
            // Open: the lengths of the path and the mode, and both.
            0 => {
                call.needs(&[8, 0, 0], &[4])?;
                let handle = self.open(call.path(1)?.get(), call.text::<15>(2)?.get())?;
                call.words(&[handle])
            }
            // Write out what is buffered, close, start again, forget the end, write to disk.
            what @ (2 | 3 | 11 | 14 | 23) => {
                call.needs(&[4], &[])?;
                let handle = call.word(0, 0);
                let open = self.opened(handle)?;
                match what {
                    3 => self.open[handle as usize - 1].source = Source::Closed,
                    11 => (open.at, open.ended) = (0, false),
                    14 => open.ended = false,
                    _ => {}
                }
                Ok(())
            }
            4 => {
                call.needs(&[8], &[8, 0])?;
                let (handle, wanted) = (call.word(0, 0), call.word(0, 4));
                let to = call.out[1].get(..wanted as usize).ok_or(BadCall)?;
                let open = *self.opened(handle)?;
                let read = self.read(&open, to);
                let open = self.opened(handle)?;
                open.at += read;
                open.ended |= read < wanted;
                let ended = open.ended;
                call.words(&[read, ended as u32])
            }
            5 => {
                call.needs(&[8, 0], &[8])?;
                let (handle, bytes) = (call.word(0, 0), call.word(0, 4));
                let from = call.given[1].get(..bytes as usize).ok_or(BadCall)?;
                let (at, file) = self.writable(handle)?;
                let end = at.checked_add(bytes).ok_or(Full)?;
                if end > self.file(file).size {
                    self.resize(file, end)?;
                }
                let place = self.bytes(self.file(file).first, at);
                place.zip(from).for_each(|(to, byte)| to.set(byte.get()));
                self.opened(handle)?.at = end;
                call.words(&[bytes, 0])
            }
            // Where it is, how long, at its end?, in error?, its number.
            what @ (8 | 10 | 12 | 13 | 25) => {
                call.needs(&[4], &[0])?;
                let handle = call.word(0, 0);
                let open = *self.opened(handle)?;
                match what {
                    10 => call.long(0, self.size(open.source) as u64),
                    8 => call.words(&[open.at]),
                    12 => call.words(&[open.ended as u32]),
                    25 => call.words(&[handle]),
                    _ => call.words(&[0]),
                }
            }
            // Go to a place, from the start, from here or from the end.
            9 => {
                call.needs(&[12], &[])?;
                let handle = call.word(0, 0);
                let open = *self.opened(handle)?;
                let from = match call.word(0, 8) {
                    0 => 0,
                    1 => open.at,
                    2 => self.size(open.source),
                    _ => return Err(BadCall),
                };
                let at = from.checked_add_signed(call.word(0, 4) as i32).ok_or(BadCall)?;
                let open = self.opened(handle)?;
                (open.at, open.ended) = (at, false);
                Ok(())
            }
            // A variable: how long it is with its zero, and as much as there is room for.
            16 => {
                call.needs(&[8, 0], &[4, 0])?;
                let value = self.setting(call.text::<39>(1)?.get()).ok_or(NoSuchFile)?.value;
                if let Some(room) = call.out[1].len().checked_sub(1) {
                    put(call.out[1], &value.get()[..value.get().len().min(room)]);
                }
                call.words(&[value.get().len() as u32 + 1])
            }
            17 => {
                call.needs(&[12, 0, 0], &[])?;
                self.set(call.text::<39>(1)?.get(), call.text::<95>(2)?.get(), call.word(0, 8) != 0)
            }
            // Open, looking in the folders that a variable names.
            19 => {
                call.needs(&[16, 0, 0, 0, 0], &[4])?;
                let handle = self.find_and_open(call)?;
                call.words(&[handle])
            }
            // A line.
            20 => {
                call.needs(&[8], &[4, 1])?;
                let (handle, room) = (call.word(0, 0), call.word(0, 4));
                let to = call.out[1].get(..room as usize).filter(|to| !to.is_empty()).ok_or(BadCall)?;
                let open = *self.opened(handle)?;
                let mut read = self.read(&open, &to[..to.len() - 1]);
                if let Some(end) = to[..read as usize].iter().position(|c| c.get() == b'\n') {
                    read = end as u32 + 1;
                }
                to[read as usize..].iter().for_each(|c| c.set(0));
                let size = self.size(open.source);
                let open = self.opened(handle)?;
                open.at += read;
                open.ended |= read == 0 && open.at >= size;
                let ended = open.ended;
                call.words(&[ended as u32])
            }
            // The folders that a variable names: none.
            21 => Ok(()),
            22 => {
                call.needs(&[4, 0], &[1])?;
                let path = call.path(1)?;
                call.out[0][0].set((self.find(path.get()).is_some() || self.is_folder(path.get())) as u8);
                Ok(())
            }
            24 => {
                call.needs(&[4, 0], &[])?;
                let Some(Source::Written(file)) = self.find(call.path(1)?.get()) else { return Err(NoSuchFile) };
                self.delete(file);
                Ok(())
            }
            // List a folder, stop that, the next entry.
            26 => {
                call.needs(&[4, 0], &[8])?;
                let folder = call.path(1)?;
                if !self.is_folder(folder.get()) {
                    return Err(NoSuchFile);
                }
                let free = self.listed.iter().position(Option::is_none).ok_or(Full)?;
                self.listed[free] = Some(Listing { folder, at: 0 });
                call.long(0, free as u64 + 1)
            }
            27 => {
                call.needs(&[8], &[])?;
                *self.listing(call)? = None;
                Ok(())
            }
            28 => {
                call.needs(&[8], &[264])?;
                let mut listing = self.listing(call)?.ok_or(NotOpen)?;
                if let Some((number, name)) = self.next_entry(&mut listing) {
                    call.words(&[number])?;
                    put(&call.out[0][4..260], name.get());
                } else {
                    call.out[0][260].set(1);
                }
                *self.listing(call)? = Some(listing);
                Ok(())
            }
            29 => {
                call.needs(&[8, 0], &[])?;
                self.make_folder(call.path(1)?.get())
            }
            // Remove a folder: it stays.
            30 => Ok(()),
            31 => {
                call.needs(&[4], &[])?;
                self.later_call(call)
            }
            _ => Err(Unknown),
        }
    }

    /// The calls that came later, whose number is in the first piece.
    fn later_call(&mut self, call: &Call) -> Result {
        match call.word(0, 0) {
            // What is known of a file.
            31 => {
                call.needs(&[8, 0], &[96])?;
                let path = call.path(1)?;
                let source = self.find(path.get());
                let (number, mode) = match source {
                    Some(Source::Written(file)) => (1000 + file as u64, 0o100644),
                    Some(Source::Fixed(file)) => (100 + file as u64, 0o100444),
                    _ if self.is_folder(path.get()) => (50, 0o040755),
                    _ => return Err(NoSuchFile),
                };
                call.long(8, 1)?;
                call.long(0x10, number)?;
                call.long(0x18, 1 << 32 | mode)?;
                call.long(0x28, source.map_or(0, |s| self.size(s)) as u64)
            }
            // Make it this long.
            32 => {
                call.needs(&[12], &[])?;
                let (handle, size) = (call.word(0, 4), call.word(0, 8));
                let (_, file) = self.writable(handle)?;
                self.resize(file, size)?;
                let open = self.opened(handle)?;
                open.at = open.at.min(size);
                Ok(())
            }
            33 => {
                call.needs(&[12, 0, 0], &[])?;
                let (old, new) = (call.path(1)?, call.path(2)?);
                let file = self.find_written(old.get()).ok_or(NoSuchFile)?;
                if let Some(there) = self.find_written(new.get()).filter(|there| *there != file) {
                    self.delete(there);
                }
                put(self.block(self.file(file).path), new.get());
                Ok(())
            }
            // Open, and how long it is; close; open with a variable's folders.
            34 => {
                call.needs(&[12, 0, 0], &[8])?;
                let handle = self.open(call.path(1)?.get(), call.text::<15>(2)?.get())?;
                let source = self.opened(handle)?.source;
                call.words(&[handle, self.size(source)])
            }
            35 => {
                call.needs(&[8], &[])?;
                let handle = call.word(0, 4);
                self.opened(handle)?;
                self.open[handle as usize - 1].source = Source::Closed;
                Ok(())
            }
            36 => {
                call.needs(&[20, 0, 0, 0, 0], &[8])?;
                let handle = self.find_and_open(call)?;
                let source = self.opened(handle)?.source;
                call.words(&[handle, self.size(source)])
            }
            _ => Err(Unknown),
        }
    }

    // Open files.
    fn open(&mut self, path: &[u8], mode: &[u8]) -> Result<u32> {
        let has = |c| mode.contains(&c);
        let writable = has(b'w') || has(b'a') || has(b'+');
        let mut source = self.find(path);
        if writable {
            let file = match source {
                Some(Source::Written(file)) => file,
                Some(Source::Fixed(fixed)) if !has(b'w') => self.copy(path, FIXED[fixed as usize].1)?,
                None if !has(b'w') && has(b'r') => return Err(NoSuchFile),
                _ => self.create(path)?,
            };
            if has(b'w') {
                self.resize(file, 0)?;
            }
            source = Some(Source::Written(file));
        }
        let source = source.ok_or(NoSuchFile)?;
        let at = if has(b'a') { self.size(source) } else { 0 };
        let free = self.open.iter().position(|open| open.source == Source::Closed).ok_or(Full)?;
        self.open[free] = Open { source, writable, at, ended: false };
        Ok(free as u32 + 1)
    }
    /// The pieces are the variable, what is between its folders, the file's name and the mode.
    fn find_and_open(&mut self, call: &Call) -> Result<u32> {
        let (variable, between) = (call.text::<39>(1)?, call.text::<7>(2)?);
        let (name, mode) = (call.text::<PATH>(3)?, call.text::<15>(4)?);
        let between = between.get().first().copied().unwrap_or(b';');
        if let Some(folders) = self.setting(variable.get()).filter(|_| !name.get().starts_with(b"/")) {
            for folder in folders.value.get().split(|c| *c == between).filter(|folder| !folder.is_empty()) {
                let path = tidy(folder.iter().chain(b"/").chain(name.get()).copied());
                if let Some(Ok(handle)) = path.map(|path| self.open(path.get(), mode.get())) {
                    return Ok(handle);
                }
            }
        }
        if name.get().is_empty() {
            return Err(BadCall);
        }
        self.open(tidy(name.get().iter().copied()).ok_or(BadCall)?.get(), mode.get())
    }
    fn opened(&mut self, handle: u32) -> Result<&mut Open> {
        let at = (handle as usize).checked_sub(1).ok_or(NotOpen)?;
        self.open.get_mut(at).filter(|open| open.source != Source::Closed).ok_or(NotOpen)
    }
    /// Where in which file the next bytes go.
    fn writable(&mut self, handle: u32) -> Result<(u32, u16)> {
        match self.opened(handle) {
            Ok(Open { source: Source::Written(file), writable: true, at, .. }) => Ok((*at, *file)),
            _ => Err(NotAllowed),
        }
    }
    fn size(&self, source: Source) -> u32 {
        match source {
            Source::Fixed(file) => FIXED[file as usize].1.len() as u32,
            Source::Written(file) => self.file(file).size,
            Source::Closed | Source::Gone => 0,
        }
    }
    /// As much as there is from where the file stands.
    fn read(&self, open: &Open, to: Memory) -> u32 {
        let bytes = (to.len() as u32).min(self.size(open.source).saturating_sub(open.at));
        let to = to[..bytes as usize].iter();
        match open.source {
            Source::Fixed(file) => {
                to.zip(FIXED[file as usize].1.iter().skip(open.at as usize)).for_each(|(to, byte)| to.set(*byte))
            }
            Source::Written(file) => {
                to.zip(self.bytes(self.file(file).first, open.at)).for_each(|(to, byte)| to.set(byte.get()))
            }
            Source::Closed | Source::Gone => {}
        }
        bytes
    }

    // Written files.
    fn file(&self, file: u16) -> File {
        self.written[file as usize].unwrap_or(File { path: END, first: END, size: 0 })
    }
    fn find(&self, path: &[u8]) -> Option<Source> {
        let fixed = || FIXED.iter().position(|(name, _)| *name == path).map(|at| Source::Fixed(at as u16));
        self.find_written(path).map(Source::Written).or_else(fixed)
    }
    fn find_written(&self, path: &[u8]) -> Option<u16> {
        let there = |file: &Option<File>| file.is_some_and(|file| self.path_is(file.path, path));
        self.written.iter().position(there).map(|at| at as u16)
    }
    fn create(&mut self, path: &[u8]) -> Result<u16> {
        let free = self.written.iter().position(Option::is_none).ok_or(Full)?;
        let path = self.keep_path(path)?;
        self.written[free] = Some(File { path, first: END, size: 0 });
        Ok(free as u16)
    }
    fn copy(&mut self, path: &[u8], bytes: &[u8]) -> Result<u16> {
        let file = self.create(path)?;
        if let Err(error) = self.resize(file, bytes.len() as u32) {
            self.delete(file);
            return Err(error);
        }
        self.bytes(self.file(file).first, 0).zip(bytes).for_each(|(to, byte)| to.set(*byte));
        Ok(file)
    }
    fn delete(&mut self, file: u16) {
        let Some(File { path, first, .. }) = self.written[file as usize].take() else { return };
        self.give_back(path);
        self.give_back(first);
        for open in self.open.iter_mut().filter(|open| open.source == Source::Written(file)) {
            open.source = Source::Gone;
        }
    }
    /// What it grows by is zeros. Without enough memory it keeps its size.
    fn resize(&mut self, file: u16, size: u32) -> Result {
        let File { path, mut first, size: old } = self.file(file);
        let blocks = |size: u32| (size as usize).div_ceil(BLOCK);
        if blocks(size) < blocks(old) {
            // Everything behind the last block that is kept.
            let mut last = END;
            let mut at = first;
            for _ in 0..blocks(size) {
                last = at;
                at = self.next[at as usize];
            }
            match last {
                END => first = END,
                last => self.next[last as usize] = END,
            }
            self.give_back(at);
        }
        if blocks(size) > blocks(old) {
            let more = self.take(blocks(size) - blocks(old))?;
            match self.chain(first).last() {
                Some(last) => self.next[last as usize] = more,
                None => first = more,
            }
        }
        if size > old {
            self.bytes(first, old).take((size - old) as usize).for_each(|byte| byte.set(0));
        }
        self.written[file as usize] = Some(File { path, first, size });
        Ok(())
    }

    // Folders.
    fn is_folder(&self, folder: &[u8]) -> bool {
        folder == b"/"
            || folder == REGISTRY
            || self.folders.iter().flatten().any(|path| self.path_is(*path, folder))
            || (0..Self::FILES).any(|entry| self.entry(entry).is_some_and(|(_, path)| child(folder, path.get()).is_some()))
    }
    fn make_folder(&mut self, folder: &[u8]) -> Result {
        if self.is_folder(folder) {
            return Ok(());
        }
        let free = self.folders.iter().position(Option::is_none).ok_or(Full)?;
        self.folders[free] = Some(self.keep_path(folder)?);
        Ok(())
    }
    const FILES: usize = FIXED.len() + 256;
    const ENTRIES: usize = Self::FILES + 1 + 32;
    /// Everything that has a path, one after another: its number and the path.
    fn entry(&self, at: usize) -> Option<(u32, Text<PATH>)> {
        let Some(at) = at.checked_sub(FIXED.len()) else { return Some((100 + at as u32, Text::of(FIXED[at].0))) };
        let Some(folder) = at.checked_sub(256) else {
            return self.written[at].map(|file| (1000 + at as u32, self.path(file.path)));
        };
        let path = match folder.checked_sub(1) {
            None => Text::of(REGISTRY),
            Some(at) => self.path(self.folders[at]?),
        };
        Some((2000 + folder as u32, path))
    }
    fn listing(&mut self, call: &Call) -> Result<&mut Option<Listing>> {
        let at = (call.long_word(0) as usize).checked_sub(1).ok_or(NotOpen)?;
        self.listed.get_mut(at).filter(|listing| listing.is_some()).ok_or(NotOpen)
    }
    /// Each name in a folder once, after the folder itself and the one it is in.
    fn next_entry(&self, listing: &mut Listing) -> Option<(u32, Text<PATH>)> {
        loop {
            let at = listing.at as usize;
            if at == 2 + Self::ENTRIES {
                return None;
            }
            listing.at += 1;
            if at < 2 {
                return Some((at as u32 + 1, Text::of(&b".."[..at + 1])));
            }
            let Some((number, path)) = self.entry(at - 2) else { continue };
            let folder = listing.folder.get();
            let Some(name) = child(folder, path.get()) else { continue };
            let told = |entry| self.entry(entry).is_some_and(|(_, path)| child(folder, path.get()) == Some(name));
            if !(0..at - 2).any(told) {
                return Some((number, Text::of(name)));
            }
        }
    }

    // Variables.
    fn setting(&self, name: &[u8]) -> Option<Setting> {
        let settings = self.settings.iter().flatten().chain(&SETTINGS);
        settings.copied().find(|setting| setting.name.get() == name)
    }
    fn set(&mut self, name: &[u8], value: &[u8], over: bool) -> Result {
        if !over && self.setting(name).is_some() {
            return Ok(());
        }
        let is_it = |setting: &Option<Setting>| setting.is_some_and(|setting| setting.name.get() == name);
        let there = self.settings.iter().position(is_it);
        let at = there.or_else(|| self.settings.iter().position(Option::is_none)).ok_or(Full)?;
        self.settings[at] = Some(Setting {
            name: Text::new(name.iter().copied()).ok_or(BadCall)?,
            value: Text::new(value.iter().copied()).ok_or(BadCall)?,
        });
        Ok(())
    }

    // Blocks.
    fn block(&self, block: u16) -> Memory<'a> {
        &self.memory.unwrap_or(&[])[block as usize * BLOCK..][..BLOCK]
    }
    fn chain(&self, first: u16) -> impl Iterator<Item = u16> + '_ {
        core::iter::successors(Some(first), |block| self.next.get(*block as usize).copied()).take_while(|block| *block != END)
    }
    /// A chain's bytes from `at` on.
    fn bytes(&self, first: u16, at: u32) -> impl Iterator<Item = &'a Shared<u8>> + '_ {
        let (block, byte) = (at as usize / BLOCK, at as usize % BLOCK);
        self.chain(first).skip(block).flat_map(|block| self.block(block)).skip(byte)
    }
    /// That many free blocks, as a chain.
    fn take(&mut self, blocks: usize) -> Result<u16> {
        if self.next.iter().skip(1).filter(|next| **next == FREE).count() < blocks {
            return Err(Full);
        }
        let mut first = END;
        for (block, next) in self.next.iter_mut().enumerate().skip(1).filter(|(_, next)| **next == FREE).take(blocks) {
            *next = first;
            first = block as u16;
        }
        Ok(first)
    }
    fn give_back(&mut self, mut block: u16) {
        while block != END {
            block = core::mem::replace(&mut self.next[block as usize], FREE);
        }
    }
    fn keep_path(&mut self, path: &[u8]) -> Result<u16> {
        let block = self.take(1)?;
        put(self.block(block), path);
        Ok(block)
    }
    fn path(&self, block: u16) -> Text<PATH> {
        Text::cut(super::characters(self.block(block)))
    }
    fn path_is(&self, block: u16, path: &[u8]) -> bool {
        super::characters(self.block(block)).eq(path.iter().copied())
    }
}

/// Where the sensors' program keeps what it made of its settings: the folder is there from the
/// start.
const REGISTRY: &[u8] = b"/mnt/vendor/persist/sensors/registry/registry";

/// What variables are from the start.
static SETTINGS: [Setting; 2] = [
    Setting { name: Text::of(b"ADSP_LIBRARY_PATH"), value: Text::of(b"/vendor/etc/sensors/config;/vendor/dsp/adsp") },
    Setting { name: Text::of(b"ADSP_AVS_CFG_PATH"), value: Text::of(b"/vendor/etc/sensors/config") },
];

/// What is directly in `folder` on the way to `path`.
fn child<'p>(folder: &[u8], path: &'p [u8]) -> Option<&'p [u8]> {
    let folder = if folder == b"/" { &[] } else { folder };
    let within = path.strip_prefix(folder)?.strip_prefix(b"/")?;
    within.split(|c| *c == b'/').next().filter(|name| !name.is_empty())
}
/// A path without what says nothing: "//", "/./" and a "/" at its end.
fn tidy(path: impl Iterator<Item = u8>) -> Option<Text<PATH>> {
    let mut tidy = Text::<PATH>::EMPTY;
    let mut path = path.take_while(|c| *c != 0).peekable();
    while let Some(c) = path.next() {
        let starts = matches!(tidy.get(), [] | [.., b'/']);
        let ends = matches!(path.peek(), None | Some(b'/'));
        if !(c == b'/' && tidy.get().ends_with(b"/") || c == b'.' && starts && ends) {
            tidy.push(c)?;
        }
    }
    while tidy.len > 1 && tidy.get().ends_with(b"/") {
        tidy.len -= 1;
    }
    if tidy.len == 0 {
        tidy.push(b'/')?;
    }
    Some(tidy)
}
/// Text with a zero behind it, as far as there is room.
fn put(to: Memory, text: &[u8]) {
    to.iter().zip(text.iter().chain(&[0])).for_each(|(to, c)| to.set(*c));
}

#[derive(Clone, Copy)]
struct Text<const N: usize> {
    bytes: [u8; N],
    len: u8,
}
impl<const N: usize> Text<N> {
    const EMPTY: Self = Text { bytes: [0; N], len: 0 };
    const fn of(text: &[u8]) -> Self {
        let mut to = Self::EMPTY;
        while (to.len as usize) < text.len() {
            to.bytes[to.len as usize] = text[to.len as usize];
            to.len += 1;
        }
        to
    }
    fn new(mut text: impl Iterator<Item = u8>) -> Option<Self> {
        let mut to = Self::EMPTY;
        text.try_for_each(|c| to.push(c))?;
        Some(to)
    }
    /// As much of it as there is room for.
    fn cut(text: impl Iterator<Item = u8>) -> Self {
        let mut to = Self::EMPTY;
        text.take(N).for_each(|c| to.push(c).unwrap_or_default());
        to
    }
    fn push(&mut self, c: u8) -> Option<()> {
        *self.bytes.get_mut(self.len as usize)? = c;
        self.len += 1;
        Some(())
    }
    fn get(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

/// A call and its pieces: what is given, and the room for the answer.
struct Call<'a> {
    what: u32,
    given: [Memory<'a>; PIECES],
    out: [Memory<'a>; PIECES],
    /// How many there are of each.
    count: [usize; 2],
}
impl<'a> Call<'a> {
    /// The call, and how long the answer is. In both buffers every piece has its length before it
    /// and starts at a multiple of 8; the lengths of the answer's pieces are at the end of what is
    /// given.
    fn read(call: u32, given: Memory<'a>, out: Memory<'a>) -> Option<(Self, usize)> {
        let count = [(call >> 16 & 0xff) as usize, (call >> 8 & 0xff) as usize];
        if count.iter().any(|count| *count > PIECES) || call & 0xff != 0 {
            return None;
        }
        let mut result = Call { what: call >> 24 & 0x1f, given: [&[]; PIECES], out: [&[]; PIECES], count };
        let mut at = 0;
        for piece in &mut result.given[..count[0]] {
            let bytes = word(given, &mut at)?;
            *piece = take(given, &mut at, bytes)?;
        }
        let mut to = 0;
        for piece in &mut result.out[..count[1]] {
            let bytes = word(given, &mut at)?;
            put_word(out.get(to..to + 4)?, bytes as u32);
            to += 4;
            let from = to;
            *piece = take(out, &mut to, bytes)?;
            out[from..to].iter().for_each(|byte| byte.set(0));
        }
        Some((result, to))
    }
    /// There are at least these pieces, each with at least that many bytes.
    fn needs(&self, given: &[usize], out: &[usize]) -> Result {
        let has = |count: usize, pieces: &[Memory], needed: &[usize]| {
            count >= needed.len() && pieces.iter().zip(needed).all(|(piece, bytes)| piece.len() >= *bytes)
        };
        (has(self.count[0], &self.given, given) && has(self.count[1], &self.out, out)).then_some(()).ok_or(BadCall)
    }
    /// A word that `needs` found there.
    fn word(&self, piece: usize, at: usize) -> u32 {
        word(self.given[piece], &mut { at }).unwrap_or(0) as u32
    }
    fn long_word(&self, piece: usize) -> u64 {
        self.word(piece, 0) as u64 | (self.word(piece, 4) as u64) << 32
    }
    /// Text up to its zero, or as much as there is room for.
    fn text<const N: usize>(&self, piece: usize) -> Result<Text<N>> {
        let piece = self.given[piece];
        if piece.is_empty() { Err(BadCall) } else { Ok(Text::cut(super::characters(piece))) }
    }
    fn path(&self, piece: usize) -> Result<Text<PATH>> {
        let piece = self.given[piece];
        if piece.is_empty() { Err(BadCall) } else { tidy(super::characters(piece)).ok_or(BadCall) }
    }
    /// The first piece of the answer begins with these.
    fn words(&self, words: &[u32]) -> Result {
        words.iter().enumerate().try_for_each(|(n, value)| {
            put_word(self.out[0].get(n * 4..n * 4 + 4).ok_or(BadCall)?, *value);
            Ok(())
        })
    }
    fn long(&self, at: usize, value: u64) -> Result {
        let place = self.out[0].get(at..at + 8).ok_or(BadCall)?;
        put_word(&place[..4], value as u32);
        put_word(&place[4..], (value >> 32) as u32);
        Ok(())
    }
}
fn word(from: Memory, at: &mut usize) -> Option<usize> {
    let bytes = from.get(*at..*at + 4)?;
    *at += 4;
    Some(bytes.iter().rev().fold(0, |word, byte| word << 8 | byte.get() as usize))
}
fn put_word(to: Memory, word: u32) {
    to.iter().zip(word.to_le_bytes()).for_each(|(to, byte)| to.set(byte));
}
fn take<'a>(from: Memory<'a>, at: &mut usize, bytes: usize) -> Option<Memory<'a>> {
    if bytes == 0 {
        return Some(&[]);
    }
    let start = at.next_multiple_of(8);
    let piece = from.get(start..start.checked_add(bytes)?)?;
    *at = start + bytes;
    Some(piece)
}
