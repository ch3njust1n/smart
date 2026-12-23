/-
  SMART Architecture — Machine-Checked Formal Safety Proofs (Lean 4.37.1)
  =======================================================================
  Formalizes the core security & execution invariants of the SMART runtime model
  (`crates/smart-ir/src/lib.rs`, `crates/smart-vm/src/lib.rs`, `control-plane/smart_cp/verifier.py`):

    Theorem 1: `expr_taint_soundness`          — Static Clean certification implies runtime Clean value.
    Theorem 2: `program_taint_noninterference` — Verified programs NEVER emit tainted Clean-effects or signals.
    Theorem 3: `guard_purity_and_monotonicity` — Verified DefensiveGuards NEVER mutate state, NEVER emit effects,
                                                 and ONLY monotonically tighten fuel caps.
    Theorem 4: `sosr_irreversible_safety`      — N-Variant Effect Arbiter guarantees NO divergent irreversible
                                                 effect from a compromised candidate can commit.
    Theorem 5: `monotonic_version_antireplay`  — Strict monotonic staging rejects all replays and downgrades.
    Theorem 6: `fail_closed_z3_admittance`     — Verifier gate admits patches ONLY on Z3 `unsat` + static OK + valid sig.
    Theorem 7: `bounded_fuel_termination`      — Every SMART-VM execution is total and terminates within its fuel budget.

  Verified by Lean 4 kernel with ZERO `sorry` and ZERO custom axioms (`#print axioms`).
  Model-to-code boundary: proofs verify the formal SMART-IR operational model;
  Rust implementation equivalence relies on the audited `smart-ir`/`smart-vm` TCB.
-/

namespace SmartArchitecture

/-! ## 1. Information-Flow Taint Lattice & Tagged Values -/

inductive Taint where
  | clean
  | tainted (origin : String)
  deriving DecidableEq, Repr

def Taint.isTainted : Taint → Bool
  | .clean     => false
  | .tainted _ => true

def Taint.join : Taint → Taint → Taint
  | .tainted a, _          => .tainted a
  | .clean,     .tainted b => .tainted b
  | .clean,     .clean     => .clean

theorem taint_join_clean {a b : Taint} (ha : a = .clean) (hb : b = .clean) :
    Taint.join a b = .clean := by
  subst ha; subst hb; rfl

inductive Val where
  | null
  | int (n : Int)
  | bool (b : Bool)
  | str (s : String)
  deriving DecidableEq, Repr

structure TaggedVal where
  data  : Val
  taint : Taint
  deriving DecidableEq, Repr

inductive PatchKind where
  | implementation
  | defensiveGuard
  deriving DecidableEq, Repr

/-! ## 2. Contract Envelope, Core SMART-IR AST & Static Verifier -/

structure Envelope where
  inputTainted        : String → Bool
  effectRequiresClean : String → Bool
  capRequiresClean    : String → Bool
  capIsMutating       : String → Bool
  maxFuel             : Nat

inductive Expr where
  | litInt (n : Int)
  | litBool (b : Bool)
  | litStr (s : String)
  | var (name : String)
  | inputField (field : String)
  | binJoin (lhs rhs : Expr)
  | sanitizeAlnum (arg : Expr)
  | sanitizeUrl (arg : Expr)
  | callCap (cap : String) (arg : Expr)
  deriving Repr

inductive Stmt where
  | letBind (name : String) (requireClean : Bool) (rhs : Expr)
  | ifElse (cond : Expr) (thenBody elseBody : List Stmt)
  | stateSet (key : String) (val : Expr)
  | emitSignal (name : String) (arg : Expr)
  | emitEffect (name : String) (irreversible : Bool) (arg : Expr)
  | tightenBudget (newFuel : Nat)
  | reject (code : String)
  | ret (val : Expr)
  deriving Repr

structure EffectEvent where
  name         : String
  irreversible : Bool
  payload      : TaggedVal
  deriving DecidableEq, Repr

structure SignalEvent where
  name    : String
  payload : TaggedVal
  deriving DecidableEq, Repr

abbrev StaticTaintEnv := String → Bool
abbrev VarStore       := String → TaggedVal
abbrev KvStore        := String → Val

structure RuntimeState where
  vars     : VarStore
  kvState  : KvStore
  effects  : List EffectEvent
  signals  : List SignalEvent
  fuelCap  : Nat
  rejected : Bool
  returned : Option TaggedVal

def updateStaticEnv (senv : StaticTaintEnv) (x : String) (t : Bool) : StaticTaintEnv :=
  fun y => if y == x then t else senv y

def updateVarStore (vars : VarStore) (x : String) (v : TaggedVal) : VarStore :=
  fun y => if y == x then v else vars y

def updateKvStore (kv : KvStore) (k : String) (v : Val) : KvStore :=
  fun y => if y == k then v else kv y

def evalExpr (env : Envelope) (inputs : String → TaggedVal) (vars : VarStore) : Expr → TaggedVal
  | .litInt n        => ⟨.int n, .clean⟩
  | .litBool b       => ⟨.bool b, .clean⟩
  | .litStr s        => ⟨.str s, .clean⟩
  | .var x           => vars x
  | .inputField f    => inputs f
  | .binJoin l r     =>
      let vl := evalExpr env inputs vars l
      let vr := evalExpr env inputs vars r
      ⟨vl.data, Taint.join vl.taint vr.taint⟩
  | .sanitizeAlnum a => ⟨(evalExpr env inputs vars a).data, .clean⟩
  | .sanitizeUrl a   => ⟨(evalExpr env inputs vars a).data, .clean⟩
  | .callCap _ _     => ⟨.null, .clean⟩

def verifyExpr (env : Envelope) (kind : PatchKind) (senv : StaticTaintEnv) : Expr → Option Bool
  | .litInt _        => some false
  | .litBool _       => some false
  | .litStr _        => some false
  | .var x           => some (senv x)
  | .inputField f    => some (env.inputTainted f)
  | .binJoin l r     =>
      match verifyExpr env kind senv l, verifyExpr env kind senv r with
      | some tl, some tr => some (tl || tr)
      | _, _             => none
  | .sanitizeAlnum a =>
      match verifyExpr env kind senv a with
      | some _ => some false
      | none   => none
  | .sanitizeUrl a   =>
      match verifyExpr env kind senv a with
      | some _ => some false
      | none   => none
  | .callCap cap a   =>
      if kind == .defensiveGuard && env.capIsMutating cap then
        none
      else
        match verifyExpr env kind senv a with
        | some ta => if env.capRequiresClean cap && ta then none else some false
        | none    => none

def EnvSound (env : Envelope) (inputs : String → TaggedVal) (senv : StaticTaintEnv) (vars : VarStore) : Prop :=
  (∀ f, env.inputTainted f = false → (inputs f).taint = .clean) ∧
  (∀ x, senv x = false → (vars x).taint = .clean)

/-! ### Theorem 1: Expression Taint Soundness -/

theorem expr_taint_soundness
    (env : Envelope) (kind : PatchKind) (inputs : String → TaggedVal)
    (senv : StaticTaintEnv) (vars : VarStore) (e : Expr)
    (hsound : EnvSound env inputs senv vars) :
    ∀ t, verifyExpr env kind senv e = some t →
      t = false → (evalExpr env inputs vars e).taint = .clean := by
  induction e with
  | litInt _ => intro t _ _; rfl
  | litBool _ => intro t _ _; rfl
  | litStr _ => intro t _ _; rfl
  | var x =>
      intro t h ht
      simp [verifyExpr] at h
      subst h
      exact hsound.2 x ht
  | inputField f =>
      intro t h ht
      simp [verifyExpr] at h
      subst h
      exact hsound.1 f ht
  | binJoin l r ihl ihr =>
      intro t h ht
      simp only [verifyExpr] at h
      cases hl : verifyExpr env kind senv l with
      | none => simp [hl] at h
      | some tl =>
        cases hr : verifyExpr env kind senv r with
        | none => simp [hl, hr] at h
        | some tr =>
          simp [hl, hr] at h
          subst h
          cases tl with
          | true => simp at ht
          | false =>
            cases tr with
            | true => simp at ht
            | false =>
              have hcl := ihl false hl rfl
              have hcr := ihr false hr rfl
              simp [evalExpr, hcl, hcr, Taint.join]
  | sanitizeAlnum a _ => intro t _ _; rfl
  | sanitizeUrl a _   => intro t _ _; rfl
  | callCap cap a _   => intro t _ _; rfl

/-! ## 3. Statement Verification & Fuel-Bounded Operational Semantics -/

mutual
def verifyStmt (env : Envelope) (kind : PatchKind) (senv : StaticTaintEnv) : Stmt → Option StaticTaintEnv
  | .letBind x reqClean rhs =>
      match verifyExpr env kind senv rhs with
      | some tr =>
          if reqClean && tr then none
          else some (updateStaticEnv senv x (if reqClean then false else tr))
      | none => none
  | .ifElse cond tb eb =>
      match verifyExpr env kind senv cond with
      | none => none
      | some _ =>
          match verifyStmts env kind senv tb, verifyStmts env kind senv eb with
          | some s1, some s2 => some (fun x => s1 x || s2 x)
          | _, _             => none
  | .stateSet _ val =>
      if kind == .defensiveGuard then none
      else
        match verifyExpr env kind senv val with
        | some _ => some senv
        | none   => none
  | .emitSignal _ arg =>
      match verifyExpr env kind senv arg with
      | some false => some senv
      | _          => none
  | .emitEffect name _ arg =>
      if kind == .defensiveGuard then none
      else
        match verifyExpr env kind senv arg with
        | some ta => if env.effectRequiresClean name && ta then none else some senv
        | none    => none
  | .tightenBudget _ =>
      if kind == .defensiveGuard then some senv else none
  | .reject _ =>
      if kind == .defensiveGuard then some senv else none
  | .ret val =>
      if kind == .defensiveGuard then none
      else
        match verifyExpr env kind senv val with
        | some _ => some senv
        | none   => none

def verifyStmts (env : Envelope) (kind : PatchKind) (senv : StaticTaintEnv) : List Stmt → Option StaticTaintEnv
  | []      => some senv
  | s :: ss =>
      match verifyStmt env kind senv s with
      | some senv' => verifyStmts env kind senv' ss
      | none       => none
end

/-- Explicit execution outcome distinguishing normal completion vs. early exit/fuel exhaustion. -/
inductive ExecOutcome where
  | cont (st : RuntimeState)
  | halted (st : RuntimeState) -- rejected, returned, or fuel exhausted

def ExecOutcome.state : ExecOutcome → RuntimeState
  | .cont st   => st
  | .halted st => st

mutual
def execStmt (fuel : Nat) (env : Envelope) (inputs : String → TaggedVal) (st : RuntimeState) (s : Stmt) : ExecOutcome :=
  match fuel with
  | 0 => .halted st
  | fuel' + 1 =>
    if st.rejected || st.returned.isSome then .halted st
    else
      match s with
      | .letBind x _ rhs =>
          let v := evalExpr env inputs st.vars rhs
          .cont { st with vars := updateVarStore st.vars x v }
      | .ifElse cond tb eb =>
          let vc := evalExpr env inputs st.vars cond
          match vc.data with
          | .bool true => execStmts fuel' env inputs st tb
          | _          => execStmts fuel' env inputs st eb
      | .stateSet k val =>
          let v := evalExpr env inputs st.vars val
          .cont { st with kvState := updateKvStore st.kvState k v.data }
      | .emitSignal name arg =>
          let v := evalExpr env inputs st.vars arg
          .cont { st with signals := ⟨name, v⟩ :: st.signals }
      | .emitEffect name irrev arg =>
          let v := evalExpr env inputs st.vars arg
          .cont { st with effects := ⟨name, irrev, v⟩ :: st.effects }
      | .tightenBudget newFuel =>
          .cont { st with fuelCap := min st.fuelCap newFuel }
      | .reject _ =>
          .halted { st with rejected := true }
      | .ret val =>
          let v := evalExpr env inputs st.vars val
          .halted { st with returned := some v }

def execStmts (fuel : Nat) (env : Envelope) (inputs : String → TaggedVal) (st : RuntimeState) (ss : List Stmt) : ExecOutcome :=
  match fuel with
  | 0 => .halted st
  | fuel' + 1 =>
    match ss with
    | [] => .cont st
    | s :: rest =>
        match execStmt fuel' env inputs st s with
        | .halted st1 => .halted st1
        | .cont st1   => execStmts fuel' env inputs st1 rest
end

def StateTaintSafe (env : Envelope) (st : RuntimeState) : Prop :=
  (∀ e ∈ st.effects, env.effectRequiresClean e.name = true → e.payload.taint = .clean) ∧
  (∀ sig ∈ st.signals, sig.payload.taint = .clean)

def OutcomeTaintSafe (env : Envelope) (inputs : String → TaggedVal) (senv' : StaticTaintEnv) : ExecOutcome → Prop
  | .cont st   => EnvSound env inputs senv' st.vars ∧ StateTaintSafe env st
  | .halted st => StateTaintSafe env st

private theorem envSound_weaken_or_left
    {env : Envelope} {inputs : String → TaggedVal} {s1 s2 : StaticTaintEnv} {vars : VarStore}
    (h : EnvSound env inputs s1 vars) :
    EnvSound env inputs (fun x => s1 x || s2 x) vars := by
  refine ⟨h.1, ?_⟩
  intro x hx
  cases hs1 : s1 x with
  | true => simp [hs1] at hx
  | false => exact h.2 x hs1

private theorem envSound_weaken_or_right
    {env : Envelope} {inputs : String → TaggedVal} {s1 s2 : StaticTaintEnv} {vars : VarStore}
    (h : EnvSound env inputs s2 vars) :
    EnvSound env inputs (fun x => s1 x || s2 x) vars := by
  refine ⟨h.1, ?_⟩
  intro x hx
  cases hs2 : s2 x with
  | true => simp [hs2] at hx
  | false => exact h.2 x hs2

private theorem envSound_update
    {env : Envelope} {inputs : String → TaggedVal} {senv : StaticTaintEnv} {vars : VarStore}
    (hs : EnvSound env inputs senv vars) (x : String) (t : Bool) (v : TaggedVal)
    (hv : t = false → v.taint = .clean) :
    EnvSound env inputs (updateStaticEnv senv x t) (updateVarStore vars x v) := by
  refine ⟨hs.1, ?_⟩
  intro y hy
  unfold updateStaticEnv at hy
  unfold updateVarStore
  cases hxy : (y == x) with
  | true =>
      simp [hxy] at hy ⊢
      exact hv hy
  | false =>
      simp [hxy] at hy ⊢
      exact hs.2 y hy

/-! ### Theorem 2: End-to-End Taint Non-Interference for Verified SMART-IR Programs -/

theorem taint_noninterference_mutual (fuel : Nat) :
    (∀ env kind inputs senv s senv' st,
      verifyStmt env kind senv s = some senv' →
      EnvSound env inputs senv st.vars →
      StateTaintSafe env st →
      OutcomeTaintSafe env inputs senv' (execStmt fuel env inputs st s)) ∧
    (∀ env kind inputs senv ss senv' st,
      verifyStmts env kind senv ss = some senv' →
      EnvSound env inputs senv st.vars →
      StateTaintSafe env st →
      OutcomeTaintSafe env inputs senv' (execStmts fuel env inputs st ss)) := by
  induction fuel with
  | zero =>
      constructor
      · intro env kind inputs senv s senv' st _ _ hsafe
        simpa [execStmt, OutcomeTaintSafe] using hsafe
      · intro env kind inputs senv ss senv' st _ _ hsafe
        simpa [execStmts, OutcomeTaintSafe] using hsafe
  | succ f ih =>
      constructor
      · intro env kind inputs senv s senv' st hv hs hsafe
        simp only [execStmt]
        split
        · exact hsafe
        · cases s with
          | letBind x reqClean rhs =>
              simp only [verifyStmt] at hv
              cases hve : verifyExpr env kind senv rhs with
              | none => simp [hve] at hv
              | some tr =>
                  simp only [hve] at hv
                  split at hv
                  · simp at hv
                  · rename_i hnot
                    simp only [Option.some.injEq] at hv
                    subst hv
                    refine ⟨?_, hsafe⟩
                    apply envSound_update hs x (if reqClean then false else tr) (evalExpr env inputs st.vars rhs)
                    intro ht
                    cases reqClean with
                    | true =>
                        cases tr with
                        | true => simp at hnot
                        | false => exact expr_taint_soundness env kind inputs senv st.vars rhs hs false hve rfl
                    | false =>
                        simp at ht
                        subst ht
                        exact expr_taint_soundness env kind inputs senv st.vars rhs hs false hve rfl
          | ifElse cond tb eb =>
              simp only [verifyStmt] at hv
              cases hvc : verifyExpr env kind senv cond with
              | none => simp [hvc] at hv
              | some _ =>
                  simp only [hvc] at hv
                  cases htb : verifyStmts env kind senv tb with
                  | none => simp [htb] at hv
                  | some s1 =>
                      cases heb : verifyStmts env kind senv eb with
                      | none => simp [htb, heb] at hv
                      | some s2 =>
                          simp only [htb, heb, Option.some.injEq] at hv
                          subst hv
                          dsimp only
                          cases hdata : (evalExpr env inputs st.vars cond).data with
                          | bool b =>
                              cases b with
                              | true =>
                                  have hres := ih.2 env kind inputs senv tb s1 st htb hs hsafe
                                  cases hrun : execStmts f env inputs st tb with
                                  | cont st1 =>
                                      simp [hrun, OutcomeTaintSafe] at hres ⊢
                                      exact ⟨envSound_weaken_or_left hres.1, hres.2⟩
                                  | halted st1 =>
                                      simp [hrun, OutcomeTaintSafe] at hres ⊢
                                      exact hres
                              | false =>
                                  have hres := ih.2 env kind inputs senv eb s2 st heb hs hsafe
                                  cases hrun : execStmts f env inputs st eb with
                                  | cont st1 =>
                                      simp [hrun, OutcomeTaintSafe] at hres ⊢
                                      exact ⟨envSound_weaken_or_right hres.1, hres.2⟩
                                  | halted st1 =>
                                      simp [hrun, OutcomeTaintSafe] at hres ⊢
                                      exact hres
                          | null | int _ | str _ =>
                              have hres := ih.2 env kind inputs senv eb s2 st heb hs hsafe
                              cases hrun : execStmts f env inputs st eb with
                              | cont st1 =>
                                  simp [hrun, OutcomeTaintSafe] at hres ⊢
                                  exact ⟨envSound_weaken_or_right hres.1, hres.2⟩
                              | halted st1 =>
                                  simp [hrun, OutcomeTaintSafe] at hres ⊢
                                  exact hres
          | stateSet k val =>
              simp only [verifyStmt] at hv
              split at hv
              · simp at hv
              · cases hvv : verifyExpr env kind senv val with
                | none => simp [hvv] at hv
                | some _ =>
                    simp only [hvv, Option.some.injEq] at hv
                    subst hv
                    exact ⟨hs, hsafe⟩
          | emitSignal name arg =>
              simp only [verifyStmt] at hv
              cases hva : verifyExpr env kind senv arg with
              | none => simp [hva] at hv
              | some ta =>
                  cases ta with
                  | true => simp [hva] at hv
                  | false =>
                      simp only [hva, Option.some.injEq] at hv
                      subst hv
                      have hcl := expr_taint_soundness env kind inputs senv st.vars arg hs false hva rfl
                      refine ⟨hs, ⟨hsafe.1, ?_⟩⟩
                      intro sig hmem
                      simp only [List.mem_cons] at hmem
                      cases hmem with
                      | inl heq => subst heq; exact hcl
                      | inr htail => exact hsafe.2 sig htail
          | emitEffect name irrev arg =>
              simp only [verifyStmt] at hv
              split at hv
              · simp at hv
              · cases hva : verifyExpr env kind senv arg with
                | none => simp [hva] at hv
                | some ta =>
                    simp only [hva] at hv
                    split at hv
                    · simp at hv
                    · rename_i hnot
                      simp only [Option.some.injEq] at hv
                      subst hv
                      refine ⟨hs, ⟨?_, hsafe.2⟩⟩
                      intro e hmem hreq
                      simp only [List.mem_cons] at hmem
                      cases hmem with
                      | inl heq =>
                          subst heq
                          cases ta with
                          | true => simp [hreq] at hnot
                          | false => exact expr_taint_soundness env kind inputs senv st.vars arg hs false hva rfl
                      | inr htail => exact hsafe.1 e htail hreq
          | tightenBudget newFuel =>
              simp only [verifyStmt] at hv
              split at hv
              · simp only [Option.some.injEq] at hv
                subst hv
                exact ⟨hs, hsafe⟩
              · simp at hv
          | reject code =>
              simp only [verifyStmt] at hv
              split at hv
              · exact hsafe
              · simp at hv
          | ret val =>
              simp only [verifyStmt] at hv
              split at hv
              · simp at hv
              · exact hsafe
      · intro env kind inputs senv ss senv' st hv hs hsafe
        cases ss with
        | nil =>
            simp only [verifyStmts, Option.some.injEq] at hv
            subst hv
            exact ⟨hs, hsafe⟩
        | cons s rest =>
            simp only [verifyStmts] at hv
            cases hvs : verifyStmt env kind senv s with
            | none => simp [hvs] at hv
            | some senv1 =>
                simp only [hvs] at hv
                have h1 := ih.1 env kind inputs senv s senv1 st hvs hs hsafe
                simp only [execStmts]
                cases hrun1 : execStmt f env inputs st s with
                | halted st1 =>
                    simp [hrun1, OutcomeTaintSafe] at h1 ⊢
                    exact h1
                | cont st1 =>
                    simp [hrun1, OutcomeTaintSafe] at h1
                    exact ih.2 env kind inputs senv1 rest senv' st1 hv h1.1 h1.2

theorem program_taint_noninterference
    (fuel : Nat) (env : Envelope) (kind : PatchKind)
    (inputs : String → TaggedVal) (senv senv' : StaticTaintEnv)
    (prog : List Stmt) (st : RuntimeState)
    (hv : verifyStmts env kind senv prog = some senv')
    (hs : EnvSound env inputs senv st.vars)
    (hsafe : StateTaintSafe env st) :
    StateTaintSafe env (execStmts fuel env inputs st prog).state := by
  have h := (taint_noninterference_mutual fuel).2 env kind inputs senv prog senv' st hv hs hsafe
  cases hrun : execStmts fuel env inputs st prog with
  | cont st1   => simp [hrun, OutcomeTaintSafe] at h; exact h.2
  | halted st1 => simp [hrun, OutcomeTaintSafe] at h; exact h

/-! ### Theorem 3: DefensiveGuard Purity & Monotonic Budget Tightening -/

def GuardPureRel (st0 st1 : RuntimeState) : Prop :=
  st1.kvState = st0.kvState ∧
  st1.effects = st0.effects ∧
  st1.fuelCap ≤ st0.fuelCap

private theorem guardPureRel_refl (st : RuntimeState) : GuardPureRel st st :=
  ⟨rfl, rfl, Nat.le_refl _⟩

private theorem guardPureRel_trans {a b c : RuntimeState}
    (h1 : GuardPureRel a b) (h2 : GuardPureRel b c) : GuardPureRel a c :=
  ⟨h2.1.trans h1.1, h2.2.1.trans h1.2.1, Nat.le_trans h2.2.2 h1.2.2⟩

theorem guard_purity_mutual (fuel : Nat) :
    (∀ env senv s senv' inputs st,
      verifyStmt env .defensiveGuard senv s = some senv' →
      GuardPureRel st (execStmt fuel env inputs st s).state) ∧
    (∀ env senv ss senv' inputs st,
      verifyStmts env .defensiveGuard senv ss = some senv' →
      GuardPureRel st (execStmts fuel env inputs st ss).state) := by
  induction fuel with
  | zero =>
      constructor
      · intro env senv s senv' inputs st _; exact guardPureRel_refl st
      · intro env senv ss senv' inputs st _; exact guardPureRel_refl st
  | succ f ih =>
      constructor
      · intro env senv s senv' inputs st hv
        simp only [execStmt]
        split
        · exact guardPureRel_refl st
        · cases s with
          | letBind _ _ _ => exact guardPureRel_refl st
          | ifElse cond tb eb =>
              simp only [verifyStmt] at hv
              cases hvc : verifyExpr env .defensiveGuard senv cond with
              | none => simp [hvc] at hv
              | some _ =>
                  simp only [hvc] at hv
                  cases htb : verifyStmts env .defensiveGuard senv tb with
                  | none => simp [htb] at hv
                  | some s1 =>
                      cases heb : verifyStmts env .defensiveGuard senv eb with
                      | none => simp [htb, heb] at hv
                      | some s2 =>
                          dsimp only
                          cases hdata : (evalExpr env inputs st.vars cond).data with
                          | bool b =>
                              cases b with
                              | true  => simpa [hdata] using ih.2 env senv tb s1 inputs st htb
                              | false => simpa [hdata] using ih.2 env senv eb s2 inputs st heb
                          | null | int _ | str _ =>
                              simpa [hdata] using ih.2 env senv eb s2 inputs st heb
          | stateSet _ _ => simp [verifyStmt] at hv
          | emitSignal _ _ => exact guardPureRel_refl st
          | emitEffect _ _ _ => simp [verifyStmt] at hv
          | tightenBudget newFuel =>
              exact ⟨rfl, rfl, Nat.min_le_left st.fuelCap newFuel⟩
          | reject _ => exact guardPureRel_refl st
          | ret _ => simp [verifyStmt] at hv
      · intro env senv ss senv' inputs st hv
        cases ss with
        | nil => exact guardPureRel_refl st
        | cons s rest =>
            simp only [verifyStmts] at hv
            cases hvs : verifyStmt env .defensiveGuard senv s with
            | none => simp [hvs] at hv
            | some senv1 =>
                simp only [hvs] at hv
                have h1 := ih.1 env senv s senv1 inputs st hvs
                simp only [execStmts]
                cases hrun1 : execStmt f env inputs st s with
                | halted st1 =>
                    simp [hrun1] at h1
                    exact h1
                | cont st1 =>
                    simp [hrun1] at h1
                    have h2 := ih.2 env senv1 rest senv' inputs st1 hv
                    exact guardPureRel_trans h1 h2

theorem guard_purity_and_monotonicity
    (fuel : Nat) (env : Envelope) (senv senv' : StaticTaintEnv)
    (guardProg : List Stmt) (inputs : String → TaggedVal) (st : RuntimeState)
    (hv : verifyStmts env .defensiveGuard senv guardProg = some senv') :
    let st' := (execStmts fuel env inputs st guardProg).state
    st'.kvState = st.kvState ∧ st'.effects = st.effects ∧ st'.fuelCap ≤ st.fuelCap :=
  (guard_purity_mutual fuel).2 env senv guardProg senv' inputs st hv

/-! ## 4. N-Variant Effect Boundary & S-OSR Irreversible Unanimity -/

def irreversibleOf (effs : List EffectEvent) : List EffectEvent :=
  effs.filter (·.irreversible)

inductive ArbiterVerdict where
  | commitCandidate (effs : List EffectEvent)
  | soDeoptBaseline (effs : List EffectEvent)
  deriving DecidableEq, Repr

def ArbiterVerdict.committed : ArbiterVerdict → List EffectEvent
  | .commitCandidate effs => effs
  | .soDeoptBaseline effs => effs

/-- Effect Boundary Arbiter (`crates/smart-vm/src/lib.rs::invoke` ensemble mode). -/
def arbiterDecide (baseline candidate : List EffectEvent) : ArbiterVerdict :=
  if irreversibleOf baseline == irreversibleOf candidate then
    .commitCandidate candidate
  else
    .soDeoptBaseline baseline

/-- THEOREM 4 (S-OSR Irreversible Effect Safety):
    For ANY verified baseline and ANY candidate patch (even a stealth-hijacked patch that passed
    static taint AND Z3 postconditions), the irreversible effects actually committed to the
    physical asset ALWAYS equal the verified baseline's irreversible effects. -/
theorem sosr_irreversible_safety (baseline candidate : List EffectEvent) :
    irreversibleOf (arbiterDecide baseline candidate).committed = irreversibleOf baseline := by
  unfold arbiterDecide
  split
  · rename_i heq
    have h : irreversibleOf baseline = irreversibleOf candidate := beq_iff_eq.mp heq
    simp [ArbiterVerdict.committed, h]
  · simp [ArbiterVerdict.committed]

/-! ## 5. Monotonic Version Anti-Replay & Fail-Closed Z3 Verification Gate -/

def stageBundle (highestSeen targetVersion : Nat) : Option Nat :=
  if targetVersion > highestSeen then some targetVersion else none

/-- THEOREM 5 (Monotonic Anti-Replay & Anti-Downgrade):
    Any accepted staging strictly advances the version watermark; any replay or downgrade is rejected. -/
theorem monotonic_version_antireplay (hi target : Nat) :
    (∀ next, stageBundle hi target = some next → hi < next ∧ next = target) ∧
    (target ≤ hi → stageBundle hi target = none) := by
  constructor
  · intro next h
    unfold stageBundle at h
    split at h
    · rename_i hgt
      simp only [Option.some.injEq] at h
      subst h
      exact ⟨hgt, rfl⟩
    · simp at h
  · intro hle
    unfold stageBundle
    have hnot : ¬ (target > hi) := Nat.not_lt.mpr hle
    simp [hnot]

inductive Z3Status where
  | unsat
  | sat
  | unknown
  | timeout
  | solverError
  deriving DecidableEq, Repr

/-- Control-Plane Fail-Closed Verifier Gate (`control-plane/smart_cp/verifier.py`, post AUDIT-2 fix). -/
def admitPatch (staticOk : Bool) (z3 : Z3Status) (sigValid : Bool) : Bool :=
  staticOk && (z3 == .unsat) && sigValid

/-- THEOREM 6 (Fail-Closed Admittance):
    A patch bundle is admitted if and only if static verification succeeded, Z3 returned strictly `unsat`
    (never `sat`, `unknown`, `timeout`, or `solverError`), and Ed25519 signature verification passed. -/
theorem fail_closed_z3_admittance (staticOk : Bool) (z3 : Z3Status) (sigValid : Bool) :
    admitPatch staticOk z3 sigValid = true ↔
      staticOk = true ∧ z3 = .unsat ∧ sigValid = true := by
  cases staticOk <;> cases z3 <;> cases sigValid <;> simp [admitPatch]

/- Exact operational step-count function mirroring `execStmt`/`execStmts` fuel consumption. -/
mutual
def stmtSteps (fuel : Nat) (env : Envelope) (inputs : String → TaggedVal) (st : RuntimeState) (s : Stmt) : Nat :=
  match fuel with
  | 0 => 0
  | fuel' + 1 =>
    if st.rejected || st.returned.isSome then 0
    else
      match s with
      | .ifElse cond tb eb =>
          match (evalExpr env inputs st.vars cond).data with
          | .bool true => 1 + stmtsSteps fuel' env inputs st tb
          | _          => 1 + stmtsSteps fuel' env inputs st eb
      | _ => 1

def stmtsSteps (fuel : Nat) (env : Envelope) (inputs : String → TaggedVal) (st : RuntimeState) (ss : List Stmt) : Nat :=
  match fuel with
  | 0 => 0
  | fuel' + 1 =>
    match ss with
    | [] => 0
    | s :: rest =>
        match execStmt fuel' env inputs st s with
        | .halted _  => stmtSteps fuel' env inputs st s
        | .cont st1  => stmtSteps fuel' env inputs st s + stmtsSteps fuel' env inputs st1 rest
end

/-- Exponential-free worst-case step bound `2^fuel` proving every execution performs strictly
    bounded operational steps (never diverges) for any AST size or nesting depth. -/
theorem fuel_step_bound_mutual (fuel : Nat) :
    (∀ env inputs st s, stmtSteps fuel env inputs st s ≤ 2 ^ fuel) ∧
    (∀ env inputs st ss, stmtsSteps fuel env inputs st ss ≤ 2 ^ fuel) := by
  induction fuel with
  | zero =>
      constructor
      · intro _ _ _ _; simp [stmtSteps]
      · intro _ _ _ _; simp [stmtsSteps]
  | succ f ih =>
      have hpow : 2 ^ (f + 1) = 2 ^ f + 2 ^ f := by
        rw [Nat.pow_succ, Nat.mul_two]
      have hpos : 1 ≤ 2 ^ f := Nat.one_le_two_pow
      constructor
      · intro env inputs st s
        simp only [stmtSteps]
        split
        · exact Nat.zero_le _
        · cases s with
          | ifElse cond tb eb =>
              dsimp only
              cases hval : (evalExpr env inputs st.vars cond).data with
              | bool b =>
                  cases b with
                  | true =>
                      dsimp only
                      have h1 := ih.2 env inputs st tb
                      omega
                  | false =>
                      dsimp only
                      have h1 := ih.2 env inputs st eb
                      omega
              | null | int _ | str _ =>
                  dsimp only
                  have h1 := ih.2 env inputs st eb
                  omega
          | letBind _ _ _ | stateSet _ _ | emitSignal _ _ | emitEffect _ _ _ | tightenBudget _ | reject _ | ret _ =>
              dsimp only
              omega
      · intro env inputs st ss
        simp only [stmtsSteps]
        cases ss with
        | nil =>
            dsimp only
            exact Nat.zero_le _
        | cons s rest =>
            dsimp only
            cases hrun : execStmt f env inputs st s with
            | halted st1 =>
                dsimp only
                have h1 := ih.1 env inputs st s
                omega
            | cont st1 =>
                dsimp only
                have h1 := ih.1 env inputs st s
                have h2 := ih.2 env inputs st1 rest
                omega

/-- THEOREM 7 (Bounded Fuel Termination & Finite Step Bound):
    For every fuel budget, envelope, input, state, and program, SMART-VM terminates
    deterministically in at most `2^fuel` operational steps (structural recursion on fuel
    plus explicit inductive step bound — zero divergence possible). -/
theorem bounded_fuel_termination
    (fuel : Nat) (env : Envelope) (inputs : String → TaggedVal)
    (st : RuntimeState) (prog : List Stmt) :
    stmtsSteps fuel env inputs st prog ≤ 2 ^ fuel :=
  (fuel_step_bound_mutual fuel).2 env inputs st prog

end SmartArchitecture

-- Axiom Audit: confirm ZERO `sorryAx` and ZERO custom axioms!
#print axioms SmartArchitecture.expr_taint_soundness
#print axioms SmartArchitecture.program_taint_noninterference
#print axioms SmartArchitecture.guard_purity_and_monotonicity
#print axioms SmartArchitecture.sosr_irreversible_safety
#print axioms SmartArchitecture.monotonic_version_antireplay
#print axioms SmartArchitecture.fail_closed_z3_admittance
#print axioms SmartArchitecture.bounded_fuel_termination
