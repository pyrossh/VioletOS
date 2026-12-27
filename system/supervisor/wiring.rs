//! How the system is put together: every component's process, what each may call and which
//! memory each sees, in the order the kernel's untyped memory asks for (device memory of an
//! untyped is given out in ascending order). And how it is taken apart again, after a fault or
//! for a new catalog. What only one board has is in its `board` module.

use crate::layout::*;
use crate::memory::{check, own, stop, Words, PAGE, SHARED};
use crate::package::{self, Package};
use crate::process::Process;
use crate::sel4::{self, first, Cap, ALL_RIGHTS, CACHEABLE, EXECUTE_NEVER, READ};
use crate::{board::Board, hooks::Hooks, storage, timekeeper, Supervisor};

/// How far Open Runtime setup got, and the root CNode's use, for the boot harness.
#[no_mangle]
#[allow(non_upper_case_globals)]
pub static mut open_setup: [u32; 4] = [0; 4];
pub fn progress(step: u32) {
    unsafe { core::ptr::addr_of_mut!(open_setup[0]).write_volatile(step) };
}

impl Supervisor {
    pub fn has(&self, id: usize) -> bool {
        self.processes[id].package.is_some()
    }
    /// The space of a component that has a process.
    pub fn space(&self, id: usize) -> Option<Cap> {
        Some(self.processes[id].space).filter(|space| *space != 0)
    }
    /// A page of the board's memory `pa` in a process (0: here), uncached and writable.
    #[allow(dead_code)]
    pub fn device(&mut self, id: usize, pa: u64, va: u64, bits: u32) -> crate::memory::Window {
        self.device_rights(id, pa, va, bits, ALL_RIGHTS)
    }
    /// The same with chosen rights.
    #[allow(dead_code)]
    pub fn device_rights(&mut self, id: usize, pa: u64, va: u64, bits: u32, rights: u32) -> crate::memory::Window {
        let space = if id == 0 { first::VSPACE } else { self.processes[id].space };
        self.memory.map_device(space, pa, va, bits, rights, 0)
    }
    /// A new zeroed page that `with` processes see at the addresses given, with these rights.
    /// Those that are not there are left out; the page is made all the same.
    pub fn share(&mut self, with: &[(usize, u64, u32)]) -> Cap {
        let frame = self.memory.page();
        self.map_frame(frame, with);
        frame
    }
    pub fn map_frame(&mut self, frame: Cap, with: &[(usize, u64, u32)]) {
        for &(id, va, rights) in with {
            if let Some(space) = if id == 0 { Some(first::VSPACE) } else { self.space(id) } {
                self.memory.map_shared(frame, space, va, rights);
            }
        }
    }
    /// `pages` of them, one after the other.
    pub fn share_window(&mut self, pages: u64, with: &[(usize, u64, u32)]) {
        for i in 0..pages {
            let frame = self.memory.page();
            for &(id, va, rights) in with {
                self.map_frame(frame, &[(id, va + i * PAGE, rights)]);
            }
        }
    }
    /// A notification's copy with a badge.
    pub fn badged(&mut self, notification: Cap, badge: u64) -> Cap {
        let to = self.memory.slot();
        self.memory.mint_into(to, notification, badge);
        to
    }

    fn build_group(&mut self) {
        self.processes = [Process::NONE; TOTAL];
        self.memory.reset();
        self.scratch = self.memory.slot();
        Board::begin(self);
        let (catalog, bytes) = package::factory();
        check(!self.parse(catalog, bytes, true) as i32);
    }
    /// Take the packages of a catalog, if the phone can start from it.
    pub fn parse(&mut self, archive: *const u8, limit: u32, factory: bool) -> bool {
        let Some((found, floors)) = package::parse(archive, limit, factory) else { return false };
        self.floors = floors;
        for id in 1..TOTAL {
            // Older installed catalogs inherit Diagnostics from the factory catalog.
            if in_catalog(id) && (id != USB_DIAG || found[id].is_some()) {
                self.processes[id].package = found[id];
            }
        }
        true
    }
    /// Take the staged catalog, or the previous one if that does not start or was refused, and
    /// over both the one Storage keeps, if it has one. Otherwise the packages in the image.
    /// `source` says which: 1, 2, 3 or 0.
    #[allow(dead_code)]
    pub fn choose_catalog(&mut self, staged: *const u8, previous: *const u8) {
        if self.generation == 0 || self.source == 3 {
            self.source = (unsafe { Words(staged.cast_mut().cast()).get(0) } != 0) as u32;
        }
        if self.source == 1 && !self.parse(staged, Board::CATALOG_LIMIT, false) {
            self.source = 2;
        }
        if self.source == 2 && !self.parse(previous, Board::CATALOG_LIMIT, false) {
            self.source = 0;
        }
        storage::set_bank(unsafe { package::volume_load(self.local_catalog) });
        if storage::bank() != 0 && self.parse(self.local_catalog, Board::CATALOG_LIMIT, false) {
            self.source = 3;
        }
    }
    pub fn running_packages(&self) -> package::Packages {
        package::running(|id| self.processes[id].package)
    }

    /// Make a service that only the Open Runtime calls and that runs while that waits for its
    /// answer, so at its priority: an app thread (120) must not hold it up. They share a window.
    fn service(&mut self, id: usize, slot: u64, rises: Option<u64>, grants: &[(u64, usize, u64)], window: Option<(u64, u64)>) {
        self.prepare(id);
        let endpoint = self.memory.create(sel4::OBJECT_ENDPOINT);
        self.processes[id].endpoint = endpoint;
        let p = self.processes[id];
        p.serve(1, endpoint);
        for &(slot, server, badge) in grants {
            p.grant(slot, self.processes[server].endpoint, badge);
        }
        p.priority(EVENT_PRIORITY);
        if let Some(slot) = rises {
            p.own_thread(slot, EVENT_PRIORITY);
        }
        Board::service(self, id);
        if self.processes[OPEN_RT].exists() {
            self.processes[OPEN_RT].grant(slot, endpoint, OPEN_RUNTIME_BADGE);
            if let Some((va, open_va)) = window {
                self.share_window(WINDOW_PAGES, &[(id, va, ALL_RIGHTS), (OPEN_RT, open_va, ALL_RIGHTS)]);
            }
        }
    }

    pub fn wire(&mut self) {
        self.build_group();
        Board::catalogs(self);
        // The install floors of the catalog that starts now: its packages and, for an installed
        // catalog, its floor record. They replace the last catalog's, and become permanent
        // (until power-off) once this one has run healthy.
        package::begin(&self.running_packages(), self.floors, self.source != 0);
        self.report(3, self.source);
        crate::memory::barrier();
        self.generation += 1;
        self.report(2, self.generation);
        self.processes[PACKAGES].package = Some(package::manager());
        self.life = self.memory.create(sel4::OBJECT_ENDPOINT);
        for id in 1..COUNT {
            if !self.has(id) {
                continue;
            }
            self.prepare(id);
            if (RUNTIME..=PACKAGES).contains(&id) {
                self.processes[id].endpoint = self.memory.create(sel4::OBJECT_ENDPOINT);
                self.processes[id].serve(if id == STORAGE { 2 } else { 1 }, self.processes[id].endpoint);
            }
        }
        // Before Audio, which shares its PCM ring with the Open Runtime.
        self.prepare(OPEN_RT);
        // Its apps' memory (open_runtime gives it the pool).
        self.prepare(PROCMGR);
        let open = self.has(OPEN_RT);
        if self.has(SENTINEL) {
            // The Sentinel calls nobody.
            self.service(SENTINEL, OPEN_SLOT_SENTINEL, None, &[], None);
            if self.processes[OPEN_RT].exists() {
                for i in 0..SENTINEL_WINDOW_PAGES {
                    self.share(&[(OPEN_RT, OPEN_SENTINEL_REQUEST + i * PAGE, ALL_RIGHTS), (SENTINEL, SENTINEL_REQUEST + i * PAGE, READ)]);
                    self.share(&[(SENTINEL, SENTINEL_REPLY + i * PAGE, ALL_RIGHTS), (OPEN_RT, OPEN_SENTINEL_REPLY + i * PAGE, READ)]);
                }
            }
        }
        if self.has(NET) && open {
            // The bridge calls nobody.
            self.service(NET, OPEN_SLOT_NET, None, &[], Some((WINDOW, OPEN_NET_WINDOW)));
        }
        if self.has(BT) && open {
            // It calls only Display (the pairing prompt). It has its own thread: it gathers its
            // random seed's timer jitter at the services' priority (100), where a yield lets USB
            // Diagnostics and this supervisor run (and Storage and Radio with fewer than four
            // cores, cores.rs), never at 150, where it would hold them all off core 0
            // (services/bluetooth/seed.rs).
            let display = (BT_SLOT_DISPLAY, DISPLAY, BT as u64);
            self.service(BT, OPEN_SLOT_BT, Some(BT_SLOT_TCB), &[display], Some((WINDOW, OPEN_BT_WINDOW)));
        }
        if self.processes[STORAGE].exists() {
            self.share(&[(STORAGE, STORAGE_READY, ALL_RIGHTS), (0, STORAGE_READY_VA, READ)]);
            storage::connect(self.processes[STORAGE].endpoint, true);
            // The Bluetooth service's sealing key for its bond store, which travels through the
            // Open Runtime and the file bridge: Storage derives it from the device root key once
            // /data is open and writes it here (storage.rs publish_bluetooth_key); the service
            // only reads it. Never the Open Runtime's.
            self.share(&[(STORAGE, STORAGE_BT_KEY, ALL_RIGHTS), (BT, BT_SEAL_KEY, READ)]);
        }
        if self.has(FILES) && open {
            // It calls only Runtime (Storage's lane). It has its own thread: while it waits for
            // Storage's lane it steps below Storage and Runtime's lanes (100), which run the
            // request, and comes back up (services/files/process.rs).
            let storage_lane = (FILES_SLOT_RUNTIME, RUNTIME, FILES_RUNTIME_BADGE);
            self.service(FILES, OPEN_SLOT_FILES, Some(FILES_SLOT_TCB), &[storage_lane], Some((WINDOW, OPEN_FILES_WINDOW)));
        }
        if self.has(GPU) && open {
            self.service(GPU, OPEN_SLOT_GPU, None, &[], Some((WINDOW, OPEN_GPU_WINDOW)));
            if self.processes[DISPLAY].exists() {
                self.processes[DISPLAY].grant(DISPLAY_SLOT_GPU, self.processes[GPU].endpoint, DISPLAY as u64);
            }
        }
        if self.has(AUDIO) {
            // Only Runtime calls Audio. On the handset Audio reaches the PMIC through Power.
            self.prepare(AUDIO);
            self.processes[AUDIO].endpoint = self.memory.create(sel4::OBJECT_ENDPOINT);
            let audio = self.processes[AUDIO];
            audio.serve(1, audio.endpoint);
            self.processes[RUNTIME].grant(RUNTIME_AUDIO_SLOT, audio.endpoint, RUNTIME as u64);
            if self.has(POWER) {
                audio.grant(AUDIO_POWER_SLOT, self.processes[POWER].endpoint, AUDIO as u64);
            }
            self.share_window(PCM_PAGES, &[(AUDIO, AUDIO_PCM, ALL_RIGHTS), (OPEN_RT, OPEN_PCM, ALL_RIGHTS)]);
            self.share(&[(AUDIO, AUDIO_STATE, ALL_RIGHTS), (RUNTIME, RUNTIME_AUDIO_STATE, READ)]);
        }
        if self.has(CAMERA) {
            // Only the Open Runtime talks to Camera, through one shared page. The frames follow,
            // once the board's frame memory is known (camera_frames).
            self.prepare(CAMERA);
            if self.has(POWER) {
                self.processes[CAMERA].grant(CAMERA_POWER_SLOT, self.processes[POWER].endpoint, CAMERA as u64);
            }
            self.share(&[(CAMERA, CAMERA_STATE, ALL_RIGHTS), (OPEN_RT, OPEN_CAMERA_STATE, ALL_RIGHTS)]);
        }
        if self.has(FINGERPRINT) {
            self.prepare(FINGERPRINT);
            let command = self.share(&[(FINGERPRINT, FP_CMD_VA, ALL_RIGHTS), (OPEN_RT, OPEN_FP_CMD_VA, ALL_RIGHTS)]);
            let state = self.share(&[(FINGERPRINT, FP_STATE_VA, ALL_RIGHTS), (OPEN_RT, OPEN_FP_STATE_VA, READ), (DISPLAY, DISPLAY_FP_STATE_VA, READ)]);
            Board::fingerprint(self, state, command);
            if self.processes[STORAGE].exists() {
                self.processes[FINGERPRINT].grant(FP_SLOT_STORAGE, self.processes[STORAGE].endpoint, FINGERPRINT as u64);
                self.share_window(16, &[(STORAGE, STORAGE_FP_WINDOW, ALL_RIGHTS), (FINGERPRINT, FP_STORAGE_VA, ALL_RIGHTS)]);
            }
        }
        self.display();
        for id in 1..COUNT {
            if (id == LAUNCHER || is_app(id)) && self.has(id) {
                self.processes[id].grant(1, self.processes[RUNTIME].endpoint, id as u64);
            }
        }
        self.processes[PACKAGES].grant(7, self.life, PACKAGES as u64);
        self.processes[RUNTIME].grant(7, self.life, RUNTIME as u64);
        Board::devices(self);
        self.workers();
        Board::workers_made(self);
        self.surface(LAUNCHER);
        self.surface(WATCH);
        for id in WIFI..COUNT {
            if self.has(id) {
                self.surface(id);
            }
        }
        self.timekeeper_start();
        self.open_runtime();
        self.camera_frames();
        // Scanout is Display's alone (system/compositor/README.md), mapped cached: it copies the
        // clients' rows there and cleans them to memory itself.
        Board::scanout(self);
        self.timekeeper_attach_all();
        Board::wired(self);
    }

    /// Display is the compositor and the trusted UI (system/compositor): it samples Touch itself
    /// (it routes every touch before the Open Runtime sees one), checks the passcode with
    /// Storage's key block through a page only the two share, and cleans its cached scanout. It
    /// runs when called, on its own timer and on Touch's signal (the notification bound to its
    /// thread), at the Open Runtime's priority, so a present or a touch is not held behind the
    /// services that poll at 100.
    fn display(&mut self) {
        let display = self.processes[DISPLAY];
        if !display.exists() {
            return;
        }
        display.grant(DISPLAY_SLOT_TOUCH, self.processes[TOUCH].endpoint, DISPLAY as u64);
        if self.has(STORAGE) {
            display.grant(DISPLAY_SLOT_STORAGE, self.processes[STORAGE].endpoint, DISPLAY as u64);
            self.share(&[(STORAGE, STORAGE_LOCK, ALL_RIGHTS), (DISPLAY, DISPLAY_LOCK, ALL_RIGHTS)]);
        }
        display.priority(EVENT_PRIORITY);
        let note = self.memory.create(sel4::OBJECT_NOTIFICATION);
        if unsafe { sel4::tcb_bind_notification(display.thread, note) } == 0 {
            self.display_note = note;
        }
        // A Touch that has no interrupt only answers Display's samples: at the same priority, a
        // sample is not held behind the polling services. (The Moto G Pure's raises itself once
        // its firmware is loaded.)
        if Board::TOUCH_STARTS_URGENT {
            self.processes[TOUCH].priority(EVENT_PRIORITY);
        }
    }

    /// Runtime's workers: each asks one service, so a slow one holds up only its own lane.
    fn workers(&mut self) {
        const SLOTS: [u64; 6] = [2, 4, 3, 5, 6, 8];
        for lane in TOUCH..=PACKAGES {
            let index = lane - TOUCH;
            let (id, va) = (FIRST_WORKER + index, LANE_BASE + index as u64 * PAGE);
            if !self.has(lane) {
                continue;
            }
            self.processes[id].package = self.processes[RUNTIME].package;
            self.prepare(id);
            self.share(&[(0, va, ALL_RIGHTS), (id, va, ALL_RIGHTS), (RUNTIME, va, ALL_RIGHTS)]);
            let worker = self.processes[id];
            if lane == RADIO && self.has(POWER) {
                worker.grant(6, self.processes[POWER].endpoint, RADIO as u64);
            }
            if lane == POWER {
                worker.grant(4, self.processes[DISPLAY].endpoint, RUNTIME as u64);
            }
            // The finger on a built-in screen comes from Display, the only one Touch answers: a
            // passcode typed on its pad never reaches Runtime or a worker
            // (system/compositor/server.rs `finger`).
            worker.grant(SLOTS[index], self.processes[if lane == TOUCH { DISPLAY } else { lane }].endpoint, RUNTIME as u64);
            let wake = self.memory.create(sel4::OBJECT_NOTIFICATION);
            worker.serve(14, wake);
            self.processes[RUNTIME].grant(9 + index as u64, wake, 0);
        }
    }
    /// A built-in app's picture, which Display shows.
    fn surface(&mut self, id: usize) {
        const VA: u64 = 0x0600_0000;
        for off in (0..240 * 400 * 4).step_by(PAGE as usize) {
            let frame = self.memory.page();
            let display = self.processes[DISPLAY].space;
            self.memory.map(frame, display, VA + (id as u64 - 1) * 0x10_0000 + off, READ, SHARED);
            self.map_frame(frame, &[(id, VA + off, ALL_RIGHTS)]);
        }
    }

    // ---- The Open Runtime ----

    pub fn give_open(&self, slot: u64, cap: Cap) {
        self.processes[OPEN_RT].give(slot, cap, ALL_RIGHTS);
    }
    pub fn give_pm(&self, slot: u64, cap: Cap) {
        self.processes[PROCMGR].give(slot, cap, ALL_RIGHTS);
    }
    /// Whether the file bridge runs. It maps Storage's window then; otherwise the Open Runtime does.
    pub fn files_run(&self) -> bool {
        self.processes[FILES].exists()
    }
    /// Who maps the socket pages: the network bridge when it runs, otherwise the Open Runtime.
    pub fn net_process(&self) -> usize {
        if self.processes[NET].exists() { NET } else { OPEN_RT }
    }

    /// The process manager's capabilities and the pages it shares with the Open Runtime (the
    /// pool and the apps' kernel memory follow in open_runtime).
    fn procmgr(&mut self) {
        let (open, pm) = (self.processes[OPEN_RT], self.processes[PROCMGR]);
        self.give_pm(PM_SLOT_CNODE, pm.caps);
        self.give_pm(PM_SLOT_PD, pm.space);
        self.give_pm(PM_SLOT_ASID, first::ASID_POOL);
        // Its thread may give app threads the priority every process runs at.
        pm.own_thread(PM_SLOT_AUTHORITY, EVENT_PRIORITY);
        // It runs while the Open Runtime waits for its answer: at the runtime's priority.
        pm.priority(EVENT_PRIORITY);
        // The endpoint app threads fault to: the Open Runtime receives on it, while the process
        // manager only mints badged copies that may fault and be answered into each app's CNode.
        // Neither gets Grant (no capability crosses this boundary), and the process manager
        // cannot receive.
        let faults = self.memory.create(sel4::OBJECT_ENDPOINT);
        open.give(OPEN_SLOT_FAULT_EP, faults, sel4::GRANT_REPLY | READ | sel4::WRITE);
        pm.give(PM_SLOT_FAULT_EP, faults, sel4::GRANT_REPLY | sel4::WRITE);
        self.give_pm(PM_SLOT_RT_CNODE, open.caps);
        self.give_pm(PM_SLOT_RT_PD, open.space);
        // The file bridge's heap is the process manager's to map (pages.rs FILES_HEAP_PAGES).
        if self.files_run() {
            self.give_pm(PM_SLOT_FILES_PD, self.processes[FILES].space);
        }
        let endpoint = self.memory.create(sel4::OBJECT_ENDPOINT);
        self.processes[PROCMGR].endpoint = endpoint;
        pm.serve(1, endpoint);
        open.grant(OPEN_SLOT_PROCMGR, endpoint, OPEN_RUNTIME_BADGE);
        self.share_window(PM_WINDOW_PAGES, &[(PROCMGR, PM_WINDOW, ALL_RIGHTS), (OPEN_RT, OPEN_PM_WINDOW, ALL_RIGHTS)]);
        let status = self.share(&[(PROCMGR, PM_STATUS, ALL_RIGHTS), (OPEN_RT, OPEN_PM_STATUS, READ)]);
        if let Some(va) = Board::PM_STATUS_VIEW {
            self.map_frame(status, &[(0, va, READ)]);
            self.pm_status = true;
        }
    }

    /// The Open Runtime builds app processes itself: it gets its own CSpace and VSpace, the
    /// process manager's service and, where the board has it, the read-only /apps image.
    fn open_runtime(&mut self) {
        progress(1);
        unsafe {
            open_setup[2] = self.memory.next() as u32;
            open_setup[3] = self.memory.info().empty.end as u32;
        }
        if !self.has(OPEN_RT) {
            return;
        }
        progress(2);
        let open = self.processes[OPEN_RT];
        if open.cap_bits != OPEN_BITS {
            return;
        }
        self.give_open(OPEN_SLOT_CNODE, open.caps);
        self.give_open(OPEN_SLOT_PD, open.space);
        if !self.processes[PROCMGR].exists() || self.processes[PROCMGR].cap_bits != Board::PROCMGR_BITS {
            return;
        }
        self.procmgr();
        // Its own thread, allowed to give app threads the priority every process runs at and to
        // raise itself above it while it waits for events.
        open.own_thread(OPEN_SLOT_AUTHORITY, EVENT_PRIORITY);
        // Its alarm clock: the timekeeper signals a notification bound to its thread. It blocks
        // between app calls and deadlines instead of polling, and checks at start that they come
        // (docs/8ms-frame-pipeline-rfc.md).
        let wake = self.memory.create(sel4::OBJECT_NOTIFICATION);
        let badged = self.badged(wake, OPEN_TIMER_BADGE);
        self.timekeeper_open(wake, badged);
        let told = Board::open_wake(self, wake);
        if self.has(TOUCH) && !cfg!(test_isolation) {
            self.touch(wake, told);
        }
        Board::kernel_memory(self);
        if let Some(own_kernel) = self.memory.spare(sel4::OBJECT_UNTYPED, OPEN_OWN_KERNEL_BITS, true) {
            self.give_open(OPEN_SLOT_KERNEL, own_kernel);
        }
        Board::open_memory(self);
        // Installed apps (runtime/open/appstore.rs) and /data (Storage's filesystem server): the
        // window through which Storage reads and writes, and whose turn it is with it and what is
        // asked (services/storage/turn.rs): a page of Storage and the file bridge, and of nobody
        // between them.
        if self.processes[STORAGE].exists() {
            let other = if self.files_run() { (FILES, FILES_STORAGE_WINDOW, ALL_RIGHTS) } else { (OPEN_RT, OPEN_STORAGE_WINDOW, ALL_RIGHTS) };
            self.share_window(16, &[(STORAGE, STORAGE_WINDOW, ALL_RIGHTS), other]);
            self.share(&[(STORAGE, STORAGE_TURN, ALL_RIGHTS), (FILES, FILES_TURN, ALL_RIGHTS)]);
        }
        open.grant(OPEN_SLOT_RUNTIME, self.processes[RUNTIME].endpoint, OPEN_RUNTIME_BADGE);
        open.grant(OPEN_SLOT_DISPLAY, self.processes[DISPLAY].endpoint, OPEN_RT as u64);
        progress(9);
        unsafe { open_setup[1] = self.memory.next() as u32 };
        Board::open_done(self);
    }
    /// Kernel memory for the apps, which the process manager carves up: all of it, else half.
    /// `shared`: also out of the RAM the supervisor keeps allocating from (frames, restarts).
    pub fn apps_kernel_memory(&mut self, shared: bool) {
        let m = &mut self.memory;
        let memory = m.spare(sel4::OBJECT_UNTYPED, OPEN_KERNEL_BITS, shared).or_else(|| m.spare(sel4::OBJECT_UNTYPED, OPEN_KERNEL_BITS - 1, true));
        if let Some(memory) = memory {
            self.give_pm(PM_SLOT_KERNEL, memory);
        }
    }

    /// Touch interrupts (services/touch/events.rs): the controller's interrupt line reaches
    /// Touch's bound notification. Touch reads each report (or the emulator's doorbell) as it
    /// arrives and signals Display's notification. While nothing covers the Open Runtime's rows
    /// Display passes the signal on to the Open Runtime's, which asks Display for its touches;
    /// while the lock screen, the pad or a prompt is up it reads them itself and the Open Runtime
    /// is not woken. (Without Display's notification Touch signals the Open Runtime.) The mark
    /// in word 0 tells Touch its capabilities are in place. `told`: Display has the Open
    /// Runtime's notification already.
    fn touch(&mut self, wake: Cap, told: bool) {
        self.share(&[(TOUCH, TOUCH_RING, ALL_RIGHTS), (DISPLAY, DISPLAY_TOUCH_RING, READ), (0, Board::TOUCH_RING_VA, ALL_RIGHTS)]);
        let ring = Words::at(Board::TOUCH_RING_VA);
        for i in 0..1024 {
            unsafe { ring.set(i, 0) };
        }
        Board::touch_ring(self, ring);
        let notification = self.memory.create(sel4::OBJECT_NOTIFICATION);
        let (badged, handler) = (self.memory.slot(), self.memory.slot());
        self.memory.mint_into(badged, notification, TOUCH_IRQ_BADGE);
        let core = Board::CORES.core(Board::CORES.touch, self.memory.cores());
        let touch = self.processes[TOUCH];
        unsafe {
            if sel4::irq_handler_trigger(first::IRQ_CONTROL, Board::TOUCH_IRQ, false, own(handler), core) != 0 {
                return;
            }
            self.touch_interrupt = handler;
            if sel4::irq_set_notification(handler, badged) != 0 || sel4::tcb_bind_notification(touch.thread, notification) != 0 {
                return;
            }
        }
        touch.give(TOUCH_SLOT_IRQ, handler, ALL_RIGHTS);
        if self.display_note != 0 {
            touch.grant(TOUCH_SLOT_OPEN, self.display_note, DISPLAY_TOUCH_BADGE);
            if !told && self.processes[DISPLAY].exists() {
                self.processes[DISPLAY].grant(DISPLAY_SLOT_OPEN_WAKE, wake, OPEN_TOUCH_BADGE);
            }
        } else {
            touch.grant(TOUCH_SLOT_OPEN, wake, OPEN_TOUCH_BADGE);
        }
        Board::touch_signals(self, wake, notification);
        // Its own thread: it rises once its controller is ready, so a report is read as soon as
        // it arrives.
        touch.own_thread(TOUCH_SLOT_TCB, Board::TOUCH_EVENT_PRIORITY);
        unsafe { ring.set(0, TOUCH_READY) };
    }

    /// One of the Open Runtime's screen surfaces (layout.rs), 8 MiB at `pa`, of which
    /// `Board::SURFACE_BYTES` are mapped.
    #[allow(dead_code)]
    pub fn open_surface(&mut self, pa: u64, n: u64) {
        let (Some(open), Some(display)) = (self.space(OPEN_RT), self.space(DISPLAY)) else { return };
        let untyped = self.memory.device_untyped(pa, 23);
        for off in (0..Board::SURFACE_BYTES).step_by(1 << 21) {
            let m = &mut self.memory;
            let frame = m.allocate(untyped, sel4::OBJECT_LARGE_PAGE, 0);
            let copy = m.copy(frame, ALL_RIGHTS);
            m.map(frame, open, OPEN_SURFACE_VA + n * SURFACE_STEP + off, ALL_RIGHTS, CACHEABLE | EXECUTE_NEVER);
            m.map(copy, display, DISPLAY_SURFACE_VA + n * SURFACE_STEP + off, READ, CACHEABLE | EXECUTE_NEVER);
            Board::surface_frame(self, frame, n, off);
        }
    }

    /// Camera's frame memory: its own and, read-only, the Open Runtime's. Both map it cacheable:
    /// Camera invalidates a slot's lines once the hardware has written a frame there, before
    /// publishing it. In QEMU Camera draws its frames itself.
    fn camera_frames(&mut self) {
        if !self.has(CAMERA) {
            return;
        }
        for off in (0..CAMERA_FRAME_BYTES).step_by(1 << CAMERA_FRAME_BITS) {
            let Some(window) = Board::camera_frame(self, off, CAMERA_FRAMES + off) else { return };
            if let Some(open) = self.space(OPEN_RT) {
                for k in 0..window.count {
                    self.memory.map_copy(window.first + k, open, CAMERA_FRAMES + off + (k << window.bits), READ, CACHEABLE);
                }
            }
            Board::camera_frame_made(self, off, window.first);
        }
    }

    // ---- And back ----

    pub fn dismantle(&mut self) {
        Board::stopping(self);
        self.timekeeper_stop();
        // Its page, like every one below, goes with the revoke.
        storage::connect(0, false);
        self.display_note = 0;
        self.pm_status = false;
        Board::forget(self);
        for id in 1..TOTAL {
            if self.processes[id].thread != 0 {
                self.processes[id].suspend();
            }
        }
        Board::suspended(self);
        let untyped = &self.memory.info().untyped;
        for slot in untyped.start..untyped.end {
            check(unsafe { sel4::cnode_revoke(own(slot)) });
        }
        // The last handler capability of each interrupt: it is free for the next build.
        let touch = core::mem::take(&mut self.touch_interrupt);
        self.release(touch);
        Board::released(self);
    }
    /// Delete a capability the revoke does not take back, if there is one.
    pub fn release(&self, cap: Cap) {
        if cap != 0 {
            unsafe { sel4::cnode_delete(own(cap)) };
        }
    }
    #[allow(dead_code)]
    pub fn package(&self, id: usize) -> Package {
        self.processes[id].package.unwrap_or_else(|| stop())
    }
    /// Whether timekeeper clients may be told so.
    #[allow(dead_code)]
    pub fn sleeps(&self, id: usize) -> bool {
        timekeeper::token(id) != 0
    }
}
