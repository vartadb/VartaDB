//! Typed document values, record identifiers, total ordering keys, and validation.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{Result, VartaError};
use crate::limits::Limits;

/// A finite 64-bit IEEE-754 floating-point number (`NaN` and `±Infinity` are forbidden).
/// `-0.0` is normalized to `+0.0` so equality, hashing, and total ordering are consistent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct FiniteF64(f64);

impl FiniteF64 {
    /// Constructs a [`FiniteF64`], rejecting `NaN` and infinite values.
    pub fn new(val: f64) -> Result<Self> {
        if !val.is_finite() {
            return Err(VartaError::type_error(
                "float value must be finite (NaN and Infinity are forbidden)",
            ));
        }
        let normalized = if val == 0.0 { 0.0 } else { val };
        Ok(Self(normalized))
    }

    /// Returns the underlying `f64`.
    pub fn get(self) -> f64 {
        self.0
    }
}

impl PartialEq for FiniteF64 {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for FiniteF64 {}

impl Hash for FiniteF64 {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl PartialOrd for FiniteF64 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FiniteF64 {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Fixed-point base-10 decimal value (`mantissa * 10^(-scale)`), normalized so trailing
/// fractional zeros are stripped (`1.50 == 1.5`). Maximum scale is 38.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Decimal {
    mantissa: i128,
    scale: u8,
}

impl Decimal {
    /// Maximum supported decimal scale.
    pub const MAX_SCALE: u8 = 38;

    /// Constructs a normalized [`Decimal`] from `mantissa` and `scale`.
    pub fn new(mut mantissa: i128, mut scale: u8) -> Result<Self> {
        if scale > Self::MAX_SCALE {
            return Err(VartaError::type_error(format!(
                "decimal scale {scale} exceeds max scale {}",
                Self::MAX_SCALE
            )));
        }
        if mantissa == 0 {
            return Ok(Self {
                mantissa: 0,
                scale: 0,
            });
        }
        while scale > 0 && mantissa % 10 == 0 {
            mantissa /= 10;
            scale -= 1;
        }
        Ok(Self { mantissa, scale })
    }

    /// Parses a base-10 decimal string (e.g., `"123.45"`, `"-0.50"`, `"42"`).
    pub fn parse(input: &str) -> Result<Self> {
        let s = input.trim();
        if s.is_empty() {
            return Err(VartaError::type_error("decimal string must not be empty"));
        }
        let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else if let Some(r) = s.strip_prefix('+') {
            (false, r)
        } else {
            (false, s)
        };
        let (int_part, frac_part) = match rest.split_once('.') {
            Some((a, b)) => (a, b),
            None => (rest, ""),
        };
        if (int_part.is_empty() && frac_part.is_empty())
            || !int_part.bytes().all(|b| b.is_ascii_digit())
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(VartaError::type_error(format!("invalid decimal '{input}'")));
        }
        let scale = u8::try_from(frac_part.len())
            .map_err(|_| VartaError::type_error("decimal scale overflows u8"))?;
        if scale > Self::MAX_SCALE {
            return Err(VartaError::type_error(format!(
                "decimal scale {scale} exceeds max scale {}",
                Self::MAX_SCALE
            )));
        }
        let mut combined = String::with_capacity(int_part.len() + frac_part.len());
        combined.push_str(int_part);
        combined.push_str(frac_part);
        let mag: i128 = combined
            .parse()
            .map_err(|_| VartaError::type_error(format!("decimal '{input}' out of i128 range")))?;
        let mantissa = if neg {
            mag.checked_neg().ok_or_else(|| {
                VartaError::type_error(format!("decimal '{input}' overflows i128"))
            })?
        } else {
            mag
        };
        Self::new(mantissa, scale)
    }

    /// Returns the normalized mantissa.
    pub fn mantissa(self) -> i128 {
        self.mantissa
    }

    /// Returns the normalized scale (`0..=38`).
    pub fn scale(self) -> u8 {
        self.scale
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.scale == 0 {
            return write!(f, "{}", self.mantissa);
        }
        let neg = self.mantissa < 0;
        let abs_str = self.mantissa.unsigned_abs().to_string();
        let scale = usize::from(self.scale);
        if neg {
            f.write_str("-")?;
        }
        if abs_str.len() <= scale {
            f.write_str("0.")?;
            for _ in 0..(scale - abs_str.len()) {
                f.write_str("0")?;
            }
            f.write_str(&abs_str)
        } else {
            let split = abs_str.len() - scale;
            write!(f, "{}.{}", &abs_str[..split], &abs_str[split..])
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        if self.scale == other.scale {
            return self.mantissa.cmp(&other.mantissa);
        }
        let max_scale = self.scale.max(other.scale);
        let a_shift = u32::from(max_scale - self.scale);
        let b_shift = u32::from(max_scale - other.scale);
        if let (Some(a_pow), Some(b_pow)) =
            (10i128.checked_pow(a_shift), 10i128.checked_pow(b_shift))
        {
            if let (Some(a_scaled), Some(b_scaled)) = (
                self.mantissa.checked_mul(a_pow),
                other.mantissa.checked_mul(b_pow),
            ) {
                return a_scaled.cmp(&b_scaled);
            }
        }
        // Fallback when scaling overflows i128: compare sign, then integer part, then fraction.
        self.to_string().cmp(&other.to_string())
    }
}

/// UTC timestamp stored as signed nanoseconds since the Unix epoch (`1970-01-01T00:00:00Z`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Timestamp(i64);

impl Timestamp {
    /// Constructs a [`Timestamp`] from nanoseconds since Unix epoch.
    pub fn from_nanos(nanos: i64) -> Self {
        Self(nanos)
    }

    /// Constructs a [`Timestamp`] from milliseconds since Unix epoch (checked).
    pub fn from_millis(millis: i64) -> Result<Self> {
        millis.checked_mul(1_000_000).map(Self).ok_or_else(|| {
            VartaError::type_error("timestamp milliseconds overflow i64 nanoseconds")
        })
    }

    /// Returns nanoseconds since Unix epoch.
    pub fn as_nanos(self) -> i64 {
        self.0
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Scalar and composite value types supported by VartaDB documents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(FiniteF64),
    Decimal(Decimal),
    Timestamp(Timestamp),
    String(String),
    Bytes(Vec<u8>),
    Array(Vec<Value>),
    Object(BTreeMap<String, Value>),
}

/// Logical field types used in optional collection schemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    Null,
    Bool,
    Int,
    Float,
    Decimal,
    Timestamp,
    String,
    Bytes,
    Array,
    Object,
}

impl Value {
    /// Returns the runtime [`FieldType`] of this value.
    pub fn field_type(&self) -> FieldType {
        match self {
            Value::Null => FieldType::Null,
            Value::Bool(_) => FieldType::Bool,
            Value::Int(_) => FieldType::Int,
            Value::Float(_) => FieldType::Float,
            Value::Decimal(_) => FieldType::Decimal,
            Value::Timestamp(_) => FieldType::Timestamp,
            Value::String(_) => FieldType::String,
            Value::Bytes(_) => FieldType::Bytes,
            Value::Array(_) => FieldType::Array,
            Value::Object(_) => FieldType::Object,
        }
    }

    /// Attempts to convert a scalar [`Value`] into an [`IndexKey`].
    /// Arrays and objects cannot be indexed as scalar secondary keys.
    pub fn to_index_key(&self) -> Result<IndexKey> {
        match self {
            Value::Null => Ok(IndexKey::Null),
            Value::Bool(b) => Ok(IndexKey::Bool(*b)),
            Value::Int(i) => Ok(IndexKey::Int(*i)),
            Value::Float(f) => Ok(IndexKey::Float(*f)),
            Value::Decimal(d) => Ok(IndexKey::Decimal(*d)),
            Value::Timestamp(t) => Ok(IndexKey::Timestamp(*t)),
            Value::String(s) => Ok(IndexKey::String(s.clone())),
            Value::Bytes(b) => Ok(IndexKey::Bytes(b.clone())),
            Value::Array(_) | Value::Object(_) => Err(VartaError::type_error(
                "composite array/object values cannot be used as scalar index keys",
            )),
        }
    }

    /// Validates structural bounds (nesting depth, field/element counts, estimated byte size).
    pub fn validate(&self, limits: &Limits) -> Result<()> {
        let mut estimated_bytes = 0usize;
        self.validate_inner(limits, 1, &mut estimated_bytes)
    }

    fn validate_inner(
        &self,
        limits: &Limits,
        depth: usize,
        estimated_bytes: &mut usize,
    ) -> Result<()> {
        if depth > limits.max_nesting_depth {
            return Err(VartaError::resource_limit(format!(
                "document nesting depth exceeds limit of {}",
                limits.max_nesting_depth
            )));
        }

        let added = match self {
            Value::Null => 1,
            Value::Bool(_) => 1,
            Value::Int(_) => 8,
            Value::Float(_) => 8,
            Value::Decimal(_) => 17,
            Value::Timestamp(_) => 8,
            Value::String(s) => s.len(),
            Value::Bytes(b) => b.len(),
            Value::Array(items) => {
                if items.len() > limits.max_array_elements {
                    return Err(VartaError::resource_limit(format!(
                        "array length {} exceeds limit of {}",
                        items.len(),
                        limits.max_array_elements
                    )));
                }
                for item in items {
                    item.validate_inner(limits, depth + 1, estimated_bytes)?;
                }
                0
            }
            Value::Object(map) => {
                if map.len() > limits.max_object_fields {
                    return Err(VartaError::resource_limit(format!(
                        "object field count {} exceeds limit of {}",
                        map.len(),
                        limits.max_object_fields
                    )));
                }
                for (k, v) in map {
                    if k.len() > limits.max_identifier_bytes {
                        return Err(VartaError::resource_limit(format!(
                            "field name length {} exceeds limit of {}",
                            k.len(),
                            limits.max_identifier_bytes
                        )));
                    }
                    *estimated_bytes = estimated_bytes.saturating_add(k.len());
                    if *estimated_bytes > limits.max_document_bytes {
                        return Err(VartaError::resource_limit(format!(
                            "document size exceeds limit of {} bytes",
                            limits.max_document_bytes
                        )));
                    }
                    v.validate_inner(limits, depth + 1, estimated_bytes)?;
                }
                0
            }
        };

        *estimated_bytes = estimated_bytes.saturating_add(added);
        if *estimated_bytes > limits.max_document_bytes {
            return Err(VartaError::resource_limit(format!(
                "document size exceeds limit of {} bytes",
                limits.max_document_bytes
            )));
        }
        Ok(())
    }
}

/// Total-ordered scalar key representation for primary/secondary indexes and sorting.
///
/// Ordering across variants is deterministic:
/// `Missing < Null < Bool < Int < Float < Decimal < Timestamp < String < Bytes`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IndexKey {
    Missing,
    Null,
    Bool(bool),
    Int(i64),
    Float(FiniteF64),
    Decimal(Decimal),
    Timestamp(Timestamp),
    String(String),
    Bytes(Vec<u8>),
}

/// Immutable unique string identifier (`_id`) for a document record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RecordId(String);

impl RecordId {
    /// Creates and validates a client-supplied [`RecordId`].
    pub fn new(id: impl Into<String>, limits: &Limits) -> Result<Self> {
        let s = id.into();
        if s.is_empty() {
            return Err(VartaError::invalid_query("_id must not be empty"));
        }
        if s.len() > limits.max_id_bytes {
            return Err(VartaError::resource_limit(format!(
                "_id length {} exceeds limit of {} bytes",
                s.len(),
                limits.max_id_bytes
            )));
        }
        Ok(Self(s))
    }

    /// Generates a new UUID v4 [`RecordId`].
    pub fn generate() -> Self {
        Self(Uuid::new_v4().to_string())
    }

    /// Returns the string slice of this ID.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A validated VartaDB document record with an immutable `_id` and user fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Immutable unique primary key (`_id`).
    pub id: RecordId,
    /// User-defined fields (never includes `_id` or reserved `_`-prefixed system keys).
    pub fields: BTreeMap<String, Value>,
}

impl Document {
    /// Builds a [`Document`] from a raw object map, extracting or generating `_id`
    /// and rejecting reserved system fields (other `_`-prefixed keys).
    pub fn from_object(mut map: BTreeMap<String, Value>, limits: &Limits) -> Result<Self> {
        let id = match map.remove("_id") {
            Some(Value::String(s)) => RecordId::new(s, limits)?,
            Some(_) => {
                return Err(VartaError::type_error("_id must be a UTF-8 string"));
            }
            None => RecordId::generate(),
        };

        for key in map.keys() {
            if key.starts_with('_') {
                return Err(VartaError::invalid_query(format!(
                    "field '{key}' uses reserved '_' prefix"
                )));
            }
        }

        let doc = Self { id, fields: map };
        doc.validate(limits)?;
        Ok(doc)
    }

    /// Validates all fields of the document against [`Limits`].
    pub fn validate(&self, limits: &Limits) -> Result<()> {
        if self.fields.len() > limits.max_object_fields {
            return Err(VartaError::resource_limit(format!(
                "document field count {} exceeds limit of {}",
                self.fields.len(),
                limits.max_object_fields
            )));
        }
        let mut estimated_bytes = self.id.as_str().len();
        for (k, v) in &self.fields {
            if k.len() > limits.max_identifier_bytes {
                return Err(VartaError::resource_limit(format!(
                    "field name length {} exceeds limit of {}",
                    k.len(),
                    limits.max_identifier_bytes
                )));
            }
            estimated_bytes = estimated_bytes.saturating_add(k.len());
            v.validate_inner(limits, 1, &mut estimated_bytes)?;
        }
        Ok(())
    }

    /// Looks up a field by name, including `_id`.
    pub fn get_field(&self, name: &str) -> Option<Value> {
        if name == "_id" {
            return Some(Value::String(self.id.as_str().to_string()));
        }
        self.fields.get(name).cloned()
    }

    /// Converts the document back into a full object map including `_id`.
    pub fn to_object(&self) -> BTreeMap<String, Value> {
        let mut out = self.fields.clone();
        out.insert(
            "_id".to_string(),
            Value::String(self.id.as_str().to_string()),
        );
        out
    }
}
