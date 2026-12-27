//! The native protocol (runtime/arch/native_ops.rs) where it joins the
//! loader, the process manager and the policy: what an app is answered, what
//! ends it, and which programs start at all.
use crate::open::front::Touched;
use crate::open::vma::Access::{Read, Write};
use crate::world::*;

#[test]
fn a_bad_memory_access_ends_the_program_with_status_139() {
    let mut w = World::boot(Image::new().app("probe", ""));
    let i = w.open_app("probe");
    assert_eq!(w.app(i).touch(0x1000, Read), Touched::Ended(139));
    assert_eq!(w.logged("probe (pid 101) exited with status 139"), 1);
    assert!(w.running(w.rt.home.unwrap()));
}

#[test]
fn an_image_the_loader_refuses_does_not_start_and_the_caller_lives() {
    let rwx = elf(2, 0x20000, &[(0x20000, vec![0x22; 0x100], 0x100, 7)]);
    // A program that names a loader (PT_INTERP), as Linux's are linked.
    let mut linked = program("linked");
    linked[64..68].copy_from_slice(&3u32.to_le_bytes());
    let mut w = World::boot(Image::new().app("caller", "").file("/apps/bad", &rwx).file("/apps/linked", &linked).file("/apps/notelf", b"plain text"));
    let i = w.open_app("caller");
    let apps = w.rt.apps.iter().flatten().count();
    let free = w.rt.pool.available();
    for bad in ["/apps/bad", "/apps/linked", "/apps/notelf", "/apps/missing"] {
        assert!(w.start(bad, Some(i)).is_err(), "{bad}");
    }
    assert!(w.running(i));
    assert_eq!(w.rt.apps.iter().flatten().count(), apps);
    assert_eq!(w.rt.pool.available(), free, "a refused program leaves no pages behind");
}

#[test]
fn a_programs_calls_meet_the_policy_and_its_addresses_are_used_whole() {
    let mut w = World::boot(Image::new().app("probe", ""));
    let i = w.open_app("probe");
    let mut p = w.app(i);
    let mic = p.string(0, "/dev/violet/mic");
    assert!(mic >= 1 << 32, "app memory lies above 4 GiB");
    assert_eq!(p.call(ops::OPEN, O_RDWR, [mic, 0, 0]), i64::from(EACCES), "no capability");
    let none = p.string(64, "/dev/violet/nothing");
    assert_eq!(p.call(ops::OPEN, O_RDWR, [none, 0, 0]), i64::from(ENOENT));
    let screen = p.string(128, "/dev/violet/screen");
    let fd = p.call(ops::OPEN, O_RDWR, [screen, 0, 0]);
    assert!(fd >= 0, "{fd}");
    assert_eq!(p.socket(ops::IPV4, ops::STREAM), Err(EACCES));
    assert_eq!(p.close(fd as i32), Ok(0));
    assert_eq!(p.close(fd as i32), Err(EBADF));
    // An operation the protocol does not have.
    for op in [0, 0xffa17, u32::MAX] {
        assert_eq!(p.call(op, 0, [0; 3]), i64::from(ENOSYS), "{op:#x}");
    }
    // A pointer is used whole: one that differs from the app's memory only
    // above bit 32 names nothing, nor does a sign-extended (kernel-half) one.
    for wrong in [mic ^ 1 << 40, mic & 0xffff_ffff, 0xffff_8000_0000_0000 | mic] {
        assert_eq!(p.call(ops::OPEN, O_RDWR, [wrong, 0, 0]), i64::from(EFAULT), "{wrong:#x}");
    }
    // A descriptor is the whole of `n`.
    assert_eq!(p.call(ops::CLOSE, 0xffff_fff7, [0; 3]), i64::from(EBADF));
    assert_eq!(p.call(ops::READ, 0xffff_fff7, [mic, 4, 0]), i64::from(EBADF));
    // MAP answers a whole address, in the band for mapped memory.
    let l = p.layout();
    let at = p.map(0x10000, 3).unwrap();
    assert!(at >= l.mmap_base && at < l.mmap_top, "{at:#x}");
    assert_eq!(p.touch(at, Write), Touched::Ok);
    assert!(w.running(i));
}
