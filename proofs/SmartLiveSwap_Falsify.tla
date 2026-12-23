----------------------- MODULE SmartLiveSwap_Falsify -----------------------
(*
  Negative Falsifiability Check (Mutation Test of the TLA+ Specification)
  Intentionally removes the RCU epoch pinning check from ReclaimUnpinnedVersion,
  allowing an old version to be freed while a request is still in-flight.
  TLC MUST discover a concrete counterexample violating `InFlightPinnedValid`
  and `ZeroDropsTornReadsReplays` (tornReads > 0), proving the safety invariants
  are genuinely falsifiable and NOT tautological!
*)
EXTENDS SmartLiveSwap

UnsafeReclaimWithoutRcuPin(v) ==
    /\ v \in staged
    /\ v /= activeVer
    /\ v /= lkgVer
    \* BUG INJECTED: omits `\A r \in ReqIds : inFlight[r] /= v`!
    /\ staged' = staged \ {v}
    /\ UNCHANGED <<activeVer, lkgVer, highestSeen, inFlight, slotAAlive, slotBAlive,
                   activeSlot, stateTransferred, cpConnected, droppedReqs, tornReads, replayAccepted>>

FalsifyNext ==
    \/ Next
    \/ \E v \in 1..MaxVersion : UnsafeReclaimWithoutRcuPin(v)

FalsifySpec == Init /\ [][FalsifyNext]_vars
=============================================================================
