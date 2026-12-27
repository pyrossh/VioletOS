//! Rust's standard library in a native app (apps/lib/native): threads, locks,
//! thread-local variables, files, clocks and the heap on the real kernel, with
//! no Linux call anywhere. Each line is one check; a failed one says so.
#[cfg(target_os = "hermit")]
extern crate violet_native as _;

use std::cell::Cell;
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::BuildHasher;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{mpsc, Arc, Barrier, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

fn check(what: &str, ok: bool) {
    println!("nativestd: {what}: {}", if ok { "ok" } else { "FAILED" });
}

static ENDED: AtomicU32 = AtomicU32::new(0);

/// Counts a thread's end, by the destructor of its thread-local variable.
struct Ends(Cell<u32>);
impl Drop for Ends {
    fn drop(&mut self) {
        ENDED.fetch_add(self.0.get(), SeqCst);
    }
}

#[repr(align(64))]
struct Wide(Cell<u64>);

thread_local! {
    static ENDS: Ends = const { Ends(Cell::new(0)) };
    static WIDE: Wide = const { Wide(Cell::new(0x1234_5678_9abc_def0)) };
}

fn threads() {
    let total = Arc::new((Mutex::new(0u32), Condvar::new()));
    let workers: Vec<_> = (1..=4u32)
        .map(|n| {
            let total = total.clone();
            thread::spawn(move || {
                *total.0.lock().unwrap() += n;
                total.1.notify_all();
                n * 10
            })
        })
        .collect();
    let seen = *total.1.wait_while(total.0.lock().unwrap(), |t| *t < 10).unwrap();
    let results: Vec<u32> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    check("four threads, a lock and a condition variable", seen == 10 && results == [10, 20, 30, 40]);

    // Its variables start fresh in every thread, are aligned, and are dropped at its end.
    let fresh = (0..200u64).all(|n| {
        thread::spawn(move || {
            ENDS.with(|e| e.0.set(1));
            WIDE.with(|w| {
                let first = w.0.replace(n);
                first == 0x1234_5678_9abc_def0 && w.0.get() == n && w as *const Wide as usize % 64 == 0
            })
        })
        .join()
        .unwrap()
    });
    check("thread-local variables of 200 threads, one after another", fresh && ENDED.load(SeqCst) == 200);

    let all = Arc::new(Barrier::new(41));
    let many: Vec<_> = (0..40)
        .map(|_| {
            let all = all.clone();
            thread::Builder::new().stack_size(64 << 10).spawn(move || all.wait().is_leader()).unwrap()
        })
        .collect();
    let mine = all.wait().is_leader();
    let leaders = many.into_iter().map(|t| t.join().unwrap()).filter(|&l| l).count() + usize::from(mine);
    check("40 threads at once", leaders == 1);

    let (send, receive) = mpsc::channel();
    // (Never joined: what they leave behind is cleared away by the next one.)
    for n in 0..50u64 {
        let send = send.clone();
        thread::spawn(move || send.send(n).unwrap());
    }
    drop(send);
    check("50 threads nobody joins, and a channel", receive.iter().sum::<u64>() == 1225);

    let (lock, never) = (Mutex::new(()), Condvar::new());
    let began = Instant::now();
    let (_held, waited) = never.wait_timeout(lock.lock().unwrap(), Duration::from_millis(30)).unwrap();
    check("a wait that times out", waited.timed_out() && began.elapsed() >= Duration::from_millis(30));
    check("more than no processor", thread::available_parallelism().unwrap().get() >= 1);
}

fn files() -> std::io::Result<()> {
    let folder = "/tmp/nativestd";
    let _ = fs::remove_file("/tmp/nativestd/note");
    let _ = fs::remove_dir(folder);
    fs::create_dir(folder)?;
    check("a folder made twice", fs::create_dir(folder).is_err_and(|e| e.kind() == ErrorKind::AlreadyExists));
    fs::write("/tmp/nativestd/note", "written by a native app")?;
    fs::OpenOptions::new().append(true).open("/tmp/nativestd/note")?.write_all(b", twice")?;
    check("a file written, added to and read", fs::read_to_string("/tmp/nativestd/note")? == "written by a native app, twice");
    let mut file = fs::File::open("/tmp/nativestd/note")?;
    let mut word = String::new();
    file.seek(SeekFrom::End(-5))?;
    file.read_to_string(&mut word)?;
    check("a file from its end", word == "twice" && file.metadata()?.len() == 30 && file.metadata()?.is_file());
    let names: Vec<String> = fs::read_dir(folder)?.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    check("a folder listed", names == ["note"] && fs::metadata(folder)?.is_dir());
    fs::remove_file("/tmp/nativestd/note")?;
    fs::remove_dir(folder)?;
    check("a file that is gone", fs::read("/tmp/nativestd/note").is_err_and(|e| e.kind() == ErrorKind::NotFound));
    check("another app's files", fs::read_dir("/data/settings").is_err() && fs::write("/apps/nativestd", "").is_err());
    Ok(())
}

fn clocks() {
    let began = Instant::now();
    thread::sleep(Duration::from_millis(50));
    let slept = began.elapsed();
    check("asleep for 50 ms", slept >= Duration::from_millis(50) && slept < Duration::from_secs(5));
    let year = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() / 31_556_952 + 1970;
    check("the time of day", (2025..2100).contains(&year));
}

fn heap() {
    let workers: Vec<_> = (0..4u8)
        .map(|n| {
            thread::spawn(move || {
                let mut kept: Vec<Vec<u8>> = Vec::new();
                for size in (1..400).map(|k| k * 37) {
                    kept.push(vec![n; size]);
                    if size % 3 == 0 {
                        kept.swap_remove(kept.len() / 2);
                    }
                }
                kept.iter().all(|v| v.iter().all(|&b| b == n))
            })
        })
        .collect();
    check("four threads on one heap", workers.into_iter().all(|w| w.join().unwrap()));
    // More than the app may hold if none of it were given back.
    let given_back = (0..200).all(|n| {
        let mut big = vec![0u8; 8 << 20];
        big.iter_mut().step_by(4096).for_each(|b| *b = n);
        big[4096 * 7] == n && big[1] == 0
    });
    check("8 MiB taken and given back 200 times", given_back);
    let mut grown = Vec::new();
    (0..300_000u32).for_each(|n| grown.push(n));
    check("a list that grows", grown.iter().enumerate().all(|(k, &n)| k as u32 == n));
    check("a hash key of its own each time", RandomState::new().hash_one(1) != RandomState::new().hash_one(1));
}

fn main() {
    println!("nativestd: {} {} HOME={}", std::env::consts::OS, std::env::args().next().unwrap_or_default(), std::env::var("HOME").unwrap_or_default());
    threads();
    if let Err(e) = files() {
        println!("nativestd: files: FAILED: {e}");
    }
    clocks();
    heap();
    println!("nativestd: done");
    std::process::exit(7);
}
