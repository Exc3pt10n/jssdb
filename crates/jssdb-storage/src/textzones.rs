//! The least and the greatest text of each zone, so that a query for some texts need not look at all rows.
//! They pay off where a column rises with the rows, such as the numbers of documents. Known only in memory.

use crate::{Column, ColumnData, ZONE_ROWS, get_bit, parallel};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Smaller columns are searched fast enough.
const MIN_ROWS: usize = 100_000;

/// Belongs to the values of one column.
#[derive(Default)]
pub(crate) struct TextZones {
    /// How many queries compared the column with a text.
    asked: AtomicU32,
    /// For each zone the rows with the least and the greatest text, `None` if all are NULL.
    bounds: OnceLock<Vec<Option<(usize, usize)>>>,
}

impl TextZones {
    pub(crate) fn heap_bytes(&self) -> usize {
        self.bounds.get().map_or(0, |b| b.capacity() * size_of::<Option<(usize, usize)>>())
    }
}

impl Column {
    /// A query is going to compare this loaded column with a text. The second one finds the bounds, which takes about as long as
    /// comparing all rows. So if the table changes after each query, they are never made.
    pub fn compared_with_text(&self, threads: usize) {
        let zones = &self.coded.zones;
        let ColumnData::Utf8 { offsets, bytes } = self.data() else { return };
        if self.len() < MIN_ROWS || zones.bounds.get().is_some() || zones.asked.fetch_add(1, Relaxed) != 1 {
            return;
        }
        let text = |r: usize| &bytes[offsets[r]..offsets[r + 1]];
        let bounds = |first: usize| {
            let rows = first..self.len().min(first + ZONE_ROWS);
            let mut all = rows.filter(|r| self.validity().is_none_or(|v| get_bit(v, *r)));
            let first = all.next()?;
            let (mut low, mut high) = ((first, text(first)), (first, text(first)));
            for r in all {
                let t = text(r);
                if t > high.1 {
                    high = (r, t);
                } else if t < low.1 {
                    low = (r, t);
                }
            }
            Some((low.0, high.0))
        };
        let _ = zones.bounds.set(parallel::map((0..self.len()).step_by(ZONE_ROWS), threads, bounds));
    }

    /// Whether `hit` is true for the least and the greatest text of one of these zones, and true if those are not known.
    pub fn text_zones_may(&self, covered: std::ops::Range<usize>, hit: impl Fn(&str, &str) -> bool) -> bool {
        let (Some(bounds), ColumnData::Utf8 { offsets, bytes }) = (self.coded.zones.bounds.get(), self.data()) else { return true };
        let text = |r: usize| &bytes[offsets[r]..offsets[r + 1]];
        bounds[covered].iter().flatten().any(|(low, high)| hit(text(*low), text(*high)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::{DataType, Value};

    #[test]
    fn the_second_question_finds_bounds_until_the_column_changes() {
        let rows = 3 * ZONE_ROWS + 5;
        // The second zone is empty.
        let value = |i: usize| if i / ZONE_ROWS == 1 { Value::Null } else { Value::Utf8(format!("{:07}", i ^ 1)) };
        let c = Column::from_values(DataType::Utf8, (0..rows).map(value)).unwrap();
        let found = |c: &Column, t: &str| -> Vec<usize> { (0..4).filter(|z| c.text_zones_may(*z..z + 1, |l, h| l <= t && t <= h)).collect() };
        c.compared_with_text(2);
        assert_eq!(found(&c, "0000000"), [0, 1, 2, 3], "not known yet");
        c.compared_with_text(2);
        assert_eq!(found(&c, "0000000"), [0]);
        assert_eq!(found(&c, "0065535"), [0]);
        assert_eq!(found(&c, "0065536"), [0; 0]);
        assert_eq!(found(&c, &format!("{:07}", rows - 1)), [3]);
        assert!(c.text_zones_may(0..4, |_, h| h > "01"));
        let mut more = c.clone();
        more.append(&c);
        assert_eq!(found(&more, "0000000"), [0, 1, 2, 3], "changed since");
        assert_eq!(found(&c, "0000000"), [0]);
    }
}
