//! What build.py links behind the loader, each between two labels. What an image does not have is
//! empty.
macro_rules! parts {
    ($($(#[$note:meta])* $name:ident: $from:ident..$to:ident;)*) => {$(
        $(#[$note])*
        pub fn $name() -> &'static [u8] {
            extern "C" {
                static $from: u8;
                static $to: u8;
            }
            // SAFETY: the two labels bound one part of the image, which nobody writes.
            unsafe {
                let from = &raw const $from;
                core::slice::from_raw_parts(from, &raw const $to as usize - from as usize)
            }
        }
    )*};
}
parts! {
    kernel: kernel_elf..kernel_elf_end;
    /// The supervisor.
    root: root_bin..root_bin_end;
    /// The apps, unless they come as the ramdisk (ramdisk.rs).
    apps: initfs_cpio..initfs_cpio_end;
    root_key: vrk_blob..vrk_blob_end;
    /// What the touchscreen runs.
    touch: touch_fw_blob..touch_fw_blob_end;
    /// Which builds of the phone's own firmware may run.
    manifest: fg_fw_manifest_blob..fg_fw_manifest_blob_end;
    /// Firmware that an image brings with it, packed (lz4.rs).
    modem: modem_blob..modem_blob_end;
    audio: audio_blob..audio_blob_end;
    wifi: wlan_dsp_blob..wlan_dsp_blob_end;
    /// The same, not packed; for the modem's own way to memory (ipa.rs).
    data_path: ipa_fw_blob..ipa_fw_blob_end;
    fsg: rfs_fsg_blob..rfs_fsg_blob_end;
    board: wlan_board_blob..wlan_board_blob_end;
    regdb: wlan_regdb_blob..wlan_regdb_blob_end;
    /// What the audio DSP is told to play a sound (speaker_graph.py), and the speakers' settings.
    speaker_commands: speaker_parameters..speaker_parameters_end;
    speaker_calibration: speaker_calibration..speaker_calibration_end;
    left_speaker: speaker_music_0..speaker_music_0_end;
    right_speaker: speaker_music_1..speaker_music_1_end;
    graphics_microcode: gpu_sqe_blob..gpu_sqe_blob_end;
    graphics_header: gpu_zap_mdt_blob..gpu_zap_mdt_blob_end;
    graphics_program: gpu_zap_b02_blob..gpu_zap_b02_blob_end;
    recorded_sum: vk_probe..vk_probe_end;
    recorded_triangle: vk_dynamic..vk_dynamic_end;
    neon: vk_neon..vk_neon_end;
    prism: vk_prism..vk_prism_end;
    moon: vk_moon..vk_moon_end;
    sunset: vk_sunset..vk_sunset_end;
    /// The fingerprint sensor's trusted app, packed (build.py `pack_fptz`).
    fingerprint: fp_fpc_ta_blob..fp_fpc_ta_blob_end;
}
