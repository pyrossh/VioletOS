---------------------------- MODULE ConsentTable -----------------------------
\* What conform/ plays against the shipped code: every state of Display and the Open Runtime,
\* the step that leads to it, and what each step does there.
EXTENDS Consent
VARIABLES
  id,     \* a number for this state
  from    \* the state before it, and the step from there
Shown(s) == <<s.up, s.mail, s.gone, s.news, s.locked, s.open, s.check, s.share # 0>>
Known(r) == <<r.at, r.prompt, r.asked # None, r.sees, r.loaded, {<<Want[w][1], Want[w][2], r.kept[w]>> : w \in {w \in Wants : Want[w][2] # "screen"}}>>
Row == <<id, from, Shown(show), Known(run), {LET n == Do(a) IN <<<<a.do, IF a.do = "ask" THEN Want[a.what] ELSE a.what>>, Shown(n.show), Known(n.run)>> : a \in {a \in Steps : Can(a)}}>>
Emit == PrintT(ToString(Row))
TInit == Init /\ id = 0 /\ from = <<>> /\ TLCSet(1, 0)
TNext == Next /\ id' = TLCGet(1) + 1 /\ TLCSet(1, id') /\ from' = <<id, <<did'[1], IF did'[1] = "ask" THEN Want[did'[2]] ELSE did'[2]>>>>
TSpec == TInit /\ [][TNext]_<<vars, id, from>>
Same == <<show, run>>
=============================================================================
