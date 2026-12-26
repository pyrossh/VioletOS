----------------------------- MODULE MemoryTable -----------------------------
\* What conform/ plays against the shipped code: every state of the process manager, the request
\* that leads to it, and what every request does there.
EXTENDS Memory
VARIABLES
  id,     \* a number for this state
  from    \* the state before it, and the request from there
\* What an app has mapped: where, which page, whether it may write, and whose bytes are in it.
Whose(w, s, place) == LET b == w.bytes[At(w, s, place)] IN IF place = "mem" THEN <<b # {}>> ELSE <<s \in b, "file" \in b, b \ {s, "file"} # {}>>
Shown(w) == <<{<<s, place, At(w, s, place), Writable(w, s, place), Whose(w, s, place)>> : <<s, place>> \in {x \in Slots \X Places : Mapped(w, x[1], x[2])}}, w.m.seen, Len(w.m.free)>>
Asked(r) == <<r.do, r.s, r.x, r.page>>
Row == <<id, from, Shown(W), {LET a == Answer(W, r) IN <<Asked(r), a.says, Shown(a.w)>> : r \in {r \in Requests : Can(W, r)}}>>
Emit == PrintT(ToString(Row))
TInit == Init /\ id = 0 /\ from = <<>> /\ TLCSet(1, 0)
TNext ==
  /\ \/ \E r \in Requests : Can(W, r) /\ (LET a == Answer(W, r) IN Becomes(a.w) /\ did' = <<r, a.says>>) /\ UNCHANGED ending
     \/ \E s \in Slots, place \in Places : Store(s, place)
  /\ id' = TLCGet(1) + 1 /\ TLCSet(1, id') /\ from' = <<id, Asked(did'[1])>>
TSpec == TInit /\ [][TNext]_<<vars, id, from>>
\* (which free page is next, and what is in it, shows only in what an app gets)
Same == <<{Role(p) : p \in {p \in Page : \A i \in DOMAIN m.free : m.free[i] # p}}, [s \in Slots |-> <<m.app[s].there, m.app[s].new, m.app[s].places, m.app[s].soft>>],
          m.obj["mem"].there, m.obj["file"].there>>
=============================================================================
