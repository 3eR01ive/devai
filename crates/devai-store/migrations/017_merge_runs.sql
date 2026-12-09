-- Merge run (task 01a1a40a): the platform-level integration process. A RUN is
-- one prepared set of accepted branches; its rows are the queue cases, its
-- questions are addressed to the run (task_id is a pointer FROM the run TO the
-- case, never the other way round — REQ-MM-11).
--
-- The prepared tree lives in its own git worktree/branch (REQ-MM-07); these
-- tables store the FACTS a human reads: class before any edit, the exact points
-- the case moved the prepared tree between, the explanation, the diagnosis of a
-- stop, the declared checks and the signature over the whole set.
CREATE TABLE IF NOT EXISTS merge_runs(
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

CREATE TABLE IF NOT EXISTS merge_run_items(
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

CREATE INDEX IF NOT EXISTS merge_run_items_run ON merge_run_items(run_id, ord);

CREATE TABLE IF NOT EXISTS merge_run_questions(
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

CREATE INDEX IF NOT EXISTS merge_run_questions_run ON merge_run_questions(run_id, created_at);
CREATE INDEX IF NOT EXISTS merge_run_questions_open ON merge_run_questions(run_id, status);
