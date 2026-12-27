//! Clocks, power and pins that Audio and Camera ask the supervisor to switch, for the registers
//! are shared. From Motorola's ellis kernel. A request names the items to change; the answer
//! says which of them the hardware shows as done, and its registers either way.

use super::connectivity::comes;
use super::{APMIXED, GPIO, INFRA, MMSYS, SMI, SPM, TOP};

pub type Survey = [u32; 10];

/// Audio (the clock tables of clk-mt6765.c, AudDrv_Clk_On, the ellis pinctrl overlay): 1 the
/// clocks (infra audio and 26 MHz gates, audio_sel at 26 MHz, aud_intbus_sel at syspll1_d4),
/// 2 the headphone link's pins (GPIO 136, 138, 139, mode 1), 4 the speaker's (I2S3 on GPIO
/// 17-20, mode 6, and I2C0's gate), 8 the microphone link's (GPIO 140, 142, 143, mode 1).
pub fn audio(want: u32) -> (u32, Survey) {
    let mut done = 0;
    if want & 1 != 0 {
        INFRA.write(0x8c, 1 << 25); // ifr_audio
        INFRA.write(0xa8, 1 << 4); // ifr_audio26m
        TOP.write(0x78, 3 << 24 | 1 << 31); // audio_sel: clk26m, on
        TOP.write(0x04, 1 << 15);
        TOP.write(0x88, 3 | 1 << 7); // aud_intbus_sel: cleared, on
        TOP.write(0x84, 1); // syspll1_d4
        TOP.write(0x04, 1 << 16);
        if INFRA.get(0x94) & 1 << 25 == 0 && INFRA.get(0xac) & 1 << 4 == 0 {
            done |= 1;
        }
    }
    if want & 2 != 0 {
        GPIO.change(0x410, 0xff0f, 0x1101);
        done |= 2;
    }
    if want & 8 != 0 {
        GPIO.change(0x410, 0xff0f_0000, 0x1101_0000);
        done |= 8;
    }
    if want & 4 != 0 {
        GPIO.change(0x320, 0xf_fff0, 0x6_6660);
        INFRA.write(0x84, 1 << 11); // ifr_i2c_ap
        if INFRA.get(0x90) & 1 << 11 == 0 {
            done |= 4;
        }
    }
    let survey = [
        INFRA.get(0x90),
        INFRA.get(0x94),
        INFRA.get(0xac),
        TOP.get(0x70),
        TOP.get(0x80),
        GPIO.get(0x320),
        GPIO.get(0x3a0),
        GPIO.get(0x3b0),
        GPIO.get(0x410),
        0x4155_5031, // "AUP1"
    ];
    (done, survey)
}

/// A pin's four mode bits: the register and the shift.
fn mode_of(pin: u32) -> (usize, u32) {
    (0x300 + 0x10 * (pin / 8) as usize, pin % 8 * 4)
}
fn pin_mode(pin: u32, mode: u32) {
    let (register, shift) = mode_of(pin);
    GPIO.change(register, 0xf << shift, mode << shift);
}
/// A pin as an output, by the registers that only set or clear bits.
fn pin_out(pin: u32, high: bool) {
    let (register, shift) = mode_of(pin);
    let (bank, bit) = (0x10 * (pin / 32) as usize, 1 << (pin % 32));
    GPIO.write(register + 8, 0xf << shift); // Mode 0: a plain pin.
    GPIO.write(0x100 + bank + if high { 4 } else { 8 }, bit);
    GPIO.write(bank + 4, bit); // An output.
}

/// The camera's power domain in the SPM, its two acknowledgements, and its bit in them.
const CAMERA: usize = 0x344;
const CAMERA_BIT: u32 = 1 << 25;

/// Camera (spm_mtcmos_ctrl_cam_pwr and _bus_prot in clk-mt6765-pg.c; camtg_sel at 24 MHz; the
/// ellis camera pinctrl). The low byte of `change` names the items, the next byte their new state:
///   1 the power domain and seninf_sel     2 MCLK0: camtg 24 MHz, GPIO 99
///   4 the AVDD switch (GPIO 92)           8 the rear sensor's reset (GPIO 101, high: it runs)
///   16 the front one's (GPIO 102)         32 I2C2's pins (GPIO 103, 104) and clocks
///   64 the MIPI receivers' 26 MHz gate    128 the torch (GPIO 154)
pub fn camera(change: u32) -> (u32, Survey) {
    let (which, on) = (change & 0xff, change >> 8);
    let mut done = 0;
    if which & 1 != 0 {
        if SPM.get(0) & 1 == 0 {
            SPM.write(0, 0x0b16_0001 | SPM.get(0) & 0xffff);
        }
        if if on & 1 != 0 { camera_on() } else { camera_off() } {
            done |= 1;
        }
    }
    if which & 2 != 0 {
        if on & 2 != 0 {
            TOP.write(0x58, 7 << 16 | 1 << 23); // camtg_sel: cleared, on
            TOP.write(0x54, 1 << 16); // usb20_192m_d8, 24 MHz
            TOP.write(0x04, 1 << 6);
            pin_mode(99, 1);
        } else {
            pin_out(99, false);
            TOP.write(0x54, 1 << 23);
        }
        done |= 2;
    }
    for (item, pin) in [(4, 92), (8, 101), (16, 102)] {
        if which & item != 0 {
            pin_out(pin, on & item != 0);
            done |= item;
        }
    }
    if which & 32 != 0 {
        pin_mode(103, 1);
        pin_mode(104, 1);
        INFRA.write(0x84, 1 << 11); // ifr_i2c_ap
        // I2C2 is a shared bus: its arbiter's and its IMM's clocks (ifr_i2c2a, ifr_i2c2_imm)
        // must run too.
        INFRA.write(0xa8, 1 << 23 | 1 << 24);
        if INFRA.get(0x90) & 1 << 11 == 0 && INFRA.get(0xac) & 3 << 23 == 0 {
            done |= 32;
        }
    }
    if which & 64 != 0 {
        // mipic0_26m and mipic1_26m (clk-mt6765.c GATE_APMIXED 6 and 11).
        const GATES: u32 = 1 << 6 | 1 << 11;
        APMIXED.change(0x14, GATES, if on & 64 != 0 { GATES } else { 0 });
        done |= 64;
    }
    if which & 128 != 0 {
        pin_out(154, on & 128 != 0);
        done |= 128;
    }
    (done, camera_survey())
}
fn camera_on() -> bool {
    SPM.set(CAMERA, 4); // PWR_ON
    SPM.set(CAMERA, 8); // PWR_ON_2ND
    let mut up = comes(SPM, 0x180, CAMERA_BIT, CAMERA_BIT) && comes(SPM, 0x184, CAMERA_BIT, CAMERA_BIT);
    SPM.clear(CAMERA, 16); // PWR_CLK_DIS
    SPM.clear(CAMERA, 2); // PWR_ISO
    SPM.set(CAMERA, 1); // PWR_RST_B
    // Its two memories.
    SPM.clear(CAMERA, 1 << 8);
    up = up && comes(SPM, CAMERA, 1 << 12, 0);
    SPM.clear(CAMERA, 1 << 9);
    up = up && comes(SPM, CAMERA, 1 << 13, 0);
    INFRA.write(0x2a4, 1 << 20); // The bus protection's second step,
    SMI.write(0x3c8, 1 << 3); // the SMI's clamp,
    INFRA.write(0x2ac, 1 << 19 | 1 << 21); // and its first.
    MMSYS.write(0x108, 1 << 25); // mm_smi_cam_ck: SMI larb3's bridge (gals-cam2mm)
    // seninf_sel, the sensor interfaces' clock: univpll1_d4 (312 MHz), on.
    TOP.write(0xa8, 3 << 16 | 1 << 23);
    TOP.write(0xa4, 1 << 16);
    TOP.write(0x04, 1 << 26);
    // camtm_sel, the receivers' timing clock: univpll2_d2 (208 MHz), on.
    TOP.write(0xb8, 3 << 8 | 1 << 15);
    TOP.write(0xb4, 3 << 8);
    TOP.write(0x04, 1 << 29);
    up
}
fn camera_off() -> bool {
    const PROTECTED: u32 = 1 << 19 | 1 << 21;
    INFRA.write(0x2a8, PROTECTED);
    let mut idle = comes(INFRA, 0x258, PROTECTED, PROTECTED);
    INFRA.write(0x2a0, 1 << 20);
    idle = idle && comes(INFRA, 0x228, 1 << 20, 1 << 20);
    SMI.write(0x3c4, 1 << 3);
    idle = idle && comes(SMI, 0x3c0, 1 << 3, 1 << 3);
    TOP.write(0xa4, 1 << 23); // seninf_sel off
    MMSYS.write(0x104, 1 << 25);
    TOP.write(0xb4, 1 << 15); // and camtm_sel
    SPM.set(CAMERA, 3 << 8);
    idle = idle && comes(SPM, CAMERA, 3 << 12, 3 << 12);
    SPM.set(CAMERA, 2);
    SPM.set(CAMERA, 16);
    SPM.clear(CAMERA, 1);
    SPM.clear(CAMERA, 4);
    SPM.clear(CAMERA, 8);
    idle && comes(SPM, 0x180, CAMERA_BIT, 0) && comes(SPM, 0x184, CAMERA_BIT, 0)
}
fn camera_survey() -> Survey {
    let mut survey = [0; 10];
    survey[0] = SPM.get(CAMERA);
    survey[1] = SPM.get(0x180);
    survey[2] = INFRA.get(0xac); // I2C2's arbiter and IMM
    // camtg_sel, seninf_sel, camtm_sel
    survey[3] = TOP.get(0x50) >> 16 & 0xff | (TOP.get(0xa0) >> 16 & 0xff) << 8 | (TOP.get(0xb0) >> 8 & 0xff) << 16;
    survey[4] = GPIO.get(0x3b0); // GPIO 88-95: modes
    survey[5] = GPIO.get(0x3c0); // GPIO 96-103
    survey[6] = GPIO.get(0x130); // GPIO 96-127: what they are set to
    // GPIO 96-111 as they are (SCL 103, SDA 104), and how often MCLK (99) changed in 256 reads.
    let (mut toggles, mut last) = (0, GPIO.get(0x230));
    for _ in 0..256 {
        let now = GPIO.get(0x230);
        toggles += (now ^ last) >> 3 & 1;
        last = now;
    }
    survey[7] = last & 0xffff | toggles << 16;
    survey[8] = APMIXED.get(0x14) & 0xffff | (MMSYS.get(0x100) >> 25 & 1) << 16;
    survey[9] = INFRA.get(0x258) | (SMI.get(0x3c0) & 8) << 28;
    survey
}
