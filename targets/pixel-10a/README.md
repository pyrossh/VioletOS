# Google Pixel 10a

**Experimental. This port has never run on a real phone.** It starts, shows Home and answers to touch in [an emulator of the Pixel 10a](emulator/README.md) that was written for it from the same public descriptions as the drivers, so a mistake in those would be in both. Treat the first start on a phone as a test of the port, on a phone you can afford to lose.

The Pixel 10a (`stallion`) has Google's Tensor G4 (`zumapro`): eight 64-bit processors, 8 GB of memory and a 1080 × 2424 panel.

| Part | State |
| --- | --- |
| Processors | All eight: services on an A720, the app in front on the X4 |
| Screen | Yes, with brightness. VioletOS' 720 × 1600 picture is enlarged one and a half times; the 24 rows left over are above it |
| Touch (FocalTech FT3683U) | Yes, up to ten fingers; one of them points |
| Power and volume keys | Yes |
| Switching off | Yes, through the phone's firmware. A system that cannot go on says so in the log and restarts the phone |
| Battery (MAX77779) | Read only: how full, how warm, whether it charges. At 60 °C, if the gauge tells one, VioletOS switches the phone off |
| Charging | Not controlled: the charger goes on as the bootloader left it |
| Clock | Read once at the start, never set |
| Storage | **Memory only.** Apps, files, settings and the passcode are gone after a restart |
| Wi-Fi, Bluetooth, mobile network, sound, vibration, cameras, GPU, fingerprint, NFC, GPS, USB | No ([What is missing](#what-is-missing)) |

## Build

```sh
python3 targets/pixel-10a/build.py              # build/sel4/pixel/boot.img, about 19 MB
python3 targets/pixel-10a/build.py --skip-apps  # keep the apps built before
```

It needs what the other seL4 targets need ([main README](../../README.md)) and nothing from Google. Ladybird and Bitchat are left out, since there is no network.

## Try it

Without a phone, in a window on a Mac: [emulator/](emulator/README.md).

On a phone, the image is started from the phone's memory with `fastboot boot`: nothing is flashed, nothing VioletOS keeps is written to the phone's own storage, and the next restart brings Android back.

1. **Unlocking the bootloader erases the phone.** Copy off what you need first. Then, in Android, turn on Developer options › OEM unlocking and run `adb reboot bootloader` and `fastboot flashing unlock`. (Some phones sold by a carrier cannot be unlocked.)
2. `fastboot boot build/sel4/pixel/boot.img`
3. The loader writes what it does over the bootloader's picture:

   | On the screen | What is done |
   | --- | --- |
   | `VIOLETOS` | The bootloader started the image |
   | `1 PHONE AND MEMORY OK` | This is a Pixel 10a, and the memory VioletOS uses is there and free |
   | `2 TOUCH IS ON`, or a red `2 NO TOUCH` and why | The touchscreen's supplies and reset. The phone starts either way |
   | `3 SYSTEM LOADED` | The image arrived undamaged and is in its place |
   | `4 EIGHT PROCESSORS, STARTING THE KERNEL` | seL4 is next, then Home |

To switch it off, press the power key twice quickly and hold **Power off**. If it hangs, hold the power key until the phone restarts, which can take [up to a minute](https://support.google.com/pixelphone/answer/7374159); with Volume Down held as well it goes to fastboot.

Keep to this:

- **Do not leave it alone on a charger.** Android lowers the current for a battery that is hot or cold; VioletOS only looks, and switches off.
- **Do not flash the image.** It has no verified-boot footer on purpose, and a version for a slot should come after one that is known to start. Never flash `vbmeta`, the bootloader, the radio, `devinfo`, `efs` or `persist` for this, and never lock the bootloader again with anything but Google's own system on the phone: that can leave a phone that starts nothing.

## If it does not start

A red `STOPPED: …` names what was not as expected, and the phone restarts after 30 seconds. Everything the loader, the kernel and the supervisor say is also written to the part of memory Android keeps its own last words in. Let the phone start Android and fetch it before the next restart:

```sh
adb bugreport pixel.zip                              # "LAST KMSG" in it
adb shell cat /sys/fs/pstore/console-ramoops-0       # the same alone; may need root
```

| Seen | Likely |
| --- | --- |
| `fastboot` refuses the image, or Android starts at once | The bootloader. [silo-phone](https://github.com/leanplusplus/silo-phone) starts its own image on a Pixel 10a this way, but a relative of this phone, the Pixel 9 Pro XL, [is said not to](https://github.com/luisyr1/komodo-postmarketos) |
| Nothing but the bootloader's picture, or a dark screen | The loader did not run, or found no picture to write on. The log says which |
| `the image was damaged on its way here` | The bootloader wrote into it. One place [is known](https://github.com/SimplyLuma/linux/commit/05fdba3), and `loader/link.ld` leaves it free |
| `… is taken by …`, `no memory for …` | Another bootloader version reserves other memory. `memory.rs` holds the places |
| `(AN ACCESS WAS REFUSED …)` under a step | A register that step uses is not where or what it was taken for. The phone goes on without that access |
| `4 …`, then nothing, or a restart after some seconds | The kernel or the supervisor. The log's last lines say how far it came, and `halting (…)` where and why the kernel stopped. If they say `home: shown`, the system runs and only the display (`dpu.rs`) does not |

## What is missing

All of it needs a phone to try on. Beyond that:

- **Wi-Fi and Bluetooth** (BCM4383), **the mobile network** (Exynos 5400) and **sound** (through a processor of its own, the AoC) start with closed firmware from Google's factory image, which this repository does not carry, and each needs a driver as large as VioletOS' largest. Sound also needs the tuning of the speakers' amplifiers, without which a speaker can be damaged. On the Moto phones the owner extracts such files; the same would do here.
- **The GPU** (Mali-G715) starts with closed firmware too, and **the cameras** need a driver for each sensor and for the image processors behind them. VioletOS draws everything without a GPU.
- **The phone's storage** (UFS): possible without firmware. It is left out until the rest is known to work, because a mistake there costs the owner's data and not only a restart.
- **USB, vibration, NFC, the fingerprint reader and the sensors**: not started. USB would bring the log to a computer while the phone runs, and is the one to do first.
- **Sleep.** With the screen off the processors only wait, so the battery will not last as it does under Android. There is no control of clocks and voltages either: they stay as the bootloader set them.

## How it fits together

`fastboot boot` hands the image to the bootloader, which starts it in Linux's place, with the phone's device tree. [loader/](loader/main.rs) checks both, prepares what services may not touch (the touchscreen's supplies, clock gates, the clock), and starts seL4 on every processor. The kernel ([kernel.py](kernel.py), [board.dts](board.dts)) is seL4 17.0.0 with [kernel.patch](kernel.patch). The supervisor and the services are the ones every phone has, built with `VIOLET_PIXEL`; [pixel_supervisor.h](pixel_supervisor.h) and [pixel_devices.h](pixel_devices.h) give each service the registers it drives and no others.

| Files | Service |
| --- | --- |
| `panel.rs`, `dpu.rs`, `flips.rs`, `scale.rs` | Display: the picture enlarged into one of two buffers, shown at the panel's own pace |
| `touch.rs`, `ft3683.rs`, `spi.rs` | Touch |
| `power.rs`, `battery.rs`, `i2c.rs`, `keys.rs`, `poweroff.c` | Power |
| `audio.rs` | Audio: only the volume keys |
| `ramdisk.rs`, `volume.rs` | Storage: half a gigabyte of memory |
| `radio.rs` | Radio: always offline |
| `memory.rs`, `fdt.rs`, `acpm.rs`, `touch_power.rs`, `rtc.rs` | The loader: the memory map, the device tree, the power chip |

Every driver reaches its registers through one trait ([regs.rs](regs.rs)), so [tests/integration/scenarios/pixel.rs](../../tests/integration/scenarios/pixel.rs) runs the shipped code against models of the chips on the computer. It also compares the addresses that the loader, the supervisor and the drivers each write down.

`kernel.patch` also mends a mistake in seL4 itself. `ipi_send_target` in `src/arch/arm/machine/gic_v3.c` clears its list of processors inside the loop that fills it, so a message never reaches a processor whose group has a higher number than the processor itself, and the kernel then waits for it forever. Here that is four of the eight, since the loader numbers them in an order of its own (`PROCESSORS` in `loader/main.rs`).

## Where the numbers come from

Addresses, registers and their meaning are facts read from the sources below and written anew here. None of their code is in this repository: most of it is under the GPL, and VioletOS is not. (Only [emulator/](emulator/README.md#licence) is, because its model of the phone is built into QEMU. It has none of their code either.)

- **The device tree and the kernel's drivers** Google publishes for the Tensor G4: [device trees](https://android.googlesource.com/kernel/devices/google/zumapro/), [the 9a's board](https://android.googlesource.com/kernel/devices/google/tegu/), [display](https://android.googlesource.com/kernel/google-modules/display/samsung/), [touch](https://android.googlesource.com/kernel/google-modules/touch/focaltech_touch/), [power controller and chip](https://android.googlesource.com/kernel/google-modules/soc/gs/).
- **How the 10a differs from the 9a**, and what was seen on a real one: [omamobile's notes](https://github.com/omamobile/omamobile/pull/1184), and [a log of a real Pixel 10a's start](https://github.com/user-attachments/files/26271600/Kernel.crash.2790969f0483.txt) (its memory, processors, interrupt controller and clock).
- **Starting a Pixel without Linux**: [silo-phone](https://github.com/leanplusplus/silo-phone) (a real 10a), [pixelboot](https://github.com/stupidmicrowave/hackios-pixel7pro/blob/main/pixelboot/README.md) (a 7 Pro).
- **The battery's chips**: [linux-omarchy-mobile](https://github.com/derekross/linux-omarchy-mobile).
