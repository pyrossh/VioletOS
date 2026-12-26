# TLA+ models: what keeps the phone safe, in every order

Some mistakes only show in an order nobody thought of: the power goes between two writes, the screen turns off while the passcode is being checked, an app dies while its page is on the way. A test tries the orders somebody wrote down. Here a checker (TLC, for the language [TLA+](https://lamport.azurewebsites.net/tla/tla.html)) tries all of them, on a small model of each protocol.

For every model, `python3 tests/tla/test_tla.py` does three things. `make test-unit` runs it, and so does CI:

1. The checker goes through every state the model can reach. Each promise has to hold in all of them.
2. One protection at a time is taken out, and the promise that rests on it has to break. So none holds by accident.
3. The shipped code plays the model ([conform/](conform)). It is put into each state the checker found, gets each request that can come there, and has to do what the model says.

The third is what ties a model to the phone: code that starts to do something else fails here until the model says so too, and is checked again.

| Model | The question | Compared with |
|:--|:--|:--|
| [Boot](Boot.tla) | Which system starts, whoever sends one and whenever the power goes? | [slotwrite.rs](../../services/storage/slotwrite.rs), [ota.rs](../../system/package-manager/ota.rs), both phones' slot records |
| [Vault](Vault.tla) | Who gets the key of the data, and how often can somebody guess the passcode? | [crypt/keys.rs](../../services/storage/crypt/keys.rs) |
| [Packages](Packages.tla) | Which services run after an install, a crash or a power cut? | [catalog_volume.rs](../../system/package-manager/catalog_volume.rs), [verify.rs](../../system/package-manager/verify.rs), the supervisor's `update_catalog` |
| [Consent](Consent.tla) | Does an app get the microphone only if the person said so? | [Display](../../system/compositor/server.rs), [sysui.rs](../../runtime/open/sysui.rs) |
| [Memory](Memory.tla) | Can an app see another's memory, or what was there before it? | [the process manager](../../system/procmgr), [pool.rs](../../runtime/open/pool.rs) |
| [Calls](Calls.tla) | Whose system call is it, and does each get its answer, also when the Open Runtime fails? | [mod.rs](../../runtime/open/mod.rs), [contain.rs](../../runtime/open/contain.rs), [the process manager](../../system/procmgr) |
| [Phone](Phone.tla) | And all of it together: what is lost if a part of the system is in evil hands? | The wiring comes from the supervisor's source ([wiring.py](wiring.py)) |

Each file starts with the code it follows and what it leaves out.

## What each part of the system could cost you

The kernel keeps the system's 26 programs apart from each other and from the apps. The last model asks what somebody has who takes one of them over, by a bug nobody knows of. An evil app, a thief, a stranger who sends updates and a computer on the cable are always there as well. The other parts still do what the smaller models prove of them.

This is not a list of holes. It says what one would be worth, and so where a bug matters most:

| In evil hands | What that costs |
|:--|:--|
| `DISPLAY` `GPU` `STORAGE` `TOUCH` | everything |
| `FILES` `OPEN_RT` `PROCMGR` `RUNTIME` `WORKER_STORAGE` | files, screens, typing, microphone, camera, location, network |
| `RADIO` | typing, microphone, location, network |
| `SENTINEL` | screens, microphone, camera, location |
| `WORKER_RADIO` | location, network |
| `AUDIO` | microphone |
| `BT` | typing |
| `CAMERA` | camera |
| `NET` | network |
| `FINGERPRINT` `LAUNCHER` `PACKAGES` `POWER` `WATCH` `WIFI` `WORKER_DISPLAY` `WORKER_PACKAGES` `WORKER_POWER` `WORKER_TOUCH` | nothing |

The names are the supervisor's. `OPEN_RT` is the Open Runtime, which serves the apps' system calls; `PROCMGR` starts and ends them; `SENTINEL` says what an app may do. `FILES` brings the apps' files and programs from `STORAGE`. `RUNTIME` passes requests on, through one `WORKER` for each service it asks. Whoever can swap an installed app's program on its way from the flash has what that app has, so `FILES`, `RUNTIME` and `WORKER_STORAGE` stand in the second row.

"Everything" adds the passcode, the lock, the data of a phone that was off, and which system starts. Only four parts can cost those. With **all the others taken at once**, and every app, nobody gets the passcode, or past the lock, or at the data of a phone that was off, or a system of their own onto the phone: a run of its own checks that. "Network" is what goes over it unencrypted, and the Wi-Fi password.

The table is the checker's own answer. `test_tla.py` compares it, and prints the new one if a change to the wiring changes what a part costs. If the wiring gets a channel this model does not know, the checker stops until somebody has written down what passes there (`Where` in Phone.tla).

### Known to be open

- **An installed app's program, if Runtime is taken over.** The programs' directory is sealed, but Storage reads whichever sectors Runtime names, and a directory without a seal is taken if it is newer than the last one, because systems from before the seal write none. So Runtime can have the directory read from the bytes of an evil app, and other programs then stand in the installed apps' places (tried on the host, with the shipped code). Storage could prevent that: take such a directory only if it finds it in its place on the flash itself, and let nothing without a seal be written there. (An app packed with `vbundle.py --whole-hash` would stay open: its pages are checked at the start, not when they are read.)
- **Mobile data on the Moto G Play.** In a build with it, `RADIO` belongs in the first row. Radio drives the chip that moves the data, and two of that chip's three streams go past the IOMMU (`fogona_ipa_smmu_map` in the [loader](../../targets/moto-g-play-2024/loader/loader.c)). A chip of this kind can usually copy any memory it reaches; nobody has tried it here.
- **Opening the lock with a finger.** Settings has a switch for it on the Moto G Play, but no finger opens the phone today: the fingerprint service reports what it does under other numbers than Display reads (`OP_IDENTIFY` is 2, `FP_CMD_IDENTIFY` 4). Before that is mended, the service has to stop learning new fingers on a locked phone: it does so on the Open Runtime's word alone, so whoever had the Open Runtime could add a thief's finger.

The table counts the first. For the other two, the test expects the checker to find what they would cost.

## What this does not show

The models show that the protocols are right, and that the shipped code follows them in every state they reach. They do not show that every line is right.

- **Left out of the models:** disks that fail (only power cuts are in), the kernel and its patches, executable memory ([tests/formal](../../docs/rust-formal-proofs.md)), what a system call does, and whether a question is really on the glass (the integration tests follow its frames).
- **Taken as given:** signatures and encryption cannot be broken, and seL4 keeps the parts apart. Its proof does not cover this machine's configuration.
- **The Sentinel's seal** on the answers in `/data/.grants` holds only against somebody who does not know its key. In QEMU the key is the phone's own, but on the Moto G Pure it lies in the image, and on the Moto G Play in the source (`make_vrk`). Below the first row, only `FILES` and `OPEN_RT` can write there, and they cost as much without it.
- **Outside all of them:** both phones' bootloaders are unlocked and check no signature, so whoever holds the phone and a cable can start anything on it. The root key lies on the flash, so whoever reads all of the flash can try passcodes at leisure ([encryption at rest](../../docs/encryption-at-rest.md)).
- **What passes through each channel** in the last model is written down by hand, from reading the code. Only who is at its ends is taken from the source.
- **Fooling the person** is not counted: an app can draw a passcode pad of its own. Only Display's has the ring at the top. Nor is typing in the person's place, which a part that carries a keyboard's keys (`BT`, `RADIO`) could do on an open phone.
- The last model has the Moto G Play's wiring with everything in it. Other builds have fewer parts. The wiring's own checks are [tools/cap_verify](../../tools/cap_verify/README.md).

## Running it

It needs Java 11 or later and, once, the network: the checker is one pinned file of 2.2 MB, kept in `build/sel4/downloads`. Without either, the test is skipped on your machine. In CI it fails then, because CI has both.

```bash
python3 tests/tla/test_tla.py            # all of them
python3 tests/tla/test_tla.py Vault      # one
python3 tests/tla/test_tla.py --all      # and the larger ones
python3 tests/tla/wiring.py              # the wiring, as the last model gets it
```

The first run takes one to two minutes. The answers are kept in `build/tests/tla`, and after that only what changed is asked again, so it is done in about 5 seconds. `--all` takes about 15 minutes the first time.

On December 26, 2026, 22 runs kept their promises in 279,195 states, all 75 broken forms broke the promise they should, and the shipped code answered 757,477 requests in 61,552 states as the models say. With `--all` it was 46 runs in 9,819,985 states and 1,567,373 requests.

## Changing something

- **You changed the code and the comparison fails.** It names the state, the request, what the model says and what the code did. If the code is right, change the model; the checker then says whether its promises still hold.
- **You added a protection.** Put it into the model as an operator of its own, add a broken form of it at the end of the file and a line to `BROKEN`. A broken form that breaks nothing is a protection the model does not need, or a promise that is missing.
- **You added a part or a channel.** Say in Phone.tla what passes there, and paste the new table here.
