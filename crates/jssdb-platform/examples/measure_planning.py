"""The work of measure_planning.rs with DuckDB: python measure_planning.py FILE [ROWS]. FILE must not exist."""

import os
import statistics
import sys
import time

import duckdb

path = sys.argv[1]
rows = int(sys.argv[2]) if len(sys.argv) > 2 else 10_000_000
assert not os.path.exists(path), "FILE exists"
db = duckdb.connect(path)
db.execute(f"""CREATE TABLE absatz AS SELECT printf('P%03d', i * 7919 % 500) AS produkt, 202601 + i // 500 % 12 AS monat,
    i AS beleg, i * 31 % 100 AS menge FROM range({rows}) t(i)""")
db.execute("""CREATE TABLE journal (version VARCHAR NOT NULL, produkt VARCHAR, monat BIGINT, differenz BIGINT NOT NULL,
    nutzer VARCHAR NOT NULL, zeit TIMESTAMP NOT NULL)""")
ACTUAL = "SELECT produkt, monat, SUM(menge) FROM absatz GROUP BY ALL"
PLAN = "SELECT produkt, monat, SUM(differenz) FROM journal WHERE version = 'plan' GROUP BY ALL"
db.execute(f"INSERT INTO journal SELECT 'plan', *, 'ich', now()::TIMESTAMP FROM ({ACTUAL})")
db.execute("CHECKPOINT")


def total():
    return db.execute("SELECT SUM(differenz) FROM journal").fetchone()[0]


ms = lambda t: f"{t * 1000:.1f} ms"
for keep in [False, True]:
    actual, times, entries = db.execute(ACTUAL).fetchall(), [], []
    for n in range(60):
        key = (f"P{n * 7 % 500:03}", 202601 + n % 12)
        before = total()
        start = time.perf_counter()
        current = {(p, m): v for p, m, v in db.execute(PLAN).fetchall()}[key]
        db.execute("INSERT INTO journal VALUES ('plan', ?, ?, ?, 'ich', now()::TIMESTAMP)", [*key, current + 1 - current])
        entries.append(time.perf_counter() - start)
        if not keep:
            actual = db.execute(ACTUAL).fetchall()
        plan = db.execute(PLAN).fetchall()
        times.append(time.perf_counter() - start)
        assert sum(r[2] for r in plan) == before + 1 and len(actual) == 6000
    print(f"DuckDB {duckdb.__version__}, {rows} rows, {'sums of ist kept' if keep else 'all sums anew'}: median "
          f"{ms(statistics.median(times[10:]))} (entry {ms(statistics.median(entries[10:]))}), slowest {ms(max(times[10:]))}")
