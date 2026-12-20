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

end Brix.Chase

def main (args : List String) : IO UInt32 := do
  let [path] := args | return 2
  let content ← IO.FS.readFile path
  match (Lean.Json.parse content >>= Brix.Chase.readProblem) with
  | .ok problem => return if Brix.Chase.check problem then 0 else 1
  | .error _ => return 2
