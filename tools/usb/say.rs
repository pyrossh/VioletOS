//! What a phone refuses until its owner allows it, and what to do on the phone then. usb_access.py
//! has the same sentences for the Python tools (test_usb_access.py compares them).
pub const OFF: &str = "USB access is off. On the phone: Settings, USB access, then Allow. If it is on already, unlock the phone once.";
pub const LOCKED: &str = "The phone is locked. Unlock it and try again.";
pub const PRIVATE: &str = "The phone is showing its passcode pad or a question. Answer it on the phone first.";
pub const FINGERS: &str = "Fingerprints are added and removed on the phone: Settings, Fingerprint.";
pub const SET_UP: &str = "This phone is already set up or has a key. On the phone: Settings, USB access, then Allow. Then try again.";
pub const STARTING: &str = "The phone is still starting. Wait for Home, then try again.";
pub const AGAIN: &str = "The phone refused that just now. Try again.";
/// How a tool ends when the phone refused.
pub const REFUSED: u8 = 4;
