//! What VioletOS asks of BearSSL, the C library build_tls.py builds, outside TLS: SHA-256, P-256
//! and AES-128, the last two its constant-time ones (ec_prime_i31, aes_ct). A signature that is
//! only checked has no secret, and takes the faster curve (ec_p256_m31).
//!
//! Each user has this file as a module of its own and links the library. A host test builds the
//! parts of it that it uses (tools/run_unit_tests.py `bearssl_pkg_items`).
#![allow(dead_code)]

use core::ffi::{c_int, c_void};

#[repr(C)]
struct Curves {
    supported: u32,
    generator: *const c_void,
    order: *const c_void,
    x_offset: *const c_void,
    /// The point times a number, in its place; 1 if it was on the curve.
    mul: unsafe extern "C" fn(point: *mut u8, len: usize, x: *const u8, xlen: usize, curve: c_int) -> u32,
    /// The generator times a number.
    mulgen: unsafe extern "C" fn(out: *mut u8, x: *const u8, xlen: usize, curve: c_int) -> usize,
    muladd: *const c_void,
}
#[repr(C)]
struct PublicKey {
    curve: c_int,
    point: *const u8,
    len: usize,
}
#[repr(C)]
struct AesKeys {
    class: *const c_void,
    words: [u32; 60],
    rounds: u32,
}
const P256: c_int = 23;

/// SHA-256 of what comes in pieces.
#[repr(C)]
#[derive(Clone)]
pub struct Sha256 {
    class: *const c_void,
    block: [u8; 64],
    count: u64,
    state: [u32; 8],
}

extern "C" {
    static br_ec_p256_m31: Curves;
    static br_ec_prime_i31: Curves;
    fn br_sha256_init(context: *mut Sha256);
    /// SHA-256's too, by a macro in C.
    fn br_sha224_update(context: *mut Sha256, data: *const u8, len: usize);
    fn br_sha256_out(context: *const Sha256, out: *mut u8);
    fn br_ecdsa_i31_vrfy_raw(curves: *const Curves, hash: *const u8, hash_len: usize, key: *const PublicKey, signature: *const u8, len: usize) -> u32;
    fn br_ecdsa_i31_vrfy_asn1(curves: *const Curves, hash: *const u8, hash_len: usize, key: *const PublicKey, signature: *const u8, len: usize) -> u32;
    fn br_aes_ct_cbcenc_init(keys: *mut AesKeys, key: *const u8, len: usize);
    fn br_aes_ct_cbcenc_run(keys: *const AesKeys, iv: *mut u8, data: *mut u8, len: usize);
}

impl Sha256 {
    pub fn new() -> Sha256 {
        let mut s = Sha256 { class: core::ptr::null(), block: [0; 64], count: 0, state: [0; 8] };
        // SAFETY: it writes the context alone, as in every call below.
        unsafe { br_sha256_init(&mut s) };
        s
    }
    pub fn update(&mut self, data: &[u8]) {
        unsafe { br_sha224_update(self, data.as_ptr(), data.len()) }
    }
    pub fn finish(self) -> [u8; 32] {
        let mut out = [0; 32];
        unsafe { br_sha256_out(&self, out.as_mut_ptr()) };
        out
    }
}
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut s = Sha256::new();
    s.update(data);
    s.finish()
}

fn key(point: &[u8; 65]) -> PublicKey {
    PublicKey { curve: P256, point: point.as_ptr(), len: point.len() }
}
/// Whether `signature` (r and s, 32 bytes each) is one by `key` (04, x, y) over a SHA-256 digest.
pub fn p256(point: &[u8; 65], hash: &[u8; 32], signature: &[u8; 64]) -> bool {
    // SAFETY: it only reads, and the key's point outlives the call.
    unsafe { br_ecdsa_i31_vrfy_raw(&br_ec_p256_m31, hash.as_ptr(), 32, &key(point), signature.as_ptr(), 64) == 1 }
}
/// The same for a signature in ASN.1 (DER).
pub fn p256_der(point: &[u8; 65], hash: &[u8; 32], signature: &[u8]) -> bool {
    unsafe { br_ecdsa_i31_vrfy_asn1(&br_ec_prime_i31, hash.as_ptr(), 32, &key(point), signature.as_ptr(), signature.len()) == 1 }
}

/// A secret that must not stay in memory: written over before it goes.
fn forget<T>(secret: &mut T) {
    // SAFETY: plain numbers and pointers, none of them used again.
    unsafe {
        for i in 0..size_of::<T>() {
            (secret as *mut T).cast::<u8>().add(i).write_volatile(0);
        }
    }
}
/// One block of AES-128, both most significant byte first.
pub fn aes128(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let (mut out, mut iv) = (*block, [0; 16]);
    let mut keys = AesKeys { class: core::ptr::null(), words: [0; 60], rounds: 0 };
    unsafe {
        br_aes_ct_cbcenc_init(&mut keys, key.as_ptr(), 16);
        br_aes_ct_cbcenc_run(&keys, iv.as_mut_ptr(), out.as_mut_ptr(), 16);
    }
    forget(&mut keys);
    out
}
/// The public key (04, x, y) of a private one, a number from 1 to below the curve's order.
pub fn p256_public(private: &[u8; 32]) -> Option<[u8; 65]> {
    let mut out = [0; 65];
    unsafe { (br_ec_prime_i31.mulgen)(out.as_mut_ptr(), private.as_ptr(), 32, P256) == 65 }.then_some(out)
}
/// Diffie-Hellman: the x of the peer's point times `private`. None for a point that is not on the
/// curve (the invalid-curve attack on LE Secure Connections).
pub fn p256_shared(private: &[u8; 32], peer: &[u8; 65]) -> Option<[u8; 32]> {
    let mut point = *peer;
    let good = point[0] == 4 && unsafe { (br_ec_prime_i31.mul)(point.as_mut_ptr(), 65, private.as_ptr(), 32, P256) == 1 };
    let mut x = [0; 32];
    if good {
        x.copy_from_slice(&point[1..33]);
    }
    forget(&mut point);
    good.then_some(x)
}
