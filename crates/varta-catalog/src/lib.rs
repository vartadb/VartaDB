//! Collection metadata, optional schemas, and index definitions for VartaDB.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use varta_types::{Decimal, Document, FieldType, Limits, Result, Value, VartaError};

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

/// Definition of a single field in an optional collection schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldDef {
    pub field_type: FieldType,
    pub required: bool,
    pub nullable: bool,
    /// Optional nested schema when `field_type == FieldType::Object` (`LS05`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nested_fields: Option<BTreeMap<String, FieldDef>>,
}

impl FieldDef {
    /// Constructs a scalar/untyped [`FieldDef`] with `nested_fields: None`.
    pub fn scalar(field_type: FieldType, required: bool, nullable: bool) -> Self {
        Self {
            field_type,
            required,
            nullable,
            nested_fields: None,
        }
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
        validate_object_fields(&self.fields, &doc.fields, self.strict, "")?;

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
                                return Err(VartaError::invalid_query(format!(
                                    "field '{field}' must not be empty"
                                )));
                            }
                        }
                    }
                    FieldConstraint::IntRange { min, max } => {
                        if let Value::Int(v) = val {
                            if min.is_some_and(|m| *v < m) || max.is_some_and(|m| *v > m) {
                                return Err(VartaError::invalid_query(format!(
                                    "field '{field}' value {v} out of allowed range"
                                )));
                            }
                        }
                    }
                    FieldConstraint::DecimalRange { min, max } => {
                        if let Value::Decimal(v) = val {
                            if min.is_some_and(|m| *v < m) || max.is_some_and(|m| *v > m) {
                                return Err(VartaError::invalid_query(format!(
                                    "field '{field}' decimal value {v} out of allowed range"
                                )));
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

fn validate_object_fields(
    schema_fields: &BTreeMap<String, FieldDef>,
    obj: &BTreeMap<String, Value>,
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
                if val.field_type() != def.field_type {
                    return Err(VartaError::type_error(format!(
                        "field '{qualified}' expects {:?}, got {:?}",
                        def.field_type,
                        val.field_type()
                    )));
                }
                if let (Value::Object(nested_obj), Some(nested_schema)) =
                    (val, def.nested_fields.as_ref())
                {
                    validate_object_fields(nested_schema, nested_obj, strict, &qualified)?;
                }
            }
        }
    }

    if strict {
        for key in obj.keys() {
            if !schema_fields.contains_key(key) {
                let qualified = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                return Err(VartaError::unknown_field(format!(
                    "unknown field '{qualified}' rejected in strict schema mode"
                )));
            }
        }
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
                    if !matches!(val, Value::Null) && val.field_type() != def.field_type {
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

/// In-memory catalog state for a single database (`"default"` in P1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Catalog {
    collections: BTreeMap<String, CollectionDef>,
    #[serde(default)]
    rules: BTreeMap<String, RuleDef>,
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
}
