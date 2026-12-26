------------------------------- MODULE Memory --------------------------------
(***************************************************************************)
(* Which app sees which page of memory.                                    *)
(*                                                                         *)
(* Only the process manager maps memory into apps. The Open Runtime asks   *)
(* it to, and is not trusted here: it may ask for anything, about any app, *)
(* in any order, as if somebody had taken it over. Meanwhile the apps      *)
(* store their secrets into whatever is mapped for them, also while one of *)
(* them is being ended.                                                    *)
(*                                                                         *)
(* Shipped code this follows, all of which conform/memory.rs runs, on a    *)
(* stand-in for the kernel:                                                *)
(*   the requests           system/procmgr/server.rs                       *)
(*   an app's pages         system/procmgr/procmgr.rs: Space               *)
(*   who holds a page       system/procmgr/frames.rs                       *)
(*   the pages nobody has   runtime/open/pool.rs                           *)
(*                                                                         *)
(* Assumed, not checked: the kernel does what it says with a mapping and   *)
(* with revoked memory (seL4, whose proof does not cover this machine's    *)
(* configuration). Left out: how much one app may take (its share of the   *)
(* pool), executable memory (tests/formal), and that the Open Runtime, if  *)
(* taken over, can ask for copies of an app's memory and start a program   *)
(* of its choice (system/procmgr/README.md).                               *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS
  Pages,   \* how many pages there are
  Has      \* what apps use: "file" (a file they map), "mem" (memory they share), "screen"

Slots    == {"left", "right"}   \* room for two apps
Other(s) == IF s = "left" THEN "right" ELSE "left"
Page     == 1..Pages
Places   == {"own", "file", "mem", "screen"}   \* where an app has its pages: one of each kind
None     == 0                   \* no page

VARIABLES
  m,       \* what the process manager keeps
  bytes,   \* whose bytes are in a page: of the app in a slot, of a "file", or "old", from before the page was last free
  ending,  \* the app being ended and what of it is left to do, or <<>>
  did      \* the last request and its answer, for the reader and for conform/
vars == <<m, bytes, ending, did>>

\* m.app[s]    there: a program has the slot; new: nothing was put there yet; places: its regions;
\*             soft: it may write to its file's place; at: the page at each place
\* m.held[p]   who holds the page: "nobody", a slot, or an object, "gone" once that was let go
\* m.obj       the shared memory and the file there are now, and their page, if they have one
\* m.screen    each app's screen page, which the Open Runtime sees too (m.seen)
\* m.free      the pages nobody has, the next one first

-----------------------------------------------------------------------------
(* One request, on the whole state w = [m, bytes]. *)

At(w, s, place)   == w.m.app[s].at[place]
Mapped(w, s, place) == At(w, s, place) # None /\ place \in w.m.app[s].places
Users(w, p)       == {s \in Slots : \E place \in Places : At(w, s, place) = p}
Object(w, p)      == w.m.held[p] \in {"mem", "mem gone", "file", "file gone"}
File(w, p)        == w.m.held[p] \in {"file", "file gone"}

\* A page from the pool: wiped first.
Next1(w)       == Head(w.m.free)
Wiped(w)       == {}
Take(w, by)    == LET p == Next1(w) IN [m |-> [w.m EXCEPT !.free = Tail(w.m.free), !.held[p] = by], bytes |-> [w.bytes EXCEPT ![p] = Wiped(w)]]
\* A page back to the pool: what is in it is old now, whoever wrote it.
Give(w, p)     == [m |-> [w.m EXCEPT !.free = <<p>> \o w.m.free, !.held[p] = "nobody"], bytes |-> [w.bytes EXCEPT ![p] = {"old"}]]

\* What an app had at a place goes: a page of an object let go when nobody has it mapped any more.
Last(w, p)     == w.m.held[p] \in {"mem gone", "file gone"} /\ Users(w, p) = {}
Unmap(w, s, place) ==
  LET p == At(w, s, place)
      a == [w EXCEPT !.m.app[s].at[place] = None]
  IN  IF p = None THEN w
      ELSE IF Object(w, p) THEN IF Last(a, p) THEN Give(a, p) ELSE a
      ELSE IF p = w.m.screen[s] THEN [a EXCEPT !.m.held[p] = "nobody"]
      ELSE Give(a, p)

\* A page of the app's own at a place, with these bytes in it.
Own(w, s, place, b) == LET t == Take(w, s) IN [t EXCEPT !.m.app[s].at[place] = Next1(w), !.bytes[Next1(w)] = b]

\* The app, or a system call for it, needs the page at a place, to write to it if `write`: a
\* file's page is nobody's to write to, so the app gets a copy of its own.
Copies(w, s, place) == File(w, At(w, s, place))
Needs(w, s, place, write) ==
  IF At(w, s, place) # None /\ ~(write /\ Copies(w, s, place)) THEN <<w>>
  ELSE IF w.m.free = <<>> THEN <<>>
  ELSE IF At(w, s, place) = None THEN <<Own(w, s, place, Wiped(w))>>
  ELSE <<[Unmap(Take(w, s), s, place) EXCEPT !.m.app[s].at[place] = Next1(w), !.bytes[Next1(w)] = w.bytes[At(w, s, place)]]>>

May(w, s, place, write) == place \in w.m.app[s].places /\ (write => place # "file" \/ w.m.app[s].soft)

\* What the hardware lets the app write to.
Writable(w, s, place) == Mapped(w, s, place) /\ May(w, s, place, TRUE) /\ ~File(w, At(w, s, place))

\* The answers: 0 or 1, or the error.
EFAULT == -14  EBUSY == -16  EEXIST == -17  EINVAL == -22  ENOMEM == -12  EACCES == -13
Says(w, n) == [w |-> w, says |-> n]
Fault(w, s, place, write) ==
  LET n == Needs(w, s, place, write)
  IN  IF ~May(w, s, place, write) \/ n = <<>> THEN Says(w, 0) ELSE Says(n[1], 1)
Write(w, s, place, may) ==
  LET n == Needs(w, s, place, TRUE)
  IN  IF ~may \/ n = <<>> THEN Says(w, EFAULT) ELSE Says([n[1] EXCEPT !.bytes[At(n[1], s, place)] = @ \cup {s}], 0)

Nobody == [there |-> FALSE, new |-> FALSE, places |-> {}, soft |-> FALSE, at |-> [place \in Places |-> None]]

\* fork: the child shares what its parent shares, and gets a copy of every page of its parent's
\* own. Only into a slot where nothing is yet.
Child(w, b, s, t) == IF w.m.app[t].new THEN {IF who = s THEN t ELSE who : who \in b} ELSE b
MayFork(w, s, t)  == w.m.app[t].there /\ w.m.app[t].new /\ w.m.app[t].places = {}
Fork(w, s, t) ==
  LET a == w.m.app[s]
      p(place) == a.at[place]
      child == [w EXCEPT !.m.app[t].new = FALSE, !.m.app[t].soft = a.soft, !.m.app[t].places = a.places \ (IF p("screen") # None THEN {"screen"} ELSE {})]
      get(c, place, shared) ==
        IF c.says # 0 \/ p(place) = None \/ shared # Object(w, p(place)) THEN c
        ELSE IF ~shared /\ c.w.m.free = <<>> THEN Says(c.w, ENOMEM)
        ELSE IF At(c.w, t, place) # None THEN Says(c.w, EEXIST)
        ELSE Says(IF shared THEN [c.w EXCEPT !.m.app[t].at[place] = p(place)] ELSE Own(c.w, t, place, Child(w, w.bytes[p(place)], s, t)), 0)
  IN  IF ~MayFork(w, s, t) THEN Says(w, EINVAL)
      ELSE get(get(get(get(Says(child, 0), "file", TRUE), "mem", TRUE), "own", FALSE), "file", FALSE)

\* Shared memory and files. An object let go gives its page back when no app has it mapped.
Unused(w, p) == Users(w, p) = {}
LetGo(w, o) ==
  LET p == w.m.obj[o].page
      a == [w EXCEPT !.m.obj[o] = [there |-> FALSE, page |-> None]]
  IN  IF p = None THEN a ELSE IF Unused(w, p) THEN Give(a, p) ELSE [a EXCEPT !.m.held[p] = IF o = "mem" THEN "mem gone" ELSE "file gone"]
ShareMem(w, s) ==
  LET p == IF w.m.obj["mem"].page # None THEN w.m.obj["mem"].page ELSE Next1(w)
      a == IF w.m.obj["mem"].page # None THEN w ELSE [Take(w, "mem") EXCEPT !.m.obj["mem"].page = p]
  IN  IF "mem" \notin w.m.app[s].places THEN Says(w, EFAULT)
      ELSE IF w.m.obj["mem"].page = None /\ w.m.free = <<>> THEN Says(w, ENOMEM)
      ELSE IF At(w, s, "mem") # None THEN Says(a, EEXIST)
      ELSE Says([a EXCEPT !.m.app[s].at["mem"] = p], 0)
\* The bytes of a file are put into its page once: asked again, the page stays as it is.
Again(w) == w
Fill(w) ==
  IF w.m.obj["file"].page # None THEN Says(Again(w), 0)
  ELSE IF w.m.free = <<>> THEN Says(w, ENOMEM)
  ELSE Says([Take(w, "file") EXCEPT !.m.obj["file"].page = Next1(w), !.bytes[Next1(w)] = {"file"}], 1)
MapFile(w, s, write) ==
  LET p == w.m.obj["file"].page
      a == IF p = None \/ "file" \notin w.m.app[s].places \/ At(w, s, "file") # None THEN w
           ELSE IF ~w.m.app[s].soft THEN [w EXCEPT !.m.app[s].at["file"] = p]
           ELSE IF w.m.free = <<>> THEN w ELSE Own(w, s, "file", w.bytes[p])
  IN  IF At(a, s, "file") = None THEN Says(a, 0) ELSE Fault(a, s, "file", write)

\* The screen. The Open Runtime names the page to map: only the app's own screen, and only once.
Its(w, s, p)  == w.m.screen[s] = p
Held(w, p)    == w.m.held[p] # "nobody"
Screen(w, s) ==
  IF w.m.screen[s] # None \/ w.m.free = <<>> THEN Says(w, ENOMEM)
  ELSE Says([Take(w, "nobody") EXCEPT !.m.screen[s] = Next1(w), !.m.seen = @ \cup {Next1(w)}], 0)
MapScreen(w, s, p) ==
  IF ~Its(w, s, p) THEN Says(w, EACCES)
  ELSE IF Held(w, p) THEN Says(w, ENOMEM)
  ELSE Says([w EXCEPT !.m.app[s].at["screen"] = p, !.m.held[p] = s], 0)

\* An app ends. Its threads run on until the kernel's memory for it is taken back, so nothing of
\* it goes to the pool before that.
EndSteps == <<"mappings", "pages", "screen">>
Hidden(w, p) == [w EXCEPT !.m.seen = @ \ {p}]
Emptied(w, s) == Unmap(Unmap(Unmap(Unmap(w, s, "own"), s, "file"), s, "mem"), s, "screen")
End(w, s, step) ==
  CASE step = "mappings" -> [w EXCEPT !.m.app[s].there = FALSE, !.m.app[s].places = {}]
    [] step = "pages"    -> [Emptied(w, s) EXCEPT !.m.app[s] = Nobody]
    [] step = "screen"   -> LET p == w.m.screen[s] IN IF p = None THEN w ELSE [Give(Hidden(w, p), p) EXCEPT !.m.screen[s] = None]
Ended(w, s) == End(End(End(w, s, EndSteps[1]), s, EndSteps[2]), s, EndSteps[3])

-----------------------------------------------------------------------------
(* What can be asked, by whomever, and what the apps do. *)

Req(do, s, x) == [do |-> do, s |-> s, x |-> x, page |-> None]
Requests ==
       {Req(do, s, "") : do \in {"new", "regions", "discard", "destroy", "drop"}, s \in Slots}
  \cup {Req(do, s, "own") : do \in {"write", "write to"}, s \in Slots}
  \cup {Req("fork", s, "") : s \in Slots}
  \cup (IF "file" \in Has THEN {Req(do, "", "file") : do \in {"object", "fill", "let go"}}
             \cup {Req(do, s, "file") : do \in {"read", "write", "write to", "poke", "map read", "map write", "soft", "hard"}, s \in Slots} ELSE {})
  \cup (IF "mem" \in Has THEN {Req(do, "", "mem") : do \in {"object", "let go"}} \cup {Req("share", s, "mem") : s \in Slots} ELSE {})
  \cup (IF "screen" \in Has THEN {Req("screen", s, "") : s \in Slots} \cup {[Req("map screen", s, "") EXCEPT !.page = p] : s \in Slots, p \in Page} ELSE {})

\* (One object of a kind at a time. An app gets all its regions at once.)
Can(w, r) ==
  CASE r.do = "object"  -> ~w.m.obj[r.x].there
    [] r.do \in {"fill", "let go"} -> w.m.obj[r.x].there
    [] r.do = "share"   -> w.m.obj["mem"].there
    [] r.do \in {"map read", "map write"} -> w.m.obj["file"].there
    [] r.do = "regions" -> w.m.app[r.s].places = {}
    [] OTHER -> TRUE

Answer(w, r) ==
  LET s == r.s
  IN  CASE r.do = "object" -> Says([w EXCEPT !.m.obj[r.x].there = TRUE], 0)
        [] r.do = "fill"   -> Fill(w)
        [] r.do = "let go" -> Says(LetGo(w, r.x), 0)
        [] r.do = "drop"   -> Says(Ended(w, s), 0)
        [] r.do = "destroy" -> Says([Emptied(w, s) EXCEPT !.m.app[s].places = {}, !.m.app[s].soft = FALSE], 0)
        [] r.do = "new"    -> IF w.m.app[s].there THEN Says(w, EBUSY) ELSE Says([w EXCEPT !.m.app[s] = [Nobody EXCEPT !.there = TRUE, !.new = TRUE]], 0)
        [] ~w.m.app[s].there -> Says(w, EINVAL)
        [] r.do = "regions" -> Says([w EXCEPT !.m.app[s].places = Places, !.m.app[s].soft = FALSE], 0)
        [] r.do = "read"   -> Fault(w, s, r.x, FALSE)
        [] r.do = "write"  -> Fault(w, s, r.x, TRUE)
        [] r.do = "write to" -> Write(w, s, r.x, May(w, s, r.x, TRUE))
        [] r.do = "poke"   -> Write(w, s, r.x, May(w, s, r.x, FALSE))
        [] r.do \in {"soft", "hard"} -> IF "file" \in w.m.app[s].places THEN Says([w EXCEPT !.m.app[s].soft = r.do = "soft"], 0) ELSE Says(w, ENOMEM)
        [] r.do = "discard" -> Says(Unmap(Unmap(w, s, "own"), s, "file"), 0)
        [] r.do = "fork"   -> Fork(w, s, Other(s))
        [] r.do = "share"  -> ShareMem(w, s)
        [] r.do = "map read"  -> MapFile(w, s, FALSE)
        [] r.do = "map write" -> MapFile(w, s, TRUE)
        [] r.do = "screen" -> Screen(w, s)
        [] r.do = "map screen" -> MapScreen(w, s, r.page)

W == [m |-> m, bytes |-> bytes]
Becomes(w) == m' = w.m /\ bytes' = w.bytes

\* The process manager does one thing at a time. An app's end it does in steps, and the apps run on.
Ask(r) ==
  /\ ending = <<>> /\ Can(W, r) /\ r.do # "drop"
  /\ LET a == Answer(W, r) IN Becomes(a.w) /\ did' = <<r, a.says>>
  /\ UNCHANGED ending
Drop(s) == ending = <<>> /\ ending' = <<s, EndSteps>> /\ did' = <<Req("drop", s, ""), 0>> /\ UNCHANGED <<m, bytes>>
Ending ==
  /\ ending # <<>>
  /\ Becomes(End(W, ending[1], Head(ending[2])))
  /\ ending' = IF Len(ending[2]) = 1 THEN <<>> ELSE <<ending[1], Tail(ending[2])>>
  /\ did' = <<Req(Head(ending[2]), ending[1], ""), 0>>
Store(s, place) ==
  /\ Writable(W, s, place)
  /\ bytes' = [bytes EXCEPT ![At(W, s, place)] = @ \cup {s}]
  /\ did' = <<Req("store", s, place), 0>>
  /\ UNCHANGED <<m, ending>>

Init ==
  /\ m = [app |-> [s \in Slots |-> Nobody], held |-> [p \in Page |-> "nobody"], free |-> [p \in Page |-> p], screen |-> [s \in Slots |-> None], seen |-> {},
          obj |-> [o \in {"mem", "file"} |-> [there |-> FALSE, page |-> None]]]
  /\ bytes = [p \in Page |-> {}]
  /\ ending = <<>> /\ did = <<>>
Next ==
  \/ \E r \in Requests : Ask(r)
  \/ \E s \in Slots : Drop(s)
  \/ Ending
  \/ \E s \in Slots, place \in Places : Store(s, place)
Spec == Init /\ [][Next]_vars
\* Which page is which makes no difference, only who has it, what is in it, and when it is next.
Role(p) == <<{<<s, place>> \in Slots \X Places : At(W, s, place) = p}, {s \in Slots : m.screen[s] = p}, {o \in {"mem", "file"} : m.obj[o].page = p},
             {i \in DOMAIN m.free : m.free[i] = p}, p \in m.seen, m.held[p], bytes[p]>>
Apart == <<{Role(p) : p \in Page}, [s \in Slots |-> <<m.app[s].there, m.app[s].new, m.app[s].places, m.app[s].soft>>],
           m.obj["mem"].there, m.obj["file"].there, ending>>

-----------------------------------------------------------------------------
\* The promises

\* An app sees its own bytes, and those of files and of memory it shares, and nobody's from before.
OnlyItsBytes ==
  \A s \in Slots, place \in Places :
    Mapped(W, s, place) => IF place = "mem" THEN "old" \notin bytes[At(W, s, place)] ELSE bytes[At(W, s, place)] \subseteq {s, "file"}
\* A page two apps have is one they share.
OneAppEach == \A p \in Page : Cardinality(Users(W, p)) > 1 => Object(W, p)
\* What is in a file's page stays what it was, for every app that runs code from it.
FilesStay == \A p \in Page : File(W, p) => bytes[p] = {"file"}
\* A free page is mapped nowhere, and there only once.
FreeIsFree ==
  /\ \A i \in DOMAIN m.free : LET p == m.free[i] IN m.held[p] = "nobody" /\ Users(W, p) = {} /\ p \notin m.seen
  /\ \A i, j \in DOMAIN m.free : m.free[i] = m.free[j] => i = j
\* The Open Runtime sees the screens, and no other page of an app.
SeesScreens == \A p \in m.seen : \E s \in Slots : m.screen[s] = p /\ m.held[p] \in {"nobody", s}
\* Every page is free, or there is somebody who will give it back.
NothingIsLost ==
  \A p \in Page :
    \/ \E i \in DOMAIN m.free : m.free[i] = p
    \/ Users(W, p) # {}
    \/ \E s \in Slots : m.screen[s] = p
    \/ \E o \in {"mem", "file"} : m.obj[o].page = p

-----------------------------------------------------------------------------
(* Broken on purpose (test_tla.py): each stands in for the operator of its name and must break *)
(* a promise.                                                                                  *)
Wiped_never(w)            == w.bytes[Next1(w)]                   \* a page comes with what was in it
EndSteps_screenFirst      == <<"screen", "mappings", "pages">>   \* the screen's page goes while the app draws on
Hidden_never(w, p)        == w                                   \* and the Open Runtime goes on seeing it
Unused_always(w, p)       == TRUE                                \* an object's page goes with it, mapped or not
Last_never(w, p)          == FALSE                               \* or never, once it was mapped
Copies_never(w, s, place) == FALSE                               \* a write to a file's page goes to the file's page
Again_writes(w)           == [w EXCEPT !.bytes[w.m.obj["file"].page] = {"other"}]   \* a file's page is filled again
Its_any(w, s, p)          == TRUE                                \* any page is mapped as the screen,
Held_never(w, p)          == FALSE                               \* also one that somebody holds
MayFork_any(w, s, t)      == w.m.app[t].there                    \* a running app is forked into
=============================================================================
