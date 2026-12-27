//! Rust's standard library in a native app (apps/lib/native): threads, locks,
//! thread-local variables, files, clocks, the heap and sockets on the real kernel, with
//! no Linux call anywhere. Each line is one check; a failed one says so.
#[cfg(target_os = "hermit")]
extern crate violet_native as _;

use std::cell::Cell;
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::BuildHasher;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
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

/// A file in its own /data, made durable: test_system.py looks for these bytes on
/// the raw disk, where the encrypted volume must not show them.
const MARKER: &[u8] = b"VIOLET-PLAINTEXT-MARKER-nativestd-0123456789";

/// Files that Storage keeps (/data), through the file bridge and its 56 KiB window.
fn stored() -> std::io::Result<()> {
    let mut kept = fs::File::create("/data/nativestd")?;
    kept.write_all(MARKER)?;
    kept.sync_all()?;
    check("a marker made durable in /data", fs::read("/data/nativestd")? == MARKER);

    let (path, next) = ("/data/nativestd.progress", "/data/nativestd.next");
    let mut file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path)?;
    file.write_all(&vec![3; 80 * 1024])?;
    file.sync_all()?;
    // A write across 16 MiB, the bound of a file kept in memory, is taken
    // whole. What is before it was never written, so no large disk is needed.
    let (limit, window) = (16u64 << 20, 56 * 1024);
    file.seek(SeekFrom::Start(limit - window as u64))?;
    let whole = file.write(&vec![7; window + 1])? == window + 1 && file.stream_position()? == limit + 1;
    check("a write across 16 MiB", whole && file.metadata()?.len() == limit + 1);

    #[cfg(target_os = "hermit")]
    {
        use std::os::fd::AsRawFd;
        use violet_native::os;
        os::set_len(file.as_raw_fd(), 80 * 1024).map_err(std::io::Error::from_raw_os_error)?;
        file.rewind()?;
        file.write_all(b"old")?;
        let mut reader = fs::File::open(path)?;
        fs::write(next, b"new")?;
        let mut source = fs::File::open(next)?;
        os::rename(c"/data/nativestd.next", c"/data/nativestd.progress").map_err(std::io::Error::from_raw_os_error)?;
        // Who had the old file open keeps it; the name is the new one's.
        let (mut first, mut last) = ([0; 2], [0; 1]);
        reader.read_exact(&mut first)?;
        file.seek(SeekFrom::Start(2))?;
        file.write_all(b"D")?;
        reader.read_exact(&mut last)?;
        let old = (&first, &last) == (b"ol", b"D") && reader.metadata()?.len() == 80 * 1024;
        check("a file replaced under its reader", old && fs::read(path)? == b"new");
        fs::remove_file(path)?;
        fs::write(path, b"again")?;
        let mut unlinked = [0; 3];
        source.read_exact(&mut unlinked)?;
        check("a file removed under its reader", &unlinked == b"new" && fs::read(path)? == b"again");
    }
    fs::remove_file(path)?;
    beside()
}

/// While one thread's fsync is with Storage, another's calls are answered, not
/// after it (runtime/open/data.rs `fsync`, Wait::Sync). Every fsync that took long
/// enough to tell is judged; the test's disk is slow for this
/// (test_system.py DISK_WRITES).
fn beside() -> std::io::Result<()> {
    const SYNCS: u8 = 6;
    static OVER: AtomicBool = AtomicBool::new(false);
    fs::write("/tmp/nativestd.beside", "x")?;
    let zero = Instant::now();
    let caller = thread::spawn(move || {
        let mut calls = Vec::new();
        while !OVER.load(SeqCst) {
            let from = zero.elapsed();
            let _ = fs::metadata("/tmp/nativestd.beside");
            calls.push((from, zero.elapsed()));
        }
        calls
    });
    let mut file = fs::File::create("/data/nativestd.sync")?;
    let mut syncs = Vec::new();
    for k in 0..SYNCS {
        file.rewind()?;
        file.write_all(&vec![0x5a ^ k; 64 * 1024])?;
        let from = zero.elapsed();
        file.sync_all()?;
        syncs.push((from, zero.elapsed()));
    }
    OVER.store(true, SeqCst);
    let calls = caller.join().unwrap();
    fs::remove_file("/data/nativestd.sync")?;
    syncs.retain(|(from, to)| *to - *from >= Duration::from_millis(20));
    let answered = syncs.iter().all(|&(from, to)| {
        // The longest any call waited inside this fsync, and whether one was both made and answered in it.
        let held = calls.iter().map(|c| c.1.min(to).saturating_sub(c.0.max(from))).max().unwrap_or(to - from);
        held * 2 < to - from && calls.iter().any(|c| c.0 >= from && c.1 <= to)
    });
    check("calls answered beside an fsync", !syncs.is_empty() && answered);
    Ok(())
}

/// Every thread's floating-point registers are its own across calls and other threads.
fn floats() {
    let sums: Vec<f64> = (1..=6u32)
        .map(|n| {
            thread::spawn(move || {
                let mut sum = 0.0f64;
                for k in 1..=2000u32 {
                    sum += f64::from(n) / f64::from(k);
                    if k % 100 == 0 {
                        thread::yield_now();
                    }
                }
                sum / f64::from(n)
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|t| t.join().unwrap())
        .collect();
    check("floating point in six threads", sums.iter().all(|s| (s - sums[0]).abs() < 1e-9 && (8.17..8.19).contains(s)));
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

/// Sockets of this program's own, then the network: the name of the host's echo
/// (targets/qemu/test_system.py `Echo`), asked for and connected to.
fn sockets() -> std::io::Result<()> {
    let limit = Some(Duration::from_millis(50));
    let waits = |e: std::io::Error| matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut);
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let at = listener.local_addr()?;
    let client = thread::spawn(move || -> std::io::Result<_> {
        let mut to = TcpStream::connect(at)?;
        to.set_nodelay(true)?;
        to.write_all(b"from a thread")?;
        to.shutdown(Shutdown::Write)?;
        let mut back = String::new();
        to.read_to_string(&mut back)?;
        Ok((to.local_addr()?, to.peer_addr()?, back))
    });
    let (mut from, who) = listener.accept()?;
    // Looking at what came without taking it is not offered: an error, and nothing is lost.
    let peeked = from.peek(&mut [0; 4]);
    let mut said = String::new();
    from.read_to_string(&mut said)?;
    from.write_all(said.to_uppercase().as_bytes())?;
    drop(from);
    let (local, peer, back) = client.join().unwrap()?;
    check("a connection to itself", peeked.is_err() && said == "from a thread" && back == "FROM A THREAD");
    check("both ends' addresses", who == local && peer == at && at.port() != 0);

    listener.set_nonblocking(true)?;
    check("a listener that does not wait", listener.accept().is_err_and(waits));
    drop(listener);
    check("a port nobody listens on", TcpStream::connect(at).is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused));

    let (one, two) = (UdpSocket::bind("127.0.0.1:0")?, UdpSocket::bind("127.0.0.1:0")?);
    one.send_to(b"a datagram", two.local_addr()?)?;
    let mut buf = [0; 64];
    let (n, who) = two.recv_from(&mut buf)?;
    check("a datagram", &buf[..n] == b"a datagram" && who == one.local_addr()?);
    two.set_read_timeout(limit)?;
    let began = Instant::now();
    check("a read that times out", two.recv(&mut buf).is_err_and(waits) && began.elapsed() >= limit.unwrap());

    let host = ("bridge-echo.test", 7).to_socket_addrs()?.next().unwrap();
    let mut echo = TcpStream::connect_timeout(&host, Duration::from_secs(10))?;
    echo.set_read_timeout(Some(Duration::from_secs(10)))?;
    echo.write_all(b"through the bridge")?;
    let mut back = String::new();
    echo.read_to_string(&mut back)?;
    check("a host by its name, and back", back == "through the bridge");
    // The other side has said all it will; answer on the same connection.
    echo.write_all(b"echo received")?;
    echo.shutdown(Shutdown::Write)?;
    check("nothing more after the end", echo.write(b"x").is_err_and(|e| e.kind() == ErrorKind::BrokenPipe));
    Ok(())
}

fn main() {
    println!("nativestd: {} {} HOME={}", std::env::consts::OS, std::env::args().next().unwrap_or_default(), std::env::var("HOME").unwrap_or_default());
    threads();
    if let Err(e) = files() {
        println!("nativestd: files: FAILED: {e}");
    }
    if let Err(e) = stored() {
        println!("nativestd: stored files: FAILED: {e}");
    }
    floats();
    clocks();
    heap();
    if let Err(e) = sockets() {
        println!("nativestd: sockets: FAILED: {e}");
    }
    println!("nativestd: done");
    std::process::exit(7);
}
