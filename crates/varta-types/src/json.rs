//! Canonical JSON transport encoding and strict decoding for VartaDB [`Value`].
//!
//! Enforces:
//! - Tagged `$varta_i64` for 64-bit integers outside JavaScript safe integer range.
//! - Tagged `$varta_bytes_b64` for byte arrays.
//! - Rejection of `NaN` / `Infinity`, duplicate object keys, and excessive nesting depth.

use std::collections::BTreeMap;
use std::fmt;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::{Map, Number, Value as JsonValue};

use crate::error::{Result, VartaError};
use crate::limits::Limits;
use crate::value::{Decimal, Document, FiniteF64, Timestamp, Value};

/// Maximum integer safely representable in IEEE-754 double precision (`2^53 - 1`).
pub const JS_MAX_SAFE_INT: i64 = 9_007_199_254_740_991;
/// Minimum integer safely representable in IEEE-754 double precision (`-(2^53 - 1)`).
pub const JS_MIN_SAFE_INT: i64 = -9_007_199_254_740_991;

const TAG_I64: &str = "$varta_i64";
const TAG_BYTES_B64: &str = "$varta_bytes_b64";
const TAG_BYTES: &str = "$bytes";
const TAG_DECIMAL: &str = "$varta_decimal";
const TAG_TS_NANOS: &str = "$varta_ts_nanos";
/// Canonical internal sentinel tag distinguishing JSON `null` (`Value::JsonNull`) from SQL `NULL` (`Value::Null`).
pub const TAG_JSON_NULL: &str = "$varta_json_null";

/// Decodes an explicit prefixed bytes literal (`"hex:<even_hex>"` or `"base64:<std>"`).
/// Rejects unprefixed strings or malformed payloads (`LS04`).
pub fn parse_prefixed_bytes(input: &str) -> Result<Vec<u8>> {
    if let Some(hex_str) = input.strip_prefix("hex:") {
        if hex_str.len() % 2 != 0 {
            return Err(VartaError::invalid_query(
                "hex bytes literal must have an even number of hex digits",
            ));
        }
        let mut out = Vec::with_capacity(hex_str.len() / 2);
        let bytes = hex_str.as_bytes();
        let (pairs, _) = bytes.as_chunks::<2>();
        for &pair in pairs {
            let hi = decode_hex_nibble(pair[0])?;
            let lo = decode_hex_nibble(pair[1])?;
            out.push((hi << 4) | lo);
        }
        Ok(out)
    } else if let Some(b64_str) = input.strip_prefix("base64:") {
        BASE64
            .decode(b64_str.as_bytes())
            .map_err(|_| VartaError::invalid_query("invalid base64 bytes literal"))
    } else {
        Err(VartaError::invalid_query(
            "bytes literal must use explicit 'hex:' or 'base64:' prefix",
        ))
    }
}

fn decode_hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(VartaError::invalid_query(format!(
            "invalid hex character '{}' in bytes literal",
            b as char
        ))),
    }
}

/// Converts a [`Value`] into a canonical [`serde_json::Value`].
pub fn to_canonical_json(value: &Value) -> JsonValue {
    match value {
        Value::Null => JsonValue::Null,
        Value::JsonNull => {
            let mut obj = Map::new();
            obj.insert(TAG_JSON_NULL.to_string(), JsonValue::Bool(true));
            JsonValue::Object(obj)
        }
        Value::Bool(b) => JsonValue::Bool(*b),
        Value::Int(i) => {
            if (JS_MIN_SAFE_INT..=JS_MAX_SAFE_INT).contains(i) {
                JsonValue::Number(Number::from(*i))
            } else {
                let mut obj = Map::new();
                obj.insert(TAG_I64.to_string(), JsonValue::String(i.to_string()));
                JsonValue::Object(obj)
            }
        }
        Value::Float(f) => {
            // FiniteF64 guarantees finiteness, so `Number::from_f64` always succeeds.
            match Number::from_f64(f.get()) {
                Some(n) => JsonValue::Number(n),
                None => JsonValue::Null,
            }
        }
        Value::Decimal(d) => {
            let mut obj = Map::new();
            obj.insert(TAG_DECIMAL.to_string(), JsonValue::String(d.to_string()));
            JsonValue::Object(obj)
        }
        Value::Timestamp(t) => {
            let mut obj = Map::new();
            obj.insert(TAG_TS_NANOS.to_string(), JsonValue::String(t.to_string()));
            JsonValue::Object(obj)
        }
        Value::String(s) => JsonValue::String(s.clone()),
        Value::Bytes(bytes) => {
            let mut obj = Map::new();
            obj.insert(
                TAG_BYTES_B64.to_string(),
                JsonValue::String(BASE64.encode(bytes)),
            );
            JsonValue::Object(obj)
        }
        Value::Array(items) => JsonValue::Array(items.iter().map(to_canonical_json).collect()),
        Value::Object(map) => {
            let mut obj = Map::new();
            for (k, v) in map {
                obj.insert(k.clone(), to_canonical_json(v));
            }
            JsonValue::Object(obj)
        }
    }
}

struct CanonicalValue<'a>(&'a Value);

impl Serialize for CanonicalValue<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self.0 {
            Value::Null => serializer.serialize_unit(),
            Value::JsonNull => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(TAG_JSON_NULL, &true)?;
                map.end()
            }
            Value::Bool(b) => serializer.serialize_bool(*b),
            Value::Int(i) => {
                if (JS_MIN_SAFE_INT..=JS_MAX_SAFE_INT).contains(i) {
                    serializer.serialize_i64(*i)
                } else {
                    let mut map = serializer.serialize_map(Some(1))?;
                    map.serialize_entry(TAG_I64, &i.to_string())?;
                    map.end()
                }
            }
            Value::Float(f) => match Number::from_f64(f.get()) {
                Some(n) => n.serialize(serializer),
                None => serializer.serialize_unit(),
            },
            Value::Decimal(d) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(TAG_DECIMAL, &d.to_string())?;
                map.end()
            }
            Value::Timestamp(t) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(TAG_TS_NANOS, &t.to_string())?;
                map.end()
            }
            Value::String(s) => serializer.serialize_str(s),
            Value::Bytes(bytes) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry(TAG_BYTES_B64, &BASE64.encode(bytes))?;
                map.end()
            }
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(&CanonicalValue(item))?;
                }
                seq.end()
            }
            Value::Object(obj) => {
                let mut map = serializer.serialize_map(Some(obj.len()))?;
                for (k, v) in obj {
                    map.serialize_entry(k, &CanonicalValue(v))?;
                }
                map.end()
            }
        }
    }
}

struct CanonicalDocument<'a>(&'a Document);

impl Serialize for CanonicalDocument<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let doc = self.0;
        let mut map = serializer.serialize_map(Some(doc.fields.len().saturating_add(1)))?;
        // Emit `_id` in exact BTreeMap lexicographical order relative to user field keys
        // (guaranteed byte-identical to `Document::to_object()` without cloning any keys/values).
        let mut id_emitted = false;
        for (k, v) in &doc.fields {
            if !id_emitted && "_id" < k {
                map.serialize_entry("_id", doc.id.as_str())?;
                id_emitted = true;
            }
            map.serialize_entry(k, &CanonicalValue(v))?;
        }
        if !id_emitted {
            map.serialize_entry("_id", doc.id.as_str())?;
        }
        map.end()
    }
}

struct PlainJsonValue<'a>(&'a Value);

impl Serialize for PlainJsonValue<'_> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self.0 {
            Value::Null | Value::JsonNull => serializer.serialize_unit(),
            Value::Bool(b) => serializer.serialize_bool(*b),
            Value::Int(i) => serializer.serialize_i64(*i),
            Value::Float(f) => match Number::from_f64(f.get()) {
                Some(n) => n.serialize(serializer),
                None => serializer.serialize_unit(),
            },
            Value::Decimal(d) => serializer.serialize_str(&d.to_string()),
            Value::Timestamp(t) => serializer.serialize_str(&t.to_string()),
            Value::String(s) => serializer.serialize_str(s),
            Value::Bytes(bytes) => serializer.serialize_str(&BASE64.encode(bytes)),
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(&PlainJsonValue(item))?;
                }
                seq.end()
            }
            Value::Object(obj) => {
                let mut map = serializer.serialize_map(Some(obj.len()))?;
                for (k, v) in obj {
                    map.serialize_entry(k, &PlainJsonValue(v))?;
                }
                map.end()
            }
        }
    }
}

/// Serializes a [`Value`] into a plain external JSON string, rendering [`Value::JsonNull`] as
/// bare `null` so clients never observe internal `$varta_json_null` sentinel tags.
pub fn to_plain_json_string(value: &Value) -> Result<String> {
    serde_json::to_string(&PlainJsonValue(value))
        .map_err(|e| VartaError::internal(format!("failed to serialize plain JSON: {e}")))
}

/// Serializes a [`Value`] into a canonical JSON string without materializing an intermediate DOM.
pub fn to_canonical_json_string(value: &Value) -> Result<String> {
    serde_json::to_string(&CanonicalValue(value))
        .map_err(|e| VartaError::internal(format!("failed to serialize canonical JSON: {e}")))
}

/// Serializes a [`Document`] (including `_id`) into a canonical JSON string without cloning
/// `doc.fields` or materializing an intermediate `serde_json::Value` DOM.
pub fn document_to_canonical_json_string(doc: &Document) -> Result<String> {
    serde_json::to_string(&CanonicalDocument(doc))
        .map_err(|e| VartaError::internal(format!("failed to serialize canonical JSON: {e}")))
}

/// Parses a JSON string into a [`Value`], rejecting duplicate keys, `NaN`/`Infinity`,
/// invalid tagged representations, and inputs exceeding [`Limits`].
pub fn from_canonical_json_str(input: &str, limits: &Limits) -> Result<Value> {
    if input.len() > limits.max_document_bytes.saturating_mul(2) {
        return Err(VartaError::resource_limit(
            "JSON input exceeds maximum allowed byte length",
        ));
    }

    let mut de = serde_json::Deserializer::from_str(input);
    let seed = ValueSeed {
        limits,
        depth: 1,
        jsonb_mode: false,
    };
    let val = seed
        .deserialize(&mut de)
        .map_err(|e| map_serde_error(e.to_string()))?;

    de.end()
        .map_err(|e| VartaError::invalid_query(format!("trailing characters in JSON: {e}")))?;

    val.validate(limits)?;
    Ok(val)
}

/// Parses an external JSON/JSONB input string (e.g. `CAST(... AS JSONB)` or PGWire OID 114/3802),
/// decoding bare JSON `null` recursively as [`Value::JsonNull`] rather than SQL [`Value::Null`].
/// Fails closed on a reserved single-key `{"$varta_json_null": ...}` collision object so user
/// payloads can never silently masquerade as internal canonical tags.
pub fn from_jsonb_str(input: &str, limits: &Limits) -> Result<Value> {
    if input.len() > limits.max_document_bytes.saturating_mul(2) {
        return Err(VartaError::resource_limit(
            "JSON input exceeds maximum allowed byte length",
        ));
    }

    let mut de = serde_json::Deserializer::from_str(input);
    let seed = ValueSeed {
        limits,
        depth: 1,
        jsonb_mode: true,
    };
    let val = seed
        .deserialize(&mut de)
        .map_err(|e| map_serde_error(e.to_string()))?;

    de.end()
        .map_err(|e| VartaError::invalid_query(format!("trailing characters in JSON: {e}")))?;

    val.validate(limits)?;
    Ok(val)
}

fn map_serde_error(msg: String) -> VartaError {
    if msg.contains("nesting depth") || msg.contains("exceeds limit") {
        VartaError::resource_limit(msg)
    } else if msg.contains("finite") || msg.contains("NaN") || msg.contains("Infinity") {
        VartaError::type_error(msg)
    } else {
        VartaError::invalid_query(msg)
    }
}

struct ValueSeed<'a> {
    limits: &'a Limits,
    depth: usize,
    jsonb_mode: bool,
}

impl<'de, 'a> DeserializeSeed<'de> for ValueSeed<'a> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> std::result::Result<Self::Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if self.depth > self.limits.max_nesting_depth {
            return Err(de::Error::custom(format!(
                "document nesting depth exceeds limit of {}",
                self.limits.max_nesting_depth
            )));
        }
        deserializer.deserialize_any(ValueVisitor {
            limits: self.limits,
            depth: self.depth,
            jsonb_mode: self.jsonb_mode,
        })
    }
}

struct ValueVisitor<'a> {
    limits: &'a Limits,
    depth: usize,
    jsonb_mode: bool,
}

impl<'de, 'a> Visitor<'de> for ValueVisitor<'a> {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a valid VartaDB JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> std::result::Result<Self::Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> std::result::Result<Self::Value, E> {
        Ok(Value::Int(v))
    }

    fn visit_u64<E>(self, v: u64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        match i64::try_from(v) {
            Ok(i) => Ok(Value::Int(i)),
            Err(_) => Err(de::Error::custom("integer out of signed 64-bit range")),
        }
    }

    fn visit_f64<E>(self, v: f64) -> std::result::Result<Self::Value, E>
    where
        E: de::Error,
    {
        FiniteF64::new(v)
            .map(Value::Float)
            .map_err(|e| de::Error::custom(e.message))
    }

    fn visit_str<E>(self, v: &str) -> std::result::Result<Self::Value, E> {
        Ok(Value::String(v.to_string()))
    }

    fn visit_string<E>(self, v: String) -> std::result::Result<Self::Value, E> {
        Ok(Value::String(v))
    }

    fn visit_none<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(if self.jsonb_mode {
            Value::JsonNull
        } else {
            Value::Null
        })
    }

    fn visit_unit<E>(self) -> std::result::Result<Self::Value, E> {
        Ok(if self.jsonb_mode {
            Value::JsonNull
        } else {
            Value::Null
        })
    }

    fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut items = Vec::new();
        while let Some(elem) = seq.next_element_seed(ValueSeed {
            limits: self.limits,
            depth: self.depth + 1,
            jsonb_mode: self.jsonb_mode,
        })? {
            if items.len() >= self.limits.max_array_elements {
                return Err(de::Error::custom(format!(
                    "array length exceeds limit of {}",
                    self.limits.max_array_elements
                )));
            }
            items.push(elem);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut obj = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if obj.contains_key(&key) {
                return Err(de::Error::custom(format!(
                    "duplicate object key '{key}' is forbidden"
                )));
            }
            if obj.len() >= self.limits.max_object_fields {
                return Err(de::Error::custom(format!(
                    "object field count exceeds limit of {}",
                    self.limits.max_object_fields
                )));
            }
            let val = map.next_value_seed(ValueSeed {
                limits: self.limits,
                depth: self.depth + 1,
                jsonb_mode: self.jsonb_mode,
            })?;
            obj.insert(key, val);
        }

        if obj.len() == 1 {
            if let Some(jnull_val) = obj.get(TAG_JSON_NULL) {
                if self.jsonb_mode {
                    return Err(de::Error::custom(
                        "reserved single-key '$varta_json_null' object is rejected in external JSONB input",
                    ));
                }
                if matches!(jnull_val, Value::Bool(true)) {
                    return Ok(Value::JsonNull);
                }
                return Err(de::Error::custom(
                    "$varta_json_null value must be boolean true",
                ));
            }
            if let Some(Value::String(s)) = obj.get(TAG_I64) {
                let parsed = s
                    .parse::<i64>()
                    .map_err(|_| de::Error::custom("invalid $varta_i64 decimal string"))?;
                return Ok(Value::Int(parsed));
            }
            if obj.contains_key(TAG_I64) {
                return Err(de::Error::custom("$varta_i64 value must be a string"));
            }

            if let Some(Value::String(b64)) = obj.get(TAG_BYTES_B64) {
                let bytes = BASE64
                    .decode(b64.as_bytes())
                    .map_err(|_| de::Error::custom("invalid $varta_bytes_b64 base64 encoding"))?;
                return Ok(Value::Bytes(bytes));
            }
            if obj.contains_key(TAG_BYTES_B64) {
                return Err(de::Error::custom(
                    "$varta_bytes_b64 value must be a base64 string",
                ));
            }

            if let Some(bytes_val) = obj.get(TAG_BYTES) {
                match bytes_val {
                    Value::String(s) => {
                        let decoded =
                            parse_prefixed_bytes(s).map_err(|e| de::Error::custom(e.message))?;
                        return Ok(Value::Bytes(decoded));
                    }
                    Value::Object(inner) if inner.len() == 2 => {
                        let Some(Value::String(enc)) = inner.get("encoding") else {
                            return Err(de::Error::custom(
                                "$bytes object requires string 'encoding' ('hex' or 'base64')",
                            ));
                        };
                        let Some(Value::String(data)) = inner.get("data") else {
                            return Err(de::Error::custom("$bytes object requires string 'data'"));
                        };
                        if enc != "hex" && enc != "base64" {
                            return Err(de::Error::custom(
                                "$bytes encoding must be 'hex' or 'base64'",
                            ));
                        }
                        let decoded = parse_prefixed_bytes(&format!("{enc}:{data}"))
                            .map_err(|e| de::Error::custom(e.message))?;
                        return Ok(Value::Bytes(decoded));
                    }
                    _ => {
                        return Err(de::Error::custom(
                            "$bytes must be 'hex:...'/'base64:...' or {encoding, data}",
                        ));
                    }
                }
            }

            if let Some(Value::String(s)) = obj.get(TAG_DECIMAL) {
                let d = Decimal::parse(s).map_err(|e| de::Error::custom(e.message))?;
                return Ok(Value::Decimal(d));
            }
            if obj.contains_key(TAG_DECIMAL) {
                return Err(de::Error::custom("$varta_decimal value must be a string"));
            }

            if let Some(Value::String(s)) = obj.get(TAG_TS_NANOS) {
                let nanos = s
                    .parse::<i64>()
                    .map_err(|_| de::Error::custom("invalid $varta_ts_nanos i64 string"))?;
                return Ok(Value::Timestamp(Timestamp::from_nanos(nanos)));
            }
            if obj.contains_key(TAG_TS_NANOS) {
                return Err(de::Error::custom("$varta_ts_nanos value must be a string"));
            }
        }

        Ok(Value::Object(obj))
    }
}
