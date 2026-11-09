use super::*;

/// Which column the grid is ordered by, and in which direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SortSpec {
    pub(crate) column: usize,
    pub(crate) ascending: bool,
}

/// Row indices in display order: the rows matching `filter` (case-insensitive substring of any
/// cell), sorted by `sort`. Ties keep their original order in both directions.
pub(super) fn visible_row_indices(
    rows: &[Vec<CellValue>],
    filter: &str,
    sort: Option<SortSpec>,
) -> Vec<usize> {
    let needle = filter.to_lowercase();
    let matching: Vec<(usize, &Vec<CellValue>)> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| needle.is_empty() || row_matches(row, &needle))
        .collect();
    let Some(SortSpec { column, ascending }) = sort else {
        return matching.into_iter().map(|(index, _)| index).collect();
    };

    // Keys are built once per row, so the comparator does no parsing or allocation.
    let mut keyed: Vec<(SortKey, usize)> = matching
        .into_iter()
        .map(|(index, row)| (sort_key(row.get(column)), index))
        .collect();
    keyed.sort_by(|(left, _), (right, _)| {
        let ordering = compare_sort_keys(left, right);
        if ascending {
            ordering
        } else {
            ordering.reverse()
        }
    });
    keyed.into_iter().map(|(_, index)| index).collect()
}

pub(super) fn visible_row_refs<'a>(
    rows: &'a [Vec<CellValue>],
    visible: &[usize],
) -> Vec<&'a Vec<CellValue>> {
    visible
        .iter()
        .filter_map(|&index| rows.get(index))
        .collect()
}

fn row_matches(row: &[CellValue], needle: &str) -> bool {
    row.iter()
        .any(|cell| cell.display().to_lowercase().contains(needle))
}

/// A cell reduced to what the grid sorts by.
enum SortKey {
    Boolean(bool),
    Integer(i64),
    /// Float and Numeric values. `text` breaks ties between equal numbers.
    Decimal {
        value: f64,
        text: String,
    },
    Text(String),
    /// Ranks after every other key, so NULLs come last ascending and first descending.
    Null,
}

fn sort_key(cell: Option<&CellValue>) -> SortKey {
    match cell {
        None | Some(CellValue::Null) => SortKey::Null,
        Some(CellValue::Boolean(value)) => SortKey::Boolean(*value),
        Some(CellValue::Integer(value)) => SortKey::Integer(*value),
        Some(CellValue::Float(value)) => SortKey::Decimal {
            value: *value,
            text: value.to_string(),
        },
        Some(CellValue::Numeric(text)) => match text.parse::<f64>() {
            Ok(value) => SortKey::Decimal {
                value,
                text: text.clone(),
            },
            Err(_) => SortKey::Text(text.clone()),
        },
        Some(other) => SortKey::Text(other.display()),
    }
}

fn compare_sort_keys(left: &SortKey, right: &SortKey) -> Ordering {
    match (left, right) {
        (SortKey::Null, SortKey::Null) => Ordering::Equal,
        (SortKey::Null, _) => Ordering::Greater,
        (_, SortKey::Null) => Ordering::Less,
        (SortKey::Boolean(a), SortKey::Boolean(b)) => a.cmp(b),
        (SortKey::Integer(a), SortKey::Integer(b)) => a.cmp(b),
        (SortKey::Text(a), SortKey::Text(b)) => a.cmp(b),
        (
            SortKey::Integer(_) | SortKey::Decimal { .. },
            SortKey::Integer(_) | SortKey::Decimal { .. },
        ) => compare_numbers(left, right),
        _ => sort_rank(left).cmp(&sort_rank(right)),
    }
}

/// Numbers order by value first. Equal values then order by variant (Integer before Decimal) and
/// exactly within the variant. An i64 and an f64 can round to the same value, so comparing by
/// value alone would not be a total order.
fn compare_numbers(left: &SortKey, right: &SortKey) -> Ordering {
    number_value(left)
        .total_cmp(&number_value(right))
        .then_with(|| number_rank(left).cmp(&number_rank(right)))
        .then_with(|| match (left, right) {
            (SortKey::Integer(a), SortKey::Integer(b)) => a.cmp(b),
            (SortKey::Decimal { text: a, .. }, SortKey::Decimal { text: b, .. }) => a.cmp(b),
            _ => Ordering::Equal,
        })
}

fn number_rank(key: &SortKey) -> u8 {
    match key {
        SortKey::Integer(_) => 0,
        _ => 1,
    }
}

fn sort_rank(key: &SortKey) -> u8 {
    match key {
        SortKey::Boolean(_) => 0,
        SortKey::Integer(_) | SortKey::Decimal { .. } => 1,
        SortKey::Text(_) => 2,
        SortKey::Null => 3,
    }
}

fn number_value(key: &SortKey) -> f64 {
    match key {
        SortKey::Integer(value) => *value as f64,
        SortKey::Decimal { value, .. } => *value,
        _ => f64::NAN,
    }
}
