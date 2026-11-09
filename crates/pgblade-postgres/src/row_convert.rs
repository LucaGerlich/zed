use std::error::Error;
use std::net::{Ipv4Addr, Ipv6Addr};

use pgblade_core::result::{CellValue, ColumnMeta};
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, Kind, Type};

type DecodeError = Box<dyn Error + Sync + Send>;

const MICROS_PER_SECOND: i64 = 1_000_000;
const MICROS_PER_MINUTE: i64 = 60 * MICROS_PER_SECOND;
const MICROS_PER_HOUR: i64 = 60 * MICROS_PER_MINUTE;
const MICROS_PER_DAY: i64 = 24 * MICROS_PER_HOUR;
/// Days between 1970-01-01 and the Postgres epoch 2000-01-01.
const POSTGRES_EPOCH_DAYS_FROM_UNIX: i64 = 10_957;

/// Extract column metadata from a prepared statement's columns.
pub fn extract_columns(columns: &[tokio_postgres::Column]) -> Vec<ColumnMeta> {
    columns
        .iter()
        .map(|col| ColumnMeta {
            name: col.name().to_string(),
            type_name: display_type_name(col.type_()),
            nullable: true, // tokio-postgres doesn't expose nullability from Statement
        })
        .collect()
}

fn display_type_name(pg_type: &Type) -> String {
    match pg_type.kind() {
        Kind::Array(member) => format!("{}[]", display_type_name(member)),
        _ => pg_type.name().to_string(),
    }
}

/// Convert a single row into a Vec<CellValue>, one per column.
///
/// A non-NULL value never becomes `CellValue::Null`: undecodable values
/// become `CellValue::Unsupported`.
pub fn convert_row(row: &Row) -> Vec<CellValue> {
    row.columns()
        .iter()
        .enumerate()
        .map(|(index, column)| match row.try_get::<_, PgCell>(index) {
            Ok(PgCell(value)) => value,
            Err(error) => {
                tracing::warn!(
                    column = column.name(),
                    type_name = column.type_().name(),
                    %error,
                    "failed to decode column value"
                );
                CellValue::Unsupported {
                    type_name: display_type_name(column.type_()),
                }
            }
        })
        .collect()
}

/// Decodes any Postgres value from the binary wire format into a `CellValue`.
struct PgCell(CellValue);

impl<'a> FromSql<'a> for PgCell {
    fn from_sql(pg_type: &Type, raw: &'a [u8]) -> Result<Self, DecodeError> {
        decode_value(pg_type, raw).map(PgCell)
    }

    fn from_sql_null(_pg_type: &Type) -> Result<Self, DecodeError> {
        Ok(PgCell(CellValue::Null))
    }

    fn accepts(_pg_type: &Type) -> bool {
        true
    }
}

fn decode_value(pg_type: &Type, raw: &[u8]) -> Result<CellValue, DecodeError> {
    match pg_type.kind() {
        Kind::Enum(_) => return Ok(CellValue::Text(utf8(raw)?)),
        Kind::Domain(underlying) => return decode_value(underlying, raw),
        Kind::Array(member) => return decode_array(member, raw),
        Kind::Range(member) => return decode_range(member, raw),
        _ => {}
    }

    let value = match *pg_type {
        Type::BOOL => CellValue::Boolean(fixed::<1>(raw)?[0] != 0),
        Type::INT2 => CellValue::Integer(i16::from_be_bytes(fixed(raw)?).into()),
        Type::INT4 => CellValue::Integer(i32::from_be_bytes(fixed(raw)?).into()),
        Type::OID
        | Type::XID
        | Type::CID
        | Type::REGPROC
        | Type::REGPROCEDURE
        | Type::REGCLASS
        | Type::REGTYPE
        | Type::REGNAMESPACE
        | Type::REGROLE => CellValue::Integer(u32::from_be_bytes(fixed(raw)?).into()),
        Type::INT8 => CellValue::Integer(i64::from_be_bytes(fixed(raw)?)),
        Type::FLOAT4 => CellValue::Float(float4_as_f64(f32::from_be_bytes(fixed(raw)?))?),
        Type::FLOAT8 => CellValue::Float(f64::from_be_bytes(fixed(raw)?)),
        Type::NUMERIC => CellValue::Numeric(decode_numeric(raw)?),
        Type::MONEY => CellValue::Numeric(format_money(i64::from_be_bytes(fixed(raw)?))),
        Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME | Type::UNKNOWN | Type::XML => {
            CellValue::Text(utf8(raw)?)
        }
        Type::CHAR => CellValue::Text(utf8(&fixed::<1>(raw)?)?),
        Type::XID8 => {
            let value = u64::from_be_bytes(fixed(raw)?);
            match i64::try_from(value) {
                Ok(integer) => CellValue::Integer(integer),
                Err(_) => CellValue::Text(value.to_string()),
            }
        }
        Type::PG_LSN => CellValue::Text(format_lsn(u64::from_be_bytes(fixed(raw)?))),
        Type::BIT | Type::VARBIT => CellValue::Text(decode_bit_string(raw)?),
        Type::JSON => CellValue::Json(utf8(raw)?),
        Type::JSONB => match raw.split_first() {
            Some((1, text)) => CellValue::Json(utf8(text)?),
            _ => return Err("unsupported jsonb version".into()),
        },
        Type::BYTEA => CellValue::Bytes(raw.to_vec()),
        Type::UUID => CellValue::Uuid(uuid::Uuid::from_bytes(fixed(raw)?).to_string()),
        Type::DATE => decode_date(i32::from_be_bytes(fixed(raw)?)),
        Type::TIME => CellValue::Time(format_time_of_day(i64::from_be_bytes(fixed(raw)?))?),
        Type::TIMETZ => CellValue::Time(decode_timetz(raw)?),
        Type::TIMESTAMP => decode_timestamp(i64::from_be_bytes(fixed(raw)?), ""),
        Type::TIMESTAMPTZ => decode_timestamp(i64::from_be_bytes(fixed(raw)?), "+00"),
        Type::INTERVAL => CellValue::Interval(decode_interval(raw)?),
        Type::INET => CellValue::Text(decode_inet(raw, false)?),
        Type::CIDR => CellValue::Text(decode_inet(raw, true)?),
        Type::MACADDR => CellValue::Text(format_mac(&fixed::<6>(raw)?)),
        Type::MACADDR8 => CellValue::Text(format_mac(&fixed::<8>(raw)?)),
        _ if pg_type.name() == "citext" => CellValue::Text(utf8(raw)?),
        _ => CellValue::Unsupported {
            type_name: pg_type.name().to_string(),
        },
    };
    Ok(value)
}

fn utf8(raw: &[u8]) -> Result<String, DecodeError> {
    Ok(std::str::from_utf8(raw)?.to_string())
}

fn fixed<const N: usize>(raw: &[u8]) -> Result<[u8; N], DecodeError> {
    raw.try_into()
        .map_err(|_| format!("expected {N} bytes, got {}", raw.len()).into())
}

struct Reader<'a> {
    remaining: &'a [u8],
}

impl<'a> Reader<'a> {
    fn new(raw: &'a [u8]) -> Self {
        Self { remaining: raw }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], DecodeError> {
        if self.remaining.len() < count {
            return Err("unexpected end of value".into());
        }
        let (head, tail) = self.remaining.split_at(count);
        self.remaining = tail;
        Ok(head)
    }

    fn i16(&mut self) -> Result<i16, DecodeError> {
        Ok(i16::from_be_bytes(fixed(self.take(2)?)?))
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_be_bytes(fixed(self.take(2)?)?))
    }

    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_be_bytes(fixed(self.take(4)?)?))
    }

    fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_be_bytes(fixed(self.take(8)?)?))
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    /// Reads a length-prefixed element; `None` for a NULL (length -1).
    fn optional_element(&mut self) -> Result<Option<&'a [u8]>, DecodeError> {
        let length = self.i32()?;
        if length == -1 {
            return Ok(None);
        }
        let length = usize::try_from(length).map_err(|_| "negative element length")?;
        self.take(length).map(Some)
    }

    fn is_empty(&self) -> bool {
        self.remaining.is_empty()
    }
}

fn decode_numeric(raw: &[u8]) -> Result<String, DecodeError> {
    const SIGN_NEGATIVE: u16 = 0x4000;
    const SIGN_NAN: u16 = 0xC000;
    const SIGN_POSITIVE_INFINITY: u16 = 0xD000;
    const SIGN_NEGATIVE_INFINITY: u16 = 0xF000;

    let mut reader = Reader::new(raw);
    let digit_count = usize::try_from(reader.i16()?).map_err(|_| "negative numeric digit count")?;
    let weight = i32::from(reader.i16()?);
    let sign = reader.u16()?;
    let display_scale = usize::from(reader.u16()?);

    match sign {
        SIGN_NAN => return Ok("NaN".to_string()),
        SIGN_POSITIVE_INFINITY => return Ok("Infinity".to_string()),
        SIGN_NEGATIVE_INFINITY => return Ok("-Infinity".to_string()),
        0 | SIGN_NEGATIVE => {}
        other => return Err(format!("invalid numeric sign {other:#06x}").into()),
    }

    let mut digits = Vec::with_capacity(digit_count);
    for _ in 0..digit_count {
        let group = reader.i16()?;
        if !(0..10_000).contains(&group) {
            return Err(format!("invalid numeric digit group {group}").into());
        }
        digits.push(group);
    }
    if !reader.is_empty() {
        return Err("trailing bytes in numeric value".into());
    }

    let group_at = |group_weight: i32| -> i16 {
        usize::try_from(weight - group_weight)
            .ok()
            .and_then(|index| digits.get(index))
            .copied()
            .unwrap_or(0)
    };

    let mut text = String::new();
    if sign == SIGN_NEGATIVE {
        text.push('-');
    }

    if weight < 0 {
        text.push('0');
    } else {
        for (position, group_weight) in (0..=weight).rev().enumerate() {
            let group = group_at(group_weight);
            if position == 0 {
                text.push_str(&group.to_string());
            } else {
                text.push_str(&format!("{group:04}"));
            }
        }
    }

    if display_scale > 0 {
        let mut fraction = String::new();
        let mut group_weight = -1;
        while fraction.len() < display_scale {
            fraction.push_str(&format!("{:04}", group_at(group_weight)));
            group_weight -= 1;
        }
        fraction.truncate(display_scale);
        text.push('.');
        text.push_str(&fraction);
    }
    Ok(text)
}

fn format_money(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let magnitude = cents.unsigned_abs();
    format!("{sign}{}.{:02}", magnitude / 100, magnitude % 100)
}

/// Converts days since 1970-01-01 to a proleptic Gregorian (year, month, day).
fn civil_from_unix_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_index + 2) / 5 + 1) as u32;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Returns the calendar date without any era suffix, and whether it is BC.
fn format_date_parts(days_since_postgres_epoch: i64) -> (String, bool) {
    let (year, month, day) =
        civil_from_unix_days(days_since_postgres_epoch + POSTGRES_EPOCH_DAYS_FROM_UNIX);
    if year <= 0 {
        (format!("{:04}-{month:02}-{day:02}", 1 - year), true)
    } else {
        (format!("{year:04}-{month:02}-{day:02}"), false)
    }
}

/// The BC marker belongs at the very end of a value, after any time or zone.
fn with_era(text: String, is_bc: bool) -> String {
    if is_bc { format!("{text} BC") } else { text }
}

fn format_date(days_since_postgres_epoch: i64) -> String {
    let (date, is_bc) = format_date_parts(days_since_postgres_epoch);
    with_era(date, is_bc)
}

/// Formats an f32 with its shortest round-trip digits, so `0.1::float4` shows `0.1`
/// instead of the f64 widening `0.10000000149011612`.
fn float4_as_f64(value: f32) -> Result<f64, DecodeError> {
    Ok(value.to_string().parse::<f64>()?)
}

/// Formats a pg_lsn like psql does, e.g. `0/16B3748`.
fn format_lsn(value: u64) -> String {
    format!("{:X}/{:X}", value >> 32, value & 0xFFFF_FFFF)
}

/// Decodes a bit or varbit value: an i32 bit length followed by the bits packed MSB first.
fn decode_bit_string(raw: &[u8]) -> Result<String, DecodeError> {
    let mut reader = Reader::new(raw);
    let bit_length = usize::try_from(reader.i32()?).map_err(|_| "negative bit length")?;
    let bytes = reader.take(bit_length.div_ceil(8))?;
    Ok(bytes
        .iter()
        .flat_map(|byte| (0..8).map(move |bit| (byte >> (7 - bit)) & 1))
        .take(bit_length)
        .map(|bit| if bit == 1 { '1' } else { '0' })
        .collect())
}

fn decode_date(days: i32) -> CellValue {
    match days {
        i32::MAX => CellValue::Text("infinity".to_string()),
        i32::MIN => CellValue::Text("-infinity".to_string()),
        _ => CellValue::Date(format_date(i64::from(days))),
    }
}

fn format_time_of_day(micros: i64) -> Result<String, DecodeError> {
    if !(0..=MICROS_PER_DAY).contains(&micros) {
        return Err("time of day out of range".into());
    }
    Ok(format_clock(micros.unsigned_abs()))
}

/// Takes an unsigned magnitude so that the interval minimum (`i64::MIN`) cannot wrap.
fn format_clock(micros: u64) -> String {
    let hours = micros / MICROS_PER_HOUR.unsigned_abs();
    let minutes = micros % MICROS_PER_HOUR.unsigned_abs() / MICROS_PER_MINUTE.unsigned_abs();
    let seconds = micros % MICROS_PER_MINUTE.unsigned_abs() / MICROS_PER_SECOND.unsigned_abs();
    let fraction = micros % MICROS_PER_SECOND.unsigned_abs();
    format!(
        "{hours:02}:{minutes:02}:{seconds:02}{}",
        format_fraction(fraction)
    )
}

fn format_fraction(microseconds: u64) -> String {
    if microseconds == 0 {
        return String::new();
    }
    let digits = format!("{microseconds:06}");
    format!(".{}", digits.trim_end_matches('0'))
}

fn decode_timetz(raw: &[u8]) -> Result<String, DecodeError> {
    let mut reader = Reader::new(raw);
    let micros = reader.i64()?;
    let seconds_west = reader.i32()?;
    let clock = format_time_of_day(micros)?;

    let seconds_east = -i64::from(seconds_west);
    let sign = if seconds_east < 0 { '-' } else { '+' };
    let magnitude = seconds_east.abs();
    let (hours, minutes, seconds) = (magnitude / 3600, magnitude % 3600 / 60, magnitude % 60);
    let mut offset = format!("{sign}{hours:02}");
    if minutes != 0 || seconds != 0 {
        offset.push_str(&format!(":{minutes:02}"));
    }
    if seconds != 0 {
        offset.push_str(&format!(":{seconds:02}"));
    }
    Ok(format!("{clock}{offset}"))
}

fn decode_timestamp(micros: i64, suffix: &str) -> CellValue {
    match micros {
        i64::MAX => return CellValue::Text("infinity".to_string()),
        i64::MIN => return CellValue::Text("-infinity".to_string()),
        _ => {}
    }
    let days = micros.div_euclid(MICROS_PER_DAY);
    let time_of_day = micros.rem_euclid(MICROS_PER_DAY).unsigned_abs();
    let (date, is_bc) = format_date_parts(days);
    CellValue::Timestamp(with_era(
        format!("{date} {}{suffix}", format_clock(time_of_day)),
        is_bc,
    ))
}

fn decode_interval(raw: &[u8]) -> Result<String, DecodeError> {
    let mut reader = Reader::new(raw);
    let micros = reader.i64()?;
    let days = reader.i32()?;
    let months = reader.i32()?;
    Ok(format_interval(micros, days, months))
}

/// Formats like Postgres' default `IntervalStyle = postgres`.
fn format_interval(micros: i64, days: i32, months: i32) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut previous_negative = false;

    let mut push_unit = |value: i64, singular: &str| {
        if value == 0 {
            return;
        }
        let sign = if previous_negative && value > 0 {
            "+"
        } else {
            ""
        };
        let plural = if value == 1 { "" } else { "s" };
        parts.push(format!("{sign}{value} {singular}{plural}"));
        previous_negative = value < 0;
    };
    push_unit(i64::from(months / 12), "year");
    push_unit(i64::from(months % 12), "mon");
    push_unit(i64::from(days), "day");

    if micros != 0 || parts.is_empty() {
        let sign = if micros < 0 {
            "-"
        } else if previous_negative {
            "+"
        } else {
            ""
        };
        parts.push(format!("{sign}{}", format_clock(micros.unsigned_abs())));
    }
    parts.join(" ")
}

fn decode_inet(raw: &[u8], is_cidr: bool) -> Result<String, DecodeError> {
    const FAMILY_IPV4: u8 = 2;
    const FAMILY_IPV6: u8 = 3;

    let mut reader = Reader::new(raw);
    let family = reader.u8()?;
    let prefix_length = reader.u8()?;
    let _is_cidr_flag = reader.u8()?;
    let address_length = usize::from(reader.u8()?);
    let address_bytes = reader.take(address_length)?;

    let (address, full_length) = match family {
        FAMILY_IPV4 => (Ipv4Addr::from(fixed::<4>(address_bytes)?).to_string(), 32),
        FAMILY_IPV6 => (Ipv6Addr::from(fixed::<16>(address_bytes)?).to_string(), 128),
        other => return Err(format!("unknown inet family {other}").into()),
    };
    if prefix_length > full_length {
        return Err("inet prefix length out of range".into());
    }
    if is_cidr || prefix_length != full_length {
        Ok(format!("{address}/{prefix_length}"))
    } else {
        Ok(address)
    }
}

fn format_mac(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Postgres' MAXDIM.
const MAX_ARRAY_DIMENSIONS: usize = 6;
/// Every array element carries at least its 4-byte length prefix.
const MIN_ARRAY_ELEMENT_BYTES: usize = 4;

fn decode_array(member: &Type, raw: &[u8]) -> Result<CellValue, DecodeError> {
    let mut reader = Reader::new(raw);
    let dimension_count = reader.i32()?;
    let _flags = reader.i32()?;
    let _member_oid = reader.i32()?;
    if dimension_count == 0 {
        return Ok(CellValue::Array(Vec::new()));
    }
    let dimension_count = usize::try_from(dimension_count)
        .ok()
        .filter(|count| *count <= MAX_ARRAY_DIMENSIONS)
        .ok_or("array dimension count out of range")?;

    let mut lengths = Vec::with_capacity(dimension_count);
    let mut element_count: usize = 1;
    for _ in 0..dimension_count {
        let length = usize::try_from(reader.i32()?).map_err(|_| "negative array length")?;
        let _lower_bound = reader.i32()?;
        if length == 0 {
            return Err("array dimension has zero length".into());
        }
        element_count = element_count
            .checked_mul(length)
            .ok_or("array element count overflows")?;
        lengths.push(length);
    }
    if element_count > reader.remaining.len() / MIN_ARRAY_ELEMENT_BYTES {
        return Err("array element count exceeds value size".into());
    }

    let value = decode_array_level(member, &mut reader, &lengths)?;
    if !reader.is_empty() {
        return Err("trailing bytes in array value".into());
    }
    Ok(value)
}

fn decode_array_level(
    member: &Type,
    reader: &mut Reader<'_>,
    lengths: &[usize],
) -> Result<CellValue, DecodeError> {
    let Some((&length, inner_lengths)) = lengths.split_first() else {
        return Err("array has no dimensions".into());
    };
    let mut items = Vec::new();
    for _ in 0..length {
        if inner_lengths.is_empty() {
            items.push(match reader.optional_element()? {
                Some(element) => decode_value(member, element)?,
                None => CellValue::Null,
            });
        } else {
            items.push(decode_array_level(member, reader, inner_lengths)?);
        }
    }
    Ok(CellValue::Array(items))
}

fn decode_range(member: &Type, raw: &[u8]) -> Result<CellValue, DecodeError> {
    const EMPTY: u8 = 0x01;
    const LOWER_INCLUSIVE: u8 = 0x02;
    const UPPER_INCLUSIVE: u8 = 0x04;
    const LOWER_INFINITE: u8 = 0x08;
    const UPPER_INFINITE: u8 = 0x10;

    let mut reader = Reader::new(raw);
    let flags = reader.u8()?;
    if flags & EMPTY != 0 {
        return Ok(CellValue::Text("empty".to_string()));
    }

    let mut read_bound = |infinite: bool| -> Result<String, DecodeError> {
        if infinite {
            return Ok(String::new());
        }
        let element = reader.optional_element()?.ok_or("range bound is NULL")?;
        Ok(quote_range_bound(&decode_value(member, element)?.display()))
    };
    let lower = read_bound(flags & LOWER_INFINITE != 0)?;
    let upper = read_bound(flags & UPPER_INFINITE != 0)?;

    let open = if flags & LOWER_INCLUSIVE != 0 {
        '['
    } else {
        '('
    };
    let close = if flags & UPPER_INCLUSIVE != 0 {
        ']'
    } else {
        ')'
    };
    Ok(CellValue::Text(format!("{open}{lower},{upper}{close}")))
}

fn quote_range_bound(text: &str) -> String {
    let needs_quotes = text.is_empty()
        || text
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, ',' | '(' | ')' | '[' | ']' | '"' | '\\'));
    if !needs_quotes {
        return text.to_string();
    }
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numeric_bytes(weight: i16, sign: u16, display_scale: u16, digits: &[i16]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(digits.len() as i16).to_be_bytes());
        bytes.extend_from_slice(&weight.to_be_bytes());
        bytes.extend_from_slice(&sign.to_be_bytes());
        bytes.extend_from_slice(&display_scale.to_be_bytes());
        for digit in digits {
            bytes.extend_from_slice(&digit.to_be_bytes());
        }
        bytes
    }

    fn numeric(weight: i16, sign: u16, display_scale: u16, digits: &[i16]) -> String {
        decode_numeric(&numeric_bytes(weight, sign, display_scale, digits))
            .expect("numeric should decode")
    }

    fn array_header(dimensions: &[(i32, i32)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(dimensions.len() as i32).to_be_bytes());
        bytes.extend_from_slice(&0i32.to_be_bytes());
        bytes.extend_from_slice(&23i32.to_be_bytes());
        for (length, lower_bound) in dimensions {
            bytes.extend_from_slice(&length.to_be_bytes());
            bytes.extend_from_slice(&lower_bound.to_be_bytes());
        }
        bytes
    }

    #[test]
    fn array_rejects_excessive_dimension_count() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1_000_000i32.to_be_bytes());
        bytes.extend_from_slice(&0i32.to_be_bytes());
        bytes.extend_from_slice(&23i32.to_be_bytes());
        assert!(decode_array(&Type::INT4, &bytes).is_err());
    }

    #[test]
    fn array_rejects_element_count_larger_than_buffer() {
        let bytes = array_header(&[(1 << 30, 1)]);
        assert_eq!(bytes.len(), 20);
        assert!(decode_array(&Type::INT4, &bytes).is_err());
    }

    #[test]
    fn array_rejects_overflowing_dimension_product() {
        let bytes = array_header(&[(i32::MAX, 1); 6]);
        assert!(decode_array(&Type::INT4, &bytes).is_err());
    }

    #[test]
    fn array_decodes_valid_one_dimensional_value() {
        let mut bytes = array_header(&[(2, 1)]);
        for value in [7i32, 9] {
            bytes.extend_from_slice(&4i32.to_be_bytes());
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        let CellValue::Array(items) = decode_array(&Type::INT4, &bytes).expect("valid array")
        else {
            panic!("expected array");
        };
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn numeric_zero() {
        assert_eq!(numeric(0, 0, 0, &[]), "0");
        assert_eq!(numeric(0, 0, 2, &[]), "0.00");
    }

    #[test]
    fn numeric_keeps_display_scale() {
        assert_eq!(numeric(0, 0, 2, &[12, 5000]), "12.50");
    }

    #[test]
    fn numeric_small_negative_fraction() {
        assert_eq!(numeric(-1, 0x4000, 3, &[10]), "-0.001");
    }

    #[test]
    fn numeric_multiple_groups() {
        assert_eq!(numeric(2, 0, 3, &[1, 2345, 6789, 1230]), "123456789.123");
    }

    #[test]
    fn numeric_pads_skipped_integer_groups() {
        assert_eq!(numeric(2, 0, 0, &[1]), "100000000");
    }

    #[test]
    fn numeric_special_values() {
        assert_eq!(numeric(0, 0xC000, 0, &[]), "NaN");
        assert_eq!(numeric(0, 0xD000, 0, &[]), "Infinity");
        assert_eq!(numeric(0, 0xF000, 0, &[]), "-Infinity");
    }

    #[test]
    fn numeric_rejects_truncated_input() {
        assert!(decode_numeric(&[0, 1, 0, 0, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn money_has_two_fraction_digits() {
        assert_eq!(format_money(1234), "12.34");
        assert_eq!(format_money(-5), "-0.05");
        assert_eq!(format_money(0), "0.00");
    }

    #[test]
    fn interval_formats_like_postgres() {
        assert_eq!(
            format_interval(
                4 * MICROS_PER_HOUR + 5 * MICROS_PER_MINUTE + 6_500_000,
                3,
                14
            ),
            "1 year 2 mons 3 days 04:05:06.5"
        );
        assert_eq!(format_interval(-MICROS_PER_SECOND, 0, 0), "-00:00:01");
        assert_eq!(format_interval(0, 0, 0), "00:00:00");
        assert_eq!(format_interval(0, 3, 0), "3 days");
        assert_eq!(
            format_interval(MICROS_PER_SECOND, -1, 0),
            "-1 days +00:00:01"
        );
    }

    fn inet_bytes(family: u8, prefix: u8, address: &[u8]) -> Vec<u8> {
        let mut bytes = vec![family, prefix, 0, address.len() as u8];
        bytes.extend_from_slice(address);
        bytes
    }

    #[test]
    fn inet_omits_full_length_prefix() {
        let host = inet_bytes(2, 32, &[192, 168, 0, 1]);
        assert_eq!(
            decode_inet(&host, false).ok().as_deref(),
            Some("192.168.0.1")
        );
        let network = inet_bytes(2, 24, &[192, 168, 0, 1]);
        assert_eq!(
            decode_inet(&network, false).ok().as_deref(),
            Some("192.168.0.1/24")
        );
    }

    #[test]
    fn cidr_always_shows_prefix() {
        let network = inet_bytes(2, 8, &[10, 0, 0, 0]);
        assert_eq!(
            decode_inet(&network, true).ok().as_deref(),
            Some("10.0.0.0/8")
        );
        let host = inet_bytes(2, 32, &[10, 0, 0, 1]);
        assert_eq!(
            decode_inet(&host, true).ok().as_deref(),
            Some("10.0.0.1/32")
        );
    }

    #[test]
    fn inet_supports_ipv6() {
        let mut address = [0u8; 16];
        address[15] = 1;
        let loopback = inet_bytes(3, 128, &address);
        assert_eq!(decode_inet(&loopback, false).ok().as_deref(), Some("::1"));
        let network = inet_bytes(3, 64, &address);
        assert_eq!(decode_inet(&network, false).ok().as_deref(), Some("::1/64"));
    }

    #[test]
    fn dates_and_timestamps_format() {
        assert_eq!(format_date(0), "2000-01-01");
        assert_eq!(format_date(-1), "1999-12-31");
        assert_eq!(format_date(9_511), "2026-01-15");
        let micros = 9_511 * MICROS_PER_DAY
            + 9 * MICROS_PER_HOUR
            + 23 * MICROS_PER_MINUTE
            + 45 * MICROS_PER_SECOND
            + 123_000;
        let CellValue::Timestamp(text) = decode_timestamp(micros, "+00") else {
            panic!("expected timestamp");
        };
        assert_eq!(text, "2026-01-15 09:23:45.123+00");
    }

    /// Days from 2000-01-01 to 0044-03-15 BC (astronomical year -43).
    const BC_44_MARCH_15_DAYS: i64 = -746_117;

    #[test]
    fn bc_date_keeps_era_at_the_end() {
        assert_eq!(format_date(BC_44_MARCH_15_DAYS), "0044-03-15 BC");
    }

    #[test]
    fn bc_timestamp_puts_era_after_time_and_zone() {
        let micros = BC_44_MARCH_15_DAYS * MICROS_PER_DAY + 10 * MICROS_PER_HOUR;
        let CellValue::Timestamp(plain) = decode_timestamp(micros, "") else {
            panic!("expected timestamp");
        };
        assert_eq!(plain, "0044-03-15 10:00:00 BC");
        let CellValue::Timestamp(zoned) = decode_timestamp(micros, "+00") else {
            panic!("expected timestamp");
        };
        assert_eq!(zoned, "0044-03-15 10:00:00+00 BC");
    }

    #[test]
    fn float4_uses_single_precision_shortest_form() {
        assert_eq!(
            float4_as_f64(0.1).expect("finite float4").to_string(),
            "0.1"
        );
        assert_eq!(
            float4_as_f64(16_777_216.0)
                .expect("finite float4")
                .to_string(),
            "16777216"
        );
    }

    #[test]
    fn interval_minimum_microseconds_do_not_wrap() {
        assert_eq!(format_interval(i64::MIN, 0, 0), "-2562047788:00:54.775808");
    }

    fn decoded_text(pg_type: &Type, raw: &[u8]) -> String {
        match decode_value(pg_type, raw).expect("value should decode") {
            CellValue::Text(text) => text,
            _ => panic!("expected text for {}", pg_type.name()),
        }
    }

    fn decoded_integer(pg_type: &Type, raw: &[u8]) -> i64 {
        match decode_value(pg_type, raw).expect("value should decode") {
            CellValue::Integer(integer) => integer,
            _ => panic!("expected integer for {}", pg_type.name()),
        }
    }

    #[test]
    fn char_decodes_as_text() {
        assert_eq!(decoded_text(&Type::CHAR, b"a"), "a");
    }

    #[test]
    fn transaction_and_reg_oids_decode_as_integers() {
        for pg_type in [
            Type::XID,
            Type::CID,
            Type::REGCLASS,
            Type::REGTYPE,
            Type::REGPROC,
            Type::REGPROCEDURE,
            Type::REGNAMESPACE,
            Type::REGROLE,
        ] {
            assert_eq!(
                decoded_integer(&pg_type, &u32::MAX.to_be_bytes()),
                i64::from(u32::MAX),
                "{}",
                pg_type.name()
            );
        }
    }

    #[test]
    fn xid8_is_integer_when_it_fits_and_text_otherwise() {
        assert_eq!(decoded_integer(&Type::XID8, &42u64.to_be_bytes()), 42);
        assert_eq!(
            decoded_text(&Type::XID8, &u64::MAX.to_be_bytes()),
            u64::MAX.to_string()
        );
    }

    #[test]
    fn pg_lsn_formats_like_psql() {
        let lsn = (0x1_u64 << 32) | 0x16B_3748;
        assert_eq!(decoded_text(&Type::PG_LSN, &lsn.to_be_bytes()), "1/16B3748");
        assert_eq!(format_lsn(0), "0/0");
    }

    #[test]
    fn bit_string_decodes_packed_bits_msb_first() {
        let bit4 = [0, 0, 0, 4, 0b1011_0000];
        assert_eq!(decode_bit_string(&bit4).expect("bit(4)"), "1011");
        let varbit9 = [0, 0, 0, 9, 0xFF, 0x80];
        assert_eq!(decode_bit_string(&varbit9).expect("varbit(9)"), "111111111");
        assert_eq!(decode_bit_string(&[0, 0, 0, 0]).expect("empty"), "");
    }

    #[test]
    fn bit_string_rejects_bad_lengths() {
        assert!(decode_bit_string(&[0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        assert!(decode_bit_string(&[0, 0, 0, 16, 0xFF]).is_err());
    }
}
