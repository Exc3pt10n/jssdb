-- The fixed set of queries for the comparison with DuckDB. docs/comparison-with-duckdb.md says why these and how they are weighed.
-- Do not change or drop a query because of its result: the average would no longer mean the same. New ones go into a new version of the set.
--
-- `-- area NAME` begins an area and `-- query NAME` a query. `-- before`, `-- after` and `-- check` are statements that are not timed: they
-- run before and after each run of the query, and the results of `check` must agree. $FILES is the directory of the files, $HALF half of the rows of `sales`.

-- area reports
-- query by_region
SELECT region, COUNT(*) AS n, SUM(quantity) AS quantity, SUM(amount) AS amount FROM sales GROUP BY region ORDER BY region;
-- query totals
SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(cost) AS cost, SUM(amount - cost) AS margin, MIN(day) AS first, MAX(day) AS last FROM sales;
-- query by_month
SELECT EXTRACT(YEAR FROM day) AS year, EXTRACT(MONTH FROM day) AS month, SUM(amount) AS amount, SUM(cost) AS cost FROM sales
GROUP BY EXTRACT(YEAR FROM day), EXTRACT(MONTH FROM day) ORDER BY year, month;
-- query group_by_month
SELECT i.item_group, EXTRACT(MONTH FROM s.day) AS month, SUM(s.amount) AS amount, SUM(s.quantity) AS quantity FROM sales s JOIN items i ON s.item = i.item
WHERE s.day >= DATE '2026-01-01' GROUP BY i.item_group, EXTRACT(MONTH FROM s.day) ORDER BY i.item_group, month;
-- query star
SELECT i.item_group, c.country, SUM(s.amount) AS amount FROM sales s JOIN items i ON s.item = i.item JOIN customers c ON s.customer = c.customer
WHERE c.branch = 'Branch 3' AND s.day BETWEEN DATE '2025-01-01' AND DATE '2025-12-31' GROUP BY i.item_group, c.country ORDER BY amount DESC, i.item_group, c.country LIMIT 50;
-- query top_customers
SELECT s.customer, c.name, SUM(s.amount) AS amount FROM sales s LEFT JOIN customers c ON s.customer = c.customer
GROUP BY s.customer, c.name ORDER BY amount DESC, s.customer LIMIT 10;
-- query last_month
SELECT item, SUM(amount) AS amount, COUNT(*) AS n FROM sales WHERE day >= DATE '2026-12-01' GROUP BY item ORDER BY amount DESC, item LIMIT 20;
-- query against_last_year
SELECT i.item_group, SUM(CASE WHEN s.day >= DATE '2026-01-01' THEN s.amount ELSE 0 END) AS this_year, SUM(CASE WHEN s.day < DATE '2026-01-01' THEN s.amount ELSE 0 END) AS last_year
FROM sales s JOIN items i ON s.item = i.item WHERE s.day >= DATE '2025-01-01' AND s.kind = 'sale' GROUP BY i.item_group ORDER BY i.item_group;
-- query share_and_running_total
SELECT item_group, amount, amount * 100.0 / SUM(amount) OVER () AS share, SUM(amount) OVER (ORDER BY amount DESC, item_group) AS running
FROM (SELECT i.item_group, SUM(s.amount) AS amount FROM sales s JOIN items i ON s.item = i.item GROUP BY i.item_group) g ORDER BY amount DESC, item_group;
-- query active_customers
SELECT EXTRACT(YEAR FROM day) AS year, EXTRACT(MONTH FROM day) AS month, COUNT(DISTINCT customer) AS customers FROM sales
GROUP BY EXTRACT(YEAR FROM day), EXTRACT(MONTH FROM day) ORDER BY year, month;
-- query statistics
SELECT region, AVG(amount) AS mean, STDDEV(amount) AS deviation, AVG(weight) AS weight FROM sales GROUP BY region ORDER BY region;
-- query medians
SELECT i.item_group, MEDIAN(CAST(s.amount AS DOUBLE)) AS middle, QUANTILE_CONT(CAST(s.amount AS DOUBLE), 0.9) AS high FROM sales s JOIN items i ON s.item = i.item GROUP BY i.item_group ORDER BY i.item_group;
-- query text_search
SELECT i.name, SUM(s.amount) AS amount FROM sales s JOIN items i ON s.item = i.item WHERE i.name LIKE '%brass%' AND s.region IN ('R03', 'R07', 'R11')
GROUP BY i.name ORDER BY amount DESC, i.name LIMIT 20;
-- query largest_rows
SELECT id, day, customer, item, amount FROM sales ORDER BY amount DESC, id LIMIT 10;
-- query customer_and_item
SELECT customer, item, SUM(quantity) AS quantity, SUM(amount) AS amount FROM sales GROUP BY customer, item ORDER BY amount DESC, customer, item LIMIT 10;
-- query large_documents
SELECT COUNT(*) AS n, SUM(amount) AS amount FROM (SELECT document, SUM(amount) AS amount FROM sales GROUP BY document HAVING SUM(amount) > 15000) d;
-- query one_document
SELECT id, item, quantity, amount FROM sales WHERE document = 'D0000791900' ORDER BY id;
-- query one_customer
SELECT day, document, item, quantity, amount FROM sales WHERE customer = 4711 ORDER BY id;
-- query last_sale_of_each
SELECT COUNT(*) AS n, SUM(amount) AS amount FROM (SELECT customer, amount, ROW_NUMBER() OVER (PARTITION BY customer ORDER BY day DESC, id DESC) AS nr FROM sales) s WHERE nr = 1;
-- query seven_days
SELECT day, amount, AVG(amount) OVER (ORDER BY day ROWS BETWEEN 6 PRECEDING AND CURRENT ROW) AS mean
FROM (SELECT day, SUM(amount) AS amount FROM sales GROUP BY day) d ORDER BY day;

-- area planning
-- query form
SELECT item, month, SUM(actual) AS actual, SUM(plan) AS plan FROM (
  SELECT s.item, EXTRACT(MONTH FROM s.day) AS month, s.amount AS actual, 0.00 AS plan FROM sales s WHERE s.day >= DATE '2026-01-01'
  UNION ALL SELECT p.item, p.month - 202600, 0.00, p.amount FROM plan p WHERE p.version = 'V1') u
WHERE item IN (SELECT item FROM items WHERE item_group = 'G07') GROUP BY item, month ORDER BY item, month;
-- query plan_and_actual
SELECT i.item_group, u.month, SUM(u.actual) AS actual, SUM(u.plan) AS plan, SUM(u.plan) - SUM(u.actual) AS difference FROM (
  SELECT item, EXTRACT(MONTH FROM day) AS month, amount AS actual, 0.00 AS plan FROM sales WHERE day >= DATE '2026-01-01'
  UNION ALL SELECT item, month - 202600, 0.00, amount FROM plan WHERE version = 'V1') u LEFT JOIN items i ON u.item = i.item
GROUP BY i.item_group, u.month ORDER BY i.item_group, u.month;
-- query state_of_plan
SELECT COUNT(*) AS n, SUM(amount) AS amount FROM (SELECT item, month, SUM(amount) AS amount FROM plan WHERE version = 'V2' GROUP BY item, month HAVING SUM(amount) <> 0) p;
-- query compare_versions
SELECT i.item_group, SUM(CASE WHEN p.version = 'V1' THEN p.amount ELSE 0 END) AS v1, SUM(CASE WHEN p.version = 'V2' THEN p.amount ELSE 0 END) AS v2,
  SUM(CASE WHEN p.version = 'V3' THEN p.amount ELSE 0 END) AS v3 FROM plan p JOIN items i ON p.item = i.item GROUP BY i.item_group ORDER BY i.item_group;
-- query items_without_sales
SELECT COUNT(*) AS n, SUM(p.amount) AS amount FROM plan p WHERE p.version = 'V1'
AND NOT EXISTS (SELECT 1 FROM sales s WHERE s.item = p.item AND s.day >= DATE '2026-12-01');
-- query one_entry
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount FROM plan
-- after DELETE FROM plan WHERE version = 'NEW'
INSERT INTO plan VALUES ('NEW', 'I00042', 202603, 125.50, 'carla', TIMESTAMP '2026-10-05 09:30:00');
-- query copy_actual_to_plan
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount FROM plan
-- after DELETE FROM plan WHERE version = 'NEW'
INSERT INTO plan SELECT 'NEW', item, 202600 + EXTRACT(MONTH FROM day), SUM(amount), 'carla', TIMESTAMP '2026-10-05 09:30:00' FROM sales
WHERE day BETWEEN DATE '2025-01-01' AND DATE '2025-12-31' GROUP BY item, EXTRACT(MONTH FROM day);
-- query spread_a_total
-- check SELECT COUNT(*) AS n, ROUND(SUM(amount), 0) AS amount FROM plan
-- after DELETE FROM plan WHERE version = 'NEW'
INSERT INTO plan SELECT 'NEW', item, 202601, CAST(1000000.0 * amount / SUM(amount) OVER () AS DECIMAL(15,2)), 'carla', TIMESTAMP '2026-10-05 09:30:00'
FROM (SELECT item, CAST(SUM(amount) AS DOUBLE) AS amount FROM sales WHERE day BETWEEN DATE '2025-01-01' AND DATE '2025-01-31' GROUP BY item) r;
-- query drop_a_version
-- before INSERT INTO plan SELECT 'NEW', item, month, amount, person, entered FROM plan WHERE version = 'V3'
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount FROM plan
DELETE FROM plan WHERE version = 'NEW';

-- area large
-- query by_region
SELECT region, COUNT(*) AS n, SUM(quantity) AS quantity, SUM(amount) AS amount FROM large GROUP BY region ORDER BY region;
-- query since_a_day
SELECT SUM(amount) AS amount FROM large WHERE day >= DATE '2026-06-01';
-- query two_regions
SELECT region, SUM(quantity) AS quantity, SUM(amount) AS amount FROM large WHERE region IN ('R03', 'R07') AND quantity > 90 GROUP BY region ORDER BY region;
-- query month_and_group
SELECT EXTRACT(YEAR FROM s.day) AS year, EXTRACT(MONTH FROM s.day) AS month, i.item_group, SUM(s.amount) AS amount FROM large s JOIN items i ON s.item = i.item
GROUP BY EXTRACT(YEAR FROM s.day), EXTRACT(MONTH FROM s.day), i.item_group ORDER BY amount DESC, year, month, i.item_group LIMIT 20;
-- query by_country
SELECT c.country, SUM(s.amount) AS amount FROM large s JOIN many_customers c ON s.customer = c.customer GROUP BY c.country ORDER BY c.country;
-- query star
SELECT i.item_group, c.country, SUM(s.quantity) AS quantity FROM large s JOIN items i ON s.item = i.item JOIN many_customers c ON s.customer = c.customer
WHERE c.country IN ('C05', 'C17') AND s.day >= DATE '2025-01-01' GROUP BY i.item_group, c.country ORDER BY i.item_group, c.country;
-- query top_customers
SELECT customer, SUM(amount) AS amount FROM large GROUP BY customer ORDER BY amount DESC, customer LIMIT 5;
-- query customer_and_item
SELECT customer, item, SUM(quantity) AS quantity FROM large WHERE day >= DATE '2026-01-01' GROUP BY customer, item ORDER BY quantity DESC, customer, item LIMIT 5;
-- query largest_rows
SELECT id, amount, document FROM large ORDER BY amount DESC, id LIMIT 5;
-- query different_documents
SELECT COUNT(DISTINCT document) AS n FROM large;

-- area changes
-- query load_csv
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < 0
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(weight) AS weight, MAX(day) AS day FROM target
COPY target FROM '$FILES/half.csv' (FORMAT CSV, HEADER);
-- query load_parquet
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < 0
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(weight) AS weight, MAX(day) AS day FROM target
COPY target FROM '$FILES/half.parquet' (FORMAT PARQUET);
-- query add_delivery
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < $HALF
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(id) AS id FROM target
COPY target FROM '$FILES/delivery.csv' (FORMAT CSV, HEADER);
-- query transform
-- before DROP TABLE IF EXISTS target
-- check SELECT COUNT(*) AS n, SUM(margin) AS margin, SUM(month) AS month FROM target
CREATE TABLE target AS SELECT s.id, s.day, EXTRACT(YEAR FROM s.day) * 100 + EXTRACT(MONTH FROM s.day) AS month, s.customer, c.country, c.branch, s.item, i.item_group, i.brand, s.quantity,
  s.amount, s.amount - s.cost AS margin, s.quantity * i.price AS list_price, CASE WHEN s.kind = 'return' THEN 'yes' ELSE 'no' END AS returned
FROM sales s LEFT JOIN customers c ON s.customer = c.customer LEFT JOIN items i ON s.item = i.item WHERE s.id < $HALF;
-- query totals_as_table
-- before DROP TABLE IF EXISTS target
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(quantity) AS quantity FROM target
CREATE TABLE target AS SELECT customer, item, EXTRACT(YEAR FROM day) AS year, SUM(quantity) AS quantity, SUM(amount) AS amount FROM sales WHERE id < $HALF
GROUP BY customer, item, EXTRACT(YEAR FROM day);
-- query update_a_month
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < $HALF
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(cost) AS cost FROM target
UPDATE target SET cost = cost + 1, kind = 'repair' WHERE day BETWEEN DATE '2024-03-01' AND DATE '2024-03-31';
-- query update_from_table
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < $HALF
-- check SELECT COUNT(*) AS n, ROUND(SUM(amount), 0) AS amount, SUM(cost) AS cost FROM target
UPDATE target SET amount = CAST(target.amount * f.factor AS DECIMAL(15,2)) FROM factors f WHERE target.item = f.item;
-- query delete_a_month
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < $HALF
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(id) AS id FROM target
DELETE FROM target WHERE day BETWEEN DATE '2024-03-01' AND DATE '2024-03-31';
-- query delete_scattered
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < $HALF
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(id) AS id FROM target
DELETE FROM target WHERE region = 'R05' AND quantity > 50;
-- query merge_large
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < $HALF
-- check SELECT COUNT(*) AS n, SUM(quantity) AS quantity, SUM(id) AS id FROM target
MERGE INTO target USING changes ON target.id = changes.id WHEN MATCHED THEN UPDATE SET quantity = changes.quantity, amount = changes.amount
WHEN NOT MATCHED THEN INSERT (id, day, customer, item, region, kind, quantity, amount, cost, weight, document)
VALUES (changes.id, changes.day, changes.customer, changes.item, changes.region, changes.kind, changes.quantity, changes.amount, changes.cost, changes.weight, changes.document);
-- query merge_small
-- before CREATE OR REPLACE TABLE target AS SELECT * FROM sales WHERE id < $HALF
-- check SELECT COUNT(*) AS n, SUM(amount) AS amount, SUM(id) AS id FROM target
MERGE INTO target USING few_changes c ON target.id = c.id WHEN MATCHED THEN UPDATE SET amount = c.amount
WHEN NOT MATCHED THEN INSERT (id, day, customer, item, region, kind, quantity, amount, cost, weight, document)
VALUES (c.id, c.day, c.customer, c.item, c.region, c.kind, c.quantity, c.amount, c.cost, c.weight, c.document);
