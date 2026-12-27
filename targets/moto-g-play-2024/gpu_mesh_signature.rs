//! Compiler trust gate shared by the restricted mesh install path and host tests.
//! The public key is supplied by the firmware build, never by an application.
#[path = "../../services/radio/bearssl.rs"]
mod bearssl;
pub fn verified<'a>(data: &'a [u8], public: &[u8;65]) -> Option<&'a [u8]> {
    if !(144..=256*1024).contains(&data.len()) { return None; }
    let (payload,signature)=data.split_at(data.len()-64);
    bearssl::p256(public, &bearssl::sha256(payload), signature.try_into().ok()?).then_some(payload)
}
