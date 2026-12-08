//! Configurable resource and structural bounds enforced across VartaDB.

use serde::{Deserialize, Serialize};

/// Structural and resource limits enforced on inputs, documents, and queries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Maximum nesting depth for nested objects/arrays.
    pub max_nesting_depth: usize,
    /// Maximum serialized/estimated byte size of a single document.
    pub max_document_bytes: usize,
    /// Maximum number of fields in a single object.
    pub max_object_fields: usize,
    /// Maximum number of elements in a single array.
    pub max_array_elements: usize,
    /// Maximum length in bytes of a record `_id`.
    pub max_id_bytes: usize,
    /// Maximum length in bytes of a collection or field identifier.
    pub max_identifier_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_nesting_depth: 32,
            max_document_bytes: 1024 * 1024, // 1 MiB
            max_object_fields: 1024,
            max_array_elements: 10_000,
            max_id_bytes: 256,
            max_identifier_bytes: 128,
        }
    }
}
