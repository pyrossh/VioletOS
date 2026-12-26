---------------------------- MODULE WindowTable -----------------------------
\* What conform/ plays against the shipped code: every state of the memory and of the two sides,
\* the step that leads to it, and what each side does to the memory next.
EXTENDS Window
VARIABLES
  id,     \* a number for this state
  from    \* the state before it, and the step from there
After(z) == <<z.turn, z.cells>>
Row == <<id, from, After(w),
         (IF BridgeCan(w) THEN {<<"bridge", Head(w.bridge.todo), After(BridgeStep(w))>>} ELSE {})
         \cup (IF StorageCan(w) THEN {<<"storage", StorageDoes(w), After(StorageStep(w))>>} ELSE {})>>
Emit == PrintT(ToString(Row))
TInit == Init /\ id = 0 /\ from = <<>> /\ TLCSet(1, 0)
TNext == Next /\ id' = TLCGet(1) + 1 /\ TLCSet(1, id') /\ from' = <<id, did'>>
TSpec == TInit /\ [][TNext]_<<w, did, id, from>>
Same == <<w.turn, w.cells, w.bridge, w.storage>>
=============================================================================
