//! What `violet-moto status` prints: how the phone is, in lines of a name and a number. It is
//! written by the USB worker, from what every part leaves in memory for it, so it still answers
//! when the rest of the system does not.
use super::gpu_limits as limits;
use super::handoff::{self, Cell, CellDiagnosis, Files, Firmware, Handoff, Ipa};
use super::shared::{characters, Shared};
use super::usb_device::{self as device, Usb, USB_READY};
use super::usb_rules::{self as rules, lines, whole, Answer, Battery, Health, Previous, PreviousUsb, Text, STATUS, TEST_IMAGE};
use super::{cpu_clock, gpu_guard, trace};
use super::{
    ACCELEROMETER, DISPLAY_PAGE, FINGER_STATUS, FRAMEBUFFER, GPU_HANDOFF, GPU_PAGE, HEALTHY, MARK_ATTEMPTS, MARK_RESULT, MDSS, MDSS_CTL0,
    MDSS_DMA0, MDSS_HW, MDSS_INTF1, MDSS_SMMU, MDSS_VIEW, MDSS_VIG0, OPEN_LOG, POWER_PAGE, SECOND_FRAMEBUFFER, STARTED,
    TIMEKEEPER_TICKS, TOUCH_PAGE, TOUCH_RING, WATCHDOG_ON, WIRE_STAGE,
};
use crate::memory::{check_failed, stop_caller, Words};
use crate::registers::Registers;
use crate::{last_fault, open_fault, sel4, storage, timekeeper};

const fn pair(high: u32, low: u32) -> u64 {
    (high as u64) << 32 | low as u64
}
/// SAFETY, here and below: the pages are mapped while the views they came from say so, and the
/// worker is stopped before they go.
fn word(page: Words, i: usize) -> u32 {
    unsafe { page.get(i) }
}
/// Consecutive words, each with its name.
fn row(t: &mut Text, page: Words, first: usize, keys: &[&str]) {
    for (i, key) in keys.iter().enumerate() {
        t.line(key, word(page, first + i) as u64);
    }
}
fn sample<const N: usize>(page: Words, at: usize) -> Option<[u32; N]> {
    whole(|i| word(page, at + i))
}
/// A text of others, on a line of its own.
fn text(t: &mut Text, key: &str, text: &[Shared<u8>]) {
    t.str(key);
    if text[0].get() == 0 {
        t.byte(b'-');
    }
    t.plain(characters(text));
    t.byte(b'\n');
}
/// A word of the supervisor's statics.
fn look<T: Copy>(at: *const T) -> T {
    unsafe { at.read_volatile() }
}
fn fault(i: usize) -> [u32; 2] {
    [look((&raw const last_fault).cast::<u32>().wrapping_add(i)), look((&raw const open_fault).cast::<u32>().wrapping_add(i))]
}

/// Request STATUS: the whole status, or the short one anyone may read.
pub fn answer(usb: &Usb, out: &mut [u8], allowed: u32) -> usize {
    let may = |word| rules::may(rules::READ, STATUS, 0, word, TEST_IMAGE) == Answer::Yes;
    let mut one = |whole: bool, word: u32| {
        let mut t = Text::new(out);
        if whole { status(usb, &mut t, word) } else { health(usb, &mut t, word) }
        t.len()
    };
    if !may(allowed) {
        return one(false, allowed);
    }
    let bytes = one(true, allowed);
    // Something may have changed while it was written: a question came up, the phone was locked.
    match device::allowed_now() {
        now if now == allowed => bytes,
        now if !may(now) => one(false, now),
        now => one(true, now & !rules::CLEAR),
    }
}

fn health(usb: &Usb, t: &mut Text, word: u32) {
    let (now, before) = (trace(), super::previous());
    let known = before.magic == super::trace::MAGIC;
    let faults = unsafe { [&*&raw const last_fault, &*&raw const open_fault] };
    let mut h = Health {
        word,
        healthy: HEALTHY.get() != 0,
        previous: known.then_some(Previous { epoch: before.epoch, usb: before.usb, stage: before.stage }),
        previous_usb: (known && before.version == super::trace::VERSION).then_some(PreviousUsb {
            wire: before.wire_stage,
            phase: before.usb_phase,
            reset: before.usb_reset,
            connect: before.usb_connect,
            setup: before.usb_setup,
            command_error: before.usb_command_error,
        }),
        mark_attempts: MARK_ATTEMPTS.get(),
        mark_result: MARK_RESULT.get(),
        watchdog_on: WATCHDOG_ON.get(),
        slot_trial: root!(board.watchdog.trial),
        battery: POWER_PAGE.words().map(|p| Battery { sample: self::word(p, 0), temperature: self::word(p, 2), current: self::word(p, 3) }),
        reboot_error: usb.restart_error,
        wire_stage: WIRE_STAGE.get(),
        tk_ready: timekeeper::ready(),
        usb_phase: now.usb_phase.get(),
        usb_reset: now.usb_reset.get(),
        usb_connect: now.usb_connect.get(),
        usb_setup: now.usb_setup.get(),
        usb_command_error: now.usb_command_error.get(),
        usb_reinit: usb.trouble(),
        started_mask: STARTED.get(),
        generation: root!(generation),
        check_line: look((&raw const check_failed).cast::<u32>()),
        check_error: look((&raw const check_failed).cast::<u32>().wrapping_add(1)),
        stop_caller: look(&raw const stop_caller) as u64,
        last_fault: fault(0)[0],
        open_fault: fault(0)[1],
        faults: TEST_IMAGE.then_some(faults),
        heat: None,
        gpu_heat: None,
    };
    h.heat = cpu_clock::big_heat().and_then(|big| Some([big, cpu_clock::little_heat()?]));
    if cfg!(fogona_gpu_rate_diag) {
        h.gpu_heat = Some(cpu_clock::gpu_heat().heat);
    }
    h.write(t);
}

/// Not while the passcode pad or a question is up (`glass`): taps on the glass can be counted
/// (each one draws a frame), or their places guessed, from some of these.
fn status(usb: &Usb, t: &mut Text, allowed: u32) {
    let glass = rules::may(rules::READ, rules::SCREEN, 0, allowed, TEST_IMAGE) == Answer::Yes;
    t.str(rules::TITLE);
    last_start(t);
    rules::access(t, allowed, HEALTHY.get() != 0);
    lines!(t,
        "mark_attempts " MARK_ATTEMPTS.get(),
        "mark_result " MARK_RESULT.get(),
        "watchdog_on " WATCHDOG_ON.get(),
        "slot_trial " root!(board.watchdog.trial));
    if let Some(p) = POWER_PAGE.words() {
        lines!(t, "battery_sample " word(p, 0), "battery_temp " word(p, 2), "battery_ma   " word(p, 3));
        row(t, p, 4, &[
            "gauge_vendor ", "charger_w0   ", "charger_w1   ", "charger_id   ", "se1_branch   ", "se1_proto    ", "se1_ios      ",
            "se1_gpio     ", "se1_irq      ", "typec_id     ", "typec_ma     ",
        ]);
        t.line("usb_host_cfg ", word(p, 16) as u64);
    }
    if let Some(p) = ACCELEROMETER.words().filter(|_| glass) {
        accelerometer(t, p);
    }
    let boot = root!(memory.boot);
    lines!(t, "reboot_error " usb.restart_error, "num_nodes    " unsafe { (*boot).cores });
    if cpu_clock::CLOCKS.mapped() {
        let little = cpu_clock::LITTLE.speed();
        lines!(t, "cpu_little_mhz " little.mhz, "cpu_little_opp " little.word);
        let big = cpu_clock::BIG.speed();
        lines!(t, "cpu_big_mhz    " big.mhz, "cpu_big_opp    " big.word);
    }
    if cfg!(any(fogona_gpu_rate_diag, fogona_gpu_governor)) {
        gpu_speed(t);
    }
    if cpu_clock::SENSORS.mapped() {
        if let Some(heat) = cpu_clock::big_heat() {
            t.line("tsens_big_mc   ", heat as u32 as u64);
        }
        if let Some(heat) = cpu_clock::little_heat() {
            t.line("tsens_little_mc ", heat as u32 as u64);
        }
        t.line("therm_state    ", cpu_clock::levels() as u64);
    }
    gpu(t, glass);
    let now = trace();
    lines!(t,
        "wire_stage   " WIRE_STAGE.get(),
        "tk_ready     " timekeeper::ready(),
        "tk_ticks     " TIMEKEEPER_TICKS.get(),
        "usb_polls    " device::POLLS.get(),
        "usb_phase    " now.usb_phase.get(),
        "usb_reset    " now.usb_reset.get(),
        "usb_connect  " now.usb_connect.get(),
        "usb_setup    " now.usb_setup.get(),
        "usb_cmd_error " now.usb_command_error.get());
    if USB_READY.get() != 0 {
        let [device_status, control, phy] = usb.registers();
        lines!(t,
            "usb_dsts     " device_status,
            "usb_dctl     " control,
            "usb_gusb2    " phy,
            "usb_ep0      " usb.endpoint_state(),
            "usb_reinit   " usb.trouble());
    }
    lines!(t,
        "started_mask " STARTED.get(),
        "generation   " root!(generation),
        "source       " root!(source),
        "next_slot    " root!(memory.next_slot),
        "check_line   " look((&raw const check_failed).cast::<u32>()),
        "check_err    " look((&raw const check_failed).cast::<u32>().wrapping_add(1)),
        "stop_caller  " look(&raw const stop_caller));
    for (i, key) in ["last_fault0  ", "last_fault1  ", "last_fault2  ", "last_fault3  "].iter().enumerate() {
        t.line(key, fault(i)[0] as u64);
    }
    for (i, key) in ["open_fault0  ", "open_fault1  ", "open_fault2  ", "open_fault3  ", "open_fault4  ", "open_fault5  "].iter().enumerate() {
        t.line(key, fault(i)[1] as u64);
    }
    if let Some(wlan) = super::wlan() {
        radio(t, wlan, glass);
    }
    if glass {
        touch(t);
    }
    if let Some(p) = FINGER_STATUS.words().filter(|p| word(*p, 0) == 0x3130_5046) {
        row(t, p, 1, &["fp_state     ", "fp_hwid      ", "fp_gpio83    ", "fp_touch_dn  ", "fp_touch_seq "]);
        lines!(t,
            "fp_gesture   " pair(word(p, 6), word(p, 7)),
            "fp_enrolled  " word(p, 8),
            "fp_op_stat   " pair(word(p, 15), word(p, 16)),
            "fp_enrol_rem " pair(word(p, 18), word(p, 17)),
            "fp_last_id   " word(p, 19),
            "fp_db_bytes  " pair(word(p, 22), word(p, 21)),
            "fp_err       " word(p, 23),
            "fp_km_hat    " (word(p, 25) as u64) << 16 | word(p, 26) as u64);
    }
    let report: Words = root!(report);
    lines!(t,
        "report[0]    " word(report, 0),
        "report[1]    " word(report, 1),
        "report[4]    " word(report, 4),
        "cntvct       " sel4::counter());
    // Storage's runs (storage.rs `rate`): sectors and milliseconds; and its link (ufs.rs `link`):
    // gears and lanes, the power mode, the HS series and one read of 4 and one of 64 KiB.
    if let Some(p) = storage::ready_page() {
        row(t, p, 1, &["disk_rd_sect ", "disk_rd_ms   ", "disk_wr_sect ", "disk_wr_ms   ", "ufs_link     ", "ufs_mode_lat "]);
    }
    display(t, glass);
    open_log(t);
}

fn last_start(t: &mut Text) {
    let p = super::previous();
    if p.magic != super::trace::MAGIC {
        return;
    }
    lines!(t,
        "prev_epoch   " p.epoch,
        "prev_ticks   " p.ticks,
        "prev_usb     " p.usb,
        "prev_enter   " p.enter,
        "prev_exit    " p.exit,
        "prev_stage   " p.stage,
        "prev_modem   " p.modem,
        "prev_console " p.console_bytes);
    if p.version == super::trace::VERSION {
        lines!(t,
            "prev_wire    " p.wire_stage,
            "prev_usb_phase " p.usb_phase,
            "prev_usb_reset " p.usb_reset,
            "prev_usb_connect " p.usb_connect,
            "prev_usb_setup " p.usb_setup,
            "prev_usb_cmd_error " p.usb_command_error);
    }
}
fn accelerometer(t: &mut Text, p: Words) {
    row(t, p, 1, &["accel_state  ", "accel_id     ", "accel_seq    ", "accel_x      ", "accel_y      ", "accel_z      ", "accel_diag   "]);
    for service in (8..15).map(|i| word(p, i)).take_while(|service| *service != 0) {
        t.line("adsp_qrtr    ", service as u64);
    }
    for (i, key) in [
        "accel_d7     ", "accel_d8     ", "accel_d9     ", "accel_d10    ", "accel_d11    ", "accel_d12    ", "accel_d13    ",
        "accel_d14    ", "accel_d15    ",
    ].iter().enumerate() {
        match word(p, 15 + i) {
            0 => {}
            value => t.line(key, value as u64),
        }
    }
}
fn gpu_speed(t: &mut Text) {
    let heat = cpu_clock::gpu_heat();
    if cfg!(fogona_gpu_governor) && GPU_PAGE.mapped() {
        if let Some(p) = gpu_guard::PAGE.words() {
            lines!(t,
                "gc_top " word(p, limits::LEVEL),
                "gc_why " word(p, limits::WHY),
                "gc_seq " word(p, limits::SEQUENCE),
                "gc_trips " word(p, limits::TRIPS),
                "gc_votes " gpu_guard::VOTES_STATUS.get(),
                "gc_asked " gpu_guard::VOTES_ASKED.get(),
                "gc_grade " word(Words::at(gpu_guard::GRADE), 0));
            row(t, Words::at(gpu_guard::STATE), 0, &[
                "gov_step ", "gov_said ", "gov_khz ", "gov_ups ", "gov_downs ", "gov_reverts ", "gov_moves ", "gov_failed ", "gov_ms320 ",
                "gov_ms600 ", "gov_mstop ", "gov_frames ", "gov_mode ", "gov_miss ",
            ]);
        }
    }
    lines!(t, "tsens_gpu_valid " heat.heat.is_some(), "tsens_gpu_raw   " heat.raw, "tsens_gpu_reads " heat.reads);
    if let Some(heat) = heat.heat {
        t.line("tsens_gpu_mc    ", heat as u32 as u64);
    }
}
/// The loader's try of the GPU (loader/gpu.rs), and what the GPU service leaves behind it.
fn gpu(t: &mut Text, glass: bool) {
    const MAGIC: u32 = 0x4750_5531;
    let p = Words::at(GPU_HANDOFF);
    if !cfg!(fogona_gpu) || !GPU_PAGE.mapped() || word(p, 0) != MAGIC {
        return;
    }
    if cfg!(fogona_vulkan) {
        row(t, p, 64, &[
            "vk_frames    ", "vk_stage     ", "vk_pixel     ", "vk_fsr       ", "vk_fence     ", "vk_pipeline  ", "vk_asid      ",
            "vk_client    ", "vk_shader    ", "vk_refused   ", "vk_loads     ",
        ]);
        // The last recovery of the GPU (gpu_recover.rs WORDS).
        const RECOVERY: usize = 0x600 / 4;
        if word(p, RECOVERY + 1) != 0 {
            row(t, p, RECOVERY, &[
                "vr_step ", "vr_tried ", "vr_done ", "vr_ticks ", "vr_status ", "vr_status3 ", "vr_int0 ", "vr_fsr ", "vr_far ", "vr_fsynr ",
                "vr_root ", "vr_rptr ", "vr_wptr ", "vr_scratch ", "vh_status ", "vh_status3 ", "vh_int0 ", "vh_fsr ", "vh_far ",
                "vh_fsynr ", "vh_root ", "vh_halts ",
            ]);
        }
        if cfg!(fogona_gpu_rate_diag) {
            gpu_rates(t, p, glass);
        }
    }
    row(t, p, 1, &[
        "gpu_chip_id  ", "gpu_sqe_ver  ", "gpu_sqe_ok   ", "gpu_fence    ", "gpu_rptr_wptr ", "gpu_2d_ok    ", "gpu_fill_us  ",
        "gpu_blit_us  ", "gpu_cpu_fill_us ", "gpu_cpu_blit_us ", "gpu_3d_ok    ", "gpu_3d_us    ", "gpu_3d_px_c  ", "gpu_3d_px_r  ",
        "gpu_3d_px_g  ", "gpu_3d_px_b  ", "gpu_err      ",
    ]);
    if word(p, 17) != 0 {
        t.line("gpu_detail   ", word(p, 18) as u64);
    }
}
/// A developer's image: how often the GPU service wakes and waits, and the command processor's
/// speed.
fn gpu_rates(t: &mut Text, p: Words, glass: bool) {
    t.line("vk_cp_diag   ", 1);
    if !glass {
        return;
    }
    if let Some(values) = sample::<33>(p, 0x340 / 4) {
        const KEYS: [&str; 33] = [
            "svc_calls ", "svc_ticks ", "svc_sleep ", "svc_waits ", "svc_irq ", "svc_timer ", "svc_draw ", "svc_present ", "svc_tpm ",
            "wait_fence ", "sleep_fence ", "irq_fence ", "timer_fence ", "wait_tlb ", "sleep_tlb ", "irq_tlb ", "timer_tlb ",
            "wait_idle ", "sleep_idle ", "irq_idle ", "timer_idle ", "wait_ring ", "sleep_ring ", "irq_ring ", "timer_ring ",
            "wait_halt ", "sleep_halt ", "irq_halt ", "timer_halt ", "wait_delay ", "sleep_delay ", "irq_delay ", "timer_delay ",
        ];
        for (key, value) in KEYS.iter().zip(values) {
            t.line(key, value as u64);
        }
    }
    // The service writes it often: up to four looks for a whole one.
    if let Some(values) = (0..4).find_map(|_| sample::<11>(p, 0x300 / 4).filter(|v| v[0] == 0x4350_5231)) {
        const KEYS: [&str; 9] = [
            "vk_cp_status ", "vk_cp_fence  ", "vk_cp_cycles_lo ", "vk_cp_cycles_hi ", "vk_cp_ticks  ", "vk_cp_tpm    ", "vk_cp_khz    ",
            "vk_cp_samples ", "vk_cp_rejects ",
        ];
        for (key, value) in KEYS.iter().zip(&values[1..]) {
            t.line(key, *value as u64);
        }
    }
}

fn radio(t: &mut Text, w: &Handoff, glass: bool) {
    lines!(t,
        "radio_enter  " w.poll_enter.get(),
        "radio_exit   " w.poll_exit.get(),
        "modem_seen   " w.modem_sampled.get(),
        "modem_state  " w.modem_state.get(),
        "modem_changes " w.modem_changes.get(),
        "wifi_rekeys " w.wifi_rekeys.get(),
        "wifi_gtk_install_seen " w.wifi.gtk_install_seen.get(),
        "wifi_reason " w.wifi_reason.get(),
        "wifi_stop_timeouts " w.wifi_stop_failures.get(),
        "wifi_ready   " w.ready.get());
    if cfg!(daily_audio) {
        t.line("hp_wcd_irq ", w.hp_wcd_irq.get() as u64);
        if glass {
            lines!(t,
                "mic_frames " w.mic_frames.get(),
                "mic_lane " w.mic_lane.get(),
                "mic_hz330 " w.mic_band[0].get(),
                "mic_hz440 " w.mic_band[1].get(),
                "mic_hz500 " w.mic_band[2].get(),
                "mic_hz1000 " w.mic_band[3].get(),
                "dominant_hz " w.mic_band[4].get(),
                "dominant_level " w.mic_band[5].get(),
                "mic_peak " w.mic_peak.get(),
                "mic_mode " w.mic_mode.get(),
                "mic_error " w.mic_error.get());
        }
        lines!(t,
            "hp_lane " w.hp_lane.get(),
            "headphone_on " w.headphone_on.get(),
            "jack_sample " w.jack_sample.get(),
            "audio_volume " w.audio_volume.get());
        if let Some(p) = POWER_PAGE.words() {
            t.line("volume_keys  ", word(p, 1) as u64);
        }
        lines!(t,
            "audio_blocks " w.audio_blocks.get(),
            "audio_frames " w.audio_frames.get(),
            "audio_peak   " w.audio_peak.get(),
            "audio_errors " w.audio_errors.get());
    }
    lines!(t, "wifi_stage   " w.stage.get(), "wifi_detail  " w.detail.get());
    t.str("wifi_event    ");
    for c in characters(&w.last_event) {
        t.byte(c);
    }
    t.byte(b'\n');
    let (cell_there, diagnosis_there) = (w.cell.magic.get() == handoff::CELL, w.cell_diagnosis.magic.get() == handoff::CELL_DIAGNOSIS);
    if cell_there {
        cell(t, &w.cell);
        if w.files.magic.get() == handoff::FILES {
            files(t, &w.files);
        }
        if diagnosis_there {
            cell_diagnosis(t, &w.cell_diagnosis);
        }
    }
    let d = &w.cell_diagnosis;
    if diagnosis_there && (d.mmi_smem_status.get() != 0 || d.mmi_smem_rev.get() != 0 || d.mmi_smem_radio.get() != 0 || d.mmi_smem_dev[0].get() != 0) {
        t.line("cell_mmi_smem ", pair(d.mmi_smem_status.get(), d.mmi_smem_rev.get() << 16 | d.mmi_smem_radio.get() & 0xffff));
        text(t, "cell_mmi_dev ", &d.mmi_smem_dev);
    }
    if w.firmware.magic.get() == handoff::FIRMWARE {
        firmware(t, &w.firmware);
    }
    let c = &w.crash;
    if c.magic.get() == handoff::CRASH && c.flags.get() != 0 {
        t.line("cell_crash_fl ", pair(c.uptime_ms.get(), c.smem611_len.get() << 16 | c.flags.get() & 0xffff));
        for (key, reason) in [("cell_crash_421 ", &c.smem421[..]), ("cell_crash_611 ", &c.smem611[..])] {
            if reason[0].get() != 0 {
                text(t, key, reason);
            }
        }
    }
    if w.ipa.magic.get() == handoff::IPA {
        ipa(t, &w.ipa);
    }
}
fn cell(t: &mut Text, c: &Cell) {
    lines!(t,
        "cell_state   " c.state.get(),
        "cell_sim     " c.sim_state.get(),
        "cell_dms     " c.dms_mode.get(),
        "cell_nas     " pair(c.nas_reg.get(), c.rat.get() << 16 | c.signal_bars.get() & 0xffff),
        "cell_wds     " pair(c.wds_up.get(), c.ipv4_addr.get()),
        "cell_mtu     " c.mtu.get());
    let (quality, band) = (c.rf_qual_diag.get(), c.lte_band_info.get());
    t.str("cell_rf      rsrp=");
    t.signed(c.rsrp_dbm.get() as i32);
    t.str(" rsrq=");
    t.signed((quality >> 8) as i8 as i32);
    t.str(" snr=");
    t.tenths((quality >> 16) as i16 as i32);
    t.str(" rssi=");
    t.signed(quality as i8 as i32);
    t.str(" b=");
    t.decimal(band as u64 & 0xffff);
    t.str(" earfcn=");
    t.decimal(c.lte_earfcn.get() as u64);
    t.str(" bw=");
    t.tenths(c.lte_bw_flags.get() as i32 & 0xff);
    if band & 0xffff == 0 && band >> 16 != 0 {
        t.str(" raw=");
        t.decimal(band as u64 >> 16);
    }
    t.str("\ncell_rate    ");
    for (key, rate) in [("tx=", &c.wds_cur_tx_bps), (" rx=", &c.wds_cur_rx_bps), (" max_tx=", &c.wds_max_tx_bps), (" max_rx=", &c.wds_max_rx_bps)] {
        t.str(key);
        t.decimal(rate.get() as u64);
    }
    t.byte(b'\n');
    let services = |i: usize| c.qrtr_extra_svcs[i].get() as u32;
    lines!(t,
        "cell_flags   " c.flags.get(),
        "cell_tx_rx   " c.tx_rx.get(),
        "cell_qrtr    " pair(c.qrtr_services_seen.get(), c.qrtr_del_seen.get() << 16 | c.glink_cont_frames.get() & 0xffff),
        "cell_tftp    " pair(c.tftp_rw_files.get(), c.tftp_rw_bytes.get()),
        "cell_memshare " c.memshare_non1.get(),
        "cell_mshare2 " pair(c.memshare_diag.get(), c.memshare_last_bytes.get()),
        "cell_rmtfs   " c.rmtfs_diag.get(),
        "cell_svc_lo  " c.qrtr_svc_mask_lo.get(),
        "cell_svc_hi  " pair(services(3) << 16 | services(2), services(1) << 16 | services(0)));
    if services(4) != 0 || services(5) != 0 {
        t.line("cell_svc_hi2 ", (services(5) << 16 | services(4)) as u64);
    }
    lines!(t,
        "cell_qrtr2   " pair(c.qrtr_lookup_diag.get(), c.qrtr_drop_diag.get()),
        "cell_dms_cap " c.dms_cap_diag.get(),
        "cell_pdc     " c.pdc_info.get(),
        "cell_pdc2    " c.pdc_diag2.get());
    if c.dms_band_cap.get() != 0 || c.dms_lte_bands.get() != 0 {
        lines!(t, "cell_band_gw " c.dms_band_cap.get(), "cell_band_lte" c.dms_lte_bands.get());
    }
    text(t, "cell_imei    ", &c.imei);
    text(t, "cell_iccid   ", &c.iccid);
    text(t, "cell_mcc     ", &c.mcc);
    text(t, "cell_mnc     ", &c.mnc);
    text(t, "cell_glink   ", &c.glink_other_ch);
    text(t, "cell_pdc_lbl ", &c.pdc_label);
}
fn files(t: &mut Text, f: &Files) {
    let kib = |bytes: u32| if bytes == 0 { 0 } else { (bytes >> 10).clamp(1, 0xfff) };
    lines!(t,
        "cell_rfs_pre " pair(f.flags.get() << 16 | (f.file_count.get() & 0xff) << 8 | f.runtime_hits.get() & 0xff, f.total_bytes.get()),
        "cell_rfs_src " pair(f.found_mask.get(), (f.persist_err.get() & 0xff) << 24 | kib(f.hob_part_bytes.get()) << 12 | kib(f.dhob_part_bytes.get())));
    if f.runtime_hits.get() != 0 || f.runtime_hit_mask.get() != 0 {
        t.line("cell_rfs_hit ", pair(f.runtime_hits.get(), f.runtime_hit_mask.get()));
    }
}
fn cell_diagnosis(t: &mut Text, d: &CellDiagnosis) {
    let high = (d.imei_valid.get() as u32) << 16
        | (d.hw_restricted_valid.get() as u32) << 12
        | (d.hw_restricted_mode.get() as u32 & 0xf) << 8
        | (d.offline_reason_valid.get() as u32) << 4
        | d.dms_set_mask.get() as u32 & 0xf;
    t.line("cell_dms_ext ", pair(high, (d.offline_reason.get() as u32) << 16 | d.miss_total.get() & 0xffff));
    let numbered = |t: &mut Text, key: &str, i: usize, spaces: &str| {
        t.str(key);
        t.byte(b'0' + i as u8);
        t.str(spaces);
    };
    for (i, miss) in d.misses.iter().take(d.miss_count.get() as usize).enumerate() {
        numbered(t, "cell_miss_", i, "  ");
        t.str(if miss.is_write.get() != 0 { "W " } else { "R " });
        t.plain(characters(&miss.path));
        if t.room() > 4 {
            t.str(" x");
            t.decimal(miss.count.get().min(99) as u64);
        }
        t.byte(b'\n');
    }
    for (i, write) in d.writes.iter().take(d.wr_count.get() as usize).enumerate() {
        numbered(t, "cell_wr_", i, "    ");
        t.plain(characters(&write.name));
        if t.room() > 8 {
            t.byte(b'(');
            t.decimal(write.size.get() as u64);
            t.str("): ");
        }
        t.plain(characters(&write.snippet));
        t.byte(b'\n');
    }
}
fn firmware(t: &mut Text, f: &Firmware) {
    lines!(t,
        "fw_src       " (f.source.get() as u32) << 24
            | (f.matched_entry.get() as u32) << 16
            | (f.allow_any_signed.get() as u32) << 8
            | (f.used_fallback_slot.get() as u32) << 4
            | f.loaded_lun.get() & 0xf,
        "fw_m_mdt     " f.modem_mdt.get(),
        "fw_modem_sha " f.modem.get(),
        "fw_wlan_sha  " f.wlanmdsp.get());
    text(t, "fw_label     ", &f.label);
}
fn ipa(t: &mut Text, i: &Ipa) {
    lines!(t,
        "ipa_state    " i.state.get(),
        "ipa_clk      " i.clock_active.get(),
        "ipa_reset    " i.modem_resetting.get(),
        "ipa_wda_qmi  " pair(i.wda_done.get(), i.ipa_qmi_done.get()),
        "ipa_gsi      " i.gsi_ready.get(),
        "ipa_tx_ok    " i.tx_ok.get(),
        "ipa_rx_ok    " i.rx_ok.get(),
        "ipa_errors   " i.errors.get(),
        "ipa_qmi_err  " i.last_qmi_err.get(),
        "ipa_wda_ep   " i.wda_mode.get(),
        "ipa_rpm_diag " i.rpm_diag.get(),
        "ipa_smem_reg " i.smem_reg.get(),
        "ipa_bcr      " i.bcr_val.get(),
        "ipa_loader   " i.loader_diag.get(),
        "ipa_qmi_diag " i.qmi_diag.get(),
        "ipa_hw_diag  " i.hw_diag.get(),
        "ipa_smp2p    " i.smp2p_diag.get(),
        "ipa_qmi_rx   " i.qmi_rx_diag.get(),
        "ipa_ch_rp    " i.gsi_ch_rp.get(),
        "ipa_ch_wp    " i.gsi_ch_wp.get(),
        "ipa_ev_rp    " i.gsi_ev_rp.get(),
        "ipa_ev_wp    " i.gsi_ev_wp.get(),
        "ipa_ch_state " i.gsi_ch_state.get(),
        "ipa_rx_diag  " i.gsi_rx_diag.get());
}

fn touch(t: &mut Text) {
    if let Some(p) = TOUCH_PAGE.words() {
        row(t, p, 16, &["touch_fwid   ", "touch_fwver  ", "touch_ok     ", "touch_err    ", "touch_irq_lo "]);
        lines!(t, "touch_xy     " (word(p, 21) as u64) << 16 | word(p, 22) as u64 & 0xffff, "touch_down   " word(p, 23));
    }
    if let Some(p) = TOUCH_RING.words() {
        const LIVE: u32 = 0x4556_494c;
        lines!(t,
            "touch_ring   " pair(word(p, 3), word(p, 2)),
            "touch_ring_st " pair((word(p, 1) == LIVE) as u32, word(p, 261)));
    }
}
fn display(t: &mut Text, glass: bool) {
    // SAFETY: mapped while the views say so.
    let at = |va| unsafe { Registers::at(va) };
    let engine = MDSS.mapped();
    if glass && engine {
        t.line("mdss_vig0    ", at(MDSS_VIG0).get(0x14) as u64);
    }
    if glass && MDSS_VIEW.mapped() {
        let state = at(MDSS_HW).get(0x10);
        if engine {
            let pipes = at(MDSS_CTL0).get(0xfc);
            let height = at(MDSS_DMA0).get(0xc) >> 16;
            let shown = match at(MDSS_DMA0).get(0x14) as u64 {
                SECOND_FRAMEBUFFER => 2,
                FRAMEBUFFER => 1,
                _ => 0,
            };
            t.line("mdss_header  ", pair(pipes, height << 8 | shown));
        }
        t.line("mdss_hw_fc   ", pair(state, at(MDSS_INTF1).get(0x8ac)));
    }
    if let Some(context) = MDSS_SMMU.registers() {
        let control = context.get(0);
        t.line("mdss_cb3     ", pair(control, context.get(0x58)));
    }
    let Some(p) = DISPLAY_PAGE.words().filter(|_| glass) else { return };
    lines!(t,
        "disp_flips   " word(p, 13),
        "disp_irqs    " word(p, 14),
        "disp_bl      " pair(word(p, 443), word(p, 444)),
        "mdss_zc      " pair(word(p, 441), word(p, 442)),
        // The beam, 16 bits each: writes with none to read (high), waits for it that ran out
        // (middle), prints let go while it was on their rows (low).
        "disp_beam    " pair(word(p, 445) & 0xffff, word(p, 446) << 16 | word(p, 447) & 0xffff),
        "disp_scan    " word(p, 448),
        "disp_cnt_en  " word(p, 449));
    if cfg!(fogona_gpu_rate_diag) {
        if let Some(values) = sample::<14>(p, 452) {
            const KEYS: [&str; 14] = [
                "flip_panel ", "flip_done ", "flip_irq ", "flip_one ", "flip_two ", "flip_many ", "flip_gap ", "flip_missed ",
                "flip_wait_us ", "flip_timed ", "flip_early ", "flip_normal ", "flip_late ", "flip_stall ",
            ];
            for (key, value) in KEYS.iter().zip(values) {
                t.line(key, value as u64);
            }
        }
    }
}
/// The Open Runtime's log, a ring of text: as many of its newest bytes as still fit.
fn open_log(t: &mut Text) {
    const MAGIC: u32 = 0x474f_4c4f;
    const BYTES: u32 = 4096 - 8;
    let Some(p) = OPEN_LOG.words() else { return };
    let (magic, written) = (word(p, 0), word(p, 1));
    lines!(t, "open_log_mag " magic, "open_log_wr  " written);
    if magic != MAGIC || written == 0 {
        return;
    }
    t.str("--- open log ---\n");
    let ring = p.0.cast::<u8>().wrapping_add(8);
    for i in written - written.min(BYTES).min(t.room() as u32)..written {
        let c = unsafe { ring.add((i % BYTES) as usize).read_volatile() };
        t.byte(if (0x20..0x7f).contains(&c) || c == b'\n' { c } else { b'.' });
    }
    t.byte(b'\n');
}

/// Request WIFI: how the wireless did since the phone started, and its last sixteen events.
pub fn wifi(out: &mut [u8]) -> usize {
    let Some(w) = super::wlan() else { return 0 };
    let mut text = Text::new(out);
    let (t, all) = (&mut text, &w.wifi);
    lines!(t,
        "wifi_stage " w.stage.get(),
        "wifi_rekeys " w.wifi_rekeys.get(),
        "wifi_gtk_install_seen " all.gtk_install_seen.get(),
        "wifi_reason " w.wifi_reason.get(),
        "wifi_stop_timeouts " w.wifi_stop_failures.get());
    let scan = all.last_scan_sample.get();
    lines!(t,
        "wifi_scan_time_valid " scan & 0xff,
        "wifi_scan_results " scan >> 8 & 0xff,
        "wifi_scan_ms " scan >> 16 & 0xffff,
        "wifi_scan_visit_samples " scan >> 32 & 0xffff,
        "wifi_scan_visit_max_ms " scan >> 48,
        "wifi_scan_ok " all.scan_ok.get(),
        "wifi_scan_fail " all.scan_fail.get(),
        "wifi_link_lost " all.link_lost.get(),
        "wifi_auth_fail " all.auth_fail.get(),
        "wifi_dhcp_ok " all.dhcp_ok.get(),
        "wifi_dhcp_fail " all.dhcp_fail.get(),
        "wifi_transport_lost " all.transport_lost.get(),
        "wifi_beacons " all.beacons.get(),
        "wifi_tx_submitted " all.tx_submitted.get(),
        "wifi_tx_busy " all.tx_busy.get(),
        "wifi_tx_no_ack " all.tx_no_ack.get(),
        "wifi_rx_delivered " all.rx_delivered.get(),
        "wifi_rx_wpa2_ccmp_confirmed " all.rx_wpa2_ccmp_confirmed.get(),
        "wifi_rx_wpa2_unclassified " all.rx_wpa2_unclassified.get(),
        "wifi_rx_wpa2_rejected " all.rx_wpa2_rejected.get(),
        "wifi_rx_queue_full " all.rx_queue_full.get(),
        "wifi_tx_slots " all.tx_slots.get(),
        "wifi_assoc_fail " all.assoc_fail.get(),
        "wifi_eapol_m1 " all.eapol_m1.get(),
        "wifi_eapol_ok " all.eapol_ok.get(),
        "wifi_eapol_fail " all.eapol_fail.get(),
        "wifi_peer_disconnect " all.peer_disconnect.get(),
        "wifi_kickout " all.kickout.get(),
        "wifi_key_install_fail " all.key_install_fail.get());
    let link = all.link_sample.get();
    lines!(t,
        "wifi_channel " link & 0xff,
        "wifi_signal_dbm_magnitude " link >> 8 & 0xff,
        "wifi_keepalive_capability " all.keepalive_capability.get(),
        "wifi_keepalive_submissions " all.keepalive_submissions.get(),
        "wifi_keepalive_interval " all.keepalive_interval.get(),
        "modem_state_changes " w.modem_changes.get());
    let head = w.wifi_head.get();
    for n in head - head.min(16)..head {
        let event = &w.wifi_events[n as usize % 16];
        lines!(t, "wifi_event_ms " event.ms.get(), "wifi_event_code_detail " pair(event.code.get(), event.detail.get()));
    }
    text.len()
}
