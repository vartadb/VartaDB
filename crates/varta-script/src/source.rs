use crate::diag::{Diagnostic, DiagnosticCode, Span};
use crate::limits::CompilerLimits;

/// Normalized UTF-8 VartaScript source buffer with precomputed line-start offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    text: String,
    line_starts: Vec<u32>,
}

impl SourceFile {
    /// Validates and loads raw source bytes according to `limits`.
    ///
    /// Enforces `max_source_bytes` before allocation, validates UTF-8, and
    /// normalizes CRLF (`\r\n`) to LF (`\n`).
    pub fn from_bytes(bytes: &[u8], limits: &CompilerLimits) -> Result<Self, Diagnostic> {
        if bytes.len() > limits.max_source_bytes {
            return Err(Diagnostic::error(
                DiagnosticCode::VS0101,
                Span::new(0, 0, 1, 1),
                format!(
                    "source size {} bytes exceeds maximum {} bytes",
                    bytes.len(),
                    limits.max_source_bytes
                ),
            ));
        }

        let raw = std::str::from_utf8(bytes).map_err(|err| {
            let offset = u32::try_from(err.valid_up_to()).unwrap_or(u32::MAX);
            Diagnostic::error(
                DiagnosticCode::VS0102,
                Span::new(offset, offset, 1, 1),
                format!("source is not valid UTF-8 at byte offset {}", offset),
            )
        })?;

        let text = normalize_crlf(raw);
        let line_starts = compute_line_starts(&text);
        Ok(Self { text, line_starts })
    }

    /// Returns the normalized LF source text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Returns the byte length of the normalized source.
    #[must_use]
    pub fn len(&self) -> usize {
        self.text.len()
    }

    /// Returns `true` if the normalized source is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Converts a valid UTF-8 byte offset into `(line, col)` (both 1-based).
    #[must_use]
    pub fn line_col(&self, byte_offset: u32) -> (u32, u32) {
        let clamped = usize::min(byte_offset as usize, self.text.len());
        let line_idx = match self.line_starts.binary_search(&(clamped as u32)) {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx] as usize;
        let slice = &self.text[line_start..clamped];
        let col = slice.chars().count() as u32 + 1;
        (line_idx as u32 + 1, col)
    }

    /// Constructs a [`Span`] from valid UTF-8 byte offsets `[start, end)`.
    #[must_use]
    pub fn span(&self, start: usize, end: usize) -> Span {
        let s = u32::try_from(start).unwrap_or(u32::MAX);
        let e = u32::try_from(end).unwrap_or(u32::MAX);
        let (line, col) = self.line_col(s);
        Span::new(s, e, line, col)
    }
}

fn normalize_crlf(raw: &str) -> String {
    if !raw.contains("\r\n") {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' && chars.peek() == Some(&'\n') {
            chars.next();
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

fn compute_line_starts(text: &str) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            if let Ok(next) = u32::try_from(idx + 1) {
                starts.push(next);
            }
        }
    }
    starts
}
