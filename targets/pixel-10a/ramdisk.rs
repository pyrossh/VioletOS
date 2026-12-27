//! The Pixel 10a's disk: half a gibibyte of its memory. The phone's own storage is never written,
//! so whatever VioletOS keeps is gone after a restart, and Android's data is as it was.
//!
//! The first megabyte is laid out as on every disk (services/storage/extent.rs), then the installed
//! apps have 128 MiB, and the second half is the data volume.

use crate::journal::Sector;

#[allow(dead_code)]
#[path = "../../services/storage/extent.rs"]
pub mod extent;

/// Where the supervisor maps it, and how much (pixel_supervisor.h). The loader cleared it.
const MEMORY: usize = 0x4000_0000;
const BYTES: usize = 0x2000_0000;
const APPS: usize = 4096;
const APP_SECTORS: usize = 1 << 18;
const DATA: usize = 1 << 19;
const _: () = assert!(APPS >= extent::SMALL_END && APPS + APP_SECTORS <= DATA && DATA < BYTES / 512);

pub struct Disk {
    memory: *mut u8,
    pub sectors: usize,
    /// The data volume's extent once Storage has placed it (`use_data`).
    data: extent::Place,
}

impl Disk {
    pub fn open() -> Option<Self> {
        Some(unsafe { Self::over(MEMORY as *mut u8, BYTES / 512) })
    }
    pub fn open_checked() -> Result<Self, &'static [u8]> {
        Self::open().ok_or(b"")
    }
    /// # Safety
    /// `memory` is `sectors` sectors that nobody else uses.
    pub unsafe fn over(memory: *mut u8, sectors: usize) -> Self {
        Self { memory, sectors, data: extent::NOWHERE }
    }
    /// The bytes of `bytes / 512` sectors from the `index`th of the extent (first, count).
    fn run(&self, (first, count): (usize, usize), index: usize, bytes: usize) -> Result<*mut u8, ()> {
        let n = bytes / 512;
        let end = index.checked_add(n).ok_or(())?;
        if bytes % 512 != 0 || end > count || first + end > self.sectors {
            return Err(());
        }
        Ok(unsafe { self.memory.add((first + index) * 512) })
    }
    fn get(&self, extent: (usize, usize), index: usize, to: &mut [u8]) -> Result<(), ()> {
        let from = self.run(extent, index, to.len())?;
        unsafe { core::ptr::copy_nonoverlapping(from, to.as_mut_ptr(), to.len()) };
        Ok(())
    }
    fn put(&mut self, extent: (usize, usize), index: usize, from: &[u8]) -> Result<(), ()> {
        let to = self.run(extent, index, from.len())?;
        unsafe { core::ptr::copy_nonoverlapping(from.as_ptr(), to, from.len()) };
        Ok(())
    }
    fn all(&self) -> (usize, usize) {
        (0, self.sectors)
    }
    fn apps(&self) -> (usize, usize) {
        (APPS, self.app_sectors())
    }
    fn volume(&self) -> (usize, usize) {
        (self.data.first as usize, self.data.count as usize)
    }

    pub fn read(&mut self, index: usize) -> Result<Sector, ()> {
        let mut s = [0; 512];
        self.get(self.all(), index, &mut s).map(|_| s)
    }
    pub fn write(&mut self, index: usize, bytes: &mut Sector) -> Result<(), ()> {
        self.put(self.all(), index, bytes)
    }
    pub fn flush(&mut self) -> Result<(), ()> {
        Ok(())
    }
    pub fn commit(&mut self, index: usize, bytes: &mut Sector) -> Result<(), ()> {
        self.write(index, bytes)
    }

    pub fn app_sectors(&self) -> usize {
        APP_SECTORS.min(self.sectors.saturating_sub(APPS))
    }
    pub fn app_read(&mut self, index: usize) -> Result<Sector, ()> {
        let mut s = [0; 512];
        self.get(self.apps(), index, &mut s).map(|_| s)
    }
    pub fn app_write(&mut self, index: usize, bytes: &mut Sector) -> Result<(), ()> {
        self.put(self.apps(), index, bytes)
    }
    pub fn app_read_run(&mut self, index: usize, buf: &mut [u8]) -> Result<(), ()> {
        self.get(self.apps(), index, buf)
    }
    pub fn app_write_run(&mut self, index: usize, buf: &[u8]) -> Result<(), ()> {
        self.put(self.apps(), index, buf)
    }

    pub fn data_offer(&self) -> extent::Place {
        extent::Place { first: DATA as u32, count: self.sectors.saturating_sub(DATA) as u32, raw: false }
    }
    pub fn use_data(&mut self, p: extent::Place) {
        self.data = p;
    }
    pub fn data_sectors(&self) -> usize {
        self.data.count as usize
    }
    pub fn data_read(&mut self, index: usize) -> Result<Sector, ()> {
        let mut s = [0; 512];
        self.get(self.volume(), index, &mut s).map(|_| s)
    }
    pub fn data_write(&mut self, index: usize, bytes: &mut Sector) -> Result<(), ()> {
        self.put(self.volume(), index, bytes)
    }
    pub fn data_read_run(&mut self, index: usize, buf: &mut [u8]) -> Result<(), ()> {
        self.get(self.volume(), index, buf)
    }
    pub fn data_write_run(&mut self, index: usize, buf: &[u8]) -> Result<(), ()> {
        self.put(self.volume(), index, buf)
    }

    /// No Android partition to claim, no boot slots: updates are the installer's (README.md).
    pub fn adopt_userdata(&mut self) -> &'static [u8] {
        b"NO USERDATA"
    }
    pub fn slot_geometry(&self) -> Option<(u32, [u32; 2], u32)> {
        None
    }
    pub fn slot_read(&mut self, _lba: u32) -> Result<Sector, ()> {
        Err(())
    }
    pub fn slot_write(&mut self, _lba: u32, _bytes: &mut Sector) -> Result<(), ()> {
        Err(())
    }
    pub fn rate(&self) -> [u8; 16] {
        [0; 16]
    }
    /// Byte 15: /data is encrypted with the processor's AES instructions.
    pub fn card_info(&self) -> [u8; 16] {
        let mut c = [0; 16];
        c[15] = self.cpu_has_aes() as u8;
        c
    }
    /// The loader leaves "ISAR" and ID_AA64ISAR0_EL1's low word, which a service cannot read, in
    /// the root key's page.
    pub fn cpu_has_aes(&self) -> bool {
        let word = |n: usize| unsafe { ((0x0b00_4200 + 4 * n) as *const u32).read_volatile() };
        word(0) == 0x5241_5349 && word(1) >> 4 & 0xf >= 1
    }
}
