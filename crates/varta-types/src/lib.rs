//! Core domain types, values, identifiers, limits, canonical JSON, and stable error codes for VartaDB.

#![forbid(unsafe_code)]

pub mod error;
pub mod field_map;
pub mod json;
pub mod limits;
pub mod value;

pub use error::{ErrorCode, Result, VartaError};
pub use field_map::{
    FieldKey, FieldMap, COMPACT_SHRINK_THRESHOLD, COMPACT_SPILL_THRESHOLD, INLINE_KEY_MAX_BYTES,
};
pub use json::{
    document_to_canonical_json_string, from_canonical_json_str, from_jsonb_str,
    parse_prefixed_bytes, to_canonical_json, to_canonical_json_string, to_plain_json_string,
    JS_MAX_SAFE_INT, JS_MIN_SAFE_INT, TAG_JSON_NULL,
};
pub use limits::Limits;
pub use value::{
    check_type_gate, cmp_i64_f64, cmp_numeric, format_uuid_bytes, generate_uuid_v4, normalize_uuid,
    Date, Decimal, Document, FieldType, FiniteF64, IndexKey, RecordId, RoundingMode, Timestamp,
    TypeFeatureGates, Value,
};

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

    #[test]
    fn vql04_vl26_007_explicit_bytes_encoding() {
        let limits = Limits::default();
        assert_eq!(parse_prefixed_bytes("hex:00ff").unwrap(), vec![0x00, 0xFF]);
        assert_eq!(parse_prefixed_bytes("hex:").unwrap(), Vec::<u8>::new());
        assert_eq!(
            parse_prefixed_bytes("base64:AQID").unwrap(),
            vec![0x01, 0x02, 0x03]
        );

        let j1 = from_canonical_json_str(r#"{"$bytes": "hex:00ff"}"#, &limits).unwrap();
        assert_eq!(j1, Value::Bytes(vec![0x00, 0xFF]));
        let j2 = from_canonical_json_str(
            r#"{"$bytes": {"encoding": "base64", "data": "AQID"}}"#,
            &limits,
        )
        .unwrap();
        assert_eq!(j2, Value::Bytes(vec![0x01, 0x02, 0x03]));

        for bad in [
            "not_prefixed_raw",
            "hex:0",
            "hex:zzzz",
            "base64:!!!",
            "utf8:hello",
        ] {
            assert_eq!(
                parse_prefixed_bytes(bad).unwrap_err().code,
                ErrorCode::InvalidQuery
            );
        }
        assert_eq!(
            from_canonical_json_str(r#"{"$bytes": "not_prefixed_raw"}"#, &limits)
                .unwrap_err()
                .code,
            ErrorCode::InvalidQuery
        );
    }

    #[test]
    fn vql04_vl26_008_exact_i64_f64_numeric_ordering() {
        use std::cmp::Ordering;
        // Precision beyond 2^53: i64 9007199254740993 != f64 9007199254740992.0
        let f_2p53 = FiniteF64::new(9_007_199_254_740_992.0).unwrap();
        assert_eq!(
            cmp_i64_f64(9_007_199_254_740_993, f_2p53),
            Ordering::Greater
        );
        assert_eq!(cmp_i64_f64(9_007_199_254_740_992, f_2p53), Ordering::Equal);

        // Signed zero & integer negative equality (-1.0 has -0.0 fract() in IEEE 754)
        assert_eq!(
            cmp_i64_f64(0, FiniteF64::new(-0.0).unwrap()),
            Ordering::Equal
        );
        assert_eq!(
            cmp_i64_f64(-1, FiniteF64::new(-1.0).unwrap()),
            Ordering::Equal
        );
        assert_eq!(
            cmp_i64_f64(-1, FiniteF64::new(-1.5).unwrap()),
            Ordering::Greater
        );
        assert_eq!(
            cmp_i64_f64(0, FiniteF64::new(-0.5).unwrap()),
            Ordering::Greater
        );

        // Extreme i64 bounds
        assert_eq!(
            cmp_i64_f64(i64::MIN, FiniteF64::new(i64::MIN as f64).unwrap()),
            Ordering::Equal
        );
        assert_eq!(
            cmp_i64_f64(i64::MAX, FiniteF64::new(i64::MAX as f64).unwrap()),
            Ordering::Less
        );

        // Subnormal f64 > 0
        assert_eq!(
            cmp_i64_f64(0, FiniteF64::new(5e-324).unwrap()),
            Ordering::Less
        );

        // Exact cross-type Decimal vs Float vs Int comparison
        assert_eq!(
            cmp_numeric(
                &Value::Decimal(Decimal::parse("0.5").unwrap()),
                &Value::Float(FiniteF64::new(0.5).unwrap())
            )
            .unwrap(),
            Ordering::Equal
        );
        assert_eq!(
            cmp_numeric(
                &Value::Decimal(Decimal::parse("0.1").unwrap()),
                &Value::Float(FiniteF64::new(0.1).unwrap())
            )
            .unwrap(),
            // Binary 0.1f64 == 0.10000000000000000555... > exact Decimal 0.1
            Ordering::Less
        );
        assert_eq!(
            cmp_numeric(
                &Value::Decimal(Decimal::parse("9007199254740993").unwrap()),
                &Value::Int(9_007_199_254_740_993)
            )
            .unwrap(),
            Ordering::Equal
        );
    }

    #[test]
    fn vql04_vl26_009_decimal_precision_rounding_overflow() {
        let max_38 = Decimal::parse(&"9".repeat(38)).unwrap();
        let one = Decimal::parse("1").unwrap();
        assert_eq!(
            max_38.checked_add(one).unwrap_err().code,
            ErrorCode::NumericOverflow
        );
        assert_eq!(
            Decimal::parse(&"9".repeat(39)).unwrap_err().code,
            ErrorCode::NumericOverflow
        );

        let d1 = Decimal::parse("1.005").unwrap();
        let d2 = Decimal::parse("1.015").unwrap();
        assert_eq!(
            d1.round(2, RoundingMode::HalfEven).unwrap(),
            Decimal::parse("1.00").unwrap()
        );
        assert_eq!(
            d2.round(2, RoundingMode::HalfEven).unwrap(),
            Decimal::parse("1.02").unwrap()
        );
        assert_eq!(
            d1.round(2, RoundingMode::HalfUp).unwrap(),
            Decimal::parse("1.01").unwrap()
        );
        assert_eq!(
            Decimal::parse("-1.001")
                .unwrap()
                .round(2, RoundingMode::Floor)
                .unwrap(),
            Decimal::parse("-1.01").unwrap()
        );

        let ten = Decimal::parse("10").unwrap();
        let three = Decimal::parse("3").unwrap();
        let zero = Decimal::parse("0").unwrap();
        assert_eq!(
            ten.checked_div(three, 4, RoundingMode::HalfEven).unwrap(),
            Decimal::parse("3.3333").unwrap()
        );
        assert_eq!(
            ten.checked_div(zero, 2, RoundingMode::HalfEven)
                .unwrap_err()
                .code,
            ErrorCode::NumericOverflow
        );
        assert_eq!(
            Decimal::parse("12.34")
                .unwrap()
                .checked_mul(Decimal::parse("10").unwrap())
                .unwrap(),
            Decimal::parse("123.4").unwrap()
        );
    }

    #[test]
    fn vql04_vl26_010_date_timestamp_and_feature_gates() {
        assert_eq!(
            Date::parse_iso("2025-02-29").unwrap_err().code,
            ErrorCode::TypeError
        );
        let leap = Date::parse_iso("2024-02-29").unwrap();
        assert_eq!(leap.to_string(), "2024-02-29");
        assert_eq!(Date::parse_iso("1970-01-01").unwrap().days_since_epoch(), 0);

        let tz = Timestamp::parse_rfc3339("2026-12-10T10:00:00+07:00").unwrap();
        let utc = Timestamp::parse_rfc3339("2026-12-10T03:00:00Z").unwrap();
        assert_eq!(tz, utc);
        assert_eq!(
            Timestamp::parse_rfc3339("2025-02-29T00:00:00Z")
                .unwrap_err()
                .code,
            ErrorCode::TypeError
        );

        let p1_gates = TypeFeatureGates::p1_only();
        assert_eq!(
            check_type_gate(FieldType::Decimal, p1_gates)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature
        );
        assert_eq!(
            check_type_gate(FieldType::Timestamp, p1_gates)
                .unwrap_err()
                .code,
            ErrorCode::UnsupportedFeature
        );
        check_type_gate(FieldType::Int, p1_gates).unwrap();
        check_type_gate(FieldType::Decimal, TypeFeatureGates::default()).unwrap();
        check_type_gate(FieldType::Timestamp, TypeFeatureGates::default()).unwrap();
    }

    #[test]
    fn document_canonical_json_matches_to_object_parity() {
        let limits = Limits::default();
        let mut nested = BTreeMap::new();
        nested.insert("x".to_string(), Value::Bool(true));
        nested.insert("y".to_string(), Value::Null);

        let mut map = BTreeMap::new();
        // Include keys both lexicographically < "_id" ("0", "A") and > "_id" ("amount", "z").
        map.insert("0".to_string(), Value::Int(i64::MIN));
        map.insert("A".to_string(), Value::String("upper".to_string()));
        map.insert("_id".to_string(), Value::String("d0000001".to_string()));
        map.insert("amount".to_string(), Value::Int(42));
        map.insert("big".to_string(), Value::Int(i64::MAX));
        map.insert(
            "dec".to_string(),
            Value::Decimal(Decimal::parse("12.340").unwrap()),
        );
        map.insert("f".to_string(), Value::Float(FiniteF64::new(3.25).unwrap()));
        map.insert("nested".to_string(), Value::Object(nested));
        map.insert("raw".to_string(), Value::Bytes(vec![0, 1, 2, 255]));
        map.insert(
            "tags".to_string(),
            Value::Array(vec![Value::String("a".to_string()), Value::Int(7)]),
        );
        map.insert(
            "ts".to_string(),
            Value::Timestamp(Timestamp::from_nanos(1_700_000_000_000)),
        );
        map.insert("z".to_string(), Value::Bool(false));

        let doc = Document::from_object(map, &limits).expect("valid doc");
        let direct = document_to_canonical_json_string(&doc).expect("direct");
        let via_object =
            to_canonical_json_string(&Value::Object(doc.to_object())).expect("via_object");
        assert_eq!(direct, via_object);

        let roundtrip = from_canonical_json_str(&direct, &limits).expect("decode");
        assert_eq!(roundtrip, Value::Object(doc.to_object()));

        // Also test when all user keys are < "_id" so "_id" is emitted last.
        let mut only_before = BTreeMap::new();
        only_before.insert("_id".to_string(), Value::String("last".to_string()));
        only_before.insert("A".to_string(), Value::Int(1));
        only_before.insert("B".to_string(), Value::Int(2));
        let doc_last = Document::from_object(only_before, &limits).expect("valid doc");
        assert_eq!(
            document_to_canonical_json_string(&doc_last).expect("direct"),
            to_canonical_json_string(&Value::Object(doc_last.to_object())).expect("via_object")
        );
    }

    #[test]
    fn document_fieldmap_decimal_serde_and_layout_parity() {
        let d = Decimal::parse("-12345.67890123456789").unwrap();
        let raw = serde_json::to_string(&d).unwrap();
        assert_eq!(
            raw,
            format!(r#"{{"mantissa":{},"scale":{}}}"#, d.mantissa(), d.scale())
        );
        let decoded: Decimal = serde_json::from_str(&raw).unwrap();
        assert_eq!(decoded, d);

        assert_eq!(std::mem::size_of::<Decimal>(), 17);
        assert_eq!(std::mem::align_of::<Decimal>(), 1);
        assert_eq!(std::mem::size_of::<Value>(), 32);
        assert_eq!(std::mem::size_of::<IndexKey>(), 32);
        assert_eq!(std::mem::size_of::<FieldKey>(), 24);
        assert_eq!(std::mem::size_of::<FieldMap>(), 16);
        assert_eq!(std::mem::size_of::<Document>(), 40);

        let limits = Limits::default();
        let mut map = BTreeMap::new();
        map.insert("_id".to_string(), Value::String("doc-1".to_string()));
        map.insert("bucket".to_string(), Value::Int(7));
        map.insert("amount".to_string(), Value::Decimal(d));
        let doc = Document::from_object(map.clone(), &limits).unwrap();
        assert!(doc.fields.is_compact());
        assert_eq!(doc.to_object(), map);
        assert_eq!(
            document_to_canonical_json_string(&doc).unwrap(),
            to_canonical_json_string(&Value::Object(map)).unwrap()
        );
    }

    proptest! {
        #[test]
        fn prop_cmp_i64_f64_consistent_and_never_panics(i in any::<i64>(), raw_f in any::<f64>()) {
            if let Ok(f) = FiniteF64::new(raw_f) {
                let ord = cmp_i64_f64(i, f);
                if let Ok(d_i) = Decimal::new(i128::from(i), 0) {
                    prop_assert_eq!(
                        cmp_numeric(&Value::Decimal(d_i), &Value::Float(f)).unwrap(),
                        ord
                    );
                }
                if i.abs() <= JS_MAX_SAFE_INT {
                    prop_assert_eq!(cmp_i64_f64(i, FiniteF64::new(i as f64).unwrap()), std::cmp::Ordering::Equal);
                }
            }
        }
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
