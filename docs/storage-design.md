# Storage

Tables are immutable sets of in-memory columns: `Vec<i64>`, `Vec<f64>`, bitmaps for bool,
and offsets plus bytes for text. A validity bitmap exists only if a column has NULLs.

Each column records its NULL count, minimum and maximum. Integer and float columns also
have a zone map: the minimum and maximum of every 65,536 rows. Zone maps skip data for
`column op literal` conjuncts. They help only when values are clustered in row order.

There is one representation per type so far, so nothing adapts yet. Planned order, by
measured need:

1. Dictionary-encoded text, because grouping by text is a clear loss today.
2. Sorted projections, which make zone maps effective on more columns.
3. Narrow integers, to cut memory traffic in scans.

Each will need a recorded build cost, a storage budget and an invalidation rule.
