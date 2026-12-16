# Stage 8. Ship release 1

> **History.** This plan was written before the code, and it is not kept up to date. Its route paths, limits, settings and rules can differ from the code. [The design documents](../design) and [the decisions](../decisions.md) describe the indexer as it is. Steps 56 to 60 are done, and so are the files of step 61. Only its `v0.1.0` tag is left. A "Done already" note under a step says what has landed.

This stage packages the indexer so that someone else can run it: the Docker image, the full compose stack, every CI job, the alerts and the runbook, the README, and the `v0.1.0` tag. It closes roadmap M5, a clean machine that reaches `/readyz` 200 from `docker compose up`. Before you start, stage 6 must be done, and roadmap M4, the `/v1` API, must be closed. [D38](../decisions.md#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal) drops the shadow run of stage 7, so it no longer gates this stage.

## Step 56. `build(docker): build a small image with cargo-chef`

- **Done already.** The `Dockerfile` has the three stages, with both base images pinned by digest. `.dockerignore` lists what the build context holds, so `.env` and `target/` stay out. The build argument `BT_GIT_COMMIT` gives the binary its commit ([D92](../decisions.md#d92-build-the-image-from-a-listed-context-and-give-it-the-commit-as-an-argument)).
- **Goal.** One image with one entry point, `bt-indexer`, where a code change rebuilds only our crates ([build a small image](../design/09-quality.md#build-a-small-image)).
- **Files.** `Dockerfile`, `.dockerignore`.
- **Brief for the agent.** Three stages. `cargo-chef` computes the recipe, the builder compiles the dependencies from it and then the workspace with `SQLX_OFFLINE=true`, and the runtime stage copies the binary into `gcr.io/distroless/cc-debian12` as a non-root user. The subcommand picks the role.
- **Who writes what.** The agent writes it. Review checks:
  - `.dockerignore` keeps `target/`, `.cache/`, and `fixtures/` out of the build context, except `fixtures/specs.csv` (`!fixtures/specs.csv`), because `bt-chain` embeds it with `include_str!` and does not compile without it.
  - The builder stage copies `fixtures/specs.csv` before the workspace build.
  - The runtime stage has no shell and no compiler.
  - A change to one `.rs` file rebuilds from the workspace layer, not from the dependency layer.
- **Concepts.** None new.
- **Check.** `docker build -t bt-indexer . && docker run --rm bt-indexer --help` prints the subcommands, `migrate`, `ingest`, `serve`, and `status` among them.

## Step 57. `feat(deploy): run the full stack with docker compose`

- **Done already.** `deploy/compose.yaml` has `migrate`, `ingest`, `api` and `postgres-exporter`, and Prometheus scrapes the three by their service names ([D93](../decisions.md#d93-run-the-indexer-in-compose-and-scrape-it-there)). The roles come from `deploy/roles.sql` and `deploy/initdb/roles.sh`, which the two-role work added before this step, so no `deploy/db/init/` exists. `api` takes the reader's URL in `BT_DATABASE__READ_URL`.
- **Goal.** `deploy/compose.yaml` grows from the database of step 9 to every service of [Docker Compose](../design/09-quality.md#run-everything-with-docker-compose).
- **Files.** `deploy/compose.yaml`, `deploy/db/init/`, `deploy/prometheus/prometheus.yml`.
- **Brief for the agent.** Add `migrate`, `ingest`, `api`, and `postgres-exporter` next to the `prometheus` and `grafana` services of step 41, with the db image pinned as `timescale/timescaledb:2.31.0-pg17@sha256:b56a3f51991df1f79d0c1a0841cad5c5fa8058fdd6a3ee6886394a6d4c174538` ([D16](../decisions.md#d16-set-the-stores-rules-for-migrations-writes-and-tests)). `ingest` and `api` start only after `migrate` has finished. The API connects as a role with `SELECT` rights only ([the API reads and never writes](../design/05-api.md#the-api-reads-and-never-writes)). Each service reads the one key `database.url` ([D30](../decisions.md#d30-read-the-node-urls-the-database-url-and-the-api-address-from-config)): `migrate` and `ingest` get the writer role's URL in `BT_DATABASE__URL`, and `api` gets the read-only role's URL in the same variable. `api` listens on `api.listen_addr`, `0.0.0.0:8080`. A script in `deploy/db/init/` creates that role before any migration runs, with `GRANT CONNECT`, `GRANT USAGE ON SCHEMA public`, and `ALTER DEFAULT PRIVILEGES FOR ROLE <migrate role> IN SCHEMA public GRANT SELECT ON TABLES TO <api role>`. The default covers only tables that the named role creates, so it must name the role that runs `migrate`. Prometheus scrapes `ingest:9100` as job `bt-ingest` and `api:9101` as job `bt-api`.
- **Who writes what.** The agent writes it. You review the ports and the start order. Review checks:
  - `migrate` uses `service_completed_successfully`.
  - The default privileges name the migrate role, so the API role also reads tables and chunks that later migrations create.
  - The node is not a service, and `BT_CHAIN__URLS` comes from the environment.
  - No secret sits in the file.
- **Concepts.** None new.
- **Check.** `docker compose -f deploy/compose.yaml up -d && docker compose -f deploy/compose.yaml exec ingest bt-indexer status` lists five jobs. A `SELECT` as the API role on a table that a migration created works. An `INSERT` as the API role fails with SQLSTATE 42501, `permission denied for table <name>`.

## Step 58. `ci: add sqlx, deny, machete, docs, coverage, OpenAPI, and image jobs`

- **Done already.** CI runs with `--locked`, read-only permissions, actions pinned by commit, a concurrency group, and a time limit per job. It runs `cargo sqlx prepare --workspace --check`, `cargo doc` with `RUSTDOCFLAGS="-D warnings"`, the Redocly lint, and `cargo bench --workspace --profile perf --no-run` (finding H2), and `cargo deny check` with `deny.toml` (finding H5). The tests run with `cargo test` against one shared database server, so no nextest group is needed (finding H1). The `coverage` job runs `cargo llvm-cov` on the same tests and reports without a threshold. The `deny` job also runs `cargo machete`. The `image` job runs `scripts/smoke.sh`, which builds the image and starts `db`, `migrate` and `api` from the compose file.
- **Goal.** Every job of [CI](../design/09-quality.md#ci-checks-every-pull-request) runs on each push and each pull request.
- **Files.** `.github/workflows/ci.yml`, `deny.toml`.
- **Brief for the agent.** Add `cargo sqlx prepare --workspace --check`, `cargo deny check`, `cargo machete`, the OpenAPI diff, `cargo doc --workspace --no-deps` with `RUSTDOCFLAGS="-D warnings"`, `cargo llvm-cov nextest`, `cargo bench --workspace --no-run`, which keeps the benchmarks compiling without comparing results ([Benchmark the hot paths](../design/09-quality.md#benchmark-the-hot-paths)), and the image build. Switch the test job to `cargo nextest run --workspace` with Docker, and put the database tests in a nextest test group with `max-threads = 1`. `cargo nextest` runs each test in its own process, and step 9 gives each test binary one database container with a fixed name that a start removes if it is left over, so without the group one test can remove a container another is using.
- **Who writes what.** The agent writes it and fixes what each new job reports. You review the permissions and secrets. Review checks:
  - Coverage reports without a threshold.
  - Each fix the new jobs force is its own commit.
- **Concepts.** None new.
- **Check.** `git push origin master && gh run watch` shows every job passing on the push to `master`. `gh run list --branch master --limit 1` shows the same run.

## Step 59. `feat(deploy): add a runbook section per alert`

- **Done already.** `deploy/prometheus/alerts.yaml` holds the eight release 1 rules, with one `promtool test rules` case each in `alerts.test.yaml`, which CI runs. `prometheus.yml` loads them. The Indexer dashboard has the Runner, API, Node, and Database rows. Every metric of the design's tables is exported, and a test keeps the code, the design, the dashboard, and the rules in step (finding F1). The runbook is the section "Respond to an alert" of `docs/operations.md`, not a new `docs/runbook.md`, with one `###` section per alert for the nine rules. Each rule has a `runbook_url` annotation that links to its section, and `scripts/check-runbook.sh`, which the `deploy` job of CI runs, fails when one is missing. Each Progress panel has an `Alert` value that turns red while `IndexerStalled` or `IndexerLagging` fires for its job. The Database row shows the hypertable size and the compression ratio, from the custom queries of `deploy/postgres-exporter/queries.yaml`. No Alertmanager is added, because a receiver needs an address that only the operator has. The dashboard has not been viewed in Grafana yet.
- **Goal.** A runbook section for each alert, alert routing, and the dashboard work left.
- **Files.** `docs/runbook.md`, `scripts/check-runbook.sh`, `deploy/grafana/dashboards/indexer.json`.
- **Brief for the agent.** `check-runbook.sh` fails when an alert of `alerts.yaml` has no heading in the runbook. Make each Progress panel turn red when its job's `IndexerStalled` or `IndexerLagging` fires. Add the hypertable size and the compression ratio, from a custom `postgres_exporter` query on `hypertable_detailed_size`, which needs `postgres_exporter` in compose.
- **Who writes what.** The agent writes the script and the panels. You write the runbook text, because an on-call engineer will ask about it. Review checks:
  - Every Progress panel turns red on its job's `IndexerStalled` or `IndexerLagging`.
  - Panels label by route template and worker only.
- **Concepts.** None new.
- **Check.** `scripts/check-runbook.sh` exits 0. The dashboard, viewed in Grafana, shows every row with data.

## Step 60. `docs(readme): open with docker compose up and the measured numbers`

- **Done already.** The README opens with the two compose commands, the `status` output, a dashboard screenshot from `docs/images/dashboard.png`, the architecture diagram of the overview, the measured first start, and the known limits, release 2's missing events and positions among them. `scripts/load.sh` ran again on 2026-12-15, with the response cache on and off. The check ran on a fresh clone with its own compose project, with `prices`, `epochs` and `baskets` 6 hours back: `/readyz` answered 200 after 50 min 38 s.
- **Goal.** Close M5 with the README of [the roadmap](../design/10-roadmap.md#m5-ship-release-1): the two commands, the `status` output, a dashboard screenshot, the architecture diagram, the measured numbers from steps 42 and 52, and the known limits.
- **Files.** `README.md`, `docs/images/`.
- **Shape.** No code. The README opens with `docker compose -f deploy/compose.yaml up -d` and `docker compose -f deploy/compose.yaml exec ingest bt-indexer status --watch`, as [Run everything with Docker Compose](../design/09-quality.md#run-everything-with-docker-compose) asks.
- **Who writes what.** You write it. The agent follows it on a clean machine and reports every step that did not work. Review checks:
  - Every number names its machine.
  - The known limits include release 2's missing events and positions.
  - No command depends on a file outside the repository.
- **Concepts.** None new.
- **Check (M5).** On a clean machine, `docker compose up` with a node URL starts every job, `bt-indexer status` shows their progress, and `curl -si localhost:8080/readyz | head -1` prints `HTTP/1.1 200 OK` once every job has caught up with the head.

## Step 61. `chore(release): tag v0.1.0 with a generated changelog`

- **Done already.** `cliff.toml` groups the Conventional Commits by type and scope, and leaves out the merge commits. `CHANGELOG.md` is generated with `git cliff --tag v0.1.0 -o CHANGELOG.md`. `.github/workflows/release.yml` runs on a `v*` tag. It refuses a tag that differs from the version in `Cargo.toml`, pushes the image to `ghcr.io/urbanwill/rust-bittensor-indexer:<version>`, and publishes a release whose notes name the highest spec in `fixtures/metadata/`. The `v0.1.0` tag is not pushed, so the workflow has not run. The review check on unscoped entries does not hold for this history: besides `ci:`, `docs:` and `build:`, older commits have unscoped `refactor:`, `chore:`, `test:`, `style:` and one `feat:` subject, and the changelog keeps them under their type.
- **Goal.** A `v0.1.0` tag that builds and pushes the image and publishes a GitHub release ([release](../design/09-quality.md#release)).
- **Files.** `cliff.toml`, `CHANGELOG.md`, `.github/workflows/release.yml`.
- **Brief for the agent.** Configure `git-cliff` to group Conventional Commits by type and scope. The release workflow runs on `v*` tags, builds the image, pushes it to GitHub Container Registry, and publishes a release whose notes name the highest runtime spec with decoder fixtures.
- **Who writes what.** The agent writes the config and the workflow. You read `CHANGELOG.md`, which tests every commit subject in this plan, and push the tag. Review checks:
  - No stray entry in the changelog, and the only unscoped entries are the plan's `ci:`, `docs:`, and `build:` subjects.
  - The release names the highest fixture spec from `fixtures/metadata/`.
- **Concepts.** None new.
- **Check.** `git cliff --latest` lists the release's commits grouped by type, and `gh release view v0.1.0` shows the release with its image.

## Stop here

- **Demo.** A clean machine goes from `git clone` to `/readyz` 200 with `docker compose up`, and Grafana shows the Progress row and the API dashboard.
- **Explain without notes.**
  - Follow one block from the finalized head to a value in an API response. Name each crate it passes through.
  - What does the process do on a decode error, a node outage, a database outage, and an API overload?
  - Why is `migrate` a separate service that runs once, and why does the API connect with a read-only role?
  - Which alerts page and which open a ticket, and why does `IndexerStalled` survive a crash loop?
- **Roadmap.** Closes M5, and with it release 1.
