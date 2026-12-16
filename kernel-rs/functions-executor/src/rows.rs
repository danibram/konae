use serde::{Serialize, Serializer};
use serde_json::Value;

// Both variants serialize as ordinary JSON. Receivers always decode into Value.
#[derive(Debug, Serialize, serde::Deserialize)]
#[serde(untagged, from = "Value")]
pub enum OperationOutput {
    Json(Value),
    Rows(QueryRows),
}

impl From<Value> for OperationOutput {
    fn from(value: Value) -> Self {
        Self::Json(value)
    }
}

impl OperationOutput {
    pub fn into_value(self) -> Value {
        match self {
            Self::Json(value) => value,
            Self::Rows(rows) => Value::Array(rows.into_rows()),
        }
    }

    pub(crate) fn resource(&self) -> Result<&Value, String> {
        match self {
            Self::Json(value) => Ok(value),
            Self::Rows(_) => Err("worker_protocol_error".into()),
        }
    }
}

#[derive(Debug)]
pub struct QueryRows {
    columns: Vec<String>,
    cells: Vec<Value>,
}

impl QueryRows {
    pub fn supports(columns: &[String]) -> bool {
        !columns.is_empty() && columns.windows(2).all(|pair| pair[0] < pair[1])
    }

    pub fn new(columns: Vec<String>, cells: Vec<Value>) -> Option<Self> {
        if !Self::supports(&columns) || !cells.len().is_multiple_of(columns.len()) {
            return None;
        }
        Some(Self { columns, cells })
    }

    pub fn row_count(&self) -> usize {
        self.cells.len() / self.columns.len()
    }

    fn into_rows(self) -> Vec<Value> {
        let count = self.row_count();
        let mut cells = self.cells.into_iter();
        (0..count)
            .map(|_| Value::Object(self.columns.iter().cloned().zip(&mut cells).collect()))
            .collect()
    }
}

impl Serialize for QueryRows {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct Row<'a>(&'a [String], &'a [Value]);
        impl Serialize for Row<'_> {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_map(self.0.iter().zip(self.1))
            }
        }
        serializer.collect_seq(self.cells.chunks_exact(self.columns.len()).map(|cells| Row(&self.columns, cells)))
    }
}
