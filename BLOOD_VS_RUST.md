# Blood vs Rust backend

Agent-facing scoreboard for the two backend implementations. Use it to compare them, improve both, and port advantages in either direction. Overwrite figures when you re-measure; git keeps the history.

- **Rust** (`rust/`): the production implementation.
- **Blood** (`apps/dataviz_blood/`): experimental port. The language is pre-alpha and its cryptography is unaudited, so do not deploy it.
- **Behavior contract:** both must produce equivalent results. A bug found in one is checked in the other.

## Figures: 2026-12-25

Both at `27418253`, measured the same evening on an idle machine. Rust build times are from `9a224eb0`, that morning, unless dated otherwise. Same machine for both: WSL Ubuntu 24.04, 12 threads, 15 GB RAM. Blood 0.0.22, Rust 1.100.1, DuckDB 2.0.0, release servers. Lower is better except for requests per second. Differences of a few percent are noise.

### Build

| | Rust | Blood |
|---|---|---|
| Cold release build of server, tools and MCP | 668 s, 550 s of it DuckDB (2026-12-24) | 134 s, plus about 65 s for the Hyper bridge |
| Release rebuild after a shared-core edit | 80 s for all three | 46 s for all three |
| Release rebuild of the server alone | not separable | 5.5–6.8 s |
| Cold dev build | 99 s, prebuilt DuckDB (2026-12-24) | 62 s |
| Dev rebuild of all three, shared-core edit | 7–9 s | 42 s |
| Dev rebuild of the server alone | not separable | 5.7 s |
| Cold type check | 36 s | 19 s |
| Type check after an edit, server / shared core | 2.7 s / 3.6 s | 2.5 s / 2.5 s |

Release Rust compiles DuckDB from source (`bundled-duckdb`); Blood links a prebuilt `libduckdb.so`. The cold figures therefore do not compare the languages alone.

Blood is fast only while one program is rebuilt. After building another program (`tools` or `mcp`), the next server build takes 29–31 s. Blood 0.0.22 builds about 15% slower than 0.0.19.

### Size

| | Rust | Blood |
|---|---|---|
| Server | 161 MB | 148 MB: 28 server + 96 DuckDB + 23.6 Hyper bridge |
| Tools / MCP | 12.0 MB / 15.9 MB | 5.4 MB / 3.9 MB |
| Production lines | 243,700 | 190,400, with about 29% more characters |

The Hyper bridge (`rust/hyper-bridge`) is Rust code used only by Blood. Both also need Tableau's `hyperd` (261 MB).

### Server

Requests per second with 1 / 8 clients, then p99 with 8 clients. All answers are equal.

| Route | Rust | Blood |
|---|---|---|
| `/healthz` | 3,770 / 20,200, 0.7 ms | 3,550 / 20,900, 0.5 ms |
| Job by id | 484 / 2,310, 5.9 ms | 514 / 1,900, 12.0 ms |
| Project list | 461 / 2,310, 5.1 ms | 526 / 1,900, 11.5 ms |
| Project | 279 / 1,500, 6.5 ms | 233 / 1,210, 8.2 ms |
| First page | 186 / 891, 10.8 ms | 219 / 1,090, 8.7 ms |
| DuckDB query | 78 / 381, 28 ms | 93 / 385, 49 ms |
| Peak memory | 127 MB | 157 MB |

Reusing unchanged version documents raised the project route about 3 times in Rust and 2.7 times in Blood, and the first page 1.7 and 2.1 times. Access is still checked on every request.

### MCP

| Call, requests per second with 1 / 8 clients | Rust | Blood |
|---|---|---|
| `initialize` | 558 / 2,220 | 539 / 1,860 |
| `tools/list` | 529 / 2,240 | 496 / 1,840 |
| `workspace_explorer` | 244 / 1,110 | 257 / 925 |
| `inspect_project` | 136 / 701 | 110 / 515 |
| `semantic_explorer` | 135 / 648 | 94 / 458 |
| `versions` | 185 / 1,020 | 171 / 812 |

Over stdio both start in about 3 ms. Peak memory is 34 MB in Rust and 30 MB in Blood.

### `migrate-workbook`, public demos

Best of 3 runs; peak memory in parentheses.

| Workbook in `Demos/` | Rust | Blood | Blood / Rust |
|---|---|---|---|
| `Sample Superstore Dashboard.twbx` (Hyper) | 0.64 s (148 MB) | 0.77 s (148 MB) | 1.19 |
| `Tableau Calculations.twbx` | 0.46 s (141 MB) | 0.52 s (139 MB) | 1.14 |
| `Tableau Dashboards.twbx` | 0.43 s (129 MB) | 0.55 s (141 MB) | 1.27 |
| `Tableau LOD Expressions.twbx` | 0.44 s (122 MB) | 0.54 s (139 MB) | 1.23 |
| `dimensional-flat-v2018.2.twbx` | 0.64 s (149 MB) | 0.77 s (151 MB) | 1.21 |
| `hierarchy-navigator-legacy.twbx` | 1.25 s (181 MB) | 1.45 s (191 MB) | 1.16 |
| `hierarchy-navigator-v2.twbx` | 1.16 s (179 MB) | 1.37 s (187 MB) | 1.19 |
| `shapes-test.twb` | 0.07 s (39 MB) | 0.06 s (47 MB) | 0.93 |
| `RetailOperations.twb` | 0.03 s (29 MB) | 0.03 s (43 MB) | 1.05 |

Keeping the row order of Hyper extracts cost at most a few percent on these files. Its cost on large extracts has no earlier figure to compare with. `tableau-forecast.twbx` (21 MB) takes 12.3 s (857 MB) in Rust and 12.5 s (957 MB) in Blood, one run each.

Worker, four public demos in a row, each import in a confined process: 2.2 s in total and a peak of 148 MB in both.

### Private workbooks

Results only; the files are not in the repository. Same method as above.

| Workbook | Rust | Blood | Blood / Rust |
|---|---|---|---|
| Private 8 MB Power BI file | 5.53 s (605 MB) | 5.26 s (813 MB) | 0.95 |
| Private 11.7 MB Tableau workbook | 2.20 s (462 MB) | 1.77 s (247 MB) | 0.80 |

The Tableau output is identical. The Power BI output differs in 41 numbers, by rounding only.

### Output equivalence

`compare.sh migrate --all --check` runs 51 public and generated files. Both behave the same in all of them: 46 with equal output, 3 that differ only by rounding, and 2 malformed files that both reject.

In `pbi-store-sales.pbix` rounding also swaps rows of a table sorted by a sum. DuckDB adds floating-point numbers in a varying order, so sums that should tie differ in the last digit and two runs of Rust differ there too. The check accepts this only when a numeric column still matches position by position and the rows are otherwise the same.

Visuals that fail in both: 12 in `tableau-forecast.twbx` (it was 32) and 1 in the generated file with a binary column. Of the 12, 7 need a lookup table that is not imported, 2 use `RANK` or `RUNNING_SUM`, 1 sums a text column, and 2 mix a conditional set with other context filters, whose order Tableau does not document.

Hyper binary and spatial columns are left out with a warning. A table with only such columns and no measures is still rejected. Some visuals of `pbi-artificial-intelligence.pbix` and `pbi-store-sales.pbix` have no translated query. No output was opened in Power BI Desktop for this check.

## Known gaps in Blood

- At most 56 requests run at once; the runtime sets this limit.
- A crash restarts the whole server in about 0.2 s and drops the requests in progress. Rust loses only that connection.
- `https://` proxies are not supported.
- Hyper columns of type uint64, decimals above 38 digits or negative scale are not a gap: `hyperd` itself refuses to create them.

Neither side of this comparison has run against real S3. Blood's SQL Server client has only met a simulator.

## Porting candidates

Items marked *hypothesis* need a profile or measurement before any change. Build and dev loop work follows the ordered plan in `AGENTS.md`.

**Blood → Rust**

1. Shorten release rebuilds, for example by splitting `dataviz-server`. *Hypothesis.*
2. Skip the connection check before each transaction. It costs one round trip, three times per request, in both. A dead connection would then need a safe retry, so this is only simple for reads.

**Rust → Blood**

1. Close the 1.2 ratio in Tableau migrations. The worker shows no gap. *Hypothesis:* process start and staging.
2. Raise throughput with 8 clients on job, project list and MCP project calls, 17–30% behind Rust.
3. Avoid running value-map statements twice in the exporter preflight, about 2.5% of the CPU in Blood. *Hypothesis:* Rust does the same.
4. Lower the peak memory of Power BI imports: 813 MB against 605 MB.
5. Lift the 56-request ceiling if the runtime allows it.

**Both**

1. Check the MCP token without a separate `GET /api/connectors` on every call.
2. Give MCP a small summary endpoint, so `inspect_project` and `semantic_explorer` do not fetch the whole model.
3. Read history and draft access in one query in Blood, and the current revision in one query in Rust.

**Done since the first baseline**

- Both: a version cache keyed by tenant, version, page and row revision; project summaries in one query; stable Hyper row order; Hyper time, interval and zoned timestamp columns; scaled Power BI columns; conditional Tableau sets; text keys related to integer keys; abandoned uploads collected after 24 hours.
- Both: imports run in a child process without credentials or network; fair-use limits, a job queue and upload links; `FIXED` totals follow Tableau's filter order.
- Rust: prebuilt DuckDB for development; one round trip for single-query reads; prepared statements inside transactions; DuckDB queries stop when the client leaves.
- Blood: supervisor for the API and MCP servers; abandoned requests are dropped and their queries interrupted; proxies and IPv6; Hyper intervals; Parquet page indexes; missing log events; one line per MCP worker; the same PostgreSQL changes as Rust.
- Blood migrations: rows stay typed between DuckDB and the exporter instead of passing through JSON, each step shares one DuckDB reader, and JSON values are moved instead of copied. CPU fell by 20–47% on the slowest demos, to about the level of Rust, with identical output.
- Rust peak memory in migrations came from glibc arenas. `MALLOC_ARENA_MAX=1` lowered it by 15–36% (267 → 180 MB for Calculations, 334 → 283 MB for dimensional-flat) at the same speed, so the worker image sets it. The API server gained nothing from it.

## Lessons that apply to both

- An untyped `NULL` column needs its own case when reading DuckDB results. Arrow's `NullArray::is_null` returns false. Both ports rejected such queries.
- Check that the binaries under test are the ones just built. A failed build once left the previous ones in place, and an old Hyper bridge made one import fail.
- Blood's `Channel` wakes every waiting receiver. Giving each worker its own line raised `/healthz` from 1,900 to 24,000 req/s.
- A child inherits blocked signals. `hyperd` ignored `SIGTERM` until the 5 s kill, so launch it with stop signals unblocked.
- Count PostgreSQL round trips and re-parsed statements before tuning anything else on that route. Removing them raised it by about 70% in Rust and 115% in Blood.
- Tenant isolation depends on `set_config` reaching PostgreSQL before the query. When pipelining, prepare every statement first: a cache miss lets later messages overtake it. In Blood, a `sql.Db` layer without its own `run_batch` splits the batch into separate transactions.
- A transaction dropped without `ROLLBACK` discards its connection. Roll back expected refusals such as an exceeded quota.
- WSL's clock can step back: 0.6 s every 32 s on the reference machine. Per-job times come from that clock, so a round can show a job at 0.0 s. Trust the totals, which use a monotonic clock, and repeat the round.
- A steady 40 ms pause per request usually means Nagle's algorithm with delayed ACKs. Check the test server before blaming the program under test.
- A Blood checkout keeps its build cache in `.blood` folders next to the sources. Copying them turns a cold build into a 5 s one.
- Blood's `Fs.write` flushes to disk. Use `write_atomic` for scratch files.
- Test on Linux with umask `0002` and `0022`. Hard links and group-writable directories broke local tables there while Windows passed.
- DuckDB ignores an interrupt sent before the statement starts. Repeat it until the query stops.
- A direct redirect of WSL output can overwrite part of the file and give wrong test counts. Pipe it through `cat`.
- When two outputs differ, run the same implementation twice before looking for a porting bug.

## How to re-measure

`scripts/dev/compare.sh` runs each part in WSL: `build-rust`, `build-blood release|dev|check`, `migrate [FILE...]`, `worker [FILE...]` and `http`; `size` counts source lines locally. The two release builds must run first. File arguments are Linux paths and default to the public demos. If the Rust server links the prebuilt DuckDB, set `LD_LIBRARY_PATH` to its folder.

`build-rust` takes about 20 minutes and each `build-blood` mode 1–3 minutes, on every core. Ask before starting them on a PC in use.

1. Run both on the same Linux host, one at a time, with nothing else running and no build in progress.
2. Build Rust with `cargo build --release --locked --offline --timings -p dataviz-server -p dataviz-tools -p dataviz-mcp`, in a disposable copy of the sources outside this checkout. Report the `libduckdb-sys` time separately.
3. Build Blood with `blood build --release dv.dataviz_server.main -o OUT`, then `dv.dataviz_tools.main` and `dv.dataviz_mcp.main`. Start from an empty cache for cold figures.
4. Time `dataviz-server migrate-workbook --source FILE --output DIR --name run --json`, alternating implementations, and keep the best of 3. Set `DATAVIZ_HYPERD_PATH` for Hyper workbooks.
5. **Reject any run that logs `visual_query_failed` or exits non-zero.** Failed visuals make an implementation look faster.
6. For the worker, recreate the database and empty the object store before every round. Leftover objects make jobs slower or fail.
7. Compare output files as well as times.
8. Results from private workbooks may be recorded here under a neutral label. Never add the workbooks, their data values or screenshots.
