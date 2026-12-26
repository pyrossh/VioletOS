------------------------------- MODULE Vault -------------------------------
(***************************************************************************)
(* The passcode and the key of the phone's data.                           *)
(*                                                                         *)
(* The data is encrypted under a volume key. The disk holds that key only  *)
(* wrapped, under the phone's root key and the passcode, in a key block    *)
(* that also counts wrong passcodes. The block is kept twice; every change *)
(* goes over the older copy. The checker makes every request in every      *)
(* order (the one asking may be a thief who tries passcodes and pulls the  *)
(* battery) and cuts the power before, between and after all writes.       *)
(*                                                                         *)
(* Shipped code this follows, request by request (conform/vault.rs runs    *)
(* both and test_tla.py compares them): services/storage/crypt/keys.rs     *)
(* (unlock, set_pin, set_access, format, Throttle).                        *)
(*                                                                         *)
(* A sector that is being written when the power goes holds what it held,  *)
(* or what was written, or nothing that reads (its seal then says so).     *)
(*                                                                         *)
(* Assumed, not checked: HMAC and the wrap cannot be broken, and the root  *)
(* key does not leave the phone. Known to                                  *)
(* be open (keys.rs says so): somebody who writes the raw disk can put an  *)
(* older copy of the block back, and with it an older count; test_tla.py   *)
(* expects the checker to find that when RawDisk is TRUE.                  *)
(***************************************************************************)
EXTENDS Integers, Sequences, TLC

CONSTANTS
  Passcodes,   \* the passcodes somebody may type
  Free,        \* wrong ones in a row before any waiting: 5 (keys.rs FREE_ATTEMPTS)
  Most,        \* how many wrong ones in a row the checker follows
  RawDisk      \* TRUE: a thief can also write the disk directly

NoCode == "none"      \* no passcode is set, or none was given
Blank  == [gen |-> 0, wrong |-> 0, code |-> NoCode, key |-> 0, usb |-> FALSE]   \* an erased copy, or one that does not read
Copy   == {0, 1}

VARIABLES
  disk,    \* the two copies of the key block, as a read returns them
  loose,   \* for each copy, what a power cut may leave instead
  ram,     \* Storage's memory: is the phone on, the volume key, what is waited for
  truth,   \* what really happened, for the promises only
  did      \* the last step, for whoever reads a counterexample
Now == [disk |-> disk, loose |-> loose, ram |-> ram, truth |-> truth]
Becomes(z) == disk' = z.disk /\ loose' = z.loose /\ ram' = z.ram /\ truth' = z.truth

-----------------------------------------------------------------------------
\* keys.rs, request by request. Do(z, a): its writes in order, among them the moment a
\* passcode is checked; its answer; and Storage's memory after it.

Newest(d) == IF d[1].gen > d[0].gen THEN 1 ELSE 0
Block(d)  == d[Newest(d)]
\* The other copy holds the same wrapped key and the same USB access.
Current(d) == LET o == d[1 - Newest(d)]  b == Block(d) IN
  o.gen > 0 /\ o.code = b.code /\ o.key = b.key /\ o.usb = b.usb

Write(at, b) == [op |-> "write", at |-> at, is |-> b]
Flush        == [op |-> "flush"]
Opens(p, b)  == p = b.code                 \* does this passcode open the block?
Check(p, b)  == [op |-> "check", code |-> p, right |-> Opens(p, b)]

\* The next generation, over the older copy, flushed. A list of blocks: one after another.
RECURSIVE Store(_, _)
Store(d, blocks) ==
  IF blocks = <<>> THEN <<>>
  ELSE LET at == 1 - Newest(d)
           b  == [Head(blocks) EXCEPT !.gen = Block(d).gen + 1]
       IN <<Write(at, b), Flush>> \o Store([d EXCEPT ![at] = b], Tail(blocks))

Waiting(r, b) == IF r.primed THEN r.wait ELSE IF b.wrong >= Free THEN b.wrong ELSE 0

\* What every use of a passcode starts with. `then`: the blocks to store once it was right.
Attempt(z, p, then) ==
  LET b == Block(z.disk)
      wait    == Waiting(z.ram, b)
      primed  == [z.ram EXCEPT !.primed = TRUE, !.wait = wait]
      counted == [b EXCEPT !.wrong = @ + 1]
      cleared == [b EXCEPT !.wrong = 0]
      open    == [primed EXCEPT !.key = b.key, !.wait = 0]
      first   == Store(z.disk, <<counted>>)
      after   == [z.disk EXCEPT ![1 - Newest(z.disk)] = first[1].is]
  IN CASE b.gen = 0 -> [fx |-> <<>>, out |-> "blank", ram |-> z.ram]
       [] b.gen > 0 /\ b.code = NoCode ->
            [fx |-> <<Check(NoCode, b)>> \o Store(z.disk, (IF Current(z.disk) THEN <<>> ELSE <<b>>) \o then),
             out |-> "ok", ram |-> [z.ram EXCEPT !.key = b.key]]
       [] b.gen > 0 /\ b.code # NoCode /\ p = NoCode -> [fx |-> <<>>, out |-> "needed", ram |-> z.ram]
       [] b.gen > 0 /\ b.code # NoCode /\ p # NoCode /\ wait > 0 -> [fx |-> <<>>, out |-> "wait", ram |-> primed]
       [] OTHER ->
            IF Opens(p, b)
            THEN [fx |-> first \o <<Check(p, b)>> \o Store(after, <<cleared>> \o then), out |-> "ok", ram |-> open]
            ELSE [fx |-> first \o <<Check(p, b)>>, out |-> "wrong",
                  ram |-> [primed EXCEPT !.wait = IF counted.wrong >= Free THEN counted.wrong ELSE 0]]

DoUnlock(z, p) == Attempt(z, p, <<>>)

\* Setting the passcode that is set already is left out: the same to the person.
DoSetCode(z, old, new) ==
  LET n == [Block(z.disk) EXCEPT !.wrong = 0, !.code = new] IN Attempt(z, old, <<n, n>>)

\* Display asks this only over an open volume (mount.rs).
DoSetUsb(z, on) ==
  LET n == [Block(z.disk) EXCEPT !.usb = on] IN
  [fx |-> Store(z.disk, <<n, n>>), out |-> "ok", ram |-> z.ram]

\* A new phone, or an erase: a new volume key, and no copy of the old one. Every header
\* sector is zeroed first. mount.rs asks for it only when there is no block it could open.
\* (Should the lock screen ever offer an erase: cut short after the first zero it leaves
\* the older copy, whose count of wrong passcodes is one lower. `Allowed` leaves that out.)
DoFormat(z) ==
  LET k == 1 + (IF Block(z.disk).key = 1 THEN 1 ELSE 0)
      b(g) == [gen |-> g, wrong |-> 0, code |-> NoCode, key |-> k, usb |-> FALSE]
  IN [fx |-> <<Write(0, Blank), Write(1, Blank), Flush, Write(0, b(1)), Flush, Write(1, b(2)), Flush>>,
      out |-> "ok", ram |-> [z.ram EXCEPT !.key = k]]

Do(z, a) ==
  CASE a[1] = "Unlock"  -> DoUnlock(z, a[2])
    [] a[1] = "SetCode" -> DoSetCode(z, a[2], a[3])
    [] a[1] = "SetUsb"  -> DoSetUsb(z, a[2])
    [] a[1] = "Format"  -> DoFormat(z)
    [] a[1] = "Rest"    -> [fx |-> <<>>, out |-> "ok", ram |-> [z.ram EXCEPT !.wait = 0]]   \* the waiting time passes

Codes == Passcodes \cup {NoCode}
Requests ==
  {<<"Unlock", p>> : p \in Codes} \cup {<<"SetCode", p, n>> : p, n \in Codes}
  \cup {<<"SetUsb", on>> : on \in BOOLEAN} \cup {<<"Format">>, <<"Rest">>}
Allowed(z, a) ==
  /\ a[1] = "SetCode" => a[3] # Block(z.disk).code
  /\ a[1] = "SetUsb"  => z.ram.key # 0 /\ Block(z.disk).gen > 0
  /\ a[1] = "Format"  => Block(z.disk).gen = 0 \/ (z.ram.key # 0 /\ Block(z.disk).wrong = 0)
  /\ a[1] = "Rest"    => z.ram.wait > 0
  /\ a[1] \in {"Unlock", "SetCode"} => Block(z.disk).wrong < Most

-----------------------------------------------------------------------------
\* The disk, the power, and what really happened

NothingLoose == [c \in Copy |-> {}]
Off == [on |-> FALSE, key |-> 0, primed |-> FALSE, wait |-> 0]

(* truth.codes   the passcodes that may be set: the last one agreed on, or  *)
(*               two after a change that the power cut short                *)
(* truth.wrong   the wrong ones tried since the last right one              *)
(* truth.rested  the waiting time for them has passed since the last one    *)
(*               and since the phone was switched on                        *)
(* truth.hasty   one was tried although it had not                          *)
(* truth.opened  a passcode that may be set was given since then, or none   *)
(*               was set                                                    *)
(* truth.key     the volume key of the data that is there                   *)
(* truth.usbOff  the person was told that USB access is off                 *)
OneStep(z, e) ==
  CASE e.op = "write" -> [z EXCEPT !.loose[e.at] = @ \cup {z.disk[e.at]}, !.disk[e.at] = e.is]
    [] e.op = "flush" -> [z EXCEPT !.loose = NothingLoose]
    [] e.op = "check" ->
         IF e.right THEN [z EXCEPT !.truth.opened = e.code \in z.truth.codes, !.truth.wrong = 0, !.truth.codes = {e.code},
                                   !.truth.hasty = @ \/ (z.truth.wrong >= Free /\ ~z.truth.rested)]
         ELSE [z EXCEPT !.truth.wrong = @ + 1, !.truth.rested = FALSE,
                        !.truth.hasty = @ \/ (z.truth.wrong >= Free /\ ~z.truth.rested)]
RECURSIVE Steps(_, _)
Steps(z, fx) == IF fx = <<>> THEN z ELSE Steps(OneStep(z, Head(fx)), Tail(fx))

\* A request that the power cut short after the writes `fx`: what the person wanted may or
\* may not have happened.
Begun(z, a, fx) ==
  CASE a[1] = "SetCode" /\ \E i \in 1..Len(fx) : fx[i].op = "check" /\ fx[i].right ->
         [z EXCEPT !.truth.codes = @ \cup {a[3]}]
    [] a[1] = "Format" -> [z EXCEPT !.truth.codes = @ \cup {NoCode}, !.truth.key = 0]
    [] a[1] = "SetUsb" -> [z EXCEPT !.truth.usbOff = FALSE]
    [] OTHER -> z
Done(z, a, d) ==
  LET y == [z EXCEPT !.ram = d.ram] IN
  CASE a[1] = "SetCode" /\ d.out = "ok" -> [y EXCEPT !.truth.codes = {a[3]}]
    [] a[1] = "Format" -> [y EXCEPT !.truth.codes = {NoCode}, !.truth.key = d.ram.key, !.truth.opened = TRUE,
                                    !.truth.wrong = 0, !.truth.usbOff = FALSE]
    [] a[1] = "SetUsb" -> [y EXCEPT !.truth.usbOff = ~a[2]]
    [] a[1] = "Rest" -> [y EXCEPT !.truth.rested = TRUE]
    [] OTHER -> y

\* The power goes: each loose copy keeps what it had, gets what was written, or neither.
Cuts(z) ==
  LET may(c) == IF z.loose[c] = {} THEN {z.disk[c]} ELSE z.loose[c] \cup {z.disk[c], Blank}
  IN {[z EXCEPT !.disk = (0 :> a @@ 1 :> b), !.loose = NothingLoose, !.ram = Off, !.truth.opened = FALSE, !.truth.rested = FALSE]
        : a \in may(0), b \in may(1)}

Request(a) ==
  /\ ram.on /\ Allowed(Now, a)
  /\ LET d == Do(Now, a) IN
     \/ Becomes(Done(Steps(Now, d.fx), a, d)) /\ did' = <<"done", a>>
     \/ \E n \in 1..Len(d.fx) - 1 : LET fx == SubSeq(d.fx, 1, n) IN
          \E y \in Cuts(Begun(Steps(Now, fx), a, fx)) : Becomes(y) /\ did' = <<"power cut in", a, "after", n>>
PowerCut == ram.on /\ \E y \in Cuts(Now) : Becomes(y) /\ did' = <<"power cut">>
PowerOn  == ~ram.on /\ Becomes([Now EXCEPT !.ram.on = TRUE]) /\ did' = <<"power on">>

\* A thief with a tool on the storage chip puts back what a copy held before.
PutBack ==
  /\ RawDisk /\ ~ram.on /\ \E c \in Copy : disk[c].wrong > 0
  /\ Becomes([Now EXCEPT !.disk = [c \in Copy |-> [disk[c] EXCEPT !.wrong = 0]]]) /\ did' = <<"an older copy put back">>

Init ==
  /\ disk = [c \in Copy |-> Blank] /\ loose = NothingLoose /\ ram = Off
  /\ truth = [codes |-> {NoCode}, wrong |-> 0, rested |-> FALSE, hasty |-> FALSE, opened |-> FALSE,
              key |-> 0, usbOff |-> FALSE]
  /\ did = <<"new phone">>
Next == (\E a \in Requests : Request(a)) \/ PowerCut \/ PowerOn \/ PutBack
Spec == Init /\ [][Next]_<<disk, loose, ram, truth, did>>

\* Generations count only against each other, so states that differ by a shift are one (VIEW).
Low(z)    == LET a == z.disk[0].gen  b == z.disk[1].gen IN IF a = 0 \/ (0 < b /\ b < a) THEN b ELSE a
Rel(z, b) == IF b.gen = 0 THEN b ELSE [b EXCEPT !.gen = @ - Low(z) + 1]
Apart == [disk |-> [c \in Copy |-> Rel(Now, disk[c])], loose |-> [c \in Copy |-> {Rel(Now, b) : b \in loose[c]}],
          ram |-> ram, truth |-> truth]

-----------------------------------------------------------------------------
\* The promises

\* Storage has the key of the data only if the passcode was given since the phone was
\* switched on, or none is set.
KeyNeedsPasscode == ram.key # 0 => truth.opened

\* Whenever the power goes, the disk knows of every wrong passcode that was tried.
EveryTryCounted == ~ram.on /\ Block(disk).gen > 0 => Block(disk).wrong >= truth.wrong

\* After too many wrong ones none is tried before the waiting time has passed. A
\* restart does not shorten it.
WaitsKept == ~truth.hasty

\* After a change cut short, one of the two passcodes opens the data; otherwise the one
\* agreed on does, and only that.
OldOrNew == ~ram.on /\ truth.key # 0 =>
  Block(disk).gen > 0 /\ Block(disk).code \in truth.codes /\ Block(disk).key = truth.key

\* While the phone is on and the data is open, no copy opens with a passcode of before.
OldCodeIsGone == ram.key # 0 /\ loose = NothingLoose => \A c \in Copy : disk[c].code \in truth.codes

\* Once the phone is erased, no copy of the old key is left.
ErasedIsGone == truth.key # 0 => \A c \in Copy : disk[c].key \in {0, truth.key}

\* Once USB access was turned off, no copy says it is on, so losing one does not bring it back.
UsbStaysOff == truth.usbOff /\ ram.on /\ loose = NothingLoose => \A c \in Copy : ~disk[c].usb

-----------------------------------------------------------------------------
\* Broken on purpose: test_tla.py puts each of these in the place of the operator
\* it is named after and expects the checker to object.

\* Counted, but not yet on the disk for sure when the passcode is checked.
RECURSIVE Store_noFlush(_, _)
Store_noFlush(d, blocks) ==
  IF blocks = <<>> THEN <<>>
  ELSE LET at == 1 - Newest(d)
           b  == [Head(blocks) EXCEPT !.gen = Block(d).gen + 1]
       IN <<Write(at, b)>> \o Store_noFlush([d EXCEPT ![at] = b], Tail(blocks))
\* Over the copy that counts, so a write cut short leaves only what was there two changes ago.
RECURSIVE Store_overTheNewest(_, _)
Store_overTheNewest(d, blocks) ==
  IF blocks = <<>> THEN <<>>
  ELSE LET at == Newest(d)
           b  == [Head(blocks) EXCEPT !.gen = Block(d).gen + 1]
       IN <<Write(at, b), Flush>> \o Store_overTheNewest([d EXCEPT ![at] = b], Tail(blocks))
\* Any passcode opens the block.
Opens_always(p, b) == TRUE
\* A restart forgets that somebody was waiting.
Waiting_forgets(r, b) == IF r.primed THEN r.wait ELSE 0
\* One copy written where two are needed.
DoSetUsb_once(z, on) ==
  [fx |-> Store(z.disk, <<[Block(z.disk) EXCEPT !.usb = on]>>), out |-> "ok", ram |-> z.ram]
DoSetCode_once(z, old, new) == Attempt(z, old, <<[Block(z.disk) EXCEPT !.wrong = 0, !.code = new]>>)
\* An erase that writes only the new block.
DoFormat_keepsOld(z) ==
  LET k == 1 + (IF Block(z.disk).key = 1 THEN 1 ELSE 0) IN
  [fx |-> Store(z.disk, <<[gen |-> 0, wrong |-> 0, code |-> NoCode, key |-> k, usb |-> FALSE]>>),
   out |-> "ok", ram |-> [z.ram EXCEPT !.key = k]]
=============================================================================
