------------------------------ MODULE BootTable ------------------------------
\* What conform/ plays against the shipped code: every state of the slots and of Storage's
\* memory, the step that leads to it, and what each request (or the bootloader) does there.
EXTENDS Boot
VARIABLES
  id,     \* a number for this state
  from    \* the state before it, and the step from there
B(b)     == IF b THEN 1 ELSE 0
Short(m) == <<m.lun>> \o [i \in 1..2 |-> LET r == m.rec[i - 1] IN <<r.rank, B(r.active), r.tries, B(r.ok), B(r.bad)>>]
Seen(e)  == CASE e.op = "meta" -> <<"meta", Short(e.meta)>> [] e.op = "sector" -> <<"sector", e.slot, e.cell, e.is>> [] OTHER -> <<"flush">>
SeenAll(fx) == [i \in 1..Len(fx) |-> Seen(fx[i])]
Row ==
  <<id, from, Short(meta), cell[0], cell[1], run, ram.slot,
    IF run = Off
    THEN LET b == BootloaderRun(meta) IN {<<<<"Start">>, SeenAll(Metas(b.steps)), b.slot>>}
    ELSE IF ~Systems[System(Now)].runs THEN {}
    ELSE {LET d == Do(Now, a) IN <<a, SeenAll(d.fx), d.out>> : a \in {a \in Requests : Asked(Now, a)}}>>
Emit == PrintT(ToString(Row))
TInit == Init /\ id = 0 /\ from = <<>> /\ TLCSet(1, 0)
TNext == Next /\ id' = TLCGet(1) + 1 /\ TLCSet(1, id') /\ from' = <<id, did'>>
TSpec == TInit /\ [][TNext]_<<meta, cell, loose, run, ram, truth, did, id, from>>
\* Which states are one here (VIEW). How many tries are left beyond one matters to the
\* bootloader, and all of them to who looks for the running slot (`Waits`): every start and
\* every switched-off phone keeps its number, and the states that requests lead to from there do not.
Rough(r) == IF r.tries \in 2..Tries - 2 THEN [r EXCEPT !.tries = 2] ELSE r
Same == [meta |-> IF run = Off \/ ram = [Fresh EXCEPT !.slot = ram.slot] THEN meta ELSE [meta EXCEPT !.rec = [i \in Slot |-> Rough(@[i])]],
         cell |-> cell, loose |-> loose, run |-> run, ram |-> ram]
=============================================================================
