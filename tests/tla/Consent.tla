------------------------------- MODULE Consent -------------------------------
(***************************************************************************)
(* "May this app use the microphone?": how it is asked and answered.       *)
(*                                                                         *)
(* The Open Runtime runs the apps and keeps the answers. Display alone     *)
(* owns the glass: it shows the question and hears the person. The two     *)
(* only exchange messages, and the checker lets everything else happen     *)
(* between any two of them: the person reads the question or taps at once, *)
(* the screen goes off, the phone locks itself, the passcode is typed and  *)
(* checked, an app asks for the next thing, leaves the screen, or another  *)
(* program takes its name.                                                 *)
(*                                                                         *)
(* Shipped code this follows (conform/consent.rs runs all but the third,   *)
(* and test_tla.py compares):                                              *)
(*   the question and the lock  system/compositor/server.rs, trusted.rs    *)
(*   the rules and the answers  runtime/open/sysui.rs: Consent, Heard      *)
(*   what joins the two         runtime/open/trusted_ui.rs: ui_tick,       *)
(*                              ui_prompt, ui_events, call, screen_off;    *)
(*                              that part is written out again there       *)
(*                                                                         *)
(* Assumed, not checked: the messages come from whom they say (Calls.tla), *)
(* and a question is on the glass before its buttons work (the integration *)
(* tests follow the panel's frames).                                       *)
(***************************************************************************)
EXTENDS Integers, Sequences, TLC

CONSTANTS
  Wants,     \* what the apps ask for (names below)
  Locks,     \* TRUE: the phone has a passcode
  Installs   \* how often a program takes the name of an app

\* The app and the power. "screen" is the agent's: may it see this app's screen?
Want == [
  notes_mic    |-> <<"notes", "mic">>,
  notes_camera |-> <<"notes", "camera">>,
  notes_screen |-> <<"notes", "screen">>,
  music_mic    |-> <<"music", "mic">> ]
Apps == {Want[w][1] : w \in Wants}
None == <<>>   \* no question, no answer

VARIABLES
  show,    \* Display's memory
  run,     \* the Open Runtime's memory
  truth,   \* what the person really said: nobody in the phone knows it
  did      \* the last step, for the reader and for conform/
vars == <<show, run, truth, did>>

-----------------------------------------------------------------------------
(* Display. A question is <<the app's process, the power>>. *)

\* After every message and every pass of its own (settle): a question goes when the phone locks
\* or the open apps leave the screen, and the agent's when its app does.
Goes(s) == s.locked \/ s.dark \/ (s.up[2] = "screen" /\ s.front # s.up[1])
Unseen(s)  == [s EXCEPT !.share = IF s.locked \/ s.dark THEN 0 ELSE s.share]
Settled(s) == IF s.up # None /\ Goes(s) THEN [Unseen(s) EXCEPT !.up = None, !.ready = FALSE, !.gone = s.up[1]] ELSE Unseen(s)

\* The Runtime puts a question (SCREEN_PROMPT), or takes that of a process back, and with it
\* what came of it and was not collected yet.
Waiting(s) == s.mail # None \/ s.gone # 0
Free(s, q) ==
  /\ ~s.dark /\ ~s.locked /\ ~Waiting(s)
  /\ s.up \in {None, q}
  /\ q[2] = "screen" => s.front = q[1]
Put(s, q) == IF s.up = q THEN s ELSE [s EXCEPT !.up = q, !.ready = FALSE]
Emptied(s, p) == [s EXCEPT !.mail = IF s.mail # None /\ s.mail[1] = p THEN None ELSE s.mail, !.gone = IF s.gone = p THEN 0 ELSE s.gone]
Back(s, p) == Settled(Emptied(IF s.up # None /\ s.up[1] = p THEN [s EXCEPT !.up = None, !.ready = FALSE] ELSE s, p))

\* The passcode was right: the phone unlocks, and the first time /data opens.
Right(s) == [s EXCEPT !.locked = FALSE, !.check = FALSE, !.open = TRUE, !.news = s.news \/ ~s.open]
\* The Runtime says what is in front, or that the screen goes off (SCREEN_SYNC), and collects
\* what happened. A check that runs goes on, and may end here.
Told(s, dark, front, ends) ==
  LET a == IF dark THEN [s EXCEPT !.dark = TRUE, !.locked = s.locked \/ Locks, !.front = 0] ELSE [s EXCEPT !.dark = FALSE, !.front = front]
  IN  Settled(IF ends THEN Right(a) ELSE a)
Collected(s) == [s EXCEPT !.mail = None, !.gone = 0, !.news = FALSE]

\* The person's finger: a button counts once the question stood untouched for 0.7 seconds.
Counts(s) == s.ready
Answered(s, yes) ==
  LET p == s.up[1]  screen == s.up[2] = "screen"
  IN  Settled([s EXCEPT !.up = None, !.ready = FALSE, !.mail = <<p, yes>>, !.share = IF screen THEN IF yes THEN p ELSE 0 ELSE s.share])

-----------------------------------------------------------------------------
(* The Open Runtime. `owners` are the apps' names by process; the last one of a name runs. *)

Runs(r, app)  == CHOOSE p \in DOMAIN r.owners : r.owners[p] = app /\ \A o \in DOMAIN r.owners : r.owners[o] = app => o <= p
InFront(r)    == IF r.dark \/ r.fore = "" THEN 0 ELSE Runs(r, r.fore)
WantOf(r, q)  == CHOOSE w \in Wants : Want[w] = <<r.owners[q[1]], q[2]>>

\* sysui.rs `Consent::answered`: only for the question Display was told to show, still up here.
Matches(r, p) == r.asked # None /\ r.asked[1] = p /\ r.prompt = r.asked
Kept(r, p, yes) ==
  LET n == [r EXCEPT !.asked = None]
  IN  IF r.prompt # None /\ Matches(r, p) THEN [n EXCEPT !.prompt = None, !.kept[WantOf(r, r.prompt)] = IF yes THEN "yes" ELSE "no"] ELSE n
\* ui_heard: what the SYNCs brought is acted on.
Hear(r) ==
  LET n == [r EXCEPT !.loaded = r.loaded \/ r.news, !.news = FALSE, !.mail = None]
  IN  IF r.mail = None THEN n ELSE IF r.sees = r.mail[1] THEN [n EXCEPT !.sees = 0] ELSE Kept(n, r.mail[1], r.mail[2])
\* `call`: a question Display took down by itself is over at once; the rest is kept for ui_heard.
Over(r, p) == LET n == IF r.asked # None /\ r.asked[1] = p THEN [r EXCEPT !.asked = None, !.prompt = IF r.prompt # None /\ r.prompt[1] = p THEN None ELSE r.prompt] ELSE r
              IN  IF r.sees = p THEN [n EXCEPT !.sees = 0] ELSE n
Brought(r, s) ==
  LET n == [r EXCEPT !.news = r.news \/ s.news, !.mail = IF s.mail # None THEN s.mail ELSE r.mail]
  IN  IF s.gone # 0 THEN Over(n, s.gone) ELSE n
LastBrought(r, s) == Brought(r, s)   \* (as the screen goes off, too)

\* What the next call to Display is in this pass: `Consent::tell`.
Then(r) == IF r.prompt = r.asked THEN "sync" ELSE IF r.asked # None THEN "back" ELSE "put"
\* A program takes the name of an app: nothing said about the old one holds.
Forgotten(r, app) ==
  LET mine == r.prompt # None /\ r.owners[r.prompt[1]] = app
  IN  [r EXCEPT !.kept = [w \in Wants |-> IF Want[w][1] = app THEN "?" ELSE r.kept[w]],
                !.prompt = IF mine THEN None ELSE r.prompt, !.asked = IF mine /\ r.asked # None THEN <<r.asked[1], "old">> ELSE r.asked]

-----------------------------------------------------------------------------
(* Every step: who may take it when (Can), and what it does to the two (Do). *)

Steps ==
  [do : {"ask"}, what : Wants] \cup [do : {"front"}, what : Apps \cup {""}] \cup [do : {"install"}, what : Apps]
  \cup [do : {"off", "sync"}, what : {TRUE, FALSE}] \cup [do : {"on", "pass", "leave", "back", "put", "later"}, what : {""}]
  \cup [do : {"tap"}, what : {TRUE, FALSE}] \cup [do : {"read", "idle", "type", "checked"}, what : {""}]
Can(a) ==
  CASE a.do \in {"ask", "front", "pass"} -> run.at = "calls"
    [] a.do = "install" -> run.at = "calls" /\ Len(run.owners) < 2 + Installs
    [] a.do = "off"   -> run.at = "calls" /\ (a.what => show.check)
    [] a.do = "on"    -> run.at = "calls" /\ run.dark
    [] a.do = "sync"  -> run.at = "sync" /\ (a.what => show.check)
    [] a.do = "later" -> run.at = "sync"
    [] a.do \in {"leave", "back", "put"} -> run.at = a.do
    [] a.do = "tap"   -> show.up # None
    [] a.do = "read"  -> show.up # None /\ ~show.ready
    [] a.do = "idle"  -> Locks /\ ~show.locked
    [] a.do = "type"  -> show.locked /\ ~show.dark /\ ~show.check
    [] a.do = "checked" -> show.check

\* The state word comes with every answer of Display's.
Of(s, r) == [show |-> s, run |-> [r EXCEPT !.locked = s.locked]]
Ask(w) ==
  LET p == Runs(run, Want[w][1])  q == <<p, Want[w][2]>>
  IN  IF q[2] = "screen" THEN
        \* (the agent asks for the app in front; Display is told at once)
        IF run.fore # Want[w][1] \/ run.dark \/ run.locked \/ run.sees # 0 \/ run.prompt # None \/ run.asked # None THEN [show |-> show, run |-> run]
        ELSE IF Free(show, q) THEN Of(Settled(Put(show, q)), [run EXCEPT !.sees = p]) ELSE Of(Settled(show), run)
      ELSE IF run.kept[w] # "?" \/ run.locked \/ run.front # p \/ run.prompt # None THEN [show |-> show, run |-> run]
      ELSE [show |-> show, run |-> [run EXCEPT !.prompt = q]]
Pass ==
  LET h == [Hear(run) EXCEPT !.front = InFront(run)]
      c == IF h.prompt # None /\ h.prompt[1] # h.front THEN [h EXCEPT !.prompt = None] ELSE h
  IN  [c EXCEPT !.at = IF c.sees \notin {0, c.front} THEN "leave" ELSE Then(c)]
Do(a) ==
  CASE a.do = "ask"     -> Ask(a.what)
    [] a.do = "front"   -> [show |-> show, run |-> [run EXCEPT !.fore = a.what]]
    [] a.do = "install" -> [show |-> show, run |-> [Forgotten(run, a.what) EXCEPT !.owners = Append(@, a.what), !.fore = IF @ = a.what THEN "" ELSE @]]
    [] a.do = "off"     -> LET s == Told(show, TRUE, 0, a.what)
                           IN  Of(Collected(s), LastBrought([run EXCEPT !.dark = TRUE, !.sees = 0], s))
    [] a.do = "on"      -> [show |-> show, run |-> [run EXCEPT !.dark = FALSE]]
    [] a.do = "pass"    -> [show |-> show, run |-> Pass]
    [] a.do = "leave"   -> LET r == [run EXCEPT !.sees = 0] IN Of(Back(show, run.sees), [r EXCEPT !.at = Then(r)])
    [] a.do = "back"    -> LET r == [run EXCEPT !.asked = None] IN Of(Back(show, run.asked[1]), [r EXCEPT !.at = Then(r)])
    [] a.do = "put"     -> IF Free(show, run.prompt) THEN Of(Settled(Put(show, run.prompt)), [run EXCEPT !.asked = run.prompt, !.at = "sync"])
                           ELSE Of(Settled(show), [run EXCEPT !.prompt = None, !.at = "sync"])
    [] a.do = "sync"    -> LET s == Told(show, run.dark, run.front, a.what)
                           IN  Of(Collected(s), [Hear(Brought(run, s)) EXCEPT !.at = "calls"])
    [] a.do = "later"   -> [show |-> show, run |-> [run EXCEPT !.at = "calls"]]
    [] a.do = "tap"     -> [show |-> IF Counts(show) THEN Answered(show, a.what) ELSE show, run |-> run]
    [] a.do = "read"    -> [show |-> [show EXCEPT !.ready = TRUE], run |-> run]
    [] a.do = "idle"    -> [show |-> Settled([show EXCEPT !.locked = TRUE]), run |-> run]
    [] a.do = "type"    -> [show |-> [show EXCEPT !.check = TRUE], run |-> run]
    [] a.do = "checked" -> [show |-> Settled(Right(show)), run |-> run]

Init ==
  /\ show = [up |-> None, ready |-> FALSE, mail |-> None, gone |-> 0, front |-> 0, share |-> 0,
             locked |-> Locks, dark |-> FALSE, open |-> ~Locks, news |-> FALSE, check |-> FALSE]
  /\ run = [at |-> "calls", fore |-> "", front |-> 0, prompt |-> None, asked |-> None, sees |-> 0, kept |-> [w \in Wants |-> "?"],
            mail |-> None, news |-> FALSE, dark |-> FALSE, locked |-> Locks, loaded |-> ~Locks, owners |-> <<"notes", "music">>]
  /\ truth = [said |-> {}, read |-> None, unread |-> FALSE]
  /\ did = <<>>
Next ==
  \E a \in {a \in Steps : Can(a)} :
    LET n == Do(a)  taps == a.do = "tap" /\ Counts(show)
    IN  /\ show' = n.show /\ run' = n.run /\ did' = <<a.do, a.what>>
        /\ truth' = [said   |-> IF taps THEN {t \in truth.said : <<t[1], t[2]>> # show.up} \cup {<<show.up[1], show.up[2], a.what>>} ELSE truth.said,
                     read   |-> IF a.do = "read" THEN show.up ELSE truth.read,
                     unread |-> truth.unread \/ (taps /\ truth.read # show.up)]
Spec == Init /\ [][Next]_vars

\* The last step makes no difference to what can happen.
Apart == <<show, run, truth>>

-----------------------------------------------------------------------------
\* The promises

\* An app holds a power, or is refused it for good, only if the person said so to a question
\* about this very program and this very power.
OnlyIfSaid ==
  \A w \in Wants : run.kept[w] # "?" => <<Runs(run, Want[w][1]), Want[w][2], run.kept[w] = "yes">> \in truth.said
\* The agent sees an app's screen only if the person said so, and never a locked or dark one's.
OnlySeenIfSaid == show.share # 0 => <<show.share, "screen", TRUE>> \in truth.said /\ ~show.locked /\ ~show.dark
\* Every answer is to a question that stood there long enough to be read.
OnlyWhatWasRead == ~truth.unread
\* Nobody is asked anything on a locked phone, or while the screen is off.
NothingOverTheLock == show.locked \/ show.dark => show.up = None
\* What the Runtime waits for is on the screen, or its answer is on the way: no app waits for ever.
NobodyWaitsInVain ==
  LET comes(p) == show.gone = p \/ (show.mail # None /\ show.mail[1] = p) \/ (run.mail # None /\ run.mail[1] = p)
  IN  /\ run.asked # None => (show.up # None /\ show.up[1] = run.asked[1]) \/ comes(run.asked[1])
      /\ run.sees # 0 => show.up = <<run.sees, "screen">> \/ comes(run.sees)
\* Once the passcode opened /data, the Runtime loads it, or is about to hear of it.
DataComesIn == show.open => run.loaded \/ run.news \/ show.news

-----------------------------------------------------------------------------
\* Broken on purpose: each stands in for the operator before the "_" (test_tla.py).

LastBrought_lost(r, s)  == IF s.gone # 0 THEN Over(r, s.gone) ELSE r   \* what comes as the screen goes off is dropped
Matches_byProcess(r, p) == r.prompt[1] = p     \* an answer is taken for whatever is asked now
Waiting_never(s)        == FALSE               \* the next question comes before the last answer is collected,
Emptied_never(s, p)     == s                   \* which stays there when its question is taken back
Goes_never(s)           == FALSE               \* a question stands over the lock
Unseen_never(s)         == s                   \* the agent goes on seeing the app when the phone locks
Counts_always(s)        == TRUE                \* the buttons work as soon as they are there
Over_unheard(r, p)      == r                   \* that a question went is not acted on
Forgotten_never(r, app) == r                   \* the next program of the name has the answers
=============================================================================
