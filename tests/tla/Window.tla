------------------------------- MODULE Window -------------------------------
(***************************************************************************)
(* Whose turn it is with the window.                                       *)
(*                                                                         *)
(* Files and the apps' programs come from Storage to the file bridge       *)
(* through 64 KiB of memory that only the two share. What the bridge asks  *)
(* for, and whose turn it is, stands in a page beside it. They cannot call *)
(* each other: Runtime is between them, and calls Storage for the bridge.  *)
(* It may be in evil hands: then it calls whenever it likes, as often as   *)
(* it likes or never, and tells the bridge what it likes. The two run on   *)
(* different cores, so one can do anything between two accesses of the     *)
(* other to the memory; and what one has done there the other is only sure *)
(* to see once it has read, with "Acquire", a turn that was written after  *)
(* it with "Release".                                                      *)
(*                                                                         *)
(* Shipped code this follows: services/storage/turn.rs, which both of them *)
(* include. conform/window.rs plays every access it makes to the memory.   *)
(*                                                                         *)
(* Assumed, not checked: nobody else has this memory (tools/cap_verify,    *)
(* and `Where` in Phone.tla). Left out: what a request does; a look at the *)
(* turn that finds an older one, which is as if it had been earlier        *)
(* (compare-and-swap never does); and a Storage that fails: then the       *)
(* supervisor starts everything again, with new memory.                    *)
(***************************************************************************)
EXTENDS Integers, Sequences, TLC

CONSTANTS
  Most,   \* how many requests the bridge makes
  Has     \* what there is: a Runtime that "lies", and "faults" of the bridge with it

VARIABLES
  w,      \* the memory, what each side is about to do to it, and what the promises are about
  did     \* the last step, for the reader and for conform/

\* w.turn     "free", "asked", "taken" or "answered"
\* w.cells    what was written last: 1 and 2 are the halves of the window, 3 to 5 the words of the page beside it
\* w.new      the cells each side has touched and the other one is not sure to see yet
\* w.with     those of them that it will be sure to see once it reads the turn with "Acquire"
\* w.bridge   n: the number of its request. todo: what it still does to the memory for it. sees: what it has read.
\*            lost: it failed during this one, and only wants the window back
\* w.storage  the same, for the request it works on; with nothing to do it waits to be called
\* w.rung     a Runtime that does not lie: "no", nothing to do; "yes", it calls Storage; "in", Storage is at it; "back"
\* w.asked, w.done, w.over: how often the bridge asked, what Storage did, and how each request ended for the bridge

-----------------------------------------------------------------------------
(* What the two do to the memory, one access after another. *)

Put(c)      == <<"put", c>>
Get(c)      == <<"get", c>>
HandOver(t) == <<"turn", t, "Release">>
Look        == <<"look", "Acquire">>
Take        == <<"take", "Acquire">>

\* The bridge fills the window, asks (Turn::ask), and looks what came of it (Turn::finish).
Asking  == <<Put(1), Put(2), <<"free?", "Relaxed">>, Put(3), Put(4), Put(5), HandOver("asked"), Look>>
\* There is an answer (Turn::finish). It takes it out of the window.
Hears   == <<Get(3), Get(4), Get(5), <<"turn", "free", "Relaxed">>>>
Reads   == <<Get(1), Get(2)>>
\* After a fault it starts with this (data.rs `after_fault`).
Again   == <<Look>>
\* Storage was called and has taken a request (Turn::serve). It reads it, does it, and answers.
Serving == <<Get(3), Get(4), Get(5), Get(1), Get(2), Put(1), Put(2), Put(3), Put(4), Put(5), HandOver("answered")>>

Sides    == {"bridge", "storage"}
Other(s) == IF s = "bridge" THEN "storage" ELSE "bridge"
\* Side s touches a cell, reads the turn, and writes it.
Touched(z, s, c)      == [z EXCEPT !.new[s] = @ \cup {c}, !.with[s] = @ \ {c}]
Read(z, s, how)       == IF how = "Acquire" THEN [z EXCEPT !.new[Other(s)] = @ \ z.with[Other(s)]] ELSE z
Written(z, s, t, how) == [z EXCEPT !.turn = t, !.with = [x \in Sides |-> IF x = s /\ how = "Release" THEN z.new[s] ELSE {}]]
\* (Compare-and-swap changes the turn and nothing that comes with it.)

\* The request, or answer, that these are all the parts of. 0: they are none, or a mixture.
Whole(kind, sees) == IF \E n \in 1..Most : \A i \in DOMAIN sees : sees[i] = <<kind, n>> THEN sees[1][2] ELSE 0

-----------------------------------------------------------------------------
(* The bridge. *)

\* It goes by the turn, and not by what Runtime says.
GoesBy(t)    == t
\* Compare-and-swap: it gets a request back only if it is still there.
TakesBack(t) == t = "asked"

Rung(z, x) == IF "lies" \in Has THEN z ELSE [z EXCEPT !.rung = x]
Failed     == <<"failed", 0>>
\* This request is over, and it makes the next one.
Over(z, how) ==
  [z EXCEPT !.over[z.bridge.n] = IF z.bridge.lost THEN <<"lost", 0>> ELSE how,
            !.bridge = [n |-> IF @.n < Most THEN @.n + 1 ELSE @.n, todo |-> IF @.n < Most THEN Asking ELSE <<>>, sees |-> <<>>, lost |-> FALSE]]
\* It has done one thing, and goes on.
On(z) == IF Len(z.bridge.todo) > 1 THEN [z EXCEPT !.bridge.todo = Tail(@)] ELSE Over(z, <<"took", Whole("answer", z.bridge.sees)>>)

BridgeCan(z) == z.bridge.todo # <<>> /\ (Head(z.bridge.todo)[1] = "look" /\ "lies" \notin Has => z.rung = "back")
BridgeStep(z) ==
  LET op == Head(z.bridge.todo) IN
  CASE op[1] = "put"       -> On([Touched(z, "bridge", op[2]) EXCEPT !.cells[op[2]] = <<"request", z.bridge.n>>])
    [] op[1] = "get"       -> On([Touched(z, "bridge", op[2]) EXCEPT !.bridge.sees = Append(@, z.cells[op[2]])])
    [] op[1] = "free?"     -> IF z.turn = "free" THEN On(z) ELSE Over(z, Failed)
    [] op[1] = "turn"      -> LET y == Written(z, "bridge", op[2], op[3]) IN On(IF op[2] = "asked" THEN Rung([y EXCEPT !.asked = @ + 1], "yes") ELSE y)
    [] op[1] = "take back" -> IF TakesBack(z.turn) THEN Over([z EXCEPT !.turn = "free"], Failed) ELSE [z EXCEPT !.bridge.todo = <<Look>>]
    [] op[1] = "look"      ->
         LET y == Read(z, "bridge", op[2])  t == GoesBy(z.turn) IN
         CASE t = "asked"    -> [y EXCEPT !.bridge.todo = <<<<"take back", "Relaxed">>>>]
           [] t = "taken"    -> y                                       \* it waits, and looks again
           [] t = "answered" -> [y EXCEPT !.bridge.todo = IF z.bridge.lost THEN Hears ELSE Hears \o Reads]
           [] t = "free"     -> Over(y, Failed)

\* It fails, wherever it is, and starts again, with the memory as it is.
Fault(z) ==
  LET y == [z EXCEPT !.bridge = [@ EXCEPT !.todo = Again, !.sees = <<>>, !.lost = TRUE]] IN IF Again = <<>> THEN Over(y, Failed) ELSE y

-----------------------------------------------------------------------------
(* Storage. *)

\* Compare-and-swap: it takes a request only if there is one.
Takes(t)    == t = "asked"
\* What the turn is once it has written this.
Marks(z, t) == t

StorageCan(z) == z.storage.todo # <<>> \/ "lies" \in Has \/ z.rung = "yes"
StorageDoes(z) == IF z.storage.todo = <<>> THEN Take ELSE Head(z.storage.todo)
StorageStep(z) ==
  LET op   == StorageDoes(z)
      last == Len(z.storage.todo) = 1
      on   == [z EXCEPT !.storage.todo = Tail(@)]
      sees == Append(z.storage.sees, z.cells[op[2]])
      n    == Whole("request", sees)
  IN
  CASE op[1] = "take" -> IF Takes(z.turn) THEN Rung([Read(z, "storage", op[2]) EXCEPT !.turn = Marks(z, "taken"), !.storage.todo = Serving], "in")
                         ELSE Rung(z, "back")
    [] op[1] = "put"  -> [Touched(on, "storage", op[2]) EXCEPT !.cells[op[2]] = <<"answer", z.storage.n>>]
    [] op[1] = "turn" -> Rung(Written(on, "storage", Marks(z, op[2]), op[3]), IF last THEN "back" ELSE "in")
    [] op[1] = "get"  -> LET y == Touched(on, "storage", op[2]) IN
                         IF Len(sees) < 5 THEN [y EXCEPT !.storage.sees = sees]
                         ELSE [y EXCEPT !.storage.sees = <<>>, !.storage.n = n, !.done = Append(@, n)]     \* it does what it was asked

-----------------------------------------------------------------------------
(* What happens, in any order. *)

Init ==
  /\ w = [turn    |-> "free", cells |-> [c \in 1..5 |-> <<"nothing", 0>>],
          new     |-> [s \in Sides |-> {}], with |-> [s \in Sides |-> {}],
          bridge  |-> [n |-> 1, todo |-> Asking, sees |-> <<>>, lost |-> FALSE],
          storage |-> [n |-> 0, todo |-> <<>>, sees |-> <<>>],
          rung    |-> "no", asked |-> 0, done |-> <<>>, over |-> [n \in 1..Most |-> <<"open", 0>>]]
  /\ did = <<>>
Next ==
  \/ BridgeCan(w) /\ w' = BridgeStep(w) /\ did' = <<"bridge">>
  \/ StorageCan(w) /\ w' = StorageStep(w) /\ did' = <<"storage">>
  \/ "faults" \in Has /\ w.bridge.todo # <<>> /\ w' = Fault(w) /\ did' = <<"fault">>
Spec == Init /\ [][Next]_<<w, did>>
\* (A Storage that nothing stops can do more than was asked any number of times: once is enough to see it.)
Apart == [w EXCEPT !.done = IF Len(@) > Most THEN SubSeq(@, 1, Most + 1) ELSE @]

-----------------------------------------------------------------------------
\* The promises

\* Storage does what the bridge asked for, as it asked for it, and nothing else.
OnlyAsked == \A i \in DOMAIN w.done : w.done[i] # 0
\* And not more often than it was asked.
NotTwice == Len(w.done) <= w.asked
\* What the bridge takes for failed was not done, and is not done later.
FailedIsFailed == \A n \in 1..Most : w.over[n] = Failed => \A i \in DOMAIN w.done : w.done[i] # n
\* What it takes for the answer is Storage's, all of it, and to this request.
OwnAnswer == \A n \in 1..Most : w.over[n][1] = "took" => w.over[n][2] = n
\* The two are never at the window, or at the words, at the same time.
At(s) == IF w[s].todo # <<>> /\ Head(w[s].todo)[1] \in {"put", "get"} THEN {Head(w[s].todo)[2]} ELSE {}
OneAtATime == At("bridge") = {} \/ At("storage") = {}
\* Whoever is at one of the cells is sure to see what the other one did there before.
SeesTheLatest == \A s \in Sides : At(s) \cap w.new[Other(s)] = {}
\* With a Runtime that does not lie no request fails, and none waits for ever.
Served == "lies" \notin Has => /\ \A n \in 1..Most : w.over[n] # Failed
                               /\ w.bridge.todo # <<>> => BridgeCan(w) \/ StorageCan(w)

-----------------------------------------------------------------------------
(* Broken on purpose: each takes one protection out, and test_tla.py shows that a promise breaks. *)

Takes_wheneverCalled(t) == TRUE            \* Storage goes by the call, as it did until December 2026
GoesBy_whatRuntimeSays(t) == "answered"    \* the bridge goes by Runtime's "done", as it did until then
Marks_never(z, t)       == z.turn          \* Storage leaves no mark that it has the request
TakesBack_whatever(t)   == TRUE            \* a plain write, after a look at the turn
Asking_turnFirst        == <<Put(1), Put(2), <<"free?", "Relaxed">>, HandOver("asked"), Put(3), Put(4), Put(5), Look>>
Serving_turnFirst       == <<Get(3), Get(4), Get(5), Get(1), Get(2), HandOver("answered"), Put(1), Put(2), Put(3), Put(4), Put(5)>>
Hears_keepsTheTurn      == <<Get(3), Get(4), Get(5)>>
Again_withoutALook      == <<>>            \* after a fault it goes on with the next request at once
HandOver_relaxed(t)     == <<"turn", t, "Relaxed">>
Look_relaxed            == <<"look", "Relaxed">>
Take_relaxed            == <<"take", "Relaxed">>
=============================================================================
