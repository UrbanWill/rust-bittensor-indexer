# Design documentation

These documents describe the Bittensor indexer before its product code is written. The probes they rest on are described under [Evidence](#evidence). Release 1 serves the current state of subnets, validators, and their yields, and release 2 adds events, positions, and analytics built on them. The documents record what the indexer stores, how it reads the chain, what it serves, and why each design choice was made. Read them in order the first time. The [implementation plan](plan/README.md) turns them into the steps that build release 1.

| Document | What it answers |
|---|---|
| [Overview](design/01-overview.md) | What we build in releases 1 and 2, what we leave out, the tech stack, and the workspace layout |
| [Chain data](design/02-chain-data.md) | Which storage, runtime APIs, and events we read, and how we decode them across runtime versions |
| [Ingestion](design/03-ingestion.md) | How every job runs on one runner, in backfill and live mode, and where to see its progress |
| [Storage](design/04-storage.md) | Which database holds which data, and the table schemas |
| [API](design/05-api.md) | The planned `/v1` API, the five routes served today field by field, `GET /status`, readiness, and the middleware |
| [Error handling](design/06-error-handling.md) | The error types in each crate, and which errors retry, skip, or stop the process |
| [Observability](design/07-observability.md) | Traces, metrics, dashboards, alerts, and health checks |
| [Analytics](design/08-analytics.md) | The definition and formula of every derived number we serve |
| [Quality](design/09-quality.md) | Tests, CI, configuration, and deployment |
| [Roadmap](design/10-roadmap.md) | Milestones and the check that closes each one |
| [Decisions](decisions.md) | One entry per architecture decision, with the alternatives we rejected |

## Evidence

Each claim about the chain, the node, the database, or a library rests on a probe, a small program that runs one command and prints what happened. The probes and their results live in a separate repository, `rust-bittensor-indexer-rnd`, so that this one holds only the docs and what ships.

Every path in these docs that starts with `spikes/` is a path in that repository. A citation such as (`spikes/crates/chain-specs`, `P30`) names the probe crate and the row of its ledger. `spikes/README.md` there merges every row into one evidence ledger, with the command behind each row, what it printed, and the date.

## Sources

The subtensor node at `../subtensor`, at commit `d967d1358` (spec version 490), defines every storage item, runtime API, and event we read. Paths in these docs that start with `pallets/`, `primitives/`, `common/`, or `runtime/` point into that repository.

The first design also took the meaning of each served value from two other repositories. tao-data-api is the client the indexer was built for, and the reference squid is the TypeScript indexer it was to replace. [D38](decisions.md#d38-drop-compatibility-with-the-squid-and-tao-data-api-as-a-goal) drops compatibility with both. Citations into them remain, as history, only in the decisions log, in the plan stages written under that goal, and in the [improvements](improvements.md) audit.
