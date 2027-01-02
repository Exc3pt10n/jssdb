-- Made-up data for the comparison with DuckDB, written by DuckDB. $ROWS, $LARGE and $DIR are filled in.
-- Only integer arithmetic, so that every version of DuckDB and every machine makes the same rows.
CREATE MACRO mix(i, k) AS xor((i + k * 1000003) * 69621 % 2147483647, ((i + k * 1000003) * 69621 % 2147483647) >> 15) * 48271 % 2147483647;

-- A few customers and items sell far more than the rest, as in real companies.
CREATE MACRO skewed(x, n) AS (x % 1000000) * (x % 1000000) * n // 1000000000000;

COPY (SELECT printf('I%05d', i) AS item, printf('%s %s %d', ['Screw', 'Panel', 'Valve', 'Cable', 'Motor', 'Filter', 'Hinge'][1 + i % 7],
    ['steel', 'brass', 'nylon', 'copper', 'rubber'][1 + i // 7 % 5], i) AS name, printf('G%02d', mix(i, 1) % 50) AS item_group,
    printf('B%03d', mix(i, 2) % 200) AS brand, CAST(1 + mix(i, 3) % 50000 / 100 AS DECIMAL(15,2)) AS price FROM range(5000) t(i))
TO '$DIR/items.parquet' (FORMAT parquet);

COPY (SELECT i AS customer, printf('Customer %d', i) AS name, printf('C%02d', skewed(mix(i, 4), 30)) AS country, printf('Branch %d', mix(i, 5) % 12) AS branch
    FROM range(200000) t(i)) TO '$DIR/customers.parquet' (FORMAT parquet);
COPY (SELECT i AS customer, printf('Customer %d', i) AS name, printf('C%02d', skewed(mix(i, 4), 30)) AS country, printf('Branch %d', mix(i, 5) % 12) AS branch
    FROM range(2000000) t(i)) TO '$DIR/many_customers.parquet' (FORMAT parquet);

-- Four years of sales in the order of their days, with about four rows for each document.
COPY (SELECT i AS id, DATE '2023-01-01' + CAST(i * 1461 // $ROWS AS INTEGER) AS day, skewed(mix(i, 6), 200000) AS customer,
    printf('I%05d', skewed(mix(i, 7), 5000)) AS item, printf('R%02d', mix(i, 8) % 20) AS region, ['sale', 'return', 'sample', 'repair'][1 + skewed(mix(i, 9), 4)] AS kind,
    1 + mix(i, 10) % 100 AS quantity, CAST((mix(i, 11) % 500000) / 100 AS DECIMAL(15,2)) AS amount, CAST((mix(i, 12) % 300000) / 100 AS DECIMAL(15,2)) AS cost,
    (mix(i, 13) % 100000) / 64.0::DOUBLE AS weight, printf('D%010d', i // 4 * 7919) AS document FROM range($ROWS) t(i) ORDER BY i)
TO '$DIR/sales.parquet' (FORMAT parquet);

COPY (SELECT i AS id, DATE '2023-01-01' + CAST(i * 1461 // $LARGE AS INTEGER) AS day, skewed(mix(i, 6), 2000000) AS customer,
    printf('I%05d', skewed(mix(i, 7), 5000)) AS item, printf('R%02d', mix(i, 8) % 20) AS region, 1 + mix(i, 10) % 100 AS quantity,
    CAST((mix(i, 11) % 500000) / 100 AS DECIMAL(15,2)) AS amount, printf('D%010d', i * 7919 % $LARGE) AS document FROM range($LARGE) t(i) ORDER BY i)
TO '$DIR/large.parquet' (FORMAT parquet);

-- A journal as the platform keeps it: the plan is the sum of all entries for a version. Three versions, then single corrections.
COPY (SELECT version, item, month, amount, person, entered FROM (
    SELECT v AS n, printf('V%d', v) AS version, printf('I%05d', i) AS item, 202601 + m AS month, CAST((mix(i * 12 + m, 14 + v) % 900000) / 100 AS DECIMAL(15,2)) AS amount,
        'anna' AS person, TIMESTAMP '2026-10-01 08:00:00' AS entered FROM range(1, 4) a(v), range(5000) b(i), range(12) c(m)
    UNION ALL SELECT 10 + i, printf('V%d', 1 + mix(i, 20) % 3), printf('I%05d', mix(i, 21) % 5000), 202601 + mix(i, 22) % 12, CAST((mix(i, 23) % 20000 - 10000) / 100 AS DECIMAL(15,2)),
        'bernd', TIMESTAMP '2026-10-02 08:00:00' + to_seconds(i) FROM range(20000) t(i)) ORDER BY n, item, month)
TO '$DIR/plan.parquet' (FORMAT parquet);

-- Deliveries to load. The CSV files have the columns of `sales`.
COPY (FROM '$DIR/sales.parquet' WHERE id < $ROWS // 2) TO '$DIR/half.csv' (HEADER);
COPY (FROM '$DIR/sales.parquet' WHERE id < $ROWS // 2) TO '$DIR/half.parquet' (FORMAT parquet);
COPY (SELECT * REPLACE (id + $ROWS AS id) FROM '$DIR/sales.parquet' WHERE id < $ROWS // 100) TO '$DIR/delivery.csv' (HEADER);
-- Half of the rows are known already, the other half are new.
COPY (SELECT * REPLACE ($ROWS // 2 - $ROWS // 20 + id AS id, quantity + 1 AS quantity) FROM '$DIR/sales.parquet' WHERE id < $ROWS // 10) TO '$DIR/changes.parquet' (FORMAT parquet);
-- Few rows that are spread over the whole table.
COPY (SELECT * REPLACE (id * 97 % ($ROWS // 2) AS id, amount + 1 AS amount) FROM '$DIR/sales.parquet' WHERE id < $ROWS // 1000) TO '$DIR/few_changes.parquet' (FORMAT parquet);
COPY (SELECT printf('I%05d', i * 50) AS item, CAST(1.05 AS DECIMAL(15,2)) AS factor FROM range(100) t(i)) TO '$DIR/factors.parquet' (FORMAT parquet);
