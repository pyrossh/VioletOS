//! The core a service's thread runs on.
//!
//! Core 0 holds the Open Runtime's loop (150), the services that run only while that loop waits
//! for their answer (the network bridge, Bluetooth, Display, Files, Touch), Power and this
//! supervisor (a sleep parks every other core and makes its steps on core 0,
//! targets/moto-g-pure/sleep.rs). Storage and Radio work on their own: Storage's write-back,
//! with XTS-AES and the integrity tags, and Radio's network and Wi-Fi. At 100 on core 0 they ran
//! only when the loop let them, so while an app kept the loop busy (a browser's 3,000 calls a
//! second) the requests the loop was waiting for queued behind it.
//!
//! USB Diagnostics and Camera also work on their own, polling their hardware. With them on core
//! 0, each time the Open Runtime stepped aside for the services there (runtime/open/cores.rs
//! RELIEF_NS, about 150 times a second under a browser-shaped load) it lost 1.3 ms instead of
//! 80 us, a sixth of its time; on the Moto G Pure, moving them to Storage's core took the load's
//! round trips at the 99th percentile from 24 ms to 6 ms and a cheap call from another app from
//! 10 ms to 1 ms (measured November 30, 2026). Audio stays on core 0: it shares nothing with
//! background apps there, and moving it changed the relief by 65 us.
//!
//! With four cores or more each gets one of the background apps' cores (runtime/open/cores.rs: 2
//! and up), at the same priority as those apps (100), round robin with them; the Moto G Pure's
//! load meters cover both cores, so Power's governor sees the work. With fewer cores they stay
//! on core 0, as before.
//!
//! The Moto G Play's SM6225 starts its Cortex-A73s first (loader head.S: logical cores 1-4; 0 and
//! 5-7 are Cortex-A53s). Storage and Radio go to the A53s 5 and 6, so the app in front's
//! processes get the A73s 2-4 (runtime/open/cores.rs `BIG_FIRST`). Its Open Runtime's loop
//! answers every call and page fault of every app, so there it runs on the A73 1, and with it
//! every service that works only while the loop waits for it: on the A53 0 the loop was the
//! browser's bottleneck. Core 0 keeps this supervisor, Power and Audio. The app in front then
//! runs on the A73 4 (runtime/open/sys.rs).

/// A board's cores: Storage's, Radio's, the Open Runtime's, Display's and Touch's, and how many
/// the phone must have before the last three leave core 0.
pub struct Cores {
    pub storage: u32,
    pub radio: u32,
    pub runtime: u32,
    pub display: u32,
    pub touch: u32,
    pub runtime_needs: u32,
}
/// Storage and Radio leave core 0 from this many cores.
const NEEDED: u32 = 4;
/// Every board but the Moto G Play.
#[allow(dead_code)]
pub const PLAIN: Cores = Cores { storage: 2, radio: 3, runtime: 0, display: 0, touch: 0, runtime_needs: 4 };
/// The Moto G Play's: the fast cores come first.
#[allow(dead_code)]
pub const BIG_FIRST: Cores = Cores { storage: 5, radio: 6, runtime: 1, display: 2, touch: 3, runtime_needs: 8 };

impl Cores {
    /// `wanted` (0, or one of the cores above) on a kernel that runs `cores` of them.
    pub const fn core(&self, wanted: u32, cores: u32) -> u32 {
        let with_runtime = wanted == self.runtime || wanted == self.display || wanted == self.touch;
        if wanted != 0 && with_runtime && cores < self.runtime_needs {
            return 0;
        }
        if cores >= NEEDED && wanted < cores {
            wanted
        } else {
            0
        }
    }
}
