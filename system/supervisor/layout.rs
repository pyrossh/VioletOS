//! Who is who, and where things are: the components' identities, the places of the capabilities
//! the supervisor puts into their spaces, and the addresses it maps their pages at. What differs
//! between the boards is in `board` (targets/*/supervisor.rs).
#![allow(dead_code)] // Some are one board's.

use crate::board::Board;
use crate::hooks::Hooks;
use crate::memory::PAGE;

// ---- The components ----
// They are also the slots of a catalog (system/package-manager/catalog.rs) and, plus 16, the
// badges their faults arrive with.
pub const LAUNCHER: usize = 1;
pub const WATCH: usize = 2;
pub const RUNTIME: usize = 3;
pub const TOUCH: usize = 4;
pub const DISPLAY: usize = 5;
pub const STORAGE: usize = 6;
pub const RADIO: usize = 7;
pub const POWER: usize = 8;
pub const PACKAGES: usize = 9;
pub const WIFI: usize = 10;
/// The first of Runtime's workers, one for each lane from Touch to Packages.
pub const FIRST_WORKER: usize = 15;
/// Built-in apps and services of the first catalog: the identities below the workers'.
pub const COUNT: usize = 15;
/// Only the Moto G Pure has it: QEMU, the Pixel and the Moto G Play leave the slot empty.
pub const USB_DIAG: usize = 21;
pub const AUDIO: usize = 22;
/// The Bluetooth service (services/bluetooth/process.rs): the HCI multiplexer and the host. It
/// maps the two HCI pages Radio serves the controller through (on QEMU plain memory: there is no
/// controller). The Open Runtime, which forwards its apps' /dev/violet/hci and
/// /dev/violet/bluetooth calls over one endpoint and a 64 KiB window, maps neither. It holds a
/// Display capability of its own, for the pairing prompt, and a page Storage writes its bond
/// store's sealing key into.
pub const BT: usize = 23;
/// The Open Runtime hosts the apps from /apps.
pub const OPEN_RT: usize = 24;
/// Camera serves the image sensors to the Open Runtime.
pub const CAMERA: usize = 25;
/// The Sentinel (system/sentinel) decides the Open Runtime's capability policy in an address
/// space of its own. It gets the receive side of one endpoint, which only the Open Runtime can
/// call, 64 KiB of private heap and two windows shared with the Open Runtime: requests (the
/// runtime writes, the Sentinel reads) and replies (the other way round). No device but, on QEMU
/// and the Pixel, the root key blob's page, read-only (its sealing key).
pub const SENTINEL: usize = 26;
/// The process manager (system/procmgr) holds the open apps' memory: the pool, the ASID pool and
/// the kernel memory their page directories, CNodes and threads are made from. The Open Runtime
/// holds none of it and asks over one endpoint, with a 64 KiB window both map and a status page
/// only the process manager writes. It also gets the Open Runtime's fault endpoint (app threads
/// fault to badged copies), its CSpace (for the runtime's copies of app threads) and its VSpace
/// (where it maps the runtime's heap, image and the apps' screen surfaces).
pub const PROCMGR: usize = 27;
/// The network bridge (services/net): open apps' sockets and the phone's resolver. It maps the
/// pages Radio (on QEMU the emulator's host relay) serves sockets through; the Open Runtime,
/// which forwards its apps' calls over one endpoint and a 64 KiB window, does not.
pub const NET: usize = 28;
/// The file bridge (services/files): open apps' /data and its write-back to Storage. It maps
/// Storage's 64 KiB window and the page beside it that says whose turn it is with the window
/// (services/storage/turn.rs). It holds a Runtime endpoint under its own badge, on which Runtime
/// serves Storage's lane and nothing else, and refuses that lane to the Open Runtime while the
/// bridge runs. The process manager maps the bridge's heap from the pool.
pub const FILES: usize = 29;
/// The fingerprint service (services/fingerprint), the Moto G Play's: it owns the sensor's pins
/// and its firmware calls, keeps its template store in Storage through a window of its own and
/// publishes its state to the Open Runtime and Display.
pub const FINGERPRINT: usize = 30;
/// The GPU service (services/gpu), the Moto G Play's: it owns the GPU's registers and memory;
/// the Open Runtime talks to it over an endpoint and a 64 KiB window (/dev/violet/gpu).
pub const GPU: usize = 31;
pub const TOTAL: usize = 32;

/// The components of a catalog: not the workers, which run Runtime's package.
pub const fn in_catalog(id: usize) -> bool {
    (id != 0 && id < COUNT) || (id >= USB_DIAG && id < TOTAL)
}
/// An app of the first catalog, which Runtime may open and close.
pub const fn is_app(id: usize) -> bool {
    id < COUNT && (id == WATCH || id >= WIFI)
}

// ---- The badges on the supervisor's own endpoint ----
// 16 and up mean faults, so Audio's, Camera's and USB Diagnostics' requests come under
// identities of apps that never hold it.
pub const FAULT: u64 = 16;
pub const AUDIO_LIFE_BADGE: u64 = 12;
pub const CAMERA_LIFE_BADGE: u64 = 13;
pub const USB_TRANSFER_BADGE: u64 = 14;

// ---- Every process ----
/// A small CSpace: 32 slots.
pub const CAP_BITS: u32 = 5;
/// The process's fault endpoint, badged FAULT + its identity.
pub const FAULT_SLOT: u64 = 15;
pub const BASE: u64 = 0x10_0000;
pub const IPC_BUFFER: u64 = 0x20_0000;
pub const STACK_TOP: u64 = 0x14_0000;
/// The packages of the launcher, the stopwatch, Runtime and the apps end below their two-page
/// stack at 0x13e000. A service (`own_stack`) keeps its stack out of its image and may fill this
/// much, also the most a USB upload may be: only Radio and USB Diagnostics are uploaded.
pub const SERVICE_WINDOW: u32 = 0x8_0000;
/// Storage's stack, apart from its image with an unmapped page below it: its nested sector
/// buffers, the first mount of /data (32 KiB were too few) and the eMMC's multi-block runs (48
/// were, by about 2 KiB on the phone, November 29, 2026).
pub const STORAGE_STACK_TOP: u64 = 0x0240_0000;
pub const STORAGE_STACK_PAGES: u64 = 32;
/// Its cipher scratch (services/storage/crypt/mod.rs SCRATCH, DATA_BATCH).
pub const STORAGE_SCRATCH: u64 = 0x0280_0000;
pub const STORAGE_SCRATCH_PAGES: u64 = 4;
/// Radio's: signing in to an 802.1X network with a TLS client certificate can take 43 KiB.
pub const RADIO_STACK_TOP: u64 = 0x0260_0000;
pub const RADIO_STACK_PAGES: u64 = 16;
/// Every other service's, clear of the private memory at PRIVATE.
pub const SERVICE_STACK_TOP: u64 = 0x02a0_0000;
/// Zeroed memory of a service's own: Audio's recording, Display's consent snapshot, a heap.
pub const PRIVATE: u64 = 0x0280_0000;
/// The Open Runtime's and the process manager's. With 16 pages it overflowed by 880 bytes while
/// unpacking an app (open::process::inflate) once main's sockets and data changes met the
/// open/close motion's frames, and 32 app slots enlarge the Runtime built in boot() before
/// Box::new. Nothing else is mapped below it.
pub const OPEN_STACK_TOP: u64 = 0x02c0_0000;
pub const OPEN_STACK_PAGES: u64 = 32;

/// Services whose stack is kept out of their image, so their package may fill SERVICE_WINDOW.
/// Everyone else has the 0x3e000 bytes below the stack at 0x13e000 (Runtime 0x38000, under its
/// larger one).
pub const fn own_stack(id: usize) -> bool {
    matches!(id, TOUCH..=POWER | USB_DIAG..=BT | CAMERA..=GPU)
}
pub const fn stack_top(id: usize) -> u64 {
    match id {
        STORAGE => STORAGE_STACK_TOP,
        RADIO => RADIO_STACK_TOP,
        OPEN_RT | PROCMGR => OPEN_STACK_TOP,
        _ if own_stack(id) => SERVICE_STACK_TOP,
        _ => STACK_TOP,
    }
}

// ---- The pages between Runtime, its workers and the supervisor ----
/// A lane's page is at LANE_BASE + (lane - Touch) pages in Runtime, its worker and here.
pub const LANE_BASE: u64 = 0x0740_0000;
/// Word 1020 of a lane's page: since when its worker is busy. In Touch's page also Runtime's
/// heartbeat, the app in front and since when that owes an answer.
pub const LANE_BUSY_SINCE: usize = 1020;
pub const RUNTIME_ALIVE: usize = 1021;
pub const FOCUS: usize = 1022;
pub const FOCUS_SINCE: usize = 1023;

// ---- Storage ----
/// A page Storage writes STORAGE_SERVING into when it reaches its request loop
/// (services/storage/storage.rs READY_PAGE), and where it is here.
pub const STORAGE_READY: u64 = 0x0d34_0000;
pub const STORAGE_READY_VA: u64 = 0x0748_0000;
pub const STORAGE_SERVING: u32 = 0x5652_4553; // "SERV"
/// The window that open apps' files go through, here Storage's side, and the page that says
/// whose turn it is.
pub const STORAGE_WINDOW: u64 = 0x0d30_0000;
pub const STORAGE_TURN: u64 = 0x0d31_0000;
/// The passcode page it shares with Display.
pub const STORAGE_LOCK: u64 = 0x0d32_0000;
/// Where it writes the sealing key of the Bluetooth bond store.
pub const STORAGE_BT_KEY: u64 = 0x0d33_0000;
/// The fingerprint service's window.
pub const STORAGE_FP_WINDOW: u64 = 0x0d35_0000;

// ---- Runtime, Audio, Power ----
pub const RUNTIME_AUDIO_SLOT: u64 = 2;
pub const AUDIO_POWER_SLOT: u64 = 6;
pub const CAMERA_POWER_SLOT: u64 = 6;
/// Audio's state, which Runtime reads instead of calling Audio, which answers only between
/// hardware polls (services/audio/process.rs, Audio::snapshot).
pub const AUDIO_STATE: u64 = 0x0932_0000;
pub const RUNTIME_AUDIO_STATE: u64 = 0x0750_0000;
/// Raw sound of open apps: a header page, a 16-page ring and an 8-page ring of the microphone's.
pub const AUDIO_PCM: u64 = 0x0930_0000;
pub const OPEN_PCM: u64 = 0x0910_0000;
pub const PCM_PAGES: u64 = 25;
/// Camera's shared page: its requests and its state (services/camera/process.rs).
pub const CAMERA_STATE: u64 = 0x0932_0000;
pub const OPEN_CAMERA_STATE: u64 = 0x0912_0000;

// ---- The Open Runtime ----
/// Its priority while it waits for events; it starts at the 100 every process runs at. The
/// services that work only while it waits for their answer run at it too.
pub const PRIORITY: u32 = 100;
pub const EVENT_PRIORITY: u32 = 150;
/// Runtime knows it as client 9, an identity no app of the catalog uses.
pub const OPEN_RUNTIME_BADGE: u64 = 9;
/// Its CSpace, 2^14 slots (runtime/open/pages.rs RUNTIME_CNODE_BITS): no page of the pool is in it.
pub const OPEN_BITS: u32 = 14;
pub const OPEN_SLOT_RUNTIME: u64 = 2;
pub const OPEN_SLOT_CNODE: u64 = 3;
pub const OPEN_SLOT_PD: u64 = 4;
pub const OPEN_SLOT_KERNEL: u64 = 6;
pub const OPEN_SLOT_AUTHORITY: u64 = 7;
/// The endpoint its app threads fault to.
pub const OPEN_SLOT_FAULT_EP: u64 = 8;
pub const OPEN_SLOT_SENTINEL: u64 = 9;
pub const OPEN_SLOT_TIMER: u64 = 10;
pub const OPEN_SLOT_WAKE: u64 = 11;
/// Display's endpoint (system/compositor/server.rs), badged OPEN_RT.
pub const OPEN_SLOT_DISPLAY: u64 = 14;
pub const OPEN_SLOT_NET: u64 = 17;
pub const OPEN_SLOT_PROCMGR: u64 = 18;
pub const OPEN_SLOT_BT: u64 = 19;
pub const OPEN_SLOT_FILES: u64 = 27;
pub const OPEN_SLOT_GPU: u64 = 28;
/// The badges on its wake notification: its timer, Touch, the emulator's shared memory, the GPU.
pub const OPEN_TIMER_BADGE: u64 = 1 << 27;
pub const OPEN_TOUCH_BADGE: u64 = 1 << 26;
pub const OPEN_SHM_BADGE: u64 = 1 << 25;
pub const OPEN_GPU_BADGE: u64 = 1 << 24;
/// Its own kernel objects, 1 MiB: endpoints and threads (the apps' are the process manager's).
pub const OPEN_OWN_KERNEL_BITS: u32 = 20;
/// The apps' kernel memory, 64 MiB. The process manager carves as many app slices from it as it
/// is given (runtime/open/mod.rs MAX_APPS at most): twelve of 4 MiB on the Moto G Pure (an app's
/// page tables for up to about 2 GiB, system/procmgr/process.rs APP_KERNEL_BITS) after its own
/// tables for the 2 GiB pool. The Moto G Play has more, in separate pieces.
pub const OPEN_KERNEL_BITS: u32 = 26;
/// The Open Runtime's two screen surfaces (system/compositor/README.md, runtime/open/flip.rs): it
/// draws a frame into one and hands it over, and Display, which maps both read-only, copies its
/// rows into scanout or shows it as the display engine's hardware layer; the next frame goes into
/// the other. Display alone maps scanout. Device memory that nothing else maps and that is not
/// cleared: the Open Runtime clears its first frame before it shows anything.
pub const OPEN_SURFACE_VA: u64 = 0x0800_0000;
pub const DISPLAY_SURFACE_VA: u64 = 0x0a20_0000;
pub const SURFACE_STEP: u64 = 0x0080_0000;
/// A frame and the words behind it.
pub const FRAME_BYTES: u64 = 720 * 1600 * 4 + PAGE;
/// Its view of Storage's window when no file bridge runs.
pub const OPEN_STORAGE_WINDOW: u64 = 0x0913_0000;

// ---- The Sentinel ----
pub const SENTINEL_HEAP_BYTES: u64 = 0x1_0000;
pub const SENTINEL_WINDOW_PAGES: u64 = 2;
pub const SENTINEL_REQUEST: u64 = 0x0930_0000;
pub const SENTINEL_REPLY: u64 = 0x0931_0000;
pub const SENTINEL_ROOT_KEY: u64 = 0x0932_0000;
pub const OPEN_SENTINEL_REQUEST: u64 = 0x0914_0000;
pub const OPEN_SENTINEL_REPLY: u64 = 0x0914_8000;

// ---- The process manager ----
pub const PM_SLOT_CNODE: u64 = 3;
pub const PM_SLOT_PD: u64 = 4;
pub const PM_SLOT_ASID: u64 = 5;
pub const PM_SLOT_KERNEL: u64 = 6;
pub const PM_SLOT_AUTHORITY: u64 = 7;
pub const PM_SLOT_FAULT_EP: u64 = 8;
pub const PM_SLOT_RT_CNODE: u64 = 9;
pub const PM_SLOT_RT_PD: u64 = 10;
pub const PM_SLOT_FILES_PD: u64 = 11;
/// The Moto G Play's: memory for its own tables, and the apps' kernel memory beyond the first
/// 64 MiB (32, 16 and 16). 15 is FAULT_SLOT, so the last is at 24.
pub const PM_SLOT_TABLES: u64 = 12;
pub const PM_SLOT_KERNEL2: u64 = 13;
pub const PM_SLOT_KERNEL3: u64 = 14;
pub const PM_SLOT_KERNEL4: u64 = 24;
const _: () = assert!(
    PM_SLOT_TABLES != FAULT_SLOT && PM_SLOT_KERNEL2 != FAULT_SLOT && PM_SLOT_KERNEL3 != FAULT_SLOT && PM_SLOT_KERNEL4 != FAULT_SLOT
);
pub const PM_WINDOW: u64 = 0x0930_0000;
pub const PM_STATUS: u64 = 0x0931_0000;
pub const PM_WINDOW_PAGES: u64 = 16;
pub const OPEN_PM_WINDOW: u64 = 0x0918_0000;
pub const OPEN_PM_STATUS: u64 = 0x0917_0000;
/// Its status page, read here too: a panic there leaves its stack's return addresses at word
/// PM_PANIC (system/procmgr/proto.rs ST_PANIC, PANIC_MAGIC), kept as the last fault.
pub const PM_PANIC: usize = 9;
pub const PM_PANIC_MAGIC: u32 = 0x434e_4150;

// ---- The network bridge, Bluetooth, the file bridge ----
/// 1 MiB of private heap each for the first two (the resolver's whole table and one request; the
/// Bluetooth host, whose last 64 KiB are its stack).
pub const HEAP_BYTES: u64 = 0x10_0000;
pub const BT_HEAP_BYTES: u64 = 0xf_0000;
pub const WINDOW: u64 = 0x0930_0000;
pub const WINDOW_PAGES: u64 = 16;
pub const OPEN_NET_WINDOW: u64 = 0x0919_0000;
pub const OPEN_BT_WINDOW: u64 = 0x091a_0000;
pub const OPEN_FILES_WINDOW: u64 = 0x091b_0000;
/// The open apps' socket region (runtime/open/net.rs), with the Bluetooth pages in its middle.
pub const NET_PAGES: u64 = 0x0940_0000;
pub const NET_BT: u64 = 0x0944_0000;
pub const NET_BT_END: u64 = 0x0944_3000;
/// The two HCI pages.
pub const BT_HCI: u64 = 0x0944_0000;
pub const BT_HCI_END: u64 = 0x0944_2000;
pub const BT_SLOT_DISPLAY: u64 = 2;
pub const BT_SLOT_TCB: u64 = 12;
pub const BT_SEAL_KEY: u64 = 0x0932_0000;
pub const FILES_SLOT_RUNTIME: u64 = 2;
pub const FILES_SLOT_TCB: u64 = 12;
pub const FILES_RUNTIME_BADGE: u64 = 3;
pub const FILES_STORAGE_WINDOW: u64 = 0x0931_0000;
pub const FILES_TURN: u64 = 0x0932_0000;

// ---- The fingerprint service ----
pub const FP_SLOT_STORAGE: u64 = 5;
pub const FP_CMD_VA: u64 = 0x0930_0000;
pub const FP_STORAGE_VA: u64 = 0x0931_0000;
pub const FP_STATE_VA: u64 = 0x0932_0000;
pub const OPEN_FP_STATE_VA: u64 = 0x0912_1000;
pub const OPEN_FP_CMD_VA: u64 = 0x091c_0000;
pub const DISPLAY_FP_STATE_VA: u64 = 0x0981_3000;

// ---- The GPU service ----
pub const GPU_SLOT_IRQ: u64 = 2;
pub const GPU_SLOT_NOTE: u64 = 3;
pub const GPU_SLOT_OPEN_WAKE: u64 = 4;
pub const GPU_TIMER_BADGE: u64 = 1 << 25;
pub const GPU_IRQ_BADGE: u64 = 1 << 24;
pub const OPEN_GPU_WINDOW: u64 = 0x091d_0000;

// ---- Display ----
/// Beside its endpoint (services/display/process.rs). Its thread has a notification bound to it:
/// the timekeeper's deadlines and Touch's signal end its receive, so the trusted UI's idle lock,
/// passcode check and touches under an overlay do not wait for the Open Runtime.
pub const DISPLAY_SLOT_TOUCH: u64 = 4;
pub const DISPLAY_SLOT_STORAGE: u64 = 5;
pub const DISPLAY_SLOT_OPEN_WAKE: u64 = 7;
pub const DISPLAY_SLOT_FRAME_IRQ: u64 = 8;
pub const DISPLAY_SLOT_GPU: u64 = 9;
pub const DISPLAY_FRAME_BADGE: u64 = 1 << 25;
pub const DISPLAY_TOUCH_BADGE: u64 = 1 << 26;
pub const DISPLAY_LOCK: u64 = 0x0981_0000;
/// Its consent snapshot: private, zeroed, and never mapped into the Open Runtime
/// (runtime/protocol.rs SNAPSHOT_BYTES).
pub const SNAPSHOT_BYTES: u64 = (720 / 2) * (1600 / 2) * 3;

// ---- Touch ----
/// Its ring of touches: in Touch, in Display, and here at `Board::TOUCH_RING_VA`.
pub const TOUCH_RING: u64 = 0x0900_7000;
pub const DISPLAY_TOUCH_RING: u64 = 0x0980_7000;
pub const TOUCH_SLOT_IRQ: u64 = 9;
pub const TOUCH_SLOT_OPEN: u64 = 10;
pub const TOUCH_SLOT_TCB: u64 = 11;
pub const TOUCH_SLOT_SHM_WAKE: u64 = 12;
pub const TOUCH_IRQ_BADGE: u64 = 1 << 20;
pub const TOUCH_READY: u32 = 0x3151_5249; // "IRQ1"

// ---- Camera's frame memory ----
/// 4 MiB in Camera and, read-only, at the same address in the Open Runtime.
pub const CAMERA_FRAMES: u64 = 0x0b00_0000;
pub const CAMERA_FRAME_BYTES: u64 = 0x40_0000;
/// As 2 MiB frames, which the Moto G Pure's Camera holds from slot 8 (targets/moto-g-pure/camera.rs FRAME_BITS).
pub const CAMERA_FRAME_BITS: u32 = 21;
pub const CAMERA_FRAME_SLOT: u64 = 8;

/// Who maps the socket pages: the network bridge when it runs, otherwise the Open Runtime.
pub const fn net_page(va: u64) -> bool {
    va >= NET_PAGES && va < NET_PAGES + Board::NET_EXTENT && !(va >= NET_BT && va < NET_BT_END)
}
/// Who maps the HCI pages: the Bluetooth service, or nobody.
pub const fn bt_page(va: u64) -> bool {
    va >= BT_HCI && va < BT_HCI_END
}
