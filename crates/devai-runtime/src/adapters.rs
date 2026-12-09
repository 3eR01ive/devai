//! Pluggable agent adapters.
//!
//! A role execution receives an [`ExecRequest`] (role + inputs + contract)
//! and must return contract-shaped JSON. Providers are ordinary data on the
//! `AgentInstance`: `mock` runs fully offline (tests, dry runs), `claude`
//! shells out to the headless `claude` CLI, `hermes` shells out to the
//! headless Hermes CLI (`-z` one-shot, bare final text on stdout — task
//! 01a19dca, the second live driver proving the role/contract layer is
//! provider-agnostic). The adapter is an *interface* — it cannot decide
//! the workflow: the engine validates every transition through `devai-core`
//! afterwards.

use devai_core::types::{Id, RoleDefinition};
use devai_store::config::HumanizePolicy;
use serde_json::Value;

use crate::prompt::{build_system_prompt, build_user_prompt, extract_json_object};

#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub task_id: Id,
    pub title: String,
    pub business: String,
    pub role: RoleDefinition,
    pub provider: String,
    pub model: String,
    /// The LLM-provider override SOURCE for drivers that spell one (ratified
    /// OQ-4): the engine fills it from `AgentInstance.runtime`, because
    /// `provider` already carries the DRIVER name (`hermes`, not the LLM
    /// behind it) and `model` carries the model. Empty — or the neutral
    /// `devai agent add` default `local` — means NO override: the driver
    /// leaves the provider choice to the agent's own user config, where
    /// the keys live (R3: keys stay out of the store; OQ-5: the platform
    /// never forces `--ignore-user-config`).
    pub provider_override: String,
    /// the ratified OQ-6 answer: the REASONING LEVEL of the
    /// selection, filled from `AgentInstance.reasoning`. Part of the bundle,
    /// so it is passed to the driver verbatim (`--reasoning` for hermes,
    /// `--effort` for claude) — never silently replaced by a driver default.
    /// Empty is a caller bug for a bundle run; the engine refuses earlier.
    pub reasoning: String,
    /// Input artifacts as `(label, content)` pairs, ordered by dependency.
    pub inputs: Vec<(String, String)>,
    /// JSON Schema text of the role's output contract, when defined.
    pub contract_schema: Option<String>,
    /// Directory the agent process runs in. For a writing role this is the
    /// platform-created isolation WORKTREE, never the main checkout
    /// (REQ-WT-02 AC1); for read-only roles the declared project workspace.
    pub workspace: Option<std::path::PathBuf>,
    /// Platform-declared run-artifact directory for this execution
    /// (`DEVAI_HOME/evidence/<task>/<execution>`), exported to the agent
    /// process as `DEVAI_EVIDENCE_DIR`. Run artifacts (logs, evidence files)
    /// go here and never into the source tree (REQ-WT-05). Location is
    /// platform-owned, not agent-chosen. The engine issues it to EVERY
    /// execution — a read-only role included: the exit code, output tail and
    /// live transcript written here are the PLATFORM's observation of the run
    /// (REQ-AR-03/07), not the role's output artifact, so reading and writing
    /// roles differ in workspace RIGHTS only, never in whether the run leaves
    /// a trace.
    pub evidence: Option<std::path::PathBuf>,
    /// Response-form correction loop context (REQ-FG-02 AC2): on attempt N>1
    /// the ORIGINAL task context is kept by the unchanged fields above and
    /// this carries `(attempt, full violation list of attempt N-1)`, rendered
    /// as a loud repair section into the prompt. The role process is
    /// sessionless (`--no-session-persistence`) — what the repair prompt does
    /// not carry, the role cannot know (constraint of REQ-FG-02).
    pub repair: Option<(u32, Vec<String>)>,
    /// Humanization template of the role artifact (task 01a1acfe, REQ-HP-04):
    /// the declarative policy from `config/workflow/humanize.yaml`, loaded by
    /// the engine once per run. It drives BOTH halves of the paragraph
    /// protocol: the edibility gate (`artifact_violations`) and the prompt
    /// section that tells the role what a readable paragraph is. A home
    /// without the file behaves like the factory defaults (`Default`).
    pub humanize: HumanizePolicy,
    /// Human task name template (task 01a1ad1d, REQ-TN-05): the same idiom
    /// for the spec's `task_name` field — the mechanical name detector and the
    /// analyst prompt section read THIS, a home without the file
    /// behaves like the factory defaults (`TaskNamePolicy::default()`).
    pub task_name: devai_store::config::TaskNamePolicy,
    /// The PREVIOUS run's driver session this execution CONTINUES instead of
    /// starting over (the «продолжить» door). `None` — a fresh run. A set
    /// value is passed to the driver verbatim (`--resume <session>` for
    /// hermes): the context the earlier attempt built is the whole point, so
    /// the driver must open THAT conversation, not a new one.
    pub resume: Option<String>,
}

/// Keep the TAIL of the role's own output in the run's evidence directory
/// (REQ-AR-03: «фиксирует код возврата и хвост stderr/stdout в evidence»).
/// The ratified answer to the open question is 4096 lines per stream; the
/// file travels with the execution dir and survives any wrapper restart
/// (REQ-AR-07). Best effort by design: a role's answer is never lost because
/// its log tail could not be written, and nothing here touches the checkout.
fn persist_output_tail(evidence: Option<&std::path::Path>, out: &std::process::Output) {
    let Some(dir) = evidence else { return };
    let body = format!(
        "exit: {}\n=== stdout (tail, up to {} lines) ===\n{}\n=== stderr (tail, up to {} lines) ===\n{}\n",
        out.status,
        crate::tail::TAIL_LINES,
        crate::tail::tail_of_bytes(&out.stdout, crate::tail::TAIL_LINES),
        crate::tail::TAIL_LINES,
        crate::tail::tail_of_bytes(&out.stderr, crate::tail::TAIL_LINES),
    );
    if let Err(e) = std::fs::create_dir_all(dir) {
        crate::trace::note_failure("role evidence dir", dir, &e);
        return;
    }
    let path = dir.join("role_output.txt");
    if let Err(e) = std::fs::write(&path, body) {
        crate::trace::note_failure("role output tail", &path, &e);
    }
}

/// The LIVE transcript files of one execution, in its evidence dir. The child
/// process owns these handles, so the files grow (and their mtime moves) WHILE
/// the role works — that is the «время последней активности» and the readable
/// tail a status command reports before the role exits (REQ-AR-07), which is
/// exactly the «а точно идёт?» question this task exists for. On completion
/// they are bounded to the ratified 4096-line tail; `role_output.txt` keeps
/// the settled form (exit code + both tails).
pub const LIVE_STDOUT_FILE: &str = "role_stdout.txt";
pub const LIVE_STDERR_FILE: &str = "role_stderr.txt";

/// The `mock-process` fixture's child command (adapters.rs `mock_process`): a
/// deterministic line on each stream, so a test can assert the tail AND the
/// live transcript of a READ-ONLY run without any provider binary.
const MOCK_PROCESS_SCRIPT: &str = "echo process-fixture-stdout; echo process-fixture-stderr >&2";

/// Run `cmd` with its stdout/stderr aimed INTO the execution's evidence dir
/// when one exists, else capture exactly as before. The returned `Output`
/// carries the same bytes `Command::output` would have captured, so the
/// adapters parse identical input; only the SIDE EFFECT (two files written by
/// the child, readable mid-run) is new. A home where the evidence dir cannot
/// be prepared falls back to in-memory capture — a role never dies because a
/// log could not be opened.
fn run_captured(
    cmd: &mut std::process::Command,
    evidence: Option<&std::path::Path>,
) -> std::io::Result<std::process::Output> {
    let Some(dir) = evidence else {
        return cmd.output();
    };
    if std::fs::create_dir_all(dir).is_err() {
        return cmd.output();
    }
    let open = |name: &str| -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(dir.join(name))
    };
    let (Ok(stdout), Ok(stderr)) = (open(LIVE_STDOUT_FILE), open(LIVE_STDERR_FILE)) else {
        return cmd.output();
    };
    let child_stderr = stderr.try_clone()?;
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(stdout))
        .stderr(std::process::Stdio::from(child_stderr))
        .spawn()?;
    let status = child.wait()?;
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap_or_default();
    let out = std::process::Output {
        status,
        stdout: read(LIVE_STDOUT_FILE),
        stderr: read(LIVE_STDERR_FILE),
    };
    for name in [LIVE_STDOUT_FILE, LIVE_STDERR_FILE] {
        // QA R3: ONE tail rule, and a failed bound is NAMED (our stderr lands
        // in the run's supervisor.log) instead of vanishing — a stream that
        // could not be bounded is a fact about the evidence, not «no output».
        if let Err(e) = crate::tail::trim_to_tail(&dir.join(name), crate::tail::TAIL_LINES) {
            eprintln!("runtime: cannot bound the live transcript: {e}");
        }
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ExecOutput {
    /// Contract-shaped JSON bytes — becomes the artifact body verbatim.
    pub content: Vec<u8>,
    pub summary: Option<String>,
}

/// What the platform OBSERVED when an agent process failed (task 01a1b60c,
/// REQ-AF-01/10): both streams whole (the stored row keeps them untruncated),
/// the exit code, the measured duration and the DRIVER's own journal excerpt
/// for this run. The engine turns this into the bounded event/`agent.failed`
/// record; the adapter never touches the store.
#[derive(Debug, Clone)]
pub struct AgentFailureReport {
    /// Human/platform text — the execution row's `error` carries it WHOLE,
    /// including both streams, so nothing is hidden (REQ-AF-09 AC3).
    pub message: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Structural driver hint for the classifier (`unknown_provider`,
    /// `launch_not_found`); `None` = classify from code + text alone.
    pub hint: Option<&'static str>,
    pub duration_ms: u64,
    /// Bounded excerpt of the driver's own journalled log for THIS run.
    pub driver_log_tail: Option<String>,
    /// Why the journal is absent/empty — an honest note, never a guess.
    pub driver_log_note: Option<String>,
}

impl std::fmt::Display for AgentFailureReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        if !self.stderr.is_empty() {
            write!(f, "\nstderr:\n{}", self.stderr)?;
        } else {
            write!(f, "\nstderr: (empty)")?;
        }
        if !self.stdout.is_empty() {
            write!(f, "\nstdout:\n{}", self.stdout)?;
        } else {
            write!(f, "\nstdout: (empty)")?;
        }
        if let Some(log) = &self.driver_log_tail {
            write!(f, "\ndriver journal:\n{log}")?;
        } else if let Some(note) = &self.driver_log_note {
            write!(f, "\ndriver journal: {note}")?;
        }
        Ok(())
    }
}

impl AgentFailureReport {
    /// True when NEITHER stream carried anything — the 07.11 shape (a bare
    /// `exit status: 2`), where the driver journal is the only evidence
    /// (REQ-AF-01 AC2, REQ-AF-10).
    pub fn output_empty(&self) -> bool {
        self.stdout.trim().is_empty() && self.stderr.trim().is_empty()
    }
}

/// A snapshot of the DRIVER's own journal taken BEFORE the process starts:
/// the platform reads only bytes appended during the run (ratified R1:
/// «платформа читает собственный журнал драйвера за прогон; чужие логи —
/// нет»). The adapter knows the driver's log location; the engine only sees
/// the excerpt.
struct DriverJournal {
    path: Option<std::path::PathBuf>,
    start_len: u64,
    started_at: chrono::DateTime<chrono::Utc>,
}

impl DriverJournal {
    /// The driver's own journal file, if the platform knows one. `hermes`
    /// writes `$HERMES_HOME/logs/errors.log` (default `~/.hermes/logs/...`)
    /// — the file the 07.11 incident was diagnosed in by hand. `HERMES_HOME`
    /// is the profile home (`~/.hermes`) itself, so `logs/` is joined to it
    /// directly; a pre-existing `~/.hermes/.hermes` layout is kept as a
    /// fallback so a wrong guess never hides an existing journal.
    fn path_for(driver: &str) -> Option<std::path::PathBuf> {
        match driver {
            "hermes" => {
                let mut candidates: Vec<std::path::PathBuf> = Vec::new();
                if let Some(home) = std::env::var_os("HERMES_HOME") {
                    let home = std::path::PathBuf::from(home);
                    candidates.push(home.join("logs").join("errors.log"));
                    candidates.push(home.join(".hermes").join("logs").join("errors.log"));
                }
                if let Some(home) = std::env::var_os("HOME") {
                    candidates.push(
                        std::path::PathBuf::from(home)
                            .join(".hermes")
                            .join("logs")
                            .join("errors.log"),
                    );
                }
                let existing = candidates.iter().find(|p| p.is_file()).cloned();
                existing.or_else(|| candidates.into_iter().next())
            }
            _ => None,
        }
    }

    fn snapshot(driver: &str) -> Self {
        let path = Self::path_for(driver);
        let start_len = path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0);
        DriverJournal {
            path,
            start_len,
            started_at: chrono::Utc::now(),
        }
    }

    /// The excerpt of what THIS run appended, bounded to `max_chars` from the
    /// end. Absent file / nothing appended is an honest note (REQ-AF-10 AC3).
    fn tail_since(&self, max_chars: usize) -> (Option<String>, Option<String>) {
        let Some(path) = &self.path else {
            return (
                None,
                Some(
                    "журнал драйвера не найден: платформа не знает файл журнала этого драйвера"
                        .into(),
                ),
            );
        };
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                return (
                    None,
                    Some(format!(
                        "журнал драйвера не прочитан ({}): {e}",
                        path.display()
                    )),
                );
            }
        };
        let appended = if bytes.len() as u64 > self.start_len {
            &bytes[self.start_len as usize..]
        } else {
            &[]
        };
        let text = String::from_utf8_lossy(appended);
        if text.trim().is_empty() {
            return (
                None,
                Some(format!(
                    "журнал драйвера за прогон пуст ({}); прогон начат {}",
                    path.display(),
                    self.started_at
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                )),
            );
        }
        // Журнал hermes — ОБЩИЙ для всех сессий: в него попадают строки чужих
        // подсистем (телеграм-адаптер и т.п.). Они не объясняют этот прогон и
        // читались как «причина падения» — поэтому отбрасываем их, называя
        // число отброшенных строк, а не выдаём шум за улику (16.11).
        let (relevant, dropped) = relevant_journal_lines(&text);
        let source = if dropped > 0 {
            format!(
                "журнал {} за прогон с {} (строк чужих подсистем отброшено: {dropped}):",
                path.display(),
                self.started_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            )
        } else {
            format!(
                "журнал {} за прогон с {}:",
                path.display(),
                self.started_at
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            )
        };
        let bounded = tail_chars(&relevant, max_chars);
        (Some(format!("{source}\n{bounded}")), None)
    }
}

/// Строки журнала, которые МОГУТ объяснить прогон роли: всё, что висит на
/// посторонних подсистемах (телеграм/ватсап/слак-адаптеры, health-пинги), к
/// ответу модели отношения не имеет. Возвращает (текст, сколько строк отброшено).
fn relevant_journal_lines(text: &str) -> (String, usize) {
    const FOREIGN: &[&str] = &[
        "hermes_plugins.platforms",
        "Telegram",
        "WhatsApp",
        "Slack",
        "gateway_heartbeat",
    ];
    let mut kept: Vec<&str> = Vec::new();
    let mut dropped = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if FOREIGN.iter().any(|m| line.contains(m)) {
            dropped += 1;
        } else {
            kept.push(line);
        }
    }
    (kept.join("\n"), dropped)
}

/// How many trailing characters of the driver journal the adapter keeps
/// before the engine applies the DECLARED `driver_log_chars` limit: enough
/// to hold a useful stack, never the whole file (REQ-AF-10 AC4).
const DRIVER_LOG_READ_CHARS: usize = 4000;

/// The bounded tail of a text: the LAST `max_chars` characters (the end of
/// a log is where the cause is), marked when cut. The full text stays on the
/// execution row.
pub fn tail_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    let skip = count - max_chars;
    format!(
        "…(усечено, показаны последние {} символов)\n{}",
        max_chars,
        text.chars().skip(skip).collect::<String>()
    )
}

/// The two protocol halves of a failed role reply (REQ-FG-01, ASM-3):
/// `BadOutput` is a RESPONSE-FORM rejection — the reply did not satisfy the
/// stored reply-shape contract, a cheap fix the SAME role can make;
/// everything else is a provider/process or platform failure the form loop
/// must not consume attempts on (REQ-FG-03, ratified OQ-FG-02/04).
#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    /// The list names the REAL live drivers. `mock-form-*` / `mock-spec-*`
    /// are offline protocol fixtures, deliberately not spelled out here
    /// (they are not operator-selectable drivers — "Not seeded as agents
    /// anywhere", see `AgentRuntime::run`). R6: the text stopped lying once
    /// a second live driver existed.
    #[error("unknown agent provider `{0}` (expected `mock`, `claude` or `hermes`)")]
    UnknownProvider(String),
    #[error("failed to launch agent process: {0}")]
    Io(#[from] std::io::Error),
    #[error("agent error: {0}")]
    Agent(String),
    /// The agent process itself failed, with the observed evidence retained
    /// as data (task 01a1b60c, REQ-AF-01/10): exit code, both streams whole,
    /// duration and the driver-journal excerpt. The engine writes the
    /// `agent.failed` fact from THIS, not by parsing the text.
    #[error("{0}")]
    AgentFailure(Box<AgentFailureReport>),
    /// Form rejection with the FULL structured violation list — every json
    /// path, not truncated to the first (REQ-FG-01 AC2). The joined string
    /// stays in the Display for humans and stored row `error` text; the Vec
    /// is what the loop replays to the role and events carry as data.
    #[error("agent output does not satisfy the contract: {}", .violations.join("; "))]
    BadOutput { violations: Vec<String> },
    /// The PLATFORM's own artifact: a broken stored schema, an assembly the
    /// platform produced and its gate rejects. Never replayed to the role
    /// (REQ-FG-03 AC2) — the role is not guilty of a shape the platform
    /// assembled; retrying it would spend role cycles on a platform bug.
    #[error("platform contract/assembly error: {0}")]
    Platform(String),
}

impl AdapterError {
    /// The stored `failure_class` for this error (REQ-FG-01/03): form vs
    /// provider vs platform, as data on the execution row — an operator
    /// answers "form rejection or role failure?" without parsing text.
    pub fn failure_class(&self) -> &'static str {
        match self {
            AdapterError::BadOutput { .. } => devai_core::types::failure_class::RESPONSE_FORM,
            // Процесс убит сигналом — это остановка извне, а не отказ провайдера:
            // иначе карточка говорит «провайдер», а консоль показывает работу.
            AdapterError::AgentFailure(r) if r.hint == Some("killed_by_signal") => {
                devai_core::types::failure_class::KILLED
            }
            AdapterError::Agent(_)
            | AdapterError::AgentFailure(_)
            | AdapterError::Io(_)
            | AdapterError::UnknownProvider(_) => devai_core::types::failure_class::PROVIDER,
            AdapterError::Platform(_) => devai_core::types::failure_class::PLATFORM,
        }
    }
}

pub struct AgentRuntime;

/// The engine implements this to HOST the adapter's form-correction loop
/// (OQ-FG-06, ratified: the loop lives in the adapter, which owns reply
/// shape; the host owns the store rows and events, which the adapter must
/// never touch — `adapters` decides the protocol, the engine keeps
/// sovereignty). Every adapter attempt reports through these three calls so
/// the loop is observable as data: one execution row per attempt.
pub trait FormLoopHost {
    /// A provider attempt is about to run: open its execution row
    /// (`attempt` is 1-based; a new RoleExecution row per attempt).
    fn attempt_started(&mut self, attempt: u32);
    /// The attempt was rejected by the FORM gate: close its row as failed
    /// with class `response_form` and record the FULL violation list — a
    /// loud event, never a silent retry (REQ-FG-02, REQ-FG-07).
    fn attempt_rejected(&mut self, attempt: u32, violations: &[String]);
    /// The attempt failed for a NON-form reason (provider/process/platform):
    /// close its row with the given failure class. The loop does NOT
    /// continue — form attempts are never spent on provider failures
    /// (REQ-FG-03).
    fn attempt_failed(&mut self, attempt: u32, class: &'static str, error: &str);

    /// GDE писать улики этой попытки. Каждая попытка — своя строка прогона, а
    /// значит и свой каталог: иначе переспросы делят один `usage.json` с первой
    /// попыткой, и их расход (десятки миллионов токенов) невидим построчно, а
    /// сессия переспроса не находится для «продолжить» (16.11).
    fn attempt_evidence(&mut self, _attempt: u32) -> Option<std::path::PathBuf> {
        None
    }
}

/// Terminal result of [`AgentRuntime::run_with_form_loop`].
#[derive(Debug)]
pub enum RunOutcome {
    /// A contract-valid reply; its attempt row stays open for the engine to
    /// finish (stamp / assembly / publish may still fail it honestly).
    Output(ExecOutput),
    /// Every allowed attempt was rejected on FORM; `violations` is the last
    /// attempt's FULL list — what the escalation question carries (OQ-FG-08).
    FormExhausted {
        attempts: u32,
        violations: Vec<String>,
    },
    /// A non-form failure; its row was closed by the host. No attempt
    /// budget was consumed beyond the failing call (REQ-FG-03).
    Failed(AdapterError),
}

impl AgentRuntime {
    pub fn run(req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        match req.provider.as_str() {
            "mock" => Self::mock(req),
            "claude" => Self::claude(req),
            "hermes" => Self::hermes(req),
            // Test/protocol fixtures for the form loop, in the same spirit as
            // `mock` (offline, deterministic): `mock-form-flaky` violates the
            // contract on its FIRST answer and fixes the FORM (never the
            // substance) on every re-reply — the synthetic-incident drive for
            // REQ-FG-02 AC1; `mock-form-broken` violates on every attempt,
            // driving exhaustion/escalation. Not seeded as agents anywhere.
            "mock-form-flaky" => Self::mock_form_flaky(req),
            "mock-form-broken" => Self::mock_form_broken(req),
            "mock-spec-noecho" => Self::mock_spec_no_echo(req),
            // FIXTURES гейта круга «анализ ↔ проверка» (offline, deterministic):
            // отчёт, который на ПЕРВОЙ версии требований несёт замечание
            // объявленного веса, а на следующих — нет. Так тест видит ровно
            // ОДИН круг: вес открывает его, проверка следующей версии проходит.
            // Not seeded as agents anywhere.
            "mock-review-blocker" => Self::mock_review_findings(
                req,
                "blocker",
                "MOCK-BLOCKER: противоречие в требованиях",
            ),
            "mock-review-major" => {
                Self::mock_review_findings(req, "major", "MOCK-MAJOR: границы не описаны")
            }
            // The AGENT-FAILURE fixture (task 01a1b60c): a deterministic
            // provider-class refusal shaped like the 07.11 incident — bare
            // exit 2, EMPTY streams, the 404 text only in the process
            // message. Proves the `agent.failed` path without a network or a
            // live driver; never seeded as an agent.
            "mock-agent-fail" => Self::mock_agent_fail(req),
            // Real-child fixture: proves a run's evidence is written for a
            // READ-ONLY role too (see `mock_process`).
            "mock-process" => Self::mock_process(req),
            other => Err(AdapterError::UnknownProvider(other.to_string())),
        }
    }

    /// THE response-form correction loop (REQ-FG-02): run the role; if the
    /// reply is rejected on FORM, hand the SAME role its full violation list
    /// for a re-reply (fresh sessionless process — the repair prompt must
    /// carry the context, `ExecRequest::repair`), up to `max_repair_attempts`
    /// re-prompts on top of the initial call. While attempts remain nothing
    /// fails at all; on exhaustion the caller escalates (OQ-FG-08) or, with
    /// `max_repair_attempts = 0`, behaves exactly as before the loop existed
    /// (REQ-FG-04 AC2). A non-form error aborts immediately (REQ-FG-03).
    /// The loop publishes nothing: rejected bodies never become artifacts
    /// (REQ-FG-07 AC2).
    pub fn run_with_form_loop(
        req: &ExecRequest,
        max_repair_attempts: u32,
        host: &mut dyn FormLoopHost,
    ) -> RunOutcome {
        let total = 1 + max_repair_attempts;
        let mut req = req.clone();
        let mut violations: Vec<String> = Vec::new();
        for attempt in 1..=total {
            host.attempt_started(attempt);
            if let Some(dir) = host.attempt_evidence(attempt) {
                req.evidence = Some(dir);
            }
            req.repair = if attempt == 1 {
                None
            } else {
                Some((attempt, violations.clone()))
            };
            match Self::run(&req) {
                Ok(out) => return RunOutcome::Output(out),
                Err(AdapterError::BadOutput { violations: v }) => {
                    host.attempt_rejected(attempt, &v);
                    violations = v;
                    if attempt == total {
                        return RunOutcome::FormExhausted {
                            attempts: attempt,
                            violations,
                        };
                    }
                }
                Err(e) => {
                    let (class, text) = (e.failure_class(), e.to_string());
                    host.attempt_failed(attempt, class, &text);
                    return RunOutcome::Failed(e);
                }
            }
        }
        unreachable!("the loop returns on every attempt")
    }

    // -----------------------------------------------------------------
    // claude: headless CLI call, text -> contract JSON
    // -----------------------------------------------------------------

    /// Вход прогона — такая же улика, как выход: без него нельзя ни понять,
    /// что роль получила на доработку, ни сверить её отчёт с заданием. Пишем
    /// ровно тот промпт, который ушёл процессу (жалоба 18.11: «не видно, что
    /// пришло от ревьювера аналитику на круге»).
    fn remember_prompt(req: &ExecRequest, user: &str) {
        if let Some(dir) = req.evidence.as_deref() {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(dir.join("prompt.txt"), user.as_bytes());
        }
    }

    fn claude(req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        let system = build_system_prompt(&req.role);
        let contract = req
            .role
            .output_contract
            .as_ref()
            .map(|c| (c.name.as_str(), c.version));
        let mut user = build_user_prompt(
            &req.title,
            &req.business,
            &req.inputs,
            contract,
            req.contract_schema.as_deref(),
        );
        // Attempt N+1 of the form loop: original context (kept above by the
        // unchanged request fields) PLUS the full violation list of attempt
        // N-1... as data (REQ-FG-02 AC2). The sessionless process can only
        // repair what this prompt carries.
        if let Some((attempt, violations)) = &req.repair {
            user.push_str(&form_repair_section(*attempt, violations));
        }
        // REQ-HP-04: the humanization template is config, delivered to the
        // role verbatim from the loaded policy — only for contracts whose
        // schema actually requires the paragraph (the gate and the prompt
        // state the same obligation, never one without the other).
        if let Some(section) = crate::humanize::template_section(
            &req.humanize,
            req.contract_schema.as_deref(),
            &req.business,
        ) {
            user.push_str(&section);
        }
        // REQ-TN-05 (task 01a1ad1d): the task-name template is config too —
        // delivered to the role exactly where the gate enforces the field
        // (the humanize discipline: one prompt half, one gate half, one file).
        if let Some(section) = crate::taskname::template_section(
            &req.task_name,
            req.contract_schema.as_deref(),
            &crate::humanize::paragraph_language(&req.humanize, &req.business),
        ) {
            user.push_str(&section);
        }

        // The role's declarative `tools` (config/roles/*.yaml) decide what the
        // provider process may touch. No tools declared == pure text answer.
        let tools = claude_tools_for(&req.role);
        Self::remember_prompt(req, &user);
        let mut cmd = std::process::Command::new("claude");
        cmd.arg("-p")
            .arg(&user)
            .arg("--output-format")
            .arg("json")
            .arg("--no-session-persistence");
        if tools.is_empty() {
            cmd.arg("--allowedTools").arg("");
        } else {
            cmd.arg("--allowedTools").args(&tools);
        }
        if let Some(ws) = &req.workspace {
            cmd.current_dir(ws);
        }
        // REQ-WT-05: the run-artifact sink is platform-declared and exported
        // to the process; the agent never chooses where its logs go.
        if let Some(ev) = &req.evidence {
            cmd.env("DEVAI_EVIDENCE_DIR", ev);
        }
        if !system.is_empty() {
            cmd.arg("--append-system-prompt").arg(system);
        }
        if !req.model.is_empty() {
            cmd.arg("--model").arg(&req.model);
        }
        // the ratified OQ-6 answer: the reasoning level is part of the bundle; claude spells
        // it `--effort`. An empty level is refused by the engine before a
        // bundle run starts, so this is never a "use the default" signal.
        if !req.reasoning.is_empty() {
            cmd.arg("--effort").arg(&req.reasoning);
        }

        let journal = DriverJournal::snapshot("claude");
        let started = std::time::Instant::now();
        let out = run_captured(&mut cmd, req.evidence.as_deref()).map_err(|e| {
            AdapterError::AgentFailure(Box::new(AgentFailureReport {
                message: format!("failed to launch `claude`: {e}"),
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                hint: if e.kind() == std::io::ErrorKind::NotFound {
                    Some("launch_not_found")
                } else {
                    None
                },
                duration_ms: started.elapsed().as_millis() as u64,
                driver_log_tail: None,
                driver_log_note: Some(
                    "процесс не запустился — журнала драйвера за прогон нет".into(),
                ),
            }))
        })?;
        persist_output_tail(req.evidence.as_deref(), &out);
        if !out.status.success() {
            let (driver_log_tail, driver_log_note) = journal.tail_since(DRIVER_LOG_READ_CHARS);
            return Err(AdapterError::AgentFailure(Box::new(AgentFailureReport {
                message: format!("`claude` exited with {}", out.status),
                exit_code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).to_string(),
                hint: None,
                duration_ms: started.elapsed().as_millis() as u64,
                driver_log_tail,
                driver_log_note,
            })));
        }
        let envelope: Value = serde_json::from_slice(&out.stdout).map_err(|e| {
            AdapterError::Agent(format!("cannot parse `claude` json envelope: {e}"))
        })?;
        if envelope
            .get("is_error")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let msg = envelope
                .get("result")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown agent error");
            let (driver_log_tail, driver_log_note) = journal.tail_since(DRIVER_LOG_READ_CHARS);
            return Err(AdapterError::AgentFailure(Box::new(AgentFailureReport {
                message: format!("`claude` reported is_error: {msg}"),
                exit_code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).to_string(),
                hint: None,
                duration_ms: started.elapsed().as_millis() as u64,
                driver_log_tail,
                driver_log_note,
            })));
        }
        let text = envelope
            .get("result")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AdapterError::Agent("envelope has no `result` field".into()))?;
        // OQ-FG-02 (ratified): an unextractable / unparseable reply IS the
        // form class — the adapter already distinguishes it from a provider
        // failure above — so the loop can repair it. Left as an Agent-class
        // error, 'agent reply contains no JSON object' would keep eating the
        // full role re-run, which is exactly this task's incident.
        let json = extract_json_object(text).ok_or_else(|| AdapterError::BadOutput {
            violations: vec!["agent reply contains no JSON object".into()],
        })?;
        let parsed: Value = serde_json::from_str(&json).map_err(|e| AdapterError::BadOutput {
            violations: vec![format!("extracted object is not valid JSON: {e}")],
        })?;
        validate_reply(
            &json,
            req.contract_schema.as_deref(),
            &req.humanize,
            &req.task_name,
        )?;
        Ok(ExecOutput {
            content: json.into_bytes(),
            summary: summarize(contract.map(|c| c.0), &parsed),
        })
    }

    // -----------------------------------------------------------------
    // hermes: headless one-shot CLI call, bare text -> contract JSON
    // -----------------------------------------------------------------

    /// Drive the Hermes CLI one-shot. Interface facts were checked against
    /// the live `hermes --help` (ratified requirements approval): `-z
    /// PROMPT` prints ONLY the final response text to stdout (no banner,
    /// no session line); `--usage-file PATH` writes the JSON usage report
    /// after a `-z` run — even when the run fails; `-m MODEL` /
    /// `--provider PROVIDER` / `-t TOOLSETS` scope one invocation. The
    /// envelope difference from `claude` (ASM-3) is the ONLY difference on
    /// the reply path: there is no `{"result": ...}` JSON envelope to
    /// unwrap, so contract validation starts directly at
    /// `extract_json_object` on the raw stdout text. Everything after that
    /// — extract, gate, form class, summary — is the shared claude path
    /// (provider-agnostic contract layer, R1). A non-zero exit is the
    /// provider-class failure (`Agent`), never a form rejection, so the
    /// loop spends no attempts on it (REQ-FG-03, R1 AC3).
    fn hermes(req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        // Driver identity is single-sourced in `PROVIDER_HERMES`: the PATH
        // binary and the registry provider key are spelled by one const.
        let argv = Self::hermes_argv(req)?;
        // Вход прогона как улика: ровно тот промпт, что ушёл драйверу.
        if let Some(prompt) = argv.get(1) {
            Self::remember_prompt(req, prompt);
        }
        let mut cmd = std::process::Command::new(PROVIDER_HERMES);
        cmd.args(&argv);
        // R4 / REQ-WT-02 AC1: cwd is the platform workspace (the isolation
        // worktree for a writing role), identical mechanics to claude —
        // never an agent-chosen directory.
        if let Some(ws) = &req.workspace {
            cmd.current_dir(ws);
        }
        // REQ-WT-05 (R4): the run-artifact sink is platform-declared and
        // exported; the agent does not choose where its logs go.
        if let Some(ev) = &req.evidence {
            cmd.env("DEVAI_EVIDENCE_DIR", ev);
        }
        // Ratified OQ-5: no `--ignore-user-config` / `--safe-mode` by
        // default — the inference keys live in hermes' own user config, and
        // forcing isolation would break the R3 premise (keys outside the
        // store). An operator who wants a hermetised agent keeps that
        // choice in hermes config, out of platform argv.
        let journal = DriverJournal::snapshot(PROVIDER_HERMES);
        let started = std::time::Instant::now();
        let out = run_captured(&mut cmd, req.evidence.as_deref()).map_err(|e| {
            AdapterError::AgentFailure(Box::new(AgentFailureReport {
                message: format!("failed to launch `{PROVIDER_HERMES}`: {e}"),
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                hint: if e.kind() == std::io::ErrorKind::NotFound {
                    Some("launch_not_found")
                } else {
                    None
                },
                duration_ms: started.elapsed().as_millis() as u64,
                driver_log_tail: None,
                driver_log_note: Some(
                    "процесс не запустился — журнала драйвера за прогон нет".into(),
                ),
            }))
        })?;
        persist_output_tail(req.evidence.as_deref(), &out);
        if !out.status.success() {
            let (driver_log_tail, driver_log_note) = journal.tail_since(DRIVER_LOG_READ_CHARS);
            return Err(AdapterError::AgentFailure(Box::new(AgentFailureReport {
                message: match out.status.code() {
                    Some(_) => format!("`{PROVIDER_HERMES}` exited with {}", out.status),
                    // Сигнал — это ВНЕШНЯЯ остановка, а не отказ модели: так и
                    // пишем, и так и классифицируем.
                    None => format!(
                        "`{PROVIDER_HERMES}` остановлен сигналом ({}) — процесс убит извне,                          ответа модели нет",
                        out.status
                    ),
                },
                exit_code: out.status.code(),
                stdout: String::from_utf8_lossy(&out.stdout).to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).to_string(),
                hint: if out.status.code().is_none() {
                    Some("killed_by_signal")
                } else {
                    None
                },
                duration_ms: started.elapsed().as_millis() as u64,
                driver_log_tail,
                driver_log_note,
            })));
        }
        Self::hermes_text_to_output(req, &String::from_utf8_lossy(&out.stdout))
    }

    /// The hermes reply path, pure and offline-testable (R7): bare stdout
    /// text -> contract-shaped output, form failures carry the violation
    /// list exactly as the claude envelope path does.
    fn hermes_text_to_output(req: &ExecRequest, text: &str) -> Result<ExecOutput, AdapterError> {
        // OQ-FG-02 (ratified) applies unchanged: unextractable text IS the
        // form class — the same repairable rejection as on claude.
        let json = extract_json_object(text).ok_or_else(|| AdapterError::BadOutput {
            violations: vec!["agent reply contains no JSON object".into()],
        })?;
        let parsed: Value = serde_json::from_str(&json).map_err(|e| AdapterError::BadOutput {
            violations: vec![format!("extracted object is not valid JSON: {e}")],
        })?;
        validate_reply(
            &json,
            req.contract_schema.as_deref(),
            &req.humanize,
            &req.task_name,
        )?;
        let contract = req.role.output_contract.as_ref().map(|c| c.name.as_str());
        Ok(ExecOutput {
            content: json.into_bytes(),
            summary: summarize(contract, &parsed),
        })
    }

    // -----------------------------------------------------------------
    // hermes: pure argv/prompt builders (R7 AC: no live binary needed)
    // -----------------------------------------------------------------

    /// Glue the role framing into the ONE prompt string (`-z` takes a
    /// single prompt; there is no `--append-system-prompt` analog in the
    /// live usage — ratified OQ-3). System section first, then the task
    /// body built by the SAME `build_user_prompt` the claude path uses,
    /// repair section included (REQ-FG-02 AC2: the session-independent
    /// one-shot can only fix its form from what this text carries).
    fn hermes_prompt(req: &ExecRequest) -> String {
        let system = build_system_prompt(&req.role);
        let contract = req
            .role
            .output_contract
            .as_ref()
            .map(|c| (c.name.as_str(), c.version));
        let mut user = build_user_prompt(
            &req.title,
            &req.business,
            &req.inputs,
            contract,
            req.contract_schema.as_deref(),
        );
        if let Some((attempt, violations)) = &req.repair {
            user.push_str(&form_repair_section(*attempt, violations));
        }
        // REQ-HP-04: the SAME declarative template the claude path delivers
        // — one prompt half, one gate half, one source of truth (the file).
        if let Some(section) = crate::humanize::template_section(
            &req.humanize,
            req.contract_schema.as_deref(),
            &req.business,
        ) {
            user.push_str(&section);
        }
        // REQ-TN-05 (task 01a1ad1d): the task-name template is config too —
        // delivered to the role exactly where the gate enforces the field
        // (the humanize discipline: one prompt half, one gate half, one file).
        if let Some(section) = crate::taskname::template_section(
            &req.task_name,
            req.contract_schema.as_deref(),
            &crate::humanize::paragraph_language(&req.humanize, &req.business),
        ) {
            user.push_str(&section);
        }
        if system.is_empty() {
            return user;
        }
        format!("=== ROLE (system instructions) ===\n{system}\n\n=== TASK ===\n{user}")
    }

    /// The prompt of a CONTINUED execution: the role's brief is already in the
    /// session that is being resumed, so sending it again would only spend the
    /// context twice. What the role needs is the one fact the session cannot
    /// know — that this is a continuation — and the rule that still binds:
    /// finish honestly or say what is left.
    fn hermes_continuation_prompt() -> String {
        "Продолжай с того места, где остановился. Контекст этой сессии — твоя \
         предыдущая попытка на этой же задаче: не пересказывай сделанное и не \
         перечитывай заново то, что уже выяснено. Доведи работу до состояния, \
         которое можно честно опубликовать отчётом; если снова не успеваешь — \
         прямо перечисли, что осталось несделанным."
            .to_string()
    }

    /// Pure argv builder for one `hermes -z` invocation. Flag sources are
    /// the ratified set: `-m` from `ExecRequest.model` (R3), `--provider`
    /// from `provider_override` only when it is a real override (OQ-4),
    /// `-t` from the capability table below (R2/OQ-2), `--usage-file`
    /// inside the platform evidence dir whenever one exists — and the engine
    /// now issues one to EVERY execution, reading roles included, because
    /// usage is a cost fact the platform collects about the run, not an
    /// artifact the role produces. The flag is absent only when the request
    /// carries no evidence path at all (a bare driver/probe call).
    fn hermes_argv(req: &ExecRequest) -> Result<Vec<String>, AdapterError> {
        // A continued run carries its brief in the session it resumes; only a
        // fresh run needs the full prompt.
        let prompt = match req.resume.as_deref() {
            Some(s) if !s.is_empty() => Self::hermes_continuation_prompt(),
            _ => Self::hermes_prompt(req),
        };
        let mut argv = vec!["-z".to_string(), prompt];
        let toolsets = hermes_toolsets_for(&req.role)?;
        // R2: empty `tools:` == run without `-t` (hermes keeps its own
        // configured posture; the operator's user config is not silently
        // rewritten by the platform — consistent with OQ-5).
        if !toolsets.is_empty() {
            argv.push("-t".into());
            argv.push(toolsets.join(","));
        }
        if !req.model.is_empty() {
            argv.push("-m".into());
            argv.push(req.model.clone());
        }
        if has_provider_override(&req.provider_override) {
            argv.push("--provider".into());
            argv.push(req.provider_override.clone());
        }
        // the ratified OQ-6 answer: the level rides hermes' own flag (part of the selection).
        if !req.reasoning.is_empty() {
            argv.push("--reasoning".into());
            argv.push(req.reasoning.clone());
        }
        if let Some(path) = hermes_usage_path(req) {
            argv.push("--usage-file".into());
            argv.push(path.display().to_string());
        }
        // Continue an existing conversation: the earlier attempt's context is
        // the point of the «продолжить» door, so the driver opens THAT
        // session instead of starting a new one.
        if let Some(session) = req.resume.as_deref().filter(|s| !s.is_empty()) {
            argv.push("--resume".into());
            argv.push(session.to_string());
        }
        Ok(argv)
    }
}

/// File name of the collected usage report inside the evidence dir (R5).
const HERMES_USAGE_FILE: &str = "usage.json";

/// The usage path when this execution HAS a platform evidence dir;
/// `None` exactly when it does not (a bare driver/probe call without a run
/// behind it). Run executions — reading roles included — always carry one,
/// so the cost report of a run is collected the same way whoever produced it.
pub fn hermes_usage_path(req: &ExecRequest) -> Option<std::path::PathBuf> {
    req.evidence.as_ref().map(|ev| ev.join(HERMES_USAGE_FILE))
}

/// The usage report path inside a PLATFORM EVIDENCE DIR (REQ-USG-01): the same
/// address `--usage-file` is given for the attempt being run, and the address
/// the engine reads afterwards for every attempt row of the stage — one
/// spelling of the file name, so the writer and the reader cannot drift.
pub fn usage_report_path(evidence: &std::path::Path) -> std::path::PathBuf {
    evidence.join(HERMES_USAGE_FILE)
}

/// The canonical DRIVER key of this adapter (the second literal of the
/// quality audit's arch/no-magic item 7, spelled once with its justification):
/// exactly `"hermes"` because one value has three faces that must stay
/// identical — (1) the provider string the operator registers with
/// `devai agent add --provider hermes` (R6), (2) the binary name on PATH
/// invoked by `Self::hermes`, (3) the `"hermes"` arm in `AgentRuntime::run`.
/// Rust forbids `&str` consts in match patterns, so the run arm keeps the
/// literal; every COMPARISON and the binary name go through this const, so
/// the usage-expectation cannot silently drift from the driver that was
/// actually selected (drift = cost-as-fact quietly stops being collected).
const PROVIDER_HERMES: &str = "hermes";

/// R5 / ratified OQ-7: the usage report is EXPECTED only from a `hermes`
/// run inside a platform evidence dir. The engine asks THIS (the provider
/// vocabulary lives in the driver, the engine only writes the event —
/// sovereignty discipline) and records the ABSENCE as a loud fact event,
/// never silence: silence would defeat the very reason usage was
/// introduced — cost as an observable execution fact.
pub fn expects_usage_report(req: &ExecRequest) -> Option<std::path::PathBuf> {
    if req.provider == PROVIDER_HERMES {
        hermes_usage_path(req)
    } else {
        None
    }
}

/// Capability -> toolset names for hermes (ratified OQ-2 table): `file` =
/// read/write/patch/search files, `terminal` = command execution + process
/// management — names verified against the hermes toolset registry
/// (`~/.hermes/hermes-agent/toolsets.py`). The driver only ever spells
/// names from this const table, so a bogus `-t` value (`invalid_params` at
/// hermes runtime) cannot reach argv by construction. This is the DRIVER
/// translation layer, in the same spirit as `claude_tools_for` — WHICH
/// capabilities a role has stays config.
///
/// Unknown capabilities fail LOUDLY at argv assembly (OQ-2: an unknown
/// capability does not silently pass) — silently granting nothing could
/// let a role that believes it has tools run with none. `Platform` class:
/// the role config and the driver table are out of sync, a platform-side
/// assembly fact; never replayed to the role, never burns a form attempt
/// (REQ-FG-03). `api:*` capabilities are the DECLARED no-tool affordances
/// of the platform vocabulary (R2 AC: `api:project-knowledge`,
/// `api:artifacts` grant nothing on any CLI driver) — known, not a mapping
/// gap, hence not an error.
const HERMES_TOOLSET_FILE: &str = "file";
const HERMES_TOOLSET_TERMINAL: &str = "terminal";

fn hermes_toolsets_for(role: &RoleDefinition) -> Result<Vec<String>, AdapterError> {
    let mut out: Vec<String> = Vec::new();
    for cap in &role.tools {
        match cap.as_str() {
            "filesystem:read" | "filesystem:read-write" => out.push(HERMES_TOOLSET_FILE.into()),
            "git" => out.push(HERMES_TOOLSET_TERMINAL.into()),
            other if other.starts_with("shell:") => out.push(HERMES_TOOLSET_TERMINAL.into()),
            other if other.starts_with("api:") => {}
            other => {
                return Err(AdapterError::Platform(format!(
                    "role `{}` declares capability `{other}`, which has no known hermes toolset mapping: refusing to build argv (extend the driver table or fix the role config — no silent grant, no silent drop)",
                    role.slug
                )));
            }
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// The sentinel `AgentInstance.runtime` value meaning NO LLM-provider
/// override: `devai agent add --runtime`
/// writes exactly this string as its CLI default
/// (`crates/devai-cli/src/main.rs`, `default_value = "local"`) whenever the
/// operator named no provider. The value is domain knowledge — WHICH string
/// counts as "absent" — so it is spelled once, here, not inline in the
/// comparison (same discipline as `START_TOLERANCE_SECS` in liveness.rs):
/// if the CLI default ever changes, this const is the single place the
/// driver learns about it. `local` is not a hermes provider name; passing
/// it through would make the R6 flow die in hermes' provider validation.
const RUNTIME_NO_PROVIDER: &str = "local";

/// Ratified OQ-4, reconciled with R6 AC: `--provider` is passed only for a
/// REAL override. Empty means absence; the neutral `devai agent add`
/// default (`RUNTIME_NO_PROVIDER`) means absence too. A named provider
/// (`--runtime anthropic|openrouter|...`) is passed through verbatim.
/// `pub(crate)` because the model-bundle probe launches the SAME driver and
/// must not spell a second, drifting copy of the emptiness rule (REQ-MS-03).
pub(crate) fn has_provider_override(s: &str) -> bool {
    !s.is_empty() && s != RUNTIME_NO_PROVIDER
}

impl AgentRuntime {
    // -----------------------------------------------------------------
    // mock: deterministic, offline, contract-valid outputs
    // -----------------------------------------------------------------

    fn mock(req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        let name = req
            .role
            .output_contract
            .as_ref()
            .map(|c| c.name.as_str())
            .unwrap_or("other");
        let json: Value = match name {
            // У постановщика нет своего дела кроме чек-листа: mock всегда
            // признаёт постановку годной, чтобы фикстуры шли дальше.
            "statement-review" => serde_json::json!({
                "verdict": "APPROVED",
                "human_paragraph": "Сейчас постановка проверена офлайн-заглушкой: названы пользователь, наблюдаемый результат, границы и объём работы, поэтому аналитику не придётся ничего домысливать. После этой проверки задача переходит к анализу, где появится первая версия требований с вопросами к человеку.",
                "checklist": [],
                "questions": [],
            }),
            "requirements-specification" => serde_json::json!({
                "task_id": req.task_id.to_string(),
                "version": 1,
                "source": "mock runtime",
                "human_paragraph": mock_human_paragraph(),
                // REQ-TN-02: the human signboard is part of the mock's
                // contract-shaped reply — deterministic from the task's
                // formal title, inside the factory window.
                "task_name": mock_task_name(&req.title, req.task_name.max_chars),
                "business_description": req.business,
                "requirements": [{
                    "id": "R1",
                    "statement": format!("Deliver: {}", one_line(&req.title)),
                    "acceptance_criteria": ["The produced result satisfies the business description."],
                    "constraints": [],
                    "depends_on": [],
                }],
                "open_questions": [],
                "unknowns": ["mock runtime: unknowns not analysed"],
                "assumptions": ["The business description is complete enough for a minimal cycle."],
                "change_history": [],
            }),
            "review-report" => serde_json::json!({
                "verdict": "APPROVED",
                "human_paragraph": mock_human_paragraph(),
                "summary": format!("mock review of `{}`: no contradictions found", one_line(&req.title)),
                "findings": [{ "severity": "info", "description": "Generated by the mock runtime." }],
            }),
            "implementation-report" => serde_json::json!({
                "branch": "devai/mock",
                "patch": "mock://no-op",
                "human_paragraph": mock_human_paragraph(),
                "test_results": { "status": "PASSED", "detail": "mock runtime executed no real tests" },
                // Input-section labels, echoed deterministically: this is the
                // ratified observation surface (OQ-F precedent) for "the role
                // actually RECEIVES the stored decisions section" — ratified
                // OQ-RAT-1 dogfood; the labels, never their contents.
                "notes": format!("mock implementation of {}; input sections: [{}]", one_line(&req.title), req.inputs.iter().map(|(l, _)| l.split(" (").next().unwrap_or(l)).collect::<Vec<_>>().join(", ")),
            }),
            "quality-report" | "evaluation-assessment" => {
                // The QA agent answers with an evaluation-assessment; the
                // platform (engine) assembles the machine quality report.
                // The mock never fabricates rubric scores offline — its gap
                // record becomes the cited evidence on the assembled checks.
                serde_json::json!({
                    "scores": {},
                    "findings": [],
                    "gaps": [{ "check": "*", "reason": "mock runtime: offline assessment performs no rubric scoring" }],
                })
            }
            "decision-record" => serde_json::json!({
                "verdict": "ACCEPT",
                "rationale": "mock aggregation: all audits passed",
            }),
            _ => serde_json::json!({ "mock": true, "role": req.role.slug }),
        };
        let text =
            serde_json::to_vec_pretty(&json).map_err(|e| AdapterError::Agent(e.to_string()))?;
        validate_reply(
            &String::from_utf8_lossy(&text),
            req.contract_schema.as_deref(),
            &req.humanize,
            &req.task_name,
        )
        // Seed/schema drift is a PLATFORM bug, not the fixture role's
        // form error — it must not burn loop re-prompts (REQ-FG-03).
        .map_err(|e| {
            AdapterError::Platform(format!("mock output invalid (seed/schema drift): {e}"))
        })?;
        Ok(ExecOutput {
            content: text,
            summary: summarize(Some(name), &json),
        })
    }

    /// FIXTURE гейта круга: отчёт проверки, несущий ОДНО замечание заданного
    /// веса на первой версии требований и ни одного — на следующих. Роль
    /// ведёт себя детерминированно, поэтому круг открывается ровно один раз и
    /// прогон не уходит в вечную петлю анализа.
    fn mock_review_findings(
        req: &ExecRequest,
        severity: &str,
        description: &str,
    ) -> Result<ExecOutput, AdapterError> {
        let first_round = req.inputs.iter().any(|(label, _)| label.ends_with(" v1"));
        let json = if first_round {
            serde_json::json!({
                "verdict": "NEEDS_REVISION",
                "human_paragraph": mock_human_paragraph(),
                "summary": format!("mock review of `{}`: one `{severity}` remark", one_line(&req.title)),
                "findings": [{ "severity": severity, "description": description }],
            })
        } else {
            serde_json::json!({
                "verdict": "APPROVED",
                "human_paragraph": mock_human_paragraph(),
                "summary": format!("mock review of `{}`: no contradictions found", one_line(&req.title)),
                "findings": [{ "severity": "info", "description": "Generated by the mock runtime." }],
            })
        };
        let text =
            serde_json::to_vec_pretty(&json).map_err(|e| AdapterError::Agent(e.to_string()))?;
        validate_reply(
            &String::from_utf8_lossy(&text),
            req.contract_schema.as_deref(),
            &req.humanize,
            &req.task_name,
        )
        .map_err(|e| {
            AdapterError::Platform(format!("mock output invalid (seed/schema drift): {e}"))
        })?;
        Ok(ExecOutput {
            content: text,
            summary: summarize(Some("review-report"), &json),
        })
    }

    /// The AGENT-FAILURE fixture (task 01a1b60c): the 07.11 shape — a bare
    /// non-zero exit, EMPTY streams, the provider text only in the process
    /// message. `_req` is unused: the failure is deterministic.
    fn mock_agent_fail(_req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        Err(AdapterError::AgentFailure(Box::new(AgentFailureReport {
            message: "`mock-agent-fail` exited with exit status: 2: 404 Model not exist".into(),
            exit_code: Some(2),
            stdout: String::new(),
            stderr: String::new(),
            hint: None,
            duration_ms: 1,
            driver_log_tail: None,
            driver_log_note: Some(
                "журнал драйвера не найден: платформа не знает файл журнала этого драйвера".into(),
            ),
        })))
    }

    /// Protocol fixture: first answer violates the stored contract, every
    /// re-reply (a request carrying `repair`) answers in the same shape as
    /// `mock` — a role that FIXES THE FORM, not the substance. Drives the
    /// synthetic incident of REQ-FG-02 AC1 offline and deterministically.
    fn mock_form_flaky(req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        if req.repair.is_some() {
            return Self::mock(req);
        }
        Self::mock_form_broken(req)
    }

    /// Protocol fixture for REQ-FG-06 / ratified OQ-FG-07: the analyst
    /// answers in a fully LEGAL @2 shape but SKIPS the echo fields
    /// (`task_id`, `business_description`) — exactly the form @2 exists to
    /// allow, so the platform-side stamping is what fills them. Every other
    /// role behaves like plain `mock`.
    fn mock_spec_no_echo(req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        if req.role.slug != "requirements-analyst" {
            return Self::mock(req);
        }
        let out = Self::mock(req)?;
        let mut body: Value =
            serde_json::from_slice(&out.content).map_err(|e| AdapterError::Agent(e.to_string()))?;
        let obj = body
            .as_object_mut()
            .ok_or_else(|| AdapterError::Agent("mock spec reply is not an object".to_string()))?;
        obj.remove("task_id");
        obj.remove("business_description");
        let text =
            serde_json::to_vec_pretty(&body).map_err(|e| AdapterError::Agent(e.to_string()))?;
        // LEGAL under @2 precisely because the echo fields are optional and
        // declared (OQ-FG-03/07) — a schema regression would fail this here,
        // loudly, not silently at the stamp.
        validate_reply(
            &String::from_utf8_lossy(&text),
            req.contract_schema.as_deref(),
            &req.humanize,
            &req.task_name,
        )
        .map_err(|e| {
            AdapterError::Platform(format!(
                "no-echo fixture invalid under the stored schema: {e}"
            ))
        })?;
        Ok(ExecOutput {
            content: text,
            summary: out.summary,
        })
    }

    /// Protocol fixture: violates the stored contract on EVERY attempt,
    /// whatever the repair context — drives loop exhaustion (REQ-FG-02 AC3,
    /// OQ-FG-08 escalation) offline.
    fn mock_form_broken(req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        // The historical incident shape: a plausible object missing exactly
        // one required key. Violations come from the SAME gate as real
        // replies — never a hand-written error here.
        let json = serde_json::json!({ "mock": "form-broken", "requirements": [] });
        let text =
            serde_json::to_vec_pretty(&json).map_err(|e| AdapterError::Agent(e.to_string()))?;
        validate_reply(
            &String::from_utf8_lossy(&text),
            req.contract_schema.as_deref(),
            &req.humanize,
            &req.task_name,
        )?;
        // Valid under no stored reply contract (no required keys satisfied);
        // if a test passes no schema at all, manufacture the form failure.
        Err(AdapterError::BadOutput {
            violations: vec!["mock-form-broken: no contract to fail".into()],
        })
    }

    /// Offline PROCESS fixture (REQ-AR-03/07): the reply is `mock`'s
    /// deterministic contract body, but the run goes through a REAL child on
    /// the SAME capture path the live drivers use — [`run_captured`] into the
    /// execution's evidence dir, then [`persist_output_tail`] once it exits.
    /// It exists so a test can prove the platform's observation of a
    /// READ-ONLY role (exit code, bounded tail, live transcript timestamps):
    /// the difference between a reading and a writing role is RIGHTS over the
    /// workspace, never whether the run leaves a trace. Not seeded as an
    /// agent anywhere.
    fn mock_process(req: &ExecRequest) -> Result<ExecOutput, AdapterError> {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", MOCK_PROCESS_SCRIPT]);
        let out = run_captured(&mut cmd, req.evidence.as_deref())?;
        persist_output_tail(req.evidence.as_deref(), &out);
        if !out.status.success() {
            return Err(AdapterError::Agent(format!(
                "`mock-process` exited with {}",
                out.status
            )));
        }
        Self::mock(req)
    }
}

/// The loud repair section of attempt N+1 (REQ-FG-02 AC2): what failed, the
/// FULL violation list verbatim, and the standing null policy (OQ-FG-03
/// strict-write half). Carried in the prompt because the role process is
/// sessionless — the loop has no other channel to say "what to fix".
pub fn form_repair_section(attempt: u32, violations: &[String]) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    let _ = write!(
        s,
        "\nOUTPUT REJECTED BY THE CONTRACT GATE (attempt {attempt}): your previous reply did not pass the stored reply-shape contract. This is a FORM problem, not a judgment of your content — keep the substance and every source-verified fact, fix the shape. Full violation list of the previous attempt:\n"
    );
    for v in violations {
        let _ = writeln!(s, "  - {v}");
    }
    let _ = write!(
        s,
        "Re-emit the COMPLETE JSON object satisfying the schema above: every required key present with its declared type; an optional field you cannot fill is OMITTED entirely — never written as null. Return only the JSON object.\n"
    );
    s
}

/// Translate a role's declarative capability list (`tools:` in
/// `config/roles/<slug>.yaml`) into `claude` CLI tool syntax. This is the
/// provider DRIVER translation, not policy: which capabilities a role has is
/// config; how `claude` spells them is here. Unknown capabilities are ignored
/// — least privilege by construction.
fn claude_tools_for(role: &RoleDefinition) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for cap in &role.tools {
        match cap.as_str() {
            "filesystem:read" => out.extend(["Read", "Grep", "Glob"].iter().map(|s| s.to_string())),
            "filesystem:read-write" => out.extend(
                ["Read", "Grep", "Glob", "Edit", "Write"]
                    .iter()
                    .map(|s| s.to_string()),
            ),
            "git" => out.extend(
                ["Bash(git status:*)", "Bash(git diff:*)", "Bash(git log:*)"]
                    .iter()
                    .map(|s| s.to_string()),
            ),
            "shell:build" => out.push("Bash(cargo build:*)".into()),
            "shell:test" => out.push("Bash(cargo test:*)".into()),
            "shell:lint" => out.push("Bash(cargo clippy:*)".into()),
            _ => {}
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Contract gate: a JSON-Schema draft-07 subset enforced RECURSIVELY —
/// `required` at every object level, `items` schemas through arrays,
/// `minItems` cardinality on arrays, `enum` membership and primitive type
/// checks, with a json path on EACH violation (the full list, never only the
/// first — REQ-FG-01 AC2). Full JSON-Schema is still out of scope, but
/// garbage cannot silently enter the artifact store any more (defect R2 of
/// the dogfood task). `minItems` is what makes the QA rule "every criteria
/// entry cites concrete evidence" mechanically enforced, not just declared.
///
/// Null policy (OQ-FG-03, ratified — all three layers):
/// * schema: optional typed fields declare nullability (`["x","null"]`) —
///   the stored schema is the single truth for producer and validator;
/// * this READ half: an explicit null on an OPTIONAL key is accepted as
///   absence (lenient read); on a REQUIRED key it stays a violation —
///   precedent 2.11's `expected object, got null` is pinned by test;
/// * WRITE half (prompts/common.yaml + repair section): producers OMIT
///   absent fields, never write null.
///
/// Factory-policy convenience: this 2-arg half runs the schema gate plus
/// the human-paragraph detector with the FACTORY defaults; every production
/// path passes the loaded project policy through
/// [`validate_reply`]/[`artifact_violations`] (REQ-HP-04: config is the
/// source of truth — the fallback here is the same policy the embedded
/// `config/workflow/humanize.yaml` declares, never an off-switch).
pub fn validate_against_contract(content: &str, schema: Option<&str>) -> Result<(), AdapterError> {
    validate_reply(
        content,
        schema,
        &HumanizePolicy::default(),
        &devai_store::config::TaskNamePolicy::default(),
    )
}

/// The full reply gate with the project's humanization policy (REQ-HP-02/03:
/// one gate, every publication path; the engine loop and the manual
/// `artifact publish` reach the SAME violations through this half) and the
/// project's task-name template (REQ-TN-05 AC1: the manual door runs the
/// SAME name detector as the engine loop).
pub fn validate_reply(
    content: &str,
    schema: Option<&str>,
    humanize: &HumanizePolicy,
    task_name: &devai_store::config::TaskNamePolicy,
) -> Result<(), AdapterError> {
    let violations = artifact_violations(content, schema, humanize, task_name)?;
    if !violations.is_empty() {
        return Err(AdapterError::BadOutput { violations });
    }
    Ok(())
}

pub fn contract_violations(
    content: &str,
    schema: Option<&str>,
) -> Result<Vec<String>, AdapterError> {
    artifact_violations(
        content,
        schema,
        &HumanizePolicy::default(),
        &devai_store::config::TaskNamePolicy::default(),
    )
}

/// The form gate as DATA: every violation with its json path, whole.
/// `Err` is reserved for the PLATFORM half — a broken stored schema the role
/// can neither see nor fix (REQ-FG-03 AC2: never replayed to the role).
/// A reply that is not parseable JSON, or is JSON but not an object, is
/// FORM-class (ratified OQ-FG-02) and therefore arrives as a violation list.
///
/// Two protocol halves, one list: the reply SHAPE (stored schema) is checked
/// first; when the shape is clean, the human paragraph is checked for
/// EDIBILITY by the deterministic detector (`crate::humanize`, REQ-HP-03).
/// The detector's scope is the schema itself: it fires only when the stored
/// contract REQUIRES the configured paragraph field as a top-level field —
/// role-borne contracts (@3 spec, @2 review, @3 impl-report). The
/// platform-assembled `report_text` of quality-report has no such field in
/// its schema, so it is exempt by construction, and artifacts under @1/@2
/// keep passing without the paragraph (REQ-HP-06 non-retroactivity).
pub fn artifact_violations(
    content: &str,
    schema: Option<&str>,
    humanize: &HumanizePolicy,
    task_name: &devai_store::config::TaskNamePolicy,
) -> Result<Vec<String>, AdapterError> {
    let Some(schema) = schema else {
        return Ok(Vec::new());
    };
    let value: Value = serde_json::from_str(content).map_err(|e| AdapterError::BadOutput {
        violations: vec![format!("$: output is not valid JSON: {e}")],
    })?;
    if !value.is_object() {
        return Ok(vec![format!(
            "$: output must be a JSON object, got {}",
            json_kind(&value)
        )]);
    }
    let schema_v: Value = serde_json::from_str(schema)
        .map_err(|e| AdapterError::Platform(format!("stored contract schema is broken: {e}")))?;
    let mut errs = Vec::new();
    validate_node(&schema_v, &value, "$", true, &mut errs);
    if errs.is_empty() {
        // Shape first, edibility second: a repair prompt gets one coherent
        // list, never two views of the same defect.
        errs.extend(crate::humanize::paragraph_violations(
            &value, &schema_v, humanize,
        ));
    }
    if errs.is_empty() {
        // The task-name detector (REQ-TN-05) is the same protocol half as
        // the paragraph's: it fires only when the stored schema REQUIRES
        // the configured name field, so @1..@3 and every non-bearing
        // contract are exempt by construction, never by a kind branch.
        errs.extend(crate::taskname::name_violations(
            &value, &schema_v, task_name,
        ));
    }
    Ok(errs)
}

/// Declared types of a schema node — a string or a nullability array
/// (`["string","null"]`, the schema-authority declaration of OQ-FG-03).
fn schema_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(|t| t.as_str()).collect(),
        _ => vec![],
    }
}

fn validate_node(
    schema: &Value,
    value: &Value,
    path: &str,
    required: bool,
    errs: &mut Vec<String>,
) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    let types = schema_types(schema);
    if types.is_empty() {
        return;
    }
    if value.is_null() {
        // Nullable declaration, or explicit null on an OPTIONAL key: absence
        // is honoured, nothing to check below (OQ-FG-03 lenient read). On a
        // REQUIRED key the type dispatch continues and reports the mismatch.
        if types.contains(&"null") || !required {
            return;
        }
    }
    let s = types
        .iter()
        .copied()
        .find(|t| *t != "null")
        .unwrap_or("null");
    match s {
        "object" => {
            let Some(map) = value.as_object() else {
                errs.push(format!("{path}: expected object, got {}", json_kind(value)));
                return;
            };
            let req_keys: Vec<&str> = obj
                .get("required")
                .and_then(|r| r.as_array())
                .map(|a| a.iter().filter_map(|r| r.as_str()).collect())
                .unwrap_or_default();
            for k in &req_keys {
                if !map.contains_key(*k) {
                    errs.push(format!("{path}.{k}: missing required key"));
                }
            }
            if let Some(props) = obj.get("properties").and_then(|p| p.as_object()) {
                for (k, v) in map {
                    if let Some(sub) = props.get(k) {
                        // The child's required-ness decides its null policy:
                        // REQUIRED + null keeps failing the type check below.
                        validate_node(
                            sub,
                            v,
                            &format!("{path}.{k}"),
                            req_keys.iter().any(|r| r == k),
                            errs,
                        );
                    }
                }
            }
        }
        "array" => {
            let Some(items) = value.as_array() else {
                errs.push(format!("{path}: expected array, got {}", json_kind(value)));
                return;
            };
            if let Some(min) = obj.get("minItems").and_then(|m| m.as_u64()) {
                if (items.len() as u64) < min {
                    errs.push(format!(
                        "{path}: array has {} item(s), minimum {min}",
                        items.len()
                    ));
                }
            }
            if let Some(sub) = obj.get("items") {
                if sub.get("type").is_some() {
                    for (i, it) in items.iter().enumerate() {
                        validate_node(sub, it, &format!("{path}[{i}]"), true, errs);
                    }
                }
            }
        }
        "string" => {
            let Some(v) = value.as_str() else {
                errs.push(format!("{path}: expected string, got {}", json_kind(value)));
                return;
            };
            if let Some(en) = obj.get("enum").and_then(|e| e.as_array()) {
                if !en.iter().any(|x| x.as_str() == Some(v)) {
                    errs.push(format!("{path}: `{v}` not in enum {en:?}"));
                }
            }
        }
        "integer" => {
            if value.as_i64().is_none() {
                errs.push(format!(
                    "{path}: expected integer, got {}",
                    json_kind(value)
                ));
            }
        }
        "number" => {
            if value.as_f64().is_none() {
                errs.push(format!("{path}: expected number, got {}", json_kind(value)));
            }
        }
        "boolean" => {
            if value.as_bool().is_none() {
                errs.push(format!(
                    "{path}: expected boolean, got {}",
                    json_kind(value)
                ));
            }
        }
        _ => {}
    }
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn summarize(name: Option<&str>, json: &Value) -> Option<String> {
    let verdict = json.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
    match name.unwrap_or("") {
        "requirements-specification" => Some(format!(
            "{} requirement(s), {} open question(s)",
            json.get("requirements")
                .and_then(|r| r.as_array())
                .map(|a| a.len())
                .unwrap_or(0),
            json.get("open_questions")
                .and_then(|r| r.as_array())
                .map(|a| a.len())
                .unwrap_or(0),
        )),
        "review-report" => Some(format!(
            "verdict {verdict}: {}",
            json.get("summary").and_then(|s| s.as_str()).unwrap_or("")
        )),
        "implementation-report" => Some(format!(
            "branch {}",
            json.get("branch").and_then(|b| b.as_str()).unwrap_or("?")
        )),
        "quality-report" => match json.get("evaluation") {
            Some(ev) => Some(format!(
                "{verdict} (evaluation {}, S={:.3})",
                ev.get("verdict").and_then(|v| v.as_str()).unwrap_or("?"),
                ev.get("score").and_then(|s| s.as_f64()).unwrap_or(0.0),
            )),
            None => Some(format!(
                "assessment: {} score(s), {} finding(s), {} gap(s)",
                json.get("scores")
                    .and_then(|s| s.as_object())
                    .map(|o| o.len())
                    .unwrap_or(0),
                json.get("findings")
                    .and_then(|f| f.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0),
                json.get("gaps")
                    .and_then(|g| g.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0),
            )),
        },
        _ => json
            .get("summary")
            .and_then(|s| s.as_str())
            .map(|s| s.to_string()),
    }
}

/// The offline fixtures' human paragraph (REQ-HP-01: the field is required
/// by the role-borne contracts @3/@2/@3, so every mock shape must carry one
/// that PASSES the deterministic detector — volume window, both explanation
/// slots, no formal-protocol markers, no retelling of the body). Static
/// text: same bytes every run, exactly the detector's determinism promise.
fn mock_human_paragraph() -> String {
    "Простыми словами: сейчас результат роли выглядит как формальный протокол, и человеку приходится переводить его на обычный язык самостоятельно, по контексту запуска. Этот артефакт объясняет суть по-человечески: что происходит сегодня и что изменится, если решение принять. Платформа начнёт показывать такой абзац оператору первым, до формальной структуры, а гейт будет механически проверять, что он действительно написан для человека.".to_string()
}

/// REQ-TN-02: the mock analyst's `task_name` — deterministic, derived from
/// the task's formal title by taking WHOLE leading words up to the
/// configured window (never a mid-word cut, never blank: a title that is
/// itself blank falls back to a fixed legal name). The window is the
/// policy's, not a code literal.
fn mock_task_name(title: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for w in title.split_whitespace() {
        let add = if out.is_empty() { w } else { " " };
        let projected = count + add.chars().count() + w.chars().count();
        if projected > max_chars {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
        count = projected;
    }
    if out.trim().is_empty() {
        out = "mock спецификация задачи".to_string();
    }
    out
}

fn one_line(s: &str) -> String {
    let t = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > 80 {
        format!("{}…", t.chars().take(80).collect::<String>())
    } else {
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devai_core::types::{ContractRef, new_id};

    /// REQ-AR-07: the status command must show a TAIL and a last-activity
    /// time WHILE the role runs. The child owns the evidence file handles, so
    /// the file is readable before the process exits — that is the property
    /// pinned here (the caller polls the file from another thread).
    #[test]
    fn the_live_transcript_is_readable_before_the_role_exits() {
        let dir = tempfile::tempdir().unwrap();
        let ev = dir.path().join("evidence");
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "echo first; sleep 1; echo second"]);
        let out_path = ev.join(LIVE_STDOUT_FILE);
        let worker = {
            let ev = ev.clone();
            std::thread::spawn(move || run_captured(&mut cmd, Some(&ev)))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let live = std::fs::read_to_string(&out_path).unwrap_or_default();
            if live.contains("first") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the transcript was not readable while the role ran"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let out = worker.join().unwrap().unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"first\nsecond\n");
        assert_eq!(
            std::fs::read_to_string(&out_path).unwrap(),
            "first\nsecond\n"
        );
    }

    #[test]
    fn without_an_evidence_dir_the_capture_stays_in_memory() {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args(["-c", "echo hello"]);
        let out = run_captured(&mut cmd, None).unwrap();
        assert_eq!(out.stdout, b"hello\n");
    }

    #[test]
    fn a_stored_stream_is_bounded_to_the_ratified_tail() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("stream");
        let body: String = (1..=crate::tail::TAIL_LINES + 4)
            .map(|n| format!("line {n}\n"))
            .collect();
        std::fs::write(&p, body).unwrap();
        assert_eq!(
            crate::tail::trim_to_tail(&p, crate::tail::TAIL_LINES),
            Ok(true)
        );
        let kept = std::fs::read_to_string(&p).unwrap();
        assert_eq!(kept.lines().count(), crate::tail::TAIL_LINES);
        assert_eq!(kept.lines().next(), Some("line 5"));
    }

    fn role(slug: &str, contract: &str) -> RoleDefinition {
        RoleDefinition {
            id: new_id(),
            slug: slug.into(),
            version: 1,
            name: slug.into(),
            purpose: "test".into(),
            instructions: "test".into(),
            tools: vec![],
            input_contract: None,
            output_contract: Some(ContractRef {
                name: contract.into(),
                version: 1,
            }),
            done_criteria: "test".into(),
            created_at: chrono::Utc::now(),
        }
    }

    fn req(provider: &str, contract: &str) -> ExecRequest {
        ExecRequest {
            task_id: new_id(),
            title: "Minimal process".into(),
            business: "Make devai run its own roles".into(),
            role: role("x", contract),
            provider: provider.into(),
            model: "".into(),
            provider_override: "".into(),
            reasoning: "high".into(),
            inputs: vec![],
            contract_schema: None,
            workspace: None,
            evidence: None,
            repair: None,
            humanize: HumanizePolicy::default(),
            task_name: devai_store::config::TaskNamePolicy::default(),
            resume: None,
        }
    }

    /// Test host for the form loop: records every callback in order — the
    /// observation discipline of REQ-FG-07 (loud loop, no silent retries).
    struct LoopRecorder {
        log: Vec<String>,
    }
    impl LoopRecorder {
        fn new() -> Self {
            LoopRecorder { log: vec![] }
        }
    }
    impl FormLoopHost for LoopRecorder {
        fn attempt_started(&mut self, attempt: u32) {
            self.log.push(format!("started:{attempt}"));
        }
        fn attempt_rejected(&mut self, attempt: u32, violations: &[String]) {
            self.log
                .push(format!("rejected:{attempt}:{}", violations.join("|")));
        }
        fn attempt_failed(&mut self, attempt: u32, class: &'static str, error: &str) {
            self.log.push(format!("failed:{attempt}:{class}:{error}"));
        }
    }

    #[test]
    fn declarative_role_tools_map_to_provider_syntax() {
        let mut r = role("quality-auditor", "quality-report");
        r.tools = vec![
            "git".into(),
            "shell:test".into(),
            "filesystem:read".into(),
            "api:whatever".into(),
        ];
        let t = claude_tools_for(&r);
        assert!(t.contains(&"Bash(cargo test:*)".to_string()));
        assert!(t.contains(&"Bash(git diff:*)".to_string()));
        assert!(t.contains(&"Grep".to_string()));
        // Unknown capability grants nothing; no write/edit tools ever leak in.
        assert!(
            !t.iter()
                .any(|x| x.contains("Write") || x.contains("Edit") || x.contains("whatever"))
        );
        // Empty declaration == fully closed, as before.
        assert!(claude_tools_for(&role("x", "review-report")).is_empty());
        // read-write capability: the implementer must be able to edit at all.
        r.tools = vec!["filesystem:read-write".into(), "shell:build".into()];
        let t = claude_tools_for(&r);
        assert!(t.contains(&"Edit".to_string()) && t.contains(&"Write".to_string()));
        assert!(t.contains(&"Bash(cargo build:*)".to_string()));
    }

    #[test]
    fn mock_outputs_are_contract_shaped() {
        for c in [
            "requirements-specification",
            "review-report",
            "implementation-report",
            "quality-report",
        ] {
            let out = AgentRuntime::run(&req("mock", c)).unwrap();
            let v: Value = serde_json::from_slice(&out.content).unwrap();
            assert!(v.is_object(), "mock `{c}` must emit a JSON object");
            assert!(out.summary.is_some());
        }
    }

    #[test]
    fn unknown_provider_is_rejected() {
        assert!(matches!(
            AgentRuntime::run(&req("telepathy", "review-report")),
            Err(AdapterError::UnknownProvider(_))
        ));
    }

    #[test]
    fn required_keys_are_enforced() {
        let schema = r#"{"type":"object","required":["verdict","summary"]}"#;
        let mut r = req("mock", "review-report");
        r.contract_schema = Some(schema.into());
        // mock review has both keys
        assert!(AgentRuntime::run(&r).is_ok());
        // a broken schema check: feed a payload missing `verdict` through claude-path validation fn directly
        assert!(matches!(
            validate_against_contract(r#"{"summary":"x"}"#, Some(schema)),
            Err(AdapterError::BadOutput { .. })
        ));
    }

    #[test]
    fn mock_quality_emits_honest_assessment() {
        let out = AgentRuntime::run(&req("mock", "quality-report")).unwrap();
        let v: Value = serde_json::from_slice(&out.content).unwrap();
        // Mock never fabricates rubric scores offline.
        assert!(v["scores"].as_object().unwrap().is_empty());
        assert_eq!(v["gaps"].as_array().unwrap().len(), 1);
        assert_eq!(v["findings"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn validator_enforces_nested_required_and_types() {
        let schema = r#"{
            "type": "object",
            "required": ["verdict", "evaluation"],
            "properties": {
                "verdict": { "type": "string", "enum": ["ACCEPT", "RETURN"] },
                "evaluation": {
                    "type": "object",
                    "required": ["score", "gates"],
                    "properties": {
                        "score": { "type": "number" },
                        "gates": { "type": "array", "items": { "type": "object", "required": ["id", "state"] } }
                    }
                }
            }
        }"#;
        // Deeply valid.
        let good = r#"{"verdict":"ACCEPT","evaluation":{"score":0.9,"gates":[{"id":"build-green","state":"PASS"}]}}"#;
        assert!(validate_against_contract(good, Some(schema)).is_ok());
        // Missing key TWO levels down.
        let shallow_missing =
            r#"{"verdict":"ACCEPT","evaluation":{"score":0.9,"gates":[{"id":"build-green"}]}}"#;
        let e = validate_against_contract(shallow_missing, Some(schema))
            .unwrap_err()
            .to_string();
        assert!(e.contains("gates[0].state"), "{e}");
        // Enum violated at the top.
        let bad_enum = r#"{"verdict":"MAYBE","evaluation":{"score":0.9,"gates":[]}}"#;
        let e = validate_against_contract(bad_enum, Some(schema))
            .unwrap_err()
            .to_string();
        assert!(e.contains("not in enum"), "{e}");
        // Type washed away.
        let bad_type = r#"{"verdict":"ACCEPT","evaluation":{"score":"0.9","gates":[]}}"#;
        let e = validate_against_contract(bad_type, Some(schema))
            .unwrap_err()
            .to_string();
        assert!(e.contains("$.evaluation.score: expected number"), "{e}");
    }

    /// QA rule "evidence per criterion", enforced on the SEEDED schema texts:
    /// every `evaluation.checks` entry must carry a non-empty evidence array.
    #[test]
    fn quality_report_gate_requires_evidence_on_every_check() {
        let schema_v3 = devai_store::seed::contracts()
            .into_iter()
            .find(|(name, ver, _)| *name == "quality-report" && *ver == 3)
            .expect("quality-report@3 is seeded")
            .2
            .to_string();
        let good = serde_json::json!({
            "verdict": "ACCEPT",
            "recommendation_basis": "шлюзы зелёные, полы целы",
            "report_text": "ВЕРДИКТ: ПРОШЁЛ",
            "profile": { "project": "devai", "version": 2 },
            "evaluation": {
                "verdict": "PASS", "score": 0.93, "theta": 0.8,
                "gates": [{ "id": "build-green", "state": "PASS", "detail": "`cargo build --workspace` -> exit 0" }],
                "checks": [{
                    "id": "corr/transitions", "verify": "mechanical", "state": "MECHANICAL_PASS",
                    "score": 1.0, "weight": 0.12, "detects": ["correctness/state-transition"],
                    "evidence": ["`cargo test -p devai-core --test workflow` -> exit 0: 14 passed"]
                }]
            }
        });
        assert!(
            validate_against_contract(&good.to_string(), Some(&schema_v3)).is_ok(),
            "report citing evidence on every check passes the gate"
        );

        // Missing `evidence` key on a check entry.
        let mut missing = good.clone();
        missing["evaluation"]["checks"][0]
            .as_object_mut()
            .unwrap()
            .remove("evidence");
        let e = validate_against_contract(&missing.to_string(), Some(&schema_v3))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("$.evaluation.checks[0].evidence: missing required key"),
            "{e}"
        );

        // Empty evidence array — the core of the rule.
        let mut empty = good.clone();
        empty["evaluation"]["checks"][0]["evidence"] = serde_json::json!([]);
        let e = validate_against_contract(&empty.to_string(), Some(&schema_v3))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("$.evaluation.checks[0].evidence: array has 0 item(s), minimum 1"),
            "{e}"
        );
    }

    /// Legacy wording of the same rule: `criteria_results` under @1.
    #[test]
    fn legacy_quality_report_v1_gate_requires_evidence_per_criterion() {
        let schema_v1 = devai_store::seed::contracts()
            .into_iter()
            .find(|(name, ver, _)| *name == "quality-report" && *ver == 1)
            .expect("quality-report@1 stays seeded for history")
            .2
            .to_string();
        let good = serde_json::json!({
            "verdict": "ACCEPT",
            "criteria_results": [{ "requirement_id": "R1", "status": "PASS", "evidence": ["artifact a1b2c3 — test output excerpt"] }]
        });
        assert!(validate_against_contract(&good.to_string(), Some(&schema_v1)).is_ok());

        let mut empty = good.clone();
        empty["criteria_results"][0]["evidence"] = serde_json::json!([]);
        let e = validate_against_contract(&empty.to_string(), Some(&schema_v1))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("$.criteria_results[0].evidence: array has 0 item(s), minimum 1"),
            "{e}"
        );

        let mut missing = good.clone();
        missing["criteria_results"][0]
            .as_object_mut()
            .unwrap()
            .remove("evidence");
        let e = validate_against_contract(&missing.to_string(), Some(&schema_v1))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("$.criteria_results[0].evidence: missing required key"),
            "{e}"
        );
    }

    /// REQ-FG-05 AC2 + ratified OQ-FG-03, pinned as REGRESSION behavior:
    /// the three-layer null policy. Optional + explicit null -> accepted as
    /// absence (lenient READ); required + explicit null -> the historical
    /// 2.11 violation stays (`expected object, got null`); a nullability
    /// declaration (`["x","null"]`) keeps TYPE checks for non-null values.
    #[test]
    fn null_policy_is_layered_absence_vs_strict_required() {
        let schema = r#"{
            "type": "object",
            "required": ["verdict", "evaluation"],
            "properties": {
                "verdict": { "type": ["string", "null"] },
                "summary": { "type": "string" },
                "evaluation": { "type": "object", "required": ["score"], "properties": { "score": { "type": "number" } } }
            }
        }"#;
        // PRESENT null on the OPTIONAL `summary` key = absence, gate passes.
        let lenient = r#"{"verdict":"ACCEPT","summary":null,"evaluation":{"score":1.0}}"#;
        assert!(
            validate_against_contract(lenient, Some(schema)).is_ok(),
            "explicit null on an optional field reads as absence"
        );
        // PRESENT null on a REQUIRED object field keeps the 2.11 shape.
        let strict = r#"{"verdict":"ACCEPT","evaluation":null}"#;
        let e = validate_against_contract(strict, Some(schema))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("$.evaluation: expected object, got null"),
            "precedent 2.11 pinned: {e}"
        );
        // Nullability declaration still type-checks NON-null values.
        let wrong = r#"{"verdict":7,"evaluation":{"score":1.0}}"#;
        let e = validate_against_contract(wrong, Some(schema))
            .unwrap_err()
            .to_string();
        assert!(e.contains("$.verdict: expected string, got number"), "{e}");
        // ...and accepts null where the schema declares it nullable.
        let nullable_ok = r#"{"verdict":null,"evaluation":{"score":1.0}}"#;
        assert!(validate_against_contract(nullable_ok, Some(schema)).is_ok());
    }

    /// REQ-FG-01 AC2: the gate keeps the FULL list with json paths — nothing
    /// is truncated to the first violation (it is what the role is handed).
    #[test]
    fn gate_returns_the_whole_violation_list_as_data() {
        let schema = r#"{"type":"object","required":["a","b"],"properties":{"a":{"type":"string"},"b":{"type":"string"},"c":{"type":"integer"}}}"#;
        let e = validate_against_contract(r#"{"b":7,"c":"x"}"#, Some(schema)).unwrap_err();
        let AdapterError::BadOutput { violations } = &e else {
            panic!("form class expected: {e}")
        };
        assert!(
            violations.contains(&"$.a: missing required key".to_string()),
            "{violations:?}"
        );
        assert!(
            violations
                .iter()
                .any(|v| v.starts_with("$.b: expected string")),
            "{violations:?}"
        );
        assert!(
            violations
                .iter()
                .any(|v| v.starts_with("$.c: expected integer")),
            "{violations:?}"
        );
        assert_eq!(violations.len(), 3, "every violation, none lost");
    }

    /// REQ-FG-03: a broken STORED schema is a platform half — it never
    /// masquerades as a role form error the loop could repair.
    #[test]
    fn broken_stored_schema_is_platform_not_form() {
        let e = validate_against_contract(r#"{"a":1}"#, Some("{ not json")).unwrap_err();
        assert!(matches!(e, AdapterError::Platform(_)), "{e}");
    }

    /// OQ-FG-02 (ratified): unparseable output IS the form class — both in
    /// the raw-JSON half and via the extractable-object half of claude().
    #[test]
    fn unparseable_output_is_form_class() {
        let schema = r#"{"type":"object","required":["a"],"properties":{"a":{"type":"integer"}}}"#;
        let v = contract_violations("{ broken", Some(schema)).unwrap_err();
        assert!(matches!(v, AdapterError::BadOutput { .. }), "{v}");
        // A JSON scalar is FORM too (violations, not platform).
        let v = contract_violations("7", Some(schema)).unwrap();
        assert_eq!(v.len(), 1);
        assert!(v[0].starts_with("$: output must be a JSON object"), "{v:?}");
    }

    /// REQ-FG-02 AC1, offline and deterministic: one schema violation on the
    /// synthetic first answer is self-repaired by the SAME role with zero
    /// operator intervention — the loop re-presents the FULL list and the
    /// second attempt publishes.
    #[test]
    fn form_loop_repairs_a_single_violation_without_the_operator() {
        let mut r = req("mock-form-flaky", "review-report");
        r.contract_schema = Some(r#"{"type":"object","required":["verdict","summary","findings"],"properties":{"verdict":{"type":"string"},"summary":{"type":"string"},"findings":{"type":"array"}}}"#.into());
        let mut host = LoopRecorder::new();
        let out = AgentRuntime::run_with_form_loop(&r, 2, &mut host);
        assert!(
            matches!(out, RunOutcome::Output(_)),
            "role self-repaired: {out:?}"
        );
        assert_eq!(&host.log[0], "started:1");
        assert!(
            host.log[1].starts_with("rejected:1:$.business_description")
                || host.log[1].starts_with("rejected:1:$"),
            "rejection names the missing keys: {}",
            host.log[1]
        );
        assert_eq!(&host.log[2], "started:2");
        assert_eq!(host.log.len(), 3, "no provider call after success");
    }

    /// REQ-FG-02/04: exhaustion stops at `1 + max_repair_attempts` provider
    /// calls, keeping the LAST full violation list for escalation; with a
    /// budget of 0 the behavior is exactly today's — one call, then fail.
    #[test]
    fn form_loop_exhausts_at_the_configured_budget() {
        let mut r = req("mock-form-broken", "review-report");
        r.contract_schema = Some(r#"{"type":"object","required":["verdict"],"properties":{"verdict":{"type":"string"}}}"#.into());
        let mut host = LoopRecorder::new();
        match AgentRuntime::run_with_form_loop(&r, 2, &mut host) {
            RunOutcome::FormExhausted {
                attempts,
                violations,
            } => {
                assert_eq!(
                    attempts, 3,
                    "1 initial + 2 repair re-prompts (OQ-FG-01 default)"
                );
                assert!(
                    violations
                        .iter()
                        .any(|v| v.contains("missing required key")),
                    "{violations:?}"
                );
            }
            other => panic!("exhaustion expected, got {other:?}"),
        }
        assert!(
            host.log
                .iter()
                .filter(|l| l.starts_with("started:"))
                .count()
                == 3,
            "{:?}",
            host.log
        );

        // Zero budget: one call, then the form failure surfaces immediately.
        let mut host0 = LoopRecorder::new();
        match AgentRuntime::run_with_form_loop(&r, 0, &mut host0) {
            RunOutcome::FormExhausted { attempts, .. } => {
                assert_eq!(attempts, 1, "0 repairs = today's behavior")
            }
            other => panic!("exhaustion expected: {other:?}"),
        }
        assert_eq!(
            host0
                .log
                .iter()
                .filter(|l| l.starts_with("started:"))
                .count(),
            1,
            "no re-prompt at budget 0"
        );
    }

    /// REQ-FG-03 AC1: provider/unknown failures never enter the loop —
    /// exactly one attempt, no repair burns, FAILED stays FAILED.
    #[test]
    fn provider_errors_never_enter_the_form_loop() {
        let r = req("telepathy", "review-report");
        let mut host = LoopRecorder::new();
        match AgentRuntime::run_with_form_loop(&r, 2, &mut host) {
            RunOutcome::Failed(AdapterError::UnknownProvider(_)) => {}
            other => panic!("provider abort expected: {other:?}"),
        }
        assert_eq!(
            host.log.len(),
            2,
            "started + failed, no retries: {:?}",
            host.log
        );
        assert!(
            host.log[1].contains(":provider:"),
            "class is provider, not form: {}",
            host.log[1]
        );
    }

    /// REQ-FG-02 AC2: the attempt-N+1 prompt carries the FULL violation list
    /// of attempt N verbatim (the sessionless process has no other channel).
    #[test]
    fn repair_prompt_carries_the_full_violation_list() {
        let violations = vec![
            "$.business_description: missing required key".to_string(),
            "$.requirements[7].source: expected object, got null".to_string(),
        ];
        let s = form_repair_section(2, &violations);
        assert!(
            s.contains("$.business_description: missing required key"),
            "{s}"
        );
        assert!(
            s.contains("$.requirements[7].source: expected object, got null"),
            "{s}"
        );
        assert!(s.contains("attempt 2"), "{s}");
        assert!(
            s.contains("never written as null"),
            "write policy restated for the producer: {s}"
        );
        assert!(
            s.contains("not a judgment of your content"),
            "form-vs-content split told to the role: {s}"
        );
    }

    // ---- hermes driver: the R7 offline discipline — NO live hermes
    // binary is invoked by any test below; argv/prompt/reply-path are pure. ----

    #[test]
    fn hermes_argv_carries_prompt_toolsets_model_provider_usage() {
        let mut r = req("hermes", "implementation-report");
        r.role.tools = vec![
            "git".into(),
            "filesystem:read-write".into(),
            "shell:build".into(),
            "api:artifacts".into(),
        ];
        r.model = "anthropic/claude-sonnet-4.6".into();
        r.provider_override = "openrouter".into();
        r.evidence = Some("/evidence/task/exec".into());
        let argv = AgentRuntime::hermes_argv(&r).unwrap();
        assert_eq!(argv[0], "-z", "headless one-shot (R1)");
        assert!(
            argv[1].contains("TASK: Minimal process"),
            "user prompt rides -z"
        );
        let pos = |f: &str| argv.iter().position(|a| a == f).expect(f);
        assert_eq!(
            argv[pos("-t") + 1],
            "file,terminal",
            "R2/OQ-2 table: filesystem->file, git/shell->terminal, api:*->nothing"
        );
        assert_eq!(
            argv[pos("-m") + 1],
            "anthropic/claude-sonnet-4.6",
            "R3: -m only from req.model"
        );
        assert_eq!(
            argv[pos("--provider") + 1],
            "openrouter",
            "OQ-4: override passed verbatim"
        );
        assert_eq!(
            argv[pos("--usage-file") + 1],
            "/evidence/task/exec/usage.json",
            "R5: inside the PLATFORM evidence dir, never the tree"
        );
        // the ratified OQ-6 answer: the level rides hermes' own flag.
        assert_eq!(
            argv[pos("--reasoning") + 1],
            "high",
            "the level is part of the selection, passed verbatim"
        );
    }

    #[test]
    fn the_journal_excerpt_drops_foreign_subsystems_and_says_how_many() {
        // Журнал hermes общий: строки телеграм-адаптера не объясняют прогон
        // роли и читались как «причина падения» (16.11).
        let text = "2026 WARNING agent.conversation_loop: API call failed\n\
                    2026 WARNING hermes_plugins.platforms__telegram.adapter: network error\n\
                    2026 INFO agent.tool_executor: write_file refused\n\
                    2026 WARNING hermes_plugins.platforms__telegram.adapter: reconnect\n";
        let (kept, dropped) = relevant_journal_lines(text);
        assert_eq!(dropped, 2, "две строки чужой подсистемы");
        assert!(kept.contains("API call failed"), "{kept}");
        assert!(kept.contains("write_file refused"), "{kept}");
        assert!(
            !kept.contains("telegram"),
            "чужие строки не выдаются за улику: {kept}"
        );
    }

    #[test]
    fn a_process_killed_by_signal_is_not_a_provider_refusal() {
        // Карточка говорила «провайдер», а консоль показывала работу роли:
        // сигнал — это внешняя остановка, и класс обязан это называть.
        let report = AgentFailureReport {
            message: "`hermes` остановлен сигналом".into(),
            exit_code: None,
            stdout: String::new(),
            stderr: String::new(),
            hint: Some("killed_by_signal"),
            duration_ms: 10,
            driver_log_tail: None,
            driver_log_note: None,
        };
        let e = AdapterError::AgentFailure(Box::new(report));
        assert_eq!(e.failure_class(), devai_core::types::failure_class::KILLED);
    }

    #[test]
    fn a_continued_run_opens_the_named_session_and_asks_to_carry_on() {
        // The «продолжить» door: the driver must open THAT conversation — the
        // whole point is the context the earlier attempt built — and must not
        // be handed the full brief again (it is already in the session).
        let mut r = req("hermes", "implementation-report");
        r.resume = Some("local-abc123".into());
        let argv = AgentRuntime::hermes_argv(&r).unwrap();
        let pos = argv
            .iter()
            .position(|a| a == "--resume")
            .expect("a resumed run names its session");
        assert_eq!(argv[pos + 1], "local-abc123");
        let prompt = &argv[1];
        assert!(
            prompt.starts_with("Продолжай с того места"),
            "the resumed prompt is the continuation, not the brief: {prompt}"
        );
        assert!(
            !prompt.contains("Minimal process"),
            "the brief is not re-sent into a session that already has it"
        );

        // A fresh run keeps both: no flag, full brief.
        let fresh = req("hermes", "implementation-report");
        let argv = AgentRuntime::hermes_argv(&fresh).unwrap();
        assert!(!argv.iter().any(|a| a == "--resume"));
        assert!(argv[1].contains("Minimal process"));
    }

    #[test]
    fn hermes_argv_omits_absent_overrides_and_usage() {
        let mut r = req("hermes", "review-report");
        // No evidence path at all (a bare driver/probe call): no --usage-file.
        // A RUN, by contrast, always has one — reading roles included.
        r.evidence = None;
        r.role.tools = vec![];
        // the ratified OQ-6 answer: an EMPTY level (the explicit diagnostic path) emits no
        // flag — the active-bundle path never gets here with an empty level.
        r.reasoning = String::new();
        let argv = AgentRuntime::hermes_argv(&r).unwrap();
        assert_eq!(argv.len(), 2, "-z + prompt only; empty tools => no -t (R2)");
        for flag in ["-t", "-m", "--provider", "--reasoning", "--usage-file"] {
            assert!(
                !argv.iter().any(|a| a == flag),
                "absent sources emit no flag (R2/R3/R5): {flag}"
            );
        }
        // The neutral `agent add` default is absence, not a provider (OQ-4 x R6).
        r.provider_override = "local".into();
        assert!(
            !AgentRuntime::hermes_argv(&r)
                .unwrap()
                .iter()
                .any(|a| a == "--provider")
        );
    }

    #[test]
    fn unknown_capability_is_a_loud_error_not_a_silent_grant() {
        let mut r = req("hermes", "review-report");
        r.role.tools = vec!["telepathy:read".into()];
        let e = AgentRuntime::hermes_argv(&r).unwrap_err();
        assert!(
            matches!(e, AdapterError::Platform(_)),
            "loud at argv assembly (ratified OQ-2): {e}"
        );
        assert!(
            e.to_string().contains("telepathy:read"),
            "names the offending capability: {e}"
        );
        assert_eq!(
            e.failure_class(),
            devai_core::types::failure_class::PLATFORM,
            "never burns form attempts (REQ-FG-03)"
        );
        // Declared no-tool capabilities and empty tools are known, not errors.
        r.role.tools = vec!["api:project-knowledge".into()];
        assert!(
            AgentRuntime::hermes_argv(&r)
                .unwrap()
                .iter()
                .all(|a| a != "-t")
        );
    }

    /// R1/R7: the hermes reply path — BARE text (no `{"result":...}`
    /// envelope, ASM-3) — reaches the SAME contract gate as claude: bad
    /// text is the FORM class with a violation list, never a provider
    /// failure; valid text passes exactly as the envelope path would.
    #[test]
    fn hermes_bare_text_reaches_the_same_contract_gate() {
        let mut r = req("hermes", "review-report");
        r.contract_schema = Some(r#"{"type":"object","required":["verdict","summary"]}"#.into());
        let out = AgentRuntime::hermes_text_to_output(
            &r,
            "prose before {\"verdict\":\"APPROVED\",\"summary\":\"ok\"} prose after",
        )
        .expect("extract_json_object rides directly on raw stdout text");
        assert_eq!(
            String::from_utf8(out.content).unwrap(),
            r#"{"verdict":"APPROVED","summary":"ok"}"#
        );
        // Non-JSON text is a form rejection with the violation LIST (AC: form
        // class, not provider failure — the loop may repair it).
        let e = AgentRuntime::hermes_text_to_output(&r, "I cannot produce an object").unwrap_err();
        assert!(
            matches!(&e, AdapterError::BadOutput { violations } if !violations.is_empty()),
            "form class: {e}"
        );
        assert_eq!(
            e.failure_class(),
            devai_core::types::failure_class::RESPONSE_FORM
        );
        // A missing required key yields the SAME violation string the claude
        // path produces — the gate is provider-agnostic (R1 constraint).
        let e = AgentRuntime::hermes_text_to_output(&r, r#"{"summary":"done"}"#).unwrap_err();
        assert!(
            matches!(&e, AdapterError::BadOutput { violations } if violations.contains(&"$.verdict: missing required key".to_string())),
            "{e}"
        );
    }

    /// Ratified OQ-3: one glued prompt — system section before the task
    /// body — carrying the same repair data (REQ-FG-02 AC2), pure and
    /// offline-testable.
    #[test]
    fn hermes_prompt_glues_system_task_and_repair_sections() {
        let mut r = req("hermes", "review-report");
        r.repair = Some((2, vec!["$.verdict: missing required key".to_string()]));
        let p = AgentRuntime::hermes_prompt(&r);
        assert!(
            p.contains("=== ROLE (system instructions) ==="),
            "system section marker (OQ-3): {p}"
        );
        assert!(
            p.contains("Devai `x` agent"),
            "build_system_prompt content survives the glue"
        );
        assert!(p.contains("=== TASK ==="), "body section marker follows");
        assert!(
            p.find("ROLE (system").unwrap() < p.find("=== TASK ===").unwrap(),
            "system first, body after"
        );
        assert!(
            p.contains("OUTPUT REJECTED BY THE CONTRACT GATE (attempt 2)"),
            "repair section rides the same single prompt (R1 AC4)"
        );
        assert!(
            p.contains("$.verdict: missing required key"),
            "full violation list verbatim"
        );
    }

    #[test]
    fn usage_fact_is_expected_only_for_hermes_with_evidence() {
        let mut r = req("hermes", "review-report");
        assert!(
            expects_usage_report(&r).is_none(),
            "no evidence dir => nothing to expect (OQ-1)"
        );
        r.evidence = Some("/tmp/ev".into());
        assert_eq!(
            expects_usage_report(&r).unwrap().to_str().unwrap(),
            "/tmp/ev/usage.json"
        );
        let c = req("claude", "review-report");
        assert!(
            expects_usage_report(&c).is_none(),
            "the claude driver has no usage analogue (motivation)"
        );
    }

    /// R6: after a third live driver exists, the UnknownProvider text names
    /// the real drivers (it said `mock` or `claude` while that was truth).
    #[test]
    fn unknown_provider_error_names_the_real_drivers() {
        let e = AgentRuntime::run(&req("telepathy", "review-report")).unwrap_err();
        let s = e.to_string();
        for d in ["mock", "claude", "hermes"] {
            assert!(s.contains(d), "text lists the actual driver `{d}`: {s}");
        }
    }
}
