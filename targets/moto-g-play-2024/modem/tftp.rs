//! Files by name for the modem (TFTP with Qualcomm's options). It may read the Wi-Fi processor's
//! program, which it starts, and what the loader found for it on the phone's partitions. What it
//! writes under /readwrite/ stays in memory until the phone restarts: nothing here reaches the
//! storage.
use super::handoff::{self, CellDiagnosis, Files, Miss, Write};
use super::shared::{characters, load, Shared};
use super::{text::Text, Log};
use State::*;

/// Where it asks for a file, and where the file's blocks go from and to.
pub const SERVICE: u32 = 4096;
pub const TRANSFER: u32 = 4097;
const BLOCK: usize = 7680;
/// The longest packet, a block with its header.
pub const PACKET: usize = 4 + BLOCK;
const TRANSFERS: usize = 32;
/// Room for what it writes: so many files, and so many bytes in all of them.
const FILES: usize = 16;
const ROOM: usize = 32768;
/// What a file gets at first if its size is not told.
const USUAL: usize = 8192;

const READ: u8 = 1;
const WRITE: u8 = 2;
const DATA: u8 = 3;
const TAKEN: u8 = 4;
const ERROR: u8 = 5;
const OPTIONS: u8 = 6;

/// The errors' numbers in the packets.
#[derive(Clone, Copy)]
#[repr(u8)]
enum Error {
    BadRange = 0,
    NoSuchFile = 1,
    NotAllowed = 2,
    Full = 3,
}
use Error::*;

type Path = Text<127>;
/// The places it knows files by. A name may come without the first "/".
const PLACES: [&[u8]; 3] = [b"/readwrite/", b"/shared/", FACTORY];
const FACTORY: &[u8] = b"/readonly/vendor/fsg/";
/// The names of the Wi-Fi processor's program.
const WIFI: [&[u8]; 5] = [
    b"/readonly/firmware/image/wlanmdsp.mbn",
    b"/readonly/firmware/wlanmdsp.mbn",
    b"/readonly/vendor/firmware_mnt/image/wlanmdsp.mbn",
    b"/readonly/vendor/firmware/wlanmdsp.mbn",
    b"wlanmdsp.mbn",
];

#[derive(Clone, Copy, PartialEq)]
enum State {
    Free,
    /// It was told the size and such, and says next that it wants the file.
    Offered,
    Sending,
    Receiving,
}
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Wifi,
    /// One of the loader's files.
    Found(u8),
    /// One of those it wrote.
    Written(u8),
}
#[derive(Clone, Copy)]
struct Transfer {
    state: State,
    source: Source,
    client: u32,
    /// What is read: from here, and that much.
    from: usize,
    bytes: usize,
    block: usize,
    /// So many blocks may be on their way.
    window: usize,
    /// The last block that arrived there, and the last one sent; the last one received.
    taken: usize,
    sent: usize,
    /// When it was used last.
    used: u32,
}
#[derive(Clone, Copy)]
struct Written {
    used: bool,
    /// It was written to its end.
    whole: bool,
    path: Text<63>,
    /// Its place in the pool. The files are there one behind the other, without a gap.
    at: usize,
    room: usize,
    size: usize,
    /// How often it was written.
    writes: u32,
}
#[derive(Clone, Copy)]
struct Found {
    path: Text<47>,
    at: usize,
    size: usize,
}
#[derive(Clone, Copy)]
struct Missed {
    path: Text<39>,
    kind: u8,
    write: bool,
    count: u16,
}

/// All zeros at first, so that it takes no room in the image.
pub struct Server<'a> {
    /// The Wi-Fi processor's program.
    pub wifi: Option<&'a [Shared<u8>]>,
    /// The loader's files, in this memory.
    memory: Option<&'a [Shared<u8>]>,
    found: [Found; 16],
    pool: [u8; ROOM],
    files: [Written; FILES],
    /// How much of the pool is taken.
    used: usize,
    transfers: [Transfer; TRANSFERS],
    /// Whose turn it is to send, and the time as `Transfer::used` counts it.
    turn: usize,
    now: u32,
    // For the diagnosis.
    pub hits: u32,
    pub hit_mask: u32,
    writes: u32,
    marks: u32,
    misses: u32,
    missed: [Missed; 8],
    all_misses: u32,
    pub wifi_begun: u32,
    pub wifi_blocks: u32,
    pub wifi_done: bool,
}

impl<'a> Server<'a> {
    pub const NONE: Self = Server {
        wifi: None,
        memory: None,
        found: [Found { path: Text::EMPTY, at: 0, size: 0 }; 16],
        pool: [0; ROOM],
        files: [Written { used: false, whole: false, path: Text::EMPTY, at: 0, room: 0, size: 0, writes: 0 }; FILES],
        used: 0,
        transfers: [Transfer {
            state: Free,
            source: Source::Wifi,
            client: 0,
            from: 0,
            bytes: 0,
            block: 0,
            window: 0,
            taken: 0,
            sent: 0,
            used: 0,
        }; TRANSFERS],
        turn: 0,
        now: 0,
        hits: 0,
        hit_mask: 0,
        writes: 0,
        marks: 0,
        misses: 0,
        missed: [Missed { path: Text::EMPTY, kind: 0, write: false, count: 0 }; 8],
        all_misses: 0,
        wifi_begun: 0,
        wifi_blocks: 0,
        wifi_done: false,
    };

    /// Takes the files that the loader found, by its list. A later one of the same name counts.
    pub fn take(&mut self, list: &Files, memory: &'a [Shared<u8>]) {
        self.memory = Some(memory);
        self.found = Self::NONE.found;
        (self.hits, self.hit_mask) = (0, 0);
        if list.magic.get() != handoff::FILES {
            return;
        }
        for file in list.files.iter().take(list.file_count.get() as usize) {
            let (at, size) = (file.offset.get() as usize, file.size.get() as usize);
            let name = Text::<47>::new(characters(&file.path));
            let path = name.and_then(|name| tidy(name.get())).and_then(|(_, path)| Text::new(path.get().iter().copied()));
            let Some(path) = path.filter(|_| size != 0 && at + size <= memory.len()) else { continue };
            let same = self.found.iter().position(|found| found.path == path);
            if let Some(place) = same.or_else(|| self.found.iter().position(|found| found.size == 0)) {
                self.found[place] = Found { path, at, size };
            }
        }
    }
    pub fn found(&self) -> u32 {
        self.found.iter().filter(|found| found.size != 0).count() as u32
    }

    /// The modem started again.
    pub fn restart(&mut self) {
        (0..TRANSFERS).for_each(|t| self.end(t));
        self.turn = 0;
        (self.wifi_begun, self.wifi_blocks, self.wifi_done) = (0, 0, false);
    }

    /// The answer in `out` to a packet for the port `to`: from which port, and its length.
    pub fn answer(&mut self, to: u32, client: u32, packet: &[u8], out: &mut [u8], log: Log) -> Option<(u32, usize)> {
        let &[0, what, ref rest @ ..] = packet else { return None };
        let mut answer = Packet::new(out);
        match (to, what) {
            (SERVICE | TRANSFER, ERROR) if rest.len() >= 2 => {
                self.client(client).into_iter().for_each(|t| self.end(t));
                return None;
            }
            (SERVICE, READ | WRITE) => {
                self.client(client).into_iter().for_each(|t| self.end(t));
                let result = Request::read(rest).and_then(|request| self.open(client, what == WRITE, &request, &mut answer, log))?;
                return Some(match result {
                    Ok(()) => (TRANSFER, answer.finish()?),
                    Err(error) => (SERVICE, answer.error(error)?),
                });
            }
            (TRANSFER, TAKEN) => {
                self.taken(client, number(rest)?, log);
                return None;
            }
            (TRANSFER, _) => {
                let t = self.client(client).filter(|t| self.transfers[*t].state == Receiving)?;
                let block = number(rest)?;
                self.touch(t);
                let data = (what == DATA).then_some(&rest[2..])?;
                match self.receive(t, block, data, log)? {
                    Ok(()) => answer.start(TAKEN, block),
                    Err(error) => return Some((TRANSFER, answer.error(error)?)),
                }
            }
            _ => return None,
        }
        Some((to, answer.finish()?))
    }

    /// None if there is nothing to say (yet), or nothing that makes sense.
    fn open(&mut self, client: u32, write: bool, request: &Request, answer: &mut Packet, log: Log) -> Option<Result<(), Error>> {
        let place = tidy(request.name);
        let wifi = place.is_none() && WIFI.contains(&request.name);
        let own = place.is_some_and(|(place, _)| place == 0);
        if if write { !own } else { !wifi && place.is_none() } {
            self.miss(request.name, write);
            return Some(Err(if write { NotAllowed } else { NoSuchFile }));
        }
        let options = request.options()?;
        let path = place.map_or(Text::EMPTY, |(_, path)| path);
        let written = self.files.iter().position(|file| own && file.used && file.path.get() == path.get());
        let busy = written.is_some_and(|file| self.transfers.iter().any(|t| t.state != Free && t.source == Source::Written(file as u8)));

        if let Some(value) = options.unlink.filter(|_| write) {
            if busy {
                return Some(Err(NotAllowed));
            }
            if let Some(file) = written {
                self.empty(file);
                self.files[file].used = false;
            }
            answer.start_options();
            answer.option("unlink", &value[..value.len().min(15)]);
            answer.number("timeoutms", options.timeout());
            return Some(Ok(()));
        }

        let source = if wifi {
            Source::Wifi
        } else if write {
            match self.make(written, busy, &options) {
                Ok(file) => Source::Written(file as u8),
                Err(error) => return Some(Err(error)),
            }
        } else if let Some(file) = written.filter(|file| self.files[*file].whole && !busy) {
            Source::Written(file as u8)
        } else if let Some(file) = self.find(path.get()).filter(|_| !busy) {
            Source::Found(file as u8)
        } else {
            self.miss(path.get(), false);
            if own {
                self.misses += 1;
                self.mark(path.get(), true);
            }
            log("modem: TFTP /readwrite miss ", request.name.len() as u64);
            return Some(Err(NoSuchFile));
        };
        // What the file is, or for one to be written what it may become.
        let size = match source {
            Source::Written(_) if write => options.size.unwrap_or(ROOM - self.used),
            Source::Written(file) => self.files[file as usize].size,
            Source::Found(file) => self.found[file as usize].size,
            Source::Wifi => self.wifi.unwrap_or_default().len(),
        };
        if options.seek > size || options.bytes.is_some_and(|bytes| bytes > size - options.seek) {
            if let Source::Written(file) = source {
                self.forget(file as usize, write);
            }
            return Some(Err(BadRange));
        }

        let t = self.room_for_transfer();
        if let (Source::Written(file), true) = (source, write) {
            let room = options.size.unwrap_or(USUAL.min(ROOM - self.used));
            let writes = if self.files[file as usize].used { self.files[file as usize].writes } else { 0 };
            let path = Text::cut(path.get().iter().copied());
            self.files[file as usize] = Written { used: true, whole: false, path, at: self.used, room, size: 0, writes };
            self.used += room;
        }
        if let Source::Found(file) = source {
            self.hits += 1;
            self.hit_mask |= 1 << file;
        }
        let window = if write { 1 } else { options.window.clamp(1, 10) };
        let state = match (write, request.options.is_empty()) {
            (true, _) => Receiving,
            (false, true) => Sending,
            (false, false) => Offered,
        };
        let (from, bytes) = (options.seek, options.bytes.unwrap_or(size - options.seek));
        let block = options.block.min(BLOCK);
        self.transfers[t] = Transfer { state, source, client, from, bytes, block, window, taken: 0, sent: 0, used: 0 };
        self.touch(t);
        if wifi {
            self.wifi_begun += 1;
            self.wifi_done = false;
        }
        match source {
            Source::Written(file) if write => log("modem: TFTP accepting RAM write ", file as u64 + 1),
            _ => log("modem: TFTP send bytes ", bytes as u64),
        }
        if request.options.is_empty() {
            // The first block is the answer, or the word that it may send its first.
            return write.then(|| Ok(answer.start(TAKEN, 0)));
        }
        answer.start_options();
        answer.number("blksize", block);
        answer.number("timeoutms", options.timeout());
        if options.size.is_some() {
            answer.number("tsize", size);
        }
        if options.window != 0 {
            answer.number("wsize", window);
        }
        if let Some(bytes) = options.bytes {
            answer.number("rsize", bytes);
        }
        if options.seek != 0 {
            answer.number("seek", options.seek);
        }
        Some(Ok(()))
    }

    /// A place for a file to be written: what was in it is gone.
    fn make(&mut self, written: Option<usize>, busy: bool, options: &Options) -> Result<usize, Error> {
        if options.seek != 0 || busy {
            return Err(NotAllowed);
        }
        let file = written.or_else(|| self.files.iter().position(|file| !file.used)).ok_or(Full)?;
        if written.is_some() {
            self.empty(file);
        }
        if options.size.is_some_and(|size| size > ROOM - self.used) {
            self.forget(file, true);
            return Err(Full);
        }
        Ok(file)
    }
    /// It will not be written after all. Its name stays if it was there before.
    fn forget(&mut self, file: usize, write: bool) {
        if write && self.files[file].writes == 0 {
            self.files[file].used = false;
        }
    }
    fn empty(&mut self, file: usize) {
        self.resize(file, 0);
        self.files[file].size = 0;
        self.files[file].whole = false;
    }
    /// Makes a file's room smaller; those behind it move up.
    fn resize(&mut self, file: usize, room: usize) {
        let end = self.files[file].at + self.files[file].room;
        let less = self.files[file].room - room;
        if less == 0 {
            return;
        }
        self.pool.copy_within(end..self.used, end - less);
        self.used -= less;
        self.files[file].room = room;
        self.files.iter_mut().filter(|other| other.room != 0 && other.at >= end).for_each(|other| other.at -= less);
    }

    fn receive(&mut self, t: usize, block: usize, data: &[u8], log: Log) -> Option<Result<(), Error>> {
        let Transfer { source: Source::Written(file), block: most, taken, .. } = self.transfers[t] else { return None };
        if data.len() > most {
            return None;
        }
        if block == taken + 1 {
            let file = file as usize;
            let Written { at, room, size, .. } = self.files[file];
            let end = size + data.len();
            if end > room {
                // More than it said. The last file in the pool can grow.
                if at + room != self.used || at + end > ROOM {
                    self.end(t);
                    return Some(Err(Full));
                }
                self.files[file].room = end;
                self.used = at + end;
            }
            self.pool[at + size..at + end].copy_from_slice(data);
            self.files[file].size = end;
            self.transfers[t].taken = block;
            if data.len() < most {
                self.resize(file, end);
                self.files[file].whole = true;
                self.files[file].writes += 1;
                self.writes += 1;
                let path = self.files[file].path;
                self.mark(path.get(), false);
                self.transfers[t].state = Free;
                log("modem: TFTP RAM write completed, bytes ", end as u64);
            }
        } else if block != taken || block == 0 {
            // One that came twice gets its answer twice; any other gets none.
            return None;
        }
        Some(Ok(()))
    }

    /// The next block of a file that is read, in `out`: for whom, and its length. It counts once
    /// it is `sent`.
    pub fn next(&mut self, out: &mut [u8]) -> Option<(u32, usize)> {
        let ready = |t: &Transfer| t.state == Sending && t.sent <= t.bytes / t.block && t.sent < t.taken + t.window;
        let t = (0..TRANSFERS).map(|step| (self.turn + step) % TRANSFERS).find(|t| ready(&self.transfers[*t]))?;
        let Transfer { client, from, bytes, block, sent, source, .. } = self.transfers[t];
        let (at, bytes) = (from + sent * block, block.min(bytes - sent * block));
        let mut answer = Packet::new(out);
        answer.start(DATA, sent + 1);
        let place = answer.take(bytes)?;
        match source {
            Source::Written(file) => place.copy_from_slice(&self.pool[self.files[file as usize].at + at..][..bytes]),
            Source::Found(file) => load(&self.memory.unwrap_or_default()[self.found[file as usize].at + at..][..bytes], place),
            Source::Wifi => load(&self.wifi.unwrap_or_default()[at..at + bytes], place),
        }
        self.turn = (t + 1) % TRANSFERS;
        self.touch(t);
        Some((client, answer.finish()?))
    }
    pub fn sent(&mut self, client: u32, packet: &[u8]) {
        let &[0, DATA, a, b, ..] = packet else { return };
        let Some(t) = self.client(client).filter(|t| self.transfers[*t].state != Receiving) else { return };
        if u16::from_be_bytes([a, b]) as usize == self.transfers[t].sent + 1 {
            self.transfers[t].sent += 1;
        }
        self.touch(t);
    }
    /// It has all blocks up to this one.
    fn taken(&mut self, client: u32, block: usize, log: Log) {
        let Some(t) = self.client(client).filter(|t| self.transfers[*t].state != Receiving) else { return };
        self.touch(t);
        let transfer = &mut self.transfers[t];
        if transfer.state == Offered {
            if block == 0 {
                transfer.state = Sending;
            }
            return;
        }
        if !(transfer.taken..=transfer.sent).contains(&block) {
            return;
        }
        let last = block == transfer.bytes / transfer.block + 1;
        if transfer.source == Source::Wifi {
            self.wifi_blocks = self.wifi_blocks.max(block as u32);
            self.wifi_done |= last;
            log(if last { "modem: WLAN TFTP transfer completed, blocks " } else { "modem: TFTP WLAN ack block " }, block as u64);
        }
        if last {
            transfer.state = Free;
        } else if block > transfer.taken {
            transfer.taken = block;
        } else if transfer.sent == block + transfer.window {
            // The same again, with nothing more on its way: what followed was lost.
            transfer.sent = block;
        }
    }

    fn client(&self, client: u32) -> Option<usize> {
        self.transfers.iter().position(|t| t.state != Free && t.client == client)
    }
    fn touch(&mut self, t: usize) {
        self.now = self.now.wrapping_add(1);
        self.transfers[t].used = self.now;
    }
    /// Ends it. What it was writing is gone.
    fn end(&mut self, t: usize) {
        if let Transfer { state: Receiving, source: Source::Written(file), .. } = self.transfers[t] {
            self.empty(file as usize);
            self.forget(file as usize, true);
        }
        self.transfers[t].state = Free;
    }
    /// A free one. If there is none, the one that matters least ends: one that was only offered
    /// before one that is sent, that before one that is received, and the Wi-Fi processor's
    /// program last; of those the one that was used the longest ago.
    fn room_for_transfer(&mut self) -> usize {
        let worth = |t: &Transfer| {
            let kind = match (t.source, t.state) {
                (_, Free) => 0,
                (Source::Wifi, _) => 4,
                (_, Offered) => 1,
                (_, Sending) => 2,
                (_, Receiving) => 3,
            };
            (kind, u32::MAX - self.now.wrapping_sub(t.used))
        };
        let t = (0..TRANSFERS).min_by_key(|t| {
            let (kind, age) = worth(&self.transfers[*t]);
            (kind, if kind == 0 { 0 } else { age })
        });
        let t = t.unwrap_or(0);
        self.end(t);
        t
    }

    /// One of the loader's files. The modem looks for its carrier settings in many folders; there
    /// is one file for the hardware's, and one for the software's.
    fn find(&self, path: &[u8]) -> Option<usize> {
        let find = |path: &[&[u8]]| {
            self.found.iter().position(|found| found.size != 0 && found.path.get().iter().eq(path.iter().copied().flatten()))
        };
        find(&[path]).or_else(|| {
            let name = path.strip_prefix(FACTORY)?;
            let settings: [&[u8]; 2] = [b"mcfg_hw/mcfg_hw.mbn", b"mcfg_sw/mcfg_sw.mbn"];
            let one = settings.into_iter().find(|one| name.starts_with(&one[..8]) && name.ends_with(&one[7..]))?;
            find(&[FACTORY, one])
        })
    }

    fn mark(&mut self, path: &[u8], missed: bool) {
        let name = &path[PLACES[0].len()..];
        let known: [&[u8]; 5] = [b"server_check", b"dhob", b"shob", b"simlock", b"fsg"];
        let kind = known.iter().position(|known| name.starts_with(known)).unwrap_or(5);
        self.marks |= 1 << (kind + if missed { 6 } else { 0 });
    }
    /// Which kinds of files it wrote and which it missed, 6 bits each, and how often it missed one.
    pub fn marks(&self) -> u32 {
        self.marks | self.misses.min(15) << 12
    }
    /// How many files it wrote that are whole, their bytes with what is still written, and how
    /// often it wrote one.
    pub fn written(&self) -> [u32; 3] {
        [self.files.iter().filter(|file| file.used && file.whole).count() as u32, self.used as u32, self.writes]
    }

    /// Notes a file it did not get.
    fn miss(&mut self, path: &[u8], write: bool) {
        self.all_misses += 1;
        let known: [&[u8]; 3] = [b"/readwrite/", b"/shared/", b"/readonly/"];
        let kind = known.iter().position(|place| within(path, place).is_some()).unwrap_or(3) as u8;
        // The end of a long name says more than its beginning.
        let cut: &[u8] = if path.len() > 39 { b"..." } else { b"" };
        let end = &path[path.len().saturating_sub(if cut.is_empty() { 39 } else { 36 })..];
        let path = Text::cut(cut.iter().chain(end).map(|c| if matches!(c, b' '..=b'~') { *c } else { b'.' }));
        let same = self.missed.iter_mut().find(|m| m.count == 0 || m.path == path && m.kind == kind && m.write == write);
        if let Some(missed) = same {
            *missed = Missed { path, kind, write, count: missed.count.saturating_add(1) };
        }
    }

    /// For the diagnosis: the files it missed, and what it wrote, its reports first.
    pub fn tell(&self, to: &CellDiagnosis) {
        to.miss_count.set(self.missed.iter().filter(|missed| missed.count != 0).count() as u8);
        to.miss_total.set(self.all_misses);
        for (Miss { path, count, is_write, kind }, missed) in to.misses.iter().zip(&self.missed) {
            fill(path, missed.path.get().iter().copied());
            count.set(missed.count);
            is_write.set(missed.write as u8);
            kind.set(missed.kind);
        }
        let mut places = to.writes.iter();
        let mut show = |file: &Written, from: usize, note: &[u8]| {
            places.next().map(|to| self.show(file, from, note, to))
        };
        let whole = || self.files.iter().filter(|file| file.used && file.whole);
        let begin = |file: &Written| if file.size > SHOWN { trouble(self.bytes(file)) } else { 0 };
        for file in whole().filter(|file| is_report(file)).chain(whole().filter(|file| !is_report(file))) {
            show(file, begin(file), b"");
        }
        // If there is room left, the beginning and the end of the long reports too.
        for file in whole().filter(|file| is_report(file) && file.size > SHOWN) {
            let (begin, end) = (begin(file), file.size - SHOWN);
            if begin > 0 {
                show(file, 0, b"+0");
            }
            if end > begin + 8 {
                show(file, end, b"+tail");
            }
        }
        to.wr_count.set((to.writes.len() - places.len()) as u8);
        places.for_each(|Write { name, size, snippet }| {
            fill(name, []);
            size.set(0);
            fill(snippet, []);
        });
    }
    fn bytes(&self, file: &Written) -> &[u8] {
        &self.pool[file.at..file.at + file.size]
    }
    fn show(&self, file: &Written, from: usize, note: &[u8], to: &Write) {
        let name = file.path.get().strip_prefix(PLACES[0]).unwrap_or(&[]);
        let room = to.name.len() - 1 - note.len();
        fill(&to.name, name.iter().take(room).chain(note).copied());
        to.size.set(file.size.min(0xffff) as u16);
        // One line of text: a space for any number of them and for the ends of lines.
        let mut line = Text::<SHOWN>::EMPTY;
        for c in self.bytes(file)[from..].iter().filter(|c| **c != 0) {
            let c = match c {
                b'\r' | b'\n' | b'\t' | b' ' => b' ',
                b'!'..=b'~' => *c,
                _ => b'.',
            };
            if !(c == b' ' && matches!(line.get(), [] | [.., b' '])) && line.push(c).is_none() {
                break;
            }
        }
        if line.get().ends_with(b" ") {
            line.pop();
        }
        fill(&to.snippet, line.get().iter().copied());
    }
}

/// How much of a file is shown.
const SHOWN: usize = 71;
fn is_report(file: &Written) -> bool {
    let reports: [&[u8]; 6] = [b"dhob_report", b"hob_report", b"simlock_report", b"fsg_report", b"datablock_report", b"mot_efs"];
    reports.iter().any(|report| (0..file.path.get().len()).any(|at| starts(&file.path.get()[at..], report)))
}
/// Just before the first word that tells of trouble, or the beginning.
fn trouble(text: &[u8]) -> usize {
    let words: [&[u8]; 9] =
        [b"err", b"fatal", b"fail", b"absent", b"not allowed", b"inactive", b"invalid", b"corrupt", b"mismatch"];
    (0..text.len()).find(|at| words.iter().any(|word| starts(&text[*at..], word))).map_or(0, |at| at.saturating_sub(8))
}
fn starts(text: &[u8], word: &[u8]) -> bool {
    text.get(..word.len()).is_some_and(|text| text.eq_ignore_ascii_case(word))
}
/// Text, and zeros behind it.
fn fill(to: &[Shared<u8>], text: impl IntoIterator<Item = u8>) {
    to.iter().zip(text.into_iter().chain(core::iter::repeat(0))).for_each(|(to, c)| to.set(c));
}

/// What is behind the place's name, which may come without the first "/".
fn within<'p>(path: &'p [u8], place: &[u8]) -> Option<&'p [u8]> {
    path.strip_prefix(place).or_else(|| path.strip_prefix(&place[1..]))
}
/// Which of the places it is in, and the path without what says nothing. None if it is nowhere, or
/// might leave its place.
fn tidy(path: &[u8]) -> Option<(usize, Path)> {
    let (place, name) = PLACES.iter().enumerate().find_map(|(i, place)| Some((i, within(path, place)?)))?;
    let mut tidy = Path::cut(PLACES[place].split_last()?.1.iter().copied());
    if name.ends_with(b"/") || !name.iter().all(|c| matches!(c, b' '..=b'~')) {
        return None;
    }
    let mut parts = name.split(|c| *c == b'/').filter(|part| !part.is_empty()).peekable();
    parts.peek()?;
    for part in parts {
        if part == b".." {
            return None;
        }
        [b'/'].iter().chain(part).try_for_each(|c| tidy.push(*c))?;
    }
    (tidy.get().len() < 64 || PLACES[place] == FACTORY).then_some((place, tidy))
}
fn number(bytes: &[u8]) -> Option<usize> {
    Some(u16::from_be_bytes(*bytes.first_chunk()?) as usize)
}

/// What the modem asks for: a file, and how it wants it.
struct Request<'a> {
    name: &'a [u8],
    options: &'a [u8],
}
#[derive(Default)]
struct Options<'a> {
    block: usize,
    seek: usize,
    bytes: Option<usize>,
    timeout: usize,
    window: usize,
    size: Option<usize>,
    unlink: Option<&'a [u8]>,
}
impl Options<'_> {
    fn timeout(&self) -> usize {
        if self.timeout == 0 { 1000 } else { self.timeout }
    }
}
/// The text up to the next zero.
fn field<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
    let end = rest.iter().position(|c| *c == 0)?;
    let field = &rest[..end];
    *rest = &rest[end + 1..];
    Some(field)
}
impl<'a> Request<'a> {
    fn read(mut rest: &'a [u8]) -> Option<Self> {
        let name = field(&mut rest).filter(|name| !name.is_empty())?;
        let mode = field(&mut rest)?;
        mode.eq_ignore_ascii_case(b"octet").then_some(Request { name, options: rest })
    }
    fn options(&self) -> Option<Options<'a>> {
        let mut options = Options { block: 512, ..Options::default() };
        let mut rest = self.options;
        while !rest.is_empty() {
            let key = field(&mut rest).filter(|key| !key.is_empty())?;
            let text = field(&mut rest)?;
            let number = || {
                let digits = (1..=8).contains(&text.len()) && text.iter().all(u8::is_ascii_digit);
                digits.then(|| text.iter().fold(0, |n, c| 10 * n + (c - b'0') as usize))
            };
            match () {
                _ if key.eq_ignore_ascii_case(b"blksize") => options.block = number()?,
                _ if key.eq_ignore_ascii_case(b"seek") => options.seek = number()?,
                _ if key.eq_ignore_ascii_case(b"rsize") => options.bytes = Some(number()?),
                _ if key.eq_ignore_ascii_case(b"timeoutms") => options.timeout = number()?,
                _ if key.eq_ignore_ascii_case(b"wsize") => options.window = number()?,
                _ if key.eq_ignore_ascii_case(b"tsize") => options.size = Some(number()?),
                _ if key.eq_ignore_ascii_case(b"unlink") => options.unlink = Some(text),
                _ => {}
            }
        }
        (options.block >= 8).then_some(options)
    }
}

/// Writes one packet. If it does not fit there is none.
struct Packet<'a> {
    out: &'a mut [u8],
    at: Option<usize>,
}
impl<'a> Packet<'a> {
    fn new(out: &'a mut [u8]) -> Self {
        Packet { out, at: Some(0) }
    }
    fn take(&mut self, bytes: usize) -> Option<&mut [u8]> {
        let at = self.at?;
        self.at = at.checked_add(bytes).filter(|end| *end <= self.out.len());
        self.out.get_mut(at..self.at?)
    }
    fn put(&mut self, bytes: &[u8]) {
        if let Some(place) = self.take(bytes.len()) {
            place.copy_from_slice(bytes);
        }
    }
    fn start(&mut self, what: u8, block: usize) {
        self.put(&[0, what, (block >> 8) as u8, block as u8]);
    }
    fn start_options(&mut self) {
        self.put(&[0, OPTIONS]);
    }
    fn option(&mut self, name: &str, value: &[u8]) {
        [name.as_bytes(), &[0], value, &[0]].iter().for_each(|part| self.put(part));
    }
    fn number(&mut self, name: &str, value: usize) {
        let mut digits = [0; 20];
        let mut at = digits.len();
        let mut rest = value;
        while rest != 0 || at == digits.len() {
            at -= 1;
            digits[at] = b'0' + (rest % 10) as u8;
            rest /= 10;
        }
        self.option(name, &digits[at..]);
    }
    fn error(mut self, error: Error) -> Option<usize> {
        self.at = Some(0);
        self.start(ERROR, error as usize);
        self.put(&[0]);
        self.finish()
    }
    fn finish(self) -> Option<usize> {
        self.at
    }
}
