//! The numbers of rows as a column, for statements that look for rows to change.

use crate::stored::Values;
use crate::{Codes, Column, ColumnData, ColumnStats, Narrow, ZONE_ROWS, Zones};
use jssdb_types::{Error, Result, Value};

impl Column {
    /// 0, 1, 2 and so on. Its bounds are known without reading it, and it takes 4 bytes per row.
    pub fn numbers(rows: usize) -> Result<Column> {
        let many = || Error::ResourceLimit("too many rows at once".into());
        let codes = Codes::U32((0..u32::try_from(rows).map_err(|_| many())?).collect());
        let data = ColumnData::NarrowInt64(Narrow::from_parts(0, codes).ok_or_else(many)?);
        let bounds = |from: usize, to: usize| (from as i64, to as i64 - 1);
        let zones = (0..rows).step_by(ZONE_ROWS).map(|z| Some(bounds(z, rows.min(z + ZONE_ROWS)))).collect();
        let (min, max) = bounds(0, rows);
        let known = |v: i64| (rows > 0).then_some(Value::Int64(v));
        let stats = ColumnStats { null_count: 0, min: known(min), max: known(max) };
        Ok(Column::own(Values { data, validity: None, len: rows, stats, zones: Zones::Int64(zones), coded: Default::default() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_like_a_column_with_them() {
        for rows in [0, 1, ZONE_ROWS, 2 * ZONE_ROWS + 3] {
            let (got, want) = (Column::numbers(rows).unwrap(), (0..rows as i64).collect());
            let want = Column::from_parts(ColumnData::Int64(want), None, rows).unwrap();
            assert_eq!(got.stats(), want.stats());
            let (Zones::Int64(a), Zones::Int64(b)) = (got.zones(), want.zones()) else { panic!("integers") };
            assert_eq!(a, b);
            assert!((0..rows).all(|r| got.get(r) == want.get(r)));
        }
    }
}
