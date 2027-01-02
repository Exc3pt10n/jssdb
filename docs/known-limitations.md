# Known limitations

**Data and queries**
- Types are bool, i64, f64, utf8, date, timestamp, timestamptz and decimal with up to 38 digits. Sums and products of those
  with up to 18 digits must fit into 18 digits as well, unless a `CAST` makes them longer. [Longer ones](sql.md#rules) are slower. Models of the platform have at most 18 digits. Times with a time zone are always shown in UTC, and months can only be added to constant dates.
- The [SQL subset](sql.md) is what the platform and common tools needed, not the whole language.
- `DELETE`, `UPDATE` and `MERGE` change one table each. Each statement
  makes the next query [write the columns it reads anew](storage-design.md#noted-changes), about 30 ms for two columns of 10M rows, and logs updated
  rows with all their columns. They suit occasional corrections, not many small changes. For every run of neighboring rows that go,
  about 48 bytes are needed. If that exceeds a third of the memory, the statement fails and has to be divided.
- In the server every `UPDATE` and `DELETE` copies the columns that it searches, if the table was changed since they were last read: [about 30 ms](server.md#writing) for 10M rows, also for one row. `INSERT` does not.
- `INSERT` and `CREATE TABLE ... AS` gather new rows in memory, column by column if they read at least 65,536 rows. What does not fit
  goes [to a temporary file](execution-engine.md#results-as-tables). Only the vectorized backend does that. For much data that is in a file, use [`COPY`](sql.md#copy). The types of a CSV file are never guessed, so its header or an existing table has to say them.
- [Parquet files](storage-design.md#loading-parquet) are loaded, not queried in place. Nested values, times of day, UUIDs and
  decimals with more than 38 digits are refused. So are some columns of unsigned 32-bit integers in files that DuckDB wrote with
  `PARQUET_VERSION v2`, because the decoder does not accept how they are stored.

**Durability**
- [Transactions](server.md#transactions) have snapshot isolation, which is weaker than serializable: two of them can each
  change what the other has read. [Keys and other constraints](sql.md#defaults-and-constraints) hold in any case.
- Keys have no index, `ON DELETE CASCADE` does not exist, and a default is one value, so nothing counts up by itself.
- Crash recovery was tested by simulated failures and killed processes, on Windows (NTFS) and in Linux containers, and by [20 imitated
  power cuts](running-on-a-server.md#long-runs-and-power-cuts). The power of a real machine was never cut.
- Damaged table files can be [set aside](storage-design.md#damaged-table-files) and their intact rows
  [recovered](storage-design.md#recovering-rows). One wrong byte costs all values in its 1 MiB block, which can be [millions of rows](storage-design.md#recovering-rows) of a well compressed column, and
  the recovered table carries no mark that rows are missing.
- If a log entry is lost, later deletes and updates of the same table are
  [lost as well](storage-design.md#recovering-a-database), and deleted rows are back.
- A [server that writes](server.md#checkpoints) and the platform make checkpoints by themselves. Single commands do so only if the log gets too large to be held in memory. Until one is made, the log grows and deleted
  rows stay on disk.
- A damaged manifest or log keeps the database from being opened until what is left was
  [copied to a new directory](storage-design.md#recovering-a-database). That needs as much space again, and
  the new database carries no mark either. If the manifest and its copy are both damaged, nothing can
  be recovered. Both are on the same disk, so this is no backup.

**Resources**
- The [memory limit](execution-engine.md#memory-limit) holds per query, 2 GiB by default, not for all
  together. Tables, finished results, loading and the bounded state of the JIT and the GPU are not
  counted. On Windows the allocator keeps [up to about 2 GiB more](decisions.md) than JSSDB asked for in a test with TPC-H. Running out of memory still aborts the process.
- Groupings, joins and window functions with `PARTITION BY` that need more memory than allowed use [temporary files](execution-engine.md#temporary-files). Results, full sorts
  and other window functions do not, and fail. So does a join whose key has one value in too many rows. The JIT and GPU backends never use them.
- A cancelled query stops at the next check, not at once: about every 65,536 rows on the CPU, and
  between chunks on the GPU. Compiling, and a sort in the reference interpreter, run to their end.
- The server runs at most 8 queries at once, in order of arrival, and [one more](server.md#many-clients-at-once)
  for at most 100 ms, so that short ones need not wait for long ones. One that takes 200 ms still does, and
  a query keeps the threads it got at its start. Programs that call the engine directly have to use
  `Gate` themselves.
- Threads are not pinned, and the operating system may put them on slow cores.
- Top-N sorts and final results use boxed rows. Results without a sort are boxed on one thread.
- While a CSV or Parquet file is loaded, its columns exist in parts that are then joined, so for a moment more memory is
  needed than for the finished table. Beyond a [limit](storage-design.md#loading-on-demand) the parts are on disk instead. A quote that is never closed makes the loader read the rest of
  the file into memory before it fails.

**Adaptivity**
- What was learned is [kept](engine.md#keeping-what-was-learned) only on request, and every change to the
  engine's source discards it. Processes that share the file overwrite each other's findings.
- Calibration does not always succeed, and has to be repeated after every change to the engine's source.
  It does not notice when it was made with another number of threads.
- The automatic choice gains 9% on the repeated test workload, far less than an ideal choice
  would, and loses on queries that take microseconds.
- Layout advice is not applied automatically, and its cost figures are not calibrated.

**Security**
- While mapping a new block, a library below the JIT briefly has it empty, writable and
  executable; see [jit.md](jit.md).
- The server of the database (`jssdb serve`) listens on 127.0.0.1 only and has no authentication or encryption, also on the port for
  [clients of PostgreSQL](postgres.md). With `--write`, every program and
  user on the machine can change and drop the tables. The [platform](platform.md) has users, roles and encryption of its own.
- The platform's roles protect its pages, not its files: whoever can read the project folder or a backup can read all data.
- No outsiders have tested the security. Keep the platform in a company network or a VPN.
- The parsers are fuzzed by mutation in the test suite, not by a coverage-guided fuzzer.

**Evidence**
- Tested on one Windows PC with one GPU, on machines of GitHub, and in Linux containers in the cloud, all x86-64. The platform has not run on a
  real server in a company yet, nor longer than an hour under load.
- [200 people at once](platform.md#how-many-people-it-serves) are measured with 3 million rows on 4 cores. With 500 who all filter
  differently, an overview took more than 5 seconds.
- Sources and sign-in were tried against real software where it was free to use, not against SAP, Entra ID, a private bucket of Amazon, Azure or an Active Directory of Microsoft.
- No comparison with PostgreSQL. The 22 queries of TPC-H agree with DuckDB at scale 0.02; what was timed are
  [queries like them](performance-results.md#joins-and-like) on made-up data of scale 1 and 5, in the cloud and with an older version on the PC. The ClickBench queries agree with DuckDB on 3,000
  made-up rows and were neither timed nor run on the real data.
