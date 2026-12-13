use chrono::{DateTime, Datelike, NaiveDate, Utc};

use crate::catalog::Photo;

/// Calendar-granularity for browsing a collection by capture date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    Month,
    Year,
}

/// One calendar period and the indices of its photos in the input collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoGroup {
    pub label: String,
    pub start: i64,
    pub end: i64,
    pub indices: Vec<usize>,
}

/// Groups selected photos newest-first using UTC calendar boundaries.
/// Invalid timestamps or indices are omitted; input order is retained within groups.
#[must_use]
pub fn groups(photos: &[Photo], indices: &[usize], period: Period) -> Vec<PhotoGroup> {
    let mut grouped = std::collections::BTreeMap::new();
    for &index in indices {
        let Some(photo) = photos.get(index) else {
            continue;
        };
        let Some(date) = DateTime::<Utc>::from_timestamp(photo.captured_at, 0) else {
            continue;
        };
        let month = if period == Period::Month {
            date.month()
        } else {
            1
        };
        let Some(start) =
            NaiveDate::from_ymd_opt(date.year(), month, 1).and_then(|d| d.and_hms_opt(0, 0, 0))
        else {
            continue;
        };
        let next = if period == Period::Year || month == 12 {
            date.year()
                .checked_add(1)
                .and_then(|y| NaiveDate::from_ymd_opt(y, 1, 1))
        } else {
            NaiveDate::from_ymd_opt(date.year(), month + 1, 1)
        };
        let Some(end) = next.and_then(|d| d.and_hms_opt(0, 0, 0)) else {
            continue;
        };
        let group = grouped
            .entry(start.and_utc().timestamp())
            .or_insert_with(|| PhotoGroup {
                label: start
                    .format(if period == Period::Year {
                        "%Y"
                    } else {
                        "%B %Y"
                    })
                    .to_string(),
                start: start.and_utc().timestamp(),
                end: end.and_utc().timestamp(),
                indices: Vec::new(),
            });
        group.indices.push(index);
    }
    grouped.into_values().rev().collect()
}
