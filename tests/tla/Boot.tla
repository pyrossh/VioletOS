-------------------------------- MODULE Boot --------------------------------
(***************************************************************************)
(* What the phone starts, and how a new system gets there.                 *)
(*                                                                         *)
(* A phone has two boot slots, 0 (A) and 1 (B). The running system writes  *)
(* an update to the other slot and then has it started as a trial; the     *)
(* bootloader goes back if the trial fails. The checker tries every order  *)
(* of requests, with any request from a taken-over app side (Put, Write,   *)
(* Hash and Judge are open to it at any time), and cuts the power before,  *)
(* between and after all writes.                                           *)
(*                                                                         *)
(* Shipped code this follows, action by action (conform/boot.rs runs both  *)
(* and test_tla.py compares them):                                         *)
(*   Put Write Hash Switch   services/storage/slotwrite.rs                 *)
(*   SayYes SayBack GoBack     (FogonaAbUpdater, Updater, Approvals)       *)
(*   Judge Compare           system/package-manager/ota.rs                 *)
(*   Healthy Keep            targets/moto-g-play-2024/slot_health.rs,      *)
(*   PowerOn                   targets/moto-g-pure/slot.rs                 *)
(*                                                                         *)
(* Assumed, not checked: one sector and one slot record change as a whole  *)
(* (the Moto G Play's GPT copies are swept write by write in               *)
(* tests/integration/storage/fogona_slot.rs), signatures cannot be forged, *)
(* and Motorola's bootloader does what those models of it say. It checks   *)
(* no signature: whoever holds the unlocked phone and a cable can start    *)
(* anything, which is outside this model.                                  *)
(***************************************************************************)
EXTENDS Integers, Sequences, TLC

CONSTANTS
  Play,     \* TRUE: Moto G Play 2024. FALSE: the record of QEMU and the Moto G Pure.
  Offered,  \* The systems somebody may send to the phone (names below).
  Tries     \* The starts Motorola's bootloader gives a system: 7. An update gets one
            \* fewer. A smaller number checks the same rules in less time.

\* A system is known by its name. `by`: who signed its manifest. The person who
\* owns this phone built "mine"; "theirs" is signed the same way by somebody else.
Systems == [
  none    |-> [ver |-> 0, by |-> "nobody",  runs |-> FALSE],
  factory |-> [ver |-> 1, by |-> "release", runs |-> TRUE],
  next    |-> [ver |-> 2, by |-> "release", runs |-> TRUE],
  broken  |-> [ver |-> 2, by |-> "release", runs |-> FALSE],
  mine    |-> [ver |-> 2, by |-> "owner",   runs |-> TRUE],
  theirs  |-> [ver |-> 2, by |-> "owner",   runs |-> TRUE],
  forged  |-> [ver |-> 9, by |-> "nobody",  runs |-> TRUE],
  twin    |-> [ver |-> 9, by |-> "nobody",  runs |-> TRUE] ]   \* a manifest of nobody's for the image of "next"
Image(m) == IF m = "twin" THEN "next" ELSE m

None == "none"
Off  == 2                  \* `run` when no slot runs
Slot == {0, 1}
Cell == 1..3               \* a slot: two sectors of image, then the manifest's

VARIABLES
  meta,    \* the slot records and, on the Moto G Play, whose bootloader starts (bBootLunEn)
  cell,    \* what a read of each slot returns
  loose,   \* for the slot being written, what a power cut may leave instead
  run,     \* the slot that runs, or Off
  ram,     \* Storage's and the supervisor's memory, gone at every restart
  truth,   \* what really happened, for the promises only: the code cannot see it
  did      \* the last step, for whoever reads a counterexample
Now == [meta |-> meta, cell |-> cell, loose |-> loose, run |-> run, ram |-> ram, truth |-> truth]
Becomes(z) ==
  /\ meta' = z.meta /\ cell' = z.cell /\ loose' = z.loose
  /\ run' = z.run /\ ram' = z.ram /\ truth' = z.truth

-----------------------------------------------------------------------------
\* Slot records

Rec(rank, active, tries, ok, bad) ==
  [rank |-> rank, active |-> active, tries |-> tries, ok |-> ok, bad |-> bad]
Bootable(r) == ~r.bad /\ r.rank > 0 /\ (r.ok \/ r.tries > 0)

Unusable(r) == IF Play THEN Rec(0, FALSE, 0, FALSE, TRUE)
               ELSE [r EXCEPT !.tries = 0, !.ok = FALSE]
Armed(r, once) == IF Play THEN Rec(3, TRUE, IF once THEN 1 ELSE Tries - 1, FALSE, FALSE)
                  ELSE [r EXCEPT !.rank = 15, !.tries = Tries - 1]
Demoted(r, once) == IF Play THEN Rec(IF once THEN 1 ELSE 2, FALSE, r.tries, r.ok, FALSE)
                    ELSE [r EXCEPT !.rank = IF @ >= 15 THEN 14 ELSE @]
Marked(r) == IF r.ok THEN r ELSE IF Play THEN [r EXCEPT !.ok = TRUE] ELSE [r EXCEPT !.ok = TRUE, !.tries = 1]

\* The Moto G Play tells "this start is only a try" from the two records alone.
OnlyTried(m, i) ==
  LET r == m.rec[i]  o == m.rec[1 - i] IN
  Play /\ r.active /\ ~r.bad /\ ~r.ok /\ r.tries <= 1
       /\ o.rank = 1 /\ o.ok /\ ~o.bad /\ ~o.active

\* From `i` to the other slot. Each element is durable before the next is written.
SwitchSteps(m, i, once) ==
  LET t  == 1 - i
      m1 == [m  EXCEPT !.lun = t]
      m2 == [m1 EXCEPT !.rec[i] = Demoted(@, once)]
      m3 == [m2 EXCEPT !.rec[t] = Armed(@, once)]
  IN IF Play THEN <<m1, m2, m3>>
     ELSE <<[m EXCEPT !.rec[i] = Demoted(@, once), !.rec[t] = Armed(@, once)]>>

-----------------------------------------------------------------------------
\* The bootloader, from power-on to the slot it starts. `steps`: every change it
\* makes to the records on the way (the power may go after any of them).

Best(m) ==   \* the bootable slot it takes; Off if there is none
  LET a == m.rec[0]  b == m.rec[1] IN
  CASE ~Bootable(a) /\ ~Bootable(b) -> Off
    [] Bootable(a) /\ ~Bootable(b)  -> 0
    [] Bootable(b) /\ ~Bootable(a)  -> 1
    [] OTHER -> IF b.rank > a.rank \/ (b.rank = a.rank /\ b.active /\ ~a.active) THEN 1 ELSE 0

SpendPure(m) ==
  LET i == Best(m) IN
  IF i = Off THEN [steps |-> <<>>, slot |-> Off]
  ELSE IF m.rec[i].ok THEN [steps |-> <<>>, slot |-> i]
  ELSE [steps |-> <<[m EXCEPT !.rec[i].tries = @ - 1]>>, slot |-> i]

Renewed == Rec(3, TRUE, Tries, FALSE, FALSE)   \* what it makes of a slot it goes back to

RECURSIVE Choose(_), PowerOnPlay(_)
Then(steps, rest) == [steps |-> steps \o rest.steps, slot |-> rest.slot]
Spent(r) == ~r.bad /\ ~r.ok /\ r.tries = 0
Choose(m) ==
  IF Spent(m.rec[1]) THEN LET n == [m EXCEPT !.rec[1] = Unusable(@)] IN Then(<<n>>, Choose(n))
  ELSE IF Spent(m.rec[0]) THEN LET n == [m EXCEPT !.rec[0] = Unusable(@)] IN Then(<<n>>, Choose(n))
  ELSE LET i == Best(m) IN
    IF i = Off THEN [steps |-> <<>>, slot |-> Off]
    ELSE IF ~m.rec[i].ok
      THEN [steps |-> <<[m EXCEPT !.rec[i].tries = @ - 1, !.rec[i].active = TRUE]>>, slot |-> i]
    ELSE IF ~m.rec[i].active
      THEN LET n == [m EXCEPT !.rec[i] = Renewed] IN Then(<<n>>, Choose(n))
    ELSE [steps |-> <<>>, slot |-> i]
Last(m, steps) == IF steps = <<>> THEN m ELSE steps[Len(steps)]
PowerOnPlay(m) ==
  LET named == {i \in Slot : m.rec[i].active /\ ~m.rec[i].bad}
      i     == IF 0 \in named THEN 0 ELSE 1
  IN IF named # {} /\ i # m.lun
     THEN \* the bootloader of one slot, the records name the other: it spends that one's tries
       IF m.rec[i].tries = 0
       THEN LET n == [m EXCEPT !.rec[i] = Renewed]  o == [n EXCEPT !.lun = i]
            IN Then(<<n, o>>, PowerOnPlay(o))
       ELSE LET n == [m EXCEPT !.rec[i].tries = @ - 1] IN Then(<<n>>, PowerOnPlay(n))
     ELSE LET c == Choose(m)  e == Last(m, c.steps) IN
       IF c.slot = Off \/ c.slot = e.lun THEN c
       ELSE [steps |-> Append(c.steps, [e EXCEPT !.lun = c.slot]), slot |-> c.slot]

BootloaderRun(m) == IF Play THEN PowerOnPlay(m) ELSE SpendPure(m)

-----------------------------------------------------------------------------
\* Storage and the supervisor. Do(z, a): the writes that request `a` makes in state
\* z, in order; its answer; and Storage's memory after it.

Fresh == [slot |-> Off, put |-> None, yes |-> "no", back |-> FALSE, dirty |-> FALSE,
          shut |-> FALSE, hash |-> "no", held |-> FALSE, judged |-> FALSE, pass |-> None, sure |-> FALSE]

System(z) == z.cell[z.run][1]     \* the system that runs

\* On the Moto G Play, Storage knows the slot it runs from by the image: the loader hands
\* over what it started. That is the active slot with this image, unless the slot was only
\* switched to: when a system was installed again over itself, both slots hold it, and a
\* slot that has all the tries of a switch left has not started since. One try left is all
\* of them only for a system that is just tried; a trial has one left after some starts.
Waits(m, c, i) ==
  LET r == m.rec[i]  o == m.rec[1 - i] IN
  (r = Armed(r, FALSE) \/ (r = Armed(r, TRUE) /\ OnlyTried(m, i))) /\ o.ok /\ ~o.bad /\ c[1 - i][1] = c[i][1]
Found(z) ==
  LET on(i) == z.meta.rec[i].active /\ ~z.meta.rec[i].bad IN
  IF ~Play THEN z.run
  ELSE IF on(0) = on(1) THEN Off
  ELSE LET i == IF on(0) THEN 0 ELSE 1 IN
    IF z.cell[i][1] # System(z) \/ Waits(z.meta, z.cell, i) THEN Off ELSE i
\* Storage starts, with the phone or again: without its slot it takes no update.
Opened(z) ==
  LET i == Found(z) IN
  [Fresh EXCEPT !.slot = IF Play /\ i # z.meta.lun THEN Off ELSE i]

Mine(z)     == z.ram.slot         \* the slot Storage takes for its own
Other(z)    == 1 - Mine(z)        \* and the one it writes
\* On the Moto G Play a slot switched away from is not proven until it starts again.
Proven(z)   == LET r == z.meta.rec[Mine(z)] IN r.ok /\ (Play => r.active /\ ~r.bad)
Whole(c)    == c[1] = c[2] /\ c[1] # None
IsOwners(m) == Systems[m].by = "owner"

Meta(m)       == [op |-> "meta", meta |-> m]
Sector(t, k, v) == [op |-> "sector", slot |-> t, cell |-> k, is |-> v]
Flush         == [op |-> "flush"]
Metas(steps)  == [n \in 1..Len(steps) |-> Meta(steps[n])]

\* The first write of an update makes the other slot unusable before anything else.
GuardSteps(z) ==
  LET n == [z.meta EXCEPT !.rec[Other(z)] = Unusable(@)]
  IN IF z.ram.shut \/ n = z.meta THEN <<>> ELSE <<Meta(n)>>
Guarded(r) == IF r.shut THEN r ELSE [r EXCEPT !.shut = TRUE, !.dirty = TRUE]

\* An owner's system needs the person's yes. Storage asks whether there is one before any
\* write and before the switch; the supervisor asks whether it is to this very manifest,
\* as it judges it and once more when it compares the digest.
Permitted(r, m) == IsOwners(m) => r.yes # "no"
Approved(r, m)  == IsOwners(m) => r.yes # "no" /\ r.put = m

SwitchedOver(r) == [Fresh EXCEPT !.slot = r.slot, !.dirty = r.dirty, !.held = r.held]

CanGoBack(z) ==
  LET o == z.meta.rec[Other(z)] IN
  ~z.ram.dirty /\ Proven(z) /\ o.ok /\ (IF Play THEN ~o.bad ELSE Bootable(o))

Refuse(z, why) == [fx |-> <<>>, out |-> why, ram |-> z.ram]

DoPut(z, m) ==
  [fx |-> <<>>, out |-> "ok",
   ram |-> [z.ram EXCEPT !.put = m, !.yes = "no", !.back = FALSE, !.hash = "no", !.judged = FALSE]]

DoWrite(z, m) ==
  LET r == [z.ram EXCEPT !.hash = "no"]  t == Other(z) IN
  IF r.put # None /\ ~Permitted(r, r.put) THEN [fx |-> <<>>, out |-> "approval", ram |-> r]
  ELSE IF ~r.shut /\ ~Proven(z) THEN [fx |-> <<>>, out |-> "trial", ram |-> r]
  ELSE [fx |-> GuardSteps(z) \o <<Sector(t, 1, Image(m)), Sector(t, 2, Image(m))>>, out |-> "ok", ram |-> Guarded(r)]

\* What was read back counts by the one image it is, or "other".
ReadBack(c) == IF Whole(c) THEN c[1] ELSE "other"
DoHash(z) ==
  IF z.ram.hash # "no" THEN Refuse(z, "order")
  ELSE [fx |-> <<Flush>>, out |-> "ok", ram |-> [z.ram EXCEPT !.hash = ReadBack(z.cell[Other(z)])]]

DoSayYes(z, m, kind) ==
  IF kind = "try" /\ ~Play THEN Refuse(z, "notry")
  ELSE IF z.ram.put # m THEN Refuse(z, "approval")
  ELSE [fx |-> <<>>, out |-> "ok", ram |-> [z.ram EXCEPT !.yes = kind]]

\* The supervisor asks three times (supervisor.c ota_request), and the app side's requests may
\* be served before each. It reads the manifest that waits, or the one on the disk, and judges it.
Waiting(z) == IF z.ram.put # None THEN z.ram.put ELSE z.cell[Other(z)][3]
Judgement(z, m) ==
  CASE Systems[m].by = "nobody"               -> "signature"
    [] Systems[m].ver < Systems[System(z)].ver -> "version"
    [] ~Approved(z.ram, m)                    -> "approval"
    [] OTHER                                  -> "ok"
DoJudge(z) ==
  LET m == Waiting(z)  j == Judgement(z, m) IN
  [fx |-> <<>>, out |-> j, ram |-> [z.ram EXCEPT !.judged = TRUE, !.pass = IF j = "ok" THEN m ELSE None, !.sure = FALSE]]

\* It compares what Storage read back with the digest in that manifest.
Gone(r) == [r EXCEPT !.pass = None, !.sure = FALSE]
DoCompare(z) ==
  LET r == z.ram IN
  IF r.hash # Image(r.pass) THEN [fx |-> <<>>, out |-> "digest", ram |-> Gone(r)]
  ELSE IF ~Approved(r, r.pass) THEN [fx |-> <<>>, out |-> "approval", ram |-> Gone(r)]
  ELSE [fx |-> <<>>, out |-> "ok", ram |-> [r EXCEPT !.sure = TRUE]]

\* And it asks Storage to switch to an image with that digest. Storage remembers whether
\* another manifest came since the supervisor began to read one.
Judged(r) == r.judged
Settled   == <<Flush>>     \* all of the new system is on the disk before the slot may start
DoSwitch(z) ==
  LET r == Gone(z.ram)
      m == Waiting(z)
      metas == GuardSteps(z)
      before == IF metas = <<>> THEN z.meta ELSE metas[1].meta
  IN IF r.hash # Image(z.ram.pass) THEN [fx |-> <<>>, out |-> "digest", ram |-> r]
     ELSE IF ~Permitted(r, m) THEN [fx |-> <<>>, out |-> "approval", ram |-> r]
     ELSE IF ~Judged(r) THEN [fx |-> <<>>, out |-> "order", ram |-> r]
     ELSE IF ~Proven(z) THEN [fx |-> <<>>, out |-> "trial", ram |-> r]
     ELSE [fx |-> metas \o (IF r.put = None THEN <<>> ELSE <<Sector(Other(z), 3, r.put)>>) \o Settled
                 \o Metas(SwitchSteps(before, Mine(z), r.yes = "try")),
           out |-> "ok", ram |-> SwitchedOver(r)]

DoSayBack(z) ==
  IF CanGoBack(z) THEN [fx |-> <<>>, out |-> "ok", ram |-> [z.ram EXCEPT !.back = TRUE]]
  ELSE Refuse(z, "noprevious")

DoGoBack(z) ==
  LET r == [z.ram EXCEPT !.back = FALSE]
      m == IF Play THEN z.meta ELSE [z.meta EXCEPT !.rec[Other(z)] = Unusable(@)]
  IN IF ~z.ram.back THEN Refuse(z, "approval")
     ELSE IF ~CanGoBack(z) THEN [fx |-> <<>>, out |-> "noprevious", ram |-> r]
     ELSE [fx |-> Metas(SwitchSteps(m, Mine(z), FALSE)), out |-> "ok", ram |-> SwitchedOver(r)]

\* The supervisor has seen the system run well for its health period. Its slot is looked
\* for once more: a phone that takes no updates marks its slot too.
DoHealthy(z) ==
  LET i == Found(z)  n == [z.meta EXCEPT !.rec[i] = Marked(@)] IN
  IF i = Off THEN Refuse(z, "io")
  ELSE IF OnlyTried(z.meta, i) THEN [fx |-> <<>>, out |-> "held", ram |-> [z.ram EXCEPT !.held = TRUE]]
  ELSE IF n = z.meta THEN Refuse(z, "already")
  ELSE [fx |-> <<Meta(n)>>, out |-> "ok", ram |-> z.ram]

DoKeep(z) ==
  LET i == Found(z)  n == [z.meta EXCEPT !.rec[i] = Marked(@)] IN
  IF ~z.ram.held THEN Refuse(z, "nothing")
  ELSE IF i = Off THEN Refuse(z, "io")
  ELSE IF i = Mine(z) /\ OnlyTried(z.meta, i) THEN [fx |-> <<Meta(n)>>, out |-> "ok", ram |-> z.ram]
  ELSE Refuse(z, IF Proven(z) THEN "ok" ELSE "nothing")

\* Without its slot Storage refuses everything but the health mark.
Unavailable(z, a) ==
  CASE a[1] = "SayYes" -> Refuse(z, IF a[3] = "try" THEN "notry" ELSE "approval")
    [] a[1] = "GoBack" -> Refuse(z, "approval")
    [] OTHER           -> Refuse(z, "unavailable")

Do(z, a) ==
  CASE z.ram.slot = Off /\ a[1] # "Healthy" -> Unavailable(z, a)
    [] a[1] = "Put"     -> DoPut(z, a[2])
    [] a[1] = "Write"   -> DoWrite(z, a[2])
    [] a[1] = "Hash"    -> DoHash(z)
    [] a[1] = "SayYes"  -> DoSayYes(z, a[2], a[3])
    [] a[1] = "Judge"   -> DoJudge(z)
    [] a[1] = "Compare" -> DoCompare(z)
    [] a[1] = "Switch"  -> DoSwitch(z)
    [] a[1] = "SayBack" -> DoSayBack(z)
    [] a[1] = "GoBack"  -> DoGoBack(z)
    [] a[1] = "Healthy" -> DoHealthy(z)
    [] a[1] = "Keep"    -> DoKeep(z)

Requests ==
  {<<"Put", m>> : m \in Offered} \cup {<<"Write", m>> : m \in Offered \ {"twin"}}
  \cup {<<"SayYes", "mine", k>> : k \in IF "mine" \in Offered THEN {"install", "try"} ELSE {}}
  \cup {<<"Hash">>, <<"Judge">>, <<"Compare">>, <<"Switch">>, <<"SayBack">>, <<"GoBack">>, <<"Healthy">>, <<"Keep">>}
\* The supervisor's three questions come in this order.
Asked(z, a) == (a[1] = "Compare" => z.ram.pass # None /\ ~z.ram.sure) /\ (a[1] = "Switch" => z.ram.sure)

-----------------------------------------------------------------------------
\* The disk, the power, and what really happened

NothingLoose == [k \in Cell |-> {}]
OneStep(z, e) ==
  CASE e.op = "meta"  -> [z EXCEPT !.meta = e.meta]
    [] e.op = "flush" -> [z EXCEPT !.loose = NothingLoose]
    [] e.op = "sector" -> [z EXCEPT !.loose[e.cell] = @ \cup {z.cell[e.slot][e.cell]}, !.cell[e.slot][e.cell] = e.is]
RECURSIVE Steps(_, _)
Steps(z, fx) == IF fx = <<>> THEN z ELSE Steps(OneStep(z, Head(fx)), Tail(fx))

\* The power goes: each loose sector keeps what it had or gets what was written.
Cuts(z) ==
  IF z.run = Off THEN {z}
  ELSE LET t == IF Mine(z) = Off THEN 1 - z.run ELSE Other(z)
           may(k) == z.loose[k] \cup {z.cell[t][k]}
       IN {[z EXCEPT !.cell[t] = <<a, b, c>>, !.loose = NothingLoose, !.run = Off, !.ram = Fresh, !.truth.said = <<>>]
             : a \in may(1), b \in may(2), c \in may(3)}

(* truth.said   the person's yes that was not used yet, and to what       *)
(* truth.as     for each slot, on whose word its system was put there      *)
(* truth.ran    for each slot, whether that very system has run well       *)
(* truth.starts for a system the person only tries, its starts so far       *)
(* truth.floor  the version the person can rely on not to go below         *)
(* truth.short  the starts in a row that the power cut short before the     *)
(*              system had run for its health period                       *)
Less(a, b) == IF a < b THEN a ELSE b
Patience == Tries - 1
Truth(z, a, d, n) ==   \* once the first n writes of request `a` are done; d is Do(z, a)
  LET t == Other(z)  done == d.out = "ok" /\ n = Len(d.fx)  begun == d.out = "ok" /\ n > 0 IN
  CASE a[1] = "SayYes" /\ done -> [z.truth EXCEPT !.said = <<a[2], a[3]>>]
    [] a[1] = "Put"    -> [z.truth EXCEPT !.said = <<>>]
    [] a[1] = "Write" /\ begun -> [z.truth EXCEPT !.as[t] = "nobody", !.ran[t] = FALSE]
    [] a[1] = "Switch" /\ done ->
         LET m == z.cell[t][1] IN
         [z.truth EXCEPT !.as[t] = IF Systems[m].by = "release" THEN "release"
                                   ELSE IF z.truth.said # <<>> /\ z.truth.said[1] = m THEN z.truth.said[2]
                                   ELSE "nobody",
                         !.said = <<>>, !.starts[t] = 0, !.ran[t] = FALSE]
    [] a[1] = "GoBack" /\ begun -> [z.truth EXCEPT !.floor = Less(@, Systems[z.cell[t][1]].ver), !.starts[t] = 0]
    [] a[1] = "Healthy" /\ n = Len(d.fx) ->
         [z.truth EXCEPT !.ran[z.run] = TRUE, !.floor = IF done THEN Systems[System(z)].ver ELSE @, !.short = 0]
    [] a[1] = "Keep" /\ done /\ n > 0 -> [z.truth EXCEPT !.as[z.run] = "install", !.floor = Systems[System(z)].ver]
    [] OTHER -> z.truth

Request(a) ==
  /\ run # Off /\ Systems[System(Now)].runs
  /\ Asked(Now, a)
  /\ LET d == Do(Now, a)
         z(n) == [Steps(Now, SubSeq(d.fx, 1, n)) EXCEPT !.truth = Truth(Now, a, d, n)]
     IN \/ Becomes([z(Len(d.fx)) EXCEPT !.ram = d.ram]) /\ did' = a
        \/ \E n \in 1..Len(d.fx) - 1 : \E y \in Cuts(z(n)) :
             Becomes(y) /\ did' = <<"power cut in", a, "after", n>>

\* A system that runs badly does nothing but restart (a hang ends the same way:
\* trial_watchdog.h). So does any other, at any time.
PowerCut == run # Off /\ \E y \in Cuts(Now) : Becomes(y) /\ did' = <<"power cut">>

\* A component failed: the supervisor starts all of them again, and nothing else restarts.
Again ==
  /\ run # Off /\ Systems[System(Now)].runs /\ ram # Opened(Now)
  /\ Becomes([Now EXCEPT !.ram = Opened(Now), !.truth.said = <<>>]) /\ did' = <<"components start again">>

PowerOn ==
  /\ run = Off
  /\ LET b == BootloaderRun(meta)
         z(n) == [Now EXCEPT !.meta = Last(meta, SubSeq(b.steps, 1, n))]
         all == z(Len(b.steps))
     IN \/ \E n \in 1..Len(b.steps) - 1 :
             Becomes([z(n) EXCEPT !.truth.short = Less(@ + 1, Patience + 1)]) /\ did' = <<"power cut in the bootloader after", n>>
        \/ b.slot # Off /\ ~Whole(cell[b.slot])
           /\ Becomes(all) /\ did' = <<"its loader refuses the image", b.slot>>
        \/ b.slot # Off /\ Whole(cell[b.slot])
           /\ Becomes([all EXCEPT !.run = b.slot, !.ram = Opened([all EXCEPT !.run = b.slot]), !.truth.starts[b.slot] = IF truth.as[b.slot] = "try" THEN Less(@ + 1, 2) ELSE 0,
                        !.truth.short = IF Systems[cell[b.slot][1]].runs THEN Less(@ + 1, Patience + 1) ELSE @])
           /\ did' = <<"power on">>

Init ==
  /\ meta = [rec |-> IF Play THEN (0 :> Rec(3, TRUE, 0, TRUE, FALSE) @@ 1 :> Rec(0, FALSE, 0, FALSE, TRUE))
                     ELSE (0 :> Rec(7, FALSE, Tries, TRUE, FALSE) @@ 1 :> Rec(7, FALSE, 0, FALSE, FALSE)),
             lun |-> 0]
  /\ cell = (0 :> <<"factory", "factory", "factory">> @@ 1 :> <<None, None, None>>)
  /\ loose = NothingLoose /\ run = Off /\ ram = Fresh
  /\ truth = [said |-> <<>>, as |-> (0 :> "release" @@ 1 :> "nobody"), ran |-> (0 :> TRUE @@ 1 :> FALSE),
              starts |-> (0 :> 0 @@ 1 :> 0), floor |-> 1, short |-> 0]
  /\ did = <<"factory">>
Next == (\E a \in Requests : Request(a)) \/ PowerCut \/ Again \/ PowerOn
Spec == Init /\ [][Next]_<<meta, cell, loose, run, ram, truth, did>>
\* States that differ only in how they were reached are one state (VIEW).
Apart == Now

-----------------------------------------------------------------------------
\* The promises

\* A system runs only if a pinned key signed it, or the person said yes to that very one.
OnlyTrusted == run # Off => truth.as[run] # "nobody" /\ Systems[System(Now)].by # "nobody"

\* A slot the bootloader would start holds one whole system, never part of one.
OnlyWhole == run = Off => \A i \in Slot : Bootable(meta.rec[i]) => Whole(cell[i])

\* Wherever the power went, switching on (as often as it takes) ends in a system that
\* runs. On the Moto G Play this has a limit that is Motorola's: its bootloader takes the
\* proven mark from a system it goes back to and gives it seven tries, so the power may
\* cut six starts in a row short, but not seven.
RECURSIVE Fate(_, _)
Fate(m, tries) ==
  LET b == BootloaderRun(m)  e == Last(m, b.steps) IN
  /\ b.slot # Off /\ tries > 0
  /\ \/ Whole(cell[b.slot]) /\ Systems[cell[b.slot][1]].runs
     \/ Fate(e, tries - 1)
AlwaysStarts == run = Off /\ (Play => truth.short <= Patience) => Fate(meta, 3 * Tries)

\* A slot counts as proven only if the very system in it has run well on this phone.
ProvenHasRun == \A i \in Slot : meta.rec[i].ok /\ ~meta.rec[i].bad => truth.ran[i]

\* While an unproven system runs, the one before it is there to go back to.
WayBack == run # Off /\ ~meta.rec[run].ok =>
  \/ truth.ran[run]
  \/ LET o == 1 - run IN Bootable(meta.rec[o]) /\ truth.ran[o] /\ Whole(cell[o])

\* A yes to trying a system is one start of it, not an install.
TryIsOnce == \A i \in Slot : truth.as[i] = "try" =>
  /\ truth.starts[i] <= 1
  /\ Bootable(meta.rec[i]) => ~meta.rec[i].ok

\* No update takes the phone below a version that has proven itself; only the
\* person's own yes to going back does.
NoRollback == run # Off => Systems[System(Now)].ver >= truth.floor

-----------------------------------------------------------------------------
\* Broken on purpose: test_tla.py puts each of these in the place of the operator
\* it is named after and expects the checker to object.

GuardSteps_never(z) == <<>>
SwitchSteps_recordsFirst(m, i, once) ==      \* the boot LUN last, as it once was
  LET t  == 1 - i
      m1 == [m  EXCEPT !.rec[i] = Demoted(@, once)]
      m2 == [m1 EXCEPT !.rec[t] = Armed(@, once)]
  IN <<m1, m2, [m2 EXCEPT !.lun = t]>>
Permitted_always(r, m) == TRUE
Approved_always(r, m) == TRUE
Judgement_ignoresVersion(z, m) == IF Systems[m].by = "nobody" THEN "signature" ELSE IF ~Approved(z.ram, m) THEN "approval" ELSE "ok"
Judgement_ignoresSignature(z, m) == "ok"
Proven_always(z) == TRUE
DoPut_keepsYes(z, m) == [fx |-> <<>>, out |-> "ok", ram |-> [z.ram EXCEPT !.put = m, !.hash = "no", !.judged = FALSE]]
Judged_always(r) == TRUE     \* as it was until this model was written
DoWrite_keepsHash(z, m) ==
  LET t == Other(z) IN
  IF z.ram.put # None /\ ~Permitted(z.ram, z.ram.put) THEN Refuse(z, "approval")
  ELSE IF ~z.ram.shut /\ ~Proven(z) THEN Refuse(z, "trial")
  ELSE [fx |-> GuardSteps(z) \o <<Sector(t, 1, Image(m)), Sector(t, 2, Image(m))>>, out |-> "ok", ram |-> Guarded(z.ram)]
Settled_never == <<>>
DoHash_noFlush(z) ==
  IF z.ram.hash # "no" THEN Refuse(z, "order")
  ELSE [fx |-> <<>>, out |-> "ok", ram |-> [z.ram EXCEPT !.hash = ReadBack(z.cell[Other(z)])]]
OnlyTried_never(m, i) == FALSE
Waits_never(m, c, i) == FALSE     \* as it was until this model was written
Patience_seven == Tries           \* the power cuts every start short, and Motorola's bootloader gives up
=============================================================================
