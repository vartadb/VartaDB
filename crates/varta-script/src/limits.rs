use serde::{Deserialize, Serialize};

/// Resource and complexity limits for the VartaScript compiler frontend (`EP03-A`).
///
/// Defaults match `VS-LANG-001` §12 and `VS-ARCH-001` §9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompilerLimits {
    /// Maximum input source size in bytes before allocation (default: 256 KiB).
    pub max_source_bytes: usize,
    /// Maximum number of lexical tokens produced for a single source file.
    pub max_tokens: usize,
    /// Maximum number of AST nodes allocated in `AstArena` (default: 50,000).
    pub max_ast_nodes: usize,
    /// Maximum parser nesting depth (default: 128).
    pub max_parse_depth: usize,
    /// Maximum diagnostics retained per compile (default: 32).
    pub max_errors: usize,
    /// Maximum decoded byte length of a single string or query template literal.
    pub max_string_bytes: usize,
}

impl Default for CompilerLimits {
    fn default() -> Self {
        Self {
            max_source_bytes: 256 * 1024,
            max_tokens: 131_072,
            max_ast_nodes: 50_000,
            max_parse_depth: 128,
            max_errors: 32,
            max_string_bytes: 256 * 1024,
        }
    }
}
