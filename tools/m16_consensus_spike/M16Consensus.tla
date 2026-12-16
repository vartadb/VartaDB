---- MODULE M16Consensus ----
EXTENDS Naturals, FiniteSets, Sequences

CONSTANTS
    Servers,        \* e.g. {"n1", "n2", "n3"}
    MaxTerm,        \* e.g. 2
    MaxLogLen,      \* e.g. 3
    Values          \* e.g. {"v1", "v2"}

VARIABLES
    currentTerm,    \* [Servers -> Nat] (durable)
    votedFor,       \* [Servers -> Servers \cup {"Nil"}] (durable)
    log,            \* [Servers -> Seq([term: Nat, val: Values])] (durable)
    state,          \* [Servers -> {"Follower", "Candidate", "Leader", "Crashed"}]
    commitIndex,    \* [Servers -> Nat]
    appliedIndex,   \* [Servers -> Nat] (durable)
    votesGranted,   \* [Servers -> SUBSET Servers]
    nextIndex,      \* [Servers -> [Servers -> Nat]]
    matchIndex,     \* [Servers -> [Servers -> Nat]]
    messages,       \* Bag/Set of in-flight RPC messages
    acked           \* Set of [idx: Nat, term: Nat, val: Values] acknowledged to clients

vars == <<currentTerm, votedFor, log, state, commitIndex, appliedIndex,
          votesGranted, nextIndex, matchIndex, messages, acked>>

Quorums == { Q \in SUBSET Servers : Cardinality(Q) * 2 > Cardinality(Servers) }

LastTerm(s) == IF Len(log[s]) = 0 THEN 0 ELSE log[s][Len(log[s])].term

Init ==
    /\ currentTerm = [s \in Servers |-> 0]
    /\ votedFor = [s \in Servers |-> "Nil"]
    /\ log = [s \in Servers |-> <<>>]
    /\ state = [s \in Servers |-> "Follower"]
    /\ commitIndex = [s \in Servers |-> 0]
    /\ appliedIndex = [s \in Servers |-> 0]
    /\ votesGranted = [s \in Servers |-> {}]
    /\ nextIndex = [s \in Servers |-> [t \in Servers |-> 1]]
    /\ matchIndex = [s \in Servers |-> [t \in Servers |-> 0]]
    /\ messages = {}
    /\ acked = {}

\* Start election (timeout)
StartElection(s) ==
    /\ state[s] \in {"Follower", "Candidate"}
    /\ currentTerm[s] < MaxTerm
    /\ LET newTerm == currentTerm[s] + 1 IN
       /\ currentTerm' = [currentTerm EXCEPT ![s] = newTerm]
       /\ state' = [state EXCEPT ![s] = "Candidate"]
       /\ votedFor' = [votedFor EXCEPT ![s] = s]
       /\ votesGranted' = [votesGranted EXCEPT ![s] = {s}]
       /\ messages' = messages \cup
            { [type |-> "RVReq", term |-> newTerm, from |-> s, to |-> t,
               lastLogIdx |-> Len(log[s]), lastLogTerm |-> LastTerm(s)] :
               t \in Servers \ {s} }
    /\ UNCHANGED <<log, commitIndex, appliedIndex, nextIndex, matchIndex, acked>>

\* Handle RequestVote Request
HandleRVReq(m) ==
    /\ m.type = "RVReq"
    /\ state[m.to] /= "Crashed"
    /\ LET s == m.to
           termOk == m.term >= currentTerm[s]
           newTerm == IF m.term > currentTerm[s] THEN m.term ELSE currentTerm[s]
           newVotedFor == IF m.term > currentTerm[s] THEN "Nil" ELSE votedFor[s]
           newState == IF m.term > currentTerm[s] THEN "Follower" ELSE state[s]
           logOk == \/ m.lastLogTerm > LastTerm(s)
                    \/ (m.lastLogTerm = LastTerm(s) /\ m.lastLogIdx >= Len(log[s]))
           grant == termOk /\ logOk /\ (newVotedFor \in {"Nil", m.from})
       IN
       /\ currentTerm' = [currentTerm EXCEPT ![s] = newTerm]
       /\ state' = [state EXCEPT ![s] = newState]
       /\ votedFor' = [votedFor EXCEPT ![s] = IF grant THEN m.from ELSE newVotedFor]
       /\ messages' = messages \cup
            { [type |-> "RVResp", term |-> newTerm, from |-> s, to |-> m.from, granted |-> grant] }
    /\ UNCHANGED <<log, commitIndex, appliedIndex, votesGranted, nextIndex, matchIndex, acked>>

\* Handle RequestVote Response
HandleRVResp(m) ==
    /\ m.type = "RVResp"
    /\ state[m.to] /= "Crashed"
    /\ LET s == m.to IN
       IF m.term > currentTerm[s] THEN
           /\ currentTerm' = [currentTerm EXCEPT ![s] = m.term]
           /\ state' = [state EXCEPT ![s] = "Follower"]
           /\ votedFor' = [votedFor EXCEPT ![s] = "Nil"]
           /\ UNCHANGED <<log, commitIndex, appliedIndex, votesGranted, nextIndex, matchIndex, messages, acked>>
       ELSE IF state[s] = "Candidate" /\ m.term = currentTerm[s] /\ m.granted THEN
           LET newVotes == votesGranted[s] \cup {m.from} IN
           /\ votesGranted' = [votesGranted EXCEPT ![s] = newVotes]
           /\ IF newVotes \in Quorums THEN
                  /\ state' = [state EXCEPT ![s] = "Leader"]
                  /\ nextIndex' = [nextIndex EXCEPT ![s] = [t \in Servers |-> Len(log[s]) + 1]]
                  /\ matchIndex' = [matchIndex EXCEPT ![s] = [t \in Servers |-> IF t = s THEN Len(log[s]) ELSE 0]]
              ELSE
                  UNCHANGED <<state, nextIndex, matchIndex>>
           /\ UNCHANGED <<currentTerm, votedFor, log, commitIndex, appliedIndex, messages, acked>>
       ELSE
           UNCHANGED vars

\* Client Propose on Leader
ClientPropose(s, v) ==
    /\ state[s] = "Leader"
    /\ Len(log[s]) < MaxLogLen
    /\ LET entry == [term |-> currentTerm[s], val |-> v] IN
       /\ log' = [log EXCEPT ![s] = Append(log[s], entry)]
       /\ matchIndex' = [matchIndex EXCEPT ![s][s] = Len(log[s]) + 1]
    /\ UNCHANGED <<currentTerm, votedFor, state, commitIndex, appliedIndex,
                 votesGranted, nextIndex, messages, acked>>

\* Leader sends AppendEntries to peer t
SendAE(s, t) ==
    /\ state[s] = "Leader"
    /\ s /= t
    /\ LET prevIdx == nextIndex[s][t] - 1
           prevTerm == IF prevIdx = 0 THEN 0 ELSE log[s][prevIdx].term
           entries == IF nextIndex[s][t] <= Len(log[s])
                      THEN SubSeq(log[s], nextIndex[s][t], Len(log[s]))
                      ELSE <<>>
       IN
       /\ messages' = messages \cup
            { [type |-> "AEReq", term |-> currentTerm[s], from |-> s, to |-> t,
               prevIdx |-> prevIdx, prevTerm |-> prevTerm,
               entries |-> entries, leaderCommit |-> commitIndex[s]] }
    /\ UNCHANGED <<currentTerm, votedFor, log, state, commitIndex, appliedIndex,
                 votesGranted, nextIndex, matchIndex, acked>>

\* Handle AppendEntries Request
HandleAEReq(m) ==
    /\ m.type = "AEReq"
    /\ state[m.to] /= "Crashed"
    /\ LET s == m.to IN
       IF m.term < currentTerm[s] THEN
           /\ messages' = messages \cup
                { [type |-> "AEResp", term |-> currentTerm[s], from |-> s, to |-> m.from,
                   success |-> FALSE, matchIdx |-> 0] }
           /\ UNCHANGED <<currentTerm, votedFor, log, state, commitIndex, appliedIndex,
                        votesGranted, nextIndex, matchIndex, acked>>
       ELSE
           LET newVotedFor == IF m.term > currentTerm[s] THEN "Nil" ELSE votedFor[s]
               logOk == \/ m.prevIdx = 0
                        \/ (m.prevIdx <= Len(log[s]) /\ log[s][m.prevIdx].term = m.prevTerm)
           IN
           /\ currentTerm' = [currentTerm EXCEPT ![s] = m.term]
           /\ votedFor' = [votedFor EXCEPT ![s] = newVotedFor]
           /\ state' = [state EXCEPT ![s] = "Follower"]
           /\ IF logOk THEN
                  LET prefix == IF m.prevIdx = 0 THEN <<>> ELSE SubSeq(log[s], 1, m.prevIdx)
                      newLog == prefix \o m.entries
                      newCommit == IF m.leaderCommit > commitIndex[s]
                                   THEN IF m.leaderCommit <= Len(newLog) THEN m.leaderCommit ELSE Len(newLog)
                                   ELSE commitIndex[s]
                  IN
                  /\ log' = [log EXCEPT ![s] = newLog]
                  /\ commitIndex' = [commitIndex EXCEPT ![s] = newCommit]
                  /\ messages' = messages \cup
                       { [type |-> "AEResp", term |-> m.term, from |-> s, to |-> m.from,
                          success |-> TRUE, matchIdx |-> Len(newLog)] }
              ELSE
                  /\ UNCHANGED <<log, commitIndex>>
                  /\ messages' = messages \cup
                       { [type |-> "AEResp", term |-> m.term, from |-> s, to |-> m.from,
                          success |-> FALSE, matchIdx |-> 0] }
           /\ UNCHANGED <<appliedIndex, votesGranted, nextIndex, matchIndex, acked>>

\* Handle AppendEntries Response + Advance CommitIndex
HandleAEResp(m) ==
    /\ m.type = "AEResp"
    /\ state[m.to] /= "Crashed"
    /\ LET s == m.to IN
       IF m.term > currentTerm[s] THEN
           /\ currentTerm' = [currentTerm EXCEPT ![s] = m.term]
           /\ state' = [state EXCEPT ![s] = "Follower"]
           /\ votedFor' = [votedFor EXCEPT ![s] = "Nil"]
           /\ UNCHANGED <<log, commitIndex, appliedIndex, votesGranted, nextIndex, matchIndex, messages, acked>>
       ELSE IF state[s] = "Leader" /\ m.term = currentTerm[s] THEN
           IF m.success THEN
               LET newMatch == [matchIndex[s] EXCEPT ![m.from] =
                                 IF m.matchIdx > matchIndex[s][m.from] THEN m.matchIdx ELSE matchIndex[s][m.from]]
                   newNext == [nextIndex[s] EXCEPT ![m.from] = newMatch[m.from] + 1]
                   agree(i) == { t \in Servers : newMatch[t] >= i }
                   canCommit == { i \in 1..Len(log[s]) :
                                   /\ i > commitIndex[s]
                                   /\ log[s][i].term = currentTerm[s]
                                   /\ agree(i) \in Quorums }
                   newCommit == IF canCommit = {} THEN commitIndex[s]
                                ELSE CHOOSE i \in canCommit : \A j \in canCommit : i >= j
               IN
               /\ matchIndex' = [matchIndex EXCEPT ![s] = newMatch]
               /\ nextIndex' = [nextIndex EXCEPT ![s] = newNext]
               /\ commitIndex' = [commitIndex EXCEPT ![s] = newCommit]
               /\ UNCHANGED <<currentTerm, votedFor, log, state, appliedIndex, votesGranted, messages, acked>>
           ELSE
               /\ nextIndex' = [nextIndex EXCEPT ![s][m.from] =
                                 IF nextIndex[s][m.from] > 1 THEN nextIndex[s][m.from] - 1 ELSE 1]
               /\ UNCHANGED <<currentTerm, votedFor, log, state, commitIndex, appliedIndex,
                            votesGranted, matchIndex, messages, acked>>
       ELSE
           UNCHANGED vars

\* Apply committed entry and (if Leader) acknowledge to client ONLY AFTER durable apply
ApplyCommitted(s) ==
    /\ state[s] /= "Crashed"
    /\ appliedIndex[s] < commitIndex[s]
    /\ LET nextIdx == appliedIndex[s] + 1
           entry == log[s][nextIdx]
       IN
       /\ appliedIndex' = [appliedIndex EXCEPT ![s] = nextIdx]
       /\ acked' = IF state[s] = "Leader"
                   THEN acked \cup {[idx |-> nextIdx, term |-> entry.term, val |-> entry.val]}
                   ELSE acked
    /\ UNCHANGED <<currentTerm, votedFor, log, state, commitIndex, votesGranted,
                 nextIndex, matchIndex, messages>>

\* Crash & Restart preserving durable state (currentTerm, votedFor, log, appliedIndex)
Crash(s) ==
    /\ state[s] /= "Crashed"
    /\ state' = [state EXCEPT ![s] = "Crashed"]
    /\ commitIndex' = [commitIndex EXCEPT ![s] = appliedIndex[s]]
    /\ votesGranted' = [votesGranted EXCEPT ![s] = {}]
    /\ UNCHANGED <<currentTerm, votedFor, log, appliedIndex, nextIndex, matchIndex, messages, acked>>

Restart(s) ==
    /\ state[s] = "Crashed"
    /\ state' = [state EXCEPT ![s] = "Follower"]
    /\ UNCHANGED <<currentTerm, votedFor, log, commitIndex, appliedIndex, votesGranted,
                 nextIndex, matchIndex, messages, acked>>

Next ==
    \/ \E s \in Servers : StartElection(s)
    \/ \E m \in messages : HandleRVReq(m) \/ HandleRVResp(m) \/ HandleAEReq(m) \/ HandleAEResp(m)
    \/ \E s \in Servers, v \in Values : ClientPropose(s, v)
    \/ \E s, t \in Servers : SendAE(s, t)
    \/ \E s \in Servers : ApplyCommitted(s) \/ Crash(s) \/ Restart(s)

Spec == Init /\ [][Next]_vars

\* --- Safety Invariants ---

ElectionSafety ==
    \A s, t \in Servers :
        (state[s] = "Leader" /\ state[t] = "Leader" /\ currentTerm[s] = currentTerm[t]) => s = t

LogMatching ==
    \A s, t \in Servers :
        \A i \in 1..Len(log[s]) :
            (i <= Len(log[t]) /\ log[s][i].term = log[t][i].term) =>
                SubSeq(log[s], 1, i) = SubSeq(log[t], 1, i)

StateMachineSafety ==
    \A s, t \in Servers :
        \A i \in 1..appliedIndex[s] :
            i <= appliedIndex[t] => log[s][i] = log[t][i]

AcknowledgedCommitPreserved ==
    \A a \in acked :
        \E Q \in Quorums : \A s \in Q :
            a.idx <= Len(log[s]) /\ log[s][a.idx].term = a.term /\ log[s][a.idx].val = a.val

====
