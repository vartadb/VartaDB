//! Core domain types, values, identifiers, limits, canonical JSON, and stable error codes for VartaDB.

#![forbid(unsafe_code)]

pub mod error;
pub mod json;
pub mod limits;
pub mod value;

pub use error::{ErrorCode, Result, VartaError};
pub use json::{
    from_canonical_json_str, to_canonical_json, to_canonical_json_string, JS_MAX_SAFE_INT,
    JS_MIN_SAFE_INT,
};
pub use limits::Limits;
pub use value::{Decimal, Document, FieldType, FiniteF64, IndexKey, RecordId, Timestamp, Value};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;

    use super::*;

    #[test]
    fn finite_f64_rejects_nan_and_infinity() {
        assert_eq!(
            FiniteF64::new(f64::NAN).unwrap_err().code,
            ErrorCode::TypeError
        );
        assert_eq!(
            FiniteF64::new(f64::INFINITY).unwrap_err().code,
            ErrorCode::TypeError
        );
        assert_eq!(
            FiniteF64::new(f64::NEG_INFINITY).unwrap_err().code,
            ErrorCode::TypeError
        );
        let neg_zero = FiniteF64::new(-0.0).expect("zero is finite");
        let pos_zero = FiniteF64::new(0.0).expect("zero is finite");
        assert_eq!(neg_zero, pos_zero);
    }

    #[test]
    fn canonical_json_rejects_duplicate_keys_and_excess_depth() {
        let limits = Limits {
            max_nesting_depth: 3,
            ..Limits::default()
        };

        let dup = r#"{"a": 1, "a": 2}"#;
        let err = from_canonical_json_str(dup, &limits).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidQuery);

        let too_deep = r#"{"a": {"b": {"c": {"d": 1}}}}"#;
        let err = from_canonical_json_str(too_deep, &limits).unwrap_err();
        assert_eq!(err.code, ErrorCode::ResourceLimit);
    }

    #[test]
    fn canonical_json_tagged_i64_and_bytes_roundtrip() {
        let limits = Limits::default();
        let mut map = BTreeMap::new();
        map.insert("big".to_string(), Value::Int(i64::MAX));
        map.insert("min".to_string(), Value::Int(i64::MIN));
        map.insert("safe".to_string(), Value::Int(42));
        map.insert("raw".to_string(), Value::Bytes(vec![1, 2, 3, 4]));
        let val = Value::Object(map);

        let json_str = to_canonical_json_string(&val).expect("serialize");
        assert!(json_str.contains("$varta_i64"));
        assert!(json_str.contains("$varta_bytes_b64"));

        let decoded = from_canonical_json_str(&json_str, &limits).expect("decode");
        assert_eq!(val, decoded);
    }

    #[test]
    fn document_rejects_reserved_underscore_fields_and_invalid_id() {
        let limits = Limits::default();
        let mut map = BTreeMap::new();
        map.insert("_id".to_string(), Value::String("u1".to_string()));
        map.insert("_version".to_string(), Value::Int(1));
        let err = Document::from_object(map, &limits).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidQuery);

        let mut empty_id = BTreeMap::new();
        empty_id.insert("_id".to_string(), Value::String(String::new()));
        let err = Document::from_object(empty_id, &limits).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidQuery);
    }

    #[test]
    fn index_key_total_ordering() {
        let keys = vec![
            IndexKey::Missing,
            IndexKey::Null,
            IndexKey::Bool(false),
            IndexKey::Bool(true),
            IndexKey::Int(-10),
            IndexKey::Int(10),
            IndexKey::Float(FiniteF64::new(1.5).expect("finite")),
            IndexKey::Decimal(Decimal::parse("12.34").unwrap()),
            IndexKey::Timestamp(Timestamp::from_nanos(1_700_000_000_000_000_000)),
            IndexKey::String("a".to_string()),
            IndexKey::Bytes(vec![0]),
        ];
        for pair in keys.windows(2) {
            assert!(pair[0] < pair[1], "{:?} should be < {:?}", pair[0], pair[1]);
        }
    }

    #[test]
    fn decimal_and_timestamp_ordering_and_canonical_json_roundtrip() {
        let d1 = Decimal::parse("12.30").unwrap();
        let d2 = Decimal::parse("12.3").unwrap();
        let d3 = Decimal::parse("-0.05").unwrap();
        assert_eq!(d1, d2);
        assert_eq!(d1.to_string(), "12.3");
        assert_eq!(d3.to_string(), "-0.05");
        assert!(d3 < d1);
        assert_eq!(
            Decimal::parse("not-a-dec").unwrap_err().code,
            ErrorCode::TypeError
        );

        let ts = Timestamp::from_millis(1_733_649_600_123).unwrap();
        assert_eq!(ts.as_nanos(), 1_733_649_600_123_000_000);

        let limits = Limits::default();
        let mut map = BTreeMap::new();
        map.insert("price".to_string(), Value::Decimal(d1));
        map.insert("created_at".to_string(), Value::Timestamp(ts));
        let obj = Value::Object(map);
        let json = to_canonical_json_string(&obj).unwrap();
        assert!(json.contains("$varta_decimal"));
        assert!(json.contains("$varta_ts_nanos"));
        let decoded = from_canonical_json_str(&json, &limits).unwrap();
        assert_eq!(decoded, obj);
    }

    proptest! {
        #[test]
        fn prop_canonical_json_i64_roundtrip(x in any::<i64>()) {
            let limits = Limits::default();
            let val = Value::Int(x);
            let encoded = to_canonical_json_string(&val).expect("encode");
            let decoded = from_canonical_json_str(&encoded, &limits).expect("decode");
            prop_assert_eq!(val, decoded);
        }

        #[test]
        fn prop_canonical_json_bytes_roundtrip(bytes in proptest::collection::vec(any::<u8>(), 0..256)) {
            let limits = Limits::default();
            let val = Value::Bytes(bytes);
            let encoded = to_canonical_json_string(&val).expect("encode");
            let decoded = from_canonical_json_str(&encoded, &limits).expect("decode");
            prop_assert_eq!(val, decoded);
        }
    }
}
