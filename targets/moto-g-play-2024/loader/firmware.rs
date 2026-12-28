//! The modem's and the audio DSP's firmware, and the Wi-Fi program the modem fetches: from the
//! phone's own modem partition, never from a copy. Which builds may run is pinned in the image by
//! their digests (fw_manifest.py), and nothing goes to the secure firmware, or to where the
//! processors run it, before all of it is what one entry names. Host tests:
//! tests/integration/scenarios/play_firmware.rs.
use super::ext4::{le16, le32, Volume};
use super::partitions::{Disk, Name, Partition, Partitions, Within};
use super::sha256::Sha256;

/// A processor with firmware of its own: Qualcomm's number of it, the memory it runs in, and what
/// its firmware looks like.
pub struct Processor {
    pub name: &'static str,
    pub unit: u32,
    pub base: u32,
    pub end: u32,
    /// The size of the header, which is what is signed, and the most segments.
    pub header: usize,
    segments: usize,
    mark: [u8; 4],
}
pub static MODEM: Processor = Processor { name: "modem", unit: 4, base: 0x4ab0_0000, end: 0x5140_0000, header: 9100, segments: 32, mark: *b"MPSS" };
pub static AUDIO: Processor = Processor { name: "adsp", unit: 1, base: 0x5380_0000, end: 0x5560_0000, header: 9580, segments: 37, mark: *b"ADSP" };

/// The numbers go into the log, and the host's tools name them.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Fault {
    Manifest = 2,
    /// The disk's controller is not as the bootloader leaves it.
    Disk = 3,
    NoPartition = 4,
    NoFiles = 5,
    NoImages = 6,
    WifiProgram = 7,
    Header = 8,
    /// Its headers are no known build's.
    Unknown = 9,
    /// The secure firmware refused it.
    Refused = 10,
    AudioFile = 11,
    ModemFile = 12,
    /// Its contents are no known build's.
    Changed = 13,
}

pub trait Board: Disk {
    fn log(&mut self, what: &str, value: u64);
    /// Have the secure firmware check the header, and open the memory for the rest.
    fn prepare(&mut self, of: &Processor, header: &[u8], span: u32) -> bool;
}

type Digest = [u8; 32];
/// What says which build it is. Those that were not asked for stay zero.
#[derive(Clone, Copy, Default, PartialEq)]
struct Build {
    wifi_bytes: u32,
    wifi: Digest,
    /// Of the header alone, and of all.
    modem: [Digest; 2],
    audio: [Digest; 2],
}

const ENTRY: usize = 184;
/// "FGFW", version 1, how many entries and the flags; then the entries: a label, five digests, the
/// size of the Wi-Fi program, and its flags.
struct Manifest<'a> {
    entries: &'a [u8],
    /// Any build with Motorola's signature may run.
    any: bool,
}
impl<'a> Manifest<'a> {
    fn read(d: &'a [u8]) -> Option<Self> {
        let (head, entries) = d.split_at_checked(16)?;
        let (count, any) = (le32(head, 8) as usize, le32(head, 12) & 1 != 0);
        let good = head.starts_with(b"FGFW\x01\0\0\0") && count <= 16 && (count != 0 || any) && entries.len() == count * ENTRY;
        good.then_some(Manifest { entries, any })
    }
    fn entries(&self) -> impl Iterator<Item = (&'a [u8], Build)> {
        self.entries.chunks_exact(ENTRY).map(|e| {
            let digest = |i: usize| -> Digest { core::array::from_fn(|b| e[16 + 32 * i + b]) };
            (&e[..16], Build { wifi_bytes: le32(e, 176), wifi: digest(4), modem: [digest(0), digest(1)], audio: [digest(2), digest(3)] })
        })
    }
}

/// A part of the firmware and where it belongs.
#[derive(Clone, Copy, Default)]
struct Segment {
    to: u32,
    memory: u32,
    bytes: u32,
    file: u8,
}
/// Every segment, by its address.
struct Layout {
    segments: [Segment; 40],
    count: usize,
    span: u32,
}
impl Layout {
    fn read(of: &Processor, d: &[u8]) -> Option<Layout> {
        let count = programs(d).filter(|&(at, _)| at == 52)?.1;
        if d.len() != of.header || count > of.segments {
            return None;
        }
        let mut all = Layout { segments: [Segment::default(); 40], count: 0, span: 0 };
        for (file, p) in d[52..52 + 32 * count].chunks_exact(32).enumerate() {
            let s = Segment { to: le32(p, 12), memory: le32(p, 20), bytes: le32(p, 16), file: file as u8 };
            if le32(p, 0) != 1 {
                continue;
            }
            let inside = (of.base..of.end).contains(&s.to) && s.memory != 0 && s.memory <= of.end - s.to && s.bytes <= s.memory;
            // It must say that it may lie anywhere: the secure firmware takes no other.
            if !inside || le32(p, 24) & 1 << 27 == 0 {
                return None;
            }
            all.segments[all.count] = s;
            all.count += 1;
        }
        let segments = &mut all.segments[..all.count];
        segments.sort_unstable_by_key(|s| s.to);
        let last = segments.last()?;
        all.span = (last.to + last.memory - of.base).next_multiple_of(4096);
        (segments[0].to == of.base && segments.windows(2).all(|s| s[0].to + s[0].memory <= s[1].to)).then_some(all)
    }
    fn segments(&self) -> &[Segment] {
        &self.segments[..self.count]
    }
    fn bytes(&self) -> usize {
        self.segments().iter().map(|s| s.bytes as usize).sum()
    }
    /// What a file of it all begins with (modem_firmware.py): the mark, how many segments, where
    /// the header is and its size; of each segment its address, its memory, where it is and its
    /// size. Then come the header and the segments.
    fn index(&self, of: &Processor) -> impl Iterator<Item = [u8; 16]> + '_ {
        let head = 16 + 16 * self.count as u32;
        let mut at = head + of.header as u32;
        let first = [u32::from_le_bytes(of.mark), self.count as u32, head, of.header as u32];
        let each = self.segments().iter().map(move |s| {
            at += s.bytes;
            [s.to, s.memory, at - s.bytes, s.bytes]
        });
        core::iter::once(first).chain(each).map(|words| {
            let mut bytes = [0; 16];
            bytes.chunks_exact_mut(4).zip(words).for_each(|(to, w)| to.copy_from_slice(&w.to_le_bytes()));
            bytes
        })
    }
    /// The digest of such a file: the same build has the same, wherever it comes from.
    fn digest(&self, of: &Processor, header: &[u8]) -> Sha256 {
        let mut sum = Sha256::new();
        self.index(of).for_each(|part| sum.update(&part));
        sum.update(header);
        sum
    }
}

/// Such a file, which an image may carry instead of taking the phone's own.
pub struct Bundle<'a> {
    of: &'static Processor,
    layout: Layout,
    pub header: &'a [u8],
    contents: &'a [u8],
}
impl<'a> Bundle<'a> {
    pub fn read(of: &'static Processor, d: &'a [u8]) -> Option<Self> {
        let count = le32(d.get(..16)?, 4) as usize;
        let (index, rest) = d.split_at_checked(16 + 16 * count.min(of.segments))?;
        let (header, contents) = rest.split_at_checked(of.header)?;
        let layout = Layout::read(of, header)?;
        let good = index.chunks(16).eq(layout.index(of)) && contents.len() == layout.bytes();
        good.then_some(Bundle { of, layout, header, contents })
    }
    pub fn span(&self) -> u32 {
        self.layout.span
    }
    pub fn segments(&self) -> usize {
        self.layout.count
    }
    /// Put it to where it runs, in the processor's memory.
    pub fn place(&self, memory: &mut [u8]) {
        place(self.of, &self.layout, self.contents, memory);
    }
}

/// Where the program headers of a 32-bit Hexagon ELF are, and how many: they are all there.
fn programs(d: &[u8]) -> Option<(usize, usize)> {
    if d.len() < 52 || !d.starts_with(b"\x7fELF\x01\x01\x01") || le16(d, 18) != 164 {
        return None;
    }
    let (at, count) = (le32(d, 28) as usize, le16(d, 44) as usize);
    (le16(d, 42) == 32 && count != 0 && at.checked_add(32 * count)? <= d.len()).then_some((at, count))
}
/// The Wi-Fi program is whole, and has the segment with its signature.
fn signed(d: &[u8]) -> bool {
    let Some((at, count)) = programs(d).filter(|&(_, count)| count <= 32) else { return false };
    let mut parts = d[at..at + 32 * count].chunks_exact(32);
    parts.clone().all(|p| le32(p, 4) as u64 + le32(p, 16) as u64 <= d.len() as u64)
        && parts.any(|p| le32(p, 0) == 0 && le32(p, 24) & 0x0700_0000 == 0x0200_0000 && le32(p, 16) >= 40)
}

/// What to load, and where to. None: not that.
pub struct Wanted<'a> {
    pub manifest: &'a [u8],
    /// What the running image starts with, to tell which slot it is in.
    pub stamp: &'a [u8],
    pub wifi: Option<&'a mut [u8]>,
    /// The memory the processors run it in.
    pub modem: Option<&'a mut [u8]>,
    pub audio: Option<&'a mut [u8]>,
    /// Firmware of the modem's data path, packed (ipa.rs).
    pub ipa: Option<&'a mut [u8]>,
    /// Memory for all of it until it is checked. Left empty.
    pub stage: &'a mut [u8],
}

/// What was loaded.
pub struct Loaded {
    pub unit: u32,
    /// The entry of the manifest it is, and its label.
    pub entry: Option<usize>,
    pub label: [u8; 16],
    pub any: bool,
    /// Not from the partition of the slot the phone starts from.
    pub other_slot: bool,
    pub wifi: u32,
    pub ipa: usize,
    pub audio_segments: usize,
    /// How the digests start: the modem's header, the modem, the Wi-Fi program.
    pub digests: [u32; 3],
}

fn start(d: &Digest) -> u64 {
    d[..8].iter().fold(0, |v, &b| v << 8 | b as u64)
}

/// How much of the memory was written: this much is wiped if it comes to nothing.
#[derive(Default)]
struct Written {
    wifi: usize,
    stage: usize,
    modem: usize,
    audio: usize,
    /// The secure firmware was asked. It is not asked twice.
    asked: bool,
}

/// Load what is wanted from the slot the phone starts from or, if that holds no known build, from
/// the other. True beside it: the image runs from a slot that is still on trial.
pub fn load(board: &mut impl Board, partitions: &Partitions, mut want: Wanted) -> (Result<Loaded, Fault>, bool) {
    let trial = partitions.on_trial(board, want.stamp);
    board.log("ufs_fw: slot on trial ", trial as u64);
    let Some(manifest) = Manifest::read(want.manifest) else { return (Err(Fault::Manifest), trial) };
    let mut result = Err(Fault::NoPartition);
    for (tried, partition) in partitions.in_order(Name::ModemA, Name::ModemB, Name::Modem).enumerate() {
        board.log("ufs_fw: trying lun ", partition.unit as u64);
        let mut written = Written::default();
        result = slot(board, partition, &manifest, &mut want, &mut written);
        match &mut result {
            Ok(loaded) => {
                loaded.other_slot = tried > 0;
                board.log("ufs_fw: verified slot ", loaded.unit as u64);
                break;
            }
            Err(fault) => {
                board.log("ufs_fw: slot rejected ", *fault as u64);
                for (memory, bytes) in [(&mut want.wifi, written.wifi), (&mut want.modem, written.modem), (&mut want.audio, written.audio)] {
                    if let Some(memory) = memory {
                        memory[..bytes].fill(0);
                    }
                }
                want.stage[..written.stage].fill(0);
                if written.asked {
                    break;
                }
            }
        }
    }
    (result, trial)
}

/// Name of the file with a segment: "/image/modem.b02".
struct Piece([u8; 16], usize);
impl Piece {
    fn of(name: &str, number: u8) -> Self {
        let mut text = [0; 16];
        let tail = [b'.', b'b', b'0' + number / 10, b'0' + number % 10];
        let all = b"/image/".iter().chain(name.as_bytes()).chain(&tail);
        let n = text.iter_mut().zip(all).map(|(to, from)| *to = *from).count();
        Piece(text, n)
    }
    fn path(&self) -> &str {
        core::str::from_utf8(&self.0[..self.1]).unwrap_or("")
    }
}

/// The header of a processor's firmware, to `into`: it must be what its first two files say too.
fn header<D: Disk>(files: &mut Volume<Within<'_, D>>, of: &Processor, into: &mut [u8]) -> Option<Layout> {
    let mut path = [0; 16];
    let n = path.iter_mut().zip(b"/image/".iter().chain(of.name.as_bytes()).chain(b".mdt")).map(|(to, from)| *to = *from).count();
    if files.load(core::str::from_utf8(&path[..n]).ok()?, into)? != of.header {
        return None;
    }
    let (mut at, mut same) = (0, true);
    for number in 0..2 {
        let file = files.file(Piece::of(of.name, number).path())?;
        files.read(&file, u32::MAX, |part| {
            same &= into.get(at..at + part.len()) == Some(part);
            at += part.len();
        })?;
    }
    (same && at == of.header).then_some(())?;
    Layout::read(of, &into[..at])
}

/// Every segment, one after the other, to the start of `into`, and the digest of all.
fn gather<D: Disk>(files: &mut Volume<Within<'_, D>>, of: &Processor, layout: &Layout, mut sum: Sha256, into: &mut [u8]) -> Option<Digest> {
    let mut at = 0;
    for s in layout.segments().iter().filter(|s| s.bytes != 0) {
        let file = files.file(Piece::of(of.name, s.file).path()).filter(|f| f.size() == s.bytes)?;
        files.read(&file, u32::MAX, |part| {
            sum.update(part);
            into[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        })?;
    }
    Some(sum.finish())
}

/// Put every segment to where it runs, and nothing around it.
fn place(of: &Processor, layout: &Layout, mut from: &[u8], memory: &mut [u8]) {
    for s in layout.segments() {
        let (bytes, rest) = from.split_at(s.bytes as usize);
        let to = &mut memory[(s.to - of.base) as usize..][..s.memory as usize];
        to[..bytes.len()].copy_from_slice(bytes);
        to[bytes.len()..].fill(0);
        from = rest;
    }
}

const HEADS: usize = 9104 + 9584;

fn slot<B: Board>(board: &mut B, partition: Partition, manifest: &Manifest, want: &mut Wanted, written: &mut Written) -> Result<Loaded, Fault> {
    let mut files = Within { disk: board, partition }.volume().ok_or(Fault::NoFiles)?;
    files.find("/image").ok_or(Fault::NoImages)?;
    let mut build = Build::default();

    // First the Wi-Fi program: it is small, and tells one build from another.
    if let Some(into) = &mut want.wifi {
        let file = files.file("/image/wlanmdsp.mbn").filter(|f| f.size() as usize <= into.len()).ok_or(Fault::WifiProgram)?;
        let mut sum = Sha256::new();
        let done = files.read(&file, u32::MAX, |part| {
            sum.update(part);
            into[written.wifi..][..part.len()].copy_from_slice(part);
            written.wifi += part.len();
        });
        if done.is_none() || !signed(&into[..written.wifi]) {
            return Err(Fault::WifiProgram);
        }
        (build.wifi_bytes, build.wifi) = (written.wifi as u32, sum.finish());
    }

    // Then the headers of the others, and where all of it would go.
    let (heads, stage) = want.stage.split_at_mut_checked(HEADS).ok_or(Fault::Header)?;
    let (modem_head, audio_head) = heads.split_at_mut(9104);
    written.stage = HEADS;
    let digest = |d: &[u8]| {
        let mut sum = Sha256::new();
        sum.update(d);
        sum.finish()
    };
    let mut check = |of: &Processor, head: &mut [u8], memory: &Option<&mut [u8]>| -> Result<_, Fault> {
        let Some(memory) = memory else { return Ok(None) };
        let layout = header(&mut files, of, head).filter(|l| l.segments().iter().all(|s| (s.to - of.base + s.memory) as usize <= memory.len())).ok_or(Fault::Header)?;
        Ok(Some((layout, digest(&head[..of.header]))))
    };
    let modem = check(&MODEM, modem_head, &want.modem)?;
    let audio = check(&AUDIO, audio_head, &want.audio)?;
    build.modem[0] = modem.as_ref().map_or([0; 32], |m| m.1);
    build.audio[0] = audio.as_ref().map_or([0; 32], |a| a.1);

    // What was not asked for is as good as the same.
    let (wifi, modem_too, audio_too) = (want.wifi.is_some(), modem.is_some(), audio.is_some());
    let same = |entry: &Build, build: &Build, of: usize| {
        (!wifi || (entry.wifi_bytes, entry.wifi) == (build.wifi_bytes, build.wifi))
            && (!modem_too || entry.modem[..of] == build.modem[..of])
            && (!audio_too || entry.audio[..of] == build.audio[..of])
    };
    let say = |board: &mut B, what: &str, build: &Build, all: bool| {
        board.log(what, build.wifi_bytes as u64);
        for (there, what, digest) in [
            (wifi, "ufs_fw: wlan_sha  ", &build.wifi),
            (modem_too, "ufs_fw: m_mdt_sha ", &build.modem[0]),
            (modem_too && all, "ufs_fw: modem_sha ", &build.modem[1]),
            (audio_too, "ufs_fw: a_mdt_sha ", &build.audio[0]),
            (audio_too && all, "ufs_fw: adsp_sha  ", &build.audio[1]),
        ] {
            if there {
                board.log(what, start(digest));
            }
        }
    };
    // This much is enough to refuse most others, before 65 MB of them are read.
    if !manifest.any && !manifest.entries().any(|(_, entry)| same(&entry, &build, 1)) {
        say(files.disk.disk, "ufs_fw: allow wl_sz ", &build, false);
        return Err(Fault::Unknown);
    }

    let modem_bytes = modem.as_ref().map_or(0, |m| m.0.bytes());
    let audio_bytes = audio.as_ref().map_or(0, |a| a.0.bytes());
    let stage = stage.get_mut(..modem_bytes + audio_bytes).ok_or(Fault::ModemFile)?;
    written.stage += stage.len();
    let (modem_stage, audio_stage) = stage.split_at_mut(modem_bytes);
    if let Some((layout, _)) = &modem {
        let sum = layout.digest(&MODEM, &modem_head[..MODEM.header]);
        build.modem[1] = gather(&mut files, &MODEM, layout, sum, modem_stage).ok_or(Fault::ModemFile)?;
    }
    if let Some((layout, _)) = &audio {
        let sum = layout.digest(&AUDIO, &audio_head[..AUDIO.header]);
        build.audio[1] = gather(&mut files, &AUDIO, layout, sum, audio_stage).ok_or(Fault::AudioFile)?;
    }
    let entry = manifest.entries().position(|(_, entry)| same(&entry, &build, 2));
    if entry.is_none() && !manifest.any {
        say(files.disk.disk, "ufs_fw: hash wl_sz  ", &build, true);
        return Err(Fault::Changed);
    }

    // It is one of them.
    let mut run = |of: &'static Processor, part: &Option<(Layout, Digest)>, head: &[u8], stage: &[u8], memory: &mut Option<&mut [u8]>, used: &mut usize| {
        let (Some((layout, _)), Some(memory)) = (part, memory) else { return Ok(0) };
        written.asked = true;
        if !files.disk.disk.prepare(of, &head[..of.header], layout.span) {
            return Err(Fault::Refused);
        }
        *used = (layout.span as usize).min(memory.len());
        place(of, layout, stage, memory);
        Ok(layout.count)
    };
    run(&MODEM, &modem, modem_head, modem_stage, &mut want.modem, &mut written.modem)?;
    let audio_segments = run(&AUDIO, &audio, audio_head, audio_stage, &mut want.audio, &mut written.audio)?;
    want.stage[..written.stage].fill(0);
    written.stage = 0;

    let ipa = want.ipa.as_mut().and_then(|into| super::ipa::pack(&mut files, into));
    if want.ipa.is_some() {
        files.disk.disk.log(if ipa.is_some() { "ufs_fw: ipa_fws   " } else { "ufs_fw: ipa_skip  " }, ipa.unwrap_or(0) as u64);
    }
    let mut label = *b"allow-any\0\0\0\0\0\0\0";
    if let Some((name, _)) = entry.and_then(|i| manifest.entries().nth(i)) {
        label.copy_from_slice(name);
    }
    Ok(Loaded {
        unit: partition.unit,
        entry,
        label,
        any: manifest.any,
        other_slot: false,
        wifi: build.wifi_bytes,
        ipa: ipa.unwrap_or(0),
        audio_segments,
        digests: [&build.modem[0], &build.modem[1], &build.wifi].map(|d| (start(d) >> 32) as u32),
    })
}
