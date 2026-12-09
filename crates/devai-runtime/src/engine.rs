//! Workflow engine: drives a task through its AUTONOMOUS stages by running
//! the assigned role, publishing the contract-shaped output, and committing
//! the transition **through `devai-core`**.
//!
//! Sovereignty is structural here: the engine never edits state directly —
//! it calls the same pure commands the CLI calls, so an agent can only ever
//! do what the workflow already permits. Human gates (APPROVAL, final
//! acceptance in QA) and holds stop the run; the engine does not "pass" them.

use schemars::JsonSchema;
use std::path::{Path, PathBuf};

use chrono::Utc;
use devai_core::agent_failure::Classified;
use devai_core::error::CoreError;
use devai_core::types::*;
use devai_core::workflow;
use devai_store::config::{
    AgentFailurePolicy, HumanizePolicy, Profile, ResponseFormPolicy, ReworkPolicy, TaskNamePolicy,
    UsagePolicy,
};
use devai_store::{ArtifactDraft, Store, StoreError, UsageRecord};

use crate::adapters::{
    self, AdapterError, AgentRuntime, ExecOutput, ExecRequest, FormLoopHost, RunOutcome,
};
use crate::evaluation;
use crate::gate;
use crate::prompt::build_user_prompt;
use crate::usage;
use crate::worktree;

// The quality-report contract version is pinned in CODE (`devai_core`), so
// the mechanical gate cannot be bypassed by an old schema text lingering in
// a home's contract table (seeding is insert-only; older versions stay in
// the store untouched as history). Nothing else spells the version; the
// auditor's own answer contract (`ASSESSMENT_CONTRACT`) comes from the same
// `devai_core::types` declaration through the glob import above (rework R3).
use crate::human_view::QUALITY_REPORT_CONTRACT;

/// Run-artifact root under the data directory (REQ-WT-05): evidence is
/// platform-declared — `<home>/evidence/<task>/<execution>` — and agents
/// receive it as `DEVAI_EVIDENCE_DIR`; nothing of a run may land in the
/// source tree.
const EVIDENCE_SUBDIR: &str = "evidence";
/// Mechanical-probe transcript persisted per QA execution (REQ-WT-05 AC1).
/// Spelled once; referenced by path, never duplicated as a literal.
const PROBE_EVIDENCE_FILE: &str = "probes.txt";
/// Rendered auditor prompt persisted per QA execution. This is the
/// observation surface REQ-QAD-004 needs: the dogfood test asserts on the
/// ACTUAL text fed to the auditor, and the prompt otherwise exists only
/// transiently inside the adapter (adapters.rs:76). Same platform-evidence
/// location and the same write-fails-the-run discipline as probes.txt
/// (REQ-WT-05) — nothing lands in a checkout.
const AUDITOR_PROMPT_FILE: &str = "auditor_prompt.txt";

/// Render the `APPROVED_DECISIONS` prompt section from the STORED decision
/// rows (REQ-QAD-001/003). Pure formatting of already-persisted fields —
/// no reconstruction from any artifact head, no re-derivation, no re-sorting:
/// `list_decisions` returns `ORDER BY created_at`, and that stored order is
/// reproduced verbatim (OQ-D). Multi-line rationales are printed under a
/// continuation indent so a stored fact stays byte-identical to what the
/// human wrote. An empty table yields one explicit marker line, so the QA
/// prompt keeps a constant section structure across runs (OQ-E) and the
/// auditor can see the ABSENCE of decisions as a fact, not a silent omission.
/// Ответы человека на вопросы прошлых кругов — дословно, в порядке записи.
/// Платформа уже однажды спрашивала это, человек уже ответил: роль не вправе
/// спрашивать то же снова (иначе круги идут по одному сценарию, пока не
/// упрётся предел попыток).
fn answers_prompt_text(questions: &[devai_core::types::Question]) -> String {
    let answered: Vec<_> = questions
        .iter()
        .filter(|q| q.status == devai_core::types::QuestionStatus::Answered)
        .filter(|q| q.answer.as_deref().is_some_and(|a| !a.trim().is_empty()))
        .collect();
    if answered.is_empty() {
        return "(no answered questions yet)\n".to_string();
    }
    let mut out = String::new();
    for q in answered {
        out.push_str(&format!(
            "- asked_at: {}\n  answered_by: {}\n  question: {}\n",
            q.created_at.to_rfc3339(),
            q.answered_by.as_deref().unwrap_or("(unknown)"),
            q.text.lines().collect::<Vec<_>>().join(" "),
        ));
        for (i, line) in q.answer.as_deref().unwrap_or_default().lines().enumerate() {
            if i == 0 {
                out.push_str(&format!("  answer: {line}\n"));
            } else {
                out.push_str(&format!("  {line}\n"));
            }
        }
    }
    out
}

fn decisions_prompt_text(decisions: &[Decision]) -> String {
    if decisions.is_empty() {
        return "(no decisions recorded for this task)\n".to_string();
    }
    let mut out = String::new();
    for d in decisions {
        out.push_str(&format!(
            "- kind: {}\n  verdict: {}\n  actor: {}\n  created_at: {}\n",
            d.kind,
            d.verdict.as_str(),
            d.actor,
            d.created_at.to_rfc3339(),
        ));
        match d.rationale.as_deref() {
            // OQ-B: a stored rationale is printed as written; a NULL one is
            // marked explicitly rather than silently dropped.
            Some(text) => {
                for (i, line) in text.lines().enumerate() {
                    if i == 0 {
                        out.push_str(&format!("  rationale: {line}\n"));
                    } else {
                        out.push_str(&format!("  {line}\n"));
                    }
                }
            }
            None => out.push_str("  rationale: (none stored)\n"),
        }
    }
    out
}

/// Upper bound of role executions in one `advance` call (QA return7 п.(г):
/// this used to be an inline `16` literal in `Engine::new`). It is a
/// platform run budget — the StepLimit guard stops a misconfigured role
/// chain from spinning forever — named here once and overridable via
/// [`Engine::with_max_steps`].
pub const DEFAULT_MAX_STEPS: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error(transparent)]
    Adapter(#[from] AdapterError),
    #[error("role definition `{0}` not found — run `devai init`")]
    MissingRole(String),
    #[error("no current {0} artifact; the workflow data is inconsistent")]
    MissingArtifact(&'static str),
    #[error("engine reached the {0}-step safety limit while in state {1}")]
    StepLimit(usize, &'static str),
    /// The process DECLARATION and the code disagree (REQ-AR-09/16): a state
    /// the declaration says a role executes has no stage binding, or the
    /// declaration is broken. Loud — never a silent fallback to a hardcoded
    /// stage map.
    #[error("process declaration: {0}")]
    Process(String),
    #[error("no evaluation profile for `quality-auditor` in {0} — run `devai init`")]
    MissingProfile(String),
    #[error("contract {0}@{1} not found — run `devai init`")]
    MissingContract(String, u32),
    /// Worktree isolation failed (creation, reuse, or the platform commit).
    /// The message carries the typed WorktreeError text — which embeds the
    /// REQ it enforces — because a writing stage without its isolation must
    /// stop the run, never fall back to the main checkout.
    #[error(transparent)]
    Worktree(#[from] worktree::WorktreeError),
    /// The CURRENT quality-report body does not fit the ONE typed shape
    /// model at its stored contract version (R-003). A reader that cannot
    /// recognise the structure says so loudly — it never quotes a
    /// half-empty or silently-empty findings block (2026-11-02 return,
    /// block 4).
    #[error("report shape: {0}")]
    ReportShape(String),
    /// REQ-MS-04: a run with no EXPLICIT agent asked for the platform's
    /// active model bundle, and no agent record is marked. The built-in
    /// `mock` fallback is never substituted here — a silent switch to a
    /// dead/diagnostic driver is exactly the incident the bundle surface
    /// exists to end (ASM-9).
    #[error(
        "no active model bundle — the platform has no marked agent record; pick one: `devai model switch <id>` (or name the agent explicitly with `--agent`)"
    )]
    NoActiveBundle,
    /// the ratified OQ-6 answer: the marked bundle carries no
    /// reasoning level. The level is PART of the selection, so such a bundle
    /// is incomplete and a run on it does NOT start — the platform never
    /// silently inherits the driver's own default.
    #[error(
        "active model bundle is incomplete — its agent record names no reasoning level; the level is chosen together with the LLM-provider and the model: `devai model switch <id>`"
    )]
    IncompleteBundle,
    /// The declared token budget cannot pay for the expected cost of the run
    /// (task 01a1b851, REQ-USG-05): the run did NOT start — no execution row,
    /// no prompt, no spend. The message IS the operator sentence with the
    /// numbers (`usage::BudgetRefusal::line`), so the caller re-words nothing.
    #[error("{0}")]
    BudgetRefused(String),
    /// The run was refused by a budget AND the runner-opened row could not be
    /// closed afterwards (task 01a1b851, REQ-USG-05 AC5). Both facts are kept:
    /// the refusal sentence, which the operator acted on, and the store error
    /// that left a RUNNING row behind — a cleanup failure is never swallowed
    /// into silence, and never replaces the refusal text either.
    #[error("{refusal} — the refused run's row did not close: {source}")]
    RefusalCleanup {
        refusal: String,
        #[source]
        source: StoreError,
    },
}

pub type RuntimeResult<T> = Result<T, RuntimeError>;

/// Where the engine stopped and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Gate {
    /// Awaiting a human `approve`/`reject` in APPROVAL.
    WaitingApproval,
    /// A quality report exists; awaiting a human `accept`/`return` in QA.
    WaitingAccept,
    /// The CURRENT quality report is bound to exactly the workspace revision
    /// recomputed now: the auditor was NOT run. Accept/return the report, or
    /// re-audit explicitly (`--force-reaudit`) — never silently.
    ReportFresh,
    /// Task finished (ACCEPTED / CANCELLED).
    Terminal(TaskState),
    /// Task is parked (WAITING_FOR_INPUT / PAUSED / BLOCKED / FAILED).
    Hold(TaskState),
}

impl std::fmt::Display for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Gate::WaitingApproval => f.write_str("human gate: approve or reject the requirements"),
            Gate::WaitingAccept => f.write_str("human gate: accept or return the result"),
            Gate::ReportFresh => {
                f.write_str("report is FRESH for this workspace revision — accept/return it, or re-audit explicitly (--force-reaudit); the auditor does not re-run on unchanged code")
            }
            Gate::Terminal(s) => write!(f, "task is {}", s.as_str()),
            Gate::Hold(s) => write!(f, "task is held in {}", s.as_str()),
        }
    }
}

/// One autonomous stage the engine actually ran.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct StepOutcome {
    pub from: TaskState,
    pub to: TaskState,
    pub role: String,
    pub agent: String,
    pub execution_id: Id,
    pub artifact_id: Id,
    pub artifact_kind: ArtifactKind,
    pub summary: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, JsonSchema)]
pub struct RunReport {
    pub task_id: Id,
    pub now: TaskState,
    pub steps: Vec<StepOutcome>,
    pub gate: Gate,
}

/// What one stage produced: a completed step, or — when the response-form
/// loop exhausted its budget — a LOUD escalation that parked the task on a
/// blocking question (OQ-FG-08) with no artifact and no step.
enum StageResult {
    Stepped(StepOutcome),
    Escalated,
}

/// HOST of the adapter-owned form-correction loop (OQ-FG-06: the loop lives
/// in the adapter, the rows and events live HERE — the adapter must never
/// touch the store, adapters.rs module docs). One RoleExecution row per
/// attempt with `attempt` + `parent_execution` lineage (the rejection
/// history is data: `devai exec list` shows the loop by itself, REQ-FG-07).
struct StageAttempts<'a> {
    store: &'a Store,
    /// Attempt-1 row, already started by `run_stage` before the loop opens.
    template: RoleExecution,
    /// The row of the attempt currently RUNNING.
    open: RoleExecution,
    /// Every attempt row the host CLOSED (a form rejection or a provider
    /// failure). The engine reads their spend rows after the loop, so each
    /// attempt of a stage leaves its own usage fact (REQ-USG-01).
    closed: Vec<RoleExecution>,
    /// A store failure inside a callback cannot abort the provider loop from
    /// the inside; it is surfaced to the engine right after the loop ends.
    store_err: Option<StoreError>,
}

impl FormLoopHost for StageAttempts<'_> {
    fn attempt_started(&mut self, attempt: u32) {
        if attempt == 1 {
            // run_stage already opened the root row before worktree prep.
            return;
        }
        let mut row = self.template.clone();
        row.id = new_id();
        row.attempt = attempt;
        row.parent_execution = Some(self.template.id);
        row.started_at = Utc::now();
        row.status = ExecutionStatus::Running;
        row.summary = None;
        row.error = None;
        row.finished_at = None;
        row.failure_class = None;
        if let Err(e) = self.store.start_execution(&row) {
            self.store_err.get_or_insert(e);
        } else {
            self.open = row;
        }
    }

    fn attempt_evidence(&mut self, attempt: u32) -> Option<std::path::PathBuf> {
        // Попытка 1 уже получила каталог от `run_stage`: он открыт до цикла.
        if attempt == 1 {
            return None;
        }
        let dir = self
            .store
            .root()
            .join("evidence")
            .join(self.template.task_id.to_string())
            .join(self.open.id.to_string());
        match std::fs::create_dir_all(&dir) {
            Ok(()) => Some(dir),
            Err(_) => None,
        }
    }

    fn attempt_rejected(&mut self, attempt: u32, violations: &[String]) {
        // Loud, not silent (REQ-FG-07): the attempt row is closed as a FORM
        // failure with the class written as DATA, and the FULL list goes into
        // an event payload — never truncated to the first violation.
        let err = self
            .store
            .finish_execution_classified(
                &self.open,
                ExecutionStatus::Failed,
                None,
                Some(&violations.join("; ")),
                Some(failure_class::RESPONSE_FORM),
                Utc::now(),
            )
            .and_then(|_| {
                self.store.insert_event(
                    Some(self.template.task_id),
                    event_kind::EXECUTION_FORM_REJECTED,
                    &format!("role:{}", self.template.role_slug),
                    serde_json::json!({
                        "execution_id": self.open.id.to_string(),
                        (json_field::ROLE): self.template.role_slug,
                        (json_field::ATTEMPT): attempt,
                        (json_field::VIOLATIONS): violations,
                    }),
                )
            });
        if let Err(e) = err {
            self.store_err.get_or_insert(e);
        }
        self.closed.push(self.open.clone());
    }

    fn attempt_failed(&mut self, _attempt: u32, class: &'static str, error: &str) {
        let err = self.store.finish_execution_classified(
            &self.open,
            ExecutionStatus::Failed,
            None,
            Some(error),
            Some(class),
            Utc::now(),
        );
        if let Err(e) = err {
            self.store_err.get_or_insert(e);
        }
        self.closed.push(self.open.clone());
    }
}

/// The raw evidence one adapter error carries, before classification
/// (task 01a1b60c, REQ-AF-01/10): both streams, the exit code, the duration,
/// the driver-journal excerpt and an honest note when the journal is absent.
#[derive(Default)]
struct AgentFailureEvidence {
    message: String,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    hint: Option<&'static str>,
    reported_ms: Option<u64>,
    log_tail: Option<String>,
    log_note: Option<String>,
}

/// Everything the platform observed at execution completion, as fields — the
/// store takes THIS shape and never parses text for the cause.
fn agent_failure_evidence(err: &AdapterError) -> AgentFailureEvidence {
    match err {
        AdapterError::AgentFailure(r) => AgentFailureEvidence {
            message: r.message.clone(),
            exit_code: r.exit_code,
            stdout: r.stdout.clone(),
            stderr: r.stderr.clone(),
            hint: r.hint,
            reported_ms: Some(r.duration_ms),
            log_tail: r.driver_log_tail.clone(),
            log_note: r.driver_log_note.clone(),
        },
        AdapterError::UnknownProvider(name) => AgentFailureEvidence {
            message: format!("unknown agent provider `{name}`"),
            hint: Some("unknown_provider"),
            log_note: Some("процесс не запускался: неизвестный провайдер".into()),
            ..Default::default()
        },
        AdapterError::Io(e) => AgentFailureEvidence {
            message: format!("failed to launch agent process: {e}"),
            hint: if e.kind() == std::io::ErrorKind::NotFound {
                Some("launch_not_found")
            } else {
                None
            },
            log_note: Some("процесс не запустился — журнала драйвера за прогон нет".into()),
            ..Default::default()
        },
        other => AgentFailureEvidence {
            message: other.to_string(),
            log_note: Some(
                "журнал драйвера не приложен: отказ пришёл не от процесса драйвера".into(),
            ),
            ..Default::default()
        },
    }
}

/// The detailed cause and its ground, from code first, then text (REQ-AF-02).
fn agent_failure_class(ev: &AgentFailureEvidence) -> Classified {
    devai_core::agent_failure::classify(
        ev.exit_code,
        &format!("{}\n{}\n{}", ev.message, ev.stderr, ev.stdout),
        ev.hint,
    )
}

/// Fold the observed evidence into the store's input row: bounded tails, the
/// classified cause, the declared threshold/window and the failure moment
/// (REQ-AF-01 AC3, REQ-AF-10 AC4). `tail` is EMPTY when no stream spoke
/// (REQ-AF-01 AC2); the process message rides its own field so the cause is
/// never hidden (REQ-AF-09 AC3). The store's `provider` column is the DRIVER,
/// `runtime` is the LLM-provider (REQ-MS-01 vocabulary).
fn agent_failure_record(
    task: &Task,
    agent: &AgentInstance,
    execution: &RoleExecution,
    now: Timestamp,
    ev: &AgentFailureEvidence,
    classified: &Classified,
    p: &AgentFailurePolicy,
) -> AgentFailureRecord {
    let duration_ms = agent_failure_duration_ms(ev, execution, now);
    AgentFailureRecord {
        id: new_id(),
        task_id: task.id,
        execution_id: Some(execution.id),
        agent_name: agent.name.clone(),
        driver: agent.provider.clone(),
        llm_provider: agent.runtime.clone(),
        model: agent.model.clone(),
        class: classified.class.to_string(),
        exit_code: ev.exit_code,
        duration_ms: Some(duration_ms),
        tail: agent_failure_tail(ev, p.tail_chars),
        output_empty: ev.stdout.trim().is_empty() && ev.stderr.trim().is_empty(),
        driver_log_tail: ev
            .log_tail
            .as_deref()
            .map(|l| crate::adapters::tail_chars(l, p.driver_log_chars)),
        driver_log_note: ev.log_note.clone(),
        message: crate::adapters::tail_chars(&ev.message, p.tail_chars),
        basis: classified.basis.clone(),
        threshold: p.park_threshold as i64,
        window_minutes: p.window_minutes as i64,
        at: now,
    }
}

/// The duration the adapter observed, else the platform's own measurement of
/// the execution (REQ-AF-01 AC3).
fn agent_failure_duration_ms(
    ev: &AgentFailureEvidence,
    execution: &RoleExecution,
    now: Timestamp,
) -> i64 {
    ev.reported_ms
        .unwrap_or_else(|| (now - execution.started_at).num_milliseconds().max(0) as u64) as i64
}

/// The bounded stream excerpt: stderr when it spoke, else stdout — EMPTY when
/// neither did (REQ-AF-01 AC2).
fn agent_failure_tail(ev: &AgentFailureEvidence, limit: usize) -> String {
    let stream = if !ev.stderr.trim().is_empty() {
        ev.stderr.as_str()
    } else {
        ev.stdout.as_str()
    };
    crate::adapters::tail_chars(stream, limit)
}

pub struct Engine<'a> {
    store: &'a Store,
    max_steps: usize,
    /// Default assessment profile for task-less callers: the first profile
    /// of the home applying to `quality-auditor`. Since REQ-SP-103 a TASK's
    /// audit resolves its EFFECTIVE profile per project (base + ratified
    /// overlay) via `effective_profile`; this field stays the no-project
    /// fallback and the slot for an explicit `with_profile` pin.
    profile: Option<Profile>,
    /// Config tree directory recorded at construction (`$DEVAI_CONFIG` or
    /// `<home>/config`): the base of per-task profile resolution
    /// (REQ-SP-103) — resolution never re-reads the ambient environment.
    cfg_dir: PathBuf,
    /// True when a caller pinned the profile explicitly (`with_profile`,
    /// tests, overrides): resolution then stays on the pinned profile and
    /// does not compose the project's overlay.
    profile_explicit: bool,
    /// Directory where the platform executes probes (the project workspace).
    workspace: PathBuf,
    /// Explicit human override of the QA freshness gate: re-audit despite a
    /// fresh CURRENT report. Never set implicitly — the gate only stops.
    force_reaudit: bool,
    /// Declarative response-form repair budget (REQ-FG-05): loaded from the
    /// platform-owned `config/workflow/*.yaml` data, never hardcoded at a
    /// call site. `max_repair_attempts = 0` keeps today's one-shot behavior.
    response_form: ResponseFormPolicy,
    /// Declarative agent-failure visibility (task 01a1b60c, REQ-AF-05/06/10):
    /// parking threshold, anti-spam window and bounded tails from
    /// `config/workflow/agent-failure.yaml`.
    agent_failure: devai_store::config::AgentFailurePolicy,
    /// A present-but-broken failure policy is LOUD at the next stage — the
    /// same held-error discipline as the humanization template.
    agent_failure_config_error: Option<String>,
    /// Declarative humanization template (task 01a1acfe, REQ-HP-04): the
    /// paragraph's volume window, explanation slots, register and detector
    /// thresholds — `config/workflow/humanize.yaml`, loaded once per run,
    /// handed to the gate and to the role prompt as data.
    humanize: HumanizePolicy,
    /// A present-but-broken humanization template is LOUD at the next stage
    /// (same held-error discipline as the delivery table): `Engine::new`
    /// stays infallible, `run_stage` refuses to proceed on config the
    /// operator can still fix — the factory default never masquerades as
    /// the project's declared template (REQ-HP-04 AC2).
    humanize_config_error: Option<String>,
    /// Declarative task-name template (task 01a1ad1d, REQ-TN-05): the
    /// field name, volume window and one-line rule of the human signboard —
    /// `config/workflow/task-name.yaml`, loaded once per run, handed to the
    /// gate and to the analyst prompt as data.
    task_name: TaskNamePolicy,
    /// A present-but-broken name template is LOUD at the next stage — the
    /// same held-error discipline as the humanization template (a typo'd
    /// key must never degrade into the factory policy while the YAML on
    /// disk claims otherwise).
    task_name_config_error: Option<String>,
    /// REWORK-context delivery table (R-001): which recorded decision events
    /// feed which role. Platform workflow data, loaded from
    /// `config/workflow/rework-context.yaml`; a home without it falls back
    /// to the embedded factory bytes — the same table, never a code copy.
    rework: Vec<ReworkPolicy>,
    /// A present-but-broken delivery table is LOUD at the next stage run,
    /// not silent and not fatal at construction: the message is held here
    /// (Engine::new stays infallible, as every caller assumes) and raised
    /// in `run_stage` before any prompt is built.
    rework_config_error: Option<String>,
    /// The PROCESS DECLARATION (REQ-AR-09/11): which state is executed by
    /// which role, which outcomes exist, which brakes park the task. Loaded
    /// once per run from `config/workflow/process.yaml` — the engine asks the
    /// declaration «who runs this state», it does not keep a second copy.
    process: devai_store::config::ProcessPolicy,
    /// A present-but-broken/foreign-version declaration is LOUD at the next
    /// advance (REQ-AR-16: never silent work under unknown rules).
    process_config_error: Option<String>,
    /// The TOKEN CONTROL policy (task 01a1b851, REQ-USG-04/05): the three
    /// declarative budgets and the model price table —
    /// `config/workflow/usage.yaml`, loaded once per run. The budget check
    /// before a stage and the cost of a spend row read THIS one value, so the
    /// numbers the operator edits are the numbers the platform enforces.
    usage: UsagePolicy,
    /// A present-but-broken budget/price declaration is LOUD at the next
    /// stage: a typo must never degrade into a silently disabled limit
    /// (REQ-USG-04 AC5).
    usage_config_error: Option<String>,
    /// The execution row a DETACHED runner already opened (REQ-AR-08): the
    /// engine adopts it instead of opening a second RUNNING row, so the
    /// caller's handle points at the very row this process drives. Consumed
    /// by the FIRST stage; later stages of the chain open their own rows.
    adopted: std::cell::RefCell<Option<RoleExecution>>,
    /// The run number every row of this chain carries (REQ-AR-04/07).
    run_id: Option<Id>,
    /// Session of the task's PREVIOUS run this chain CONTINUES (the
    /// «продолжить» door). Consumed by the FIRST stage, like `adopted`: the
    /// role opens that conversation instead of starting a new one.
    resume_session: Option<String>,
}

impl<'a> Engine<'a> {
    /// Engine bound to a store; the profile comes from `$DEVAI_CONFIG`
    /// (a config tree rooted at an explicit `devai init --config` dir) or
    /// `<home>/config`, and probes run in the current working directory.
    pub fn new(store: &'a Store) -> Self {
        let cfg_dir = std::env::var_os("DEVAI_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| store.root().join("config"));
        let profiles =
            devai_store::config::load_profiles(&cfg_dir.join("evaluation")).unwrap_or_default();
        let profile = profiles
            .into_iter()
            .find(|p| p.applies_to_roles.iter().any(|r| r == "quality-auditor"));
        // Same loud-degrade discipline as profiles: an unreadable or invalid
        // form-loop config falls back to the declared default (2) rather than
        // silently zeroing the budget; `devai init` already validates it at
        // seed time (seed.rs), so this fallback only shields a broken manual
        // edit from taking the whole engine down.
        let response_form =
            devai_store::config::load_response_form_policy(&cfg_dir.join("workflow"))
                .unwrap_or_default();
        // Agent-failure policy (task 01a1b60c). Absent file/dir => factory
        // defaults; present-but-broken => held and raised loudly at the next
        // stage, never a silently disabled threshold/window.
        let mut agent_failure_config_error = None;
        let agent_failure =
            match devai_store::config::load_agent_failure_policy(&cfg_dir.join("workflow")) {
                Ok(policy) => policy,
                Err(e) => {
                    agent_failure_config_error = Some(e.to_string());
                    devai_store::config::AgentFailurePolicy::default()
                }
            };
        // Humanization template (REQ-HP-04). Absent file/dir => the embedded
        // factory bytes (`Default` — the same values `humanize.yaml`
        // declares). Present-but-broken => the error is HELD and raised
        // loudly at the next stage: a typo'd threshold must never degrade
        // into a silent factory policy while the YAML on disk claims
        // otherwise (loud-degrade discipline of the delivery table).
        let mut humanize_config_error = None;
        let humanize = match devai_store::config::load_humanize_policy(&cfg_dir.join("workflow")) {
            Ok(policy) => policy,
            Err(e) => {
                humanize_config_error = Some(e.to_string());
                devai_store::config::HumanizePolicy::default()
            }
        };
        // Task-name template (REQ-TN-05). The same loud-degrade discipline:
        // absent file => the embedded factory bytes; present-but-broken =>
        // the error is HELD and raised loudly at the next stage.
        let mut task_name_config_error = None;
        let task_name = match devai_store::config::load_task_name_policy(&cfg_dir.join("workflow"))
        {
            Ok(policy) => policy,
            Err(e) => {
                task_name_config_error = Some(e.to_string());
                TaskNamePolicy::default()
            }
        };
        // REWORK delivery table. Unlike the form budget, the table cannot
        // degrade quietly — a silently empty table would disable delivery
        // while the YAML on disk claims otherwise. Absent file/dir =>
        // embedded factory bytes (R-007); present-but-broken => the error
        // is HELD and raised loudly at the next stage that could deliver.
        let mut rework_config_error = None;
        let rework = match devai_store::config::load_rework_policies(&cfg_dir.join("workflow")) {
            Ok(policies) if policies.is_empty() => devai_store::config::factory_rework_policies(),
            Ok(policies) => policies,
            Err(e) => {
                rework_config_error = Some(e.to_string());
                Vec::new()
            }
        };
        // PROCESS DECLARATION (REQ-AR-09/11/16): the state-executor map and
        // the brakes are DATA. Loaded here once; a broken or foreign-version
        // declaration is held and raised before any stage starts.
        let (process, process_config_error) =
            match devai_store::config::load_process_policy(&cfg_dir.join("workflow")) {
                Ok(p) => (p, None),
                Err(e) => (
                    devai_store::config::factory_process_policy().unwrap(),
                    Some(e.to_string()),
                ),
            };
        let workspace = std::env::current_dir().unwrap_or_else(|_| store.root().to_path_buf());
        // TOKEN CONTROL (REQ-USG-04/05). Absent file/dir => the factory
        // budgets and an empty price table; present-but-broken => the error is
        // HELD and raised before the next stage — a typo'd budget never
        // becomes a silently disabled limit.
        let mut usage_config_error = None;
        let usage = match devai_store::config::load_usage_policy(&cfg_dir.join("workflow")) {
            Ok(policy) => policy,
            Err(e) => {
                usage_config_error = Some(e.to_string());
                UsagePolicy::default()
            }
        };
        Engine {
            store,
            max_steps: DEFAULT_MAX_STEPS,
            profile,
            cfg_dir,
            profile_explicit: false,
            workspace,
            force_reaudit: false,
            response_form,
            agent_failure,
            agent_failure_config_error,
            humanize,
            humanize_config_error,
            task_name,
            task_name_config_error,
            rework,
            rework_config_error,
            process,
            process_config_error,
            usage,
            usage_config_error,
            adopted: std::cell::RefCell::new(None),
            run_id: None,
            resume_session: None,
        }
    }

    /// Carry the execution row a detached runner opened, and the run number
    /// of the chain (REQ-AR-04/08). The engine then DRIVES that row instead
    /// of opening its own — one owner, one row, one handle.
    pub fn with_adopted_execution(mut self, execution: RoleExecution) -> Self {
        self.run_id = execution.run_id.or(self.run_id);
        self.adopted = std::cell::RefCell::new(Some(execution));
        self
    }

    /// Stamp `run_id` on every row this engine opens (a supervisor minted
    /// the run number before spawning).
    pub fn with_run_id(mut self, run_id: Id) -> Self {
        self.run_id = Some(run_id);
        self
    }

    /// Override the probe workspace (tests, monorepo subdirs).
    pub fn with_workspace(mut self, workspace: impl Into<PathBuf>) -> Self {
        self.workspace = workspace.into();
        self
    }

    /// Override the per-run budget of role executions (default
    /// [`DEFAULT_MAX_STEPS`]).
    pub fn with_max_steps(mut self, max_steps: usize) -> Self {
        self.max_steps = max_steps;
        self
    }

    /// Provide the profile explicitly instead of loading it from the home.
    pub fn with_profile(mut self, profile: Profile) -> Self {
        self.profile = Some(profile);
        self.profile_explicit = true;
        self
    }

    /// Override the declarative form-repair budget (tests; the production
    /// value comes from `config/workflow/response-form-loop.yaml`).
    /// The session of the task's PREVIOUS run that this run CONTINUES (the
    /// «продолжить» door): the stage is driven as usual, but the role process
    /// opens that conversation instead of a new one.
    pub fn with_resume_session(mut self, session: impl Into<String>) -> Self {
        self.resume_session = Some(session.into());
        self
    }

    pub fn with_max_repair_attempts(mut self, max_repair_attempts: u32) -> Self {
        self.response_form.max_repair_attempts = max_repair_attempts;
        self
    }

    /// Provide the humanization template explicitly (tests; the production
    /// value comes from `config/workflow/humanize.yaml`, falling back to the
    /// embedded factory bytes). Replacing it clears any held load error —
    /// the caller has just supplied a valid template.
    pub fn with_humanize_policy(mut self, humanize: HumanizePolicy) -> Self {
        self.humanize = humanize;
        self.humanize_config_error = None;
        self
    }

    /// Re-read the humanization template from an explicit `workflow/`
    /// directory, applying the exact resolution of `new` (declared file wins,
    /// absence => factory bytes, present-but-broken => HELD loud error).
    /// Deterministic test seam for config-resolution proofs (the delivery
    /// table precedent) — including REQ-HP-04 AC1: a project editing the
    /// volume window in the YAML changes the gate WITHOUT a code change.
    pub fn with_humanize_config_dir(mut self, dir: &std::path::Path) -> Self {
        match devai_store::config::load_humanize_policy(dir) {
            Ok(policy) => {
                self.humanize = policy;
                self.humanize_config_error = None;
            }
            Err(e) => {
                self.humanize = HumanizePolicy::default();
                self.humanize_config_error = Some(e.to_string());
            }
        }
        self
    }

    /// Provide the token-control policy explicitly (tests; the production
    /// value comes from `config/workflow/usage.yaml`, falling back to the
    /// factory budgets). Replacing it clears any held load error.
    pub fn with_usage_policy(mut self, usage: UsagePolicy) -> Self {
        self.usage = usage;
        self.usage_config_error = None;
        self
    }

    /// Re-read the token-control policy from an explicit `workflow/`
    /// directory, applying the exact resolution of `new`. Deterministic test
    /// seam for the config-resolution proof (REQ-USG-04 AC4: an edited budget
    /// applies to the NEXT check without a rebuild).
    pub fn with_usage_config_dir(mut self, dir: &std::path::Path) -> Self {
        match devai_store::config::load_usage_policy(dir) {
            Ok(policy) => {
                self.usage = policy;
                self.usage_config_error = None;
            }
            Err(e) => {
                self.usage = UsagePolicy::default();
                self.usage_config_error = Some(e.to_string());
            }
        }
        self
    }

    /// Provide the REWORK delivery table explicitly (tests; the production
    /// value comes from `config/workflow/rework-context.yaml`, falling back
    /// to the embedded factory bytes). Replacing the table also clears any
    /// held load error — the caller has just supplied a valid table.
    pub fn with_rework_policy(mut self, rework: Vec<ReworkPolicy>) -> Self {
        self.rework = rework;
        self.rework_config_error = None;
        self
    }

    /// Re-read the delivery table from an explicit `workflow/` directory,
    /// applying the exact resolution of `new` (files if declared, factory
    /// bytes if the directory or file is absent, HELD loud error if present
    /// but malformed). Deterministic test seam — so a proof about config
    /// resolution never depends on a stray `DEVAI_CONFIG` in the ambient
    /// environment.
    pub fn with_rework_config_dir(mut self, dir: &std::path::Path) -> Self {
        match devai_store::config::load_rework_policies(dir) {
            Ok(policies) if policies.is_empty() => {
                self.rework = devai_store::config::factory_rework_policies();
                self.rework_config_error = None;
            }
            Ok(policies) => {
                self.rework = policies;
                self.rework_config_error = None;
            }
            Err(e) => {
                self.rework = Vec::new();
                self.rework_config_error = Some(e.to_string());
            }
        }
        self
    }

    /// Explicit human decision to re-audit an unchanged workspace. The flag
    /// persists an override record (decision + event) — it is never implied.
    pub fn with_force_reaudit(mut self, force: bool) -> Self {
        self.force_reaudit = force;
        self
    }

    /// The workspace revision a NEW execution would be bound to, computed
    /// platform-side right now against the MAIN workspace: git HEAD +
    /// dirty-tree digest, the loaded evaluation profile `name@version`, and
    /// every current role definition `slug@version` from the store.
    pub fn current_revision(&self) -> RuntimeResult<WorkspaceRevision> {
        self.revision_at(&self.workspace, self.profile.as_ref())
    }

    /// Revision computed against an explicit directory (same four
    /// components); the engine binds an execution to the revision of the
    /// workspace that execution actually evaluates. The profile component is
    /// the EFFECTIVE profile resolved for the bound task (REQ-SP-103), not
    /// a re-derived default.
    fn revision_at(
        &self,
        workspace: &Path,
        profile: Option<&Profile>,
    ) -> RuntimeResult<WorkspaceRevision> {
        let roles = self.current_roles()?;
        Ok(crate::revision::compute(workspace, profile, &roles))
    }

    /// The effective assessment profile of one task (REQ-SP-103/106): the
    /// factory base composed with the project's RATIFIED overlay delta,
    /// keyed by projects.id. An explicitly pinned profile (tests, overrides)
    /// bypasses resolution. A present-but-broken overlay is a LOUD error:
    /// judging a project under silently different rules is exactly what the
    /// human ratification gate forbids, so the stage refuses to run.
    /// Public because the layer view (C4 `devai profile show` surface) and
    /// verification both read the SAME resolution the stages bind to — one
    /// source of truth, never a second derivation.
    pub fn effective_profile(&self, task: &Task) -> RuntimeResult<(Option<Profile>, Vec<String>)> {
        let (p, w, _ratified) = self.effective_profile_anchors(task)?;
        Ok((p, w))
    }

    /// `effective_profile` PLUS the ratified-anchor map of this resolution
    /// (target_id -> decision that keeps it in force). The QA assembly stores
    /// that map into the human form (OQ-QH-2 «якоря/ратифицированное»), so
    /// the anchor list is a fact decided with the profile — never guessed by
    /// a reader from the plain profile text.
    pub fn effective_profile_anchors(
        &self,
        task: &Task,
    ) -> RuntimeResult<(
        Option<Profile>,
        Vec<String>,
        std::collections::BTreeMap<String, crate::human_view::Ratified>,
    )> {
        if self.profile_explicit {
            return Ok((self.profile.clone(), Vec::new(), Default::default()));
        }
        let pid = task.project_id.map(|i| i.to_string());
        let r = devai_store::config::resolve_effective_profile(
            self.store,
            &self.cfg_dir,
            pid.as_deref(),
        )?;
        let ratified = r
            .ratified
            .into_iter()
            .map(|(target, (decision_id, actor))| {
                (target, crate::human_view::Ratified { decision_id, actor })
            })
            .collect();
        Ok((r.profile, r.warnings, ratified))
    }

    /// The workspace a stage of THIS task evaluates against: the task's
    /// platform-created worktree once that branch is live with its directory
    /// present (REQ-WT-03 — gates and mechanical probes must measure the code
    /// the writing agent actually changed, not the user's main checkout), the
    /// main checkout before any writing stage ran. The freshness gate
    /// recomputes on the SAME basis an audit bound itself to, so isolation
    /// never silently breaks the current-contract comparison.
    fn eval_workspace(&self, task: &Task) -> PathBuf {
        let dir = worktree::path_for(self.store.root(), task.id);
        if worktree::has_branch(&self.workspace, task.id) && dir.is_dir() {
            dir
        } else {
            self.workspace.clone()
        }
    }

    /// Platform-declared run-artifact directory for one execution
    /// (`DEVAI_HOME/evidence/<task>/<execution>`, REQ-WT-05 AC1).
    fn evidence_dir(&self, task_id: Id, execution_id: Id) -> PathBuf {
        self.store
            .root()
            .join(EVIDENCE_SUBDIR)
            .join(task_id.to_string())
            .join(execution_id.to_string())
    }

    /// Latest stored version per role slug, as sorted `slug@version` — the
    /// role configuration in force for new executions.
    pub fn current_roles(&self) -> RuntimeResult<Vec<String>> {
        let mut latest: std::collections::BTreeMap<String, u32> = Default::default();
        for r in self.store.list_roles()? {
            let e = latest.entry(r.slug).or_insert(0);
            if r.version > *e {
                *e = r.version;
            }
        }
        Ok(latest
            .iter()
            .map(|(slug, v)| format!("{slug}@{v}"))
            .collect())
    }

    /// Advance the task through every autonomous stage until a human gate,
    /// hold or terminal state. `agent_name` selects the `AgentInstance`
    /// (builtin fallbacks: `mock`, `claude`); an EMPTY name means «no
    /// explicit agent» — the agent of the active model bundle runs, or the
    /// run refuses typed (REQ-MS-04).
    pub fn advance(
        &self,
        task_ref: &str,
        agent_name: &str,
        actor: &str,
    ) -> RuntimeResult<RunReport> {
        // REQ-AR-16: a broken/foreign-version declaration stops here, loudly
        // and before any row or prompt: the platform never runs a home under
        // rules it cannot read.
        if let Some(err) = &self.process_config_error {
            return Err(RuntimeError::Process(err.clone()));
        }
        let mut steps = Vec::new();
        loop {
            let task = self.store.resolve_task(task_ref)?;

            // DRAFT -> ANALYSIS is bookkeeping, not a role execution.
            if task.state == TaskState::Draft {
                let m = workflow::start(&self.process, &task, actor, Utc::now())?;
                self.store.commit(task.lock_version, &m)?;
                continue;
            }

            // REQ-AR-11: «запуск производен от состояния» — WHO executes the
            // state is the declaration's answer, not a second stage map in
            // code. The artifact kind each stage publishes is stage semantics
            // (REQ-AR-17), so it stays beside the role it belongs to — and the
            // declaration is cross-checked against it at init.
            let Some(role_slug) = self.process.role_for(task.state.as_str()) else {
                // No declared role for this state: a human gate, a hold or a
                // terminal state — the platform launches nothing (REQ-AR-11
                // AC2) and the caller learns where the task stands.
                return Ok(match task.state {
                    TaskState::Approval => self.report(&task, steps, Gate::WaitingApproval),
                    TaskState::Accepted | TaskState::Cancelled => {
                        self.report(&task, steps, Gate::Terminal(task.state))
                    }
                    s => self.report(&task, steps, Gate::Hold(s)),
                });
            };
            let role_slug = role_slug.to_string();
            let Some(kind) = workflow::stage_artifact_kind(task.state) else {
                return Err(RuntimeError::Process(format!(
                    "state {} is declared as executed by role `{role_slug}`, but the platform has \
                     no stage artifact for it — the declaration and the stage semantics disagree",
                    task.state.as_str()
                )));
            };

            if steps.len() >= self.max_steps {
                return Err(RuntimeError::StepLimit(self.max_steps, task.state.as_str()));
            }

            // REQ-SP-103 + R6 (pf/io-churn): resolve the task's effective
            // profile ONCE per stage iteration and pass the result down.
            // The QA freshness gate and the stage execution used to run
            // two full reads+parses of the config tree for one stage; both
            // now consume this single resolution — one source of truth for
            // freshness AND for judgement.
            let (profile, binding_warnings, ratified_anchors) =
                self.effective_profile_anchors(&task)?;

            // QA freshness gate (REQ-005): BEFORE launching any auditor run,
            // compare the freshly computed workspace revision with the one
            // embedded in the CURRENT quality report. If the workspace is
            // provably unchanged, the report is still valid — STOP and ask
            // for an explicit human decision instead of silently re-running
            // the auditor (the 2026-11-01/02 double-audit dogfood failure).
            // An unbound report (@1..@3, or a non-git workspace) can never be
            // proven fresh: the gate is inert and the audit proceeds.
            if kind == ArtifactKind::QualityReport {
                if let Some((report, revision)) =
                    self.fresh_bound_report(&task, profile.as_ref())?
                {
                    if self.force_reaudit {
                        // Explicit human override: honor it, persist the
                        // decision + event so the re-audit is attributable.
                        self.store.record_decision(&Decision {
                            id: new_id(),
                            task_id: task.id,
                            kind: "qa_reaudit_override".into(),
                            verdict: Verdict::Approved,
                            actor: actor.to_string(),
                            rationale: Some(format!("workspace is fresh for quality-report v{}; explicit --force-reaudit", report.seq)),
                            refs: vec![report.id.to_string()],
                            created_at: Utc::now(),
                            payload: serde_json::Value::Null,
                        })?;
                        self.store.insert_event(
                            Some(task.id),
                            event_kind::QA_REAUDIT_FORCED,
                            actor,
                            serde_json::json!({
                                "current_report": report.id.to_string(),
                                "report_seq": report.seq,
                                "workspace_revision": revision,
                            }),
                        )?;
                    } else {
                        self.store.insert_event(
                            Some(task.id),
                            event_kind::QA_FRESH_AWAITING_DECISION,
                            actor,
                            serde_json::json!({
                                "current_report": report.id.to_string(),
                                "report_seq": report.seq,
                                "workspace_revision": revision,
                                "ask": "accept/return the fresh report, or re-audit explicitly (--force-reaudit)",
                            }),
                        )?;
                        return Ok(self.report(&task, steps, Gate::ReportFresh));
                    }
                }
            }

            let step = match self.run_stage(
                &task,
                &role_slug,
                kind,
                agent_name,
                actor,
                profile,
                binding_warnings,
                ratified_anchors,
            )? {
                StageResult::Stepped(step) => step,
                StageResult::Escalated => {
                    // The form loop exhausted: the task is parked in
                    // WAITING_FOR_INPUT on a blocking question carrying the
                    // full violation list (OQ-FG-08). No step, no artifact —
                    // the run stops LOUDLY at the question, not silently at a
                    // FAILED marker.
                    let task = self.store.resolve_task(task_ref)?;
                    return Ok(self.report(&task, steps, Gate::Hold(task.state)));
                }
            };
            let gated = step.artifact_kind == ArtifactKind::QualityReport;
            steps.push(step);
            if gated {
                // The auditor has reported; acceptance belongs to a human.
                let task = self.store.resolve_task(task_ref)?;
                return Ok(self.report(&task, steps, Gate::WaitingAccept));
            }
        }
    }

    fn report(&self, task: &Task, steps: Vec<StepOutcome>, gate: Gate) -> RunReport {
        RunReport {
            task_id: task.id,
            now: task.state,
            steps,
            gate,
        }
    }

    /// Returns `Some((current_report_artifact, embedded_revision))` when the
    /// CURRENT quality report is bound to a comparable workspace revision
    /// that EQUALS the one recomputed right now — i.e. the report is FRESH
    /// and the auditor must not silently re-run. `None` means "run the audit":
    /// no current report (first QA), an unbound report (@1..@3, whose findings
    /// are bound to no recorded state), a non-comparable revision (no git), or
    /// a genuine mismatch. Freshness requires ALL FOUR components to match
    /// (A-002): a profile or role version bump alone is stale, forcing re-audit.
    /// `profile` is the CALLER's single resolution of the task's effective
    /// profile for this stage (R6): freshness must be computed against the
    /// SAME ruleset the stage will run under, and the config tree is read
    /// once per stage, not once per consumer.
    fn fresh_bound_report(
        &self,
        task: &Task,
        profile: Option<&Profile>,
    ) -> RuntimeResult<Option<(Artifact, WorkspaceRevision)>> {
        let artifacts = self.store.artifacts(task.id)?;
        // Selection by status=CURRENT alone (REQ-005): schema v3 keeps at
        // most one CURRENT per (task_id, kind) — DB-pinned — so the filter
        // is already single-valued; the `max_by_key(seq)` is a defensive
        // belt for legacy-shape slices, not a UI-side workaround.
        let Some(report) = artifacts
            .iter()
            .filter(|a| {
                a.kind == ArtifactKind::QualityReport && a.status == ArtifactStatus::Current
            })
            .max_by_key(|a| a.seq)
            .cloned()
        else {
            return Ok(None);
        };
        let body = self.store.read_artifact_body(&report)?;
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return Ok(None);
        };
        let Some(embedded) = value.get("workspace_revision").cloned() else {
            return Ok(None); // unbound (pre-@4) report: freshness cannot be claimed
        };
        let Ok(bound) = serde_json::from_value::<WorkspaceRevision>(embedded) else {
            return Ok(None);
        };
        if !bound.is_comparable() {
            return Ok(None); // no git HEAD/digest: never report fresh
        }
        // R6: no second resolution here — the caller's single per-stage
        // effective profile is the freshness basis, identical to what the
        // stage execution will run under.
        let fresh = self.revision_at(&self.eval_workspace(task), profile)?;
        if fresh == bound {
            Ok(Some((report, bound)))
        } else {
            Ok(None)
        }
    }

    /// Persist ONE observed agent failure and, at the declared threshold,
    /// park the task (task 01a1b60c, REQ-AF-01/05/06/10). The counter,
    /// window boundary and conditional `agent.failed` event land in the
    /// store's single transaction; the parking question is a normal
    /// workflow mutation on top of it. A below-threshold failure leaves the
    /// task where it is — visible in progress, not parked (REQ-AF-05 AC3).
    fn note_agent_failure(
        &self,
        task: &Task,
        agent: &AgentInstance,
        execution: &RoleExecution,
        err: &AdapterError,
        actor: &str,
    ) -> Result<(), RuntimeError> {
        let ev = agent_failure_evidence(err);
        let now = Utc::now();
        let classified = agent_failure_class(&ev);
        let rec = agent_failure_record(
            task,
            agent,
            execution,
            now,
            &ev,
            &classified,
            &self.agent_failure,
        );
        let recorded = self.store.record_agent_failure(&rec)?;
        if recorded.series_count < self.agent_failure.park_threshold as i64 {
            return Ok(());
        }
        self.park_agent_failure(task, agent, &rec, classified.class, &recorded, actor)
    }

    /// At (or over) the threshold park the task — unless it is already in a
    /// hold/terminal state, where no further run can be started anyway. The
    /// question is a normal workflow mutation on top of the recorded fact: it
    /// gives no FAILED verdict and passes no gate (REQ-AF-05 AC4/AC6).
    fn park_agent_failure(
        &self,
        task: &Task,
        agent: &AgentInstance,
        rec: &AgentFailureRecord,
        class: &'static str,
        recorded: &AgentFailureRecorded,
        actor: &str,
    ) -> Result<(), RuntimeError> {
        let current = self.store.get_task(&task.id.to_string())?;
        if current.state.is_hold() || current.state.is_terminal() {
            return Ok(());
        }
        let m = workflow::park_agent_failure(
            &self.process,
            &current,
            new_id(),
            workflow::AgentFailureParking {
                agent: &agent.name,
                class,
                series_count: recorded.series_count,
                threshold: self.agent_failure.park_threshold as i64,
                first_at: recorded.first_at,
                last_at: recorded.last_at,
                tail: &rec.tail,
                action: devai_core::agent_failure::action(class),
                execution_id: rec.execution_id,
            },
            actor,
            rec.at,
        )?;
        self.store.commit(current.lock_version, &m)?;
        self.store
            .mark_agent_failure_parked(task.id, &agent.name, rec.at)?;
        Ok(())
    }

    /// Run exactly one stage end-to-end: guard, execute (through the
    /// adapter-owned form loop, this engine hosting one execution row per
    /// attempt), publish, commit. `StageResult::Escalated` is returned when
    /// the loop exhausted its budget: the task is then parked in
    /// WAITING_FOR_INPUT on a blocking question (OQ-FG-08), no artifact and
    /// no step were produced.
    /// `profile`/`binding_warnings` are the caller's SINGLE effective-
    /// profile resolution for this stage (R6) — run_stage never re-reads
    /// the config tree itself.
    fn run_stage(
        &self,
        task: &Task,
        role_slug: &str,
        kind: ArtifactKind,
        agent_name: &str,
        actor: &str,
        profile: Option<Profile>,
        binding_warnings: Vec<String>,
        ratified_anchors: std::collections::BTreeMap<String, crate::human_view::Ratified>,
    ) -> RuntimeResult<StageResult> {
        // Sovereignty check first: the role may only run in this stage — the
        // DECLARATION names the executor of the state, there is no code-side
        // role/stage table to overrule it (REQ-AR-09 AC1, rework R1).
        workflow::check_execution_allowed(&self.process, role_slug, task)?;

        let role = self
            .store
            .get_role(role_slug)?
            .ok_or_else(|| RuntimeError::MissingRole(role_slug.to_string()))?;
        let agent = self.resolve_agent(agent_name)?;

        let artifacts = self.store.artifacts(task.id)?;
        // Status-only selection, single-valued since schema v3 (REQ-005);
        // the seq tie-break below is the same defensive belt as in
        // `fresh_bound_report` — never a substitute for the domain invariant.
        let spec = artifacts
            .iter()
            .filter(|a| {
                a.kind == ArtifactKind::RequirementsSpec && a.status == ArtifactStatus::Current
            })
            .max_by_key(|a| a.seq)
            .cloned();

        // Stage inputs come from CURRENT artifacts only — stale versions are
        // never fed to a role.
        let mut input_arts: Vec<Artifact> = Vec::new();
        match kind {
            ArtifactKind::RequirementsSpec => {}
            ArtifactKind::ReviewReport | ArtifactKind::ImplementationReport => {
                input_arts.push(
                    spec.as_ref()
                        .ok_or(RuntimeError::MissingArtifact("REQUIREMENTS_SPEC"))?
                        .clone(),
                );
            }
            ArtifactKind::QualityReport => {
                input_arts.push(
                    spec.as_ref()
                        .ok_or(RuntimeError::MissingArtifact("REQUIREMENTS_SPEC"))?
                        .clone(),
                );
                if let Some(rep) = artifacts
                    .iter()
                    .filter(|a| {
                        a.kind == ArtifactKind::ImplementationReport
                            && a.status == ArtifactStatus::Current
                    })
                    .max_by_key(|a| a.seq)
                {
                    input_arts.push(rep.clone());
                }
            }
            // invariant: an empty input list is correct for the remaining
            // ArtifactKinds (ProjectProfile, ImplementationPlan, Patch,
            // TestReport, DecisionRecord, Other) — none of them is a
            // stage-output of the workflow run loop, and the workflow
            // guard above (`check_execution_allowed`) admits only stage
            // roles here. Should a non-stage kind ever reach this match,
            // the role still receives its context from `role.instructions`
            // (below); artifact inputs are simply undefined for it, so an
            // empty `input_arts` is harmless, not a silent bug.
            _ => {}
        }
        let mut inputs: Vec<(String, String)> = input_arts
            .iter()
            .map(|a| -> RuntimeResult<(String, String)> {
                Ok((format!("{} v{}", a.kind.as_str(), a.seq), self.content(a)?))
            })
            .collect::<RuntimeResult<_>>()?;

        let is_qa = kind == ArtifactKind::QualityReport;
        // REQ-QAD-001/002 + ratified OQ-RAT-1 (decision of 03.11, actor guerrero):
        // the human's recorded decisions reach EVERY post-approve role, not only
        // the auditor — an implementer who never sees the ratified OQ resolution
        // re-implements the rejected alternative (precedents 01a1a0b5-0fcf,
        // 01a1a2cb-cbba). Stored rows verbatim via `list_decisions`; every
        // decision of the task is included (OQ-A — the verdict field tells the
        // reader which was an approval). Section order stays fixed and
        // deterministic: spec → impl-report → decisions → mechanical evidence
        // (REQ-QAD-002).
        inputs.push((
            "APPROVED_DECISIONS (all stored human decisions for this task, reproduced verbatim; approve rationales are the ratified resolutions of the spec's open questions)".to_string(),
            decisions_prompt_text(&self.store.list_decisions(task.id)?),
        ));
        // Ответы человека из прошлых кругов — ТОЖЕ данные, а не контекст круга:
        // без них роль спрашивает заново то, на что уже ответили, и задача
        // упирается в предел попыток вместо движения вперёд.
        let answered = self.store.list_questions(task.id)?;
        if answered
            .iter()
            .any(|q| q.status == devai_core::types::QuestionStatus::Answered)
        {
            inputs.push((
                "HUMAN_ANSWERS (questions answered by the operator in earlier rounds, reproduced verbatim; these are SETTLED and count as part of the statement — judge them together with it, build on them, and never ask the same thing again)".to_string(),
                answers_prompt_text(&answered),
            ));
        }
        // REWORK CONTEXT (R-001..R-008): the platform assembles the quoted
        // rejection context for this role from the append-only record,
        // following the declarative table — role YAML never learns it.
        // `Ok(None)` => NO section is added (a first-run prompt stays
        // byte-identical); a broken delivery table fails loudly HERE, never
        // masquerades as "nothing to deliver".
        if let Some(err) = &self.agent_failure_config_error {
            return Err(RuntimeError::Store(StoreError::Config(err.clone())));
        }
        if let Some(err) = &self.rework_config_error {
            return Err(RuntimeError::Store(StoreError::Config(err.clone())));
        }
        // REQ-HP-04 AC2: a broken humanization template stops the stage
        // LOUDLY — the factory default never silently replaces what the
        // project's `humanize.yaml` declares.
        if let Some(err) = &self.humanize_config_error {
            return Err(RuntimeError::Store(StoreError::Config(err.clone())));
        }
        // REQ-TN-05 AC2: a broken task-name template stops the stage
        // LOUDLY — the factory window never silently replaces what the
        // project's `task-name.yaml` declares.
        if let Some(err) = &self.task_name_config_error {
            return Err(RuntimeError::Store(StoreError::Config(err.clone())));
        }
        // REQ-USG-04 AC5: a broken budget/price declaration stops the stage
        // LOUDLY — a typo never degrades into a silently disabled limit.
        if let Some(err) = &self.usage_config_error {
            return Err(RuntimeError::Store(StoreError::Config(err.clone())));
        }
        if let Some(section) =
            crate::context::rework_context(self.store, task, role_slug, &self.rework)?
        {
            inputs.push((crate::context::REWORK_CONTEXT_LABEL.to_string(), section));
        }
        // REQ-SP-103: the stage is bound to the task's project EFFECTIVE
        // profile — factory base composed with the ratified overlay delta
        // (keyed by projects.id) — carried in as the caller's single
        // resolution (R6). The SAME profile feeds the workspace revision
        // below and the QA assembly, so freshness and judgement read one
        // ruleset, never the ambient first-match of the past.
        // QA stage: the platform runs the profile's probes FIRST, so the
        // auditor sees real mechanical evidence and cannot invent any.
        let eval_run = if is_qa {
            let profile = profile.as_ref().ok_or_else(|| {
                RuntimeError::MissingProfile(self.cfg_dir.join("evaluation").display().to_string())
            })?;
            // REQ-WT-03: probes measure the task's evaluation workspace —
            // the isolation worktree once one is live for this task.
            let mut run = evaluation::execute(profile, &self.eval_workspace(task));
            if !binding_warnings.is_empty() {
                // REQ-SP-106: the delta loader ANNOUNCES the items it
                // dropped (no valid ratification) and base-divergence
                // signals — platform-side facts the auditor must see;
                // never a silent narrowing of the ruleset.
                run.evidence_text.push_str(&format!(
                    "\nOVERLAY LOADER ANNOUNCEMENTS (cross-check, not probe results): {}",
                    binding_warnings.join("; ")
                ));
            }
            inputs.push((
                "MECHANICAL_EVIDENCE (platform-run probes; rubric scores are yours to confirm)"
                    .to_string(),
                run.evidence_text.clone(),
            ));
            Some(run)
        } else {
            None
        };

        // In QA the AGENT answers in assessment shape; the quality report
        // artifact is assembled by the platform afterwards.
        let contract_schema: Option<String> = if is_qa {
            Some(
                self.store
                    .get_contract(ASSESSMENT_CONTRACT.0, ASSESSMENT_CONTRACT.1)?
                    .ok_or_else(|| {
                        RuntimeError::MissingContract(
                            ASSESSMENT_CONTRACT.0.into(),
                            ASSESSMENT_CONTRACT.1,
                        )
                    })?,
            )
        } else {
            // A declared-but-unloadable contract is an error, not a silent
            // "no schema": corruption must not masquerade as absence.
            match role.output_contract.as_ref() {
                Some(c) => self.store.get_contract(&c.name, c.version)?,
                None => None,
            }
        };

        // ФОРМА ДО ЗАПУСКА (16.11): контракт, в котором объект объявлен без
        // свойств, — сломанный источник формы, а не строгость. Такой контракт
        // отвергает ответы роли за то, чего ей не объявили, и цикл переспроса
        // жжёт запуски впустую. Поэтому он останавливает стадию ДО модели.
        if let Some(schema) = contract_schema.as_deref() {
            let parsed: serde_json::Value = serde_json::from_str(schema)
                .map_err(|e| RuntimeError::ReportShape(format!("контракт не JSON: {e}")))?;
            let ugly = devai_core::contract_shape::under_specified_paths(&parsed);
            if !ugly.is_empty() {
                return Err(RuntimeError::ReportShape(format!(
                    "контракт роли `{}` объявляет объекты без свойств: {} — роль не знает, что \
                     заполнять; объявите поля (или additionalProperties) и повторите запуск",
                    role.slug,
                    ugly.join(", ")
                )));
            }
        }

        // REQ-USG-05 — THE STOP BEFORE THE SPEND: the declared budgets are
        // compared with the expected cost of THIS run before anything is
        // created or called. A refusal leaves no execution row (no RUNNING
        // orphan to cancel by hand), no prompt and no money spent; the
        // message carries the numbers (see `usage::BudgetRefusal::sentence`).
        if let Some(refusal) = self.budget_gate(task, &role.slug)? {
            // A runner-opened row for this stage must not survive as RUNNING
            // once its run is refused.
            if let Some(row) = self.adopted.borrow_mut().take() {
                self.store
                    .finish_execution_classified(
                        &row,
                        ExecutionStatus::Failed,
                        None,
                        Some(&refusal.line),
                        Some(failure_class::PLATFORM),
                        Utc::now(),
                    )
                    .map_err(|source| RuntimeError::RefusalCleanup {
                        refusal: refusal.line.clone(),
                        source,
                    })?;
            }
            return Err(RuntimeError::BudgetRefused(refusal.line));
        }

        let now = Utc::now();
        // Capture the workspace revision at execution START (A-004): the
        // recorded value freezes what the result is about; edits DURING the
        // run do not rewrite history but will make a later recomputation
        // differ — marking the report stale-after-the-fact, exactly as they
        // should. Observation only: nothing here can fail or mutate the run.
        // The computation targets the task's EVALUATION workspace: main
        // checkout before any worktree exists, the worktree once one does
        // (the row then binds exactly what the stage measures, REQ-WT-03).
        let revision = self.revision_at(&self.eval_workspace(task), profile.as_ref())?;
        // The single-writer owner identity (REQ-SW-03): the process opening
        // THIS row — the engine's own `task run` process, observed
        // platform-side exactly like the revision above, never supplied by
        // a model. A later liveness check answers «is this pid still the
        // same process» without touching the OS at start (the row carries
        // it). Attempt rows cloned from this template inherit the same
        // owner — same process, same stage.
        let (owner_pid, owner_host, owner_process_start) =
            crate::liveness::current_owner().into_columns();
        // REQ-AR-08: a detached runner may have opened this stage's row
        // BEFORE the engine started (that row is the caller's handle). The
        // engine then DRIVES it — it must not open a second RUNNING row, and
        // the handle must point at the row that actually runs.
        // The runner's row belongs to THIS stage; taking it leaves the later
        // stages of the chain to open their own rows.
        let adopted = match self.adopted.borrow_mut().take() {
            Some(row) if row.task_id == task.id && row.role_slug == role.slug => Some(row),
            Some(row) => {
                return Err(RuntimeError::Process(format!(
                    "the runner adopted execution {} for role `{}` of task {}, but the current \
                     stage is `{}` on task {} — the launch and the stage disagree",
                    row.id, row.role_slug, row.task_id, role.slug, task.id
                )));
            }
            None => None,
        };
        let execution = match adopted.clone() {
            Some(row) => row,
            None => RoleExecution {
                id: new_id(),
                task_id: task.id,
                role_slug: role.slug.clone(),
                role_version: role.version,
                agent_name: Some(agent.name.clone()),
                status: ExecutionStatus::Running,
                inputs: input_arts.iter().map(|a| a.id.to_string()).collect(),
                summary: None,
                error: None,
                started_at: now,
                finished_at: None,
                workspace_revision: Some(revision.clone()),
                // The ROOT attempt (1): subsequent attempts of the same stage
                // clone this row with a fresh id, `attempt = n` and
                // `parent_execution` pointing here (REQ-FG-06 lineage).
                attempt: 1,
                parent_execution: None,
                failure_class: None,
                owner_pid,
                owner_host,
                owner_process_start,
                // The run STAMP (REQ-MS-05): taken off the resolved agent record
                // AT START — the attempt loop clones this template, so every
                // attempt of the stage carries one stamp. `llm_provider` is the
                // record's `runtime` field (the store's driver column is
                // `provider`), empty/`local` meaning «the driver chooses».
                bundle: Some(devai_core::types::ExecutionBundle::new(
                    &agent.provider,
                    agent.runtime.as_str(),
                    &agent.model,
                    &agent.reasoning,
                )),
                // The run number of this chain (REQ-AR-04/07): minted by the
                // launcher, inherited by every execution the chain produces.
                run_id: self.run_id,
            },
        };
        // REQ-SW-01/02: a second RUNNING row for this task cannot commit —
        // the partial unique index rejects it and `start_execution` answers
        // with the named SingleWriterBusy error citing the live row. The
        // form loop stays legal under the invariant: attempt n+1 opens only
        // after attempt n closed (REQ-SW-01 AC4).
        if adopted.is_none() {
            self.store.start_execution(&execution)?;
        }

        // REQ-WT-01: a writing role runs inside platform isolation. The
        // worktree is created (or the task's branch re-attached) BEFORE the
        // agent executes, from the git_head component of the revision bound
        // to this row — AC1: the branch `rework/<task-id>` points at exactly
        // that commit. Writing membership is the role's DECLARATIVE `tools:`
        // capability (`role.writes_workspace()`), never an artifact-kind
        // guess. A task bound to no revision commit fails the execution
        // explicitly — there is no silent fallback to the main checkout's
        // current state (AC2).
        let writing = role.writes_workspace();
        let evidence = self.evidence_dir(task.id, execution.id);
        // REQ-WT-05 AC1 / REQ-AR-03/07: the run-artifact directory belongs to
        // EVERY execution, reading or writing. The exit code, the bounded
        // output tail, the live transcript and its last-activity time are the
        // PLATFORM'S observation of the run — not the role's output artifact —
        // so a read-only role (analyst, auditor) keeps them exactly like a
        // writing one. `writing` decides RIGHTS over the workspace only (the
        // isolation worktree vs the declared workspace); it must never decide
        // whether the run leaves a trace. A directory that cannot be prepared
        // fails the run HERE, before any role process exists (REQ-AR-08 AC1).
        if let Err(e) = std::fs::create_dir_all(&evidence) {
            let _ = self.store.finish_execution_classified(
                &execution,
                ExecutionStatus::Failed,
                None,
                Some(&format!(
                    "cannot create platform evidence dir {}: {e}",
                    evidence.display()
                )),
                Some(failure_class::PLATFORM),
                Utc::now(),
            );
            return Err(RuntimeError::Store(e.into()));
        }
        let mut isolated: Option<worktree::Worktree> = None;
        if writing {
            match worktree::prepare(
                &self.workspace,
                self.store.root(),
                task.id,
                revision.git_head.as_deref(),
            ) {
                Ok(wt) => {
                    self.store.insert_event(
                        Some(task.id),
                        event_kind::WORKTREE_PREPARED,
                        &execution.role_slug,
                        serde_json::json!({
                            "execution": execution.id.to_string(),
                            "branch": wt.branch,
                            "worktree": wt.dir.display().to_string(),
                            "bound_head": revision.git_head,
                        }),
                    )?;
                    isolated = Some(wt);
                }
                Err(e) => {
                    let _ = self.store.finish_execution_classified(
                        &execution,
                        ExecutionStatus::Failed,
                        None,
                        Some(&e.to_string()),
                        Some(failure_class::PLATFORM),
                        Utc::now(),
                    );
                    return Err(e.into());
                }
            }
        }

        // REQ-WT-05 AC1: the probe transcript is a run artifact — stored
        // under the platform-declared evidence root, referenced from the
        // prompt by path; never written into any checkout.
        if let Some(run) = &eval_run {
            if let Err(e) = std::fs::create_dir_all(&evidence).and_then(|_| {
                std::fs::write(evidence.join(PROBE_EVIDENCE_FILE), &run.evidence_text)
            }) {
                let _ = self.store.finish_execution_classified(
                    &execution,
                    ExecutionStatus::Failed,
                    None,
                    Some(&format!(
                        "cannot store probe evidence in {}: {e}",
                        evidence.display()
                    )),
                    Some(failure_class::PLATFORM),
                    Utc::now(),
                );
                return Err(RuntimeError::Store(e.into()));
            }
            inputs.push((
                "MECHANICAL_EVIDENCE_FILE (platform-run probes, persisted copy)".to_string(),
                evidence.join(PROBE_EVIDENCE_FILE).display().to_string(),
            ));
        }

        // Ground truth for the writing agent: it must know its process
        // directory is the worktree and its artifact sink is the evidence
        // dir, not the user's checkout (the 2026-11-01 dogfood wrote an
        // evidence file into the source tree because nothing declared it).
        if let Some(wt) = &isolated {
            inputs.push((
                "PLATFORM WORKTREE FACTS".to_string(),
                format!(
                    "Your working directory is the platform-created git worktree `{}` on branch `{}` (created from bound commit `{}`). You do NOT work in the user's main checkout. The platform owns the branch and the commit: do not create branches, do not commit, do not run any git write command — read-only git only. Run artifacts (logs, evidence files) go ONLY into `{}` (environment DEVAI_EVIDENCE_DIR), never into the checkout. The published report's `branch`, `worktree` and `commit` fields are stamped by the platform with these ground-truth values.",
                    wt.dir.display(),
                    wt.branch,
                    revision.git_head.as_deref().unwrap_or("(unbound)"),
                    evidence.display(),
                ),
            ));
        }

        // The auditor ANSWERS in assessment shape; the quality report describes
        // the artifact the platform assembles afterwards. The prompt must not
        // ask for a shape the agent cannot honestly produce.
        let mut exec_role = role.clone();
        if is_qa {
            exec_role.output_contract = Some(ContractRef {
                name: ASSESSMENT_CONTRACT.0.into(),
                version: ASSESSMENT_CONTRACT.1,
            });
        }
        // Observation surface for the QA prompt (REQ-QAD-004, resolves OQ-F):
        // the rendered auditor prompt is persisted next to the probe
        // transcript, so a dogfood test — and a human debugging a
        // spec-fidelity score — can assert on the EXACT text the auditor is
        // fed. The render uses the same pure `build_user_prompt` with the
        // same arguments `adapters::claude` will pass for this request
        // (title, business, ordered inputs, the assessment contract, its
        // schema). A write failure fails the execution honestly, mirroring
        // the probes.txt discipline above (REQ-WT-05); the QA branch has
        // already created this directory.
        if is_qa {
            let prompt = build_user_prompt(
                &task.title,
                &task.business_description,
                &inputs,
                Some((ASSESSMENT_CONTRACT.0, ASSESSMENT_CONTRACT.1)),
                contract_schema.as_deref(),
            );
            if let Err(e) = std::fs::write(evidence.join(AUDITOR_PROMPT_FILE), prompt) {
                let _ = self.store.finish_execution_classified(
                    &execution,
                    ExecutionStatus::Failed,
                    None,
                    Some(&format!(
                        "cannot store auditor prompt in {}: {e}",
                        evidence.display()
                    )),
                    Some(failure_class::PLATFORM),
                    Utc::now(),
                );
                return Err(RuntimeError::Store(e.into()));
            }
        }

        let req = ExecRequest {
            task_id: task.id,
            title: task.title.clone(),
            business: task.business_description.clone(),
            role: exec_role,
            provider: agent.provider.clone(),
            model: agent.model.clone(),
            // Ratified OQ-4: the hermes `--provider` SOURCE is the agent's
            // `runtime` field (`provider` is already the driver name). Pure
            // data plumbing — the engine stays provider-agnostic, the
            // driver decides how to read the value (R3 constraint).
            provider_override: agent.runtime.clone(),
            reasoning: agent.reasoning.clone(),
            inputs: inputs.clone(),
            contract_schema: contract_schema.clone(),
            // REQ-WT-02 AC1: a writing role is NEVER handed the main
            // checkout path — its workspace is the isolation worktree.
            workspace: Some(
                isolated
                    .as_ref()
                    .map(|w| w.dir.clone())
                    .unwrap_or_else(|| self.workspace.clone()),
            ),
            // REQ-AR-03/07: EVERY role gets its run-artifact path — the
            // observation of the run (exit code, tail, live transcript) is the
            // platform's, not a privilege of writing roles. The role-vs-role
            // difference stays where it belongs: `workspace` above (isolation
            // worktree for a writing role, declared workspace for a reading
            // one) and the declarative `tools:` capabilities.
            evidence: Some(evidence),
            // Attempt 1 answers the ORIGINAL question; the loop fills this
            // in for re-prompts (REQ-FG-02 AC2).
            repair: None,
            // REQ-HP-04: the loaded template rides with the request — the
            // gate and the prompt read the same values, one per run.
            humanize: self.humanize.clone(),
            // REQ-TN-05: the name template rides the same way (gate half
            // and prompt half read one loaded policy).
            task_name: self.task_name.clone(),
            // The «продолжить» door: a resumed chain hands the previous run's
            // session to the driver, so the stage runs ON that context.
            resume: self.resume_session.clone(),
        };

        // THE response-form correction loop (REQ-FG-02..04, OQ-FG-06/08/09):
        // the protocol lives in the adapter, the rows and events live here.
        // A FORM rejection re-prompts the same role with its full violation
        // list up to the declarative budget; provider/platform failures
        // never consume attempts. While attempts remain the workflow does
        // NOT fail — the loop just runs another attempt.
        let max_repairs = self.response_form.max_repair_attempts;
        let mut hook = StageAttempts {
            store: self.store,
            template: execution.clone(),
            open: execution.clone(),
            closed: Vec::new(),
            store_err: None,
        };
        let outcome = AgentRuntime::run_with_form_loop(&req, max_repairs, &mut hook);
        // R5 / ratified OQ-7: usage is collected as an OBSERVABLE execution
        // fact. If the driver said a usage report was expected here (hermes
        // + platform evidence dir — the provider vocabulary lives in the
        // driver, `adapters::expects_usage_report`) and the file is absent
        // after the run, the absence becomes a loud warning event, never
        // silence. Checked whatever the outcome was: hermes writes the
        // report even on a failed run, so a missing file is itself a fact
        // worth recording on success and on failure alike.
        if let Some(path) = adapters::expects_usage_report(&req) {
            if !path.exists() {
                self.store.insert_event(
                    Some(task.id),
                    event_kind::EXECUTION_USAGE_MISSING,
                    &execution.role_slug,
                    serde_json::json!({
                        "execution": execution.id.to_string(),
                        "provider": req.provider,
                        "usage_file": path.display().to_string(),
                        "detail": "the run wrote no usage report into the platform evidence dir",
                    }),
                )?;
            }
        }
        // REQ-USG-01: the SPEND ROW of every execution this stage produced —
        // the accepted attempt and every attempt the loop closed on the way.
        // The row is read from the driver's report when the file exists and is
        // the honest «расход неизвестен» row otherwise; one row per
        // execution, re-appliable without ever doubling a sum.
        let mut spent_rows: Vec<RoleExecution> = hook.closed.clone();
        spent_rows.push(hook.open.clone());
        self.record_stage_usage(&spent_rows)?;
        let out = match outcome {
            RunOutcome::Output(o) => o,
            RunOutcome::Failed(e) => {
                if let Some(se) = hook.store_err {
                    return Err(RuntimeError::Store(se));
                }
                // THE agent-failure fact (task 01a1b60c, REQ-AF-01 AC6):
                // written by the PLATFORM here, at completion of the failed
                // execution — never by the launching loop, so a killed or
                // restarted driver cannot erase it. Form and platform
                // failures are NOT agent failures and write no such event
                // (REQ-AF-01 AC5).
                if e.failure_class() == failure_class::PROVIDER {
                    self.note_agent_failure(task, &agent, &hook.open, &e, actor)?;
                }
                // REQ-USG-02 AC2: «квота исчерпана» (429 / quota) is its OWN
                // fact of the run's history — never «потрачено ноль». The
                // spend row written above keeps whatever the report said (or
                // stays UNKNOWN); this event tells WHY the run died.
                if let Some(evidence) = usage::quota_exhausted_evidence(&format!("{e}")) {
                    self.store.insert_event(
                        Some(task.id),
                        event_kind::USAGE_QUOTA_EXHAUSTED,
                        &hook.open.role_slug,
                        serde_json::json!({
                            (json_field::ROLE): hook.open.role_slug,
                            (json_field::DRIVER): req.provider,
                            (json_field::MODEL): req.model,
                            (json_field::MESSAGE): evidence,
                            "execution": hook.open.id.to_string(),
                        }),
                    )?;
                }
                // The failing attempt's row was closed by the host with its
                // class; the task state is untouched — history says what
                // happened, workflow says nothing moved.
                return Err(e.into());
            }
            RunOutcome::FormExhausted {
                attempts,
                violations,
            } => {
                if let Some(se) = hook.store_err {
                    return Err(RuntimeError::Store(se));
                }
                if max_repairs == 0 {
                    // The loop is OFF by config: exactly the pre-loop
                    // behavior — one call, the form failure fails the
                    // execution, no escalation to invent (REQ-FG-04 AC2).
                    return Err(RuntimeError::Adapter(AdapterError::BadOutput {
                        violations,
                    }));
                }
                // Exhaustion is LOUD and ANSWERABLE (OQ-FG-08): the core
                // command parks the task in WAITING_FOR_INPUT with a blocking
                // question carrying the full list; transition + event +
                // question commit atomically. No artifact is published —
                // rejected bodies never become artifacts (REQ-FG-07 AC2).
                let m = workflow::escalate_form_rejection(
                    &self.process,
                    task,
                    new_id(),
                    role_slug,
                    attempts,
                    &violations,
                    actor,
                    Utc::now(),
                )?;
                self.store.commit(task.lock_version, &m)?;
                return Ok(StageResult::Escalated);
            }
        };
        if let Some(se) = hook.store_err {
            return Err(RuntimeError::Store(se));
        }
        // The row of the ACCEPTED attempt (attempt 1 == the root): the
        // engine may still honestly fail it during stamping/assembly.
        let execution = hook.open.clone();

        // REQ-FG-06 / ratified OQ-FG-07: the spec's echo fields are the
        // PLATFORM's from stored data — task_id is stamped (the role cannot
        // know the id its reply is recorded under), business_description is
        // completed from the stored task only when the reply SKIPPED it (an
        // analyst's own refined wording is the artifact's value and stays).
        // The stamped body is re-validated against the stored schema before
        // publication — the same gate, no bypass.
        let out = if kind == ArtifactKind::RequirementsSpec {
            self.stamp_spec_echo(task, contract_schema.as_deref(), out)?
        } else {
            out
        };

        // QA: merge the platform's probe results with the auditor's
        // assessment into the machine quality report and run the
        // deterministic verdict function. Assembly happens BEFORE the
        // execution is closed, so a broken assembly is honestly FAILED.
        // The SAME revision recorded on the execution row is embedded in the
        // artifact — no recomputation drift between row and report.
        let (content, exec_summary, report_contract) = if let Some(wt) = &isolated {
            // REQ-WT-06/04: the platform captures the agent's work in a
            // commit on the task's OWN branch, stamps the report with the
            // resulting ground truth, and re-validates the stamped body —
            // a published implementation report cannot name a directory
            // that holds no committed state. Failure here is an honestly
            // FAILED execution, never an unstamped artifact.
            match self.capture_writing_result(
                task,
                &execution,
                wt,
                contract_schema.as_deref(),
                &out,
            ) {
                Ok((content, summary)) => (content, Some(summary), role.output_contract.clone()),
                Err(e) => {
                    // Post-loop capture is platform-side work (commit +
                    // stamp): its failure is classed `platform`, never
                    // replayed to the role as a form defect (REQ-FG-03 AC2).
                    let _ = self.store.finish_execution_classified(
                        &execution,
                        ExecutionStatus::Failed,
                        None,
                        Some(&e.to_string()),
                        Some(failure_class::PLATFORM),
                        Utc::now(),
                    );
                    return Err(e);
                }
            }
        } else {
            match (&eval_run, is_qa) {
                (Some(run), true) => {
                    let profile = profile.as_ref().expect("eval_run implies profile present");
                    // The adapter already gate-checked this reply; a re-parse
                    // failure here is the PLATFORM's assembly breaking, never a
                    // role form defect (REQ-FG-03 AC2).
                    let assessment: serde_json::Value = serde_json::from_slice(&out.content)
                        .map_err(|e| {
                            AdapterError::Platform(format!(
                                "assessment reply is not valid JSON, cannot assemble: {e}"
                            ))
                        })?;
                    let assembled = evaluation::assemble(
                        profile,
                        run,
                        &assessment,
                        &execution.id.to_string(),
                        &revision,
                        &ratified_anchors,
                    );
                    let text = serde_json::to_string_pretty(&assembled.json).map_err(|e| {
                        AdapterError::Platform(format!("cannot serialize assembled report: {e}"))
                    })?;
                    let schema = self
                        .store
                        .get_contract(QUALITY_REPORT_CONTRACT.0, QUALITY_REPORT_CONTRACT.1)?
                        .ok_or_else(|| {
                            RuntimeError::MissingContract(
                                QUALITY_REPORT_CONTRACT.0.into(),
                                QUALITY_REPORT_CONTRACT.1,
                            )
                        })?;
                    if let Err(e) = adapters::validate_reply(
                        &text,
                        Some(&schema),
                        &self.humanize,
                        &self.task_name,
                    ) {
                        let _ = self.store.finish_execution_classified(
                            &execution,
                            ExecutionStatus::Failed,
                            None,
                            Some(&format!(
                                "platform-assembled report violates {}@{}: {e}",
                                QUALITY_REPORT_CONTRACT.0, QUALITY_REPORT_CONTRACT.1
                            )),
                            // The report was assembled by the platform — the
                            // rejection is its own defect class, never the role's.
                            Some(failure_class::PLATFORM),
                            Utc::now(),
                        );
                        return Err(e.into());
                    }
                    (
                        text.into_bytes(),
                        Some(format!(
                            "{} (evaluation {}, S={:.3})",
                            assembled.recommendation, assembled.evaluation_verdict, assembled.score
                        )),
                        Some(ContractRef {
                            name: QUALITY_REPORT_CONTRACT.0.into(),
                            version: QUALITY_REPORT_CONTRACT.1,
                        }),
                    )
                }
                _ => (
                    out.content.clone(),
                    out.summary.clone(),
                    role.output_contract.clone(),
                ),
            }
        };
        self.store.finish_execution(
            &execution,
            ExecutionStatus::Completed,
            exec_summary.as_deref(),
            None,
            Utc::now(),
        )?;
        // REQ-AF-05 AC2/AC6: a successful execution of the agent ANYWHERE
        // resets its consecutive-failure series. Answering a parked question
        // does not — only success does.
        self.store.reset_agent_failure_series(&agent.name)?;

        // Publish the result as a formal, content-addressed artifact.
        let depends: Vec<Id> = spec.iter().map(|s| s.id).collect();
        let name = report_contract
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| kind.as_str().to_lowercase());
        let artifact = self.store.publish_artifact(ArtifactDraft {
            task_id: task.id,
            kind,
            name,
            category: DataCategory::Artifact,
            content: content.clone(),
            media_type: "application/json".into(),
            contract: report_contract,
            created_by: execution.id.to_string(),
            execution_id: Some(execution.id),
            depends_on: depends,
        })?;

        // Commit the workflow effect through the core commands — the engine
        // cannot bypass the state machine.
        let fresh = self.store.artifacts(task.id)?;
        let json: serde_json::Value =
            serde_json::from_slice(&content).unwrap_or(serde_json::Value::Null);
        let m = match kind {
            // Постановщик: годный вердикт открывает анализ; вердикт с
            // вопросами держит задачу и отдаёт вопросы человеку — анализу
            // нечего делать с постановкой, которую нельзя проверить.
            ArtifactKind::StatementReview => {
                let verdict = json
                    .get("verdict")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                if verdict.eq_ignore_ascii_case("QUESTIONS") {
                    let q = Question {
                        id: new_id(),
                        task_id: task.id,
                        execution_id: Some(execution.id),
                        text: workflow::statement_questions_text(&json),
                        context: json
                            .get("human_paragraph")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        options: vec![],
                        blocking: true,
                        status: QuestionStatus::Open,
                        answer: None,
                        answered_by: None,
                        answered_at: None,
                        created_at: Utc::now(),
                    };
                    self.store.create_question(&q)?;
                    workflow::raise_question(&self.process, task, q.id, true, actor, Utc::now())?
                } else {
                    workflow::statement_approved(&self.process, task, actor, Utc::now())?
                }
            }
            ArtifactKind::RequirementsSpec => workflow::requirements_published(
                &self.process,
                task,
                &fresh,
                Some(&format!("{role_slug} execution {}", execution.id)),
                // REQ-TN-02: the signboard is stamped from the body of THIS
                // publication — the same publication path that stamps the
                // echo fields; the field name comes from the loaded
                // task-name template, never a code guess.
                workflow::human_name_from_spec(&content, &self.task_name.field).as_deref(),
                actor,
                Utc::now(),
            )?,
            ArtifactKind::ReviewReport => {
                let verdict = json
                    .get("verdict")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Verdict::parse(s).ok())
                    .unwrap_or(Verdict::NeedsRevision);
                // Решение о круге принимает ВЕС замечаний опубликованного
                // отчёта, а не вердикт: блокер (или мажор при включённой
                // настройке задачи) — платформа сама открывает следующий
                // круг и запускает аналитика тем же ходом; блокеров нет —
                // задача ждёт человека и получает ОДИН вопрос с двумя
                // вариантами. В APPROVAL вердикт не ведёт никогда.
                let findings = devai_core::review::parse_findings(&content)?;
                let major_triggers_cycle =
                    devai_core::review::major_triggers_cycle(&self.store.list_decisions(task.id)?);
                let round = devai_core::review::next_round(&self.store.events(task.id, None)?);
                workflow::review_finished(
                    &self.process,
                    task,
                    verdict,
                    out.summary.as_deref(),
                    &findings,
                    major_triggers_cycle,
                    round,
                    new_id(),
                    actor,
                    Utc::now(),
                )?
            }
            ArtifactKind::ImplementationReport => {
                // REQ-RG-01/02: the empty-rework gate serializes INSIDE the
                // core command — the engine only hands it the stored facts
                // (stamped commits of the report bodies, the task's human
                // ratifications, the QA-return rationale). A REWORK
                // publication naming the previous report's identical commit
                // parks the task in WAITING_FOR_INPUT on a blocking question
                // instead of riding silently into QA; the engine creates no
                // ratification of its own (REQ-RG-03 AC2).
                let facts = gate::collect_implementation_report_facts(
                    self.store,
                    task.id,
                    &artifact,
                    &fresh,
                    out.summary.clone(),
                )?;
                workflow::implementation_reported(&self.process, task, &facts, actor, Utc::now())?
            }
            ArtifactKind::QualityReport => {
                // QA produced its report; acceptance is a HUMAN decision.
                // No state transition: stop right here.
                return Ok(StageResult::Stepped(StepOutcome {
                    from: task.state,
                    to: task.state,
                    role: role_slug.to_string(),
                    agent: agent.name.clone(),
                    execution_id: execution.id,
                    artifact_id: artifact.id,
                    artifact_kind: kind,
                    summary: exec_summary,
                }));
            }
            other => {
                return Err(CoreError::guard(format!(
                    "engine produced an unexpected output kind {other:?}"
                ))
                .into());
            }
        };
        self.store.commit(task.lock_version, &m)?;

        Ok(StageResult::Stepped(StepOutcome {
            from: task.state,
            to: m.task.state,
            role: role_slug.to_string(),
            agent: agent.name.clone(),
            execution_id: execution.id,
            artifact_id: artifact.id,
            artifact_kind: kind,
            summary: exec_summary,
        }))
    }

    /// REQ-USG-05 — «стоп до траты». Called BEFORE the execution row of a
    /// stage is opened, so a refusal leaves no RUNNING orphan, no prompt and
    /// no money spent. The numbers come from the store (the declared budgets
    /// and the historical average), never from the caller.
    ///
    /// An exhausted budget is a HUMAN GATE (REQ-USG-06) at EVERY level: the
    /// task is parked with ONE blocking question («поднять до N» /
    /// «остановиться») naming the capacity that ran out — the run, the task or
    /// the day — and the refusal is recorded as its own event. Whoever asked
    /// for the run (a human command, a button, this chain's autostart) meets
    /// the same gate, so no run is quietly refused. The platform raises no
    /// budget by itself, ever.
    fn budget_gate(&self, task: &Task, role: &str) -> RuntimeResult<Option<usage::BudgetRefusal>> {
        let Some(refusal) =
            usage::check_budget(self.store, task.id, role, &self.usage, Utc::now())?
        else {
            return Ok(None);
        };
        // The parking/recording rule itself lives in `usage` — the API
        // admission gate calls the very same function, so both doors behave
        // identically.
        usage::stop_task(
            self.store,
            &self.process,
            task,
            &refusal,
            self.usage.budgets.task,
            PLATFORM_ACTOR,
            Utc::now(),
        )?;
        Ok(Some(refusal))
    }

    /// Write the spend row of every execution of the stage just run
    /// (REQ-USG-01/02). The driver's report is read from that execution's own
    /// evidence dir; the row is MEASURED when it parses, and the honest
    /// «расход неизвестен» row otherwise — tokens stay NULL, never zero.
    fn record_stage_usage(&self, executions: &[RoleExecution]) -> RuntimeResult<()> {
        let end = Utc::now();
        for e in executions {
            let path = adapters::usage_report_path(&self.evidence_dir(e.task_id, e.id));
            let record = self.stage_usage_record(e, &path, end);
            self.store.record_execution_usage(&record)?;
        }
        Ok(())
    }

    /// The spend record of ONE execution of the stage. Three distinct facts,
    /// three distinct reasons: a report that parses (MEASURED), no report at
    /// all (the driver wrote none), and a report that is THERE but unreadable
    /// — the last one keeps its own reason, so a corrupt file is never read as
    /// «отчёта не было» (rl/error-handling). Durations come from the
    /// execution's own start and finish; only a row that never closed falls
    /// back to the stage end.
    fn stage_usage_record(
        &self,
        e: &RoleExecution,
        path: &std::path::Path,
        end: Timestamp,
    ) -> UsageRecord {
        let provider = e.bundle.as_ref().map(|b| b.llm_provider.clone());
        let model = e.bundle.as_ref().map(|b| b.model.clone());
        let duration = usage::duration_ms(e.started_at, e.finished_at.or(Some(end)));
        match usage::read_usage_report(path) {
            Ok(found) => {
                usage::usage_record(e, provider, model, duration, found.as_ref(), &self.usage)
            }
            Err(reason) => UsageRecord::unknown(
                e.id,
                e.task_id,
                &e.role_slug,
                e.run_id.map(|r| r.to_string()),
                provider,
                model,
                duration,
                reason,
            ),
        }
    }

    /// REQ-FG-06 / ratified OQ-FG-07: complete the requirements-spec echo
    /// fields from STORED task data, then re-check the stamped body against
    /// the stored schema — the same gate, applied to the platform's own
    /// addition (parity with `capture_writing_result` for writing roles).
    /// `task_id` is always overwritten with the stored id; a present
    /// non-empty `business_description` is the analyst's refined wording and
    /// stands untouched; a skipped one (absent or null or blank) is filled
    /// from the task. Nothing here is ever implied silently: a body that
    /// cannot be stamped fails LOUDLY as a platform error.
    fn stamp_spec_echo(
        &self,
        task: &Task,
        contract_schema: Option<&str>,
        out: ExecOutput,
    ) -> RuntimeResult<ExecOutput> {
        let mut body: serde_json::Value = serde_json::from_slice(&out.content).map_err(|e| {
            AdapterError::Platform(format!("spec reply is not valid JSON, cannot stamp: {e}"))
        })?;
        let obj = body.as_object_mut().ok_or_else(|| {
            AdapterError::Platform("spec reply is not one JSON object".to_string())
        })?;
        obj.insert(
            "task_id".to_string(),
            serde_json::json!(task.id.to_string()),
        );
        let skipped = match obj.get("business_description") {
            None | Some(serde_json::Value::Null) => true,
            Some(serde_json::Value::String(s)) => s.trim().is_empty(),
            Some(_) => false,
        };
        if skipped {
            obj.insert(
                "business_description".to_string(),
                serde_json::json!(task.business_description),
            );
        }
        let text = serde_json::to_string_pretty(&body)
            .map_err(|e| AdapterError::Platform(format!("cannot serialize stamped spec: {e}")))?;
        // Re-validate the STAMPED body: the platform never loosens its own
        // gate after touching the reply — the FULL gate, human paragraph
        // included (REQ-HP-02: no bypass door; the echo stamping must not
        // break what the role wrote).
        adapters::validate_reply(&text, contract_schema, &self.humanize, &self.task_name).map_err(
            |e| AdapterError::Platform(format!("platform stamping broke the spec contract: {e}")),
        )?;
        Ok(ExecOutput {
            content: text.into_bytes(),
            summary: out.summary,
        })
    }

    /// Commit + stamp for one completed writing execution (REQ-WT-06,
    /// REQ-WT-04). The commit touches nothing but `refs/heads/rework/<task>`
    /// — the platform's only ref channel (REQ-WT-08 (ii)) — because every
    /// git command here runs with the WORKTREE as its directory; the main
    /// checkout's HEAD, index and working tree are not addressed at all.
    /// Then the report body is stamped with ground truth — the agent's own
    /// claims about branch/worktree/commit are overwritten, and the stamped
    /// body must pass the role's contract again, so the published artifact
    /// provably names resolvable repository state (the 2026-11-01 "worked
    /// uncommitted on main" defect becomes structurally unreportable).
    fn capture_writing_result(
        &self,
        task: &Task,
        execution: &RoleExecution,
        wt: &worktree::Worktree,
        contract_schema: Option<&str>,
        out: &ExecOutput,
    ) -> Result<(Vec<u8>, String), RuntimeError> {
        let one_line: String = task.title.split_whitespace().collect::<Vec<_>>().join(" ");
        let sha = worktree::commit_platform_work(
            &wt.dir,
            &format!("{}: {one_line}", worktree::COMMIT_SUBJECT_PREFIX),
            task.id,
            execution.id,
        )?;
        // Stamping is platform-side work: a failure here is the PLATFORM's
        // (REQ-FG-03 AC2) — the role's reply already passed the form gate,
        // and re-prompting it for the platform's own serialization cannot
        // fix anything.
        let mut body: serde_json::Value = serde_json::from_slice(&out.content).map_err(|e| {
            AdapterError::Platform(format!(
                "implementation report is not valid JSON, cannot stamp: {e}"
            ))
        })?;
        let obj = body.as_object_mut().ok_or_else(|| {
            AdapterError::Platform(
                "implementation report must be one JSON object — nothing to stamp".to_string(),
            )
        })?;
        obj.insert("branch".to_string(), serde_json::json!(wt.branch));
        obj.insert(
            "worktree".to_string(),
            serde_json::json!(wt.dir.display().to_string()),
        );
        obj.insert("commit".to_string(), serde_json::json!(sha));
        let text = serde_json::to_string_pretty(&body)
            .map_err(|e| AdapterError::Platform(format!("cannot serialize stamped report: {e}")))?;
        // Re-validate the STAMPED body against the role's contract (the
        // mechanical half of implementation-report@3: the guarantee is
        // engine-side, not a promise to the model) — the FULL gate, so the
        // human paragraph survives platform stamping unchanged (REQ-HP-07).
        adapters::validate_reply(&text, contract_schema, &self.humanize, &self.task_name)?;
        self.store.insert_event(
            Some(task.id),
            event_kind::WORKTREE_COMMITTED,
            &execution.role_slug,
            serde_json::json!({
                "execution": execution.id.to_string(),
                "branch": wt.branch,
                "worktree": wt.dir.display().to_string(),
                "commit": sha,
            }),
        )?;
        Ok((
            text.into_bytes(),
            format!(
                "branch {} @ {}",
                wt.branch,
                sha.chars().take(12).collect::<String>()
            ),
        ))
    }

    fn content(&self, a: &Artifact) -> RuntimeResult<String> {
        Ok(String::from_utf8_lossy(&self.store.read_artifact_body(a)?).to_string())
    }

    fn resolve_agent(&self, name: &str) -> RuntimeResult<AgentInstance> {
        // REQ-MS-04 AC5: a run WITHOUT an explicit agent takes the agent of
        // the bundle in force — never the `mock` literal. No marked record is
        // a typed refusal before any driver starts, not a silent fallback.
        if name.trim().is_empty() {
            let active = self
                .store
                .active_agent()?
                .ok_or(RuntimeError::NoActiveBundle)?;
            // the ratified OQ-6 answer: the level is part of the bundle; without it the
            // bundle is incomplete and the run does NOT start.
            if active.reasoning.trim().is_empty() {
                return Err(RuntimeError::IncompleteBundle);
            }
            return Ok(active);
        }
        if let Some(a) = self
            .store
            .list_agents()?
            .into_iter()
            .find(|a| a.name == name)
        {
            return Ok(a);
        }
        // Builtin fallbacks so `devai task run --agent mock` works in a
        // freshly initialised home without registration. Ratified OQ-6:
        // this list STAYS `mock`|`claude` — a `hermes` (or any future)
        // provider is not silently built in; it is registered explicitly
        // with `devai agent add <name> --provider hermes [--model ...]
        // [--runtime <llm-provider>]`, and an unregistered name fails with
        // the honest NotFound above, never a quiet mock substitution.
        if name == "mock" || name == "claude" {
            return Ok(AgentInstance {
                id: new_id(),
                name: name.to_string(),
                provider: name.to_string(),
                model: String::new(),
                runtime: "builtin".into(),
                // An EXPLICIT diagnostic name (mock/claude) is not the chosen
                // bundle: it carries no level and runs as-is (ASM-9). The
                // active-bundle path above refuses an empty level.
                reasoning: String::new(),
                created_at: Utc::now(),
                active: false,
            });
        }
        Err(devai_store::StoreError::NotFound("agent".into(), name.to_string()).into())
    }
}

#[cfg(test)]
mod decisions_render_tests {
    use super::*;
    use devai_core::types::{Decision, Verdict, new_id};

    fn decision(kind: &str, verdict: Verdict, rationale: Option<&str>) -> Decision {
        Decision {
            id: new_id(),
            task_id: new_id(),
            kind: kind.into(),
            verdict,
            actor: "human".into(),
            rationale: rationale.map(|s| s.to_string()),
            refs: vec![],
            created_at: Utc::now(),
            payload: serde_json::Value::Null,
        }
    }

    #[test]
    fn empty_decisions_yield_constant_marker() {
        assert_eq!(
            decisions_prompt_text(&[]),
            "(no decisions recorded for this task)\n"
        );
    }

    #[test]
    fn stored_fields_are_reproduced_verbatim_in_stored_order() {
        let a = decision("requirements_approval", Verdict::Approved, Some("OQ1=X"));
        let b = decision("rework", Verdict::NeedsRevision, Some("line1\nline2"));
        let text = decisions_prompt_text(&[a.clone(), b.clone()]);
        assert!(text.contains(&format!(
            "- kind: {}\n  verdict: APPROVED\n  actor: {}\n",
            a.kind, a.actor
        )));
        assert!(text.contains("  rationale: OQ1=X\n"));
        assert!(text.contains(&format!("  verdict: {}\n", b.verdict.as_str())));
        assert!(text.contains("  rationale: line1\n  line2\n"));
        assert!(text.find(&a.kind).unwrap() < text.find(&b.kind).unwrap());
    }

    /// The rung-004 backfill adds rows of the reject/return kinds; the
    /// APPROVED_DECISIONS contract is "ALL stored human decisions" — the
    /// verdict field, not a filter, tells the auditor which act was which.
    /// This pins that backfilled rows reach the auditor on equal footing
    /// with the live rows (REQ-BF-006 AC3).
    #[test]
    fn backfilled_rejection_and_return_rows_render_too() {
        let rej = decision(
            "requirements_rejection",
            Verdict::Rejected,
            Some("split OQ1 before approving"),
        );
        let ret = decision(
            "quality_return",
            Verdict::Returned,
            Some("ships the rejected alternative"),
        );
        let text = decisions_prompt_text(&[rej, ret]);
        assert!(
            text.contains("- kind: requirements_rejection\n  verdict: REJECTED\n"),
            "{text}"
        );
        assert!(
            text.contains("- kind: quality_return\n  verdict: RETURNED\n"),
            "{text}"
        );
        assert!(text.contains("  rationale: split OQ1 before approving\n"));
    }

    #[test]
    fn null_rationale_is_marked_not_dropped() {
        let d = decision("acceptance", Verdict::Approved, None);
        let text = decisions_prompt_text(&[d]);
        assert!(text.contains("  rationale: (none stored)\n"), "{text}");
    }

    fn question(answer: Option<&str>) -> devai_core::types::Question {
        devai_core::types::Question {
            id: devai_core::types::new_id(),
            task_id: devai_core::types::new_id(),
            execution_id: None,
            text: "Пункт user: кто получит результат?\nПункт volume: какой объём?".to_string(),
            context: None,
            options: vec![],
            blocking: true,
            status: match answer {
                Some(_) => devai_core::types::QuestionStatus::Answered,
                None => devai_core::types::QuestionStatus::Open,
            },
            answer: answer.map(str::to_string),
            answered_by: answer.map(|_| "guerrero".to_string()),
            answered_at: answer.map(|_| chrono::Utc::now()),
            created_at: chrono::Utc::now(),
        }
    }

    /// Ответы прошлых кругов обязаны попадать в роль: иначе она спрашивает то
    /// же снова и круг повторяется до предела попыток (прецедент 01a1df87).
    #[test]
    fn answered_questions_reach_the_role_verbatim() {
        let text = answers_prompt_text(&[
            question(Some("оператор интерфейса devai\nлюбой, не только автор")),
            question(None),
        ]);
        assert!(
            text.contains("question: Пункт user: кто получит результат? Пункт volume"),
            "{text}"
        );
        assert!(
            text.contains("  answer: оператор интерфейса devai\n  любой, не только автор\n"),
            "{text}"
        );
        assert!(text.contains("answered_by: guerrero"), "{text}");
    }

    /// Пустых ответов нет — секция не добавляется, первый прогон байт-в-байт тот же.
    #[test]
    fn no_answers_means_no_section_text() {
        assert_eq!(
            answers_prompt_text(&[question(None)]),
            "(no answered questions yet)\n"
        );
    }

    #[test]
    fn render_is_deterministic_for_identical_inputs() {
        let d = decision("requirements_approval", Verdict::Approved, Some("OQ1=X"));
        let x = decisions_prompt_text(&[d.clone()]);
        let y = decisions_prompt_text(&[d]);
        assert_eq!(x, y, "same stored rows -> byte-identical section text");
    }
}
