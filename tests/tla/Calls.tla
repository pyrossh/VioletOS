-------------------------------- MODULE Calls --------------------------------
(***************************************************************************)
(* Whose system call it is.                                                *)
(*                                                                         *)
(* A program can only calculate. For everything else its threads call, and *)
(* one process, the Open Runtime, serves the calls of all programs: each   *)
(* comes as a message with a name on it (its badge), which decides whose   *)
(* files are opened, and the thread waits for the answer. Meanwhile        *)
(* programs start threads and each other, end in the middle of anything,   *)
(* and send messages of their own making. And the Open Runtime itself may  *)
(* fail at any point, and goes on with what it remembers.                  *)
(*                                                                         *)
(* Shipped code this follows, all of which conform/calls.rs runs, on a     *)
(* stand-in for the kernel:                                                *)
(*   messages and answers  runtime/open/mod.rs and syscall.rs, of which    *)
(*                         test_tla.py cuts these parts out, and sender.rs *)
(*   threads, their names  system/procmgr/server.rs, runtime/open/memory.rs*)
(*   pages from storage    runtime/open/pagein.rs                          *)
(*   after a failure       runtime/open/contain.rs                         *)
(*                                                                         *)
(* Assumed, not checked: the kernel puts the right badge on a message and  *)
(* gives an answer to the thread it is for (seL4). Left out: what a call   *)
(* does, signals, vfork and execve, freezing, and closing a program for    *)
(* another one's sake. When the Open Runtime fails while it works for      *)
(* nobody, or once more while it deals with a failure, it stops for good:  *)
(* nothing is said about that here but that no program is blamed.          *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS
  Threads,   \* how many threads a program has at most
  Has        \* what else there is: "own" messages, "pages" that come late, "failures" of the Open Runtime

Slots    == {"left", "right"}   \* room for two programs
Other(s) == IF s = "left" THEN "right" ELSE "left"
Numbers  == 1..Threads
Nobody   == "nobody"
Gone     == <<Nobody, 0>>       \* the call saved here was that of a thread that is stopped

VARIABLES
  w,       \* what the kernel, the process manager and the Open Runtime keep
  truth,   \* what really happened, for the promises only
  did      \* the last step, for the reader and for conform/
vars == <<w, truth, did>>

\* w.thread[s][n]  a thread as the kernel has it. is: "none", "stopped", "runs", "asks" (its message waits to be
\*                 served) or "waits" (for the answer). The message: badge, and how: "call", "own call", "own send"
\* w.space[s]      the process manager keeps memory for a program there
\* w.app[s]        what the Open Runtime noted: is a program there, and its threads: alive; the thread whose call is
\*                 saved here, to be answered later; and what it waits for ("call" or "page")
\* w.pages         the threads noted for a page on its way from storage, in order; same: that program is still there
\* w.serving       the program the Open Runtime works for
\* w.saved         how many of its places for saved calls are taken (there are 16,384)

-----------------------------------------------------------------------------
(* The kernel, and the process manager. *)

NoThread       == [is |-> "none", badge |-> <<>>, how |-> ""]
Is(z, s, n, x) == [z EXCEPT !.thread[s][n] = [NoThread EXCEPT !.is = x]]
Badge(s, n)    == <<s, n>>
\* An answer. A thread that was stopped meanwhile does not get it.
Answered(z, c) == IF c # <<>> /\ c # Gone /\ z.thread[c[1]][c[2]].is = "waits" THEN Is(z, c[1], c[2], "runs") ELSE z
\* A thread is stopped, and a message or call of it is no more.
Uncalled(z, C) == [z EXCEPT !.app = [s \in Slots |-> [@[s] EXCEPT !.threads = [i \in DOMAIN @ |-> IF @[i].call \in C THEN [@[i] EXCEPT !.call = Gone] ELSE @[i]]]]]
Stopped(z, s, n) == Is(Uncalled(z, {<<s, n>>}), s, n, "stopped")
\* All of a program goes: its threads, with what they sent, and its memory.
Dropped(z, s)  == [z EXCEPT !.thread[s] = [n \in Numbers |-> NoThread], !.space[s] = FALSE]

-----------------------------------------------------------------------------
(* What the Open Runtime does, as [w, at]: what is so in the end, and in `at` what is so just *)
(* before and just after each call of its own to the kernel or the process manager, one after *)
(* another: a failure may come at any of these.                                               *)

From(z)       == [w |-> z, at |-> <<>>]
Kernel(r, z)  == [w |-> z, at |-> r.at \o <<r.w, z>>]
Notes(r, z)   == [r EXCEPT !.w = z]

NoApp         == [there |-> FALSE, threads |-> <<>>]
Thread(alive) == [alive |-> alive, call |-> <<>>, wait |-> ""]

\* A program ends, for whatever reason.
RECURSIVE Threadless(_, _, _, _)
Threadless(r, s, threads, i) ==
  IF i > Len(threads) THEN r
  ELSE LET a == IF threads[i].alive THEN Kernel(r, Stopped(r.w, s, i)) ELSE r
           b == IF threads[i].call # <<>> THEN Notes(Kernel(a, a.w), [a.w EXCEPT !.saved = @ - 1]) ELSE a
       IN  Threadless(b, s, threads, i + 1)
End(r, s) ==
  LET noted == [r.w EXCEPT !.app[s] = NoApp, !.pages = [i \in DOMAIN @ |-> IF @[i].s = s THEN [@[i] EXCEPT !.same = FALSE] ELSE @[i]]]
      a     == Threadless(Notes(r, noted), s, r.w.app[s].threads, 1)
  IN  Kernel(a, Dropped(a.w, s))

\* A new thread takes the place of one that ended. It is noted as alive once it runs.
Room(z, s) == {i \in 1..Len(z.app[s].threads) + 1 : i > Len(z.app[s].threads) \/ (~z.app[s].threads[i].alive /\ z.app[s].threads[i].call = <<>>)}
First(S)   == CHOOSE i \in S : \A j \in S : i <= j
Start(r, s) ==
  LET i == First(Room(r.w, s))
      a == IF i <= Len(r.w.app[s].threads) THEN r
           ELSE LET k == Kernel(r, Is(r.w, s, i, "stopped")) IN Notes(k, [k.w EXCEPT !.app[s].threads = Append(@, Thread(FALSE))])
      b == Kernel(a, Is(a.w, s, i, "runs"))
  IN  Notes(b, [b.w EXCEPT !.app[s].threads[i].alive = TRUE])

\* The call `c`, made as thread i of s, is saved until there is an answer. (A message that nobody
\* waits in cannot be saved, and is done with at once.)
Save(r, s, i, c, why) ==
  IF c = <<>> THEN LET a == Kernel(r, r.w) IN Kernel(a, a.w)
  ELSE LET a == Kernel(r, [r.w EXCEPT !.saved = @ + 1]) IN Notes(a, [a.w EXCEPT !.app[s].threads[i].call = c, !.app[s].threads[i].wait = why])

\* A message the kernel cannot have sent: from a thread that ended, or waits in a call.
Forged(t) == ~t.alive \/ t.call # <<>>

\* The message of thread n of s is taken, and what it asks for is done.
What == {"answer", "wait", "thread", "exit", "end", "start"} \cup (IF "pages" \in Has THEN {"page"} ELSE {})
Serve(z, s, n, what) ==
  LET m == z.thread[s][n]
      a == m.badge[1]
      i == m.badge[2]
      c == IF m.how = "own send" THEN <<>> ELSE <<s, n>>
      r == From([Is(z, s, n, IF c = <<>> THEN "runs" ELSE "waits") EXCEPT !.serving = a])
      answer(x) == Kernel(x, Answered(x.w, c))
  IN  IF ~z.app[a].there \/ i > Len(z.app[a].threads) THEN r
      ELSE IF Forged(z.app[a].threads[i]) THEN End(r, a)
      ELSE CASE what = "answer" -> answer(r)
             [] what = "wait"   -> Save(r, a, i, c, "call")
             [] what = "page"   -> Save(Notes(r, [r.w EXCEPT !.pages = Append(@, [s |-> a, n |-> i, same |-> TRUE])]), a, i, c, "page")
             [] what = "thread" -> answer(Start(r, a))
             [] what = "end"    -> End(r, a)
             [] what = "exit"   ->
                  LET k == Kernel(r, Stopped(r.w, a, i))
                      b == Notes(k, [k.w EXCEPT !.app[a].threads[i].alive = FALSE])
                  IN  IF \E j \in DOMAIN b.w.app[a].threads : b.w.app[a].threads[j].alive THEN b ELSE End(b, a)
             [] what = "start"  ->
                  LET o == Other(a)
                      k == Kernel(r, [r.w EXCEPT !.space[o] = TRUE])
                  IN  IF r.w.app[o].there THEN answer(r) ELSE answer(Start(Notes(k, [k.w EXCEPT !.app[o] = [there |-> TRUE, threads |-> <<>>]]), o))

\* What thread i of s waits for has come.
Wake(z, s, i) ==
  LET t == z.app[s].threads[i]
      r == From([z EXCEPT !.serving = s, !.app[s].threads[i] = [t EXCEPT !.call = <<>>, !.wait = ""]])
      a == Kernel(r, Answered(r.w, t.call))
  IN  Notes(a, [a.w EXCEPT !.saved = @ - 1])
\* A page has come. Whoever was noted for it may be gone by now.
Due(z, p)  == p.same /\ z.app[p.s].there /\ z.app[p.s].threads[p.n].wait = "page"
Fits(z, p) == Due(z, p)
Page(z) == LET p == Head(z.pages)  y == [z EXCEPT !.pages = Tail(@)] IN IF Fits(z, p) THEN Wake(y, p.s, p.n) ELSE From(y)

Done(r) == [r.w EXCEPT !.serving = Nobody]

\* It failed, with things as they are in z, and starts again: the program it worked for is
\* closed, and one it was starting, and whatever is left in slots that have no program.
Starting(z) == {s \in Slots : \A i \in DOMAIN z.app[s].threads : ~z.app[s].threads[i].alive}
Closes(z)  == ({z.serving} \cup Starting(z)) \cap {s \in Slots : z.app[s].there}
Sweeps(z)  == {s \in Slots : ~z.app[s].there}
Saved(z)   == Cardinality({x \in Slots \X Numbers : x[2] <= Len(z.app[x[1]].threads) /\ z.app[x[1]].threads[x[2]].call # <<>>})
Again(z) ==
  LET close(y, s) == IF s \in Closes(z) THEN End(From(y), s).w ELSE y
      sweep(y, s) == IF s \in Sweeps(y) THEN Dropped(y, s) ELSE y
      y == sweep(sweep(close(close(z, "left"), "right"), "left"), "right")
  IN  [y EXCEPT !.serving = Nobody, !.saved = Saved(y)]   \* (a place that a failure loses is not counted)

-----------------------------------------------------------------------------
(* What happens, in any order. *)

\* A step for the program in slot s. No other ends by it.
Step(s, z, what) ==
  LET ended == {x \in Slots : w.app[x].there /\ ~z.app[x].there} IN
  /\ w' = z /\ did' = what
  /\ truth' = [truth EXCEPT !.harmed = @ \/ ~(ended \subseteq {s}), !.odd = [x \in Slots |-> @[x] /\ x \notin ended],
                             !.mixed = @ \/ (what = <<"page comes">> /\ Fits(w, Head(w.pages)) /\ ~Due(w, Head(w.pages)))]
Does(s, r, what) ==
  \/ Step(s, Done(r), what)
  \/ "failures" \in Has /\ \E j \in DOMAIN r.at : Step(s, Again(r.at[j]), <<"failure", what, j>>)

\* A thread that runs makes a call, or sends a message itself, by any name its program has.
Call(s, n) == w.thread[s][n].is = "runs" /\ w' = [w EXCEPT !.thread[s][n] = [is |-> "asks", badge |-> Badge(s, n), how |-> "call"]]
              /\ did' = <<"call", s, n>> /\ UNCHANGED truth
Own(s, n, i, how) ==
  /\ "own" \in Has /\ w.thread[s][n].is = "runs" /\ w.thread[s][i].is # "none"
  /\ w' = [w EXCEPT !.thread[s][n] = [is |-> "asks", badge |-> Badge(s, i), how |-> how]]
  /\ truth' = [truth EXCEPT !.odd[s] = TRUE] /\ did' = <<how, s, n, i>>

Can(z, s, n, what) ==
  /\ z.thread[s][n].is = "asks"
  /\ what = "thread" => LET a == z.thread[s][n].badge[1] IN z.app[a].there /\ First(Room(z, a)) <= Threads
  /\ what = "page"   => Len(z.pages) < 2
Waits(z)   == {x \in Slots \X Numbers : x[2] <= Len(z.app[x[1]].threads) /\ z.app[x[1]].threads[x[2]].wait = "call"}
\* A failure in work for nobody, such as asking storage for the next page, while a program is noted.
Blames     == "failures" \in Has /\ w.serving # Nobody /\ Step(Nobody, Again(w), <<"failure", <<"no work">>, 0>>)

Init ==
  /\ w = [thread  |-> [s \in Slots |-> [n \in Numbers |-> IF s = "left" /\ n = 1 THEN [NoThread EXCEPT !.is = "runs"] ELSE NoThread]],
          space   |-> [s \in Slots |-> s = "left"],
          app     |-> [s \in Slots |-> IF s = "left" THEN [there |-> TRUE, threads |-> <<Thread(TRUE)>>] ELSE NoApp],
          pages   |-> <<>>, serving |-> Nobody, saved |-> 0]
  /\ truth = [odd |-> [s \in Slots |-> FALSE], harmed |-> FALSE, mixed |-> FALSE]
  /\ did = <<>>
Next ==
  \/ \E s \in Slots, n \in Numbers : Call(s, n) \/ \E i \in Numbers, how \in {"own call", "own send"} : Own(s, n, i, how)
  \/ \E s \in Slots, n \in Numbers, what \in What : Can(w, s, n, what) /\ Does(s, Serve(w, s, n, what), <<what, s, n>>)
  \/ \E x \in Waits(w) : Does(x[1], Wake(w, x[1], x[2]), <<"wake", x[1], x[2]>>)
  \/ w.pages # <<>> /\ Does(Head(w.pages).s, Page(w), <<"page comes">>)
  \/ Blames
Spec == Init /\ [][Next]_vars
Apart == <<w, truth>>

-----------------------------------------------------------------------------
\* The promises

\* A message is taken for that of the program that sent it, and so are the calls that are saved.
RightProgram ==
  /\ \A s \in Slots, n \in Numbers : w.thread[s][n].is = "asks" => w.thread[s][n].badge[1] = s
  /\ \A s \in Slots : \A i \in DOMAIN w.app[s].threads : w.app[s].threads[i].call \in {<<>>, Gone} \cup {<<s, n>> : n \in Numbers}
\* Once a program has ended nothing of it is left that could run, or send.
EndedIsOver == \A s \in Slots : ~w.app[s].there => ~w.space[s] /\ \A n \in Numbers : w.thread[s][n].is = "none"
\* What becomes of a program is its own doing: no other's, and no failure in work for another.
OthersUnharmed == ~truth.harmed
\* A thread that waits will be answered. (Not one that made up a message: that is its own affair.)
NobodyWaitsInVain == \A s \in Slots, n \in Numbers : w.thread[s][n].is = "waits" /\ ~truth.odd[s] => w.app[s].threads[n].call = <<s, n>>
\* That a page has come is an answer to who waits for a page, never to a call.
RightAnswer == ~truth.mixed
\* Each place for a saved call is taken by one that will be answered.
NothingIsLost == w.saved = Saved(w)
\* A program that is there runs.
EveryProgramRuns == \A s \in Slots : w.app[s].there /\ ~truth.odd[s] => \E n \in Numbers : w.thread[s][n].is \in {"runs", "asks", "waits"}

-----------------------------------------------------------------------------
(* Broken on purpose: each takes one protection out, and test_tla.py shows that a promise breaks. *)

Badge_sameForAll(s, n)     == <<"left", n>>                         \* the process manager gives one name to two programs
Dropped_threadsStay(z, s)  == [z EXCEPT !.space[s] = FALSE]         \* it takes a program's memory back, but not its threads
Sweeps_never(z)            == {}                                    \* what a failure left half done stays
Closes_never(z)            == {}                                    \* after a failure all programs go on
Closes_onlyTheCaller(z)    == {z.serving} \cap {s \in Slots : z.app[s].there}   \* one that was just being started stays
Done_never(r)              == r.w                                   \* the program served last stays noted
Forged_never(t)            == FALSE                                 \* any message is taken for the kernel's
Fits_anyone(z, p)          == p.n <= Len(z.app[p.s].threads) /\ z.app[p.s].threads[p.n].call # <<>>
=============================================================================
