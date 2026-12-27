//! The loaders' verified-boot check (loader.rs, and targets/qemu64/verify.rs): verified.rs with the
//! keys the image pins (image/packages/sign.py) and BearSSL's SHA-256 and P-256.
include!(env!("VIOLET_PACKAGE_KEYS_RS"));
#[path = "verified.rs"]
mod verified;

#[path = "../../services/radio/bearssl.rs"]
mod bearssl;

/// Each image where it lies in memory, and the bootloader's rollback floor (verified.rs
/// `handoff_floor`). The system version if all may start; otherwise the number of a
/// `verified::Refusal`, and nothing may.
///
/// The builds look for this symbol: a loader that dropped the check has none.
#[no_mangle]
#[inline(never)]
pub fn verified_boot(manifest: &[u8], kernel: &[u8], root: &[u8], apps: &[u8], floor: [u32; 3]) -> Result<u32, u32> {
    let floor = verified::handoff_floor(floor).map_err(|why| why as u32)?;
    // A release loader starts no /apps image the release root did not sign.
    verified::check(manifest, TARGET, KEYS, floor, RELEASE, kernel, root, apps, bearssl::sha256, bearssl::p256)
        .map(|v| v.version)
        .map_err(|why| why as u32)
}
