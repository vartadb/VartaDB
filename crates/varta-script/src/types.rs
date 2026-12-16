use serde::{Deserialize, Serialize};
use varta_types::{Date, Decimal, Timestamp};

/// Interned type identifier in [`TypeTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TyId(pub u32);

/// Nominal record declaration identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RecordId(pub u32);

/// Static type representation in VartaScript (`VS-LANG-001` §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TypeKind {
    Bool,
    Int,
    Decimal,
    Text,
    Bytes,
    Date,
    Timestamp,
    Unit,
    Error,
    List(TyId),
    Option(TyId),
    Record(RecordId),
}

/// Nominal record definition (`record Name: ...`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordDef {
    pub name: String,
    pub fields: Vec<(String, TyId)>,
}

/// Interned type and nominal record table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeTable {
    pub types: Vec<TypeKind>,
    pub records: Vec<RecordDef>,
}

impl Default for TypeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeTable {
    pub const BOOL: TyId = TyId(0);
    pub const INT: TyId = TyId(1);
    pub const DECIMAL: TyId = TyId(2);
    pub const TEXT: TyId = TyId(3);
    pub const BYTES: TyId = TyId(4);
    pub const DATE: TyId = TyId(5);
    pub const TIMESTAMP: TyId = TyId(6);
    pub const UNIT: TyId = TyId(7);
    pub const ERROR: TyId = TyId(8);

    /// Creates a [`TypeTable`] pre-populated with all primitive types.
    #[must_use]
    pub fn new() -> Self {
        Self {
            types: vec![
                TypeKind::Bool,
                TypeKind::Int,
                TypeKind::Decimal,
                TypeKind::Text,
                TypeKind::Bytes,
                TypeKind::Date,
                TypeKind::Timestamp,
                TypeKind::Unit,
                TypeKind::Error,
            ],
            records: Vec::new(),
        }
    }

    /// Returns the [`TypeKind`] for `id`, if valid.
    #[must_use]
    pub fn get(&self, id: TyId) -> Option<TypeKind> {
        self.types.get(id.0 as usize).copied()
    }

    /// Interns `List[elem]`.
    pub fn intern_list(&mut self, elem: TyId) -> TyId {
        self.intern(TypeKind::List(elem))
    }

    /// Interns `Option[inner]`.
    pub fn intern_option(&mut self, inner: TyId) -> TyId {
        self.intern(TypeKind::Option(inner))
    }

    /// Interns `Record(rec_id)`.
    pub fn intern_record(&mut self, rec_id: RecordId) -> TyId {
        self.intern(TypeKind::Record(rec_id))
    }

    fn intern(&mut self, kind: TypeKind) -> TyId {
        if let Some(idx) = self.types.iter().position(|t| *t == kind) {
            return TyId(u32::try_from(idx).unwrap_or(u32::MAX));
        }
        let id = TyId(u32::try_from(self.types.len()).unwrap_or(u32::MAX));
        self.types.push(kind);
        id
    }

    /// Returns `true` if `ty` supports `==` and `!=` (`VS-LANG-001` §5: scalars + `Option[T]` of comparable `T`; no `List`/`Record`/`Unit`/`Error`).
    #[must_use]
    pub fn is_eq_comparable(&self, ty: TyId) -> bool {
        let mut cur = ty;
        // Bounded iterative unwrap for Option[Option[...]]
        for _ in 0..=self.types.len() {
            match self.get(cur) {
                Some(
                    TypeKind::Bool
                    | TypeKind::Int
                    | TypeKind::Decimal
                    | TypeKind::Text
                    | TypeKind::Bytes
                    | TypeKind::Date
                    | TypeKind::Timestamp,
                ) => return true,
                Some(TypeKind::Option(inner)) => cur = inner,
                Some(
                    TypeKind::List(_) | TypeKind::Record(_) | TypeKind::Unit | TypeKind::Error,
                )
                | None => return false,
            }
        }
        false
    }

    /// Returns `true` if `ty` supports `<`, `<=`, `>`, `>=` (`Int`, `Decimal`, `Text`, `Date`, `Timestamp`).
    #[must_use]
    pub fn is_orderable(&self, ty: TyId) -> bool {
        matches!(
            self.get(ty),
            Some(
                TypeKind::Int
                    | TypeKind::Decimal
                    | TypeKind::Text
                    | TypeKind::Date
                    | TypeKind::Timestamp
            )
        )
    }

    /// Human-readable type name for diagnostics.
    #[must_use]
    pub fn display_name(&self, ty: TyId) -> String {
        match self.get(ty) {
            Some(TypeKind::Bool) => "Bool".to_string(),
            Some(TypeKind::Int) => "Int".to_string(),
            Some(TypeKind::Decimal) => "Decimal".to_string(),
            Some(TypeKind::Text) => "Text".to_string(),
            Some(TypeKind::Bytes) => "Bytes".to_string(),
            Some(TypeKind::Date) => "Date".to_string(),
            Some(TypeKind::Timestamp) => "Timestamp".to_string(),
            Some(TypeKind::Unit) => "Unit".to_string(),
            Some(TypeKind::Error) => "Error".to_string(),
            Some(TypeKind::List(inner)) => format!("List[{}]", self.display_name(inner)),
            Some(TypeKind::Option(inner)) => format!("Option[{}]", self.display_name(inner)),
            Some(TypeKind::Record(rec_id)) => self
                .records
                .get(rec_id.0 as usize)
                .map_or_else(|| format!("Record#{}", rec_id.0), |r| r.name.clone()),
            None => format!("<invalid-type:{}>", ty.0),
        }
    }
}

/// Runtime value in the VartaScript pure interpreter (`VS-LANG-001` §5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Decimal(Decimal),
    Text(String),
    Bytes(Vec<u8>),
    Date(Date),
    Timestamp(Timestamp),
    List(Vec<Value>),
    Option(Option<Box<Value>>),
    Record {
        type_id: RecordId,
        fields: Vec<Value>,
    },
    Unit,
    Error {
        code: String,
        message: String,
    },
}

impl Value {
    /// Computes an accurate conservative byte-size estimate including heap buffers and
    /// retained capacity using an explicit stack (no recursion).
    #[must_use]
    pub fn deep_byte_size(&self) -> usize {
        let mut total = 0usize;
        let mut stack = vec![self];
        while let Some(v) = stack.pop() {
            total = total.saturating_add(std::mem::size_of::<Self>());
            match v {
                Self::Bool(_)
                | Self::Int(_)
                | Self::Decimal(_)
                | Self::Date(_)
                | Self::Timestamp(_)
                | Self::Unit => {}
                Self::Text(s) => {
                    total = total.saturating_add(s.capacity());
                }
                Self::Bytes(b) => {
                    total = total.saturating_add(b.capacity());
                }
                Self::List(items) => {
                    total = total.saturating_add(
                        items.capacity().saturating_mul(std::mem::size_of::<Self>()),
                    );
                    for item in items {
                        stack.push(item);
                    }
                }
                Self::Option(Some(inner)) => {
                    total = total.saturating_add(std::mem::size_of::<Self>());
                    stack.push(inner.as_ref());
                }
                Self::Option(None) => {}
                Self::Record { fields, .. } => {
                    total = total.saturating_add(
                        fields
                            .capacity()
                            .saturating_mul(std::mem::size_of::<Self>()),
                    );
                    for f in fields {
                        stack.push(f);
                    }
                }
                Self::Error { code, message } => {
                    total = total
                        .saturating_add(code.capacity())
                        .saturating_add(message.capacity());
                }
            }
        }
        total
    }
}
