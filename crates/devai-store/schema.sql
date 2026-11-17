-- Devai local store schema (v7).
-- SQLite is the local system of record; everything is domain data so a task
-- can be restored after a restart and exported for portability.
-- v2 adds workspace provenance: role_executions.workspace_revision and the
-- insert-only evaluation_profiles history. Existing v1 databases are
-- migrated forward by migrations/002_workspace_revision.sql — additive only,
-- no row is rewritten or deleted.
-- v3 adds the artifact supersession invariant: exactly one CURRENT row per
-- (task_id, kind), pinned by the partial unique index below. Existing v2
-- databases are repaired by migrations/003_artifact_supersession.sql.
-- v4 adds the task dependency graph as a stored platform fact (REQ-01/02):
-- the task_dependencies edge table below — many-to-many in both directions,
-- typed ('parent' genealogy / 'blocks' continuation gate)). Existing v3
-- databases gain it additively via migrations/004_task_dependencies.sql;
-- tasks written before v4 simply have no edge rows and read as tasks with an
-- EMPTY dependency set, never as corrupt (REQ-08). Edges are IMMUTABLE:
-- removal marks the row SUPERSEDED (the artifacts status pattern, OQ7), so
-- the full edge history stays in the table.
-- v5 adds no table shape beyond the decision indexes below: the v4→v5 rung
-- (migrations/005_decisions_backfill.sql) backfills NEW decision rows from
-- historical approve/reject/return event payloads — a one-time DATA repair,
-- append-only, no column touched. Fresh homes land the same index set so
-- migrated and fresh shapes stay identical (the partial unique index is
-- inert here: fresh rows carry UUIDv7 ids, the predicate selects v5 only).
-- (Renumbered 004→005 at integration: the dependency graph took 004 in
-- main first — the ladder is per-rung data, renumbering is a merge act.)
-- v6 makes the response-form correction loop ROW DATA (OQ-FG-06, REQ-FG-01):
-- role_executions gains `attempt` (1-based counter inside one role stage's
-- loop), `parent_execution` (lineage to the first attempt row) and
-- `failure_class` (response_form | provider | platform — form-vs-content is
-- answerable WITHOUT parsing error text). Existing v5 databases gain them via
-- migrations/006_role_execution_form_attempts.sql; pre-loop rows read as
-- attempt=1, NULL parent, NULL class.
-- (Renumbered 005→006 at integration: the decisions backfill took 005 in
-- main first — same merge-act precedent as 004→005 before it.)
-- v7 pins the SINGLE-WRITER guard (REQ-SW-01/03, ratified OQ-1/OQ-2): at
-- most one RUNNING execution per task_id — the partial unique index below,
-- the same storage-level discipline as artifacts_single_current (v3) — and
-- the owner identity stamped platform-side at start (`owner_pid`,
-- `owner_host`, `owner_process_start`). Rows written before v7 keep NULL:
-- they read as «owner unknown» (a triage marker), never as «owner dead»
-- (REQ-SW-03 AC2). Existing v6 databases gain both via
-- migrations/007_single_writer_guard.sql, whose apply handler first closes
-- duplicate RUNNING rows (newest started_at survives, the rest FAILED with
-- the 'single-writer migration' marker and one fact event per group) so
-- the index DDL lands without aborting the ladder.

-- v11 makes the model bundle a stored FACT (task 01a1b71f, REQ-MS-02/05):
-- `agent_instances.active` marks the ONE agent record in force (pinned by
-- the partial unique index below; no marker = «связка не выбрана», and the
-- built-in fallback is never substituted), and `role_executions` carries
-- the run STAMP — driver, LLM-provider and model copied off the agent
-- record at start, never accepted from a caller, never rewritten. Rows
-- written before v11 keep NULL and read as «связка не записана». Existing
-- v10 databases gain the same shape additively via
-- migrations/011_model_bundles.sql.

CREATE TABLE projects(
  id           TEXT PRIMARY KEY,
  name         TEXT NOT NULL UNIQUE,
  description  TEXT NOT NULL DEFAULT '',
  repos        TEXT NOT NULL DEFAULT '[]',
  created_at   TEXT NOT NULL,
  updated_at   TEXT NOT NULL
);

CREATE TABLE tasks(
  id                   TEXT PRIMARY KEY,
  project_id           TEXT NULL REFERENCES projects(id),
  title                TEXT NOT NULL,
  business_description TEXT NOT NULL DEFAULT '',
  -- v9 (task 01a1ad1d, REQ-TN-01): the human signboard produced by the
  -- analyst and stamped at spec publication; NULL until a name exists
  -- (legacy tasks keep NULL and read their title — ratified OQ-TN-2).
  -- The title above stays the verbatim creator text, never rewritten.
  human_name           TEXT NULL,
  state                TEXT NOT NULL,
  return_state         TEXT NULL,
  requirements_seq     INTEGER NOT NULL DEFAULT 0,
  lock_version         INTEGER NOT NULL DEFAULT 1,
  created_at           TEXT NOT NULL,
  updated_at           TEXT NOT NULL
);

-- The stored dependency graph (v4, REQ-01/02): one row per typed edge
-- "task_id depends on depends_on_id". Many-to-many in BOTH directions —
-- a task can carry two `parent` edges at once and be blocked by several
-- tasks; one (task, depends-on) pair may hold both kinds simultaneously
-- (REQ-01 AC2, REQ-02 AC1). `kind` is TEXT: a new dependency kind is a new
-- vocabulary entry, no stored row is rewritten (REQ-02 AC2). Link
-- integrity is loud AT WRITE: self-dependency is rejected by the CHECK,
-- dangling endpoints by the FKs (foreign_keys=ON; REQ-07 AC2). Attribution
-- and time follow the decisions.actor precedent (REQ-07 AC3).
-- Edges are IMMUTABLE (approved OQ7): "deleting" a dependency marks the
-- row SUPERSEDED and never removes history — the artifacts status pattern
-- (schema v3) applied to this table. Exactly one ACTIVE row per triple is
-- pinned by the partial unique index below; re-registering a superseded
-- edge inserts a NEW row, so the whole lineage of one relation stays
-- readable. Reads of the live graph filter status='ACTIVE'.
CREATE TABLE task_dependencies(
  id              TEXT PRIMARY KEY,
  task_id         TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  depends_on_id   TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  kind            TEXT NOT NULL,
  status          TEXT NOT NULL DEFAULT 'ACTIVE' CHECK (status IN ('ACTIVE','SUPERSEDED')),
  actor           TEXT NOT NULL,
  created_at      TEXT NOT NULL,
  superseded_actor TEXT NULL,
  superseded_at   TEXT NULL,
  CHECK (task_id <> depends_on_id)
);
CREATE INDEX task_deps_task ON task_dependencies(task_id);
CREATE INDEX task_deps_depends_on ON task_dependencies(depends_on_id);
CREATE UNIQUE INDEX task_dependencies_single_active
  ON task_dependencies(task_id, depends_on_id, kind)
  WHERE status = 'ACTIVE';

-- v8: the task-creation command registry (REQ-API-02, ratified OQ-1). An
-- --idempotency-key create records its key → task binding HERE, inside the
-- same transaction as the task and its edges: a lost-response retry finds
-- the original task under the key and returns it instead of duplicating.
-- The PRIMARY KEY IS the dedup guard — a second create racing to register
-- the same key violates it and its whole transaction rolls back. Tasks
-- created without a key have no row; create-one-task-per-call is unchanged.
CREATE TABLE task_creation_keys(
  idempotency_key TEXT PRIMARY KEY,
  task_id         TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  created_at      TEXT NOT NULL
);
CREATE INDEX task_creation_keys_task ON task_creation_keys(task_id);

CREATE TABLE artifacts(
  id               TEXT PRIMARY KEY,
  task_id          TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  kind             TEXT NOT NULL,
  name             TEXT NOT NULL,
  seq              INTEGER NOT NULL,
  category         TEXT NOT NULL,
  status           TEXT NOT NULL,
  sha256           TEXT NOT NULL,
  size             INTEGER NOT NULL,
  media_type       TEXT NOT NULL DEFAULT 'application/octet-stream',
  contract_name    TEXT NULL,
  contract_version INTEGER NULL,
  created_by       TEXT NOT NULL,
  execution_id     TEXT NULL,
  depends_on       TEXT NOT NULL DEFAULT '[]',
  created_at       TEXT NOT NULL
);
CREATE INDEX artifacts_task ON artifacts(task_id);
-- Exactly one CURRENT row per (task_id, kind): the supersession invariant
-- pinned at the database level (v3; same index the v2→v3 rung builds).
-- Publication flips prior CURRENT rows inside its transaction BEFORE the
-- INSERT, so a second CURRENT row for one group cannot be committed.
CREATE UNIQUE INDEX artifacts_single_current
  ON artifacts(task_id, kind)
  WHERE status = 'CURRENT';

CREATE TABLE contracts(
  name       TEXT NOT NULL,
  version    INTEGER NOT NULL,
  schema     TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY(name, version)
);

CREATE TABLE role_definitions(
  id              TEXT PRIMARY KEY,
  slug            TEXT NOT NULL,
  version         INTEGER NOT NULL,
  name            TEXT NOT NULL,
  purpose         TEXT NOT NULL DEFAULT '',
  instructions    TEXT NOT NULL DEFAULT '',
  tools           TEXT NOT NULL DEFAULT '[]',
  input_contract  TEXT NULL,
  output_contract TEXT NULL,
  done_criteria   TEXT NOT NULL DEFAULT '',
  created_at      TEXT NOT NULL,
  UNIQUE(slug, version)
);

CREATE TABLE agent_instances(
  id         TEXT PRIMARY KEY,
  name       TEXT NOT NULL UNIQUE,
  provider   TEXT NOT NULL DEFAULT '',
  model      TEXT NOT NULL DEFAULT '',
  runtime    TEXT NOT NULL DEFAULT '',
  -- v12 (the ratified OQ-6 answer): the reasoning level of the selection — part of the
  -- bundle, not a driver default. '' on a row that is not a declared bundle.
  reasoning  TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL,
  -- v11: exactly ONE marked agent record is «the bundle in force». The
  -- partial unique index below refuses a second marked row on every write
  -- path (the artifacts_single_current / role_executions_single_writer
  -- discipline). 0 = not in force.
  active     INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX agent_instances_single_active
  ON agent_instances(active)
  WHERE active = 1;

CREATE TABLE role_executions(
  id                TEXT PRIMARY KEY,
  task_id           TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  role_slug         TEXT NOT NULL,
  role_version      INTEGER NOT NULL,
  agent_name        TEXT NULL,
  status            TEXT NOT NULL,
  inputs            TEXT NOT NULL DEFAULT '[]',
  summary           TEXT NULL,
  error             TEXT NULL,
  started_at        TEXT NOT NULL,
  finished_at       TEXT NULL,
  -- Workspace provenance captured platform-side at execution start (JSON:
  -- git_head, dirty_digest, profile name@version, roles slug@version).
  -- Append-only: rows written before v2 keep NULL; nothing is rewritten.
  workspace_revision TEXT NULL,
  -- Response-form correction loop (v6): attempt counter inside one role
  -- stage's loop, lineage to the first attempt row, and the failure class
  -- vocabulary. Rows written before v6 read as a single attempt, no parent,
  -- no class — the loop never rewrites history.
  attempt            INTEGER NOT NULL DEFAULT 1,
  parent_execution   TEXT NULL,
  failure_class      TEXT NULL,
  -- Single-writer owner identity (v7, REQ-SW-03, ratified OQ-2): captured
  -- PLATFORM-side at start, never supplied by a model (the workspace_revision
  -- precedence). owner_process_start is the START TIME OF THE PROCESS (epoch
  -- seconds) — pid + start time is the pid-reuse defense ratified by OQ-3
  -- (`kill(pid,0)` alone is not enough). NULL = written before v7: «unknown
  -- owner», a triage signal, never «dead».
  owner_pid          INTEGER NULL,
  owner_host         TEXT NULL,
  owner_process_start INTEGER NULL,
  -- v11 run stamp (REQ-MS-05): driver, LLM-provider and model copied off the
  -- agent record by the platform at start. NULL = written before v11 →
  -- «связка не записана» (never an empty identity, never re-derived).
  driver             TEXT NULL,
  llm_provider       TEXT NULL,
  model              TEXT NULL,
  reasoning          TEXT NULL,
  -- v14 run identity (REQ-AR-04/07): the number of the RUN this execution
  -- belongs to — one chain of executions from one launch. Every execution a
  -- chain spawns carries the same value. The run number is minted by the
  -- LAUNCH before the first execution row exists and is NOT the first
  -- execution's id (the implementation's answer to the spec's open «как
  -- выглядит номер»). NULL = written before v14, no run identity recorded.
  run_id             TEXT NULL
);
CREATE INDEX exec_task ON role_executions(task_id);
-- The single-writer invariant pinned at the database level (REQ-SW-01,
-- A-5): one RUNNING execution per task_id — two writers into one rework
-- branch are impossible at the storage layer, on every start path (CLI
-- `exec start`, engine stages, the form loop). The predicate cites exactly
-- the stored string 'RUNNING' (types.rs ExecutionStatus). Fail-loud on a
-- second start: the store maps the violation to StoreError::SingleWriterBusy
-- naming the live row — never an opaque constraint message.
CREATE UNIQUE INDEX role_executions_single_writer
  ON role_executions(task_id)
  WHERE status = 'RUNNING';
-- Addressed reads of the model-bundle surface (rung 013): the RUNNING list
-- and the newest finished row of one identity stamp.
CREATE INDEX role_executions_status ON role_executions(status);
CREATE INDEX role_executions_stamp
  ON role_executions(driver, llm_provider, model, reasoning, finished_at);

-- Evaluation profile history: every (name, version) ever seeded, with the
-- raw YAML body, so a recorded profile identity in an old execution stays
-- resolvable after in-place config edits bump the version. Insert-only
-- (INSERT OR IGNORE): a stored definition is never overwritten.
CREATE TABLE evaluation_profiles(
  name       TEXT NOT NULL,
  version    INTEGER NOT NULL,
  project    TEXT NOT NULL,
  body       TEXT NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY(name, version)
);

CREATE TABLE decisions(
  id         TEXT PRIMARY KEY,
  task_id    TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  kind       TEXT NOT NULL,
  verdict    TEXT NOT NULL,
  actor      TEXT NOT NULL,
  rationale  TEXT NULL,
  refs       TEXT NOT NULL DEFAULT '[]',
  -- v10 (migrations/010_decision_payload.sql, task 01a1bacf): the
  -- kind-specific structured binding of the row — a `profile_ratification`
  -- carries `<project_id, file, edition, items>` here, NULL for the kinds
  -- that predate it.
  payload    TEXT NULL,
  created_at TEXT NOT NULL
);
-- The decisions read/disclosure indexes (v4; the same two the v3→v4 rung
-- builds, so fresh and migrated databases keep identical shapes).
-- list_decisions filters by task and reproduces the stored chronology
-- (ORDER BY created_at); the backfill's "already disclosed" predicate scans
-- the same column. `decisions_backfill_source_event` pins the ratified
-- idempotence of rung 004 (spec OQ2/OQ6): it constrains ONLY rows whose id
-- is the deterministic UUIDv5 derived from a source event id (predicate
-- '5' = that id space; live rows are v7 and unconstrained), making a second
-- extraction of the same event impossible at the database level.
CREATE INDEX decisions_task ON decisions(task_id, created_at);
CREATE UNIQUE INDEX decisions_backfill_source_event ON decisions(refs)
WHERE substr(id, 15, 1) = '5';

CREATE TABLE questions(
  id           TEXT PRIMARY KEY,
  task_id      TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  execution_id TEXT NULL,
  text         TEXT NOT NULL,
  context      TEXT NULL,
  options      TEXT NOT NULL DEFAULT '[]',
  blocking     INTEGER NOT NULL DEFAULT 0,
  status       TEXT NOT NULL,
  answer       TEXT NULL,
  answered_by  TEXT NULL,
  answered_at  TEXT NULL,
  created_at   TEXT NOT NULL
);

-- Immutable process history. Never UPDATE/DELETE: enforced below.
CREATE TABLE workflow_events(
  seq        INTEGER PRIMARY KEY AUTOINCREMENT,
  id         TEXT NOT NULL,
  task_id    TEXT NULL,
  kind       TEXT NOT NULL,
  actor      TEXT NOT NULL,
  payload    TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX events_task ON workflow_events(task_id, seq);

-- Agent failures (task 01a1b60c, REQ-AF-01/02/06): one evidence row per
-- (task, agent, class) inside an anti-spam WINDOW. The WINDOW itself is the
-- (agent, class) pair: the first failure of a class in the window appends
-- the `agent.failed` event, later ones (of ANY task) grow their own row's
-- `window_count` instead of flooding the event history — and every stuck
-- task keeps its own class/tail for its progress line (REQ-AF-05 AC3,
-- REQ-AF-06). The full error text stays on the execution row / event;
-- `tail` is the bounded excerpt. `agent_failure_series` is the CURRENT consecutive-failure
-- counter per (task, agent) — a success of the same agent anywhere deletes
-- the row, nothing else resets it (REQ-AF-05).
CREATE TABLE agent_failures(
  id                TEXT PRIMARY KEY,
  task_id           TEXT NOT NULL,
  execution_id      TEXT NULL,
  agent_name        TEXT NOT NULL,
  driver            TEXT NOT NULL DEFAULT '',
  llm_provider      TEXT NOT NULL DEFAULT '',
  model             TEXT NOT NULL DEFAULT '',
  class             TEXT NOT NULL,
  message           TEXT NOT NULL DEFAULT '',
  exit_code         INTEGER NULL,
  duration_ms       INTEGER NULL,
  tail              TEXT NOT NULL DEFAULT '',
  output_empty      INTEGER NOT NULL DEFAULT 0,
  driver_log_tail   TEXT NULL,
  driver_log_note   TEXT NULL,
  basis             TEXT NOT NULL DEFAULT '',
  window_count      INTEGER NOT NULL DEFAULT 1,
  window_started_at TEXT NOT NULL,
  first_at          TEXT NOT NULL,
  last_at           TEXT NOT NULL,
  threshold         INTEGER NOT NULL DEFAULT 0,
  created_at        TEXT NOT NULL
);
CREATE INDEX agent_failures_agent ON agent_failures(agent_name, last_at);
CREATE INDEX agent_failures_task ON agent_failures(task_id, last_at);

CREATE TABLE agent_failure_series(
  task_id           TEXT NOT NULL,
  agent_name        TEXT NOT NULL,
  consecutive_count INTEGER NOT NULL,
  first_at          TEXT NOT NULL,
  last_at           TEXT NOT NULL,
  last_class        TEXT NOT NULL,
  parked_at         TEXT NULL,
  PRIMARY KEY(task_id, agent_name)
);

CREATE TRIGGER wf_events_no_update BEFORE UPDATE ON workflow_events
BEGIN SELECT RAISE(ABORT, 'workflow_events is append-only'); END;
CREATE TRIGGER wf_events_no_delete BEFORE DELETE ON workflow_events
BEGIN SELECT RAISE(ABORT, 'workflow_events is append-only'); END;

-- v16 (task 01a1b851, REQ-USG-01/02): the token-spend record of a run. ONE
-- row per execution, pinned by the PRIMARY KEY — a re-application of the same
-- run can never double the sum. The row is written by the PLATFORM and its
-- shape is provider-agnostic: the driver's report format never reaches the
-- store. `measured` is the honesty bit: 1 = numbers from a real usage report;
-- 0 = «расход неизвестен», tokens and cost stay NULL — never zero. Runs
-- written before v16 keep no row and are counted by the reader as UNKNOWN
-- runs (history is never reconstructed from logs — ratified OQ-7). Existing
-- v15 databases gain the same shape additively via
-- migrations/016_execution_usage.sql.
CREATE TABLE execution_usage(
  execution_id      TEXT PRIMARY KEY REFERENCES role_executions(id) ON DELETE CASCADE,
  task_id           TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  role_slug         TEXT NOT NULL,
  run_id            TEXT NULL,
  provider          TEXT NULL,
  model             TEXT NULL,
  prompt_tokens     INTEGER NULL,
  completion_tokens INTEGER NULL,
  total_tokens      INTEGER NULL,
  duration_ms       INTEGER NULL,
  cost_usd          REAL NULL,
  measured          INTEGER NOT NULL,
  unknown_reason    TEXT NULL,
  created_at        TEXT NOT NULL
);
CREATE INDEX execution_usage_task ON execution_usage(task_id, created_at);
CREATE INDEX execution_usage_created ON execution_usage(created_at);

-- ---------------------------------------------------------------------------
-- Merge runs (task 01a1a40a): the platform-level integration process. A run is
-- one prepared set of accepted branches; its rows are the queue cases, its
-- questions are addressed to the run (task_id points FROM the run TO a case,
-- never the other way round — REQ-MM-11). The prepared tree itself lives in the
-- run's own git worktree (REQ-MM-07); these tables keep the facts a human reads:
-- the class placed before any edit, the exact points a case moved the prepared
-- state between, the explanation, a stop's diagnosis, the declared checks and
-- the signature over the whole set. Existing v16 databases gain the same shape
-- via migrations/017_merge_runs.sql.
CREATE TABLE merge_runs(
  id                   TEXT PRIMARY KEY,
  repo                 TEXT NOT NULL,
  base_ref             TEXT NOT NULL,
  base_head            TEXT NOT NULL,
  preview_branch       TEXT NOT NULL,
  preview_dir          TEXT NOT NULL,
  status               TEXT NOT NULL,
  checks               TEXT NOT NULL DEFAULT '[]',
  report               TEXT NOT NULL DEFAULT '{}',
  signature_actor      TEXT NULL,
  signature_rationale  TEXT NULL,
  signed_base_head     TEXT NULL,
  signed_preview_head  TEXT NULL,
  signed_cases         TEXT NOT NULL DEFAULT '[]',
  created_at           TEXT NOT NULL,
  prepared_at          TEXT NULL,
  signed_at            TEXT NULL,
  applied_at           TEXT NULL
);

CREATE TABLE merge_run_items(
  run_id      TEXT NOT NULL REFERENCES merge_runs(id) ON DELETE CASCADE,
  task_id     TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  ord         INTEGER NOT NULL,
  name        TEXT NOT NULL,
  branch      TEXT NOT NULL,
  start_point TEXT NULL,
  status      TEXT NOT NULL,
  class       TEXT NULL,
  template    TEXT NULL,
  explanation TEXT NOT NULL DEFAULT '',
  diagnosis   TEXT NOT NULL DEFAULT '{}',
  into_before TEXT NULL,
  into_after  TEXT NULL,
  commit_sha  TEXT NULL,
  PRIMARY KEY(run_id, task_id)
);

CREATE INDEX merge_run_items_run ON merge_run_items(run_id, ord);

CREATE TABLE merge_run_questions(
  id          TEXT PRIMARY KEY,
  run_id      TEXT NOT NULL REFERENCES merge_runs(id) ON DELETE CASCADE,
  task_id     TEXT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  text        TEXT NOT NULL,
  context     TEXT NULL,
  options     TEXT NOT NULL DEFAULT '[]',
  status      TEXT NOT NULL,
  answer      TEXT NULL,
  answered_by TEXT NULL,
  answered_at TEXT NULL,
  created_at  TEXT NOT NULL
);

CREATE INDEX merge_run_questions_run ON merge_run_questions(run_id, created_at);
CREATE INDEX merge_run_questions_open ON merge_run_questions(run_id, status);
