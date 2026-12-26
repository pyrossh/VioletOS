--------------------------- MODULE PackagesTable ----------------------------
\* What conform/ plays against the shipped code: every state of the banks and of the
\* supervisor's memory, the step that leads to it, and what each request does there.
EXTENDS Packages
VARIABLES
  id,     \* a number for this state
  from    \* the state before it, and the step from there
Short(c)  == <<c.has["display"], c.has["audio"], c.floor["display"], c.floor["audio"]>>
Bank(b)   == <<Short(b[1]), Short(b[2]), b[3].gen, Short(b[3].of)>>
Effect(e) == IF e.op = "flush" THEN <<"flush">> ELSE
  IF e.cell = 3 THEN <<"put", e.bank, 3, e.is.gen, Short(e.is.of)>> ELSE <<"put", e.bank, e.cell, Short(e.is)>>
Memory(r) == <<r.on, Short(r.run), r.from, r.trial, r.crashes>>
Row ==
  <<id, from, Bank(bank[1]), Bank(bank[2]), Memory(ram),
    {LET d == Do(Now, a) IN <<a, [i \in 1..Len(d.fx) |-> Effect(d.fx[i])], d.out, Memory(d.ram)>> : a \in {a \in Requests : Asked(Now, a)}}>>
Emit == PrintT(ToString(Row))
TInit == Init /\ id = 0 /\ from = <<>> /\ TLCSet(1, 0)
TNext == Next /\ id' = TLCGet(1) + 1 /\ TLCSet(1, id') /\ from' = <<id, did'>>
TSpec == TInit /\ [][TNext]_<<bank, loose, ram, truth, did, id, from>>
Same == [Apart EXCEPT !.truth = 0]
=============================================================================
