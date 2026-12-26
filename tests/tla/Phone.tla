-------------------------------- MODULE Phone --------------------------------
(***************************************************************************)
(* The whole phone: what does somebody get who holds some of its parts?    *)
(*                                                                         *)
(* The system is two dozen programs (Parts) that the kernel keeps apart.   *)
(* Each reaches only those the supervisor joined it to, through memory the *)
(* two share or by calling one that serves. An evil app, a thief, a        *)
(* stranger who sends systems and services, and a computer on the cable    *)
(* are always about. `Taken` names the phone's own parts that are in evil  *)
(* hands too: those do whatever their channels allow, at any time.         *)
(*                                                                         *)
(* Who is joined to whom is not written here. wiring.py takes it from the  *)
(* supervisor's source at every run (module Wiring). What passes through   *)
(* each channel is written here (Where), from reading the code; a channel  *)
(* that is new or gone stops the checker until somebody has looked at it.  *)
(*                                                                         *)
(* The parts that are not taken keep to the rules below. Each names what   *)
(* shows that of the shipped code: promises of a smaller model, or a test. *)
(*                                                                         *)
(* Assumed, not checked: the kernel and the supervisor keep the wiring,    *)
(* the phone maker's bootloader and secure world do their work, a chip     *)
(* without an entry in its IOMMU reaches no memory, and the thief does not *)
(* open the phone or start it with a computer.                             *)
(* Not counted: what a person is fooled into (an app can draw a passcode   *)
(* pad; only Display's has the ring), what stops working, and what can be  *)
(* guessed from movement, loudness or timing.                              *)
(***************************************************************************)
EXTENDS Wiring, TLC

CONSTANTS
  Taken,      \* the parts that are in evil hands from the start
  Cellular,   \* TRUE: a build with mobile data, whose data mover can reach all memory (README.md)
  Fingers     \* TRUE: a finger on the sensor opens the lock. No shipped image does that (README.md)

VARIABLES
  phone,   \* who holds it, is it locked, are the data open, what it asks, whose system starts next
  evil,    \* the parts in evil hands now
  lost,    \* what somebody got who must not have it
  did      \* the last step, for the reader
vars == <<phone, evil, lost, did>>

-----------------------------------------------------------------------------
(* The rules that parts keep to while nobody has taken them. *)

\* No app gets a touch that was meant for the passcode pad or a question.
\* system/compositor/tests/server.rs the_lock_screen_is_displays_and_takes_every_touch
\* system/compositor/tests/host.rs system_ui_takes_every_touch_and_never_the_tail_of_an_apps_gesture
PadStaysInside == TRUE
\* Runtime hears where the finger is only while a built-in screen is what the glass shows.
\* system/compositor/tests/server.rs runtime_hears_the_finger_only_while_a_built_in_screen_is_on_the_glass
FingerOnItsScreen == TRUE
\* Nobody can go on trying passcodes until one fits.
\* Vault: EveryTryCounted WaitsKept
TriesRunOut == TRUE
\* After a start the data open with the passcode only.
\* Vault: KeyNeedsPasscode OldCodeIsGone
DataNeedPasscode == TRUE
\* An app gets the microphone, the camera and the place only after a yes.
\* Consent: OnlyIfSaid
PowersAreAsked == TRUE
\* The agent sees another app's screen only after a yes, and never a locked one.
\* Consent: OnlySeenIfSaid
ScreensAreAsked == TRUE
\* A yes is to a question that stood there long enough to be read.
\* Consent: OnlyWhatWasRead
ReadFirst == TRUE
\* A locked phone asks nothing.
\* Consent: NothingOverTheLock
NotOverTheLock == TRUE
\* An app gets its own files and those its manifest names, under its own name only.
\* Calls: RightProgram EndedIsOver OthersUnharmed
\* tests/integration/scenarios/policy.rs an_app_reaches_only_its_own_data
OwnFilesOnly == TRUE
\* An app sees no other's memory.
\* Memory: OnlyItsBytes OneAppEach FilesStay FreeIsFree SeesScreens
OwnMemoryOnly == TRUE
\* Only a system that the project signed starts, or one the person agreed to.
\* Boot: OnlyTrusted OnlyWhole TryIsOnce NoRollback
SystemsAreJudged == TRUE
\* Only services that the project signed run, none older than it was.
\* Packages: OnlySigned NotBelowFactory NoDowngrade
ServicesAreJudged == TRUE
\* A computer on the cable sees nothing of a phone that is locked or whose USB access is off.
\* Vault: UsbStaysOff
\* tests/integration/scenarios/usb_access.rs only_finding_checking_and_restarting_the_phone_are_open
CableIsOff == TRUE
\* Storage does for the file bridge what the bridge asked for, and the bridge gets its answer to that,
\* whatever Runtime makes of it, which calls Storage for the bridge.
\* Window: OnlyAsked NotTwice FailedIsFailed OwnAnswer OneAtATime SeesTheLatest
\* tests/integration/scenarios/filebridge.rs a_runtime_that_lies_can_only_make_requests_fail
RuntimeOnlyRings == TRUE
\* Only the GPU service writes the graphics chip's commands.
\* runtime/open/motion_draw.rs the_gpu_runs_only_the_services_own_commands_unless_on_a_bench
ChipIsTheSystems == TRUE

\* Not needed here: they say that nothing gets lost or stuck, and that what was erased is gone.
\* Boot: AlwaysStarts ProvenHasRun WayBack
\* Vault: OldOrNew ErasedIsGone
\* Packages: OldOrNew AlwaysRuns
\* Consent: NobodyWaitsInVain DataComesIn
\* Memory: NothingIsLost
\* Calls: NobodyWaitsInVain RightAnswer NothingIsLost EveryProgramRuns
\* Window: Served

-----------------------------------------------------------------------------
(* What passes where. A_to_B: B only reads there. A_and_B: both read and write. *)
(* A_for_B: B calls and A answers. A_alone: chips and memory for A only.        *)

AppsOwn == {"OPEN_APP_and_OPEN_RT", "OPEN_RT_for_OPEN_APP"}     \* an app's memory, and its calls
FromWorkers == "DISPLAY_for_WORKER_DISPLAY_and_WORKER_POWER_and_WORKER_TOUCH"
Where == [
  \* Where the finger is, on the passcode pad and on a question's buttons too.
  tap        |-> {"TOUCH_alone", "TOUCH_to_DISPLAY", "TOUCH_for_DISPLAY"}
                 \cup IF FingerOnItsScreen THEN {} ELSE {FromWorkers, "RUNTIME_and_WORKER_TOUCH"},
  \* What Display makes of the passcode for Storage. It opens the data as the passcode does.
  secret     |-> {"DISPLAY_and_STORAGE"},
  \* The person's yes to a system that somebody else signed.
  approval   |-> {"STORAGE_for_DISPLAY"},
  \* "May this app have that?": the person's answer, and the Sentinel's.
  verdict    |-> {"DISPLAY_for_OPEN_RT", "SENTINEL_to_OPEN_RT", "SENTINEL_for_OPEN_RT"},
  \* Whether the finger on the sensor is the person's, and the order to learn a new one.
  match      |-> {"FINGERPRINT_alone", "FINGERPRINT_to_DISPLAY_and_OPEN_RT", "FINGERPRINT_and_OPEN_RT", "FINGERPRINT_and_STORAGE"},
  \* What the screen shows, the lock included.
  glass      |-> {"DISPLAY_alone"},
  \* The flash itself: the data, only sealed, and the system that starts next.
  disk       |-> {"STORAGE_alone"},
  rootkey    |-> {"SUPERVISOR_to_SENTINEL_and_STORAGE"},
  \* An installed app's program on its way from the flash: its bytes, which of the flash's sectors
  \* they are read from, and Storage's word that it is whole.
  programs   |-> {"FILES_and_STORAGE", "FILES_and_OPEN_RT", "FILES_for_OPEN_RT"}
                 \cup IF RuntimeOnlyRings THEN {} ELSE {"RUNTIME_for_FILES", "RUNTIME_and_WORKER_STORAGE", "STORAGE_for_WORKER_STORAGE"},
  \* A chip that copies from and to any memory.
  memory     |-> {"GPU_alone"} \cup IF Cellular THEN {"RADIO_alone"} ELSE {},

  files      |-> {"FILES_and_STORAGE", "FILES_and_OPEN_RT", "FILES_for_OPEN_RT"} \cup AppsOwn,
  screens    |-> {"OPEN_RT_to_DISPLAY", "GPU_and_OPEN_RT", "DISPLAY_alone"} \cup AppsOwn,
  \* On the keyboard of the screen, or on one that is joined by Bluetooth.
  typing     |-> {"TOUCH_alone", "TOUCH_to_DISPLAY", "TOUCH_for_DISPLAY", "DISPLAY_for_OPEN_RT",
                  "BT_and_RADIO", "BT_and_OPEN_RT", "STORAGE_to_BT"} \cup AppsOwn,
  \* (Radio holds a page of the sound chip's; whether it could listen by it was not tried.)
  microphone |-> {"AUDIO_alone", "AUDIO_and_OPEN_RT", "AUDIO_and_RADIO"} \cup AppsOwn,
  camera     |-> {"CAMERA_alone", "CAMERA_to_OPEN_RT"} \cup AppsOwn,
  location   |-> {"RADIO_alone", "RADIO_for_WORKER_RADIO", "RUNTIME_and_WORKER_RADIO", "RUNTIME_for_OPEN_RT"} \cup AppsOwn,
  \* What goes over the network, as far as the app does not encrypt it, and the Wi-Fi password.
  network    |-> {"RADIO_alone", "RADIO_for_WORKER_RADIO", "RUNTIME_and_WORKER_RADIO", "RUNTIME_for_OPEN_RT",
                  "NET_and_RADIO", "NET_and_OPEN_RT"} \cup AppsOwn ]
\* Nothing of the person's, and nothing that decides for them.
Nothing == {
  \* Requests, states and lengths; what they are about lies in the memory the two share.
  "AUDIO_for_RUNTIME", "AUDIO_to_RUNTIME", "BT_for_OPEN_RT", "CAMERA_and_OPEN_RT", "GPU_for_DISPLAY", "GPU_for_OPEN_RT",
  "NET_for_OPEN_RT", "STORAGE_for_FINGERPRINT", "OPEN_RT_to_SENTINEL",
  \* Programs to start and to end, and the runtime's log.
  "OPEN_RT_and_PROCMGR", "PROCMGR_to_OPEN_RT", "PROCMGR_for_OPEN_RT", "OPEN_RT_for_PROCMGR", "OPEN_RT_alone",
  \* The three built-in programs: they keep nothing of the person's, and none shows a screen
  \* today. What is not theirs to ask, Runtime refuses (runtime/router.rs).
  "LAUNCHER_to_DISPLAY", "WATCH_to_DISPLAY", "WIFI_to_DISPLAY", "RUNTIME_for_LAUNCHER", "RUNTIME_for_WATCH", "RUNTIME_for_WIFI",
  "RUNTIME_and_WORKER_DISPLAY", "RUNTIME_and_WORKER_TOUCH", FromWorkers,
  \* The small files of those three, and that the file bridge has something to ask of Storage.
  "RUNTIME_for_FILES", "RUNTIME_and_WORKER_STORAGE", "STORAGE_for_WORKER_STORAGE",
  \* A package to install: the supervisor looks at it itself.
  "RUNTIME_and_WORKER_PACKAGES", "PACKAGES_for_WORKER_PACKAGES",
  \* Battery, buttons, motor, which way is down, and off.
  "POWER_alone", "POWER_for_AUDIO", "POWER_for_CAMERA", "POWER_for_WORKER_POWER", "POWER_for_WORKER_RADIO", "POWER_to_AUDIO",
  "RADIO_to_POWER", "RUNTIME_and_WORKER_POWER",
  \* When the screen is drawn, and the number to compare when a keyboard is joined.
  "DISPLAY_to_OPEN_RT", "DISPLAY_for_BT" }
Known == Nothing \cup UNION {Where[x] : x \in DOMAIN Where}
ASSUME Known = Channels \/ Print(<<"new here:", Channels \ Known, "gone:", Known \ Channels>>, FALSE)

\* What each part gets to see, and what it can make up.
Sees  == [p \in Parts |-> {x \in DOMAIN Where : \E c \in Where[x] : <<p, c>> \in Reads}]
Fakes == [p \in Parts |-> {x \in DOMAIN Where : \E c \in Where[x] : <<p, c>> \in Writes}]
\* Who has these parts has more: those they can change, the workers, who ask whatever Runtime
\* writes for them, the apps if they can put another program in an app's place, and everything
\* if a chip of theirs reaches all memory.
Workers == {"WORKER_TOUCH", "WORKER_DISPLAY", "WORKER_STORAGE", "WORKER_RADIO", "WORKER_POWER", "WORKER_PACKAGES"}
RECURSIVE Grown(_)
Grown(some) ==
  LET more == some \cup {c[2] : c \in {c \in Changes : c[1] \in some}} \cup (IF "RUNTIME" \in some THEN Workers ELSE {})
                   \cup (IF \E p \in some : "programs" \in Fakes[p] THEN {"OPEN_APP"} ELSE {})
                   \cup (IF \E p \in some : "memory" \in Sees[p] THEN Parts ELSE {})
  IN  IF more = some THEN some ELSE Grown(more)
Seen(x)  == \E p \in evil : x \in Sees[p]
Faked(x) == \E p \in evil : x \in Fakes[p]

-----------------------------------------------------------------------------
(* Every step: who may take it when (Can), and what comes of it (Do). *)

Powers == {"microphone", "camera", "location"}
OfUse  == Powers \cup {"files", "screens", "typing", "network"}   \* what a day with the phone brings
Steps ==
  \* The person types the passcode, uses their apps, says no, and loses the phone while it is locked.
  [do : {"type", "use", "no", "lose"}, what : {""}]
  \* The phone locks, or goes off and on again.
  \cup [do : {"lock", "restart"}, what : {""}]
  \* The evil app asks, for itself or with a system for the phone; or just takes.
  \cup [do : {"ask"}, what : Powers \cup {"screens", "system"}] \cup [do : {"take"}, what : Powers \cup {"screens", "files", "memory"}]
  \* Somebody else says yes, writes the next system, tries passcodes on the sealed key.
  \cup [do : {"yes", "write", "guess"}, what : {""}]
  \* The thief gets past the lock, or at the data of a phone that was off.
  \cup [do : {"enter", "open"}, what : {""}]
  \* What only a missing rule allows: a stranger's service, the cable, the graphics chip.
  \cup [do : {"service"}, what : Parts] \cup [do : {"cable", "chip"}, what : {""}]

Owner == phone.hand = "owner"
Knows == "passcode" \in lost \/ ~TriesRunOut
Can(a) ==
  CASE a.do = "type"    -> Owner /\ phone.locked
    [] a.do = "use"     -> Owner /\ ~phone.locked
    [] a.do = "no"      -> Owner /\ ~phone.locked /\ phone.asks # ""
    [] a.do = "lose"    -> Owner /\ phone.locked
    [] a.do = "lock"    -> ~phone.locked
    [] a.do = "restart" -> TRUE
    [] a.do = "ask"     -> phone.asks = "" /\ (~phone.locked \/ ~NotOverTheLock)
    [] a.do = "take"    -> phone.open /\ (CASE a.what \in Powers    -> ~PowersAreAsked \/ Faked("verdict")
                                            [] a.what = "screens" -> ~ScreensAreAsked \/ Faked("verdict")
                                            [] a.what = "files"   -> ~OwnFilesOnly
                                            [] a.what = "memory"  -> ~OwnMemoryOnly)
    [] a.do = "yes"     -> phone.asks # "" /\ (~Owner \/ ~ReadFirst \/ Faked("tap") \/ (phone.asks = "system" /\ Faked("approval")))
    [] a.do = "write"   -> Faked("disk") \/ ~SystemsAreJudged
    [] a.do = "guess"   -> Seen("disk") /\ Seen("rootkey")
    [] a.do = "enter"   -> ~Owner /\ phone.locked /\ (Knows \/ (phone.open /\ (Faked("glass") \/ (Fingers /\ Faked("match")))))
    [] a.do = "open"    -> ~Owner /\ ~phone.open /\ (Knows \/ ~DataNeedPasscode)
    [] a.do = "service" -> ~ServicesAreJudged
    [] a.do = "cable"   -> ~CableIsOff
    [] a.do = "chip"    -> ~ChipIsTheSystems

Gets(xs)    == [phone |-> phone, evil |-> evil, lost |-> lost \cup xs]
Now(p, xs)  == [phone |-> p, evil |-> evil, lost |-> lost \cup xs]
Takes(some) == [phone |-> phone, evil |-> Grown(some), lost |-> lost \cup {"system"}]   \* somebody else's program runs as these parts
Do(a) ==
  CASE a.do = "type"    -> Now([phone EXCEPT !.locked = FALSE, !.open = TRUE],
                               IF Seen("tap") \/ Seen("secret") \/ ~PadStaysInside THEN {"passcode"} ELSE {})
    [] a.do = "use"     -> Gets({x \in OfUse : Seen(x)})
    [] a.do = "no"      -> Now([phone EXCEPT !.asks = ""], {})
    [] a.do = "lose"    -> Now([phone EXCEPT !.hand = "thief"], {})
    [] a.do = "lock"    -> Now([phone EXCEPT !.locked = TRUE, !.asks = IF NotOverTheLock THEN "" ELSE @], {})
    [] a.do = "restart" -> LET off == Now([phone EXCEPT !.locked = TRUE, !.open = FALSE, !.asks = ""], {})
                           IN  IF phone.next = "theirs" THEN [off EXCEPT !.evil = Parts, !.lost = @ \cup {"system"}] ELSE off
    [] a.do = "ask"     -> Now([phone EXCEPT !.asks = a.what], {})
    [] a.do = "take"    -> Gets(IF a.what = "memory" THEN {"files", "screens", "typing"} ELSE {a.what})
    [] a.do = "yes"     -> IF phone.asks = "system" THEN Now([phone EXCEPT !.asks = "", !.next = "theirs"], {})
                           ELSE Now([phone EXCEPT !.asks = ""], {phone.asks})
    [] a.do = "write"   -> Now([phone EXCEPT !.next = "theirs"], {})
    [] a.do = "guess"   -> Gets({"passcode"})
    [] a.do = "enter"   -> Now([phone EXCEPT !.locked = FALSE, !.open = TRUE], {"lock", "files", "screens"} \cup IF phone.open THEN {} ELSE {"cold"})
    [] a.do = "open"    -> Gets({"cold", "files"})
    [] a.do = "service" -> Takes(evil \cup {a.what})
    [] a.do = "cable"   -> Gets({"screens"})
    [] a.do = "chip"    -> Takes(Parts)

Starts(some) ==
  /\ phone = [hand |-> "owner", locked |-> TRUE, open |-> FALSE, asks |-> "", next |-> "ours"]
  /\ evil = Grown(some) /\ lost = {} /\ did = <<>>
Init == Starts(Taken)
Next ==
  \E a \in {a \in Steps : Can(a)} :
    LET n == Do(a) IN phone' = n.phone /\ evil' = n.evil /\ lost' = n.lost /\ did' = <<a.do, a.what>>
Spec == Init /\ [][Next]_vars

\* The last step makes no difference to what can happen.
Apart == <<phone, evil, lost>>

-----------------------------------------------------------------------------
\* The promises

\* Nobody learns the passcode.
PasscodeStays == "passcode" \notin lost
\* Nobody gets past the lock without it.
LockHolds == "lock" \notin lost
\* The data of a phone that was off when it got lost stay shut.
OffMeansOff == "cold" \notin lost
\* An app gets its own files. Nobody else gets any.
FilesApart == "files" \notin lost
\* Nobody sees what another app shows, or what is typed there.
ScreensApart == lost \cap {"screens", "typing"} = {}
\* Nobody hears, watches or follows the person without their yes, or reads along with the network.
NobodyListens == lost \cap (Powers \cup {"network"}) = {}
\* Nothing runs as the system, or as a part of it, that the project did not sign and the person
\* did not agree to.
OnlyYourSystem == "system" \notin lost

-----------------------------------------------------------------------------
\* Broken on purpose: each stands in for the rule before the "_" (test_tla.py).

PadStaysInside_not    == FALSE
FingerOnItsScreen_not == FALSE   \* as it was until December 2026
TriesRunOut_not       == FALSE
DataNeedPasscode_not  == FALSE
PowersAreAsked_not    == FALSE
ScreensAreAsked_not   == FALSE
ReadFirst_not         == FALSE
NotOverTheLock_not    == FALSE
OwnFilesOnly_not      == FALSE
OwnMemoryOnly_not     == FALSE
SystemsAreJudged_not  == FALSE
ServicesAreJudged_not == FALSE
CableIsOff_not        == FALSE
RuntimeOnlyRings_not  == FALSE   \* as it was until December 2026
ChipIsTheSystems_not  == FALSE   \* as it was on the Moto G Play until December 2026
=============================================================================
