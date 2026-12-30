# Storage

Tables are immutable sets of in-memory columns: `Vec<i64>`, `Vec<f64>`, bitmaps for bool,
and offsets plus bytes for text. A validity bitmap exists only if a column has NULLs.

Each column records its NULL count, minimum and maximum. Integer and float columns also
have a zone map: the minimum and maximum of every 65,536 rows. Zone maps skip data for
`column op literal` conjuncts. They help only when values are clustered in row order.

## Dictionary-encoded text

A utf8 column can also be stored as 32-bit codes into a sorted dictionary. The logical type,
the schema fingerprint and all results stay the same. Because the dictionary is sorted,
comparing codes orders like comparing strings, so `eq`, `lt` and the rest against a literal
need one dictionary lookup and then only integer comparisons. Grouping by one such column
looks each distinct string up once per worker.

`encode_text` applies it to columns with at least 16 rows per distinct value and at most
65,536 distinct values, if memory shrinks. It reports size before and after and build time.
This is a static rule based on the data. It does not look at the workload, and nothing is
converted back.

Not used by codes yet: join keys, multi-column groups and `min`/`max`, which read the strings.

## Next

1. Sorted projections, which make zone maps effective on more columns.
2. Narrow integers, to cut memory traffic in scans.
3. Choosing representations from observed queries, with a budget and invalidation rule.
