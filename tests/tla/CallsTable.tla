----------------------------- MODULE CallsTable -----------------------------
\* What conform/ plays against the shipped code: every state of the programs and the Open Runtime, the
\* step that leads to it, and what becomes of everything the Open Runtime may do there, also when it
\* fails meanwhile.
EXTENDS Calls
VARIABLES
  id,     \* a number for this state
  from    \* the state before it, and the step from there
Slot(z, s) == <<z.space[s], z.app[s].there, [n \in Numbers |-> <<z.thread[s][n].is, z.thread[s][n].badge, z.thread[s][n].how>>],
                [i \in DOMAIN z.app[s].threads |-> <<z.app[s].threads[i].alive, z.app[s].threads[i].call, z.app[s].threads[i].wait>>]>>
Shown(z)   == <<Slot(z, "left"), Slot(z, "right"), z.saved, z.pages # <<>>>>
Answer(what, r) == <<what, Shown(Done(r)), IF "failures" \in Has THEN {Shown(Again(r.at[j])) : j \in DOMAIN r.at} ELSE {}>>
Row == <<id, from, Shown(w),
         {Answer(<<x[3], x[1], x[2]>>, Serve(w, x[1], x[2], x[3])) : x \in {x \in Slots \X Numbers \X What : Can(w, x[1], x[2], x[3])}}
         \cup {Answer(<<"wake", x[1], x[2]>>, Wake(w, x[1], x[2])) : x \in Waits(w)}
         \cup (IF w.pages # <<>> THEN {Answer(<<"page comes">>, Page(w))} ELSE {})>>
Emit == PrintT(ToString(Row))
TInit == Init /\ id = 0 /\ from = <<>> /\ TLCSet(1, 0)
TNext == Next /\ id' = TLCGet(1) + 1 /\ TLCSet(1, id') /\ from' = <<id, did'>>
TSpec == TInit /\ [][TNext]_<<vars, id, from>>
Same == w
=============================================================================
