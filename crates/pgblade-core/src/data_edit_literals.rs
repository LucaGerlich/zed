use crate::data_edit::DataEditError;
use crate::result::CellValue;
use crate::sql_quote::string_literal;

/// Renders a primary key value for a WHERE clause. Plain numbers and booleans are unambiguous.
/// Infinities are quoted so they coerce to the column type. NaN is rejected before rendering,
/// see `reject_nan_key`.
pub(crate) fn key_literal(column_name: &str, value: &CellValue) -> Result<String, DataEditError> {
    match value {
        CellValue::Null => Err(DataEditError::NullPrimaryKey {
            column: column_name.to_string(),
        }),
        CellValue::Boolean(flag) => Ok(flag.to_string()),
        CellValue::Integer(number) => Ok(number.to_string()),
        CellValue::Float(number) if number.is_nan() => Err(DataEditError::NanPrimaryKey),
        CellValue::Float(number) if number.is_infinite() && number.is_sign_positive() => {
            Ok("'Infinity'".to_string())
        }
        CellValue::Float(number) if number.is_infinite() => Ok("'-Infinity'".to_string()),
        CellValue::Float(number) => Ok(number.to_string()),
        CellValue::Unsupported { type_name } => Err(DataEditError::UnsupportedKeyValue {
            type_name: type_name.clone(),
        }),
        other => {
            let text = cell_text(other)?.unwrap_or_default();
            Ok(string_literal(&text))
        }
    }
}

/// The text Postgres accepts as this value's input. `None` means SQL NULL.
fn cell_text(value: &CellValue) -> Result<Option<String>, DataEditError> {
    let text = match value {
        CellValue::Null => return Ok(None),
        CellValue::Boolean(flag) => flag.to_string(),
        CellValue::Integer(number) => number.to_string(),
        CellValue::Float(number) => number.to_string(),
        CellValue::Text(text)
        | CellValue::Numeric(text)
        | CellValue::Json(text)
        | CellValue::Timestamp(text)
        | CellValue::Date(text)
        | CellValue::Time(text)
        | CellValue::Interval(text)
        | CellValue::Uuid(text) => text.clone(),
        CellValue::Bytes(bytes) => format!(
            "\\x{}",
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ),
        CellValue::Array(elements) => array_literal(elements)?,
        CellValue::Unsupported { type_name } => {
            return Err(DataEditError::UnsupportedKeyValue {
                type_name: type_name.clone(),
            });
        }
    };
    Ok(Some(text))
}

fn array_literal(elements: &[CellValue]) -> Result<String, DataEditError> {
    let parts = elements
        .iter()
        .map(array_element)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(format!("{{{}}}", parts.join(",")))
}

fn array_element(element: &CellValue) -> Result<String, DataEditError> {
    let Some(text) = cell_text(element)? else {
        return Ok("NULL".to_string());
    };
    if matches!(element, CellValue::Array(_)) {
        return Ok(text);
    }
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

/// The text an inline editor starts from. NULL is empty, arrays use Postgres array syntax, and
/// values without a known input form are refused.
pub(crate) fn seed_text(value: &CellValue) -> Result<String, DataEditError> {
    Ok(cell_text(value)?.unwrap_or_default())
}
