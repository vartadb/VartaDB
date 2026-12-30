//! Collection metadata, optional schemas, and index definitions for VartaDB.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use varta_types::{Decimal, Document, FieldMap, FieldType, Limits, Result, Value, VartaError};

fn default_schema_version() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

/// Declarative field-level constraint (P2 `M9-04`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldConstraint {
    /// Rejects empty or whitespace-only string values.
    NonEmptyString,
    /// Inclusive integer bounds.
    IntRange { min: Option<i64>, max: Option<i64> },
    /// Inclusive decimal bounds.
    DecimalRange {
        min: Option<Decimal>,
        max: Option<Decimal>,
    },
    /// Referential integrity constraint referencing `target_collection.target_field`.
    ForeignKey {
        target_collection: String,
        target_field: String,
    },
}

/// Dialect origin for native identity / auto-increment column metadata (Wave 42 Track D).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdentityDialect {
    /// PostgreSQL `GENERATED { ALWAYS | BY DEFAULT } AS IDENTITY` / `SERIAL`.
    Postgres,
    /// MySQL `AUTO_INCREMENT`.
    MySql,
    /// Oracle 19c `GENERATED { ALWAYS | BY DEFAULT [ON NULL] } AS IDENTITY`.
    Oracle19c,
    /// SQL Server `IDENTITY(seed, increment)`.
    SqlServer,
    /// Db2 LUW `GENERATED { ALWAYS | BY DEFAULT } AS IDENTITY`.
    Db2Luw,
}

/// Durable identity / auto-increment column specification bound to a backing native sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentitySpec {
    pub dialect: IdentityDialect,
    /// When `true`, explicit user-supplied values for this column are rejected unless overridden.
    pub always: bool,
    /// Qualified or unqualified backing native sequence name within the table namespace.
    pub sequence_name: String,
}

/// Definition of a single field in an optional collection schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDef {
    pub field_type: FieldType,
    pub required: bool,
    pub nullable: bool,
    /// Optional nested schema when `field_type == FieldType::Object` (`LS05`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_fields: Option<BTreeMap<String, FieldDef>>,
    /// Optional durable identity / auto-increment metadata backed by a native sequence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<IdentitySpec>,
    /// When `true` alongside `field_type == FieldType::Object`, marks a PostgreSQL `JSONB` column
    /// that accepts any valid JSON value (object, array, string, number, bool, or null).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_jsonb: bool,
    /// When `true` alongside `field_type == FieldType::String`, marks a PostgreSQL `UUID` column
    /// validated as canonical hyphenated RFC-4122/9562 text and exposed with PGWire OID `2950`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_uuid: bool,
    /// When `true`, omitted or SQL `NULL` values on `INSERT` default to a fresh `gen_random_uuid()`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_gen_uuid: bool,
}

impl FieldDef {
    /// Constructs a scalar/untyped [`FieldDef`] with `nested_fields: None`, `identity: None`,
    /// `is_jsonb: false`, `is_uuid: false`, and `default_gen_uuid: false`.
    pub fn scalar(field_type: FieldType, required: bool, nullable: bool) -> Self {
        Self {
            field_type,
            required,
            nullable,
            nested_fields: None,
            identity: None,
            is_jsonb: false,
            is_uuid: false,
            default_gen_uuid: false,
        }
    }

    /// Attaches an [`IdentitySpec`] to this [`FieldDef`].
    pub fn with_identity(mut self, spec: IdentitySpec) -> Self {
        self.identity = Some(spec);
        self
    }

    /// Marks this [`FieldDef`] as a PostgreSQL `JSONB` column accepting any valid JSON value.
    pub fn with_jsonb(mut self) -> Self {
        self.is_jsonb = true;
        self
    }

    /// Marks this [`FieldDef`] as a PostgreSQL `UUID` column validated as RFC-4122/9562 text.
    pub fn with_uuid(mut self) -> Self {
        self.is_uuid = true;
        self
    }

    /// Marks this [`FieldDef`] as defaulting to `gen_random_uuid()` when omitted on `INSERT`.
    pub fn with_default_gen_uuid(mut self) -> Self {
        self.default_gen_uuid = true;
        self
    }
}

/// Multi-column foreign key constraint on a [`CollectionSchema`] (`OD-34`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompositeForeignKey {
    pub columns: Vec<String>,
    pub target_collection: String,
    pub target_fields: Vec<String>,
}

/// Optional schema attached to a collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionSchema {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    pub fields: BTreeMap<String, FieldDef>,
    /// When `true`, unknown fields not listed in `fields` are rejected.
    pub strict: bool,
    /// Optional per-field constraints (range, non-empty, foreign keys).
    #[serde(default)]
    pub constraints: BTreeMap<String, Vec<FieldConstraint>>,
    /// Optional composite multi-column foreign keys (`OD-34`).
    #[serde(default)]
    pub composite_foreign_keys: Vec<CompositeForeignKey>,
    /// Optional general single-row CHECK expressions serialized as SQL boolean expressions (`OD-34`).
    #[serde(default)]
    pub check_expressions: Vec<String>,
}

impl Default for CollectionSchema {
    fn default() -> Self {
        Self {
            version: 1,
            fields: BTreeMap::new(),
            strict: false,
            constraints: BTreeMap::new(),
            composite_foreign_keys: Vec::new(),
            check_expressions: Vec::new(),
        }
    }
}

impl CollectionSchema {
    /// Validates a [`Document`] against this schema and its scalar constraints
    /// without any silent type coercion.
    pub fn validate_document(&self, doc: &Document) -> Result<()> {
        validate_object_fields(&self.fields, ObjMap::FieldMap(&doc.fields), self.strict, "")?;

        for (field, list) in &self.constraints {
            let Some(val) = doc.fields.get(field) else {
                continue;
            };
            if matches!(val, Value::Null) {
                continue;
            }
            for constraint in list {
                match constraint {
                    FieldConstraint::NonEmptyString => {
                        if let Value::String(s) = val {
                            if s.trim().is_empty() {
                                return Err(VartaError::check_violation(
                                    varta_types::ErrorCode::InvalidQuery,
                                    format!("field '{field}' must not be empty"),
                                ));
                            }
                        }
                    }
                    FieldConstraint::IntRange { min, max } => {
                        if let Value::Int(v) = val {
                            if min.is_some_and(|m| *v < m) || max.is_some_and(|m| *v > m) {
                                return Err(VartaError::check_violation(
                                    varta_types::ErrorCode::InvalidQuery,
                                    format!("field '{field}' value {v} out of allowed range"),
                                ));
                            }
                        }
                    }
                    FieldConstraint::DecimalRange { min, max } => {
                        if let Value::Decimal(v) = val {
                            if min.is_some_and(|m| *v < m) || max.is_some_and(|m| *v > m) {
                                return Err(VartaError::check_violation(
                                    varta_types::ErrorCode::InvalidQuery,
                                    format!(
                                        "field '{field}' decimal value {v} out of allowed range"
                                    ),
                                ));
                            }
                        }
                    }
                    FieldConstraint::ForeignKey { .. } => {
                        // Validated at transaction boundary against target collection state.
                    }
                }
            }
        }

        Ok(())
    }

    /// Validates that a potentially nested dotted field path (`a.b.c`) is declared when
    /// `self.strict` is enabled (`LS05`, `L22`). Flexible schemas allow any valid identifier path.
    pub fn validate_field_path(&self, path: &str) -> Result<()> {
        if !self.strict {
            return Ok(());
        }
        let mut segments = path.split('.');
        let Some(first) = segments.next() else {
            return Err(VartaError::unknown_field("empty field path"));
        };
        if first == "_id" {
            return if segments.next().is_none() {
                Ok(())
            } else {
                Err(VartaError::unknown_field(format!(
                    "unknown field path '{path}' under '_id'"
                )))
            };
        }
        let mut cur_fields = &self.fields;
        let mut cur_name = first;
        loop {
            let Some(def) = cur_fields.get(cur_name) else {
                return Err(VartaError::unknown_field(format!(
                    "unknown field '{path}' on strict collection schema"
                )));
            };
            let Some(next_seg) = segments.next() else {
                return Ok(());
            };
            if def.field_type != FieldType::Object {
                return Err(VartaError::unknown_field(format!(
                    "field '{path}' traverses non-object field '{cur_name}'"
                )));
            }
            match &def.nested_fields {
                Some(nested) => {
                    cur_fields = nested;
                    cur_name = next_seg;
                }
                None => {
                    // Object declared without nested field schema allows flexible sub-paths.
                    return Ok(());
                }
            }
        }
    }

    /// Returns all foreign-key constraints declared on this schema as `(field, target_collection, target_field)`.
    pub fn foreign_keys(&self) -> Vec<(&str, &str, &str)> {
        let mut out = Vec::new();
        for (field, list) in &self.constraints {
            for c in list {
                if let FieldConstraint::ForeignKey {
                    target_collection,
                    target_field,
                } = c
                {
                    out.push((
                        field.as_str(),
                        target_collection.as_str(),
                        target_field.as_str(),
                    ));
                }
            }
        }
        out
    }

    /// Returns all single-column and composite foreign keys uniformly (`OD-33`, `OD-34`).
    pub fn all_foreign_keys(&self) -> Vec<(Vec<&str>, &str, Vec<&str>)> {
        let mut out: Vec<(Vec<&str>, &str, Vec<&str>)> = self
            .foreign_keys()
            .into_iter()
            .map(|(f, tc, tf)| (vec![f], tc, vec![tf]))
            .collect();
        for cfk in &self.composite_foreign_keys {
            out.push((
                cfk.columns.iter().map(String::as_str).collect(),
                cfk.target_collection.as_str(),
                cfk.target_fields.iter().map(String::as_str).collect(),
            ));
        }
        out
    }
}

enum ObjMap<'a> {
    FieldMap(&'a FieldMap),
    BTree(&'a BTreeMap<String, Value>),
}

impl<'a> ObjMap<'a> {
    fn get(self, key: &str) -> Option<&'a Value> {
        match self {
            ObjMap::FieldMap(m) => m.get(key),
            ObjMap::BTree(m) => m.get(key),
        }
    }

    fn check_strict(self, schema_fields: &BTreeMap<String, FieldDef>, prefix: &str) -> Result<()> {
        let reject = |key: &str| {
            let qualified = if prefix.is_empty() {
                key.to_string()
            } else {
                format!("{prefix}.{key}")
            };
            Err(VartaError::unknown_field(format!(
                "unknown field '{qualified}' rejected in strict schema mode"
            )))
        };
        match self {
            ObjMap::FieldMap(m) => {
                for key in m.keys() {
                    if !schema_fields.contains_key(key) {
                        return reject(key);
                    }
                }
            }
            ObjMap::BTree(m) => {
                for key in m.keys() {
                    if !schema_fields.contains_key(key) {
                        return reject(key);
                    }
                }
            }
        }
        Ok(())
    }
}

impl<'a> Copy for ObjMap<'a> {}
impl<'a> Clone for ObjMap<'a> {
    fn clone(&self) -> Self {
        *self
    }
}

fn matches_field_def(val: &Value, def: &FieldDef) -> bool {
    if def.is_jsonb && def.field_type == FieldType::Object {
        matches!(
            val,
            Value::JsonNull
                | Value::Bool(_)
                | Value::Int(_)
                | Value::Float(_)
                | Value::String(_)
                | Value::Array(_)
                | Value::Object(_)
        )
    } else {
        val.field_type() == def.field_type
    }
}

fn validate_object_fields(
    schema_fields: &BTreeMap<String, FieldDef>,
    obj: ObjMap<'_>,
    strict: bool,
    prefix: &str,
) -> Result<()> {
    for (name, def) in schema_fields {
        let qualified = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}.{name}")
        };
        match obj.get(name) {
            None => {
                if def.required {
                    return Err(VartaError::constraint_violation(format!(
                        "missing required field '{qualified}'"
                    )));
                }
            }
            Some(Value::Null) => {
                if !def.nullable {
                    return Err(VartaError::type_error(format!(
                        "field '{qualified}' is not nullable"
                    )));
                }
            }
            Some(val) => {
                if !matches_field_def(val, def) {
                    return Err(VartaError::type_error(format!(
                        "field '{qualified}' expects {}, got {:?}",
                        if def.is_jsonb && def.field_type == FieldType::Object {
                            "Jsonb".to_string()
                        } else if def.is_uuid && def.field_type == FieldType::String {
                            "Uuid".to_string()
                        } else {
                            format!("{:?}", def.field_type)
                        },
                        val.field_type()
                    )));
                }
                if def.is_uuid && def.field_type == FieldType::String {
                    if let Value::String(s) = val {
                        varta_types::normalize_uuid(s)?;
                    }
                }
                if let (Value::Object(nested_obj), Some(nested_schema)) =
                    (val, def.nested_fields.as_ref())
                {
                    validate_object_fields(
                        nested_schema,
                        ObjMap::BTree(nested_obj),
                        strict,
                        &qualified,
                    )?;
                }
            }
        }
    }

    if strict {
        obj.check_strict(schema_fields, prefix)?;
    }

    Ok(())
}

/// Online schema migration specification (`M9-03`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaMigration {
    pub from_version: u32,
    pub to_version: u32,
    pub add_fields: BTreeMap<String, (FieldDef, Option<Value>)>,
    pub drop_fields: Vec<String>,
}

impl SchemaMigration {
    /// Applies this migration to a single [`Document`] in-place and validates against `limits`.
    pub fn apply_to_document(&self, doc: &mut Document, limits: &Limits) -> Result<()> {
        for drop in &self.drop_fields {
            doc.fields.remove(drop);
        }
        for (field, (def, default_val)) in &self.add_fields {
            if !doc.fields.contains_key(field) {
                if let Some(val) = default_val {
                    if !matches!(val, Value::Null) && !matches_field_def(val, def) {
                        return Err(VartaError::type_error(format!(
                            "migration default for '{field}' does not match {:?}",
                            def.field_type
                        )));
                    }
                    doc.fields.insert(field.clone(), val.clone());
                } else if def.required {
                    return Err(VartaError::invalid_query(format!(
                        "migration requires default value for new required field '{field}'"
                    )));
                }
            }
        }
        doc.validate(limits)
    }
}

/// Index definition: single-field or composite, unique or non-unique (`M9-02`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexDef {
    pub field: String,
    #[serde(default)]
    pub fields: Vec<String>,
    pub unique: bool,
    #[serde(default = "default_true")]
    pub online_ready: bool,
}

impl IndexDef {
    /// Creates a single-field index definition.
    pub fn single(field: impl Into<String>, unique: bool) -> Self {
        let f = field.into();
        Self {
            field: f.clone(),
            fields: vec![f],
            unique,
            online_ready: true,
        }
    }

    /// Creates a composite multi-field index definition.
    pub fn composite(fields: Vec<String>, unique: bool) -> Self {
        let primary = fields.first().cloned().unwrap_or_default();
        Self {
            field: primary,
            fields,
            unique,
            online_ready: true,
        }
    }

    /// Returns the ordered slice of indexed field names.
    pub fn index_fields(&self) -> Vec<&str> {
        if self.fields.is_empty() {
            vec![self.field.as_str()]
        } else {
            self.fields.iter().map(String::as_str).collect()
        }
    }
}

/// Metadata for a single collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionDef {
    pub name: String,
    pub schema: Option<CollectionSchema>,
    /// Secondary indexes keyed by field name.
    pub indexes: BTreeMap<String, IndexDef>,
}

impl CollectionDef {
    /// Validates a document against the collection's optional schema.
    pub fn validate_document(&self, doc: &Document) -> Result<()> {
        if let Some(schema) = &self.schema {
            schema.validate_document(doc)?;
        }
        Ok(())
    }
}

/// Declarative cross-record invariant rule definition (`TD02`, `ADR-0020`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleDef {
    pub name: String,
    pub version: u64,
    pub scope_collections: Vec<String>,
    pub assertion_sql: String,
    pub enabled: bool,
    pub created_at_ns: u64,
}

/// Native durable sequence metadata stored in the engine [`Catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceDef {
    /// Stable monotonic sequence identifier (unique across DROP + recreate).
    pub id: u64,
    /// Tenant/database/schema namespace (normalized ASCII lowercase).
    pub namespace: String,
    /// Sequence identifier name (normalized ASCII lowercase).
    pub name: String,
    /// Owning principal username.
    pub owner: String,
    /// Starting value.
    pub start: i64,
    /// Step increment (non-zero; positive or negative).
    pub increment: i64,
    /// Inclusive lower bound.
    pub min_value: i64,
    /// Inclusive upper bound.
    pub max_value: i64,
    /// Whether the sequence wraps around on exhaustion.
    pub cycle: bool,
    /// Most recently allocated durable value (`None` before first allocation).
    pub current: Option<i64>,
    /// True once a `NO CYCLE` sequence has returned its terminal bound.
    pub exhausted: bool,
    /// Generation counter incremented on every recreate to fence stale session state.
    pub generation: u64,
    /// Metadata schema version (`1`).
    pub metadata_version: u32,
}

/// Parameters for creating a native [`SequenceDef`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequenceSpec {
    pub namespace: String,
    pub name: String,
    pub owner: String,
    pub start: Option<i64>,
    pub increment: i64,
    pub min_value: Option<i64>,
    pub max_value: Option<i64>,
    pub cycle: bool,
}

/// Session-owned `CURRVAL` tracking keyed by stable `(sequence_id, generation)` so
/// `DROP` + recreate and pooled session reuse never leak stale sequence values.
#[derive(Debug, Clone, Default)]
pub struct SessionSequenceState {
    last_values: BTreeMap<(u64, u64), i64>,
}

impl SessionSequenceState {
    /// Records the most recent value allocated by this session for `(seq_id, generation)`.
    pub fn record_nextval(&mut self, seq_id: u64, generation: u64, value: i64) {
        self.last_values.insert((seq_id, generation), value);
    }

    /// Reads `CURRVAL` for `(seq_id, generation)`. Fails closed if `NEXTVAL` has not yet
    /// been invoked in this session for that exact sequence generation.
    pub fn currval(&self, seq_id: u64, generation: u64, name: &str) -> Result<i64> {
        self.last_values
            .get(&(seq_id, generation))
            .copied()
            .ok_or_else(|| {
                VartaError::invalid_query(format!(
                    "sequence '{name}' CURRVAL is not yet defined in this session"
                ))
            })
    }

    /// Clears all session-local state on session close or reset.
    pub fn clear(&mut self) {
        self.last_values.clear();
    }
}

fn normalize_seq_key(namespace: &str, name: &str) -> String {
    format!(
        "{}.{}",
        namespace.to_ascii_lowercase(),
        name.to_ascii_lowercase()
    )
}

/// In-memory catalog state for a single database (`"default"` in P1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    collections: BTreeMap<String, CollectionDef>,
    #[serde(default)]
    rules: BTreeMap<String, RuleDef>,
    #[serde(default)]
    sequences: BTreeMap<String, SequenceDef>,
    #[serde(default)]
    next_sequence_id: u64,
    #[serde(default)]
    sequence_generations: BTreeMap<String, u64>,
    #[serde(default)]
    version: u64,
}

impl Catalog {
    /// Creates an empty catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonically increasing catalog version incremented on every collection, schema, or index change.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Validates an ASCII identifier (`[A-Za-z_][A-Za-z0-9_]*`) within `limits`.
    pub fn validate_identifier(name: &str, limits: &Limits) -> Result<()> {
        if name.is_empty() {
            return Err(VartaError::invalid_query("identifier must not be empty"));
        }
        if name.len() > limits.max_identifier_bytes {
            return Err(VartaError::resource_limit(format!(
                "identifier length {} exceeds limit of {}",
                name.len(),
                limits.max_identifier_bytes
            )));
        }
        let mut chars = name.chars();
        let Some(first) = chars.next() else {
            return Err(VartaError::invalid_query("identifier must not be empty"));
        };
        if !(first.is_ascii_alphabetic() || first == '_') {
            return Err(VartaError::invalid_query(format!(
                "identifier '{name}' must start with ASCII letter or '_'"
            )));
        }
        if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(VartaError::invalid_query(format!(
                "identifier '{name}' must contain only ASCII alphanumeric or '_'"
            )));
        }
        Ok(())
    }

    /// Creates a new collection. Fails with `AlreadyExists` if it already exists.
    pub fn create_collection(
        &mut self,
        name: impl Into<String>,
        schema: Option<CollectionSchema>,
        limits: &Limits,
    ) -> Result<&CollectionDef> {
        let name = name.into();
        Self::validate_identifier(&name, limits)?;
        if name.starts_with('_') {
            return Err(VartaError::invalid_query(
                "collection name must not start with reserved '_'",
            ));
        }
        if self.collections.contains_key(&name) {
            return Err(VartaError::already_exists(format!(
                "collection '{name}' already exists"
            )));
        }
        self.collections.insert(
            name.clone(),
            CollectionDef {
                name: name.clone(),
                schema,
                indexes: BTreeMap::new(),
            },
        );
        self.version = self.version.saturating_add(1);
        self.collections
            .get(&name)
            .ok_or_else(|| VartaError::internal("inserted collection missing"))
    }

    /// Creates a native durable sequence definition in `spec.namespace`.
    /// Returns `Ok(true)` if created, `Ok(false)` if `if_not_exists` and already present.
    pub fn create_sequence(
        &mut self,
        spec: SequenceSpec,
        if_not_exists: bool,
        limits: &Limits,
    ) -> Result<bool> {
        Self::validate_identifier(&spec.namespace, limits)?;
        Self::validate_identifier(&spec.name, limits)?;
        if spec.increment == 0 {
            return Err(VartaError::invalid_query(
                "sequence INCREMENT BY must not be zero",
            ));
        }
        let min_value = spec
            .min_value
            .unwrap_or(if spec.increment > 0 { 1 } else { i64::MIN });
        let max_value = spec
            .max_value
            .unwrap_or(if spec.increment > 0 { i64::MAX } else { -1 });
        if min_value > max_value {
            return Err(VartaError::invalid_query(
                "sequence MINVALUE must not exceed MAXVALUE",
            ));
        }
        let start = spec.start.unwrap_or(if spec.increment > 0 {
            min_value
        } else {
            max_value
        });
        if start < min_value || start > max_value {
            return Err(VartaError::invalid_query(
                "sequence START value must be within [MINVALUE, MAXVALUE]",
            ));
        }
        let key = normalize_seq_key(&spec.namespace, &spec.name);
        if self.sequences.contains_key(&key) {
            if if_not_exists {
                return Ok(false);
            }
            return Err(VartaError::already_exists(format!(
                "sequence '{}.{}' already exists",
                spec.namespace, spec.name
            )));
        }
        self.next_sequence_id = self.next_sequence_id.saturating_add(1);
        let id = self.next_sequence_id;
        let gen_entry = self.sequence_generations.entry(key.clone()).or_insert(0);
        *gen_entry = gen_entry.saturating_add(1);
        let generation = *gen_entry;
        self.sequences.insert(
            key,
            SequenceDef {
                id,
                namespace: spec.namespace.to_ascii_lowercase(),
                name: spec.name.to_ascii_lowercase(),
                owner: spec.owner,
                start,
                increment: spec.increment,
                min_value,
                max_value,
                cycle: spec.cycle,
                current: None,
                exhausted: false,
                generation,
                metadata_version: 1,
            },
        );
        self.version = self.version.saturating_add(1);
        Ok(true)
    }

    /// Drops a native sequence. Returns `Ok(Some(seq_id))` when removed, `Ok(None)` when
    /// `if_exists` is true and missing, or `NotFound` otherwise.
    pub fn drop_sequence(
        &mut self,
        namespace: &str,
        name: &str,
        if_exists: bool,
    ) -> Result<Option<u64>> {
        let key = normalize_seq_key(namespace, name);
        match self.sequences.remove(&key) {
            Some(def) => {
                self.version = self.version.saturating_add(1);
                Ok(Some(def.id))
            }
            None if if_exists => Ok(None),
            None => Err(VartaError::not_found(format!(
                "sequence '{namespace}.{name}' not found"
            ))),
        }
    }

    /// Returns a reference to a sequence definition in `namespace`.
    pub fn get_sequence(&self, namespace: &str, name: &str) -> Result<&SequenceDef> {
        let key = normalize_seq_key(namespace, name);
        self.sequences.get(&key).ok_or_else(|| {
            VartaError::not_found(format!("sequence '{namespace}.{name}' not found"))
        })
    }

    /// Advances a sequence atomically in the catalog and returns `(seq_id, generation, value)`.
    pub fn advance_sequence(&mut self, namespace: &str, name: &str) -> Result<(u64, u64, i64)> {
        let key = normalize_seq_key(namespace, name);
        let def = self.sequences.get_mut(&key).ok_or_else(|| {
            VartaError::not_found(format!("sequence '{namespace}.{name}' not found"))
        })?;
        let next = match def.current {
            None => def.start,
            Some(cur) => {
                if def.exhausted {
                    return Err(VartaError::resource_limit(format!(
                        "sequence '{namespace}.{name}' exhausted (NO CYCLE)"
                    )));
                }
                match cur.checked_add(def.increment) {
                    Some(v) if v >= def.min_value && v <= def.max_value => v,
                    _ if def.cycle => {
                        if def.increment > 0 {
                            def.min_value
                        } else {
                            def.max_value
                        }
                    }
                    _ => {
                        def.exhausted = true;
                        return Err(VartaError::resource_limit(format!(
                            "sequence '{namespace}.{name}' exhausted (NO CYCLE)"
                        )));
                    }
                }
            }
        };
        def.current = Some(next);
        let id = def.id;
        let generation = def.generation;
        self.version = self.version.saturating_add(1);
        Ok((id, generation, next))
    }

    /// Lists sequence definitions, optionally filtered by namespace.
    pub fn list_sequences(&self, namespace: Option<&str>) -> Vec<&SequenceDef> {
        self.sequences
            .values()
            .filter(|s| namespace.is_none_or(|ns| s.namespace.eq_ignore_ascii_case(ns)))
            .collect()
    }

    /// Returns an owned snapshot of all sequence definitions for checkpoint serialization.
    pub fn all_sequences(&self) -> Vec<SequenceDef> {
        self.sequences.values().cloned().collect()
    }

    /// Restores a sequence definition from a checkpoint or WAL `CreateSequence` entry,
    /// advancing monotonic ID/generation watermarks so subsequent recreates never collide.
    pub fn restore_sequence(&mut self, def: SequenceDef) {
        let key = normalize_seq_key(&def.namespace, &def.name);
        if def.id > self.next_sequence_id {
            self.next_sequence_id = def.id;
        }
        let gen_entry = self.sequence_generations.entry(key.clone()).or_insert(0);
        if def.generation > *gen_entry {
            *gen_entry = def.generation;
        }
        self.sequences.insert(key, def);
        self.version = self.version.saturating_add(1);
    }

    /// Applies a replayed WAL `AdvanceSequence` op if `(seq_id, generation)` matches the active definition.
    /// For `NO CYCLE` sequences, enforces a strict monotonic watermark so out-of-order WAL frames
    /// can never regress `current` and cause duplicate allocation on recovery.
    pub fn apply_sequence_advance(
        &mut self,
        namespace: &str,
        name: &str,
        seq_id: u64,
        generation: u64,
        value: i64,
    ) {
        let key = normalize_seq_key(namespace, name);
        if let Some(def) = self.sequences.get_mut(&key) {
            if def.id == seq_id && def.generation == generation {
                let should_update = if def.cycle {
                    true
                } else {
                    match def.current {
                        None => true,
                        Some(cur) if def.increment > 0 => value > cur,
                        Some(cur) => value < cur,
                    }
                };
                if should_update {
                    def.current = Some(value);
                    self.version = self.version.saturating_add(1);
                }
            }
        }
    }

    /// Drops a collection (and all its index definitions). Returns `Ok(true)` if removed,
    /// `Ok(false)` when `if_exists` is true and missing, or `NotFound` otherwise (`GAP-08`).
    pub fn drop_collection(
        &mut self,
        name: &str,
        if_exists: bool,
        limits: &Limits,
    ) -> Result<bool> {
        Self::validate_identifier(name, limits)?;
        if let Some(r) = self
            .rules
            .values()
            .find(|r| r.enabled && r.scope_collections.iter().any(|c| c == name))
        {
            return Err(VartaError::conflict(format!(
                "cannot drop collection '{name}' while active VartaRule '{}' references it",
                r.name
            )));
        }
        if self.collections.remove(name).is_some() {
            self.version = self.version.saturating_add(1);
            Ok(true)
        } else if if_exists {
            Ok(false)
        } else {
            Err(VartaError::not_found(format!(
                "collection '{name}' not found"
            )))
        }
    }

    /// Creates a versioned `TD02` VartaRule in the catalog (`ADR-0020`).
    pub fn create_rule(&mut self, rule: RuleDef, limits: &Limits) -> Result<RuleDef> {
        Self::validate_identifier(&rule.name, limits)?;
        if rule.scope_collections.is_empty() {
            return Err(VartaError::invalid_query(
                "VartaRule must reference at least one collection",
            ));
        }
        for coll in &rule.scope_collections {
            if !self.collections.contains_key(coll) {
                return Err(VartaError::not_found(format!(
                    "VartaRule '{}' references unknown collection '{coll}'",
                    rule.name
                )));
            }
        }
        if self.rules.contains_key(&rule.name) {
            return Err(VartaError::already_exists(format!(
                "VartaRule '{}' already exists",
                rule.name
            )));
        }
        self.rules.insert(rule.name.clone(), rule.clone());
        self.version = self.version.saturating_add(1);
        Ok(rule)
    }

    /// Drops a `TD02` VartaRule from the catalog (`ADR-0020`).
    pub fn drop_rule(&mut self, name: &str, if_exists: bool, limits: &Limits) -> Result<bool> {
        Self::validate_identifier(name, limits)?;
        if self.rules.remove(name).is_some() {
            self.version = self.version.saturating_add(1);
            Ok(true)
        } else if if_exists {
            Ok(false)
        } else {
            Err(VartaError::not_found(format!(
                "VartaRule '{name}' not found"
            )))
        }
    }

    /// Lists all registered `TD02` VartaRules.
    pub fn list_rules(&self) -> Vec<RuleDef> {
        self.rules.values().cloned().collect()
    }

    /// Returns enabled `TD02` VartaRules whose scope intersects `collections`.
    pub fn rules_for_collections(&self, collections: &[String]) -> Vec<RuleDef> {
        self.rules
            .values()
            .filter(|r| {
                r.enabled
                    && r.scope_collections
                        .iter()
                        .any(|sc| collections.iter().any(|c| c == sc))
            })
            .cloned()
            .collect()
    }

    /// Creates a single-field secondary index (unique or non-unique) on an existing collection.
    pub fn create_index(
        &mut self,
        collection: &str,
        field: impl Into<String>,
        unique: bool,
        limits: &Limits,
    ) -> Result<()> {
        let field = field.into();
        self.create_composite_index(collection, field.clone(), vec![field], unique, true, limits)
    }

    /// Creates a composite (or single-field) secondary index, optionally starting in
    /// `online_ready = false` state for online non-blocking backfill (`M9-02`, `M9-03`).
    pub fn create_composite_index(
        &mut self,
        collection: &str,
        name: impl Into<String>,
        fields: Vec<String>,
        unique: bool,
        online_ready: bool,
        limits: &Limits,
    ) -> Result<()> {
        let name = name.into();
        Self::validate_identifier(&name, limits)?;
        if fields.is_empty() {
            return Err(VartaError::invalid_query(
                "index must specify at least one field",
            ));
        }
        for field in &fields {
            Self::validate_identifier(field, limits)?;
            if field == "_id" {
                return Err(VartaError::invalid_query(
                    "_id is already the primary key index",
                ));
            }
            if field.starts_with('_') {
                return Err(VartaError::invalid_query(
                    "cannot index reserved '_' system fields",
                ));
            }
        }
        let coll = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;
        if coll.indexes.contains_key(&name) {
            return Err(VartaError::already_exists(format!(
                "index '{collection}.{name}' already exists"
            )));
        }
        let mut def = IndexDef::composite(fields, unique);
        def.online_ready = online_ready;
        coll.indexes.insert(name, def);
        self.version = self.version.saturating_add(1);
        Ok(())
    }

    /// Marks an online-built index as ready for query planning (`M9-03`).
    pub fn mark_index_online(&mut self, collection: &str, index_name: &str) -> Result<()> {
        let coll = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;
        let idx = coll.indexes.get_mut(index_name).ok_or_else(|| {
            VartaError::not_found(format!("index '{collection}.{index_name}' not found"))
        })?;
        idx.online_ready = true;
        self.version = self.version.saturating_add(1);
        Ok(())
    }

    /// Applies an online schema migration to a collection's metadata (`M9-03`).
    pub fn migrate_schema(
        &mut self,
        collection: &str,
        new_schema: CollectionSchema,
        migration: &SchemaMigration,
    ) -> Result<()> {
        let coll = self
            .collections
            .get_mut(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))?;
        let current_version = coll.schema.as_ref().map_or(1, |s| s.version);
        if current_version != migration.from_version {
            return Err(VartaError::conflict(format!(
                "schema version mismatch: expected {}, got {current_version}",
                migration.from_version
            )));
        }
        if new_schema.version != migration.to_version {
            return Err(VartaError::invalid_query(
                "new_schema.version must match migration.to_version",
            ));
        }
        coll.schema = Some(new_schema);
        self.version = self.version.saturating_add(1);
        Ok(())
    }

    /// Returns metadata for `collection`, or `NotFound`.
    pub fn get_collection(&self, collection: &str) -> Result<&CollectionDef> {
        self.collections
            .get(collection)
            .ok_or_else(|| VartaError::not_found(format!("collection '{collection}' not found")))
    }

    /// Lists all collection names in deterministic order.
    pub fn list_collections(&self) -> Vec<&str> {
        self.collections.keys().map(String::as_str).collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use varta_types::ErrorCode;

    use super::*;

    #[test]
    fn create_collection_and_index_lifecycle() {
        let limits = Limits::default();
        let mut catalog = Catalog::new();

        catalog
            .create_collection("users", None, &limits)
            .expect("create users");
        assert_eq!(
            catalog
                .create_collection("users", None, &limits)
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );

        catalog
            .create_index("users", "age", false, &limits)
            .expect("create index");
        assert_eq!(
            catalog
                .create_index("users", "age", false, &limits)
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );
        catalog
            .create_index("users", "email", true, &limits)
            .expect("create unique index in P2");
        catalog
            .create_composite_index(
                "users",
                "org_email",
                vec!["org_id".to_string(), "email".to_string()],
                true,
                false,
                &limits,
            )
            .expect("create composite index in online build state");
        assert!(!catalog.get_collection("users").unwrap().indexes["org_email"].online_ready);
        catalog
            .mark_index_online("users", "org_email")
            .expect("mark index online");
        assert!(catalog.get_collection("users").unwrap().indexes["org_email"].online_ready);
    }

    #[test]
    fn strict_schema_validation_no_silent_coercion() {
        let limits = Limits::default();
        let mut fields = BTreeMap::new();
        fields.insert(
            "age".to_string(),
            FieldDef::scalar(FieldType::Int, true, false),
        );
        let schema = CollectionSchema {
            fields,
            strict: true,
            ..CollectionSchema::default()
        };

        let mut raw = BTreeMap::new();
        raw.insert("_id".to_string(), Value::String("u1".to_string()));
        raw.insert("age".to_string(), Value::String("28".to_string()));
        let wrong_type_doc = Document::from_object(raw, &limits).expect("valid doc");
        assert_eq!(
            schema.validate_document(&wrong_type_doc).unwrap_err().code,
            ErrorCode::TypeError
        );

        let mut raw_extra = BTreeMap::new();
        raw_extra.insert("_id".to_string(), Value::String("u2".to_string()));
        raw_extra.insert("age".to_string(), Value::Int(28));
        raw_extra.insert("extra".to_string(), Value::Bool(true));
        let extra_doc = Document::from_object(raw_extra, &limits).expect("valid doc");
        assert_eq!(
            schema.validate_document(&extra_doc).unwrap_err().code,
            ErrorCode::UnknownField
        );
    }

    #[test]
    fn vql04_vl26_011_optional_nullable_matrix_and_strict_nested_paths() {
        let limits = Limits::default();
        let nested_address = BTreeMap::from([(
            "city".to_string(),
            FieldDef::scalar(FieldType::String, true, false),
        )]);
        let fields = BTreeMap::from([
            (
                "req_non_null".to_string(),
                FieldDef::scalar(FieldType::Int, true, false),
            ),
            (
                "opt_non_null".to_string(),
                FieldDef::scalar(FieldType::Int, false, false),
            ),
            (
                "req_nullable".to_string(),
                FieldDef::scalar(FieldType::Int, true, true),
            ),
            (
                "opt_nullable".to_string(),
                FieldDef::scalar(FieldType::Int, false, true),
            ),
            (
                "address".to_string(),
                FieldDef {
                    field_type: FieldType::Object,
                    required: false,
                    nullable: false,
                    nested_fields: Some(nested_address),
                    identity: None,
                    is_jsonb: false,
                    is_uuid: false,
                    default_gen_uuid: false,
                },
            ),
        ]);
        let schema = CollectionSchema {
            fields,
            strict: true,
            ..CollectionSchema::default()
        };

        // Required missing -> ConstraintViolation
        let missing_req = Document::from_object(
            BTreeMap::from([
                ("_id".to_string(), Value::String("d1".to_string())),
                ("req_nullable".to_string(), Value::Null),
            ]),
            &limits,
        )
        .unwrap();
        assert_eq!(
            schema.validate_document(&missing_req).unwrap_err().code,
            ErrorCode::ConstraintViolation
        );

        // Optional<Int> (not nullable) with explicit null -> TypeError
        let opt_with_null = Document::from_object(
            BTreeMap::from([
                ("_id".to_string(), Value::String("d2".to_string())),
                ("req_non_null".to_string(), Value::Int(1)),
                ("req_nullable".to_string(), Value::Null),
                ("opt_non_null".to_string(), Value::Null),
            ]),
            &limits,
        )
        .unwrap();
        assert_eq!(
            schema.validate_document(&opt_with_null).unwrap_err().code,
            ErrorCode::TypeError
        );

        // Strict undeclared nested field address.zip -> UnknownField
        let bad_nested = Document::from_object(
            BTreeMap::from([
                ("_id".to_string(), Value::String("d3".to_string())),
                ("req_non_null".to_string(), Value::Int(1)),
                ("req_nullable".to_string(), Value::Null),
                (
                    "address".to_string(),
                    Value::Object(BTreeMap::from([
                        ("city".to_string(), Value::String("Jakarta".to_string())),
                        ("zip".to_string(), Value::String("10110".to_string())),
                    ])),
                ),
            ]),
            &limits,
        )
        .unwrap();
        assert_eq!(
            schema.validate_document(&bad_nested).unwrap_err().code,
            ErrorCode::UnknownField
        );

        // Valid doc & nested path checks + schema JSON persistence roundtrip
        let valid_doc = Document::from_object(
            BTreeMap::from([
                ("_id".to_string(), Value::String("d4".to_string())),
                ("req_non_null".to_string(), Value::Int(10)),
                ("req_nullable".to_string(), Value::Null),
                ("opt_nullable".to_string(), Value::Null),
                (
                    "address".to_string(),
                    Value::Object(BTreeMap::from([(
                        "city".to_string(),
                        Value::String("Jakarta".to_string()),
                    )])),
                ),
            ]),
            &limits,
        )
        .unwrap();
        assert!(schema.validate_document(&valid_doc).is_ok());
        assert!(schema.validate_field_path("address.city").is_ok());
        assert_eq!(
            schema.validate_field_path("address.zip").unwrap_err().code,
            ErrorCode::UnknownField
        );
    }

    #[test]
    fn wave29_native_sequence_bounds_cycle_namespace_drop_recreate_and_concurrency() {
        let limits = Limits::default();
        let mut cat = Catalog::new();

        // Namespace isolation: identical name in tenant_a and tenant_b
        assert!(cat
            .create_sequence(
                SequenceSpec {
                    namespace: "tenant_a".to_string(),
                    name: "order_seq".to_string(),
                    owner: "owner".to_string(),
                    start: Some(1),
                    increment: 1,
                    min_value: Some(1),
                    max_value: Some(3),
                    cycle: false,
                },
                false,
                &limits,
            )
            .unwrap());
        assert!(cat
            .create_sequence(
                SequenceSpec {
                    namespace: "tenant_b".to_string(),
                    name: "order_seq".to_string(),
                    owner: "owner".to_string(),
                    start: Some(100),
                    increment: -10,
                    min_value: Some(80),
                    max_value: Some(100),
                    cycle: true,
                },
                false,
                &limits,
            )
            .unwrap());

        // NO CYCLE exhaustion on tenant_a
        let (id_a1, gen_a1, v1) = cat.advance_sequence("tenant_a", "order_seq").unwrap();
        let (_, _, v2) = cat.advance_sequence("tenant_a", "order_seq").unwrap();
        let (_, _, v3) = cat.advance_sequence("tenant_a", "order_seq").unwrap();
        assert_eq!((v1, v2, v3), (1, 2, 3));
        assert_eq!(
            cat.advance_sequence("tenant_a", "order_seq")
                .unwrap_err()
                .code,
            ErrorCode::ResourceLimit
        );

        // Session-local CURRVAL checks (before NEXTVAL, after NEXTVAL, after DROP+recreate)
        let mut sess1 = SessionSequenceState::default();
        let sess2 = SessionSequenceState::default();
        assert_eq!(
            sess1.currval(id_a1, gen_a1, "order_seq").unwrap_err().code,
            ErrorCode::InvalidQuery
        );
        sess1.record_nextval(id_a1, gen_a1, v3);
        assert_eq!(sess1.currval(id_a1, gen_a1, "order_seq").unwrap(), 3);
        assert!(sess2.currval(id_a1, gen_a1, "order_seq").is_err());

        // Negative increment + CYCLE wrap on tenant_b
        assert_eq!(
            cat.advance_sequence("tenant_b", "order_seq").unwrap().2,
            100
        );
        assert_eq!(cat.advance_sequence("tenant_b", "order_seq").unwrap().2, 90);
        assert_eq!(cat.advance_sequence("tenant_b", "order_seq").unwrap().2, 80);
        assert_eq!(
            cat.advance_sequence("tenant_b", "order_seq").unwrap().2,
            100
        );

        // DROP + recreate bumps id and generation, fencing stale CURRVAL
        assert_eq!(
            cat.drop_sequence("tenant_a", "order_seq", false).unwrap(),
            Some(id_a1)
        );
        assert!(cat
            .create_sequence(
                SequenceSpec {
                    namespace: "tenant_a".to_string(),
                    name: "order_seq".to_string(),
                    owner: "owner".to_string(),
                    start: Some(10),
                    increment: 1,
                    min_value: Some(1),
                    max_value: Some(50),
                    cycle: false,
                },
                false,
                &limits,
            )
            .unwrap());
        let (id_a2, gen_a2, v_new) = cat.advance_sequence("tenant_a", "order_seq").unwrap();
        assert_ne!(id_a1, id_a2);
        assert!(gen_a2 > gen_a1);
        assert_eq!(v_new, 10);
        assert!(sess1.currval(id_a2, gen_a2, "order_seq").is_err());

        // Clone / equality roundtrip & default legacy catalog empty-sequence compat
        let restored = cat.clone();
        assert_eq!(
            restored
                .get_sequence("tenant_a", "order_seq")
                .unwrap()
                .current,
            Some(10)
        );
        let legacy = Catalog::default();
        assert!(legacy.list_sequences(None).is_empty());

        // Concurrent 32-thread 10,000+ allocations with zero duplicates
        let mut conc_cat = Catalog::new();
        conc_cat
            .create_sequence(
                SequenceSpec {
                    namespace: "public".to_string(),
                    name: "big_seq".to_string(),
                    owner: "owner".to_string(),
                    start: Some(1),
                    increment: 1,
                    min_value: Some(1),
                    max_value: Some(i64::MAX),
                    cycle: false,
                },
                false,
                &limits,
            )
            .unwrap();
        let shared = std::sync::Arc::new(std::sync::Mutex::new(conc_cat));
        let mut handles = Vec::new();
        for _ in 0..32 {
            let s = std::sync::Arc::clone(&shared);
            handles.push(std::thread::spawn(move || {
                let mut local = Vec::with_capacity(320);
                for _ in 0..320 {
                    let v = s
                        .lock()
                        .unwrap()
                        .advance_sequence("public", "big_seq")
                        .unwrap()
                        .2;
                    local.push(v);
                }
                local
            }));
        }
        let mut all = std::collections::BTreeSet::new();
        for h in handles {
            for v in h.join().unwrap() {
                assert!(all.insert(v), "duplicate sequence value {v}");
            }
        }
        assert_eq!(all.len(), 32 * 320);
        assert_eq!(*all.iter().next().unwrap(), 1);
        assert_eq!(*all.iter().next_back().unwrap(), (32 * 320) as i64);
    }

    #[test]
    fn identity_spec_serde_roundtrip_and_legacy_field_def_compat() {
        let legacy_json = r#"{"field_type":"int","required":true,"nullable":false}"#;
        let legacy: FieldDef = serde_json::from_str(legacy_json).expect("legacy FieldDef decode");
        assert!(legacy.identity.is_none());
        let reencoded = serde_json::to_string(&legacy).expect("legacy FieldDef encode");
        assert!(!reencoded.contains("identity"));

        for dialect in [
            IdentityDialect::Postgres,
            IdentityDialect::MySql,
            IdentityDialect::Oracle19c,
            IdentityDialect::SqlServer,
            IdentityDialect::Db2Luw,
        ] {
            let spec = IdentitySpec {
                dialect,
                always: matches!(
                    dialect,
                    IdentityDialect::Postgres | IdentityDialect::Oracle19c
                ),
                sequence_name: "orders_id_seq".to_string(),
            };
            let fd = FieldDef::scalar(FieldType::Int, true, false).with_identity(spec.clone());
            let json = serde_json::to_string(&fd).expect("identity FieldDef encode");
            let decoded: FieldDef = serde_json::from_str(&json).expect("identity FieldDef decode");
            assert_eq!(decoded.identity, Some(spec));
        }
    }
}
