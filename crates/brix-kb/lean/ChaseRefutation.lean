import Lean.Data.Json.Parser
import Lean.Data.Json.FromToJson

/-! A refutation checker for the original-goal key-FD fragment.
    A source rule contributes one joint head. Its key is either rigid or an
    existential witness. A unit key EGD can fix that witness. The checker
    proves two different strings at one mandatory target coordinate. -/

namespace Brix.Chase

open Lean

structure Cell where
  field : String
  value : String

structure Row where
  relation : String
  key : String
  fields : List Cell

structure Projection where
  kind : String
  argument : String

def Projection.eval (p : Projection) (row : Row) : Option String :=
  match p.kind with
  | "literal" => some p.argument
  | "key" => some row.key
  | "field" => (row.fields.find? (fun cell => cell.field == p.argument)).map Cell.value
  | _ => none

structure HeadField where
  field : String
  projection : Projection

structure SourceRule where
  id : String
  source_relation : String
  target_relation : String
  key : Option Projection
  fields : List HeadField

structure SourcePremise where
  rule : SourceRule
  source : Row

structure KeyEgd where
  relation : String
  key : String

structure Clash where
  relation : String
  key : String
  field : String
  a : String
  b : String

structure Problem where
  left : SourcePremise
  right : SourcePremise
  key_egds : List KeyEgd
  clash : Clash

/-- Logical keys are separate from physical names. A null has one witness
    for its whole source head. Its identity belongs to the source occurrence
    carrying it, so calling this constructor never assigns a physical key. -/
inductive HeadKey where
  | rigid (text : String)
  | null (rule source_relation source_key : String)

def SourcePremise.headKey (p : SourcePremise) : Option HeadKey :=
  match p.rule.key with
  | some projection => (projection.eval p.source).map HeadKey.rigid
  | none => some (.null p.rule.id p.source.relation p.source.key)

def HeadKey.denotes (key : HeadKey) (text : String) : Prop :=
  match key with
  | .rigid fixed => text = fixed
  | .null _ _ _ => True

def Row.has (row : Row) (name value : String) : Prop :=
  ∃ cell ∈ row.fields, cell.field = name ∧ cell.value = value

/-- The semantics of one admitted source rule and pinned source row. There
    is one target row that witnesses the joint obligation at a single key. -/
def SourcePremise.Holds (p : SourcePremise) (target : List Row) : Prop :=
  p.source.relation = p.rule.source_relation →
    ∃ row ∈ target, row.relation = p.rule.target_relation ∧
      (∀ projection ∈ p.rule.key, ∀ fixed,
        projection.eval p.source = some fixed → row.key = fixed) ∧
      (∀ field ∈ p.rule.fields, ∀ value,
        field.projection.eval p.source = some value → row.has field.field value)

def KeyEgd.Holds (e : KeyEgd) (target : List Row) : Prop :=
  ∀ row ∈ target, row.relation = e.relation → row.key = e.key

/-- The catalogue key and fixed string interpretation imply this law for a
    legal keyed target. We state it over rows to allow labelled occurrences
    to have their own carriers before normalization. -/
def Functional (target : List Row) : Prop :=
  ∀ r ∈ target, ∀ s ∈ target, r.relation = s.relation → r.key = s.key →
    ∀ column a b, r.has column a → s.has column b → a = b

/-- The two uniqueness properties of the concrete keyed row map, viewed
    as a list of its entries. -/
def UniqueRows (target : List Row) : Prop :=
  ∀ r ∈ target, ∀ s ∈ target, r.relation = s.relation → r.key = s.key → r = s

def UniqueFields (target : List Row) : Prop :=
  ∀ row ∈ target, ∀ a ∈ row.fields, ∀ b ∈ row.fields, a.field = b.field → a = b

theorem concreteRowsFunctional {target : List Row}
    (keys : UniqueRows target) (fields : UniqueFields target) : Functional target := by
  intro r hr s hs rel key column a b rHas sHas
  have same := keys r hr s hs rel key
  subst s
  obtain ⟨av, am, ac, va⟩ := rHas
  obtain ⟨bv, bm, bc, vb⟩ := sHas
  have both := fields r hr av am bv bm (ac.trans bc.symm)
  exact va.symm.trans ((congrArg Cell.value both).trans vb)

/-- Legal targets of the original pinned problem include this subset of the
    declared rules. Other frame and goal obligations may constrain them further. -/
def LegalTarget (p : Problem) (target : List Row) : Prop :=
  p.left.Holds target ∧ p.right.Holds target ∧
    (∀ e ∈ p.key_egds, e.Holds target) ∧ Functional target

/-- Project the source rule to the claimed field, retaining its logical key. -/
def SourcePremise.project (p : SourcePremise) (name : String) :
    Option (HeadKey × String) := do
  if p.source.relation != p.rule.source_relation then none else
    let field ← p.rule.fields.find? (fun field => field.field == name)
    let value ← field.projection.eval p.source
    let key ← p.headKey
    pure (key, value)

theorem modelAdequacy {p : SourcePremise} {target : List Row} {name value : String}
    {key : HeadKey} (model : p.Holds target) (projected : p.project name = some (key, value)) :
    ∃ row ∈ target, row.relation = p.rule.target_relation ∧
      key.denotes row.key ∧ row.has name value := by
  unfold SourcePremise.project at projected
  split at projected
  · simp at projected
  · rename_i sameRelation
    have relation : p.source.relation = p.rule.source_relation := by simpa using sameRelation
    cases fields : p.rule.fields.find? (fun field => field.field == name) with
    | none => simp [fields] at projected
    | some field =>
      cases evaluated : field.projection.eval p.source with
      | none => simp [fields, evaluated] at projected
      | some found =>
        have member := List.mem_of_find?_eq_some fields
        have fieldName : field.field = name := by
          simpa using (List.find?_some fields)
        obtain ⟨row, inTarget, rel, rowKey, rowFields⟩ := model relation
        cases sourceKey : p.rule.key with
        | none =>
          simp [fields, evaluated, SourcePremise.headKey, sourceKey] at projected
          obtain ⟨rfl, rfl⟩ := projected
          exact ⟨row, inTarget, rel, trivial, fieldName ▸ rowFields field member found evaluated⟩
        | some projection =>
          cases evaluatedKey : projection.eval p.source with
          | none => simp [fields, evaluated, SourcePremise.headKey, sourceKey, evaluatedKey] at projected
          | some fixed =>
            simp [fields, evaluated, SourcePremise.headKey, sourceKey, evaluatedKey] at projected
            obtain ⟨rfl, rfl⟩ := projected
            exact ⟨row, inTarget, rel, rowKey projection (by simp [sourceKey]) fixed evaluatedKey,
              fieldName ▸ rowFields field member found evaluated⟩

/-- A symbolic key projects to a rigid key only through its source term or
    through an applicable, independently supplied, unit key EGD. -/
def forcesKey (rules : List KeyEgd) (relation fixed : String) (key : HeadKey) : Bool :=
  match key with
  | .rigid text => text == fixed
  | .null _ _ _ => rules.any (fun e => e.relation == relation && e.key == fixed)

theorem forcedKey {target : List Row} {rules : List KeyEgd} {row : Row}
    {relation fixed : String} {key : HeadKey}
    (model : ∀ e ∈ rules, e.Holds target) (inTarget : row ∈ target)
    (rel : row.relation = relation) (denotes : key.denotes row.key)
    (forced : forcesKey rules relation fixed key = true) : row.key = fixed := by
  cases key with
  | rigid text =>
    have h : text = fixed := by simpa [forcesKey] using forced
    exact denotes.trans h
  | null rule relation key =>
    simp [forcesKey, List.any_eq_true] at forced
    obtain ⟨egd, member, erel, ekey⟩ := forced
    exact (model egd member row inTarget (rel.trans erel.symm)).trans ekey

def check (p : Problem) : Bool :=
  let c := p.clash
  match p.left.project c.field, p.right.project c.field with
  | some (leftKey, left), some (rightKey, right) =>
    p.left.rule.target_relation == c.relation &&
    p.right.rule.target_relation == c.relation &&
    forcesKey p.key_egds c.relation c.key leftKey &&
    forcesKey p.key_egds c.relation c.key rightKey &&
    c.a != c.b &&
    ((left == c.a && right == c.b) || (left == c.b && right == c.a))
  | _, _ => false

theorem checkSound {p : Problem} (accepted : check p = true) :
    ¬ ∃ target, LegalTarget p target := by
  rintro ⟨target, leftModel, rightModel, egds, fd⟩
  unfold check at accepted
  cases left : p.left.project p.clash.field with
  | none => simp [left] at accepted
  | some l =>
    obtain ⟨lk, lv⟩ := l
    cases right : p.right.project p.clash.field with
    | none => simp [left, right] at accepted
    | some r =>
      obtain ⟨rk, rv⟩ := r
      simp only [left, right, Bool.and_eq_true, beq_iff_eq, bne_iff_ne, Bool.or_eq_true] at accepted
      obtain ⟨⟨⟨⟨⟨lr, rr⟩, lf⟩, rf⟩, distinct⟩, pair⟩ := accepted
      obtain ⟨rowL, memL, relL, keyL, factL⟩ := modelAdequacy leftModel left
      obtain ⟨rowR, memR, relR, keyR, factR⟩ := modelAdequacy rightModel right
      have lrel := relL.trans lr
      have rrel := relR.trans rr
      have lkey := forcedKey egds memL lrel keyL lf
      have rkey := forcedKey egds memR rrel keyR rf
      have same := fd rowL memL rowR memR (lrel.trans rrel.symm)
        (lkey.trans rkey.symm) p.clash.field lv rv factL factR
      rcases pair with ⟨a, b⟩ | ⟨b, a⟩
      · exact distinct (a.symm.trans (same.trans b))
      · exact distinct (a.symm.trans (same.symm.trans b))

/-- The expected scope before selecting premises from the pinned input. -/
structure DeclaredInputs where
  rules : List SourceRule
  pinned_source : List Row
  key_egds : List KeyEgd

def DeclaredInputs.Holds (inputs : DeclaredInputs) (target : List Row) : Prop :=
  (∀ rule ∈ inputs.rules, ∀ source ∈ inputs.pinned_source,
    (SourcePremise.mk rule source).Holds target) ∧
  (∀ egd ∈ inputs.key_egds, egd.Holds target) ∧ Functional target

structure SupportedBy (p : Problem) (inputs : DeclaredInputs) : Prop where
  left_rule : p.left.rule ∈ inputs.rules
  right_rule : p.right.rule ∈ inputs.rules
  left_row : p.left.source ∈ inputs.pinned_source
  right_row : p.right.source ∈ inputs.pinned_source
  egds : ∀ egd ∈ p.key_egds, egd ∈ inputs.key_egds

/-- Selecting premises from the expected inputs preserves every legal target.
    The parser and host bridge must supply these actual memberships. -/
theorem selectedPremisesAdequate {p : Problem} {inputs : DeclaredInputs} {target : List Row}
    (support : SupportedBy p inputs) (legal : inputs.Holds target) : LegalTarget p target := by
  obtain ⟨source, egds, fd⟩ := legal
  exact ⟨source _ support.left_rule _ support.left_row,
    source _ support.right_rule _ support.right_row,
    fun egd member => egds egd (support.egds egd member), fd⟩

theorem declaredRefutationSound {p : Problem} {inputs : DeclaredInputs}
    (support : SupportedBy p inputs) (accepted : check p = true) :
    ¬ ∃ target, inputs.Holds target := by
  rintro ⟨target, legal⟩
  exact checkSound accepted ⟨target, selectedPremisesAdequate support legal⟩

#print axioms declaredRefutationSound

private def text (j : Json) (name : String) : Except String String :=
  j.getObjValAs? String name

private def array (j : Json) (name : String) (decode : Json → Except String α) :
    Except String (List α) := do
  let values ← j.getObjValAs? (List Json) name
  values.mapM decode

private def readProjection (j : Json) : Except String Projection := do
  return { kind := ← text j "kind", argument := ← text j "argument" }

private def readCell (j : Json) : Except String Cell := do
  return { field := ← text j "field", value := ← text j "value" }

private def readRow (j : Json) : Except String Row := do
  return { relation := ← text j "relation", key := ← text j "key"
           fields := ← array j "fields" readCell }

private def readHeadField (j : Json) : Except String HeadField := do
  return { field := ← text j "field", projection := ← readProjection (← j.getObjVal? "projection") }

private def readRule (j : Json) : Except String SourceRule := do
  let key ← match ← j.getObjVal? "key" with
    | .null => pure none
    | value => some <$> readProjection value
  return { id := ← text j "id", source_relation := ← text j "source_relation"
           target_relation := ← text j "target_relation", key
           fields := ← array j "fields" readHeadField }

private def readPremise (j : Json) : Except String SourcePremise := do
  return { rule := ← readRule (← j.getObjVal? "rule"), source := ← readRow (← j.getObjVal? "source") }

private def readKeyEgd (j : Json) : Except String KeyEgd := do
  return { relation := ← text j "relation", key := ← text j "key" }

def readProblem (j : Json) : Except String Problem := do
  let c ← j.getObjVal? "clash"
  return { left := ← readPremise (← j.getObjVal? "left")
           right := ← readPremise (← j.getObjVal? "right")
           key_egds := ← array j "key_egds" readKeyEgd
           clash := { relation := ← text c "relation", key := ← text c "key"
                      field := ← text c "field", a := ← text c "a", b := ← text c "b" } }

private def samplePremise (id value : String) (key : Option Projection) : SourcePremise :=
  { rule := { id, source_relation := "source", target_relation := "target", key
              fields := [{ field := "label", projection := { kind := "literal", argument := value } }] }
    source := { relation := "source", key := "printed-name", fields := [] } }

private def sample : Problem :=
  { left := samplePremise "exists" "A" none
    right := samplePremise "literal" "B" (some { kind := "key", argument := "" })
    key_egds := []
    clash := { relation := "target", key := "printed-name", field := "label", a := "A", b := "B" } }

-- A Skolem identifier has no rigid interpretation from the source spelling.
example : check sample = false := by decide
example : check { sample with key_egds := [{ relation := "target", key := "printed-name" }] } = true :=
  by decide
example : check { sample with key_egds := [{ relation := "other", key := "printed-name" }] } = false :=
  by decide

/-! The trace checker interprets each null through the joint witness of its
    pinned source occurrence. Rewriting a typed key preserves the model of
    every recorded row whenever a declared EGD forces the equality. -/
inductive KeySymbol where
  | rigid (text : String)
  | null (occurrence : Nat)
  deriving DecidableEq

structure TypedKey where
  relation : String
  symbol : KeySymbol
  deriving DecidableEq

def KeySymbol.eval (s : KeySymbol) (w : Nat → Row) : String :=
  match s with
  | .rigid value => value
  | .null occurrence => (w occurrence).key

structure TraceRow where
  key : TypedKey
  fields : List Cell

def TraceRow.Holds (r : TraceRow) (target : List Row) (w : Nat → Row) : Prop :=
  ∃ row ∈ target, row.relation = r.key.relation ∧ row.key = r.key.symbol.eval w ∧
    ∀ cell ∈ r.fields, row.has cell.field cell.value

def SourcePremise.Witness (p : SourcePremise) (target : List Row) (row : Row) : Prop :=
  row ∈ target ∧ row.relation = p.rule.target_relation ∧
  (∀ projection ∈ p.rule.key, ∀ fixed,
    projection.eval p.source = some fixed → row.key = fixed) ∧
  (∀ field ∈ p.rule.fields, ∀ value,
    field.projection.eval p.source = some value → row.has field.field value)

def SourcePremise.traceRow (p : SourcePremise) (occurrence : Nat) : Option TraceRow := do
  if p.source.relation != p.rule.source_relation then none else
    let symbol ← match p.rule.key with
      | none => some (.null occurrence)
      | some projection => (projection.eval p.source).map KeySymbol.rigid
    let fields := p.rule.fields.filterMap fun f =>
      (f.projection.eval p.source).map (Cell.mk f.field)
    pure ⟨⟨p.rule.target_relation, symbol⟩, fields⟩

private theorem traceRowModel {p : SourcePremise} {target : List Row} {w : Nat → Row}
    {i : Nat} {r : TraceRow} (hw : p.Witness target (w i))
    (built : p.traceRow i = some r) : r.Holds target w := by
  obtain ⟨mem, rel, fixed, cells⟩ := hw
  unfold SourcePremise.traceRow at built
  split at built
  · simp at built
  · have establish (s : KeySymbol) (key : (w i).key = s.eval w)
        (eq : (some (⟨⟨p.rule.target_relation, s⟩, p.rule.fields.filterMap fun f =>
          (f.projection.eval p.source).map (Cell.mk f.field)⟩ : TraceRow)) = some r) :
        r.Holds target w := by
      cases eq
      refine ⟨w i, mem, rel, key, ?_⟩
      intro cell h
      obtain ⟨f, member, evaluated⟩ := List.mem_filterMap.mp h
      cases value : f.projection.eval p.source with
      | none => simp [value] at evaluated
      | some v =>
        simp [value] at evaluated
        subst cell
        exact cells f member v value
    cases keySpec : p.rule.key with
    | none => exact establish (.null i) rfl (by simpa [keySpec] using built)
    | some projection =>
      cases evaluated : projection.eval p.source with
      | none => simp [keySpec, evaluated] at built
      | some value =>
        exact establish (.rigid value) (fixed projection (by simp [keySpec]) value evaluated)
          (by simpa [keySpec, evaluated] using built)

inductive KeyTerm where
  | literal (text : String)
  | variable (name : String)

def KeyTerm.eval (term : KeyTerm) (env : String → String) : String :=
  match term with
  | .literal value => value
  | .variable name => env name

structure KeyBinding where
  name : String
  key : TypedKey

private def typedTerm (env : List KeyBinding) (relation : String) (term : KeyTerm) : Option TypedKey := do
  match term with
  | .literal value => pure ⟨relation, .rigid value⟩
  | .variable name =>
    let binding ← env.find? fun b => b.name == name
    if binding.key.relation == relation then some binding.key else none

private def interpretEnv (env : List KeyBinding) (w : Nat → Row) (name : String) : String :=
  match env.find? (fun b => b.name == name) with
  | none => ""
  | some binding => binding.key.symbol.eval w

private theorem typedTermModel {env : List KeyBinding} {w : Nat → Row} {relation : String}
    {term : KeyTerm} {key : TypedKey} (resolved : typedTerm env relation term = some key) :
    key.relation = relation ∧ key.symbol.eval w = term.eval (interpretEnv env w) := by
  cases term with
  | literal value =>
    simp [typedTerm] at resolved
    subst key
    exact ⟨rfl, rfl⟩
  | «variable» name =>
    cases found : env.find? (fun b => b.name == name) with
    | none => simp [typedTerm, found] at resolved
    | some binding =>
      simp [typedTerm, found] at resolved
      obtain ⟨relation, rfl⟩ := resolved
      exact ⟨relation, by simp [KeyTerm.eval, interpretEnv, found]⟩

structure TraceAtom where
  relation : String
  key : KeyTerm
  fields : List Cell

structure TraceEgd where
  relation : String
  body : List TraceAtom
  a : KeyTerm
  b : KeyTerm

def TraceEgd.Holds (rule : TraceEgd) (target : List Row) : Prop :=
  ∀ env : String → String,
    (∀ atom ∈ rule.body, ∃ row ∈ target, row.relation = atom.relation ∧
      row.key = atom.key.eval env ∧ ∀ cell ∈ atom.fields, row.has cell.field cell.value) →
    rule.a.eval env = rule.b.eval env

private def hasCell (row : TraceRow) (cell : Cell) : Bool :=
  row.fields.any fun c => c.field == cell.field && c.value == cell.value

private theorem hasCellModel {r : TraceRow} {row : Row} {c : Cell}
    (facts : ∀ cell ∈ r.fields, row.has cell.field cell.value) (found : hasCell r c = true) :
    row.has c.field c.value := by
  obtain ⟨cell, mem, field, value⟩ := by simpa [hasCell, List.any_eq_true] using found
  simpa [field, value] using facts cell mem

private def matchesAtom (rows : List TraceRow) (env : List KeyBinding) (atom : TraceAtom) : Bool :=
  match typedTerm env atom.relation atom.key with
  | none => false
  | some key =>
    let atKey := rows.filter fun row => decide (row.key = key)
    !atKey.isEmpty && atom.fields.all (fun cell => atKey.any (hasCell · cell))

private theorem matchesAtomModel {rows : List TraceRow} {env : List KeyBinding}
    {atom : TraceAtom} {target : List Row} {w : Nat → Row}
    (unique : UniqueRows target) (model : ∀ r ∈ rows, r.Holds target w)
    (matched : matchesAtom rows env atom = true) :
    ∃ row ∈ target, row.relation = atom.relation ∧ row.key = atom.key.eval (interpretEnv env w) ∧
      ∀ cell ∈ atom.fields, row.has cell.field cell.value := by
  cases resolved : typedTerm env atom.relation atom.key with
  | none => simp [matchesAtom, resolved] at matched
  | some key =>
    simp [matchesAtom, resolved, List.any_eq_true, List.all_eq_true] at matched
    obtain ⟨r, mem, rfl⟩ := matched.1
    obtain ⟨row, tmem, rel, rowKey, _⟩ := model r mem
    obtain ⟨rel', key'⟩ := typedTermModel (w := w) resolved
    refine ⟨row, tmem, rel.trans rel', rowKey.trans key', ?_⟩
    intro cell member
    obtain ⟨support, supportMem, supportKey, guard⟩ := matched.2 cell member
    obtain ⟨other, omem, orel, okey, facts⟩ := model support supportMem
    rw [supportKey] at orel okey
    have same := unique other omem row tmem (orel.trans rel.symm) (okey.trans rowKey.symm)
    exact same ▸ hasCellModel facts guard

structure TraceStep where
  constraint : Nat
  env : List KeyBinding
  keep : TypedKey
  victim : TypedKey

private def substituteKey (victim keep : TypedKey) (row : TraceRow) : TraceRow :=
  if row.key = victim then { row with key := keep } else row

private def traceStep (egds : List TraceEgd) (rows : List TraceRow) (step : TraceStep) :
    Option (List TraceRow) := do
  let rule ← egds[step.constraint]?
  let a ← typedTerm step.env rule.relation rule.a
  let b ← typedTerm step.env rule.relation rule.b
  if !rule.body.all (matchesAtom rows step.env) then none else
    if (a = step.keep ∧ b = step.victim) ∨ (a = step.victim ∧ b = step.keep) then
      some (rows.map (substituteKey step.victim step.keep))
    else none

private theorem traceStepSound {egds : List TraceEgd} {rows next : List TraceRow}
    {step : TraceStep} {target : List Row} {w : Nat → Row}
    (unique : UniqueRows target) (rules : ∀ rule ∈ egds, rule.Holds target)
    (model : ∀ r ∈ rows, r.Holds target w)
    (accepted : traceStep egds rows step = some next) : ∀ r ∈ next, r.Holds target w := by
  cases erule : egds[step.constraint]? with
  | none => simp [traceStep, erule] at accepted
  | some rule =>
    cases ea : typedTerm step.env rule.relation rule.a with
    | none => simp [traceStep, erule, ea] at accepted
    | some a =>
      cases eb : typedTerm step.env rule.relation rule.b with
      | none => simp [traceStep, erule, ea, eb] at accepted
      | some b =>
        simp [traceStep, erule, ea, eb, List.all_eq_true] at accepted
        obtain ⟨guards, oriented, rfl⟩ := accepted
        obtain ⟨arel, aval⟩ := typedTermModel (w := w) ea
        obtain ⟨brel, bval⟩ := typedTermModel (w := w) eb
        have forced := rules rule (List.mem_of_getElem? erule) (interpretEnv step.env w)
          (fun atom member => matchesAtomModel unique model (guards atom member))
        have same : a.relation = b.relation ∧ a.symbol.eval w = b.symbol.eval w :=
          ⟨arel.trans brel.symm, aval.trans (forced.trans bval.symm)⟩
        have keys : step.victim.relation = step.keep.relation ∧
            step.victim.symbol.eval w = step.keep.symbol.eval w := by
          rcases oriented with ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩
          · exact ⟨same.1.symm, same.2.symm⟩
          · exact same
        intro r mem
        obtain ⟨before, member, rfl⟩ := List.mem_map.mp mem
        unfold substituteKey
        split
        · rename_i changed
          obtain ⟨row, tmem, rel, key, cells⟩ := model before member
          exact ⟨row, tmem, rel.trans ((congrArg TypedKey.relation changed).trans keys.1),
            key.trans ((congrArg (fun k : TypedKey => k.symbol.eval w) changed).trans keys.2), cells⟩
        · exact model before member

private def traceRun (egds : List TraceEgd) (rows : List TraceRow) :
    List TraceStep → Option (List TraceRow)
  | [] => some rows
  | step :: rest => (traceStep egds rows step).bind fun next => traceRun egds next rest

private theorem traceRunSound {egds : List TraceEgd} {rows next : List TraceRow}
    {steps : List TraceStep} {target : List Row} {w : Nat → Row}
    (unique : UniqueRows target) (rules : ∀ rule ∈ egds, rule.Holds target)
    (model : ∀ r ∈ rows, r.Holds target w)
    (accepted : traceRun egds rows steps = some next) : ∀ r ∈ next, r.Holds target w := by
  induction steps generalizing rows with
  | nil =>
    simp [traceRun] at accepted
    cases accepted
    exact model
  | cons step rest ih =>
    cases good : traceStep egds rows step with
    | none => simp [traceRun, good] at accepted
    | some middle =>
      exact ih (traceStepSound unique rules model good) (by simpa [traceRun, good] using accepted)

structure TraceClash where
  key : TypedKey
  field : String
  a : String
  b : String

structure TraceProblem where
  sources : List SourcePremise
  egds : List TraceEgd
  steps : List TraceStep
  clash : TraceClash

private def initialRows (sources : List SourcePremise) : List TraceRow :=
  (List.range sources.length).filterMap fun i => sources[i]?.bind fun p => p.traceRow i

private def traceClash (rows : List TraceRow) (c : TraceClash) : Bool :=
  let present value := rows.any fun r =>
    decide (r.key = c.key) && hasCell r ⟨c.field, value⟩
  c.a != c.b && present c.a && present c.b

def checkTrace (p : TraceProblem) : Bool :=
  match traceRun p.egds (initialRows p.sources) p.steps with
  | none => false
  | some rows => traceClash rows p.clash

private theorem initialRowsHaveModel {sources : List SourcePremise} {target : List Row}
    (model : ∀ p ∈ sources, p.Holds target) :
    ∃ w, ∀ r ∈ initialRows sources, r.Holds target w := by
  classical
  let Witness (i : Nat) (r : Row) : Prop := ∃ p, sources[i]? = some p ∧ p.Witness target r
  let w (i : Nat) : Row := if h : ∃ r, Witness i r then Classical.choose h else ⟨"", "", []⟩
  refine ⟨w, ?_⟩
  intro r member
  obtain ⟨i, _, built⟩ := List.mem_filterMap.mp member
  cases get : sources[i]? with
  | none => simp [get] at built
  | some p =>
    simp [get] at built
    have rel : p.source.relation = p.rule.source_relation := by
      unfold SourcePremise.traceRow at built
      split at built
      · simp at built
      · rename_i same
        simpa using same
    obtain ⟨row, witness⟩ := model p (List.mem_of_getElem? get) rel
    have existsWitness : ∃ r, Witness i r := ⟨row, p, get, witness⟩
    have chosen : Witness i (w i) := by
      unfold w
      rw [dif_pos existsWitness]
      exact Classical.choose_spec existsWitness
    obtain ⟨q, same, modelRow⟩ := chosen
    rw [get] at same
    cases same
    exact traceRowModel modelRow built

private theorem traceClashSound {rows : List TraceRow} {c : TraceClash} {target : List Row}
    {w : Nat → Row} (model : ∀ r ∈ rows, r.Holds target w) (fd : Functional target)
    (accepted : traceClash rows c = true) : False := by
  simp [traceClash, List.any_eq_true] at accepted
  obtain ⟨⟨distinct, left, lm, lk, lc⟩, right, rm, rk, rc⟩ := accepted
  obtain ⟨l, lmem, lrel, lkey, lf⟩ := model left lm
  obtain ⟨r, rmem, rrel, rkey, rf⟩ := model right rm
  rw [lk] at lrel lkey
  rw [rk] at rrel rkey
  exact distinct (fd l lmem r rmem (lrel.trans rrel.symm) (lkey.trans rkey.symm) c.field c.a c.b
    (hasCellModel lf lc) (hasCellModel rf rc))

structure DeclaredTraceInputs where
  rules : List SourceRule
  pinned_source : List Row
  egds : List TraceEgd

def DeclaredTraceInputs.Holds (inputs : DeclaredTraceInputs) (target : List Row) : Prop :=
  (∀ rule ∈ inputs.rules, ∀ source ∈ inputs.pinned_source,
    (SourcePremise.mk rule source).Holds target) ∧
  (∀ egd ∈ inputs.egds, egd.Holds target) ∧ UniqueRows target ∧ UniqueFields target

theorem declaredTraceSound {p : TraceProblem} {inputs : DeclaredTraceInputs}
    (sources : ∀ s ∈ p.sources, s.rule ∈ inputs.rules ∧ s.source ∈ inputs.pinned_source)
    (egds : ∀ e ∈ p.egds, e ∈ inputs.egds) (accepted : checkTrace p = true) :
    ¬ ∃ target, inputs.Holds target := by
  rintro ⟨target, sourceModels, ruleModels, unique, fields⟩
  obtain ⟨w, model⟩ := initialRowsHaveModel (target := target) (sources := p.sources) fun s mem =>
    sourceModels s.rule (sources s mem).1 s.source (sources s mem).2
  cases result : traceRun p.egds (initialRows p.sources) p.steps with
  | none => simp [checkTrace, result] at accepted
  | some rows =>
    exact traceClashSound (traceRunSound unique (fun e mem => ruleModels e (egds e mem)) model result)
      (concreteRowsFunctional unique fields)
      (by simpa [checkTrace, result] using accepted)

#print axioms declaredTraceSound

private def readTypedKey (j : Json) : Except String TypedKey := do
  let symbol ← match ← text j "kind" with
    | "rigid" => KeySymbol.rigid <$> text j "text"
    | "null" => KeySymbol.null <$> j.getObjValAs? Nat "occurrence"
    | _ => throw "unknown key kind"
  return ⟨← text j "relation", symbol⟩

private def readTerm (j : Json) : Except String KeyTerm := do
  match ← text j "kind" with
  | "const" => KeyTerm.literal <$> text j "value"
  | "var" => KeyTerm.variable <$> text j "name"
  | _ => throw "unknown key term"

private def readTraceAtom (j : Json) : Except String TraceAtom := do
  return ⟨← text j "relation", ← readTerm (← j.getObjVal? "key"), ← array j "fields" readCell⟩

private def readTraceEgd (j : Json) : Except String TraceEgd := do
  return ⟨← text j "relation", ← array j "body" readTraceAtom,
    ← readTerm (← j.getObjVal? "a"), ← readTerm (← j.getObjVal? "b")⟩

private def readBinding (j : Json) : Except String KeyBinding := do
  return ⟨← text j "name", ← readTypedKey (← j.getObjVal? "key")⟩

private def readStep (j : Json) : Except String TraceStep := do
  return ⟨← j.getObjValAs? Nat "constraint", ← array j "env" readBinding,
    ← readTypedKey (← j.getObjVal? "keep"), ← readTypedKey (← j.getObjVal? "victim")⟩

def readTraceProblem (j : Json) : Except String TraceProblem := do
  let c ← j.getObjVal? "clash"
  return { sources := ← array j "sources" readPremise
           egds := ← array j "egds" readTraceEgd
           steps := ← array j "steps" readStep
           clash := { key := ← readTypedKey (← c.getObjVal? "key")
                      field := ← text c "field", a := ← text c "a", b := ← text c "b" } }

private def traceSample : TraceProblem :=
  let fixed : TypedKey := ⟨"target", .rigid "printed-name"⟩
  let left : TypedKey := ⟨"target", .null 0⟩
  let right : TypedKey := ⟨"target", .null 1⟩
  { sources := [samplePremise "left" "A" none, samplePremise "right" "B" none]
    egds := [
      { relation := "target", body := [⟨"target", .variable "a", [⟨"label", "A"⟩]⟩]
        a := .variable "a", b := .literal "printed-name" },
      { relation := "target", body := [⟨"target", .literal "printed-name", [⟨"label", "A"⟩]⟩,
          ⟨"target", .variable "b", [⟨"label", "B"⟩]⟩]
        a := .variable "b", b := .literal "printed-name" }]
    steps := [⟨0, [⟨"a", left⟩], fixed, left⟩, ⟨1, [⟨"b", right⟩], fixed, right⟩]
    clash := ⟨fixed, "label", "A", "B"⟩ }

example : checkTrace traceSample = true := by decide
-- The second match is justified only after the first rewrite. In particular
-- the source spelling "printed-name" cannot satisfy that rigid key guard.
example : checkTrace { traceSample with steps := traceSample.steps.drop 1 } = false := by decide
example : checkTrace { traceSample with steps := traceSample.steps.reverse } = false := by decide
example : checkTrace { traceSample with
    clash := { traceSample.clash with key := ⟨"target", .null 0⟩ } } = false := by decide

end Brix.Chase

def main (args : List String) : IO UInt32 := do
  let [path] := args | return 2
  let content ← IO.FS.readFile path
  let .ok json := Lean.Json.parse content | return 2
  match json.getObjValAs? String "profile" with
  | .ok "lean_trace_v1" =>
    let .ok problem := Brix.Chase.readTraceProblem json | return 2
    return if Brix.Chase.checkTrace problem then 0 else 1
  | .ok _ => return 2
  | .error _ =>
    let .ok problem := Brix.Chase.readProblem json | return 2
    return if Brix.Chase.check problem then 0 else 1
