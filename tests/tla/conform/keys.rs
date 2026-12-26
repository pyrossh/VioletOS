// What a build pins (image/packages/sign.py writes it), for verify.rs in packages.rs.
pub const TARGET: u32 = 0x554d_4551;
pub const RELEASE: bool = false;
pub const KEYS: &[(u32, [u8; 65])] = &[(1, [0x77; 65])];
