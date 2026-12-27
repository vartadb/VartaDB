//! Lightweight micro-benchmark measuring `size_of` and process RSS for `N` 2-field
//! document field maps (`BTreeMap<String, Value>` vs `FieldMap`).
//!
//! Run one arm per process under `/usr/bin/time -l` (macOS) or `/usr/bin/time -v` (Linux)
//! so peak RSS reflects a single representation without allocator cross-contamination.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

use varta_types::{Decimal, Document, FieldKey, FieldMap, IndexKey, Limits, RecordId, Value};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("fieldmap");
    let count: usize = args
        .get(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1_000_000);

    println!(
        "SIZE_OF Value={} align={} Decimal={} align={} IndexKey={} align={} RecordId={} Document={} FieldKey={} FieldMap={} Pair_FKV={} BTreeMap_SV={} Pair_SV={}",
        std::mem::size_of::<Value>(),
        std::mem::align_of::<Value>(),
        std::mem::size_of::<Decimal>(),
        std::mem::align_of::<Decimal>(),
        std::mem::size_of::<IndexKey>(),
        std::mem::align_of::<IndexKey>(),
        std::mem::size_of::<RecordId>(),
        std::mem::size_of::<Document>(),
        std::mem::size_of::<FieldKey>(),
        std::mem::size_of::<FieldMap>(),
        std::mem::size_of::<(FieldKey, Value)>(),
        std::mem::size_of::<BTreeMap<String, Value>>(),
        std::mem::size_of::<(String, Value)>(),
    );

    let start = Instant::now();
    match mode {
        "btreemap" => {
            let mut maps: Vec<BTreeMap<String, Value>> = Vec::with_capacity(count);
            for i in 0..count {
                let mut m = BTreeMap::new();
                m.insert("bucket".to_string(), Value::Int((i % 100) as i64));
                m.insert("amount".to_string(), Value::Int(i as i64));
                maps.push(m);
            }
            let build_ms = start.elapsed().as_secs_f64() * 1000.0;
            let mut checksum = 0i64;
            for m in &maps {
                if let Some(Value::Int(v)) = m.get("amount") {
                    checksum = checksum.wrapping_add(*v);
                }
            }
            let lookup_ms = start.elapsed().as_secs_f64() * 1000.0 - build_ms;
            black_box((&maps, checksum));
            println!(
                "BENCH mode=btreemap count={count} build_ms={build_ms:.2} lookup_ms={lookup_ms:.2} checksum={checksum} vec_cap_bytes={}",
                maps.capacity() * std::mem::size_of::<BTreeMap<String, Value>>()
            );
        }
        "fieldmap" => {
            let mut maps: Vec<FieldMap> = Vec::with_capacity(count);
            for i in 0..count {
                let m: FieldMap = [
                    ("amount".to_string(), Value::Int(i as i64)),
                    ("bucket".to_string(), Value::Int((i % 100) as i64)),
                ]
                .into_iter()
                .collect();
                maps.push(m);
            }
            let build_ms = start.elapsed().as_secs_f64() * 1000.0;
            let mut checksum = 0i64;
            for m in &maps {
                if let Some(Value::Int(v)) = m.get("amount") {
                    checksum = checksum.wrapping_add(*v);
                }
            }
            let lookup_ms = start.elapsed().as_secs_f64() * 1000.0 - build_ms;
            black_box((&maps, checksum));
            println!(
                "BENCH mode=fieldmap count={count} build_ms={build_ms:.2} lookup_ms={lookup_ms:.2} checksum={checksum} vec_cap_bytes={} payload_slice_bytes={}",
                maps.capacity() * std::mem::size_of::<FieldMap>(),
                count * 2 * std::mem::size_of::<(FieldKey, Value)>()
            );
        }
        "fieldmap_insert" => {
            let mut maps: Vec<FieldMap> = Vec::with_capacity(count);
            for i in 0..count {
                let mut m = FieldMap::new();
                m.insert("bucket".to_string(), Value::Int((i % 100) as i64));
                m.insert("amount".to_string(), Value::Int(i as i64));
                maps.push(m);
            }
            let build_ms = start.elapsed().as_secs_f64() * 1000.0;
            let mut checksum = 0i64;
            for m in &maps {
                if let Some(Value::Int(v)) = m.get("amount") {
                    checksum = checksum.wrapping_add(*v);
                }
            }
            let lookup_ms = start.elapsed().as_secs_f64() * 1000.0 - build_ms;
            black_box((&maps, checksum));
            println!(
                "BENCH mode=fieldmap_insert count={count} build_ms={build_ms:.2} lookup_ms={lookup_ms:.2} checksum={checksum} vec_cap_bytes={} payload_slice_bytes={}",
                maps.capacity() * std::mem::size_of::<FieldMap>(),
                count * 2 * std::mem::size_of::<(FieldKey, Value)>()
            );
        }
        "doc_from_object" => {
            let limits = Limits::default();
            let mut docs: Vec<Document> = Vec::with_capacity(count);
            for i in 0..count {
                let mut obj = BTreeMap::new();
                obj.insert("_id".to_string(), Value::String(format!("d{i:07}")));
                obj.insert("bucket".to_string(), Value::Int((i % 100) as i64));
                obj.insert("amount".to_string(), Value::Int(i as i64));
                if let Ok(doc) = Document::from_object(obj, &limits) {
                    docs.push(doc);
                }
            }
            let build_ms = start.elapsed().as_secs_f64() * 1000.0;
            let mut checksum = 0i64;
            for d in &docs {
                if let Some(Value::Int(v)) = d.fields.get("amount") {
                    checksum = checksum.wrapping_add(*v);
                }
            }
            let lookup_ms = start.elapsed().as_secs_f64() * 1000.0 - build_ms;
            black_box((&docs, checksum));
            println!(
                "BENCH mode=doc_from_object count={count} build_ms={build_ms:.2} lookup_ms={lookup_ms:.2} checksum={checksum} vec_cap_bytes={} payload_slice_bytes={}",
                docs.capacity() * std::mem::size_of::<Document>(),
                count * 2 * std::mem::size_of::<(FieldKey, Value)>()
            );
        }
        other => {
            println!("unknown mode: {other}");
        }
    }
}
