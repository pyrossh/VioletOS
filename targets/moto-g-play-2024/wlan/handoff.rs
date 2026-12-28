//! The page the loader, Radio and the supervisor share at 0xc6802000: what the loader staged, how
//! Wi-Fi, the modem and sound do, and what USB shows of it (usb_status.rs). "0-7: a" says that the
//! bits 0 to 7 of a word are a.
#![allow(dead_code)]
use super::shared::Shared;
use core::mem::offset_of;

/// The loader prepared everything; Radio may go on.
pub const PREPARED: u32 = 0x5052_4550;
pub const READY: u32 = 0x574c_414e;
/// Every service was started again, but the modem, the DSP and the power processor were not.
/// Their queues stand where the earlier Radio left them, so this one sends them nothing: opening
/// the power processor's link a second time stops the whole phone. They come back with a restart
/// of the phone.
pub const LEFT: u32 = 0x5446_454c;

type U8 = Shared<u8>;
type U16 = Shared<u16>;
type U32 = Shared<u32>;
type U64 = Shared<u64>;

#[repr(C)]
pub struct Handoff {
    pub ready: U32,
    pub stage: U32,
    pub detail: U64,
    /// The firmware's pieces: offset and size.
    pub blobs: [[U32; 2]; 4],
    pub efs_bytes: [U32; 3],
    pub seed: [U8; 64],
    pub last_event: [U8; 64],
    pub poll_enter: U32,
    pub poll_exit: U32,
    pub modem_sampled: U32,
    pub modem_state: U32,
    pub modem_changes: U32,
    pub audio_blocks: U32,
    pub audio_frames: U32,
    pub audio_errors: U32,
    pub audio_peak: U32,
    pub audio_volume: U32,
    pub codec_ready: U32,
    pub jack_sample: U32,
    pub headphone_on: U32,
    pub hp_wcd_irq: U32,
    pub hp_lane: U32,
    pub mic_frames: U32,
    pub mic_error: U32,
    pub mic_peak: U32,
    pub mic_mode: U32,
    pub audio_request: U32,
    pub audio_serial: U32,
    pub mic_lane: U32,
    pub mic_band: [U32; 6],
    pub wifi_head: U32,
    pub wifi_rekeys: U32,
    pub wifi_reason: U32,
    pub wifi_stop_failures: U32,
    pub wifi_events: [WifiEvent; 16],
    rest: U32,
    /// The loader left the audio DSP's link as `dsp` says.
    pub dsp_ready: U32,
    after_dsp_ready: U32,
    pub dsp: Dsp,
    after_dsp: [U8; 216],
    pub wifi: Wifi,
    pub firmware: Firmware,
    pub crash: Crash,
    pub cell: Cell,
    after_cell: [U8; 104],
    pub ipa: Ipa,
    /// The request for the GPU's supply votes, and Radio's answer (gpu_votes.rs).
    after_ipa: [U8; 20],
    pub votes_wanted: U32,
    pub votes: Votes,
    pub files: Files,
    pub cell_diagnosis: CellDiagnosis,
    end: [U8; 0],
}
#[repr(C)]
pub struct WifiEvent {
    pub ms: U32,
    pub code: U32,
    pub detail: U32,
}
/// The queues to the audio DSP, and what the loader has of it already.
#[repr(C)]
pub struct Dsp {
    /// Four words: how far each side has read and written.
    pub places: U64,
    pub send: Queue,
    pub receive: Queue,
    /// The commands' channel there, and the sound's memory by the DSP's number for it.
    pub channel: U32,
    pub sound: U32,
    /// Messages it takes, by its numbers for them.
    pub offers: U32,
    pub offer: [U32; 32],
    /// The channels it opened for its programs' questions and requests.
    pub questions: U32,
    pub requests: U32,
    /// All channels it opened: number and length of the name, and the name's beginning.
    pub seen: U32,
    pub seen_length: [U32; 8],
    pub seen_name: [[U32; 8]; 2],
}
pub const DSP_READY: u32 = 0x3141_4746;
#[repr(C)]
pub struct Queue {
    pub at: U64,
    pub bytes: U32,
    rest: U32,
}
/// Counted since the phone started.
#[repr(C)]
pub struct Wifi {
    pub scan_ok: U32,
    pub scan_fail: U32,
    pub link_lost: U32,
    pub auth_fail: U32,
    pub dhcp_ok: U32,
    pub dhcp_fail: U32,
    pub transport_lost: U32,
    pub beacons: U32,
    pub tx_submitted: U32,
    pub tx_busy: U32,
    pub tx_no_ack: U32,
    pub rx_delivered: U32,
    pub rx_queue_full: U32,
    pub tx_slots: U32,
    pub assoc_fail: U32,
    pub eapol_m1: U32,
    pub eapol_ok: U32,
    pub eapol_fail: U32,
    pub peer_disconnect: U32,
    pub kickout: U32,
    pub key_install_fail: U32,
    pub keepalive_capability: U32,
    pub keepalive_submissions: U32,
    pub keepalive_interval: U32,
    pub link_sample: U32,
    /// The last scan in one word: valid (8 bits), results (8), and in 16 bits each its time in
    /// ms, the visits it was measured by and the longest of them (wifi/scan.rs).
    pub last_scan_sample: U64,
    pub gtk_install_seen: U32,
    pub rx_wpa2_ccmp_confirmed: U32,
    pub rx_wpa2_unclassified: U32,
    pub rx_wpa2_rejected: U32,
}
/// The modem's firmware: where it came from, and the first four bytes of its digests.
#[repr(C)]
pub struct Firmware {
    pub magic: U32,
    /// 1: in the image, 2: the phone's own, 3: that of its other slot.
    pub source: U8,
    /// Which entry of the manifest matched; -1: none.
    pub matched_entry: U8,
    pub allow_any_signed: U8,
    pub used_fallback_slot: U8,
    pub loaded_lun: U32,
    pub modem_mdt: U32,
    pub modem: U32,
    pub wlanmdsp: U32,
    pub label: [U8; 23],
    /// The loader found this image in an unmarked active slot; without the magic too.
    pub slot_trial: U8,
}
pub const FIRMWARE: u32 = 0x4657_4931;
#[repr(C)]
pub struct Crash {
    pub magic: U32,
    /// What is known of it (modem/crash.rs).
    pub flags: U32,
    pub smem611_len: U32,
    pub uptime_ms: U32,
    pub smem421: [U8; 88],
    pub smem611: [U8; 232],
}
pub const CRASH: u32 = 0x4352_5348;
/// The mobile network and the modem's programs, as driver/show.rs writes it.
#[repr(C)]
pub struct Cell {
    pub magic: U32,
    pub state: U32,
    /// 0-7: the card, 8-15: its program, 16-19: an error, 20-23: a lock on it, 24-31: the program's
    /// kind.
    pub sim_state: U32,
    /// 0-7: the modem's mode, 8-15: how often it did not go online, 16-31: the last error of that.
    pub dms_mode: U32,
    pub nas_reg: U32,
    pub rat: U32,
    pub rsrp_dbm: U32,
    pub signal_bars: U32,
    /// 1: IPv4, 2: IPv6.
    pub wds_up: U32,
    pub ipv4_addr: U32,
    /// Its settings. 0-15: how many it has, 16: one is chosen, 17-18: told, 19-20: taken, 21-23:
    /// how they were chosen, 24-31: an error.
    pub pdc_info: U32,
    /// 0-6: what is known, 8-16: which services are there, 17-19: packets that found no room,
    /// 20-23: the last error, 24-31: rooms the modem has free.
    pub flags: U32,
    /// 0-15: messages from the modem, 16-31: to it.
    pub tx_rx: U32,
    pub last_wds_err: U32,
    /// 0-7: files it wrote, 8-19: blocks of Wi-Fi's program, 20: all of them went, 21: they began,
    /// 22-26: how far Wi-Fi's firmware is, 27-31: its restarts, and packets dropped.
    pub tftp_rw_files: U32,
    /// 0-15: the bytes in those files, 16-21: which ones it wrote, 22-27: which it did not find,
    /// 28-31: how often it did not find one.
    pub tftp_rw_bytes: U32,
    pub memshare_non1: U32,
    pub qrtr_services_seen: U32,
    pub qrtr_del_seen: U32,
    pub glink_cont_frames: U32,
    pub imei: [U8; 16],
    pub iccid: [U8; 24],
    pub mcc: [U8; 4],
    pub mnc: [U8; 4],
    pub crash_reason: [U8; 128],
    pub qrtr_svc_mask_lo: U64,
    pub qrtr_extra_svcs: [U16; 6],
    /// 0-15: the last port that nobody has, 16-23: how often, 24-31: channels for others.
    pub qrtr_drop_diag: U32,
    /// 0-15: the last service that was looked for, 16-31: how often.
    pub qrtr_lookup_diag: U32,
    /// 0-7: files it opened, a bit each, 8-15: the last question, 16-23: reads and writes, 24-31:
    /// refused.
    pub rmtfs_diag: U32,
    /// 0-7: how often it got memory, 8-15 and 16-23: for whom, 24-31: how often it asked how much.
    pub memshare_diag: U32,
    pub memshare_last_bytes: U32,
    /// 0-14: the state it is in, 15: known, 16-22: what its cards can do, 23: known, 24-27: what
    /// its data can, 28-31: kinds of networks.
    pub dms_cap_diag: U32,
    pub glink_other_ch: [U8; 16],
    pub pdc_label: [U8; 32],
    pub dms_band_cap: U64,
    pub dms_lte_bands: U64,
    /// 0-7 and 8-15: errors of the choice for software and hardware, 16-21: how far those are,
    /// 24-31: settings for the hardware.
    pub pdc_diag2: U32,
    pub mtu: U32,
    /// 0-7: RSSI in dBm, 8-15: RSRQ in dB, 16-31: the noise distance in tenths of a dB, all signed.
    pub rf_qual_diag: U32,
    /// 0-15: the band, 16-31: the modem's number for it.
    pub lte_band_info: U32,
    /// 0-7: its width in tenths of a MHz, 8: the band is known, 9: the speeds are.
    pub lte_bw_flags: U32,
    pub lte_earfcn: U32,
    pub wds_cur_tx_bps: U32,
    pub wds_cur_rx_bps: U32,
    pub wds_max_tx_bps: U32,
    pub wds_max_rx_bps: U32,
}
pub const CELL: u32 = 0x4c4c_4543;
/// The way of mobile packets (modem/data). Four rings: 0 packets to the modem, 1 commands, 2 what
/// has no way, 3 packets from the modem.
#[repr(C)]
pub struct Ipa {
    pub magic: U32,
    /// 1: waits for its clock, 2: set up, 3: speaks with the modem, 4: packets go.
    pub state: U32,
    pub clock_active: U32,
    pub modem_resetting: U32,
    pub wda_done: U32,
    pub ipa_qmi_done: U32,
    pub gsi_ready: U32,
    pub tx_ok: U32,
    pub rx_ok: U32,
    pub errors: U32,
    /// 0-15: the last error of the modem's driver, 16-31: of its data service.
    pub last_qmi_err: U32,
    /// The end it told the modem of. 0-15: its number, 16-31: its kind.
    pub wda_mode: U32,
    /// What the power processor said to each vote (rpm.rs).
    pub rpm_diag: U32,
    /// Registers: where its memory is and how much, and what it has to be compatible with.
    pub smem_reg: U32,
    pub bcr_val: U32,
    /// What the loader found of its memory's tables and its firmware. Radio leaves it as it is.
    pub loader_diag: U32,
    /// 0-7: the service that is its driver, 8-15: what is agreed on, 16-19: the modem's rings that
    /// run, 20-23: Radio's, 24-31: the last step of its setting up.
    pub qmi_diag: U32,
    /// 0-15: an error of the rings, 16-19: its own processor's answer, 20-23: that one's state,
    /// 24-31: interrupts.
    pub hw_diag: U32,
    /// The bits about its clock. 0-15: the modem's, 16-31: Radio's.
    pub smp2p_diag: U32,
    /// 0-7: what the modem's driver said, 8-15: how often, 16-31: the port that wants to hear.
    pub qmi_rx_diag: U32,
    /// A byte for each ring: how far the hardware read it and may read it, and the same of its
    /// events. 0xfe: not there, 0xff: beyond its end.
    pub gsi_ch_rp: U32,
    pub gsi_ch_wp: U32,
    pub gsi_ev_rp: U32,
    pub gsi_ev_wp: U32,
    /// Four bits each: 0-15 the rings' states, 16-31 their events'.
    pub gsi_ch_state: U32,
    /// Places the hardware is done with, a byte each: 0-7 commands, 8-15 packets from the modem,
    /// 16-23 others, 24-31 packets to it.
    pub gsi_rx_diag: U32,
}
pub const IPA: u32 = 0x4150_4946;
/// Radio's answer about the GPU's supply (gpu_votes.rs): an even serial when it is whole.
#[repr(C)]
pub struct Votes {
    pub magic: U32,
    pub version: U32,
    pub size: U32,
    pub serial: U32,
    pub status: U32,
    pub tries: U32,
    pub frequency: U64,
    pub sent: [Vote; 4],
}
pub const VOTES: u32 = 0x3356_5447;
pub const VOTES_VERSION: u32 = 3;
#[repr(C)]
pub struct Vote {
    pub sequence: U32,
    pub status: U32,
    pub begin: U64,
    pub end: U64,
}
/// The files the loader found for the modem.
#[repr(C)]
pub struct Files {
    pub magic: U32,
    pub flags: U32,
    pub persist_err: U32,
    pub file_count: U32,
    pub total_bytes: U32,
    pub hob_part_bytes: U32,
    pub dhob_part_bytes: U32,
    pub found_mask: U32,
    pub runtime_hits: U32,
    pub runtime_hit_mask: U32,
    pub files: [File; 16],
}
pub const FILES: u32 = 0x5246_5331;
#[repr(C)]
pub struct File {
    pub path: [U8; 48],
    pub offset: U32,
    pub size: U32,
    pub source: U8,
    reserved: [U8; 3],
}
#[repr(C)]
pub struct CellDiagnosis {
    pub magic: U32,
    pub offline_reason: U16,
    pub offline_reason_valid: U8,
    pub hw_restricted_mode: U8,
    pub hw_restricted_valid: U8,
    pub imei_valid: U8,
    pub dms_set_mask: U8,
    pub miss_count: U8,
    pub miss_total: U32,
    pub wr_count: U8,
    reserved: [U8; 3],
    pub misses: [Miss; 8],
    pub writes: [Write; 4],
    pub mmi_smem_status: U32,
    pub mmi_smem_rev: U32,
    pub mmi_smem_radio: U32,
    pub mmi_smem_dev: [U8; 16],
}
pub const CELL_DIAGNOSIS: u32 = 0x4344_4941;
/// A file the modem asked for and did not get.
#[repr(C)]
pub struct Miss {
    pub path: [U8; 40],
    pub count: U16,
    pub is_write: U8,
    pub kind: U8,
}
/// A file it wrote: the beginning of what is in it.
#[repr(C)]
pub struct Write {
    pub name: [U8; 22],
    pub size: U16,
    pub snippet: [U8; 72],
}

const _: () = {
    assert!(offset_of!(Handoff, dsp_ready) == 512 && offset_of!(Handoff, dsp) == 520);
    assert!(offset_of!(Dsp, channel) == 40 && size_of::<Dsp>() == 288);
    assert!(offset_of!(Handoff, wifi) == 1024);
    assert!(offset_of!(Handoff, firmware) == 1152 && size_of::<Firmware>() == 48);
    assert!(offset_of!(Handoff, crash) == 1200);
    assert!(offset_of!(Handoff, cell) == 1536);
    assert!(offset_of!(Handoff, ipa) == 2048);
    assert!(offset_of!(Handoff, votes_wanted) == 2172 && size_of::<Votes>() == 128);
    assert!(offset_of!(Handoff, files) == 2304);
    assert!(offset_of!(Handoff, cell_diagnosis) == 3304);
    assert!(offset_of!(Handoff, end) <= 4096);
};
