/// Metadata for a single column in a result set.
#[derive(Debug, Clone)]
pub struct ColumnMeta {
    pub name: String,
    pub type_name: String,
    pub nullable: bool,
}

/// A single cell value in a result row.
/// Extended with more variants as PgBlade supports more Postgres types.
#[derive(Debug, Clone, PartialEq)]
pub enum CellValue {
    Null,
    Boolean(bool),
    Integer(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    Json(String),
    Timestamp(String),
    Date(String),
    Time(String),
    Uuid(String),
    Array(Vec<CellValue>),
    Numeric(String),
    Interval(String),
    Unsupported { type_name: String },
}

impl CellValue {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Render the cell as a display string for the result grid.
    pub fn display(&self) -> String {
        match self {
            Self::Null => "NULL".to_string(),
            Self::Boolean(b) => b.to_string(),
            Self::Integer(i) => i.to_string(),
            Self::Float(f) => f.to_string(),
            Self::Text(s) => s.clone(),
            Self::Bytes(b) => format!("\\x{}", hex_encode(b)),
            Self::Json(s) => s.clone(),
            Self::Timestamp(s)
            | Self::Date(s)
            | Self::Time(s)
            | Self::Uuid(s)
            | Self::Numeric(s)
            | Self::Interval(s) => s.clone(),
            Self::Unsupported { type_name } => format!("<{type_name}>"),
            Self::Array(items) => {
                let inner: Vec<String> = items.iter().map(|v| v.display()).collect();
                format!("{{{}}}", inner.join(","))
            }
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A page of query results. The result grid renders one page at a time.
#[derive(Debug, Clone)]
pub struct ResultPage {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<CellValue>>,
    pub page_index: u32,
    pub has_more: bool,
}

/// Rows a metadata query keeps for display. Later rows are counted but not kept.
pub const METADATA_ROW_CAP: usize = 5_000;

/// A complete result set (may span multiple pages for display).
#[derive(Debug, Clone)]
pub struct ResultSet {
    pub columns: Vec<ColumnMeta>,
    /// At most `METADATA_ROW_CAP` rows.
    pub rows: Vec<Vec<CellValue>>,
    /// Every row the statement returned, including those dropped from `rows`.
    pub total_rows: u64,
    /// Rows were dropped because `rows` reached the cap.
    pub truncated: bool,
}

/// Names one open result cursor on a user connection. Opaque to callers; each cursor a
/// connection opens gets a new token, so a token outlives its cursor only as a stale value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CursorToken(u64);

impl CursorToken {
    pub fn new(generation: u64) -> Self {
        Self(generation)
    }
}

/// Outcome of executing a statement on the user connection.
#[derive(Debug, Clone)]
pub enum ExecutionOutcome {
    Rows {
        columns: Vec<ColumnMeta>,
        rows: Vec<Vec<CellValue>>,
        /// More rows can be fetched with `fetch_more`.
        has_more: bool,
        /// Set exactly when `has_more` is true: the cursor that `fetch_more` and
        /// `close_cursor` must name. A later query on the same connection replaces it.
        cursor: Option<CursorToken>,
        /// Rows were dropped because a non-cursor statement exceeded the cap.
        truncated: bool,
    },
    Command {
        rows_affected: Option<u64>,
    },
}
