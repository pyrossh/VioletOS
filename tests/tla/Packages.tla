------------------------------ MODULE Packages ------------------------------
(***************************************************************************)
(* The system's services, and how one of them is replaced.                 *)
(*                                                                         *)
(* The boot image brings all services in a catalog of its own. Installing  *)
(* or removing one writes a new catalog, the whole set again, to one of    *)
(* two banks on the disk and starts it on trial: a crash in its first 20   *)
(* seconds throws it away. The checker sends packages in every order,      *)
(* signed or forged, good or faulty, lets services crash at any time, and  *)
(* cuts the power before, between and after all writes.                    *)
(*                                                                         *)
(* Shipped code this follows (conform/packages.rs runs it, and test_tla.py *)
(* compares):                                                              *)
(*   the banks           system/package-manager/catalog_volume.rs          *)
(*   signature, floors,  system/package-manager/verify.rs                  *)
(*     trial                                                               *)
(*   what asks them      system/supervisor/supervisor.c: parse,            *)
(*                       update_catalog. Its restart loop is written out   *)
(*                       again in conform/ (supervisor.c, packages.rs).    *)
(*                                                                         *)
(* Assumed, not checked: signatures cannot be forged, and the boot image   *)
(* stays the same. Known to be open, and                                   *)
(* documented (system/package-manager/README.md): who writes the raw disk  *)
(* can put an older signed set back (RawDisk), and a set whose trial the   *)
(* power cut short counts as proven (`Untried`). test_tla.py expects the   *)
(* checker to find both. The Moto G Play has no package disk: it always    *)
(* runs what its boot image brings.                                        *)
(***************************************************************************)
EXTENDS Integers, Sequences, TLC

CONSTANTS
  Offered,   \* the packages somebody may send (names below)
  Crashes,   \* the crashes in a row that stop the phone: 5
  RawDisk    \* TRUE: somebody can also write the raw disk

\* No phone starts without its display; audio may be removed.
Parts == {"display", "audio"}
Each(of(_)) == [display |-> of("display"), audio |-> of("audio")]
None  == "none"
Package == [
  none     |-> [part |-> "none",    ver |-> 0, signed |-> FALSE, good |-> TRUE],
  display1 |-> [part |-> "display", ver |-> 1, signed |-> TRUE,  good |-> TRUE],
  display2 |-> [part |-> "display", ver |-> 2, signed |-> TRUE,  good |-> TRUE],    \* the boot image's
  display3 |-> [part |-> "display", ver |-> 3, signed |-> TRUE,  good |-> TRUE],
  display4 |-> [part |-> "display", ver |-> 4, signed |-> TRUE,  good |-> FALSE],   \* crashes
  audio1   |-> [part |-> "audio",   ver |-> 1, signed |-> TRUE,  good |-> TRUE],
  audio2   |-> [part |-> "audio",   ver |-> 2, signed |-> TRUE,  good |-> TRUE],    \* the boot image's
  audio3   |-> [part |-> "audio",   ver |-> 3, signed |-> TRUE,  good |-> TRUE],
  audio4   |-> [part |-> "audio",   ver |-> 4, signed |-> TRUE,  good |-> TRUE],
  audio5   |-> [part |-> "audio",   ver |-> 5, signed |-> TRUE,  good |-> FALSE],   \* crashes
  audio9   |-> [part |-> "audio",   ver |-> 9, signed |-> FALSE, good |-> TRUE] ]
Ver(k) == Package[k].ver

\* A catalog: one package of each part, or none, and its floor record: the versions of
\* before that the packages in it do not show.
Zero    == [display |-> 0, audio |-> 0]
Factory == [has |-> [display |-> "display2", audio |-> "audio2"], floor |-> Zero]   \* the boot image's
Nothing == [has |-> [display |-> None, audio |-> None], floor |-> Zero]
Runs(c) == \A p \in Parts : Package[c.has[p]].good

VARIABLES
  bank,    \* the two banks, as a read returns them
  loose,   \* for each sector of them, what a power cut may leave instead
  ram,     \* the supervisor's memory, gone when the phone is off
  truth,   \* what really happened, for the promises only
  did      \* the last step, for whoever reads a counterexample
Now == [bank |-> bank, loose |-> loose, ram |-> ram, truth |-> truth]
Becomes(z) == bank' = z.bank /\ loose' = z.loose /\ ram' = z.ram /\ truth' = z.truth

Max(a, b)   == IF a > b THEN a ELSE b
Highest(f, g) == LET of(p) == Max(f[p], g[p]) IN Each(of)

-----------------------------------------------------------------------------
\* The banks (catalog_volume.rs). A bank is two pieces of data, 1 and 2, and a descriptor,
\* 3: a generation and the checksum of the data, which here is the catalog itself.

Erased == [gen |-> 0, of |-> Nothing]
Empty  == <<Nothing, Nothing, Erased>>
Newest(d) == IF d[2][3].gen > d[1][3].gen THEN 2 ELSE 1
Reads(b)  == b[3].gen > 0 /\ b[1] = b[3].of /\ b[2] = b[3].of
\* The bank a start takes: the newest that reads as it was written, or none (0).
Load(d) == LET n == Newest(d) IN IF Reads(d[n]) THEN n ELSE IF Reads(d[3 - n]) THEN 3 - n ELSE 0

Put(b, k, v) == [op |-> "put", bank |-> b, cell |-> k, is |-> v]
Flush        == [op |-> "flush"]

\* Never over the bank that runs.
Target(d, active) == IF active # 0 THEN 3 - active ELSE 3 - Newest(d)
Commit(d, active, c) ==
  LET b == Target(d, active) IN
  <<Put(b, 1, c), Put(b, 2, c), Flush, Put(b, 3, [gen |-> d[Newest(d)][3].gen + 1, of |-> c]), Flush>>
Reject(b) == <<Put(b, 3, Erased), Flush>>

-----------------------------------------------------------------------------
\* The supervisor: Do(z, a) is what request (or event) `a` does in state z: its writes in
\* order, its answer, and the memory after it.

Off  == [run |-> Nothing, from |-> 0, on |-> FALSE, trial |-> FALSE, crashes |-> 0, proven |-> Zero, running |-> Zero]

\* parse: a catalog starts only if every package in it is signed, at or above the boot
\* image's version of its part and the catalog's own record, and the display is there.
AtLeast(k, v)  == k = None \/ Ver(k) >= v
Signed(k)      == k = None \/ Package[k].signed
Accepted(c) ==
  /\ \A p \in Parts : Signed(c.has[p]) /\ AtLeast(c.has[p], Ver(Factory.has[p])) /\ AtLeast(c.has[p], c.floor[p])
  /\ c.has["display"] # None

\* The components start, from the catalog that bank b holds or the boot image's.
Claims(c) == LET of(p) == Max(Ver(c.has[p]), c.floor[p]) IN Each(of)
Started(d, r, b) ==
  LET mine == b # 0 /\ Accepted(d[b][3].of)
      c    == IF mine THEN d[b][3].of ELSE Factory
  IN [r EXCEPT !.run = c, !.from = IF mine THEN b ELSE 0, !.on = TRUE, !.running = Claims(c)]
Booted(d) == Started(d, [Off EXCEPT !.proven = Claims(Factory)], Load(d))

\* A version may be installed at or above the boot image's, the running catalog's (with its
\* record), and all that ran well since the phone was switched on.
Installs(r, k) == LET p == Package[k].part IN
  Ver(k) >= Ver(Factory.has[p]) /\ Ver(k) >= r.proven[p] /\ Ver(k) >= r.running[p]

\* The catalog in which part p becomes k, with the versions seen so far on record.
Record(r, p, k) ==
  LET seen(q) == Max(Max(r.proven[q], r.running[q]), IF q = p THEN Ver(k) ELSE 0)
      of(q)   == IF seen(q) > Ver(Factory.has[q]) THEN seen(q) ELSE 0
  IN Each(of)
Composed(r, p, k) == [has |-> [r.run.has EXCEPT ![p] = k], floor |-> Record(r, p, k)]

Refuse(z) == [fx |-> <<>>, out |-> "no", ram |-> z.ram]
RECURSIVE Written(_, _)
Written(d, fx) == IF fx = <<>> THEN d ELSE
  Written(IF Head(fx).op = "put" THEN [d EXCEPT ![Head(fx).bank][Head(fx).cell] = Head(fx).is] ELSE d, Tail(fx))
\* A new catalog is on the disk; everything starts again with it, on trial.
Change(z, p, k) ==
  LET fx == Commit(z.bank, z.ram.from, Composed(z.ram, p, k))  d == Written(z.bank, fx) IN
  [fx |-> fx, out |-> "ok", ram |-> [Started(d, z.ram, fx[1].bank) EXCEPT !.trial = TRUE]]

\* Nothing is changed during a trial: the other bank then holds the last set known to run.
Busy(r) == r.trial
DoInstall(z, k) ==
  IF ~Busy(z.ram) /\ Signed(k) /\ Installs(z.ram, k) THEN Change(z, Package[k].part, k) ELSE Refuse(z)
DoRemove(z, p) ==
  IF ~Busy(z.ram) /\ p # "display" /\ z.ram.run.has[p] # None THEN Change(z, p, None) ELSE Refuse(z)

\* A component crashed (or hangs, which counts the same). Only a catalog on trial is thrown
\* away; anything else starts again as it is.
Rejects(r) == r.from # 0 /\ r.trial
DoCrash(z) ==
  LET fx == IF Rejects(z.ram) THEN Reject(z.ram.from) ELSE <<>>
      d  == Written(z.bank, fx)
      r  == [z.ram EXCEPT !.trial = FALSE, !.crashes = @ + 1]
  IN IF r.crashes >= Crashes THEN [fx |-> fx, out |-> "stops", ram |-> [Off EXCEPT !.on = TRUE]]
     ELSE [fx |-> fx, out |-> "again", ram |-> Started(d, r, IF Rejects(z.ram) THEN Load(d) ELSE r.from)]

\* 20 seconds without a crash.
DoWell(z) == [fx |-> <<>>, out |-> "ok",
  ram |-> [z.ram EXCEPT !.trial = FALSE, !.crashes = 0, !.proven = Highest(@, z.ram.running)]]

Do(z, a) ==
  CASE a[1] = "Install" -> DoInstall(z, a[2])
    [] a[1] = "Remove"  -> DoRemove(z, a[2])
    [] a[1] = "Crash"   -> DoCrash(z)
    [] a[1] = "Well"    -> DoWell(z)
Requests == {<<"Install", k>> : k \in Offered} \cup {<<"Remove", p>> : p \in Parts} \cup {<<"Crash">>, <<"Well">>}
Asked(z, a) == z.ram.run # Nothing /\ (a[1] = "Well" => Runs(z.ram.run))

-----------------------------------------------------------------------------
\* The disk, the power, and what really happened

NothingLoose == [b \in 1..2 |-> [k \in 1..3 |-> {}]]
OneStep(z, e) ==
  CASE e.op = "put"   -> [z EXCEPT !.loose[e.bank][e.cell] = @ \cup {z.bank[e.bank][e.cell]}, !.bank[e.bank][e.cell] = e.is]
    [] e.op = "flush" -> [z EXCEPT !.loose = NothingLoose]
RECURSIVE Steps(_, _)
Steps(z, fx) == IF fx = <<>> THEN z ELSE Steps(OneStep(z, Head(fx)), Tail(fx))

(* truth.may      what the next start may bring (or runs now)             *)
(* truth.before   what ran before the catalog on trial                    *)
(* truth.ran      for each part, the highest version that has run well    *)
(* truth.untried  the power cut a trial short, and no set has run well    *)
(*                since                                                   *)
Cuts(z) ==
  LET may(b, k) == z.loose[b][k] \cup {z.bank[b][k]} \cup (IF k = 3 /\ z.loose[b][k] # {} THEN {Erased} ELSE {})   \* (or a descriptor that does not read)
      whole(b)  == {<<x, y, w>> : x \in may(b, 1), y \in may(b, 2), w \in may(b, 3)}
  IN {[z EXCEPT !.bank = <<one, two>>, !.loose = NothingLoose, !.ram = Off,
                !.truth.untried = @ \/ z.ram.trial, !.truth.before = Nothing] : one \in whole(1), two \in whole(2)}

Truth(z, a, d, n) ==    \* once the first n writes of `a` are done; d is Do(z, a)
  LET t == z.truth  done == n = Len(d.fx) IN
  CASE a[1] \in {"Install", "Remove"} /\ d.out = "ok" ->
         LET c == d.fx[1].is IN
         IF done THEN [t EXCEPT !.may = {c}, !.before = z.ram.run]
         ELSE IF n < 4 THEN t
         ELSE [t EXCEPT !.may = @ \cup {c}, !.untried = TRUE]
    [] a[1] = "Crash" /\ d.fx # <<>> ->
         IF done THEN [t EXCEPT !.may = {t.before}, !.before = Nothing] ELSE [t EXCEPT !.may = @ \cup {t.before}]
    [] a[1] = "Well" ->
         LET of(p) == Max(t.ran[p], Ver(z.ram.run.has[p])) IN
         [t EXCEPT !.ran = Each(of), !.untried = FALSE, !.before = Nothing]
    [] OTHER -> t

Untried == truth.untried

Request(a) ==
  /\ Asked(Now, a)
  /\ LET d == Do(Now, a)
         z(n) == [Steps(Now, SubSeq(d.fx, 1, n)) EXCEPT !.truth = Truth(Now, a, d, n)]
     IN \/ Becomes([z(Len(d.fx)) EXCEPT !.ram = d.ram]) /\ did' = a
        \/ \E n \in 1..Len(d.fx) - 1 : \E y \in Cuts(z(n)) :
             Becomes(y) /\ did' = <<"power cut in", a, "after", n>>
PowerCut == ram.on /\ \E y \in Cuts(Now) : Becomes(y) /\ did' = <<"power cut">>
PowerOn  == ~ram.on /\ Becomes([Now EXCEPT !.ram = Booted(bank)]) /\ did' = <<"power on">>

\* What somebody who writes the disk may put there: an older set, a package that is older than
\* the boot image's, a forged one, no display, a package below the set's own record.
Set(display, audio, record) ==
  [has |-> [display |-> display, audio |-> audio], floor |-> [display |-> 0, audio |-> record]]
Planted == {Set("display2", "audio2", 0), Set("display2", "audio1", 0), Set("display2", "audio9", 0),
            Set(None, "audio2", 0), Set("display2", "audio2", 3)}
Plant ==
  /\ RawDisk /\ ~ram.on
  /\ \E c \in Planted : LET b == 3 - Newest(bank) IN
       /\ Becomes([Now EXCEPT !.bank[b] = <<c, c, [gen |-> bank[Newest(bank)][3].gen + 1, of |-> c]>>,
                              !.truth.may = @ \cup {c}])
       /\ did' = <<"somebody writes the disk", b, c>>

Init ==
  /\ bank = <<Empty, Empty>> /\ loose = NothingLoose /\ ram = Off
  /\ truth = [may |-> {Factory}, before |-> Factory, ran |-> Zero, untried |-> FALSE]
  /\ did = <<"new phone">>
Next == (\E a \in Requests : Request(a)) \/ PowerCut \/ PowerOn \/ Plant
Spec == Init /\ [][Next]_<<bank, loose, ram, truth, did>>

\* States that differ only in this are one (VIEW): generations count only against each other,
\* and of a piece of data only whether it is the one its descriptor stands for.
Older(b) == bank[b][3].gen < bank[3 - b][3].gen
Seen(b)  == LET d == bank[b][3] IN
  IF d.gen = 0 THEN <<>> ELSE <<Older(b), d.of, bank[b][1] = d.of, bank[b][2] = d.of>>
Apart == [bank |-> <<Seen(1), Seen(2)>>, loose |-> loose, ram |-> ram, truth |-> truth]

-----------------------------------------------------------------------------
\* The promises

\* Only signed packages run, whatever is on the disk.
OnlySigned == \A p \in Parts : ram.run.has[p] = None \/ Package[ram.run.has[p]].signed

\* None runs below the version the boot image brings, whatever is on the disk.
NotBelow(k, v) == k = None \/ Ver(k) >= v
NotBelowFactory == \A p \in Parts : NotBelow(ram.run.has[p], Ver(Factory.has[p]))

\* None runs below a version of it that has run well on this phone: not after a crash, a
\* power cut, or its removal.
NoDowngrade == \A p \in Parts : NotBelow(ram.run.has[p], truth.ran[p])

\* An install or a removal happens as a whole or not at all, and nothing else changes the set.
OldOrNew ==
  LET next == Booted(bank).run IN
  IF ram.on THEN ram.run \in truth.may \cup {Nothing} ELSE next \in truth.may

\* Whatever was sent, the phone starts a set of services that runs. The one exception is
\* known: a set whose trial the power cut short is taken for proven.
AlwaysRuns == ~ram.on /\ ~Untried => Runs(Booted(bank).run)

-----------------------------------------------------------------------------
\* Broken on purpose: test_tla.py puts each of these in the place of the operator
\* it is named after and expects the checker to object.

Signed_unchecked(k) == TRUE
AtLeast_never(k, v) == TRUE
Installs_anything(r, k) == TRUE
Record_forgets(r, p, k) == Zero                   \* the versions of removed parts are not kept
Target_same(d, active) == IF active # 0 THEN active ELSE Newest(d)    \* over the bank that runs
Reads_unchecked(b) == b[3].gen > 0                \* no checksum, and the descriptor first
Commit_descriptorFirst(d, active, c) ==
  LET b == Target(d, active) IN
  <<Put(b, 3, [gen |-> d[Newest(d)][3].gen + 1, of |-> c]), Put(b, 1, c), Put(b, 2, c), Flush>>
Busy_never(r) == FALSE                            \* as it was until this model was written
Rejects_never(r) == FALSE
Rejects_always(r) == r.from # 0                   \* a crash brings the older set back at any time
Untried_ignored == FALSE
=============================================================================
