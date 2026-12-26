----------------------------- MODULE PhoneTable ------------------------------
\* What each part costs that is in evil hands alone: a line for everything it loses.
\* (An evil app is always there, so the apps are not one of them.)
EXTENDS Phone
VARIABLE who
TInit == TLCSet(1, {}) /\ \E p \in Parts \ {"OPEN_APP"} : Starts({p}) /\ who = p
TNext == Next /\ UNCHANGED who
TSpec == TInit /\ [][TNext]_<<vars, who>>
Same == <<phone, evil, lost, who>>
Emit == \A x \in lost : <<who, x>> \in TLCGet(1) \/ (TLCSet(1, TLCGet(1) \cup {<<who, x>>}) /\ PrintT(ToString(<<who, x>>)))
=============================================================================
