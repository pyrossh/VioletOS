#[path = "../../services/storage/journal.rs"]
mod journal;
mod boot_history;
use std::{fs::OpenOptions, os::unix::fs::FileExt};

#[test]
fn interrupted_boot_recovered_after_reopening_disk() {
    let path = std::env::temp_dir().join(format!("violet-history-{}", std::process::id()));
    let initial = OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
    initial.set_len(1536).unwrap();
    initial.write_all_at(boot_history::TAG, 0).unwrap();
    drop(initial);
    let checkpoint = |stage, cut| {
        let file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
        boot_history::update(stage, |slot| {
            let mut b=[0;512];
            file.read_exact_at(&mut b, u64::from(slot)*512).map_err(|_| ())?;
            Ok(b)
        }, |slot, bytes| {
            file.write_all_at(&bytes[..cut], u64::from(slot)*512).map_err(|_| ())?;
            file.sync_data().map_err(|_| ())
        })
    };
    // The loader's first stage keeps the last stage of the boot before it.
    assert_eq!(checkpoint(21,512),Ok(0));
    assert_eq!(checkpoint(22,512),Ok(0));
    assert_eq!(checkpoint(23,40),Err(()));
    assert_eq!(checkpoint(21,512),Ok(22));
    assert_eq!(checkpoint(23,512),Ok(22));
    // The supervisor's and Storage's.
    assert_eq!(checkpoint(4,512),Ok(22));
    assert_eq!(checkpoint(5,512),Ok(22));
    assert_eq!(checkpoint(21,512),Ok(5));
    // A refused boot (verified boot reason 7, before stage 21) is that
    // boot's first and last stage; the next boot reports it.
    assert_eq!(checkpoint(97,512),Ok(21));
    assert_eq!(checkpoint(21,512),Ok(97));
    assert_eq!(checkpoint(45,512),Ok(21));
    assert_eq!(checkpoint(21,512),Ok(45));
    for bad in [0u8, 1, 3, 7, 20, 24, 40, 52, 60, 72, 90, 100] {
        assert_eq!(checkpoint(bad,512),Err(()));
    }
    std::fs::remove_file(path).unwrap();
}
#[test]
fn missing_marker_prevents_all_writes() {
    assert_eq!(boot_history::update(21, |_| Ok([0;512]), |_,_| panic!("unexpected write")), Err(()));
}
