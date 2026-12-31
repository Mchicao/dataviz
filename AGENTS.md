# DataVIZ - Agent Instructions

## Product Direction

- Read `Docs/architecture/PRODUCT_VISION_AND_MVP_CONTRACT.md` before proposing architecture, scope, releases, or priorities. It is the agreed product and portfolio contract; do not replace it with migration-specific goals.
- **Primary destination: cloud-hosted SaaS.** DataVIZ is a cloud-hosted, multi-tenant SaaS with API-first contracts and centralized authorization. Local execution and desktop validation are supported stages and verification methods, not architectural dependencies.
- DataVIZ replaces Power BI Desktop and Power BI Service: cheap for customers, cheap to serve, fast, and easy for viewers and authors. Every capability must be operable by agents through MCP.
- Migration from Tableau and Power BI into DataVIZ is an essential entry path with numerical fidelity, recognizable visual equivalence, and validation evidence. PBIP export is a portability and validation target, not DataVIZ's final product or a requirement to change the implementation language.
- `Sample Superstore` (`Sample_superstore`) originated in Tableau. Its public/synthetic source is `Demos/Sample Superstore Dashboard.twbx`; PBIP files under `output/` are migration artifacts, not an original Power BI dashboard.
- Tableau and Power BI migration are entry paths, not DataVIZ's only origins. The architecture must also support data connections, files, APIs, semantic models, and projects created in the product. Do not couple the IR or roadmap to an existing TWB, TWBX, PBIX, or PBIP.
- **Hybrid manual and agentic authoring:** users must control calculations, metrics, charts, bindings, filters, interactions, position, size, colors, titles, and themes in the product UI. Agents may change the same properties through typed IR operations. UI, SDK, and agents must produce the same versioned diff with preview, validation, and human approval, never parallel models.
- **Agent-native insight liberation:** DAX/LOD formulas, metrics, business rules, semantics, insights, and results must feed an analytical knowledge base rather than remain trapped in visualizations. Preserve provenance, dependencies, version, filters, granularity, and timestamps, and expose them through a semantic API, SDK, and MCP so agents can discover, reason, compare, audit, and propose actions.
- Agents do not replace manual editing and receive no free-form SQL, secrets, or implicit publishing authority. They propose bounded changes and actions; policies govern execution, and users may accept, edit, or reject them.
- Determine current feature support from the implementation and its evidence, rather than historical milestone descriptions. Distinguish local/demo workflows, integrated service workflows, and verified hosted operation.
- Private dashboards available on this PC (`Ejemplos/`, ignored files in `Demos/`, or local folders the user points to) may be used locally to develop and validate the product. Results derived from them may be published: timings, memory, sizes, counts, pass/fail outcomes, fidelity findings and defects found. Never publish the dashboards themselves or data from them on GitHub or any other public or external place: no source or migrated files, extracts, data values or screenshots. Refer to them by a neutral label such as "private 8 MB Power BI file", and use public or synthetic demos for tests, fixtures and examples.

## Rust-first implementation

- The whole backend is Rust: API, worker, MCP, migration, parsers, compilers and validation tools live in `rust/`. Write new first-party backend, parsing, compilation, data-processing, worker and infrastructure logic there; do not add a second implementation in another language.
- Preserve the canonical IR, language-neutral API/storage contracts, numerical fidelity, authorization, RLS, approvals and resource limits when replacing an implementation. Verify the relevant behavior before activating its replacement.
- Keep React/TypeScript for the browser and another language only where a platform or required SDK needs it. Python remains for demo data generators, deployment scripts and the ADOMD bridge to Power BI Desktop. Explain such boundaries briefly. Reuse established engines and libraries rather than reimplementing cryptography, database protocols or storage formats.
- This direction supersedes historical Python-first or Rust-as-a-future-option language choices in project context. Historical evidence remains scoped to the implementation that produced it.

## Keep moving

- Never leave authorized work idle while waiting for a user reply. Ask only when the rules require confirmation or the answer changes the result, then continue at once with every part that does not depend on it, and repeat the open questions at the end of the reply.
- When the user says "continue", "continúa" or similar, check whether Battlefield 6 (`bf6.exe`) is running. If it is not, heavy work is allowed without asking: builds, full suites, WSL, and opening Docker Desktop, even if the user asked earlier to keep it closed or work light. If it is running, do only light work and leave the heavy part for later. Check again before each heavy step, because the user may start playing in the meantime.
- Check observable state yourself instead of asking the user to report it: whether a process ended, a file is free, a service answers, a quota came back or a disk is mounted.
- When one step is blocked, state what blocks it, move to the next pending item and retry the blocked step when its condition changes. End the turn only when everything left needs the user or a running job that will notify you.

## Shared builds and agent capacity

- When delegation is authorized, use T3 `delegate_task` and assign distinct files and checks. Check provider quota when visible. Start small if capacity is uncertain. On a usage limit, pause new work on that quota. Read the interrupted thread and inspect its diff before resuming unfinished work with the requested provider and model.
- Before sending a follow-up to a delegate, check that its last run did not end with a usage limit or an error. A message sent to an exhausted OpenCode session stays in `starting` with no start time and never fails. If a run has no `startedAt` after two minutes, or no new activity for ten, cancel it with `task_cancel`, review its diff and finish the work yourself or give it to another authorized provider with quota.
- Only the orchestrator runs Cargo during parallel work. Collect affected packages and test filters from each agent, deduplicate them and run the smallest relevant checks once. Report skipped or interrupted checks explicitly.
- Before parallel links on Windows, check free RAM, the gap between committed memory and the commit limit, and active Windows and WSL builds. Under pressure, avoid overlapping heavy jobs and use `-j 1`. After an allocation failure, recheck available memory before retrying.
- Before a cold build, benchmark or other run that keeps the CPU busy for more than about a minute, check the profile, package and free memory. Run it without asking when the task needs it, unless `bf6.exe` is running or the user has said since their last "continue" that the PC is in use; then do the light work first and leave the heavy run for later. Cargo 1.100.1 can store artifacts under `target/debug/build/<package>/<hash>/out` even when `debug/deps` is absent. A different feature set can still rebuild dependencies.
- Prefer native bounded file reads and searches when available. Use shell pipelines when the operation requires transformation or aggregation.
- Use completion notifications or blocking process waits when available. Avoid fixed sleeps followed by repeated status or log reads.

## Rust dev loop

- `rust/` is one Cargo workspace: `rust/Cargo.toml`, one `rust/Cargo.lock`, one shared `rust/target`. Never add per-crate lockfiles, crate-local target directories or a crate-specific `CARGO_TARGET_DIR`.
- **DuckDB is prebuilt in development.** Run `bash scripts/dev/fetch_duckdb.sh` once per clone and run `cargo` from `rust/`, where `.cargo/config.toml` points at the library. Everything that ships or gates a release (`deploy/g2a/Dockerfile.server`, CI, release comparisons) must pass `--features bundled-duckdb`, which compiles DuckDB in 7–12 minutes. The prebuilt library contains extensions that the bundled one lacks, so run the `service-query` tests with that feature after a DuckDB upgrade or a new SQL function. Keep the version and digests in the script equal to the `duckdb` crate.
- Pin toolchain and dependencies: Rust per `.github/workflows/rust.yml`, every command with `--locked --offline`, dependency versions only through `[workspace.dependencies]`, common lints through `[workspace.lints]`.
- Scope checks to the affected package, test target and filter. Reserve `--workspace` and release rebuilds for integration checkpoints. Windows links with the toolchain's `rust-lld`.
- A `--workspace` build unifies `serde_json` features across crates and changes number parsing, float text and key order. Code and tests must give the same result in both modes.
- `tests/replay.jsonl` files hold recorded request and answer pairs of each compiler or parser; `dataviz-replay` compares them by value. Change a recorded answer only when the behavior changes on purpose.
- Put cross-crate helpers in a shared workspace crate instead of copying them. Shared JSON parsing must not depend on `serde_json` features.
- If Cargo waits on a build lock, let the active build finish and reuse its results. When idle, prefer `cargo clean -p <pkg>` for disk pressure and reserve `cargo clean --profile dev` for broader cleanup. Never delete a shared target during a build.
- Integration tests of `dataviz-server` and `dataviz-mcp` are modules of one binary, `tests/integration/main.rs`, to avoid repeated linking. Add a module there instead of another file in `tests/`, and select it with `cargo test -p dataviz-server --test integration -- <module>`.
- `python scripts/dev/test_rust.py [PACKAGE...] [--dependents] [--clippy]` tests the changed packages, one per cargo call. Each new `-p A -p B` combination rebuilds shared dependencies with other features.
- Heavy `compare.sh` actions and `test_rust.py` stop with exit code 3 when free memory is low. Wait or close programs instead of lowering `DATAVIZ_MIN_FREE_GIB`. While developing, use `build-rust keep`, `build-blood keep` and `migrate --check --failed`.
- `scripts/dev/compare.sh test-rust` runs the ignored PostgreSQL tests in WSL against a disposable database.
- Reuse one WSL lane per task with `scripts/dev/blood.sh LANE sync|check|test|lint|replay|live`. Use `scripts/dev/blood.sh LANE verify dv.<package>...` to sync once and run check, test and lint in order for each package. Each call syncs with `rsync --delete`. Keep independent builds outside the mirrored trees, especially `~/blood-work/LANE/rust`. Never sync over an active build.
- Use `dv.<package>` for Blood check, test and lint, and `<package>` for replay and live. Test one package per call and confirm the executed count. Selections over 500 can exit 0 without running. Leave `LD_LIBRARY_PATH` unset because the binaries carry an rpath. After changing `rust/hyper-bridge`, run `scripts/dev/compare.sh build-bridge`.
- Enable the commit and push hooks once per clone with `git config core.hooksPath scripts/hooks`; it checks staged files only (whitespace, size, ruff, rustfmt). The same setting enables `post-commit`, which runs `cargo clean --profile dev` when `rust/target/debug` exceeds 40 GiB (`DATAVIZ_DEBUG_LIMIT_GIB`) and no build is running; it measures at most once a day.

## Dev loop optimization plan

Agreed plan from 2026-12-24; finished steps are removed. Implement a step only when the user asks. Do one at a time, in order within each language, and delete it from this list once it lands, moving any lasting rule to the section above. Baselines are in `BLOOD_VS_RUST.md`.

Time the same edit before and after at least twice, with the same features and cache state. Record concurrent workloads. Keep a change only when it is clearly faster and the affected tests and replays still pass.

**Rust** (`rust/`). Aim for test results within 10 s of an edit without rebuilding DuckDB in development.

1. **Split crates last.** Use `cargo build --timings` after an edit, and split `dataviz-server` or `service-query` only if compiling, not linking, dominates.

**Blood** (`apps/dataviz_blood/`). No pending step. After a compiler upgrade, profile with `blood --self-profile build`.

## Source comments

- Keep first-party code free of comments and docstrings, including compiler, lint and test directives. Preserve required behavior through explicit code, tool metadata or configuration instead of comment-based instructions; retain existing checks and security policies.
- Retain required attribution in legal-notice files rather than source comments. Preserve comment-like text inside runtime strings, parser fixtures and retained migration artifacts as data.

## Dataset storage and query direction

Decision of record (2026-10-29, over the measured dataset audit):

- Managed datasets and authorized extracts use tenant-scoped, content-addressed immutable Parquet snapshots in S3-compatible object storage; PostgreSQL holds transactional metadata, the canonical IRs, and version-to-snapshot bindings, not per-version physical row copies.
- Query snapshots through resource-bounded DuckDB workers behind the existing typed semantic API. Preserve RLS, approvals, authoring CAS, numerical fidelity, and independent ingestion/scan/time/memory/result budgets; result limits must never truncate aggregate inputs.
- Preserve governed live/pushdown execution and language-neutral storage/API contracts while the first-party backend moves toward Rust.
- Deliver reversible phases in consumption → authoring → platform order. This direction does not authorize cloud spending, production deployment, or claims beyond validated evidence.

## Architecture decisions

- Self-hosted validation runs as a single-node Docker Compose stack (`deploy/g2a`). No action may create spending or paid accounts without explicit user authorization; Kubernetes/Helm wait for an explicit cloud-provider decision.
- End-user identity is self-hosted Logto (OIDC, organizations mapped to `tenant_id`, RBAC). The backend speaks standard OIDC, so changing IdP means changing issuer/audience. Never accept client-chosen roles or unverified tenant or email claims.
- Connectors follow zero trust: secrets in a dedicated store, least privilege, short-lived tokens where possible, rotation, revocation, TLS, audit, tenant/workspace isolation, and a relay for private sources. Agents reach authorized metadata and data, never secrets.
- Refresh creates a new governed draft or snapshot, never an automatic publication. Caches are bound to tenant, RLS identity and immutable version.

## Power BI Desktop Safety

- Use standard **Power BI Desktop** (`Microsoft.MicrosoftPowerBIDesktop`) for visual validation, never Power BI Report Server Desktop (PBIRS).
- Before opening a `.pbip`, inspect `PBIDesktop`/`PowerBI` processes, their windows, and the active artifact. Keep one healthy validation instance, record whether it was reused or closed, and never repeatedly open additional instances per artifact.
- If an instance is blocked, has no window, or has a different artifact that prevents validation, ask the user to close it or close it safely before opening another. Never kill processes blindly or close an instance with unsaved changes.
- Wait for the canvas to load, bring the single window forward, and capture evidence. Close the instance after the full test suite, not between individual tests.
- Never validate PBIR/PBIP with PBIRS or claim fidelity from JSON alone. Require both a standard Power BI Desktop capture and a structural audit.

## Development

- Keep the migrator generic: derive visuals, fields, calculations, filters, and layout from TWB/TWBX; never add demo-name-specific exceptions.
- Use Astral's uv, Ruff and ty for the remaining Python scripts and their tests. Run `uv run --locked --no-sync ty check --baseline config/ty-baseline.json` for regressions and omit the baseline for a full diagnostic report. Do not refresh the baseline to accept new errors.
- Verify touched behavior with the smallest meaningful existing check. Add a minimal independent regression only when non-trivial behavior lacks coverage. Reserve full suites for integration checkpoints, broad changes or failures that warrant them; repeat a green check only for a new reason.
- Follow the pinned toolchain and existing scripts/configuration. Use locked `uv` for Python and the package manager declared in `apps/dataviz_web/package.json` for web work. Scope lint, type, build, bundle and dependency checks to the change; retain their existing policies and limits.
- Do not commit, clean, or reset pre-existing changes unless the user explicitly requests it.
- `origin` is the public `Mchicao/dataviz` repository. Publish completed work with a normal `git push`. Never commit `Ejemplos/`, client dashboards or client data. The `pre-push` hook refuses private reports, credentials, unrelated history and the terms listed in the local setting `dataviz.privateterm`; never bypass it. Use conventional commits; work directly on `main` and do not create branches or worktrees unless the user explicitly asks for a branch or worktree, and do not leave long-lived uncommitted trees.
- In a shared checkout, recheck the staged diff and outgoing commits immediately before publishing. Commit only the owned changes and verify the remote commit after publishing.
- Human-facing UX changes require a visual inspection of the running app.
- **Never wait for GitHub CI during development; it is slow.** Verify with the smallest relevant local checks, push, and continue or finish. Do not poll, watch or sleep on a run, and do not hold a reply or the next task for it. Say that CI was not checked. Look at CI only when the user asks, before a release or deployment, or when a failure is already known; fix a reported failure in a later commit. A push to `main` starts no workflow: the Rust jobs for Linux and Windows run weekly if their files changed, and the web and Python jobs run weekly. Pull requests run the Linux Rust, web and Python jobs, and `gh workflow run` starts any of them by hand. Start one by hand only before a release or deployment, or when the user asks.
- Never run in-place mutation testing in this shared checkout.
- MCP server `instructions` are model-facing and written in English; human-facing UI strings may be Spanish.
- The `/migration` showcase loads `public/migration-showcase.json` generated by `dataviz-tools build-showcase` from real importer, compiler and query results. Never replace it with an illustrative fixture without explicit disclosure.
- Agents may create visuals directly only under an explicit fail-closed authorization grant with audit trail and rollback; pending proposals are the default.

## Repository Hygiene

- Keep the root limited to canonical configuration files (`pyproject.toml`, `uv.lock`, `.gitignore`, `AGENTS.md`, `CLAUDE.md`, `README.md`, `ROADMAP.md`, `BLOOD_VS_RUST.md`) and existing functional directories (`apps/`, `rust/`, `Docs/`, `Demos/`, `Ejemplos/`, `deploy/`, `scripts/`, `tests/`, `config/`, `logs/`, `output/`). Do not create loose files, launchers, or directories there; place new scripts under `scripts/`.
- The only documentation files are `README.md`, `AGENTS.md`, `CLAUDE.md`, `ROADMAP.md`, `BLOOD_VS_RUST.md` (Rust and Blood backend comparison: read it before optimizing or porting between them, and update it after re-measuring) and `Docs/architecture/PRODUCT_VISION_AND_MVP_CONTRACT.md`. Do not add guides, plans, handoffs, reports or READMEs; knowledge an agent needs lives in code, types, tests and configuration, and results go in the reply or `output/validation/`.
- Store all tool caches under `.cache/`. Pytest and Ruff already use it through `pyproject.toml`; per-worker/swarm uv caches belong in `.cache/uv-sprints/<id>`, never root-level `.uv-cache*` paths.
- Store runtime logs in `logs/app/` or `logs/tests/`; move or delete root-level `*.log` files. Put disposable run and test artifacts in `.cache/test_runs/`.
- Store only persistent, citable evidence in `output/validation/`, including its hash, source artifact, and timestamp. Before finishing, remove or relocate any temporary files, screenshots, or logs left in the repository root.

## Fidelity And Evidence

- Keep structural, numerical, runtime, visual, and operational verdicts separate. Passing one dimension does not promote the others.
- An openable PBIP, DAX trace, HTTP 200, or shell screenshot does not independently prove visual fidelity. State the exact validated scope and classify gaps as `partial`, `blocked`, or `requires_manual_review`.
- Validate the entire declared corpus. Success with Sample Superstore does not imply that other demos work.
- Keep reproducible evidence in `output/validation/` and reference its hash, source artifact, timestamp, and observed state when applicable.

## Learned PBIR Contracts

- Derive physical field/measure identity from the source format's executable query expression. Preserve supplied `nativeQueryRef` and `queryRef`; titles and captions are presentation, not replacements for executable identity.
- Configure visual titles in `visual.visualContainerObjects.title` with `show` and `text`; Power BI Desktop silently ignores titles in `visual.objects.title`.
- Exclude `__tableau_internal_object_id__*` technical fields from SemanticModel because they can generate TMDL `variant` columns that Power BI Desktop rejects.
- In DAX traces, prioritize quantitative roles (`value`, `y_axis`, `x_axis`, `size`, `label`) over `color` or `series`.
- Azure Maps is the current map visual but may require signing in to Power BI Desktop. Do not change credentials or substitute a legacy map to conceal that blocker.

## Frontend Design

- Delete any label, pill, badge, chip or subtitle whose removal loses no information the user needs to act. Selection is shown by border and resize handles, never by text badges.
- Design each surface for its job: the viewer prioritizes data, legibility and predictable filters with minimal chrome; authoring prioritizes efficient controls, immediate feedback, undo and canvas space; landings carry marketing. Authoring controls stay out of the viewer unless the user enters edit mode.
- The canvas renders at natural size and scales with a uniform CSS transform (zoom 30–200%, HUD at bottom-right, Ctrl/Cmd + wheel). Charts auto-fit typography, padding and ticks to their measured size.
- Filters, Visualizations and Data are independent collapsible panes; assistant panels are minimizable without losing state.
- Avoid the patterns in the [Impeccable AI slop catalog](https://impeccable.style/slop): decorative grids, accent side borders, gratuitous glass or glow, nested card grids, gradient text, oversized hero metrics, decorative motion and generic copy.
- Copy is concise, literal and outcome-oriented. Every number, latency, savings, parity or capability claim comes from current reproducible evidence. Do not use architecture terms (MCP, DuckDB, DAX, LOD) as marketing decoration or drop model versions as proof of quality.
- Use official third-party logos from `apps/dataviz_landings/assets/` and never invent brand marks. Verify desktop and mobile layout with no overlap or clipping; persist UTF-8 and declare `<meta charset="UTF-8">`.
- Effect lives at asynchronous and validation boundaries (`src/runtime/http.ts`, `client.ts`, `query.ts`), never in presentational React code; `src/app.tsx` stays a React adapter. Query POSTs are never retried implicitly. The canonical IR is defined in Rust, not in Effect Schema.
