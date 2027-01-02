# JSSDB

An analytical database in Rust, and a platform on top of it that turns files, databases and streams into reports,
dashboards and planning in the browser. It is one program, `jssdb`, for a PC or a Linux server of your own.
The pages, the commands of the platform and its [Handbuch](docs/handbuch/README.md) are in German.

![Dashboard of the example project: one figure, two charts and a table](docs/handbuch/bilder/uebersicht.png)

**Status: early version.** It was tested on one Windows PC and in Linux containers, not in a company yet, and nobody from outside
has tested its security. Always keep the originals of data you cannot lose, and keep the platform off the open internet.
See [known limitations](docs/known-limitations.md). There is no download yet, so you [build it yourself](#build-and-run).

## The platform

The model is a folder of text files, which fits into Git. You write them yourself or describe what you want to an AI assistant such as
[AICA](https://github.com/Exc3pt10n/ai-code-assistant), for which JSSDB brings a [guide and read access](docs/platform.md#developing-with-aica).

- **Loading** on a schedule or as data change, from CSV, Excel and Parquet files, also [from S3 and Azure](docs/platform.md#files-from-the-cloud), PostgreSQL, [InfluxDB](docs/platform.md#influxdb), [other databases through ODBC](docs/platform.md#other-databases-through-odbc),
  [REST services](docs/rest.md), [Kafka and MQTT](docs/streams.md) and [SAP](docs/sap.md). `vorschlag` proposes a model from what it finds there. SAP was never tried with a real system. From PostgreSQL and SQL Server also changes alone, [from the log](docs/database-log.md).
- **Reports and dashboards** to filter, split and export, with computed figures, hierarchies, key dates, currencies and [lines of your own](docs/platform.md#lines-of-your-own), as in a profit and loss statement.
- **Planning** in forms or in Excel, with spreading, planning functions, comments and approval.
- **People**: [users and roles](docs/platform.md#users-and-roles) down to single regions and figures, sign-in with Active Directory or Entra ID, an administration in the browser,
  a [sealed log](docs/platform.md#who-changed-what), and [finding, handing out and deleting](docs/platform.md#the-data-of-one-person) the data of one person.
- **Operation**: a [package for Linux servers](docs/running-on-a-server.md) and an [installer for Windows](docs/windows-installer.md), updates with a way back, [backups every 10 minutes](docs/platform.md#backups), also to
  a second computer, [alarms and metrics](docs/platform.md#watching-the-platform), and shipping models from a PC to a server, if you want [by way of a test server](docs/platform.md#by-way-of-a-test-server).

## The database

- **SQL**: a [subset](docs/sql.md) with joins, grouping, `HAVING`, sorting, subqueries and window functions, from the command
  line or a [local server](docs/server.md), which can also write if told to,
  and which [psql and PostgreSQL drivers](docs/postgres.md) can use.
- **Three backends with identical results**: vectorized with AVX2 and threads, a
  [JIT](docs/jit.md) for scans with one aggregation, and an optional [GPU backend](docs/gpu.md) for the same.
  A naive reference interpreter is the oracle they are tested against.
- **[Automatic choice](docs/engine.md)** among them by a calibrated cost model that learns from measured
  times, within a fixed exploration budget.
- **Adaptive storage**: zone maps, dictionary-encoded text, numbers in 1 to 4 bytes where they fit, [compressed files](docs/storage-design.md#compressed-table-files), and layout advice from the workload.
- **[Tables larger than the memory](docs/storage-design.md#loading-on-demand)**: columns are read when a query needs them, and groupings and joins go to temporary files if they have to.
- **Loading** [CSV](docs/storage-design.md#loading-csv) and [Parquet](docs/storage-design.md#loading-parquet) files, also [while the server runs](docs/server.md#loading-files).
- **[Persistence](docs/storage-design.md)**: creating and replacing tables, durable inserts, deletes and updates through a log, transactions, checkpoints, crash recovery.
- **JQIR**, a typed, versioned, validated plan format with text and binary forms.
- **Exact float sums**: `SUM(f64)` is correctly rounded, so row order, threads, layout and device cannot
  change any result.

The question that JSSDB began with: how much hardware work per query can be avoided by choosing data representation, algorithms,
generated code and device to fit, without ever changing the answer? Choosing them *together* is no
advantage: in [our experiment](docs/experiments/joint-choice.md) it gained nothing over choosing one after the other.

## How fast

On 10M rows and 15 queries it was tuned on, JSSDB is faster than DuckDB 2.0.1 in all on one thread. On 16
threads it is ahead in 14 and level in one, an exact float sum.

Elsewhere it depends. 22 queries like those of TPC-H at scale 1 took 504 ms in total against 664 for DuckDB on a cloud machine with 4 threads.
In a [fixed set of 72 queries](docs/comparison-with-duckdb.md) for reports, planning, joins, little memory and changes, JSSDB takes 0.73 times as long as DuckDB on average with 4 threads in the
cloud, and 0.87 times with 16 threads on a PC. There, DuckDB is about twice as fast when tables are larger than the memory, and ahead when tables are changed. DuckDB also does far more than JSSDB. Read the [results](docs/performance-results.md) with their
[biases](docs/benchmark-methodology.md#known-biases).

## Build and run

Built and tested with Rust 1.101. On Windows it also needs the Visual Studio C++ build tools
and a short checkout path: `link.exe` fails (LNK1104) near 260 characters, in which
case set `CARGO_TARGET_DIR` to a short directory.

```
cargo build --release
cargo run --release --bin jssdb -- sql "SELECT count(*) FROM orders" --table orders=examples/orders.csv
cargo run --release --bin jssdb -- import orders examples/orders.csv --data mydb
cargo run --release --bin jssdb -- sql "SELECT count(*) FROM orders" --data mydb --time
cargo run --release --bin jssdb -- run examples/revenue.jqir --table orders=examples/orders.csv --check
```

The platform, with the example project of the [Handbuch](docs/handbuch/README.md):

```
cp -r packaging/windows/beispiel JSSDB-Beispiel
cargo run --release --bin jssdb -- app ausfuehren JSSDB-Beispiel
cargo run --release --bin jssdb -- app starten JSSDB-Beispiel
```

`jssdb check --data DIR` reports damaged tables without changing anything, and `--salvage` lets other
commands work with the intact ones. `jssdb recover NAME --data DIR` shows which rows of a damaged table are
intact and can store them; without a name it does the same for a database whose manifest or log is
damaged. `jssdb` without arguments lists all commands.

`--backend auto` pays off only for repeated queries in one process, so mainly with `serve`; run
`jssdb calibrate FILE` first and pass `--telemetry FILE`. With `--learned FILE` the next process goes on with
[what this one learned](docs/engine.md#keeping-what-was-learned).

`cargo test --workspace` runs every test. `JSSDB_SEED` and `JSSDB_CASES` steer the
random-plan tests, and `JSSDB_DUCKDB=PATH` adds a comparison of SQL results with DuckDB.

### Automatic checks

Every pull request and every push to `main` is built, linted with Clippy and tested on Linux and
Windows, including the comparison with DuckDB and loading from PostgreSQL. The checks do not cover:

- **The GPU backend on a real GPU.** On Linux its tests run on Mesa's software renderer, which shows
  wrong results but no faults of a GPU's driver and nothing about speed. On Windows they skip themselves. Run
  `cargo test -p jssdb-gpu -- --nocapture` on a machine with a GPU; `SKIPPED` shows that none was found.
- **Speed.** Nothing is benchmarked. Four tests of how quickly a query stops are run, but their
  failure does not fail the checks, because shared runners are too uneven.
- **Release builds** and formatting. Only the [Windows setup](docs/windows-installer.md) and the [server package](docs/running-on-a-server.md#building-the-package) are built that way and tried, with the update from earlier versions.

If the platform or the command line changes, a second workflow uses its pages in a real browser. How to run
these tests is in [platform.md](docs/platform.md#testing-the-pages). They cover Chromium only.

Every day, and when a library changes, a third one looks for [known vulnerabilities](SECURITY.md#vulnerabilities-in-libraries) in the libraries. It also refuses libraries whose license does not allow a commercial license of JSSDB ([deny.toml](deny.toml)).

## Documentation

[Architecture](docs/architecture.md) ·
[Engine](docs/engine.md) ·
[SQL](docs/sql.md) ·
[Server](docs/server.md) ·
[Platform](docs/platform.md) ·
[Handbuch](docs/handbuch/README.md) (German) ·
[Running on a server](docs/running-on-a-server.md) ·
[Installer for Windows](docs/windows-installer.md) ·
[REST services](docs/rest.md) ·
[Streams](docs/streams.md) · [Changes from a database log](docs/database-log.md) ·
[SAP](docs/sap.md) ·
[Entra ID](docs/anmeldung-entra.md) (German) ·
[Making a new version](docs/releasing.md) ·
[Changes](CHANGELOG.md) (German) ·
[PostgreSQL clients](docs/postgres.md) ·
[JQIR specification](docs/jqir-specification.md) ·
[Execution](docs/execution-engine.md) ·
[JIT](docs/jit.md) ·
[GPU](docs/gpu.md) ·
[Storage](docs/storage-design.md) ·
[Optimizer](docs/optimizer-design.md) ·
[Hardware](docs/hardware-backends.md) ·
[Benchmarks](docs/performance-results.md) ·
[Decisions](docs/decisions.md) ·
[Research](docs/research.md) ·
[Security](docs/security.md) ·
[Known limitations](docs/known-limitations.md) ·
[Roadmap](docs/roadmap.md)

## Security

How to report a vulnerability in confidence: [SECURITY.md](SECURITY.md).

## License

Copyright (C) 2026 Sebastian Jansen

JSSDB is dual-licensed:

- **Open source**: the [GNU Affero General Public License, version 3 only](LICENSE)
  (`AGPL-3.0-only`). If you distribute JSSDB, or let users interact with a modified version over a
  network, you must offer them the corresponding source code under the same license.
- **Commercial**: a separate license for uses that do not fit the AGPL. Contact:
  [kontakt@jansesoft.de](mailto:kontakt@jansesoft.de).

The third-party crates listed in `Cargo.lock` keep their own licenses. All of them allow use in
commercial products and ask for their notices, which every package has in `Lizenzen-Dritter.txt`. For contributions see
[CONTRIBUTING.md](CONTRIBUTING.md).
