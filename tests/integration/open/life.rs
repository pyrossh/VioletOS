//! The stand-in for the part of runtime/open/mod.rs that applies
//! lifecycle.rs to running apps (life_facts, bundle_of, candidates,
//! fault_victim_for, close_for_memory, park, unpark, lifecycle_tick,
//! update_pressure) and for `launch`. Each function follows the one of the
//! same name there; the decisions are lifecycle.rs's.
use super::lifecycle::{self, Pressure, State};
use super::{procmgr, vma, App, Runtime, INSTALLER, MAX_APPS, SETTINGS_APP};
use crate::kernel::clock;
use alloc::string::String;
use alloc::vec::Vec;

impl Runtime {
    /// How many apps may run at once (mod.rs `app_limit`; the emulator's is 8).
    pub fn app_limit(&self) -> usize {
        8
    }
    pub fn life_facts(&self, i: usize, app: &App) -> lifecycle::Facts {
        let reason = app.path == INSTALLER || app.reason;
        lifecycle::Facts { front: self.foreground == Some(i), home: self.home == Some(i), reason, shield: false, left_ns: app.used_ns }
    }
    fn bundle_of(&self, i: usize) -> Option<&str> {
        let a = self.apps[i].as_ref()?;
        (a.new_hash && !a.owner.is_empty()).then_some(a.owner.as_str())
    }
    pub fn candidates(&self, caller: Option<usize>) -> Vec<Option<lifecycle::Candidate>> {
        let now = clock::now_ns();
        let front_bundle = self.foreground.and_then(|f| self.bundle_of(f));
        (0..MAX_APPS)
            .map(|i| {
                let app = self.apps[i].as_ref()?;
                let f = self.life_facts(i, app);
                let kept = Some(i) == caller || (front_bundle.is_some() && self.bundle_of(i) == front_bundle);
                Some(lifecycle::Candidate {
                    state: lifecycle::next_state(&f, now, self.life.pressure),
                    protected: f.front || f.home || f.shield || kept || app.path == INSTALLER,
                    core: app.path == SETTINGS_APP,
                    audio: app.fds.iter().flatten().any(|f| matches!(f, super::File::Device { node, .. } if node == "audio")),
                    used_ns: app.used_ns,
                })
            })
            .collect()
    }
    pub fn fault_victim_for(&self, i: usize) -> Option<usize> {
        let front_bundle = self.foreground.and_then(|f| self.bundle_of(f));
        let privileged = self.foreground == Some(i) || self.home == Some(i) || self.apps[i].as_ref().is_some_and(|a| a.path == INSTALLER)
            || (front_bundle.is_some() && self.bundle_of(i) == front_bundle);
        lifecycle::fault_victim(&self.candidates(Some(i)), privileged)
    }
    pub fn close_for_memory(&mut self, i: usize) {
        let Some(app) = self.apps[i].as_ref() else { return };
        let (name, kib) = (app.name.clone(), app.space.usage().0 * (crate::kernel::sys::PAGE >> 10));
        let place = if self.foreground == Some(i) { "in front" } else { "in the background" };
        // Background apps hear LOW_MEMORY before anything is closed.
        self.update_pressure();
        crate::log!("low on app memory: closed {} {}", name, place);
        self.end(i, lifecycle::EXIT_CLOSED);
        self.life.note(lifecycle::Closed { name, reason: "low memory", kib, at_s: clock::now_ns() / 1_000_000_000 });
    }
    pub fn lifecycle_tick(&mut self) {
        let now = clock::now_ns();
        if let Some(f) = self.foreground {
            if let Some(app) = self.apps[f].as_mut() {
                app.life.state = State::Foreground;
            }
        }
        if now.wrapping_sub(self.life.last_ns) < 1_000_000_000 {
            return;
        }
        self.life.last_ns = now;
        super::gpu::retry_retirements();
        let p = self.update_pressure();
        for i in 0..MAX_APPS {
            let Some(app) = self.apps[i].as_ref() else { continue };
            let (cur, next) = (app.life.state, lifecycle::next_state(&self.life_facts(i, app), now, p));
            if cur == next {
                continue;
            }
            if next == State::Frozen {
                super::gpu::suspend_owner(i);
                super::gpu::retry_retirements();
                crate::log!("lifecycle: froze {} (pid {}) in the background", app.name, app.pid);
            }
            if cur==State::Frozen&&next!=State::Frozen{super::gpu::resume_owner(i);}
            self.apps[i].as_mut().unwrap().life.state = next;
        }
        if p == Pressure::Critical {
            if let Some(v) = lifecycle::pick_victim(&self.candidates(None), 1) {
                self.close_for_memory(v);
            }
        }
    }
    pub fn update_pressure(&mut self) -> Pressure {
        let was = self.life.pressure;
        let p = lifecycle::pressure(self.pool.available(), self.reserve, was);
        self.life.pressure = p;
        if was == Pressure::Normal && p != Pressure::Normal {
            crate::log!("lifecycle: app memory low ({} KiB free): background apps asked to free memory", self.pool.available() * (crate::kernel::sys::PAGE >> 10));
            for i in 0..MAX_APPS {
                if self.foreground != Some(i) {
                    if let Some(app) = self.apps[i].as_mut() {
                        app.low_memory += 1;
                    }
                }
            }
        }
        p
    }
    /// device.rs `set_foreground`: the app leaving the front starts its grace now.
    pub fn set_foreground(&mut self, next: Option<usize>) {
        let now = clock::now_ns();
        if let Some(old) = self.foreground.filter(|&o| Some(o) != next) {
            super::gpu::suspend_owner(old);
            super::gpu::retry_retirements();
            super::gpu::clear_stage_cache();
            if let Some(app) = self.apps[old].as_mut() {
                app.used_ns = now;
            }
        }
        self.foreground = next;
        if let Some(n) = next {
            super::gpu::resume_owner(n);
        }
        if let Some(app) = next.and_then(|n| self.apps[n].as_mut()) {
            app.used_ns = now;
            app.life.state = State::Foreground;
        }
    }

    /// mod.rs `launch` and `start`: the program's owner and identity
    /// (shield.rs, manifest.rs), a random layout from the generator
    /// (entropy.rs, vma.rs), and the shipped loader (procmgr.rs `load`). No
    /// app starts while the generator is unseeded.
    pub fn launch(&mut self, path: &str, caller: Option<usize>) -> Result<usize, String> {
        // An installed bundle's folder runs its entrypoint, and runs as it
        // (App::path); its files' bytes are
        // read from Storage (`Store::bundled` here).
        let program = String::from(self.fs.resolve_app_entry(path).unwrap_or(path));
        let bundled = self.fs.bundle_file(&program).and_then(|_| self.store.bundled.iter().find(|(p, _)| *p == program)).map(|(_, b)| b.clone());
        let bundled_file = bundled.is_some();
        let image = match bundled {
            Some(b) => b,
            None => self.fs.contents(&program).ok_or_else(|| alloc::format!("{} not found", program))?.to_vec(),
        };
        if !self.entropy.seeded() {
            return Err(String::from("the random generator is not seeded"));
        }
        let slot = (0..self.app_limit()).find(|&n| self.apps[n].is_none()).ok_or("too many apps")?;
        let digest = super::sha256(&image);
        let new_hash = self.fs.from_layer(&program) || bundled_file;
        let owner = self.shield_owner(path, &digest, caller);
        let mut random = [0u8; 20];
        self.entropy.fill(&mut random);
        let layout = vma::Layout::random(&random);
        let mut space = procmgr::Space::new(&mut self.k, 1).map_err(|e| alloc::format!("no address space ({})", e))?;
        let args = [String::from(path)];
        let loaded = procmgr::load(&mut space, &mut self.k, &mut self.pool, &image, &args, &[], layout).map_err(String::from)?;
        let pid = self.next_pid;
        self.next_pid += 1;
        let name = String::from(path.rsplit('/').next().unwrap_or(path));
        let now = clock::now_ns();
        // Scratch for scripted calls' strings, below the stack pointer.
        let scratch = (loaded.sp - 0x2000) & !0xfff;
        crate::log!("started {} as pid {}", path, pid);
        self.apps[slot] = Some(App {
            pid,
            name,
            path: program,
            owner,
            digest,
            new_hash,
            space,
            fds: Vec::new(),
            exit_code: None,
            left_ns: now,
            used_ns: now,
            reason: false,
            life: lifecycle::Life::default(),
            low_memory: 0,
            scratch,
            entry: loaded.entry,
            sp: loaded.sp,
            frame_color: None,
            gpu_has_frame: false,
        });
        self.gpu_started(slot, caller);
        Ok(slot)
    }
    /// mod.rs `lifecycle_report`: pool stats, each process's entry via the
    /// shipped `lifecycle::write_proc` (including its owning app), then
    /// pressure and closings. `only`: a non-system caller sees only its own
    /// process entry and the pressure.
    pub fn lifecycle_report(&self, only: Option<usize>) -> String {
        let page_kib = crate::kernel::sys::PAGE >> 10;
        let running = self.apps.iter().flatten().count();
        let mut out = alloc::format!(
            "free={} total={} apps_pool={} heap_free=0 heap=0 pm_heap_free=0 apps={}/{} refused=0",
            self.pool.available() * page_kib,
            self.pool.total * page_kib,
            self.pool.total * page_kib,
            running,
            self.app_limit(),
        );
        for (i, a) in self.apps.iter().enumerate() {
            let Some(a) = a.as_ref().filter(|_| only.map_or(true, |o| o == i)) else { continue };
            let (pages, tables) = a.space.usage();
            lifecycle::write_proc(&mut out, &a.name, pages * page_kib, 0, tables, a.life.state, &a.owner);
        }
        match only {
            None => self.life.report(&mut out),
            Some(_) => out += [" pressure=normal", " pressure=low", " pressure=critical"][self.life.pressure as usize],
        }
        out
    }
}
