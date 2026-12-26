//! The file bridge as services/files/process.rs builds it: the shipped
//! server, /data (fs.rs, fileops.rs), its write-back (data.rs, which runs
//! writeback.rs, and its way to Storage) and the policy's path rule
//! (decide.rs). `sys` is what the supervisor gives it: the memory it shares
//! with Storage (crate::storage) and an endpoint of Runtime (super::runtime).
pub use crate::protocol::Message;

/// data.rs's sync calls name their app; the server checked it already.
pub type Who = ();
pub mod syscall {
    pub const ENOENT: i32 = -2;
    pub const EIO: i32 = -5;
    pub const EEXIST: i32 = -17;
    pub const ENOTDIR: i32 = -20;
    pub const EISDIR: i32 = -21;
    pub const ENOTEMPTY: i32 = -39;
}
pub mod sys {
    /// The bridge's own slot 2 (one table here has every process's).
    pub const SLOT_RUNTIME: u32 = 0x1d02;
    pub fn storage_window() -> *mut u8 {
        crate::storage::shared()
    }
    pub fn pause() {}
}

#[path = "../../../../runtime/open/vma.rs"]
pub mod vma;
#[path = "../../../../runtime/open/fs.rs"]
pub mod fs;
#[path = "../../../../runtime/open/fileops.rs"]
pub mod fileops;
#[path = "../../../../runtime/open/data.rs"]
pub mod data;
#[path = "../../../../system/sentinel/common.rs"]
pub mod common;
#[path = "../../../../system/sentinel/decide.rs"]
pub mod decide;
#[path = "../../../../services/files/proto.rs"]
pub mod proto;
#[path = "../../../../services/files/server.rs"]
pub mod server;
