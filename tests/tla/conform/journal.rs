//! What slot_health.rs takes from services/storage/journal.rs, with the CRC-32 eight bytes at a
//! time: both copies of both partition tables are checked for every request in every state.
#[path = "../../../services/storage/journal.rs"]
mod shipped;
pub use shipped::Sector;

const TABLES: [[u32; 256]; 8] = {
    let mut t = [[0; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let (mut crc, mut bit) = (i as u32, 0);
        while bit < 8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xedb8_8320 } else { 0 };
            bit += 1;
        }
        t[0][i] = crc;
        i += 1;
    }
    let mut n = 256;
    while n < 8 * 256 {
        let before = t[n / 256 - 1][n % 256];
        t[n / 256][n % 256] = (before >> 8) ^ t[0][(before & 255) as usize];
        n += 1;
    }
    t
};
pub fn crc32(data: &[u8]) -> u32 {
    !crc_update(!0, data)
}
pub fn crc_update(mut crc: u32, data: &[u8]) -> u32 {
    static T: [[u32; 256]; 8] = TABLES;
    let (words, rest) = data.as_chunks::<8>();
    for w in words {
        let x = u64::from_le_bytes(*w) ^ u64::from(crc);
        crc = (0..8).fold(0, |c, k| c ^ T[7 - k][(x >> (8 * k)) as usize & 255]);
    }
    rest.iter().fold(crc, |c, b| (c >> 8) ^ T[0][(c as u8 ^ b) as usize])
}
/// It is the shipped one.
pub fn check() {
    let data: Vec<u8> = (0..4096u32).map(|i| (i * i >> 3) as u8).collect();
    for n in (0..64).chain([92, 512, 4096]) {
        assert_eq!((crc32(&data[..n]), crc_update(7, &data[..n])), (shipped::crc32(&data[..n]), shipped::crc_update(7, &data[..n])));
    }
}
