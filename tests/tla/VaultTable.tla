----------------------------- MODULE VaultTable -----------------------------
\* What conform/ plays against the shipped code: every state of the key block and of
\* Storage's memory, the step that leads to it, and what each request does there.
EXTENDS Vault
VARIABLES
  id,     \* a number for this state
  from    \* the state before it, and the step from there
Short(b) == <<b.gen, b.wrong, b.code, b.key, b.usb>>
Seen(e) == CASE e.op = "write" -> <<"write", e.at, Short(e.is)>> [] e.op = "flush" -> <<"flush">> [] e.op = "check" -> <<"check", e.right>>
Row ==
  <<id, from, <<Short(disk[0]), Short(disk[1])>>, ram.on, ram.key, ram.wait,
    IF ram.on THEN {LET d == Do(Now, a) IN <<a, [i \in 1..Len(d.fx) |-> Seen(d.fx[i])], d.out, d.ram.key>> : a \in {a \in Requests : Allowed(Now, a)}}
    ELSE {}>>
Emit == PrintT(ToString(Row))
TInit == Init /\ id = 0 /\ from = <<>> /\ TLCSet(1, 0)
TNext == Next /\ id' = TLCGet(1) + 1 /\ TLCSet(1, id') /\ from' = <<id, did'>>
TSpec == TInit /\ [][TNext]_<<disk, loose, ram, truth, did, id, from>>
Same == [Apart EXCEPT !.truth = 0]
=============================================================================
