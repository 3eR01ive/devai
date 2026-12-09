<div align="center">

<img src="assets/logo.svg" alt="devai" width="128" />

## devai

**Local-first multi-agent development platform with a declarative workflow kernel.**

[![CI](https://github.com/3eR01ive/devai/actions/workflows/ci.yml/badge.svg)](https://github.com/3eR01ive/devai/actions/workflows/ci.yml) [![release](https://img.shields.io/github/v/release/3eR01ive/devai?label=release)](https://github.com/3eR01ive/devai/releases) ![platform](https://img.shields.io/badge/platform-linux%20x86__64-lightgrey)

Tasks move through an explicit state machine; roles (analyst, reviewer, implementer,
auditor) are executed by your local coding agents; code quality is judged by a
declarative evaluation profile with machine gates — not by vibes.

[Why](#why) · [The loop](#the-loop) · [Install](#install) · [Quick start](#quick-start) · [Quality gate](#what-the-verdict-is-made-of) · [Architecture](#architecture-one-server-thin-clients) · [Window & phone](#the-desktop-window-devai-ui) · [Crates](#repository-layout)

</div>

## Why

A coding agent without a process produces commits, not a history you can audit.
devai keeps every step — requirements, reviews, decisions, patches, quality reports,
the provenance of the exact profile and revision that judged the code — in an
append-only store. You get `git log` for the *process*, plus a hard QA gate before
anything merges.

| Doctrine | What it means in practice |
|---|---|
| **Sovereign task queue** | A task is owned by the platform from birth and can only move along declared edges; a human signs where the decision is substance, not ceremony. |
| **Declarative evaluation** | The QA profile (gates, checks, anchors, floors, weights, verdict) is a YAML file. The platform runs gates and mechanical probes; the auditor model only scores rubric checks, and must attach evidence. |
| **One server, thin clients** | `devai demon` owns the home, the store and the single write path. The window, the phone page and the console only name operations over the API and draw the answer — no client holds a permission list. |
| **Append-only SQLite** | Events are never rewritten, artifacts are content-addressed, rework is a versioned lineage, not an overwrite. |
| **Local-first** | No network calls in product code; coding agents are integrated as local subprocess adapters. |

## The loop

```text
  DRAFT --> STATEMENT --> ANALYSIS --> REVIEW --> APPROVAL
                                                         |
             ACCEPTED <-- QA <-- IMPLEMENTATION <--------+
```

| Stage | Runs | Leaves behind |
|---|---|---|
| `DRAFT` | you | the task as stated — what and why, no design |
| `STATEMENT` | `statement-reviewer` | `STATEMENT_REVIEW` — is the framing answerable? The role checks the statement, it does not design the solution |
| `ANALYSIS` | `requirements-analyst` | `REQUIREMENTS_SPEC` — requirements, decisions and open questions |
| `REVIEW` | `requirements-reviewer` | `REVIEW_REPORT` — verdict plus numbered findings, each with an address |
| `APPROVAL` | **you** | the signature on the spec — no code exists yet |
| `IMPLEMENTATION` | `implementation-agent` | `IMPLEMENTATION_REPORT` + commits in an isolated git worktree |
| `QA` | `quality-auditor` | `QUALITY_REPORT` — rubric scores with evidence; the **platform** computes the verdict |
| `ACCEPTED` | **you** | your signature on the verdict |
| `REWORK` | `implementation-agent` | returned work; the QA findings are delivered verbatim into the next prompt |

Rounds and parking are declared, not improvised:

```text
  REVIEW    -- review_rejected --> ANALYSIS      a round: findings go back into the framing
  APPROVAL  -- human_rejected  --> ANALYSIS
  QA        -- human_returned  --> REWORK -- implementation_reported --> QA
  anywhere  -- held --> WAITING_FOR_INPUT | PAUSED | BLOCKED | FAILED   (resume -> remembered stage)
```

The process itself is data: `config/workflow/process.yaml` declares the states, who
executes them, the closed list of transition conditions and where holds lead. The
engine keeps no second copy — editing that declaration (and running `devai init`) is
how the workflow changes.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/3eR01ive/devai/main/install.sh | sh
```

It fetches the latest linux-x86_64 release, verifies its sha256, and installs
**both** binaries — `devai` (CLI) and `devai-ui` (window) — into `~/.local/bin`,
then finishes the parts a release archive cannot do by itself:

| Step | Effect |
|---|---|
| create the home | `devai init` materializes `$DEVAI_HOME` (default `~/.devai`) — config tree, roles, evaluation profiles, store. **An existing home is never touched** |
| application-menu entry | `~/.local/share/applications/devai-ui.desktop` + icon, so the window launches without a terminal |
| window libraries check | webkit2gtk 4.1, gtk3, rsvg — names what is missing with a package hint for your distribution; the CLI keeps working without them |
| `PATH` | prints the one line you need; `--add-path` appends it to your shell profile once |

Nothing is written outside `$HOME` and no sudo is used.

<details>
<summary><b>Installer flags and overrides</b></summary>

Flags (after `sh -s --` when piping):

```sh
curl -fsSL https://raw.githubusercontent.com/3eR01ive/devai/main/install.sh | sh -s -- --no-init
```

| Flag | Effect |
|---|---|
| `--local` | install from `./bin` of this checkout (fails with a hint if absent) |
| `--release` | always download the release tarball |
| `--no-init` | do not create the home (run `devai init` yourself later) |
| `--no-desktop` | do not add the menu entry |
| `--add-path` | append the `PATH` line to your shell profile |

Overrides: `DEVAI_VERSION` (pin a tag), `DEVAI_INSTALL_DIR` (binaries directory),
`DEVAI_HOME` (which home to create).

</details>

### Settings vs platform base

The config tree is layered, and the layers never mix:

| Layer | File | Owner |
|---|---|---|
| platform base | `<area>/<file>.yaml` | the build. Carries the version it expects; `devai upgrade` replaces it as a whole |
| your settings | `<area>/<file>.local.yaml` | you. Read *after* the base (last declaration wins); no update ever touches it |

Anything the window writes for you lands in the `.local.yaml` layer — budgets
(`devai usage budget` writes `workflow/usage.local.yaml`) included. That is why an
update can refresh the base without asking about your numbers.

Model bundles (`models.yaml`) are a single-file catalogue by design: the file belongs
to you, the platform never overwrites it.

### Updating an existing home

New binaries alone do not update the home: the platform declaration carries a
version (`process.version`) and refuses to run a home written for another one. The
installer chases the home itself after installing the binaries; the same step is
available by hand:

```sh
devai upgrade --dry-run     # what would change (writes nothing)
devai upgrade --apply       # platform declarations updated, your settings kept
```

Platform-owned declarations (the process and its companions) are replaced with the
build's version. Your settings — budgets, evaluation profiles, roles, models — are
**never** overwritten: when they differ, the build's copy is left next to them as
`<file>.platform-new` for you to compare and merge.

### Install from your own build

Run from a checkout where `./build.sh` has already produced `bin/devai` and
`bin/devai-ui`, and the installer takes **those** binaries — no network, no release
download:

```sh
./build.sh
./install.sh            # «ставлю из локальной сборки …» — сеть не нужна
```

The release tarball is still what happens when there is nothing to install locally
(piping the script through `curl`, or a checkout without `bin/`). `--local` demands
the local build and fails with a hint if it is missing; `--release` forces the
download even when `bin/` is there.

### From source

Requires a stable Rust toolchain (edition 2024) and `git`:

```sh
git clone https://github.com/3eR01ive/devai.git
cd devai
cargo build --release --workspace
# binaries at target/release/devai and target/release/devai-ui
```

The repository's own helper puts them where the launchers expect them and builds the
frontend first (the window embeds it at compile time):

```sh
./build.sh            # debug build  -> ./bin/devai, ./bin/devai-ui
./build.sh --release  # release build
```

`build.sh` installs the frontend dependencies when `node_modules` is missing or older
than `package.json`, runs `vite build` **before** cargo (a stale `dist` gives a window
without assets), and copies the binaries into `./bin/` so a stale `target/` binary can
never masquerade as fresh after a schema bump. `./build.sh --android` builds an APK
(JDK 21 + Android SDK/NDK, see `scripts/android-env.sh`); it is not part of the
linux-x86_64 release.

## Quick start

All state lives in `$DEVAI_HOME` (default `~/.devai`): the SQLite store, the seeded
config tree (roles, criteria, evaluation profiles), content-addressed blobs and a git
worktree per task.

```sh
devai init        # once: materialize and validate the config (local: before a server exists)
devai demon       # the server: owns the home, the store and the single write path
./run-ui.sh       # optional: the window (from a checkout)
```

Every console command that touches platform data is a client of `devai demon`;
`init`, `install` and `agent add` stay local because they run before a server can
exist (ratified first-run rule).

Agents that execute roles are registered providers (`claude`, `hermes`) plus an
offline `mock` for dry runs — see `devai agent list`.

### Run a task through the loop

State the intent — what and why. Formats, requirements and acceptance criteria are
the analyst's job, not the description's:

```sh
cat > task.txt <<'TXT'
Add --json to `task status`.
Why: scripts consuming the CLI need a machine-readable contract.
TXT

devai task new "status --json" --description-file task.txt   # -> DRAFT
devai task start 01a1a…                                       # -> STATEMENT (role-checked on run)
devai task run   01a1a… --agent hermes                        # -> first human gate
```

`task run` walks the loop until the first human gate: the statement is checked, the
analyst publishes a spec, the reviewer judges it, and **you approve or reject before
any code is written**. After the implementer commits into an isolated worktree, the
quality-auditor scores the diff against the evaluation profile and the platform
computes the verdict deterministically:

```sh
devai task progress 01a1a…                      # state, pipeline position, allowed operations
devai task report   01a1a…                      # verdict: S, floor breaches, findings file:line
devai task approve  01a1a… --rationale "…"      # the human gate before code
devai task accept   01a1a… --rationale "…"      # your signature on the verdict
devai task merge    01a1a…                      # fast-forwards only a clean-ancestry branch
```

Rejected work returns via `devai task return <id> --rationale "…"`; the QA findings are
delivered verbatim into the next implementation prompt, so the loop closes without
manual copying. Human acts that matter stay in the store as decisions with their
rationale — an approval is data, not a conversation.

### What you see

The console text is Russian today; `--json` gives the same snapshot as a machine view.

```text
$ devai task progress 01a20dfc-bd65-710b-bb2c-235583157e7a
id:    01a20dfc-bd65-710b-bb2c-235583157e7a
name:  Адрес замечания ревью в диффе
state: QA
pipeline: ✓ DRAFT → ✓ ANALYSIS → ✓ REVIEW → ✓ APPROVAL → ✓ IMPLEMENTATION → [QA] → ACCEPTED
---
attempts: role quality-auditor — попыток без прогресса: 1 из 5
running executions:
  (no running executions)
allowed operations: accept | return | run-role-execution(quality-auditor) | revise | pause | block | cancel
```

| Watch it | Command |
|---|---|
| where everything is | `devai task active` · `devai task progress <id>` |
| role executions, live and historical | `devai exec list` |
| artifacts of one task | `devai artifact list <id>` · `devai artifact cat <artifact-id>` |
| immutable history and decisions | `devai task events <id>` · `devai task decisions <id>` |
| dependencies between tasks | `devai task dependencies <id>` · `devai task graph` |

## What the verdict is made of

`config/evaluation/quality.yaml` is the court by which code is judged:

| Piece | Behaviour |
|---|---|
| **gates** | Machine probes run by the platform, not the model: `tests-green`, `no-network`, `no-secrets`, `ui-content`. A failed gate zeroes everything else |
| **error_types → checks** | An open taxonomy linked many-to-many to checks; each error type can be cited by several checks and vice versa |
| **checks** | Rubric or hybrid (a probe supplies candidates, the rubric confirms). Every score must carry evidence — test output, artifact id, build log; the contract gate rejects a record without it |
| **anchors** | Anchor scales per check, so "0.7" means the same thing in every report |
| **floors** | Severity-derived red lines on the per-check score: `catastrophic: 0.7`, `major: 0.4`. One breached floor fails the verdict no matter how nice the rest is |
| **weights** | Sum to exactly 1.0 over activated checks (`0.0` = meta-check); floors, not weight severity, are what make the score non-compensating |
| **blocked policy** | Unrun checks are counted, not forgiven: under `max_blocked_weight` the score is renormalized over the checks that did run and the gaps are listed; over it the verdict is `INCONCLUSIVE` — renormalization is refused |

The verdict function is deterministic — nothing is decided "by eye":

```text
PASS         : gate=1 ∧ floors met ∧ S ≥ theta ∧ no pending_human
FAIL         : gate=0 ∨ any floor breached ∨ S < theta
INCONCLUSIVE : blocked_weight > cap ∨ a human reviewer did not sign
S            : Σ wᵢ·sᵢ over the checks that ran (gates are not scored)
```

A missing human signature is therefore *inconclusive*, never a silent pass. A score
below 1.0 must be labelled `DEFECT:` (the code has to change) or `NUANCE:` (a
deliberate, explained choice) — returns to rework only follow `DEFECT`. Edit the YAML,
run `devai init`, and the next execution is judged by the new version; old reports
resolve the exact profile version they were computed with.

Grammar of the schema: `docs/evaluation-schema.md`. Profile provenance (`name@version`,
`git HEAD`, dirty-tree digest) is stamped into every report, and the QA freshness gate
refuses to silently re-run an auditor against a stale revision.

## Architecture: one server, thin clients

```text
  devai-ui (window) · phone page (same bundle) · devai (CLI)
                      |
                      |  one typed operation, by name
                      v
                devai demon
                   |- the home ($DEVAI_HOME)
                   |- the single write path
                   |- the operation registry + OpenAPI
                   `- the live stream
                      v
  SQLite (append-only) + content-addressed blobs + one git worktree per task
```

The CLI reaches the same registry over the local IPC socket (`<home>/demon.sock`); the
LAN page uses `POST /rpc`. No client holds a command→operation table and no client knows
which operations write — the request carries no permission, the class comes from the
published registry. The contract lives at `docs/openapi.json` (`devai openapi --write`
regenerates it) and the running server serves the same document at `/v1/openapi.json`;
`devai api registry` prints the operations of the live build. Typed `Req`/`Outcome`
shapes with machine-readable error codes are the wire, and the same types render the
document — a client can never read a shape the server does not serialize.

## The desktop window (devai-ui)

The window is a Tauri app; its frontend is a Vue/Vite SPA in
`crates/devai-ui/frontend`. It is a **thin client**: every click names a published
operation and the server answers it. Tauri is only used for machine work (the folder
picker, the tray, notifications, the LAN access switch).

Start the server first. Without it the window, the phone and the console say
"сервера нет" and name `devai demon` — none of them opens the home behind the
server's back.

### Run it (development)

```sh
devai init                 # once: materialize $DEVAI_HOME (config tree + store)
devai demon                # the platform server — keep it running
./run-ui.sh                # ~/.devai (another terminal)
./run-ui.sh --home /path   # another home
```

Why a launcher: the **debug** binary loads the SPA from `http://127.0.0.1:1420`, so the
window needs Vite running. `run-ui.sh` starts Vite, waits for the port, launches the
window and stops the server when the window closes.

Equivalent by hand:

```sh
# terminal 1 — frontend dev server
cd crates/devai-ui/frontend && npx vite --host 127.0.0.1 --port 1420 --strictPort

# terminal 2 — the window
DEVAI_HOME="$HOME/.devai" \
DEVAI_RUNNER="$PWD/bin/devai" \
WEBKIT_DISABLE_COMPOSITING_MODE=1 \
./bin/devai-ui
```

| Variable | Meaning |
|---|---|
| `DEVAI_HOME` | which home to serve/show (default `~/.devai`) |
| `DEVAI_RUNNER` | the `devai` binary the **server** launches role runs with (and the window uses for the human `task merge` act). Without it the card honestly reports `no platform runner binary — set DEVAI_RUNNER`; no surface runs a role inside its own process |
| `WEBKIT_DISABLE_COMPOSITING_MODE=1` | turns compositing off; without it some compositors render a blank/black window |

### Run it (release build)

```sh
./build.sh --release
./run-ui.sh --release
```

Known upstream limitation: with webkit2gtk ≥ 2.46 the standalone (release) window can
come up blank because of the custom-scheme handling (wry#1725). The debug + Vite path
above is the one that works today.

### From the phone

The window itself serves LAN access (`Телефон` tab): it shows a QR invite, and the
phone then calls the same API. The phone page is the **same frontend bundle**, and its
`POST /rpc` forwards one operation by name to `devai demon` — it has no command table
of its own and decides nothing about writing; the server records the act under the
operator with a device suffix. The window keeps the network in Rust: the page gets no
direct socket.

### What a release archive contains

`devai-<tag>-linux-x86_64.tar.gz` holds `devai` (CLI), `devai-ui` (window), `run-ui.sh`
and this README, plus a `.sha256` next to it. `install.sh` installs both binaries into
`~/.local/bin`.

**No APK in the release artifacts yet**: the Android build is `./build.sh --android`
and is not published with the linux-x86_64 archive.

## Repository layout

| Path | Role |
|---|---|
| `crates/devai-core` | domain types + workflow transition rules (sole owner of state-machine semantics) |
| `crates/devai-store` | append-only SQLite store, content-addressed artifacts, config seeding |
| `crates/devai-api` | the typed public boundary: Req/Outcome, machine error codes, operation registry |
| `crates/devai-runtime` | execution engine, role loops, gates, evaluation assembly |
| `crates/devai-server` | `devai demon`: the home, the single write path, the OpenAPI document, the live stream |
| `crates/devai-client` | the thin-client door (local IPC + typed calls) every client uses |
| `crates/devai-cli` | input/render only — a client of the server like the window and the phone |
| `crates/devai-ui` | the Tauri window: machine work + display, no platform logic |
| `config/` | the declarations: process, roles, criteria, evaluation profiles, prompts |
| `docs/` | evaluation schema, CLI contract snapshots, design notes |

## Notes

- Linux x86_64 release assets are built by GitHub Actions on every `v*` tag; CI
  (fmt gate, build, tests) runs on every push.
- `devai` itself never phones home; the agent CLIs you configure may.
- The whole state is one SQLite file plus blobs — back up `$DEVAI_HOME`.
- The store is a cache, not the treasure: when a binary and a home disagree on
  schema, `devai init` is the repair, never `sqlite3` surgery. Unmerged work goes to
  git first.
