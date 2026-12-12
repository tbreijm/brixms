//! Canonical settlement value and delta encoding. No evaluator state or selection logic.
use super::error::WorldError;
pub(super) const STRUCTURED_PREFIX: &[u8] = b"\0brix.world.value@1\0";
use super::types::{WorldKey, WorldTuple};
use brix_canon::{CanonReader, CanonWriter, Canonical, Digest, Domain};
use brix_syntax::ast;
use soc_core::calendar::Key;
use soc_core::store::TrieMap;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// A value admitted in relational operators, decisions, and expressions.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Value {
    /// Internal absence sentinel; never an admissible expression value.
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    F64(brix_canon::FiniteF64),
    Decimal(brix_canon::Decimal),
    Record {
        nominal: String,
        fields: BTreeMap<String, Value>,
    },
    Variant {
        nominal: String,
        variant: String,
        args: Vec<Value>,
    },
    /// Ordered value; duplicates are significant.
    List(Vec<Value>),
    /// A validated native calendar date (Beta 1). Canon code 9, appended
    /// after `List` (8) so no existing value's bytes or order move.
    Date(brix_canon::Date),
}

impl std::hash::Hash for Value {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Null => {}
            Self::List(items) => items.hash(state),
            Self::Bool(v) => v.hash(state),
            Self::Int(v) => v.hash(state),
            Self::Str(v) => v.hash(state),
            Self::Date(v) => v.hash(state),
            Self::F64(v) => v.to_string().hash(state),
            Self::Decimal(v) => {
                v.unscaled().hash(state);
                v.scale().hash(state);
            }
            Self::Record { nominal, fields } => {
                nominal.hash(state);
                fields.hash(state);
            }
            Self::Variant {
                nominal,
                variant,
                args,
            } => {
                nominal.hash(state);
                variant.hash(state);
                args.hash(state);
            }
        }
    }
}

impl Value {
    pub fn as_bool(&self) -> Result<bool, WorldError> {
        match self {
            Self::Bool(v) => Ok(*v),
            _ => Err(WorldError::NetworkError(
                "Unknown(EvaluationFault): guard must be Bool".into(),
            )),
        }
    }
    pub fn as_int(&self) -> Option<i64> {
        if let Self::Int(v) = self {
            Some(*v)
        } else {
            None
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Self::Str(v) = self {
            Some(v)
        } else {
            None
        }
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        if matches!(
            self,
            Self::Record { .. } | Self::Variant { .. } | Self::List(_)
        ) {
            let mut writer = CanonWriter::new();
            canon_write_value(self, &mut writer);
            let mut bytes = STRUCTURED_PREFIX.to_vec();
            bytes.extend(writer.finish());
            bytes
        } else {
            self.to_string().into_bytes()
        }
    }
    /// Untyped byte payloads remain strings; schemas alone select numeric decoding.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self::Str(String::from_utf8_lossy(bytes).into_owned())
    }
    pub fn from_str_val(s: &str) -> Self {
        Self::Str(s.to_owned())
    }
    /// Existing scalar outputs remain strings; structured outcomes retain type tags.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Record { .. } | Self::Variant { .. } | Self::List(_) => self.to_tagged_json(),
            Self::Null => serde_json::Value::Null,
            _ => serde_json::Value::String(self.to_string()),
        }
    }

    /// JSON representation for typed world query projection.
    ///
    /// Scalars (Int, Bool, Str, F64) map to primitive JSON numbers, booleans, and strings.
    /// Decimals, records, sums, and lists use the established tagged JSON representation.
    pub fn to_query_json(&self) -> serde_json::Value {
        match self {
            Self::Null => serde_json::Value::Null,
            Self::Bool(b) => serde_json::Value::Bool(*b),
            Self::Int(n) => serde_json::Value::Number((*n).into()),
            Self::Str(s) => serde_json::Value::String(s.clone()),
            Self::F64(f) => serde_json::Number::from_f64(f64::from_bits(f.bits()))
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Self::Decimal(_)
            | Self::Date(_)
            | Self::Record { .. }
            | Self::Variant { .. }
            | Self::List(_) => self.to_tagged_json(),
        }
    }

    fn to_tagged_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::Null => serde_json::Value::Null,
            Self::List(items) => {
                json!({"type":"list", "items":items.iter().map(Self::to_tagged_json).collect::<Vec<_>>()})
            }
            Self::Bool(v) => json!({"type":"bool", "value":v}),
            Self::Int(v) => json!({"type":"int", "value":v.to_string()}),
            Self::Str(v) => json!({"type":"string", "value":v}),
            Self::Date(v) => json!({"type":"date", "value":v.as_iso()}),
            Self::F64(v) => json!({"type":"f64", "value":v.to_string()}),
            Self::Decimal(v) => json!({"type":"decimal", "value":brix_canon::decimal_format(*v)}),
            Self::Record { nominal, fields } => json!({"type":"record", "nominal":nominal,
                "fields":fields.iter().map(|(name,value)| json!({"name":name,"value":value.to_tagged_json()})).collect::<Vec<_>>()}),
            Self::Variant {
                nominal,
                variant,
                args,
            } => json!({"type":"sum", "nominal":nominal,
                "variant":variant,"args":args.iter().map(Self::to_tagged_json).collect::<Vec<_>>()}),
        }
    }
    pub fn to_canon_bytes(&self) -> Vec<u8> {
        let mut w = CanonWriter::new();
        canon_write_value(self, &mut w);
        w.finish()
    }

    pub fn from_canon_bytes(bytes: &[u8]) -> Result<Self, WorldError> {
        let mut r = CanonReader::new(bytes);
        canon_read_value(&mut r)
    }

    pub fn compute_digest(&self) -> Digest {
        let mut w = CanonWriter::new();
        w.write_tag("brix.world.value@1");
        canon_write_value(self, &mut w);
        w.digest(Domain::Value)
    }

    pub fn from_typed_bytes(bytes: &[u8], ty: &ast::Ty) -> Result<Self, WorldError> {
        Self::from_typed_bytes_with_schemas(bytes, ty, &BTreeMap::new())
    }
    pub fn from_typed_bytes_with_schemas(
        bytes: &[u8],
        ty: &ast::Ty,
        schemas: &BTreeMap<String, brix_lower::l3_v2::L3Schema>,
    ) -> Result<Self, WorldError> {
        let expected_name = brix_lower::world_expr::contract(ty)
            .map(|expected| expected.display_name())
            .unwrap_or_else(|_| format!("{ty:?}"));
        let text = || {
            std::str::from_utf8(bytes)
                .map_err(|e| WorldError::NetworkError(format!("invalid scalar UTF-8: {e}")))
        };
        let invalid = || WorldError::NetworkError(format!("invalid {expected_name} scalar"));
        if let ast::Ty::Named(name) = ty {
            match name.as_str() {
                "Str" => return Ok(Self::Str(text()?.to_owned())),
                "Int" => return text()?.parse().map(Self::Int).map_err(|_| invalid()),
                "Bool" => {
                    return match text()? {
                        "true" => Ok(Self::Bool(true)),
                        "false" => Ok(Self::Bool(false)),
                        _ => Err(invalid()),
                    }
                }
                "F64" => return text()?.parse().map(Self::F64).map_err(|_| invalid()),
                "Date" if !schemas.contains_key("Date") => {
                    return brix_canon::Date::parse_iso(text()?)
                        .map(Self::Date)
                        .map_err(|_| invalid())
                }
                "Decimal" => {
                    return brix_canon::decimal_parse(text()?)
                        .map(Self::Decimal)
                        .map_err(|_| invalid())
                }
                _ => {}
            }
        }
        let value = if let Some(payload) = bytes.strip_prefix(STRUCTURED_PREFIX) {
            let mut reader = brix_canon::CanonReader::new(payload);
            let value = canon_read_value(&mut reader)?;
            if !reader.is_empty() {
                return Err(WorldError::NetworkError(
                    "trailing structured value bytes".into(),
                ));
            }
            value.to_scalar()?
        } else {
            brix_lower::input::decode_world_value(bytes, &brix_lower::input::InputLimits::default())
                .map_err(|e| WorldError::NetworkError(format!("invalid structured value: {e}")))?
                .to_l3_value()
        };
        validate_typed_world_value(&value, ty, schemas, "world input")
            .map_err(|e| WorldError::NetworkError(format!("type validation error: {e}")))?;
        Self::from_scalar(value)
    }

    pub fn to_scalar(&self) -> Result<brix_lower::l3_v2::L3ValueV2, WorldError> {
        use brix_lower::l3_v2::L3ValueV2 as V;
        Ok(match self {
            Self::List(items) => V::List(
                items
                    .iter()
                    .map(Self::to_scalar)
                    .collect::<Result<Vec<_>, _>>()?
                    .into(),
            ),
            Self::Bool(v) => V::Bool(*v),
            Self::Int(v) => V::Int(*v),
            Self::Str(v) => V::Str(v.clone()),
            Self::F64(v) => V::F64(*v),
            Self::Decimal(v) => V::Decimal(*v),
            Self::Date(v) => V::Date(*v),
            Self::Record { nominal, fields } => {
                let mut f_vec = Vec::new();
                for (k, v) in fields {
                    f_vec.push((k.clone(), v.to_scalar()?));
                }
                V::Record {
                    nominal_config: nominal.clone(),
                    fields: f_vec,
                }
            }
            Self::Variant {
                nominal,
                variant,
                args,
            } => {
                let mut a_vec = Vec::new();
                for a in args {
                    a_vec.push(a.to_scalar()?);
                }
                V::Ctor {
                    nominal_sum: nominal.clone(),
                    variant: variant.clone(),
                    args: a_vec,
                }
            }
            Self::Null => {
                return Err(WorldError::NetworkError(
                    "Unknown(EvaluationFault): absent scalar value".into(),
                ))
            }
        })
    }
    pub fn from_scalar(v: brix_lower::l3_v2::L3ValueV2) -> Result<Self, WorldError> {
        use brix_lower::l3_v2::L3ValueV2 as V;
        Ok(match v {
            V::Bool(v) => Self::Bool(v),
            V::Int(v) => Self::Int(v),
            V::Str(v) => Self::Str(v),
            V::F64(v) => Self::F64(v),
            V::Decimal(v) => Self::Decimal(v),
            V::Date(v) => Self::Date(v),
            V::Record {
                nominal_config,
                fields,
            } => {
                let mut map = BTreeMap::new();
                for (k, f_val) in fields {
                    map.insert(k, Self::from_scalar(f_val)?);
                }
                Self::Record {
                    nominal: nominal_config,
                    fields: map,
                }
            }
            V::Ctor {
                nominal_sum,
                variant,
                args,
            } => {
                let mut a_vec = Vec::new();
                for a in args {
                    a_vec.push(Self::from_scalar(a)?);
                }
                Self::Variant {
                    nominal: nominal_sum,
                    variant,
                    args: a_vec,
                }
            }
            V::List(items) => Self::List(
                items
                    .iter()
                    .cloned()
                    .map(Self::from_scalar)
                    .collect::<Result<_, _>>()?,
            ),
        })
    }
}

/// Validate structural anonymous records returned by relational projections.
/// Nominal values still use the existing L3 schema validator. The decoder and
/// this pass both have fixed depth, node, and container bounds.
fn validate_typed_world_value(
    value: &brix_lower::l3_v2::L3ValueV2,
    ty: &ast::Ty,
    schemas: &BTreeMap<String, brix_lower::l3_v2::L3Schema>,
    path: &str,
) -> Result<(), String> {
    fn visit(
        value: &brix_lower::l3_v2::L3ValueV2,
        ty: &ast::Ty,
        schemas: &BTreeMap<String, brix_lower::l3_v2::L3Schema>,
        path: &str,
        depth: usize,
        remaining_nodes: &mut usize,
    ) -> Result<(), String> {
        use brix_lower::l3_v2::{validate_l3_value, L3ValueV2};

        if depth >= brix_lower::input::MAX_INPUT_VALUE_DEPTH || *remaining_nodes == 0 {
            return Err(format!(
                "{path}: typed value exceeds structural validation limits"
            ));
        }
        *remaining_nodes -= 1;
        match (value, ty) {
            (
                L3ValueV2::Record {
                    nominal_config,
                    fields,
                },
                ast::Ty::Record(expected),
            ) => {
                if !nominal_config.is_empty() {
                    return Err(format!(
                        "{path}: expected anonymous record, found nominal '{nominal_config}'"
                    ));
                }
                if expected.len() > brix_lower::input::MAX_INPUT_CONTAINER_WIDTH
                    || fields.len() > brix_lower::input::MAX_INPUT_CONTAINER_WIDTH
                    || fields.len() != expected.len()
                {
                    return Err(format!(
                        "{path}: anonymous record has an invalid field count"
                    ));
                }
                let mut expected_names = BTreeSet::new();
                for field in expected {
                    if !expected_names.insert(field.name.as_str()) {
                        return Err(format!(
                            "{path}: anonymous record schema has duplicate fields"
                        ));
                    }
                }
                let mut actual = BTreeMap::new();
                for (name, value) in fields {
                    if actual.insert(name.as_str(), value).is_some() {
                        return Err(format!("{path}.{name}: duplicate record field"));
                    }
                }
                if actual.len() != expected_names.len()
                    || actual.keys().any(|name| !expected_names.contains(name))
                {
                    return Err(format!(
                        "{path}: anonymous record fields do not match schema"
                    ));
                }
                for field in expected {
                    let value = actual
                        .get(field.name.as_str())
                        .ok_or_else(|| format!("{path}.{}: missing field", field.name))?;
                    visit(
                        value,
                        &field.ty,
                        schemas,
                        &format!("{path}.{}", field.name),
                        depth + 1,
                        remaining_nodes,
                    )?;
                }
                Ok(())
            }
            (L3ValueV2::List(items), ast::Ty::App(name, args))
                if name == "List" && args.len() == 1 =>
            {
                if items.len() > brix_lower::input::MAX_COLLECTION_ELEMENTS {
                    return Err(format!(
                        "{path}: list has {} element(s), exceeding maximum of {}",
                        items.len(),
                        brix_lower::input::MAX_COLLECTION_ELEMENTS
                    ));
                }
                for (index, item) in items.iter().enumerate() {
                    visit(
                        item,
                        &args[0],
                        schemas,
                        &format!("{path}[{index}]"),
                        depth + 1,
                        remaining_nodes,
                    )?;
                }
                Ok(())
            }
            (_, ast::Ty::App(name, _)) if name == "List" => Err(format!(
                "{path}: value does not match structural type {ty:?}"
            )),
            (_, ast::Ty::Record(_)) => Err(format!(
                "{path}: value does not match structural type {ty:?}"
            )),
            _ => {
                let expected =
                    brix_lower::world_expr::contract_with(ty, &|n| schemas.contains_key(n))?;
                validate_l3_value(value, &expected, schemas, path)
            }
        }
    }

    let mut remaining_nodes = brix_lower::input::MAX_WORLD_VALUE_NODES;
    visit(value, ty, schemas, path, 0, &mut remaining_nodes)
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::List(items) => {
                write!(f, "[")?;
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{item}")?;
                }
                write!(f, "]")
            }
            Self::Null => write!(f, "null"),
            Self::Bool(v) => write!(f, "{v}"),
            Self::Int(v) => write!(f, "{v}"),
            Self::Str(v) => write!(f, "{v}"),
            Self::F64(v) => write!(f, "{v}"),
            Self::Date(v) => write!(f, "{v}"),
            Self::Decimal(v) => write!(f, "{}", brix_canon::decimal_format(*v)),
            Self::Record { nominal, fields } => {
                write!(f, "{nominal} {{")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                write!(f, "}}")
            }
            Self::Variant {
                nominal: _,
                variant,
                args,
            } => {
                write!(f, "{variant}")?;
                if !args.is_empty() {
                    write!(f, "(")?;
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            write!(f, ", ")?;
                        }
                        write!(f, "{a}")?;
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
        }
    }
}

/// A deterministic settled decision chosen by canonical settlement discipline.
#[derive(Clone)]
pub struct SettledDecision {
    pub entity_id: String,
    pub candidate_name: String,
    pub priority: u64,
    pub phase: u64,
    pub value: Value,
    pub calendar_key: Key,
    /// Presentation metadata derived from the loaded decide declaration.
    /// It is deliberately excluded from the canonical settlement encoding.
    pub is_composite: bool,
}

impl PartialEq for SettledDecision {
    fn eq(&self, other: &Self) -> bool {
        self.entity_id == other.entity_id
            && self.candidate_name == other.candidate_name
            && self.priority == other.priority
            && self.phase == other.phase
            && self.value == other.value
            && self.calendar_key == other.calendar_key
    }
}
impl Eq for SettledDecision {}

impl std::fmt::Debug for SettledDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettledDecision")
            .field("entity_id", &self.entity_id)
            .field("candidate_name", &self.candidate_name)
            .field("priority", &self.priority)
            .field("phase", &self.phase)
            .field("value", &self.value)
            .field("calendar_key", &self.calendar_key)
            .finish()
    }
}

impl SettledDecision {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "entity_id": self.entity_id,
            "entity_key": entity_id_to_json_key_with_shape(&self.entity_id, self.is_composite),
            "candidate_name": self.candidate_name,
            "priority": self.priority,
            "phase": self.phase,
            "value": self.value.to_json(),
            "calendar_key": format!("phase={},priority={},tiebreak={}", self.calendar_key.phase, self.calendar_key.priority, self.calendar_key.tiebreak.to_hex()),
        })
    }
}

/// Render an identity using type-derived shape metadata. `entity_id` alone cannot
/// distinguish a scalar Str such as `["a", "b"]` from a composite key.
pub fn entity_id_to_json_key_with_shape(entity_id: &str, is_composite: bool) -> serde_json::Value {
    if is_composite {
        entity_id_to_composite_json_key(entity_id)
    } else {
        serde_json::Value::String(entity_id.to_string())
    }
}

fn entity_component_to_json(val: &Value) -> serde_json::Value {
    match val {
        Value::Str(s) => serde_json::Value::String(s.clone()),
        Value::Int(n) => serde_json::Value::Number((*n).into()),
        Value::Bool(b) => serde_json::Value::Bool(*b),
        Value::F64(f) => serde_json::json!({"type": "f64", "value": f.to_string()}),
        Value::Decimal(d) => {
            serde_json::json!({"type": "decimal", "value": brix_canon::decimal_format(*d)})
        }
        other => other.to_tagged_json(),
    }
}

/// Encode one or more entity key field values into the canonical `entity_id` string.
///
/// Single-field `per id` retains its existing scalar display identity; composite
/// `per (k1, k2, ...)` uses an injective canonical JSON array of typed scalar values
/// so `("a", "bc")` and `("ab", "c")` never collide.
pub fn encode_entity_id(values: &[Value]) -> String {
    if values.len() == 1 {
        values[0].to_string()
    } else {
        let items: Vec<serde_json::Value> = values.iter().map(entity_component_to_json).collect();
        serde_json::to_string(&items).expect("canonical JSON array of scalar values")
    }
}

/// Decode an `entity_id` string back into its ordered, typed key values according to `per_types`.
pub fn decode_entity_id(entity_id: &str, per_types: &[ast::Ty]) -> Result<Vec<Value>, WorldError> {
    if per_types.len() == 1 {
        return Ok(vec![Value::from_typed_bytes(
            entity_id.as_bytes(),
            &per_types[0],
        )?]);
    }
    let parsed: serde_json::Value = serde_json::from_str(entity_id).map_err(|e| {
        WorldError::NetworkError(format!(
            "invalid composite entity key '{entity_id}': expected JSON array of {} elements ({e})",
            per_types.len()
        ))
    })?;
    let Some(items) = parsed.as_array() else {
        return Err(WorldError::NetworkError(format!(
            "invalid composite entity key '{entity_id}': expected JSON array of {} elements",
            per_types.len()
        )));
    };
    if items.len() != per_types.len() {
        return Err(WorldError::NetworkError(format!(
            "composite entity key arity mismatch: expected {} elements, found {}",
            per_types.len(),
            items.len()
        )));
    }
    let mut out = Vec::with_capacity(per_types.len());
    for (idx, (item, ty)) in items.iter().zip(per_types.iter()).enumerate() {
        let expected = brix_lower::world_expr::contract(ty).map_err(WorldError::NetworkError)?;
        let type_name = expected.display_name();
        let val = match type_name.as_str() {
            "Str" => {
                let s = item.as_str().ok_or_else(|| {
                    WorldError::NetworkError(format!(
                        "composite entity key component #{idx} must be Str, got {item}"
                    ))
                })?;
                Value::Str(s.to_owned())
            }
            "Int" => {
                let n = if let Some(n) = item.as_i64() {
                    n
                } else if item.get("type").and_then(|v| v.as_str()) == Some("int") {
                    item.get("value")
                        .and_then(|v| v.as_str())
                        .and_then(|s| s.parse::<i64>().ok())
                        .ok_or_else(|| {
                            WorldError::NetworkError(format!(
                                "composite entity key component #{idx} has invalid Int value {item}"
                            ))
                        })?
                } else {
                    return Err(WorldError::NetworkError(format!(
                        "composite entity key component #{idx} must be Int, got {item}"
                    )));
                };
                Value::Int(n)
            }
            "Bool" => {
                let b = item.as_bool().ok_or_else(|| {
                    WorldError::NetworkError(format!(
                        "composite entity key component #{idx} must be Bool, got {item}"
                    ))
                })?;
                Value::Bool(b)
            }
            "F64" => {
                let f = if let Some(s) = item
                    .get("type")
                    .and_then(|v| v.as_str())
                    .filter(|t| *t == "f64")
                    .and_then(|_| item.get("value"))
                    .and_then(|v| v.as_str())
                {
                    s.parse::<brix_canon::FiniteF64>().map_err(|_| {
                        WorldError::NetworkError(format!(
                            "composite entity key component #{idx} has invalid F64 value {item}"
                        ))
                    })?
                } else if let Some(n) = item.as_f64() {
                    brix_canon::FiniteF64::from_bits(n.to_bits()).map_err(|_| {
                        WorldError::NetworkError(format!(
                            "composite entity key component #{idx} has non-finite F64 value {item}"
                        ))
                    })?
                } else if let Some(s) = item.as_str() {
                    s.parse::<brix_canon::FiniteF64>().map_err(|_| {
                        WorldError::NetworkError(format!(
                            "composite entity key component #{idx} has invalid F64 value {item}"
                        ))
                    })?
                } else {
                    return Err(WorldError::NetworkError(format!(
                        "composite entity key component #{idx} must be F64, got {item}"
                    )));
                };
                Value::F64(f)
            }
            "Date" => {
                let s = item
                    .get("value")
                    .and_then(|v| v.as_str())
                    .or_else(|| item.as_str())
                    .ok_or_else(|| {
                        WorldError::NetworkError(format!(
                            "composite entity key component #{idx} must be Date, got {item}"
                        ))
                    })?;
                let d = brix_canon::Date::parse_iso(s).map_err(|_| {
                    WorldError::NetworkError(format!(
                        "composite entity key component #{idx} has invalid Date value {item}"
                    ))
                })?;
                Value::Date(d)
            }
            "Decimal" => {
                let s = if let Some(s) = item
                    .get("type")
                    .and_then(|v| v.as_str())
                    .filter(|t| *t == "decimal")
                    .and_then(|_| item.get("value"))
                    .and_then(|v| v.as_str())
                {
                    s
                } else if let Some(s) = item.as_str() {
                    s
                } else {
                    return Err(WorldError::NetworkError(format!(
                        "composite entity key component #{idx} must be Decimal, got {item}"
                    )));
                };
                let d = brix_canon::decimal_parse(s).map_err(|_| {
                    WorldError::NetworkError(format!(
                        "composite entity key component #{idx} has invalid Decimal value {item}"
                    ))
                })?;
                Value::Decimal(d)
            }
            other => {
                return Err(WorldError::NetworkError(format!(
                    "unsupported entity key component type '{other}'"
                )))
            }
        };
        out.push(val);
    }
    Ok(out)
}

/// Normalize a caller-supplied `entity_id` against `per_types` (canonicalizing JSON array
/// formatting for composite keys while preserving single-field keys unchanged).
pub fn normalize_entity_id(entity_id: &str, per_types: &[ast::Ty]) -> String {
    if per_types.len() > 1 {
        if let Ok(vals) = decode_entity_id(entity_id, per_types) {
            return encode_entity_id(&vals);
        }
    }
    entity_id.to_string()
}

/// Normalize a caller-supplied `entity_id` when the decide block is not specified:
/// if `entity_id` is a JSON array string (e.g. `["t1", "o1"]`), compact its JSON formatting.
pub fn normalize_untyped_entity_id(entity_id: &str) -> String {
    let trimmed = entity_id.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') {
        if let Ok(serde_json::Value::Array(arr)) =
            serde_json::from_str::<serde_json::Value>(trimmed)
        {
            if let Ok(compact) = serde_json::to_string(&arr) {
                return compact;
            }
        }
    }
    entity_id.to_string()
}

/// Structured JSON representation of `entity_id`: a JSON array for composite keys,
/// or a JSON string for single-field keys.
pub fn entity_id_to_json_key(entity_id: &str) -> serde_json::Value {
    // Compatibility helper for callers without declaration/type context. New typed
    // presentation paths should call `entity_id_to_json_key_with_shape` instead.
    if entity_id.starts_with('[') && entity_id.ends_with(']') {
        if let Ok(arr @ serde_json::Value::Array(_)) =
            serde_json::from_str::<serde_json::Value>(entity_id)
        {
            return arr;
        }
    }
    serde_json::Value::String(entity_id.to_string())
}

/// Structured JSON representation for a known composite entity ID.
pub fn entity_id_to_composite_json_key(entity_id: &str) -> serde_json::Value {
    if let Ok(value @ serde_json::Value::Array(_)) = serde_json::from_str(entity_id) {
        // Keep numeric tags: Decimal("0.5"), Str("0.5") and F64(0.5)
        // must remain distinguishable when this key is passed back to the host.
        return value;
    }
    serde_json::Value::String(entity_id.to_string())
}

/// Compute a deterministic canonical Blake3 digest across all settled decisions.
pub fn compute_decision_root(
    settlements: &BTreeMap<String, BTreeMap<String, SettledDecision>>,
) -> Digest {
    let mut tree = TrieMap::new();
    for (decide, entities) in settlements {
        for (entity, decision) in entities {
            tree = tree.insert(decision_key(decide, entity), decision_tuple(decision));
        }
    }
    tree.root_digest()
}

/// Content-addressed key for one `(decide, entity)` settlement in the decision trie.
pub fn decision_key(decide: &str, entity: &str) -> WorldKey {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.decision-key@1");
    w.write_str(decide);
    w.write_str(entity);
    WorldKey::new(w.finish())
}

/// Canonical encoding of a settled decision's value (everything but its key),
/// as stored in the decision trie. Decoded back by [`decode_settled_decision`].
pub fn decision_tuple(decision: &SettledDecision) -> WorldTuple {
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.decision@1");
    w.write_ident(&decision.candidate_name);
    w.write_uint(decision.priority);
    w.write_uint(decision.phase);
    canon_write_value(&decision.value, &mut w);
    w.write_bytes(decision.calendar_key.tiebreak.as_bytes());
    WorldTuple::new(w.finish())
}

fn canon_decode_err(e: brix_canon::CanonError) -> WorldError {
    WorldError::NetworkError(format!("corrupt decision tuple: {e:?}"))
}

fn canon_read_value(r: &mut CanonReader<'_>) -> Result<Value, WorldError> {
    let mut remaining = brix_lower::input::MAX_WORLD_VALUE_NODES;
    canon_read_value_bounded(r, 0, &mut remaining)
}

fn canon_read_value_bounded(
    r: &mut CanonReader<'_>,
    depth: usize,
    remaining: &mut usize,
) -> Result<Value, WorldError> {
    if depth >= brix_lower::input::MAX_INPUT_VALUE_DEPTH || *remaining == 0 {
        return Err(WorldError::NetworkError(
            "invalid or oversized structured value".into(),
        ));
    }
    *remaining -= 1;
    let tag = r.read_uint().map_err(canon_decode_err)?;
    Ok(match tag {
        0 => Value::Null,
        1 => Value::Int(r.read_int().map_err(canon_decode_err)?),
        2 => {
            let bytes = r.read_bytes().map_err(canon_decode_err)?;
            Value::Str(
                std::str::from_utf8(bytes)
                    .map_err(|e| WorldError::NetworkError(format!("invalid Str UTF-8: {e}")))?
                    .to_string(),
            )
        }
        3 => Value::Bool(match r.read_uint().map_err(canon_decode_err)? {
            0 => false,
            1 => true,
            _ => return Err(WorldError::NetworkError("invalid decision boolean".into())),
        }),
        4 => {
            let raw = r.read_raw(8).map_err(canon_decode_err)?;
            let mut bits = [0u8; 8];
            bits.copy_from_slice(raw);
            Value::F64(
                brix_canon::FiniteF64::from_bits(u64::from_be_bytes(bits)).map_err(|e| {
                    WorldError::NetworkError(format!("corrupt decision tuple: invalid F64: {e:?}"))
                })?,
            )
        }
        5 => Value::Decimal(brix_canon::read_decimal(r).map_err(canon_decode_err)?),
        9 => {
            let bytes = r.read_bytes().map_err(canon_decode_err)?;
            let text = std::str::from_utf8(bytes)
                .map_err(|e| WorldError::NetworkError(format!("invalid Date UTF-8: {e}")))?;
            Value::Date(brix_canon::Date::parse_iso(text).map_err(|e| {
                WorldError::NetworkError(format!("corrupt decision tuple: invalid Date: {e}"))
            })?)
        }
        6 => {
            let nominal = std::str::from_utf8(r.read_bytes().map_err(canon_decode_err)?)
                .map_err(|e| WorldError::NetworkError(format!("invalid nominal UTF-8: {e}")))?
                .to_string();
            let count = usize::try_from(r.read_uint().map_err(canon_decode_err)?)
                .map_err(|_| WorldError::NetworkError("invalid record field count".into()))?;
            if count > brix_lower::input::MAX_INPUT_CONTAINER_WIDTH || count > *remaining {
                return Err(WorldError::NetworkError(
                    "invalid or oversized structured value".into(),
                ));
            }
            let mut fields = BTreeMap::new();
            for _ in 0..count {
                let name = std::str::from_utf8(r.read_bytes().map_err(canon_decode_err)?)
                    .map_err(|e| {
                        WorldError::NetworkError(format!("invalid field name UTF-8: {e}"))
                    })?
                    .to_string();
                let val = canon_read_value_bounded(r, depth + 1, remaining)?;
                if fields
                    .last_key_value()
                    .is_some_and(|(prev, _)| prev >= &name)
                {
                    return Err(WorldError::NetworkError(
                        "invalid or oversized structured value".into(),
                    ));
                }
                fields.insert(name, val);
            }
            Value::Record { nominal, fields }
        }
        7 => {
            let nominal = std::str::from_utf8(r.read_bytes().map_err(canon_decode_err)?)
                .map_err(|e| WorldError::NetworkError(format!("invalid nominal UTF-8: {e}")))?
                .to_string();
            let variant = std::str::from_utf8(r.read_bytes().map_err(canon_decode_err)?)
                .map_err(|e| WorldError::NetworkError(format!("invalid variant UTF-8: {e}")))?
                .to_string();
            let count = usize::try_from(r.read_uint().map_err(canon_decode_err)?)
                .map_err(|_| WorldError::NetworkError("invalid variant arg count".into()))?;
            if count > brix_lower::input::MAX_INPUT_CONTAINER_WIDTH || count > *remaining {
                return Err(WorldError::NetworkError(
                    "invalid or oversized structured value".into(),
                ));
            }
            let mut args = Vec::with_capacity(count);
            for _ in 0..count {
                args.push(canon_read_value_bounded(r, depth + 1, remaining)?);
            }
            Value::Variant {
                nominal,
                variant,
                args,
            }
        }
        8 => {
            let count = usize::try_from(r.read_uint().map_err(canon_decode_err)?)
                .map_err(|_| WorldError::NetworkError("invalid list length".into()))?;
            if count > brix_lower::input::MAX_COLLECTION_ELEMENTS || count > *remaining {
                return Err(WorldError::NetworkError(
                    "list value exceeds container width or node limit".into(),
                ));
            }
            let mut items = Vec::with_capacity(count);
            for _ in 0..count {
                items.push(canon_read_value_bounded(r, depth + 1, remaining)?);
            }
            Value::List(items)
        }
        other => {
            return Err(WorldError::NetworkError(format!(
                "corrupt decision tuple: unknown value tag {other}"
            )))
        }
    })
}

/// Decode a settlement previously encoded by [`decision_tuple`] — the
/// counterpart used to read a *historical* decision back from the node store
/// at a past `decision_root` (ADR-0046 P6 G2, `brix world explain --rev n`,
/// decided 2026-10-04). `entity_id` is supplied by the caller (it is the
/// lookup key, not part of the encoded tuple).
pub fn decode_settled_decision(
    entity_id: &str,
    bytes: &[u8],
) -> Result<SettledDecision, WorldError> {
    let mut r = CanonReader::new(bytes);
    if r.read_bytes().map_err(canon_decode_err)? != b"brix.world.decision@1" {
        return Err(WorldError::NetworkError(
            "invalid decision tuple tag".into(),
        ));
    }
    let candidate_name = std::str::from_utf8(r.read_bytes().map_err(canon_decode_err)?)
        .map_err(|e| WorldError::NetworkError(format!("invalid candidate_name UTF-8: {e}")))?
        .to_string();
    let priority = r.read_uint().map_err(canon_decode_err)?;
    let phase = r.read_uint().map_err(canon_decode_err)?;
    let value = canon_read_value(&mut r)?;
    let tiebreak_bytes = r.read_bytes().map_err(canon_decode_err)?;
    if tiebreak_bytes.len() != 32 {
        return Err(WorldError::NetworkError(
            "corrupt decision tuple: tiebreak must be 32 bytes".into(),
        ));
    }
    let mut tb = [0u8; 32];
    tb.copy_from_slice(tiebreak_bytes);
    if !r.is_empty() {
        return Err(WorldError::NetworkError(
            "corrupt decision tuple: trailing bytes".into(),
        ));
    }
    let decision = SettledDecision {
        entity_id: entity_id.to_string(),
        candidate_name,
        priority,
        phase,
        value,
        calendar_key: Key::new(phase, priority, Digest::from_bytes(tb)),
        is_composite: false,
    };
    if decision_tuple(&decision).as_bytes() != bytes {
        return Err(WorldError::NetworkError(
            "noncanonical decision tuple".into(),
        ));
    }
    Ok(decision)
}

/// Canonical encoding of one revision's decision delta — every `(decide,
/// entity)` this batch added/updated or removed, strictly increasing by
/// `(decide, entity)` — whose digest is `brix.world.revision@2`'s
/// `decision_delta_digest` (ADR-0046 P6 G2/G3, decided 2026-10-04). The body
/// itself is persisted by `session.rs`; this function only defines its bytes.
pub fn encode_decision_delta(
    added: &BTreeMap<String, BTreeMap<String, SettledDecision>>,
    removed: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<u8> {
    let mut merged: BTreeMap<(String, String), Option<&SettledDecision>> = BTreeMap::new();
    for (decide, entities) in added {
        for (entity, decision) in entities {
            merged.insert((decide.clone(), entity.clone()), Some(decision));
        }
    }
    for (decide, entities) in removed {
        for entity in entities {
            merged
                .entry((decide.clone(), entity.clone()))
                .or_insert(None);
        }
    }
    let mut w = CanonWriter::new();
    w.write_tag("brix.world.decision-delta@1");
    w.write_uint(merged.len() as u64);
    for ((decide, entity), settlement) in &merged {
        w.write_str(decide);
        w.write_str(entity);
        match settlement {
            None => w.write_uint(0),
            Some(d) => {
                w.write_uint(1);
                let t = decision_tuple(d);
                w.write_bytes(t.as_bytes());
            }
        }
    }
    w.finish()
}

/// The state maintained inside an operator node.
pub(crate) fn canon_write_value(value: &Value, w: &mut CanonWriter) {
    match value {
        Value::List(items) => {
            w.write_uint(8);
            w.write_uint(items.len() as u64);
            for item in items {
                canon_write_value(item, w);
            }
        }
        Value::Int(i) => {
            w.write_uint(1);
            w.write_int(*i);
        }
        Value::Str(s) => {
            w.write_uint(2);
            w.write_str(s);
        }
        Value::Bool(b) => {
            w.write_uint(3);
            w.write_uint(if *b { 1 } else { 0 });
        }
        Value::Null => {
            w.write_uint(0);
        }
        Value::F64(v) => {
            w.write_uint(4);
            v.canon_write(w);
        }
        Value::Decimal(v) => {
            w.write_uint(5);
            v.canon_write(w);
        }
        Value::Date(v) => {
            w.write_uint(9);
            w.write_str(&v.as_iso());
        }
        Value::Record { nominal, fields } => {
            w.write_uint(6);
            w.write_str(nominal);
            w.write_uint(fields.len() as u64);
            for (name, val) in fields {
                w.write_str(name);
                canon_write_value(val, w);
            }
        }
        Value::Variant {
            nominal,
            variant,
            args,
        } => {
            w.write_uint(7);
            w.write_str(nominal);
            w.write_str(variant);
            w.write_uint(args.len() as u64);
            for arg in args {
                canon_write_value(arg, w);
            }
        }
    }
}

/// A complete per-revision change map, including settlement deletions.
pub type DecisionDelta = BTreeMap<(String, String), Option<SettledDecision>>;

/// Bounded strict decoding: check count before looping; frame lengths before copies.
pub fn decode_decision_delta(
    bytes: &[u8],
    max_entries: usize,
) -> Result<DecisionDelta, WorldError> {
    let err = || WorldError::NetworkError("invalid decision delta encoding".into());
    let mut r = CanonReader::new(bytes);
    if r.read_bytes().map_err(canon_decode_err)? != b"brix.world.decision-delta@1" {
        return Err(err());
    }
    let count = usize::try_from(r.read_uint().map_err(canon_decode_err)?).map_err(|_| err())?;
    if count > max_entries || count > bytes.len() / 3 {
        return Err(err());
    }
    let mut out = BTreeMap::new();
    for _ in 0..count {
        let decide = std::str::from_utf8(r.read_bytes().map_err(canon_decode_err)?)
            .map_err(|_| err())?
            .to_owned();
        let entity = std::str::from_utf8(r.read_bytes().map_err(canon_decode_err)?)
            .map_err(|_| err())?
            .to_owned();
        let key = (decide, entity);
        if out.last_key_value().is_some_and(|(prev, _)| prev >= &key) {
            return Err(err());
        }
        let value = match r.read_uint().map_err(canon_decode_err)? {
            0 => None,
            1 => Some(decode_settled_decision(
                &key.1,
                r.read_bytes().map_err(canon_decode_err)?,
            )?),
            _ => return Err(err()),
        };
        out.insert(key, value);
    }
    if !r.is_empty() {
        return Err(err());
    }
    Ok(out)
}
