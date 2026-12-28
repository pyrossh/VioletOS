//! The page the loader, Radio and the supervisor share at 0xc6802000, as memory.h and
//! qmi_cellular.h describe it for the C that writes it: what the loader staged, how Wi-Fi, the
//! modem and sound do, and what USB shows of it (usb_status.rs).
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
    /// The loader left the audio DSP's link as `dsp` says (audio_glink.h FgAudioLink).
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
    /// The request for the GPU's supply votes, and Radio's answer (gpu_votes.h).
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
    /// ms, the visits it was measured by and the longest of them (scan_timing.h).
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
    pub flags: U32,
    pub smem611_len: U32,
    pub uptime_ms: U32,
    pub smem421: [U8; 88],
    pub smem611: [U8; 232],
}
pub const CRASH: u32 = 0x4352_5348;
/// The mobile network (what is packed into which bits: qmi_cellular.h).
#[repr(C)]
pub struct Cell {
    pub magic: U32,
    pub state: U32,
    pub sim_state: U32,
    pub dms_mode: U32,
    pub nas_reg: U32,
    pub rat: U32,
    pub rsrp_dbm: U32,
    pub signal_bars: U32,
    pub wds_up: U32,
    pub ipv4_addr: U32,
    pub pdc_info: U32,
    pub flags: U32,
    pub tx_rx: U32,
    pub last_wds_err: U32,
    pub tftp_rw_files: U32,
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
    pub qrtr_drop_diag: U32,
    pub qrtr_lookup_diag: U32,
    pub rmtfs_diag: U32,
    pub memshare_diag: U32,
    pub memshare_last_bytes: U32,
    pub dms_cap_diag: U32,
    pub glink_other_ch: [U8; 16],
    pub pdc_label: [U8; 32],
    pub dms_band_cap: U64,
    pub dms_lte_bands: U64,
    pub pdc_diag2: U32,
    pub mtu: U32,
    pub rf_qual_diag: U32,
    pub lte_band_info: U32,
    pub lte_bw_flags: U32,
    pub lte_earfcn: U32,
    pub wds_cur_tx_bps: U32,
    pub wds_cur_rx_bps: U32,
    pub wds_max_tx_bps: U32,
    pub wds_max_rx_bps: U32,
}
pub const CELL: u32 = 0x4c4c_4543;
/// The modem's own way to memory (ipa_gsi.c; the words' bits: memory.h).
#[repr(C)]
pub struct Ipa {
    pub magic: U32,
    pub state: U32,
    pub clock_active: U32,
    pub modem_resetting: U32,
    pub wda_done: U32,
    pub ipa_qmi_done: U32,
    pub gsi_ready: U32,
    pub tx_ok: U32,
    pub rx_ok: U32,
    pub errors: U32,
    pub last_qmi_err: U32,
    pub wda_mode: U32,
    pub rpm_diag: U32,
    pub smem_reg: U32,
    pub bcr_val: U32,
    pub loader_diag: U32,
    pub qmi_diag: U32,
    pub hw_diag: U32,
    pub smp2p_diag: U32,
    pub qmi_rx_diag: U32,
    pub gsi_ch_rp: U32,
    pub gsi_ch_wp: U32,
    pub gsi_ev_rp: U32,
    pub gsi_ev_wp: U32,
    pub gsi_ch_state: U32,
    pub gsi_rx_diag: U32,
}
pub const IPA: u32 = 0x4150_4946;
/// Radio's answer about the GPU's supply (gpu_votes.h): an even serial when it is whole.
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
