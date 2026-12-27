# The Pixel 10a emulator

VioletOS' [Pixel 10a port](../README.md) in a window on a Mac with Apple silicon. No phone is involved.

```sh
brew install glib pixman pkgconf ninja            # what QEMU's build needs, beside the main README's prerequisites
python3 targets/pixel-10a/emulator/build.py       # build/pixel-emulator; the first run fetches and builds QEMU
build/pixel-emulator/start                        # opens it, as a double-click on the app beside it does
```

The first run took four minutes on a busy M3 Pro; `build/pixel-emulator/work` keeps 850 MB for the next ones.

A click is a finger. **P** is the power key, the arrows up and down (or **+** and **-**) are the volume keys, **H** plugs headphones in and out. The three Wi-Fi networks lead to the Mac's internet: VIOLET LAB and GUEST WIFI are open, VIOLET HOME's password is `violet-home`. What the phone saves is in `build/pixel-emulator/data`; put that folder away, with the window closed, and the phone is new again.

## What it shows, and what it does not

The port runs as on a phone as far as it has drivers: loader, seL4, supervisor, services, screen, touch, keys, power and battery. The phone they meet is [qemu/pixel10a.c](qemu/pixel10a.c), written from the same public descriptions as the drivers, **so a mistake in those is in both, and a start here does not promise one on a phone.**

For what the port has no driver for, this phone has something virtual, in memory it shares with the Mac: Wi-Fi, a sound card with speaker, headphones and microphone, and a disk that is a file. **Sound, Wi-Fi and saving say nothing about a real Pixel 10a.** The image built for it is not the phone's, and never for one.

## Files

| File | What it is |
| --- | --- |
| `build.py` | Fetches QEMU 11.2.0 (checked against its SHA-256), builds it with the phone in it, builds VioletOS for it, and puts the app together |
| `qemu/` | The phone's model, its sound, the app's beginning, and the changes to QEMU's own files |
| `violetos.patch` | What this VioletOS has that the phone's does not. `build.py` puts it on a copy of the sources; the repository's stay as they are |
| `radio.rs`, `broadcast.patch` | Its Radio service with the virtual networks, and a change to seL4 for Apple's hypervisor |
| `phone.dts` | What the bootloader tells the loader about the phone's memory |
| `start.py`, `start.sh` | In the app: the phone's files and networks, and its apps' connections. And the command that opens the app |
| `drive.py` | Uses it without hands, for tests: `drive.py 'until 60 store: ready' 'wait 1' 'shot home'`; `--help` has the steps |

`build.py` takes the sources as they are on the disk, so it shows a change before it is committed. When it says that `violetos.patch` no longer fits, renew that in a checkout without other changes:

```sh
patch -p1 -i targets/pixel-10a/emulator/violetos.patch      # then mend by hand what it left in *.rej files
git diff > new.patch && git checkout .                      # new.patch, with the old one's first lines, replaces it
```

## Variables

`start` passes them on; so does `drive.py`.

| Variable | What it does |
| --- | --- |
| `PIXEL_DATA` | Another folder for the phone's files (default: `data` beside the app) |
| `PIXEL_QUIET=1` | Stays in the background, makes no sound, and refuses on the terminal instead of in a window |
| `PIXEL_MIC=tone` | The microphone hears a tone of 440 Hz instead of the Mac's microphone |
| `PIXEL_SOUND=FILE` | Also writes what the phone plays to a file: 16 bits, stereo, 48 kHz |
| `PIXEL_TOUCHES=1` | The log names every touch and key |
| `PIXEL_SELFTEST` | Clicks and keys for the window itself, as macOS would send them (`selftest` in the patch to `ui/cocoa.m`) |
| `PIXEL_OFF=d`, `h` or `dh` | As if the bootloader had left the chip's display part, or the part that reaches the touch screen, or both, without power |
| `VIOLET_NETWORKS` | Other virtual networks: `["CAFE", {"name": "HOME", "password": "12345678"}]` |
| `VIOLET_EMULATOR_BUNDLE` | `NAME[:TITLE]=FILE.vbdl` installs an app at the start |
| `VIOLET_QEMU_TEST_FIX` | `LATITUDE,LONGITUDE`, a position |
| `VIOLET_NET_*` | See [tools/net_relay.py](../../../tools/net_relay.py) |

`data/phone.log` is what the system and the model said since the last start.

## Licence

**This folder is under the GNU General Public License, version 2 or later ([LICENSE](LICENSE)), and the rest of VioletOS is not.** The model becomes part of QEMU, which is under version 2; `broadcast.patch` changes seL4's kernel, which is under version 2 only, and so is that patch. Lines of VioletOS that are quoted or adapted here (`violetos.patch`, `radio.rs`) stay under VioletOS' own [licence](../../../LICENSE) as well. Nothing written for this folder may be copied into the rest of the repository, and nothing of it is in an image for a phone.
