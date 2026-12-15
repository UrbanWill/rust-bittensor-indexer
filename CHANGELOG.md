# Changelog

Every change, grouped by type and then by scope. `git-cliff` writes this file from the commit subjects, with `cliff.toml`. Do not edit it by hand.

## 0.1.0 - 2026-12-15

### Features

- stubbed out reat trough block source

#### api

- serve GET /status from the checkpoint tables
- answer every failure as problem+json behind the middleware stack
- serve GET /v1/subnet-identities and check it with tao-data-api's schema
- serve both stake routes with APYs
- serve GET /validators/{hotkey}/subnets
- serve GET /pools
- serve GET /validators
- report readiness per job window on /readyz
- generate the OpenAPI document from the handlers
- tag each answer with the commits behind it, and keep its encoded bodies
- **Breaking.** serve the data routes under /v1, with one row per subnet
- **Breaking.** put every list in one envelope that says which blocks it is from
- **Breaking.** end every amount's name in its unit, and give a stake its value
- page the lists, return one item, and store the rank
- **Breaking.** name each kind of error by one fixed type URI

#### chain

- read the executing and state specs of a block
- fetch a block's metadata and report what it declares
- Fill chain constructors and read Timestamp.Now
- read blocks, storage, and runtime APIs through SubxtSource
- reat one storage value through a Blocksource
- classify node errors and time-bound every call
- read prices from storage for the pre-290 era
- read prices from the runtime API from spec 290
- prove the parent-metadata rule at a StakeAdded upgrade
- read epoch dividends before and after spec 261
- read baskets in both summary shapes
- read subnet identities and decode text like the squid
- read validator snapshot inputs with paged storage
- cap the RPC rate, share permits, and retry with backoff

#### cli

- list every runtime upgrade by bisection
- record a block's state as a fixture
- report a storage default that changes in metadata diff
- diff /pools against the squid at an aligned block
- diff the validator and identity routes against the squid
- diff the per-subnet and per-hotkey routes against the squid
- print the version and the commit, and exit with a code per kind of failure

#### config

- load configuration from defaults, files, and environment

#### deploy

- add the Grafana progress dashboard
- export the documented metrics, and ship tested alert rules
- run the full stack with docker compose
- add a runbook section per alert

#### domain

- parse block numbers and specs into newtypes at the CLI
- compute lag, percent done, and ETA in one function
- compute global weighted stake with checked u128 math
- compute epoch APY and root APR
- format pool numbers the way the squid does

#### indexer

- show the head and its age above the status table

#### ingest

- follow the finalized head and show it in status
- index prices live with rows and checkpoint in one transaction
- persist runtime versions and refill the cache on start
- add the writer's message and the read stage's errors
- read blocks concurrently in order and hand rows to one writer
- commit batches by block count or wait time
- stop every task on one token and exit with the right code
- start jobs at their history window
- switch each job between backfill and live settings
- index the validator snapshot
- index epoch dividends over a 31-day window
- index basket snapshots from spec 441
- index subnet identities as a latest-only set
- verify retention policies and add an hourly gap check
- set where each job starts, and stop when the setting changes
- warn when a runtime learned while running changes an item the jobs read

#### scripts

- record compat diff runs with shadow-run.sh

#### serve

- stop at the shutdown deadline, stop at once on a second signal, and make the timeouts settings

#### store

- apply the pipeline migrations with bt-indexer migrate
- add the subnet_price table and its batch insert
- record every epoch a subnet runs in subnet_epoch
- name each session, and turn TimescaleDB telemetry off
- let a reader run on a later additive migration, and stop a migration that waits for a lock
- connect as a writer that owns the database and a reader that only connects

#### telemetry

- log every commit and export progress metrics
- count the blocks a job commits, export the head's chain time and the build

### Fixes

#### api

- log why a request failed
- read the ops routes through a pool of their own
- log a 503 at error level, as a 500
- fail the openapi command when the document does not serialize
- keep the API's statements off parallel workers
- bound every read of a netuid by its registration
- annualize a yield over the span the indexer covers
- answer null when a pool has no day-old row
- drop history from /readyz, and report it per job in /status
- let in no more requests than the pool serves
- **Breaking.** refuse input a route cannot read, and answer 404 under an unknown parent
- close a connection whose request head is late, and cap open connections
- let one /status request run at a time so /readyz keeps a connection
- hash the build commit into every ETag
- answer If-None-Match: * only for an answer that exists
- take only decimal digits for limit and min_stake_rao
- keep a client x-request-id only when it is short and plain
- leave no cache slot behind a read that failed
- take only lower-case hex digits in a cursor
- drop the cache slot of a request dropped mid-read

#### chain

- name the event stream when it fails to decode
- write fixture files through a temporary file
- name a fixture's temporary file after the process
- refuse a node URL that sends the key in the clear
- learn a spec again when the spec table lacks it
- retry a transient node error and name a pruned state
- read a block only at a hash the node has finalized
- end a paged storage read only on a page with no key
- fail a storage answer whose keys are not the keys asked for
- tell an item the metadata does not declare from an empty set
- take a permit and a rate token for each node request
- ask for the head again after a lost connection
- lock each spec's metadata fetch on its own

#### cli

- cover both ends of the APY window in compat diff
- read our pools after the squid has answered
- report a failed request by its kind, without the error's text
- send a failed request once more before it counts
- count an empty /validators of ours as no sample

#### config

- refuse a secret held in a config file
- reject more than one URL in chain.urls
- refuse an unknown key and a count or a time outside its range
- ignore the variables that scripts/test-db.sh leaves in the shell

#### deploy

- keep the database in a named volume
- read every compose password from the environment
- give the database shared memory, and make the stack restart and its ports configurable
- pass the role passwords to roles.sql in the environment
- lay out each Progress panel as rows, and count a job at the head as done
- set the shutdown timeout beside compose's grace period

#### indexer

- stop on a signal that arrives during the start
- refuse a prices history the retention does not cover

#### ingest

- stop cleanly when a cancel ends a node call's retry wait
- read at most two basket snapshots at once
- allow one ingest process per database
- bound a retry by time and poll the head again after a failure
- learn a runtime upgrade from the head, and keep the spec table in the database
- name the call and the task in the error that stops the process
- log each step of the start and start the head tracker first
- commit the blocks in the writer's channel on a shutdown
- stop a writer that skips a block and bound the gap check
- skip a job that was down longer than its window to the window
- drop old chunks by the chain time of each job's commits
- wait for the first head before job setup, and check metadata against its spec
- export a job's lag from its start

#### scripts

- let load.sh seed and drop only a bt_load database
- build the binary before a record, and print its commit
- keep the run in progress when a signal stops the record
- give the role passwords to the roles.sh call alone
- seed the load test for the current schema
- say why the smoke test fails on a wrong commit
- build the smoke test's image under a tag of its own

#### serve

- **Breaking.** bind to loopback by default, and allow only GET and HEAD in CORS

#### store

- remove a test database's volume with its container
- name the prices benchmark apart from the prices test
- keep the stored chain head when a node reports an older one
- hold the validator snapshot invariants in the schema
- give a committed checkpoint row without a start time the time of its next commit
- look again from the new start when a skip moved it past the last gap check
- give the writer's later tables to the reader, and migrate only as the table owner
- serve no gross yield whose sum used another take than the validator's
- empty a checkpoint row fully when checkpoint set moves it before its start
- give the caller's transaction back its plan cache mode

#### telemetry

- keep the node URL out of the logs at any RUST_LOG
- log one line per fact at the level an operator acts on

### Performance

#### api

- load test the compat routes and shed overload
- sum the epoch APY terms in SQL
- compute the root APR window in SQL
- store the sums behind each epoch APY and read them in one statement
- read what a subnet's stakes share once, the tip rows by their time, and the root APR in the index

#### bench

- add criterion benchmarks for the hot paths

#### chain

- poll the head with one request and read a block's netuids once
- overlap the pages of a map and read the validator maps at once
- decode a runtime when a read needs it and keep at most four

#### cli

- read a failed reply without a copy of the other side's rows

#### store

- write only the validator rows that changed
- compress epoch_dividend and drop the two unused time indexes

### Refactoring

- say in types and names what comments used to say
- say in names and types what comments used to say
- say in names what comments used to say
- delete the squid comparison code
- make an item public only where another crate uses it
- deny every as cast and round to f64 in one place

#### api

- keep the test seam out of the public surface
- share the test helpers between the test binaries
- give a root stake no epoch window in epoch_window
- let ResponseCache::body run the whole cache protocol
- name repeated lookups and drop guards that cannot fire in api and indexer
- let ApiConfig build both pools of serve

#### chain

- build decode errors in one place and split the price read
- decode each reserve under the item that built its key
- build unclassified errors in one place
- answer subxt's spec hook from the version table
- decode a paged map in one place
- split source.rs and the node tests by part
- name each JSON-RPC method once and label a call by its operation
- let retry_with_backoff say when a cancel ended it
- pass the request gate to each BlockSource method
- drop redundant parameters and dead helpers in chain and domain
- build a block's specs and the test blocks in one place

#### cli

- drop the comments in compat diff that restate the code
- name the block of a route `block` in the JSON line
- name each route in one place
- rename the row pipeline to compare_exchanges

#### deploy

- give ingest and api one lifecycle block in compose

#### domain

- derive a job's mode and name each job with JobName
- define each rule from the chain and rename what named the squid
- give rao, raw alpha, and the take their own types
- move the SQL sums of the yield tests into bt-test-support
- find a job's checkpoint row in one function
- put the schedule, mode and window search code where its concept lives
- convert a BlockState into a Head in one place
- give Timestamp the time since another and its Unix seconds

#### indexer

- split config.rs into a config module
- split main.rs by command
- decide the checkpoint set preview on --yes itself
- move the table text helpers out of the status subcommand
- put the development commands under dev

#### ingest

- pass the head to index_block
- hold the head sender for the length of a range run
- publish the head as a BlockRef
- pass a job's run settings to spawn_job as one JobSettings
- move the runtime metadata pipeline out of head.rs
- carry a job's retention policy as a named Retention

#### scripts

- name the two steps that record a failed run

#### store

- build every overflow error in one place
- store no placeholder for a checkpoint that has committed nothing
- name the validator figures for what they count
- return named types where reads returned tuples and strings
- declare each column name once and build JobStart and Registered in one place
- remove one-caller helpers and repeated work in store, ingest and test support
- name the start_setting column like the others
- move the migration runner into its own module

### Documentation

- add indexer design docs and architecture decisions
- list every shape change since spec 233
- record the load test after the sums moved to SQL
- add the improvements audit
- drop compatibility with the squid as a goal
- license the repository under MIT OR Apache-2.0 and add a security policy
- correct the statements that the code contradicts, and mark the plan as history
- cite no repository that a reader of this one cannot open
- drop the last two tao-data-api file names from stage 6 of the plan
- record the final review and what it left
- record the review of the pull request
- list the dashboard copies and the line-by-line YAML reads as open work

#### decisions

- record how historic decoding works
- keep the fact tables partitioned by ts

#### design

- drop the sentence that said a job at its first block shows 0% done

#### operations

- write the how-to guide for running the indexer
- describe the upgrade from a stack that had no roles
- move ingest and serve from the host into the stack

#### readme

- record measured backfill time per job
- say what the tests need
- open with docker compose up and the measured numbers
- build the compose image with its commit
- set job starts in .env when compose runs ingest

### Tests

- share one test database per run and stop leaking containers
- share one execute helper from bt-test-support

#### api

- assert an earner's APY beside the rows the checkpoint cuts
- check every answer of every route against a complete OpenAPI document
- benchmark the expensive data routes on rows shaped like the largest subnet
- open a short-timeout pool's connections before the test measures it
- share the invalid-parameter body and drop a data wrapper
- split the stake route tests into one file per subject

#### chain

- decode the spec 233 fixture offline
- decode prices offline in every era
- assert in the tests, not in their helpers
- fail when a fixture records a read READS does not list
- pin what own_metadata_rejects_upgrade_block rejects
- drive the node client against a JSON-RPC server
- clear the asked blocks by name in the window tests

#### cli

- check the compared keys against the tao-data-api schemas

#### fixtures

- add the subnet identities snapshot and the schema test's lockfile

#### indexer

- cover the order of the start and name the step that fails
- move each start_test group beside the module it tests
- pass the coverage file path to the binary under test
- name the exporter's metric prefix as a prefix

#### ingest

- index the same blocks twice and get identical tables
- prove a stalled writer does not starve another job
- share the edited fixture folder between job tests
- wait on what the code does instead of a quiet period
- keep two retry tests true on a busy machine

#### store

- name each test container after its package and test binary
- cover the pools reads at a block
- allow unwrap in the helpers of the pools tests
- slice every expected migration list from one golden list
- split the migration tests by subject

#### telemetry

- scrape the exporter and find buckets for the node and HTTP latencies

### Build

- create the workspace and print a block's runtime specs
- add a release profile for a long-running service and a dependency policy
- read the database image from deploy/compose.yaml alone

#### api

- vendor the Swagger UI archive

#### docker

- build a small image with cargo-chef

### CI

- check format, lints, and tests on every push
- move the cache action to v5 for Node 24
- lock the build, pin the actions, and add the docs, sqlx, and bench checks
- add sqlx, deny, machete, docs, coverage, OpenAPI, and image jobs
- check that the Dockerfile builds with the pinned toolchain
- check that Cargo.toml's rust-version is the pinned toolchain too

#### release

- refuse a tag whose version has no section in CHANGELOG.md

### Style

- drop comments that restate the code

### Chores

- git init
- added plan and updated design
- setup .env, example and load them with direnv
- remove comments that restate the code
- remove comments that restate the code or the tool

#### release

- tag v0.1.0 with a generated changelog
