//! Workflow state machine and sovereignty rules.
//!
//! Pure domain logic: every function takes the current task (and whatever
//! domain data the operation inspects), validates the operation against the
//! workflow, and returns a [`Mutation`] — the next task state plus the
//! immutable events to append. No IO happens here.

use serde_json::json;

use crate::error::{CoreError, CoreResult};
use crate::process::{HoldKind, Process, ProcessTransition, Target, process_condition};
use crate::types::*;

/// The effect of one validated workflow command.
#[derive(Clone, Debug)]
pub struct Mutation {
    /// Task after the change: new state, `lock_version` incremented,
    /// `updated_at` refreshed.
    pub task: Task,
    pub events: Vec<EventDraft>,
    /// Artifact status downgrades (STALE / SUPERSEDED). Results are never
    /// deleted, only marked (history is immutable).
    pub artifact_status: Vec<(Id, ArtifactStatus)>,
    /// Question rows a blocking command parks the task on. Persisted by the
    /// store in the SAME transaction as the state change and the events, so
    /// a held task is always answerable (REQ-RG-02: the empty-rework gate's
    /// loud state is a real, actionable question, not only a log line).
    pub questions: Vec<QuestionDraft>,
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

const ACTIVE_STATES: &[TaskState] = &[
    TaskState::Draft,
    TaskState::Statement,
    TaskState::Analysis,
    TaskState::Review,
    TaskState::Approval,
    TaskState::Implementation,
    TaskState::Qa,
    TaskState::Rework,
];

fn require_state(
    task: &Task,
    allowed: &[TaskState],
    op: &'static str,
    hint: Option<String>,
) -> CoreResult<()> {
    if allowed.contains(&task.state) {
        Ok(())
    } else {
        Err(CoreError::InvalidTransition {
            op,
            from: task.state.as_str().to_string(),
            hint,
        })
    }
}

/// The states a token-budget stop may park the task FROM: every state except
/// the hold that is ALREADY WAITING FOR AN ANSWER (a second question would
/// stack on the first) and the finished ones. A stop REMEMBERS its stage, so a
/// task a human stopped (BLOCKED/PAUSED) can be stopped again by an exhausted
/// capacity and the «поднять до N» answer still returns it to that very hold.
/// Built from the closed state list, so a state added to the workflow is
/// covered without touching the caller.
fn parkable_states() -> Vec<TaskState> {
    TaskState::ALL
        .iter()
        .copied()
        .filter(|state| *state != TaskState::WaitingForInput && !state.is_terminal())
        .collect()
}

/// The edges the platform CODE can walk — `(from, condition)` pairs, WITHOUT
/// targets: the target is the declaration's business (REQ-AR-09). This table
/// is the code's half of the contract, and `Process::validate` refuses a
/// declaration that does not cover it, so a drift between the two is an init
/// refusal rather than a silent preference for one side.
pub fn emitted_edges() -> &'static [(TaskState, &'static str)] {
    const EDGES: &[(TaskState, &'static str)] = &[
        (TaskState::Draft, process_condition::HUMAN_START),
        (TaskState::Analysis, process_condition::SPEC_PUBLISHED),
        (TaskState::Review, process_condition::SPEC_PUBLISHED),
        (TaskState::Approval, process_condition::SPEC_PUBLISHED),
        (TaskState::Implementation, process_condition::SPEC_PUBLISHED),
        (TaskState::Qa, process_condition::SPEC_PUBLISHED),
        (TaskState::Rework, process_condition::SPEC_PUBLISHED),
        (TaskState::Review, process_condition::REVIEW_REJECTED),
        (TaskState::Approval, process_condition::HUMAN_APPROVED),
        (TaskState::Approval, process_condition::HUMAN_REJECTED),
        (
            TaskState::Implementation,
            process_condition::IMPLEMENTATION_REPORTED,
        ),
        (
            TaskState::Rework,
            process_condition::IMPLEMENTATION_REPORTED,
        ),
        (TaskState::Qa, process_condition::HUMAN_ACCEPTED),
        (TaskState::Qa, process_condition::HUMAN_RETURNED),
        (TaskState::WaitingForInput, process_condition::HUMAN_RESUMED),
        // Дверь ответа человека на гейт круга «анализ ↔ проверка»: ответ
        // «вернуть в анализ …» идёт в АНАЛИЗ, «на подпись» — в ПОДПИСЬ.
        (
            TaskState::WaitingForInput,
            process_condition::REWIND_TO_ANALYSIS,
        ),
        (
            TaskState::WaitingForInput,
            process_condition::REWIND_TO_APPROVAL,
        ),
        (TaskState::Paused, process_condition::HUMAN_RESUMED),
        (TaskState::Blocked, process_condition::HUMAN_RESUMED),
        (TaskState::Failed, process_condition::HUMAN_RESUMED),
        (TaskState::Analysis, process_condition::LAUNCH_FAILED),
        (TaskState::Review, process_condition::LAUNCH_FAILED),
        (TaskState::Implementation, process_condition::LAUNCH_FAILED),
        (TaskState::Rework, process_condition::LAUNCH_FAILED),
        (TaskState::Qa, process_condition::LAUNCH_FAILED),
    ];
    EDGES
}

/// The declared target of `on` from the task's current state. `RETURN_STATE`
/// resolves to the remembered stage of the hold being released; a hold with no
/// remembered stage is state corruption, not a silent self-transition.
fn declared_target(process: &Process, task: &Task, on: &str) -> CoreResult<TaskState> {
    match process.target(task.state.as_str(), on)? {
        Target::State(to) => Ok(to),
        Target::ReturnState => task.return_state.ok_or_else(|| {
            CoreError::guard(format!(
                "{on}: the declaration sends `{}` back to its remembered stage, and none is recorded",
                task.state.as_str()
            ))
        }),
    }
}

/// Builds a mutation that walks the DECLARED edge `(task.state, on)` and
/// appends one event. This is the only place a process state changes: the
/// address comes from [`Process`], never from this module.
fn transition(
    process: &Process,
    task: &Task,
    on: &'static str,
    kind: &'static str,
    actor: &str,
    now: Timestamp,
    mut payload: serde_json::Value,
) -> CoreResult<Mutation> {
    let to = declared_target(process, task, on)?;
    let from = task.state;
    let mut next = task.clone();
    next.state = to;
    next.updated_at = now;
    next.lock_version += 1;
    next.return_state = to.is_hold().then_some(from);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("from".into(), json!(from.as_str()));
        obj.insert("to".into(), json!(to.as_str()));
    }
    Ok(Mutation {
        task: next,
        events: vec![EventDraft {
            kind,
            actor: actor.to_string(),
            payload,
        }],
        artifact_status: Vec::new(),
        questions: Vec::new(),
    })
}

/// Builds a mutation that parks the task in the DECLARED address of a custody
/// hold (`process.holds`). Same body shape as a transition — the address is
/// data here too, so no command assigns a hold state from code.
fn hold(
    process: &Process,
    task: &Task,
    kind: HoldKind,
    event_kind: &'static str,
    actor: &str,
    now: Timestamp,
    mut payload: serde_json::Value,
) -> CoreResult<Mutation> {
    let to = process.hold_target(kind)?;
    let from = task.state;
    let mut next = task.clone();
    next.state = to;
    next.updated_at = now;
    next.lock_version += 1;
    next.return_state = to.is_hold().then_some(from);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("from".into(), json!(from.as_str()));
        obj.insert("to".into(), json!(to.as_str()));
    }
    Ok(Mutation {
        task: next,
        events: vec![EventDraft {
            kind: event_kind,
            actor: actor.to_string(),
            payload,
        }],
        artifact_status: Vec::new(),
        questions: Vec::new(),
    })
}

/// The declared edge list of one process, as `from → on → to` triples — the
/// shape the init report and the declaration tests read.
pub fn declared_edges(process: &Process) -> Vec<ProcessTransition> {
    process.transitions.clone()
}

/// Builds a mutation for an event that does not change the workflow state
/// (the lock version still advances: something happened to the aggregate).
fn note(
    task: &Task,
    kind: &'static str,
    actor: &str,
    now: Timestamp,
    payload: serde_json::Value,
) -> Mutation {
    let mut next = task.clone();
    next.updated_at = now;
    next.lock_version += 1;
    Mutation {
        task: next,
        events: vec![EventDraft {
            kind,
            actor: actor.to_string(),
            payload,
        }],
        artifact_status: Vec::new(),
        questions: Vec::new(),
    }
}

/// The CURRENT requirements spec, if any. Since schema v3 the store keeps
/// at most one CURRENT row per (task_id, kind), so the filter is already
/// single-valued for every platform caller; the `seq` tie-break stays as a
/// defensive belt for legacy-shape slices handed to this pure function by
/// older callers/tests (REQ-005 scoped the workaround removal to the CLI
/// reads, which now select by status alone).
fn current_spec(artifacts: &[Artifact]) -> Option<&Artifact> {
    artifacts
        .iter()
        .filter(|a| a.kind == ArtifactKind::RequirementsSpec && a.status == ArtifactStatus::Current)
        .max_by_key(|a| a.seq)
}

/// Typed outcome of reading the signboard field out of a stored CURRENT
/// spec body (QA R1, rel/error-context): «does not read as JSON» and «no
/// name in the body» are DIFFERENT facts. The second is the legal absence
/// a @1..@3 legacy body means; the first is a store-integrity failure that
/// no door may fold into the absence branch — collapsing them is what
/// let a swallowed read error keep the previous signboard silently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpecNameRead {
    /// The field is present and non-blank — the name this publication
    /// stamps.
    Named(String),
    /// The body parses as JSON but names no usable signboard (missing
    /// field, non-string, blank): the publication says NOTHING about the
    /// signboard, the stored one is kept (REQ-TN-02 AC3).
    Absent,
    /// The bytes are not parseable JSON — corruption, not absence.
    Corrupt,
}

/// The typed half: a door that RE-READS a stored body uses this so an
/// integrity failure stays distinguishable from the legal absence
/// (QA R1); doors handed bytes that already passed the contract gate use
/// the [`human_name_from_spec`] wrapper below.
pub fn read_human_name_from_spec(content: &[u8], field: &str) -> SpecNameRead {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(content) else {
        return SpecNameRead::Corrupt;
    };
    let Some(raw) = value.get(field).and_then(|v| v.as_str()) else {
        return SpecNameRead::Absent;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return SpecNameRead::Absent;
    }
    SpecNameRead::Named(trimmed.to_string())
}

/// REQ-TN-02: read the human name out of a published CURRENT spec BODY.
/// The body arrives already contract-gated (`task_name` is REQUIRED by the
/// @4 schema, the mechanical window detector already rejected anything the
/// project template disallows), so this half is a pure read: the field
/// named by the loaded `config/workflow/task-name.yaml` policy, trimmed,
/// returned when non-blank. A body with no such field returns `None` — the
/// obligation is NOT retroactive (REQ-TN-02 AC3), absence means "this
/// publication says nothing about the signboard", never "clear it". The
/// `Corrupt` outcome maps to `None` HERE because every caller of this
/// wrapper holds bytes that just passed the JSON-Schema gate; a door that
/// reads the body back from the store uses [`read_human_name_from_spec`]
/// instead and refuses on `Corrupt` (QA R1).
pub fn human_name_from_spec(content: &[u8], field: &str) -> Option<String> {
    match read_human_name_from_spec(content, field) {
        SpecNameRead::Named(v) => Some(v),
        SpecNameRead::Absent | SpecNameRead::Corrupt => None,
    }
}

// ---------------------------------------------------------------------------
// dependency gate (REQ-03/04)
// ---------------------------------------------------------------------------

/// The task ids that still constrain `task` through an OPEN `blocks` edge
/// (REQ-03: resume and human acceptance are refused while this is non-empty;
/// REQ-04 AC2: readiness is computable from stored data alone).
///
/// RATIFIED DECISION OQ1 defines "closed": a `blocks` edge is CLOSED only
/// when the depended-on task is ACCEPTED. CANCELLED and FAILED do NOT close
/// it — a dead dependency means an unresolved problem, and re-tuning the
/// graph (superseding the edge, OQ7) is a human act, not an implicit
/// platform release. Every other state — the hold family included — keeps
/// the edge open: a PAUSED or FAILED blocker may still be resumed and
/// finish. The deadlock this deliberately accepts (a CANCELLED blocker pins
/// its dependents until a human unlinks the edge or ratifies the override)
/// is the ratified trade-off: the platform never decides for the operator.
///
/// RATIFIED DECISION OQ3: `parent` edges NEVER gate — pure genealogy.
pub fn open_blockers(task: &Task, deps: &[TaskDependency]) -> Vec<String> {
    deps.iter()
        .filter(|d| {
            d.task_id == task.id
                && d.kind == DependencyKind::Blocks
                && d.depends_on_state != TaskState::Accepted
        })
        .map(|d| d.depends_on_id.to_string())
        .collect()
}

/// RATIFIED DECISION OQ2 — the human-escape of the dependency gate. The
/// refusal of resume/acceptance is unconditional, BUT an operator may
/// explicitly ratify "continue despite" through the ordinary decisions
/// mechanism: a `dependency_override` decision with verdict APPROVED whose
/// `refs` list every currently-open blocker id. Coverage is EXACT: a
/// decision made before a NEW blocker appeared does not release the gate
/// for it, and only verdict APPROVED counts. When it does not cover, the
/// gate stands exactly as REQ-03 describes.
pub fn override_covers(task: &Task, blockers: &[String], decisions: &[Decision]) -> bool {
    if blockers.is_empty() {
        return false;
    }
    decisions.iter().any(|d| {
        d.task_id == task.id
            && d.kind == decision_kind::DEPENDENCY_OVERRIDE
            && d.verdict == Verdict::Approved
            && blockers.iter().all(|b| d.refs.iter().any(|r| r == b))
    })
}

/// The effective blockers of `task`: OPEN `blocks` edges (OQ1/OQ3) minus
/// those covered by a human override decision (OQ2). An empty result lets
/// resume/acceptance through; the non-empty result IS the refusal payload —
/// blocking ids as data (REQ-03 AC1).
pub fn effective_blockers(
    task: &Task,
    deps: &[TaskDependency],
    decisions: &[Decision],
) -> Vec<String> {
    let open = open_blockers(task, deps);
    if override_covers(task, &open, decisions) {
        Vec::new()
    } else {
        open
    }
}

// ---------------------------------------------------------------------------
// commands
// ---------------------------------------------------------------------------

pub fn start(process: &Process, task: &Task, actor: &str, now: Timestamp) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Draft],
        "start",
        CoreError::hint("task is created but its workflow not started"),
    )?;
    transition(
        process,
        task,
        process_condition::HUMAN_START,
        event_kind::WORKFLOW_STARTED,
        actor,
        now,
        json!({}),
    )
}

/// A new Requirements Specification version was published (by the Analyst
/// role or by the user via `revise`). The spec artifact must already exist in
/// `artifacts` with `status = CURRENT`. Supersedes previous versions, marks
/// dependent results stale and returns the task to REVIEW.
///
/// `human_name` is the signboard read out of the published CURRENT spec BODY
/// (REQ-TN-02: the analyst produces it as a required contract field, every
/// publication path — engine run, manual `task revise`, `artifact advance` —
/// extracts it with the ONE helper `human_name_from_spec` and hands it HERE;
/// this command is the single writer of the field on publication). `Some(v)`
/// REPLACES the stored name wholesale — a rework spec re-signs the task from
/// its own body, never a delta (REQ-TN-04, ratified OQ-HP-4 idiom); `None`
/// (a spec published under @1..@3, no name in the body) keeps the previous
/// name untouched — the obligation is not retroactive (REQ-TN-02 AC3). The
/// title is never touched (REQ-TN-01 AC2). The name lands on the task row
/// The statement checker's verdict: the task's OWN statement names the user,
/// the observable result, the boundaries and the volume, so analysis may
/// start. It designs nothing.
pub fn statement_approved(
    process: &Process,
    task: &Task,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Statement],
        "publish-statement-review",
        CoreError::hint("the statement is checked only while the task is in STATEMENT"),
    )?;
    transition(
        process,
        task,
        process_condition::STATEMENT_APPROVED,
        event_kind::STATEMENT_REVIEWED,
        actor,
        now,
        json!({}),
    )
}

/// inside the SAME commit as the transition and its event.
pub fn requirements_published(
    process: &Process,
    task: &Task,
    artifacts: &[Artifact],
    reason: Option<&str>,
    human_name: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[
            TaskState::Analysis,
            TaskState::Review,
            TaskState::Approval,
            TaskState::Implementation,
            TaskState::Qa,
            TaskState::Rework,
        ],
        if task.requirements_seq == 0 {
            "publish-requirements"
        } else {
            "revise"
        },
        CoreError::hint(
            "run `devai task start` first; a specification can only be published while the task is in ANALYSIS/REVIEW/APPROVAL/IMPLEMENTATION/QA/REWORK",
        ),
    )?;
    let Some(spec) = current_spec(artifacts) else {
        return Err(CoreError::guard(
            "no CURRENT REQUIREMENTS_SPEC artifact found",
        ));
    };

    let is_revise = task.requirements_seq > 0;
    // REQ-TN-02/04: the name this publication writes. Absence keeps the
    // previous stored value (a legacy-body publication does not clear a
    // signboard); presence replaces it whole.
    let name_now: Option<&str> = human_name.or(task.human_name.as_deref());
    let mut m = transition(
        process,
        task,
        process_condition::SPEC_PUBLISHED,
        if is_revise {
            event_kind::REQUIREMENTS_REVISED
        } else {
            event_kind::REQUIREMENTS_PUBLISHED
        },
        actor,
        now,
        json!({
            (json_field::REQUIREMENTS_SEQ): spec.seq,
            (json_field::SPEC_ID): spec.id.to_string(),
            (json_field::REASON): reason,
            (json_field::HUMAN_NAME): name_now,
        }),
    )?;
    m.task.requirements_seq = spec.seq;
    m.task.human_name = name_now.map(|s| s.to_string());

    // The predecessor specs this publication replaces. The set is keyed on
    // (kind, older seq), NOT on CURRENT: since the store-level generic
    // supersession (REQ-001) the publication already flipped prior CURRENT
    // rows to SUPERSEDED inside its own transaction before this transition
    // ever sees the snapshot, and a CURRENT-only filter would resolve to an
    // empty set — silently killing the stale-closure propagation below
    // (REQ-007). Only rows not yet marked SUPERSEDED get a status flip in
    // this mutation, so the store event log stays the single source of
    // supersession events and no already-flipped row is written twice
    // (REQ-007 acceptance: no double flip, no competing sources).
    let predecessors: Vec<&Artifact> = artifacts
        .iter()
        .filter(|a| a.kind == ArtifactKind::RequirementsSpec && a.id != spec.id && a.seq < spec.seq)
        .collect();
    let superseded: Vec<Id> = predecessors.iter().map(|a| a.id).collect();
    for a in predecessors
        .iter()
        .filter(|a| a.status != ArtifactStatus::Superseded)
    {
        m.artifact_status.push((a.id, ArtifactStatus::Superseded));
    }

    // Downstream results of the superseded specification become STALE.
    if is_revise {
        let staled = stale_closure(artifacts, &superseded);
        if !staled.is_empty() {
            m.artifact_status
                .extend(staled.iter().map(|id| (*id, ArtifactStatus::Stale)));
            m.events.push(EventDraft {
                kind: event_kind::ARTIFACTS_STALED,
                actor: actor.to_string(),
                payload: json!({ (json_field::STALED): staled.iter().map(|i| i.to_string()).collect::<Vec<_>>(), (json_field::CAUSE): stale_cause::REQUIREMENTS_REVISION }),
            });
        }
    }
    Ok(m)
}

/// Гейт круга «анализ ↔ проверка» — имя в событиях и в вопросах. Строка
/// машинная: по ней (и по двум объявленным вариантам ответа) окно узнаёт этот
/// вопрос, а путь ответа выбирает СВОЮ команду, а не читает текст.
pub const GATE_REVIEW_CYCLE: &str = "review-cycle";

/// Актор ПЛАТФОРМЕННЫХ перемещений: круг по весу замечаний двигает платформа —
/// ни роль (она лишь пишет замечания), ни человек (его очередь наступает,
/// только когда блокеров нет).
pub const PLATFORM_ACTOR: &str = "platform";

/// Проверка закончилась: вердикт записывается фактом, а дальнейшее решает
/// ВЕС замечаний, не вердикт.
///
/// — есть блокер (или мажор при включённой настройке): платформа САМА
///   открывает следующий круг — задача уходит в ANALYSIS, аналитик
///   запускается тем же ходом движка; человек не спрашивается;
/// — блокеров нет: задача ждёт человека и получает РОВНО ОДИН блокирующий
///   вопрос с двумя вариантами («вернуть в анализ …» / «на подпись»).
///
/// В APPROVAL не ведёт ни один вердикт: туда попадают только ответом
/// человека. Вопрос и парковка (или переход и его событие) лежат в ОДНОЙ
/// мутации — припаркованное дело всегда отвечаемо.
#[allow(clippy::too_many_arguments)]
pub fn review_finished(
    process: &Process,
    task: &Task,
    verdict: Verdict,
    summary: Option<&str>,
    findings: &[crate::review::Finding],
    major_triggers_cycle: bool,
    round: u32,
    question_id: Id,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Review],
        "record-review",
        CoreError::hint("an independent review applies only in REVIEW"),
    )?;
    let counts = crate::review::Counts::of(findings);
    let recorded = EventDraft {
        kind: event_kind::REVIEW_RECORDED,
        actor: actor.to_string(),
        payload: json!({ (json_field::VERDICT): verdict.as_str(), (json_field::SUMMARY): summary }),
    };
    let mut m = match crate::review::decide(findings, major_triggers_cycle) {
        crate::review::RoundDecision::StartRound => {
            // Причина круга — машинная строка с двумя числами: «круг N ·
            // блокеров K». Её же читает человек в журнале.
            let reason = format!(
                "круг {round} · блокеров {blockers}",
                blockers = counts.blockers
            );
            let facts = crate::review::RoundFacts::new(round, counts, major_triggers_cycle);
            let mut payload = facts.payload();
            payload[json_field::REASON] = json!(reason);
            // Круг открывает ПЛАТФОРМА: роль только записала замечания.
            transition(
                process,
                task,
                process_condition::REVIEW_REJECTED,
                event_kind::REVIEW_CYCLE_STARTED,
                PLATFORM_ACTOR,
                now,
                payload,
            )?
        }
        crate::review::RoundDecision::AskHuman => {
            let facts = crate::review::RoundFacts::new(round, counts, major_triggers_cycle);
            let mut m = hold(
                process,
                task,
                HoldKind::Question,
                event_kind::QUESTION_RAISED,
                actor,
                now,
                {
                    let mut p = facts.payload();
                    p[json_field::QUESTION_ID] = json!(question_id.to_string());
                    p[json_field::GATE] = json!(GATE_REVIEW_CYCLE);
                    p["blocking"] = json!(true);
                    p
                },
            )?;
            // Запомненная стадия — REVIEW: ответ снимает удержание, но адрес
            // каждого ответа свой (анализ или подпись).
            m.task.return_state = Some(TaskState::Review);
            m.questions.push(QuestionDraft {
                id: question_id,
                text: format!(
                    "Что случилось: проверка закончила круг — в отчёте замечаний {findings}, \
                     блокирующих {blockers}.\n\
                     Почему спрашиваю: вердикт проверки сам задачу дальше не двигает; что делать \
                     с замечаниями — решаете вы.\n\
                     Что сделать: ответьте `{back} 1,3` — аналитик возьмёт в работу ТОЛЬКО эти \
                     пункты (номера — из отчёта, с 1); `{back} {all}` — все замечания отчёта; \
                     `{sign}` — требования уходят на подпись, реализация начнётся после неё.",
                    findings = counts.findings,
                    blockers = counts.blockers,
                    back = review_cycle_answer::BACK_TO_ANALYSIS,
                    all = review_cycle_answer::ALL_ITEMS,
                    sign = review_cycle_answer::SIGN_OFF,
                ),
                context: Some(format!(
                    "gate={GATE_REVIEW_CYCLE} round={round} findings={} blockers={} majors={}",
                    counts.findings, counts.blockers, counts.majors
                )),
                options: review_cycle_answer::ALL
                    .iter()
                    .map(|option| (*option).to_string())
                    .collect(),
                blocking: true,
            });
            m
        }
    };
    m.events.insert(0, recorded);
    Ok(m)
}

/// Ответ человека на гейт круга: «вернуть в анализ …» (номера пунктов отчёта)
/// или «на подпись». Обе двери — человеческий акт; вердикт проверки ни одну
/// из них не открывает.
///
/// «Вернуть в анализ» уводит задачу в ANALYSIS вместе с выбором: выбранные
/// номера едут в событии круга, и следующий прогон аналитика получает ровно
/// их. «На подпись» ведёт в APPROVAL — тот самый человеческий акт.
pub fn answer_review_cycle(
    process: &Process,
    task: &Task,
    question_id: Id,
    facts: &crate::review::RoundFacts,
    answer: &review_cycle_answer::Answer,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::WaitingForInput],
        "answer-review-cycle",
        CoreError::hint("the task is not waiting for the review-cycle answer"),
    )?;
    if task.return_state != Some(TaskState::Review) {
        return Err(CoreError::guard(format!(
            "this question did not come from a finished review (remembered stage: {}) — it is not the review-cycle gate",
            task
                .return_state
                .map(|s| s.as_str().to_string())
                .unwrap_or_else(|| "none".into())
        )));
    }
    match answer {
        review_cycle_answer::Answer::SignOff => transition(
            process,
            task,
            process_condition::REWIND_TO_APPROVAL,
            event_kind::REVIEW_SIGNED_OFF,
            actor,
            now,
            json!({
                (json_field::QUESTION_ID): question_id.to_string(),
                (json_field::ROUND): facts.round,
            }),
        ),
        review_cycle_answer::Answer::BackToAnalysis(numbers) => {
            let facts = facts.clone().with_selection(numbers.clone());
            let mut payload = facts.payload();
            payload[json_field::REASON] = json!(format!(
                "{word} {list}",
                word = review_cycle_answer::BACK_TO_ANALYSIS,
                list = numbers
                    .iter()
                    .map(|n| n.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
            payload[json_field::QUESTION_ID] = json!(question_id.to_string());
            transition(
                process,
                task,
                process_condition::REWIND_TO_ANALYSIS,
                event_kind::REVIEW_CYCLE_STARTED,
                actor,
                now,
                payload,
            )
        }
    }
}

/// Запись вердикта проверки как ФАКТА перехода. Движок её больше не зовёт для
/// решения «куда дальше» (в подпись ведёт только человек), но примитив остаётся
/// объявленным путём: тесты и внешние двери записывают вердикт через него.
pub fn review_recorded(
    process: &Process,
    task: &Task,
    verdict: Verdict,
    summary: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Review],
        "record-review",
        CoreError::hint("an independent review applies only in REVIEW"),
    )?;
    // Вердикт — ФАКТ проверки, а не дверь в подпись: любое слово проверяющего
    // оставляет дело в цикле (условие `review_rejected`). В подпись ведёт
    // только акт человека, поэтому `review_finished` объявляется отдельно.
    let condition = process_condition::REVIEW_REJECTED;
    transition(
        process,
        task,
        condition,
        event_kind::REVIEW_RECORDED,
        actor,
        now,
        json!({ (json_field::VERDICT): verdict.as_str(), (json_field::SUMMARY): summary }),
    )
}

/// Человек отправил проверенную спеку на подпись — АКТ, а не вердикт.
/// Вердикт проверки сам никуда не ведёт (он факт журнала), поэтому дверь в
/// APPROVAL объявлена отдельным человеческим условием `rewind_to_approval`.
pub fn review_signed_off(
    process: &Process,
    task: &Task,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Review],
        "sign-off-review",
        CoreError::hint("only a finished review can be sent to the signature gate"),
    )?;
    transition(
        process,
        task,
        process_condition::REWIND_TO_APPROVAL,
        event_kind::REVIEW_SIGNED_OFF,
        actor,
        now,
        json!({}),
    )
}

pub fn approve_requirements(
    process: &Process,
    task: &Task,
    rationale: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Approval],
        "approve",
        CoreError::hint(
            "implementation may only start after requirements were independently reviewed and approved here",
        ),
    )?;
    if task.requirements_seq == 0 {
        return Err(CoreError::guard("no requirements version to approve"));
    }
    transition(
        process,
        task,
        process_condition::HUMAN_APPROVED,
        event_kind::REQUIREMENTS_APPROVED,
        actor,
        now,
        json!({
            "requirements_seq": task.requirements_seq,
            "rationale": rationale,
        }),
    )
}

pub fn reject_requirements(
    process: &Process,
    task: &Task,
    rationale: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Approval],
        "reject",
        CoreError::hint("requirements can be rejected only while in APPROVAL"),
    )?;
    transition(
        process,
        task,
        process_condition::HUMAN_REJECTED,
        event_kind::REQUIREMENTS_REJECTED,
        actor,
        now,
        json!({ (json_field::RATIONALE): rationale }),
    )
}

/// R5 QA (rl/error-handling/rel/error-context): the TYPED outcome of
/// reading one stored report body — the honest vocabulary the gate records
/// when a side cannot be compared. A missing blob and a corrupt (unparse-
/// able) body were previously collapsed into the same silent `None` as a
/// readable body without a `commit` field; the gate's SEMANTICS stay
/// unchanged (REQ-RG-04: never guess, proceed incomparable), only the
/// record becomes distinguishable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportBodyRead {
    /// The body read and parsed; the optional commit is what it names.
    Readable,
    /// The blob bytes are absent/unreadable from the store.
    Missing,
    /// The blob bytes exist but are not parseable JSON — corruption.
    Corrupt,
}

/// One previous IMPLEMENTATION_REPORT as the producer read it from stored
/// values: identity + version order + the platform-stamped `commit` the body
/// carries (engine-side stamp of implementation-report@2). `None` commit means
/// "this report names no comparable commit" (read-only producer, pre-@2 body,
/// manual publication without the field) — a fact the gate must SEE, not guess.
/// `body` says WHY the commit could be absent (R5): readable-but-unnamed,
/// missing, or corrupt.
#[derive(Clone, Debug)]
pub struct PriorImplementationReport {
    pub artifact_id: Id,
    pub seq: u32,
    pub commit: Option<String>,
    pub body: ReportBodyRead,
}

/// The stored facts a producer assembles AT PUBLICATION TIME for
/// [`implementation_reported`] (REQ-RG-01: producer-side detection, never
/// read-time; comparison over stored values only, no git recompute). The gate
/// itself lives in this module — the single serialization point every
/// publication path passes through, so no producer can bypass it.
#[derive(Clone, Debug)]
pub struct ImplementationReportFacts {
    pub summary: Option<String>,
    /// The report being published (already stored when this command runs).
    pub current_report: Id,
    /// Its stamped `commit`, read from the stored body.
    pub current_commit: Option<String>,
    /// R5 QA (rl/error-handling): WHY the current commit could be absent —
    /// the typed read outcome of the same body read that produced
    /// `current_commit` (readable-but-unnamed / missing / corrupt).
    pub current_body: ReportBodyRead,
    /// Every other IMPLEMENTATION_REPORT of the task; the gate compares
    /// against the one with the highest `seq`.
    pub priors: Vec<PriorImplementationReport>,
    /// The task's stored `rework_noop_ratified` decisions (REQ-RG-03: only a
    /// human command records one; the engine never does).
    pub ratifications: Vec<Decision>,
    /// The `quality.returned` rationale that opened the current REWORK cycle,
    /// quoted into the gate event (REQ-RG-02 AC1: the loud record names the
    /// points the skipped rework was supposed to fix).
    pub qa_return_rationale: Option<String>,
}

impl ImplementationReportFacts {
    /// Facts for a producer with nothing to compare against — a first report,
    /// an IMPLEMENTATION publication the gate never touches (REQ-RG-01), or a
    /// test fixture. A REWORK publication built from `bare` facts resolves to
    /// the distinct INCOMPARABLE outcome of REQ-RG-04, never to a silent pass.
    pub fn bare(current_report: Id) -> Self {
        Self {
            summary: None,
            current_report,
            current_commit: None,
            current_body: ReportBodyRead::Readable,
            priors: Vec::new(),
            ratifications: Vec::new(),
            qa_return_rationale: None,
        }
    }
}

/// Publish of an IMPLEMENTATION_REPORT: IMPLEMENTATION → QA as always;
/// REWORK → QA only through the empty-rework gate (REQ-RG-01..04). The gate
/// compares the stamped `commit` of the report being published with the stamped
/// `commit` of the previous report (by seq) of the same task. Identical — and
/// not yet ratified for this exact pair — is NOT a silent ride into QA: the
/// task parks in WAITING_FOR_INPUT (returning to REWORK) on a blocking question
/// and an immutable trip event naming both reports, both shas and the QA
/// return that opened the cycle (REQ-RG-02). A human `rework_noop_ratified`
/// decision covering the pair re-opens the passage with `ratified_by` on the
/// transition event (REQ-RG-03); a ratification belongs to its cycle's pair
/// only, never to the task at large (AC4). Uncomparable sides produce the
/// distinct `qa.rework_gate_incomparable` record and NO verdict claim
/// (REQ-RG-04).
pub fn implementation_reported(
    process: &Process,
    task: &Task,
    facts: &ImplementationReportFacts,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Implementation, TaskState::Rework],
        "publish-implementation-report",
        CoreError::hint("implementation reports are recorded in IMPLEMENTATION or REWORK"),
    )?;

    let mut payload = json!({ "summary": facts.summary });
    let mut incomparable: Option<(&'static str, Option<String>)> = None;
    // The gate binds REWORK publications only: the first report of a task and
    // an IMPLEMENTATION publication have nothing to compare against by
    // construction and pass exactly as before (REQ-RG-01).
    if task.state == TaskState::Rework {
        match facts.priors.iter().max_by_key(|p| p.seq) {
            None => {
                incomparable = Some(("no prior implementation report to compare against", None));
            }
            Some(prior) => {
                let prev_sha = prior.commit.as_deref();
                let cur_sha = facts.current_commit.as_deref();
                match (prev_sha, cur_sha) {
                    (Some(p), Some(c)) if p == c => {
                        // Identical tips: with the worktree discipline an
                        // unchanged rework re-names the same commit
                        // (worktree.rs `commit_platform_work` returns the tip,
                        // never an empty commit) — so equality means the
                        // rework brought no new work.
                        let ratified = facts.ratifications.iter().find(|d| {
                            d.kind == decision_kind::REWORK_NOOP_RATIFIED
                                && d.verdict == Verdict::Approved
                                && d.refs.iter().any(|r| *r == prior.artifact_id.to_string())
                                && d.refs
                                    .iter()
                                    .any(|r| *r == facts.current_report.to_string())
                        });
                        match ratified {
                            None => {
                                return empty_rework_trip(
                                    process, task, facts, prior, p, c, actor, now,
                                );
                            }
                            Some(d) => {
                                payload[json_field::GATE] = json!("empty-rework");
                                payload[json_field::VERDICT] = json!("IDENTICAL_RATIFIED");
                                payload[json_field::PREV_REPORT] =
                                    json!(prior.artifact_id.to_string());
                                payload[json_field::PREV_COMMIT] = json!(p);
                                payload[json_field::RATIFIED_BY] = json!(d.id.to_string());
                            }
                        }
                    }
                    (Some(p), Some(c)) => {
                        payload[json_field::GATE] = json!("empty-rework");
                        payload[json_field::VERDICT] = json!("DISTINCT");
                        payload[json_field::PREV_REPORT] = json!(prior.artifact_id.to_string());
                        payload[json_field::PREV_COMMIT] = json!(p);
                        payload[json_field::CURRENT_COMMIT] = json!(c);
                    }
                    _ => {
                        // REQ-RG-04: at least one side names no commit. The
                        // passage proceeds (the contract leaves `commit`
                        // optional by construction — forcing it would punish
                        // the legitimate read-only producer), but the record
                        // says the comparison NEVER RAN.
                        // R5 QA (rl/error-handling/rel/error-context): the
                        // record now NAMES WHY the commit could not be read —
                        // a corrupt body and an absent blob are distinct
                        // facts, no longer collapsed into the silent same
                        // phrase as a readable body that names no commit.
                        // Semantics unchanged: never guess, proceed
                        // incomparable.
                        let side: &'static str = match (prior.body, facts.current_body) {
                            (ReportBodyRead::Corrupt, ReportBodyRead::Corrupt) => {
                                "both report bodies are corrupt (unreadable as JSON)"
                            }
                            (ReportBodyRead::Corrupt, _) => {
                                "the previous report body is corrupt (unreadable as JSON)"
                            }
                            (_, ReportBodyRead::Corrupt) => {
                                "the published report body is corrupt (unreadable as JSON)"
                            }
                            (ReportBodyRead::Missing, ReportBodyRead::Missing) => {
                                "neither report body is present in the store"
                            }
                            (ReportBodyRead::Missing, _) => {
                                "the previous report body is absent from the store"
                            }
                            (_, ReportBodyRead::Missing) => {
                                "the published report body is absent from the store"
                            }
                            (ReportBodyRead::Readable, ReportBodyRead::Readable) => {
                                if prev_sha.is_none() && cur_sha.is_none() {
                                    "neither report names a stamped commit"
                                } else if prev_sha.is_none() {
                                    "the previous report names no stamped commit"
                                } else {
                                    "the published report names no stamped commit"
                                }
                            }
                        };
                        incomparable = Some((side, Some(prior.artifact_id.to_string())));
                    }
                }
            }
        }
    }

    let mut m = transition(
        process,
        task,
        process_condition::IMPLEMENTATION_REPORTED,
        event_kind::IMPLEMENTATION_REPORTED,
        actor,
        now,
        payload,
    )?;
    if let Some((reason, prev_report)) = incomparable {
        m.events.push(EventDraft {
            kind: event_kind::QA_REWORK_GATE_INCOMPARABLE,
            actor: actor.to_string(),
            payload: json!({
                (json_field::PREV_REPORT): prev_report,
                (json_field::CURRENT_REPORT): facts.current_report.to_string(),
                (json_field::REASON): reason,
            }),
        });
    }
    Ok(m)
}

/// The loud outcome of an unratified identical-commit REWORK publication:
/// the task parks in WAITING_FOR_INPUT returning to REWORK, one immutable
/// `qa.rework_gate_tripped` event names both reports, both shas and the QA
/// points that were supposed to be fixed, and the blocking question the
/// operator acts on is carried IN this mutation so the store persists it in
/// the same transaction (REQ-RG-02: no quiet log-only exit, no state change
/// without an answerable question).
fn empty_rework_trip(
    process: &Process,
    task: &Task,
    facts: &ImplementationReportFacts,
    prior: &PriorImplementationReport,
    prev_sha: &str,
    cur_sha: &str,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    let question_id = new_id();
    let mut m = hold(
        process,
        task,
        HoldKind::Question,
        event_kind::QUESTION_RAISED,
        actor,
        now,
        json!({
            (json_field::QUESTION_ID): question_id.to_string(),
            "blocking": true,
            (json_field::GATE): "empty-rework",
        }),
    )?;
    m.events.push(EventDraft {
        kind: event_kind::QA_REWORK_GATE_TRIPPED,
        actor: actor.to_string(),
        payload: json!({
            (json_field::PREV_REPORT): prior.artifact_id.to_string(),
            (json_field::CURRENT_REPORT): facts.current_report.to_string(),
            (json_field::PREV_COMMIT): prev_sha,
            (json_field::CURRENT_COMMIT): cur_sha,
            (json_field::QA_RETURN_RATIONALE): facts.qa_return_rationale,
            (json_field::QUESTION_ID): question_id.to_string(),
        }),
    });
    m.questions.push(empty_rework_question(
        task,
        facts,
        prior,
        prev_sha,
        cur_sha,
        question_id,
    ));
    Ok(m)
}

/// The answerable half of the trip (REQ-RG-02): the operator is told WHAT was
/// skipped, both commits, the QA return that opened the cycle and the one
/// command that can legitimately ratify a no-op.
fn empty_rework_question(
    task: &Task,
    facts: &ImplementationReportFacts,
    prior: &PriorImplementationReport,
    prev_sha: &str,
    cur_sha: &str,
    question_id: Id,
) -> QuestionDraft {
    let rationale = facts
        .qa_return_rationale
        .as_deref()
        .unwrap_or("(rationale not stored)");
    QuestionDraft {
        id: question_id,
        text: format!(
            "REWORK publication {} names commit {cur_sha} — the SAME commit as report {} \
             ({prev_sha}): the rework captured no new changes. QA returned with: {rationale}. If \
             the points were genuinely already satisfied, the operator may ratify the no-op \
             explicitly: `devai task ratify-empty-rework {} --rationale \"why no fixes were \
             required\"` (a stored human decision — the QA transition will cite it). Otherwise \
             run the implementation-agent with the actual fixes and publish again.",
            facts.current_report, prior.artifact_id, task.id,
        ),
        context: Some(format!(
            "gate=empty-rework prev={} current={} commit={cur_sha}",
            prior.artifact_id, facts.current_report
        )),
        options: vec![
            "ratify-empty-rework (no fixes were required)".into(),
            "re-run implementation with fixes".into(),
        ],
        blocking: true,
    }
}

pub fn accept(
    process: &Process,
    task: &Task,
    artifacts: &[Artifact],
    deps: &[TaskDependency],
    decisions: &[Decision],
    rationale: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Qa],
        "accept",
        CoreError::hint("acceptance applies only in QA"),
    )?;
    // REQ-03: the human gate cannot pass a task an open blocker still
    // holds; the refusal enumerates the blocking ids. The only release is
    // the human's own `dependency_override` decision (ratified OQ2) —
    // checked here against the same stored decisions the QA auditor reads.
    let blockers = effective_blockers(task, deps, decisions);
    if !blockers.is_empty() {
        return Err(CoreError::OpenBlockers { blockers });
    }
    require_current_quality_report(artifacts)?;
    Ok(transition(
        process,
        task,
        process_condition::HUMAN_ACCEPTED,
        event_kind::TASK_ACCEPTED,
        actor,
        now,
        json!({ "rationale": rationale }),
    )?)
}

/// Acceptance is not a formality: an independent, CURRENT quality report is
/// the platform's evidence that somebody else checked the work.
fn require_current_quality_report(artifacts: &[Artifact]) -> CoreResult<()> {
    if artifacts
        .iter()
        .any(|a| a.kind == ArtifactKind::QualityReport && a.status == ArtifactStatus::Current)
    {
        return Ok(());
    }
    Err(CoreError::guard(
        "acceptance requires a CURRENT QUALITY_REPORT artifact: checks must be independent of the implementation",
    ))
}

/// Взять назад СВОЙ возврат на доработку (человек). Возврат вернул дело в
/// REWORK и потушил отчёт приёмки — вернуть его было нечем: принять можно
/// только в QA, а QA без нового прогона недостижимо. Здесь отчёт, потушенный
/// ИМЕННО возвратом, снова становится CURRENT: он не был отменён по существу,
/// человек передумал. Новый отчёт, опубликованный после возврата, двери не
/// даёт — тогда возврат уже не последнее слово.
pub fn undo_return(
    process: &Process,
    task: &Task,
    artifacts: &[Artifact],
    rationale: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Rework],
        "unreturn",
        CoreError::hint("вернуть возврат можно только пока дело в REWORK"),
    )?;
    // Воскрешаем РОВНО ОДИН отчёт — ПОСЛЕДНИЙ опубликованный. Множество
    // потушенных отчётов у дела обычно не одно, а хранилище держит единственный
    // CURRENT на (задача, вид): оживить все разом — UNIQUE constraint failed
    // (живой прецедент 16.11), оживить не тот — переписать историю.
    let staled_one: Option<Id> = artifacts
        .iter()
        .filter(|a| a.kind == ArtifactKind::QualityReport && a.status == ArtifactStatus::Stale)
        .max_by_key(|a| a.seq)
        .map(|a| a.id);
    let Some(newest) = staled_one else {
        return Err(CoreError::guard(
            "нет потушенного отчёта приёмки: возвращать нечего — дело уже ушло дальше",
        ));
    };
    // Отчёт, опубликованный ПОСЛЕ возврата, значит, что работа всё же шла:
    // воскрешать старый отчёт поверх нового — переписывать историю.
    if artifacts
        .iter()
        .any(|a| a.kind == ArtifactKind::QualityReport && a.status == ArtifactStatus::Current)
    {
        return Err(CoreError::guard(
            "у дела есть CURRENT-отчёт приёмки: старый возврат уже не последнее слово",
        ));
    }
    let mut m = transition(
        process,
        task,
        process_condition::HUMAN_UNRETURNED,
        event_kind::TASK_UNRETURNED,
        actor,
        now,
        json!({ (json_field::RATIONALE): rationale }),
    )?;
    m.artifact_status.push((newest, ArtifactStatus::Current));
    Ok(m)
}

pub fn return_to_rework(
    process: &Process,
    task: &Task,
    artifacts: &[Artifact],
    rationale: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::Qa],
        "return",
        CoreError::hint("QA results can be returned only in QA"),
    )?;
    let mut m = transition(
        process,
        task,
        process_condition::HUMAN_RETURNED,
        event_kind::QUALITY_RETURNED,
        actor,
        now,
        json!({ (json_field::RATIONALE): rationale }),
    )?;

    stale_rejected_report(&mut m, artifacts, actor);
    Ok(m)
}

/// Ratified OQ-QH-3: rework is a DATA change, not only a presentation one.
/// The quality report the return just rejected stops being CURRENT — a stale
/// report that still reads as CURRENT is «старьё выглядит решением» at the
/// store level, which no presentation layer could honestly fix. Nothing is
/// deleted: the row keeps its content and moves to STALE until a new audit
/// publishes its successor.
fn stale_rejected_report(m: &mut Mutation, artifacts: &[Artifact], actor: &str) {
    let rejected: Vec<Id> = artifacts
        .iter()
        .filter(|a| a.kind == ArtifactKind::QualityReport && a.status == ArtifactStatus::Current)
        .map(|a| a.id)
        .collect();
    if rejected.is_empty() {
        return;
    }
    m.artifact_status
        .extend(rejected.iter().map(|id| (*id, ArtifactStatus::Stale)));
    m.events.push(EventDraft {
        kind: event_kind::ARTIFACTS_STALED,
        actor: actor.to_string(),
        payload: json!({
            (json_field::STALED): rejected.iter().map(|i| i.to_string()).collect::<Vec<_>>(),
            (json_field::CAUSE): stale_cause::REWORK_RETURN,
        }),
    });
}

/// A role raises a question. Blocking questions move the task to
/// WAITING_FOR_INPUT; the stage is remembered for restoration on answer.
/// The statement checker's open questions as one human-readable text: the
/// paragraph first, then each named question — the person reads a list, not a
/// JSON blob. Shared by the API command path and the engine so both tell the
/// human the same thing.
pub fn statement_questions_text(body: &serde_json::Value) -> String {
    let paragraph = body
        .get("human_paragraph")
        .and_then(|v| v.as_str())
        .unwrap_or("постановка не готова: у постановщика есть вопросы");
    let mut lines = vec![paragraph.to_string()];
    if let Some(items) = body.get("questions").and_then(|v| v.as_array()) {
        for (i, q) in items.iter().enumerate() {
            let text = q
                .get("text")
                .or_else(|| q.get("question"))
                .and_then(|v| v.as_str())
                .or_else(|| q.as_str());
            if let Some(t) = text {
                lines.push(format!("{}. {}", i + 1, t));
            }
        }
    }
    lines.join("\n")
}

pub fn raise_question(
    process: &Process,
    task: &Task,
    question_id: Id,
    blocking: bool,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    let payload = json!({ "question_id": question_id.to_string(), "blocking": blocking });
    if !blocking {
        return Ok(note(task, event_kind::QUESTION_RAISED, actor, now, payload));
    }
    require_state(
        task,
        &ACTIVE_STATES,
        "raise-blocking-question",
        CoreError::hint("only an active stage can wait for input"),
    )?;
    hold(
        process,
        task,
        HoldKind::Question,
        event_kind::QUESTION_RAISED,
        actor,
        now,
        payload,
    )
}

/// WHICH budget of the platform a token stop belongs to (REQ-USG-05/06): the
/// run that was refused, the task's own budget, or the calendar day's. The
/// level travels WITH the stop, so the question's words, the refusal event,
/// the stored decision and the answer path all name the same capacity — a
/// stop is never silently read as a task-level one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageLevel {
    /// One run cannot pay for itself.
    Run,
    /// The task's own budget cannot pay for one more run.
    Task,
    /// The calendar day cannot pay for one more run.
    Day,
}

impl UsageLevel {
    /// The stored token of the level (`run`/`task`/`day`) — ONE vocabulary for
    /// the event payload, the question context and the decision row.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => budget_level::RUN,
            Self::Task => budget_level::TASK,
            Self::Day => budget_level::DAY,
        }
    }

    /// The level as the human reads it: the capacity's own name, in the
    /// product's language («прогон» / «задача» / «сутки»).
    pub fn word(self) -> &'static str {
        match self {
            Self::Run => "прогон",
            Self::Task => "задача",
            Self::Day => "сутки",
        }
    }

    /// The budget the level names, in the question's own wording.
    pub fn subject(self) -> &'static str {
        match self {
            Self::Run => "бюджет прогона",
            Self::Task => "бюджет задачи",
            Self::Day => "суточный бюджет",
        }
    }

    /// The stored token, parsed — `None` for a token the platform never wrote.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            budget_level::RUN => Some(Self::Run),
            budget_level::TASK => Some(Self::Task),
            budget_level::DAY => Some(Self::Day),
            _ => None,
        }
    }
}

/// The numbers of ONE token-budget stop (task 01a1b851, REQ-USG-05/06): which
/// LEVEL ran out, what was spent, the limit it hit, what the refused run would
/// have cost and the absolute budget the human is offered. ONE value, so the
/// question text, the refusal event, the stored decision and the operator's
/// card cannot drift apart — and no surface re-derives a number from another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageStop {
    /// The capacity that ran out — the raise the human answers applies to THIS
    /// level, never to another one.
    pub level: UsageLevel,
    pub role_slug: String,
    pub spent: u64,
    pub limit: u64,
    pub expected: u64,
    pub raise_to: u64,
}

impl UsageStop {
    /// A TASK-level stop — the level every earlier stop was. Kept as its own
    /// constructor so existing callers state nothing they do not know; a stop
    /// of another level uses [`UsageStop::for_level`].
    pub fn new(role_slug: &str, spent: u64, limit: u64, expected: u64, raise_to: u64) -> Self {
        Self::for_level(
            UsageLevel::Task,
            role_slug,
            spent,
            limit,
            expected,
            raise_to,
        )
    }

    /// A stop of a NAMED level: the question, the event and the decision all
    /// carry it, so «поднять до N» raises exactly the capacity that refused.
    pub fn for_level(
        level: UsageLevel,
        role_slug: &str,
        spent: u64,
        limit: u64,
        expected: u64,
        raise_to: u64,
    ) -> Self {
        Self {
            level,
            role_slug: role_slug.to_string(),
            spent,
            limit,
            expected,
            raise_to,
        }
    }

    /// The refusal facts as a payload — the `usage.budget_refused` event, the
    /// question's context and the stored decision all read these keys.
    fn payload(&self) -> serde_json::Value {
        json!({
            (json_field::ROLE): self.role_slug,
            (json_field::LEVEL): self.level.as_str(),
            (json_field::SPENT): self.spent,
            (json_field::LIMIT): self.limit,
            (json_field::EXPECTED): self.expected,
            (json_field::TOKEN_BUDGET): self.raise_to,
        })
    }

    /// The refusal event of the stop, tied to its question.
    fn refused_event(&self, question_id: Id, actor: &str) -> EventDraft {
        let mut payload = self.payload();
        payload[json_field::QUESTION_ID] = json!(question_id.to_string());
        EventDraft {
            kind: event_kind::USAGE_BUDGET_REFUSED,
            actor: actor.to_string(),
            payload,
        }
    }

    /// The ONE question the human answers: «поднять до N» or «остановиться»,
    /// with the numbers the refusal used and what each answer will do. The
    /// capacity is NAMED by the level that ran out («прогон» / «задача» /
    /// «сутки»), and the raise offered is the absolute limit of that very
    /// capacity — one question per exhausted capacity, never a bare «нет
    /// денег».
    fn question(&self, question_id: Id) -> QuestionDraft {
        let stop = &self;
        let what = match self.level {
            UsageLevel::Run => format!(
                "бюджет прогона по токенам исчерпан — лимит прогона {limit}, а сам прогон роли \
                 `{role}` стоит ~{expected} токенов",
                limit = stop.limit,
                role = stop.role_slug,
                expected = stop.expected,
            ),
            UsageLevel::Task => format!(
                "бюджет задачи по токенам исчерпан — израсходовано {spent} из {limit}, \
                 следующий прогон роли `{role}` стоит ~{expected}",
                spent = stop.spent,
                limit = stop.limit,
                role = stop.role_slug,
                expected = stop.expected,
            ),
            UsageLevel::Day => format!(
                "суточный бюджет по токенам исчерпан — за сутки израсходовано {spent} из \
                 {limit}, прогон роли `{role}` стоит ~{expected}",
                spent = stop.spent,
                limit = stop.limit,
                role = stop.role_slug,
                expected = stop.expected,
            ),
        };
        QuestionDraft {
            id: question_id,
            text: format!(
                "Что случилось: {what}. Прогон НЕ начат: платформа остановилась до вызова \
                 модели, деньги не списаны.\n\
                 Почему важно: продолжать вслепую — это снова узнать предел из отказа \
                 провайдера. Платформа не поднимает ни один из бюджетов сама и не меняет \
                 модель.\n\
                 Что сделать: ответьте `{raise}` — {subject} поднимется до {raise_to} \
                 токенов (решение будет записано: кто, на сколько, почему), и задача \
                 продолжится; или `{stop_word}` — задача останется у человека, новых \
                 прогонов не будет.",
                subject = stop.level.subject(),
                raise = usage_budget_answer::raise_option(stop.raise_to),
                raise_to = stop.raise_to,
                stop_word = usage_budget_answer::STOP,
            ),
            context: Some(stop.context()),
            options: usage_budget_answer::options(stop.raise_to),
            blocking: true,
        }
    }

    /// The `gate=…` line the answer path reads back — one spelling for the
    /// producer and the reader. The LEVEL rides here too: the answer raises
    /// the capacity the question named, not whichever one is easiest to read.
    pub fn context(&self) -> String {
        format!(
            "gate={USAGE_BUDGET_GATE} level={} role={} spent={} limit={} expected={} raise_to={}",
            self.level.as_str(),
            self.role_slug,
            self.spent,
            self.limit,
            self.expected,
            self.raise_to
        )
    }
}

/// The token every budget-stop question carries in its context.
pub const USAGE_BUDGET_GATE: &str = "usage-budget";

/// The `level` words of a budget stop in stored payloads (REQ-USG-05). One
/// vocabulary for the producer here and every reader of the refusal event.
pub mod budget_level {
    pub const RUN: &str = "run";
    pub const TASK: &str = "task";
    pub const DAY: &str = "day";
}

/// The TOKEN BUDGET — of the run, of the task or of the day — is exhausted
/// (task 01a1b851, REQ-USG-06): the platform refuses to start the next run and
/// asks ONE human question — «поднять бюджет до N» or «остановиться». The
/// question row rides in the SAME mutation as the parked state (the
/// attempt-limit discipline: a held task is always answerable), and the
/// platform never raises a budget by itself — only the stored answer can.
///
/// The stop may park a task from ANY state a run could be refused from: the
/// working stage it stands on, a stage it returned to as rework, and even the
/// custody hold a human left it in (the platform remembers that hold and
/// returns to it). Only a task ALREADY waiting for an answer, or a finished
/// one, is refused — one question per exhausted capacity, never a stack.
pub fn park_usage_budget(
    process: &Process,
    task: &Task,
    question_id: Id,
    stop: &UsageStop,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &parkable_states(),
        "park-usage-budget",
        CoreError::hint("a token budget stops a working stage, not a task already in a hold"),
    )?;
    let mut payload = stop.payload();
    payload[json_field::QUESTION_ID] = json!(question_id.to_string());
    let mut m = hold(
        process,
        task,
        HoldKind::Question,
        event_kind::QUESTION_RAISED,
        actor,
        now,
        payload,
    )?;
    m.events.push(stop.refused_event(question_id, actor));
    m.questions.push(stop.question(question_id));
    Ok(m)
}

/// The human answered «остановиться» to the token-budget stop (REQ-USG-06
/// AC5): the question is answered and the task moves to its DECLARED
/// human-custody hold, remembering the stage it was stopped in. The platform
/// never resumes it by itself — the same shape as the attempt-limit stop, so a
/// stopped task is never left in a «waiting for input» hold nobody asked.
pub fn answer_usage_budget_stop(
    process: &Process,
    task: &Task,
    question_id: Id,
    stop: &UsageStop,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::WaitingForInput],
        "stop-on-usage-budget",
        CoreError::hint("the task is not waiting for the token-budget answer"),
    )?;
    let from = task.state;
    let to = process.hold_target(HoldKind::Block)?;
    let mut next = task.clone();
    next.state = to;
    next.updated_at = now;
    next.lock_version += 1;
    // The remembered WORKING stage carries over: a later human release returns
    // to it, not to this hold.
    next.return_state = task.return_state.or(Some(from));
    Ok(Mutation {
        task: next,
        events: vec![
            stop_answered_event(question_id, from, to, actor),
            stop_recorded_event(question_id, stop, from, to, actor),
        ],
        artifact_status: Vec::new(),
        questions: Vec::new(),
    })
}

/// The plain `question.answered` row of the stop — the same event every other
/// answer writes, so the question's history needs no second vocabulary.
fn stop_answered_event(question_id: Id, from: TaskState, to: TaskState, actor: &str) -> EventDraft {
    EventDraft {
        kind: event_kind::QUESTION_ANSWERED,
        actor: actor.to_string(),
        payload: json!({
            (json_field::QUESTION_ID): question_id.to_string(),
            (json_field::ANSWER): usage_budget_answer::STOP,
            (json_field::FROM): from.as_str(),
            (json_field::TO): to.as_str(),
        }),
    }
}

/// The stop as its OWN fact of the history, with the numbers the human
/// answered: `usage.budget_stopped`.
fn stop_recorded_event(
    question_id: Id,
    stop: &UsageStop,
    from: TaskState,
    to: TaskState,
    actor: &str,
) -> EventDraft {
    EventDraft {
        kind: event_kind::USAGE_BUDGET_STOPPED,
        actor: actor.to_string(),
        payload: json!({
            (json_field::QUESTION_ID): question_id.to_string(),
            (json_field::ROLE): stop.role_slug,
            (json_field::LEVEL): stop.level.as_str(),
            (json_field::SPENT): stop.spent,
            (json_field::LIMIT): stop.limit,
            (json_field::EXPECTED): stop.expected,
            (json_field::ANSWER): usage_budget_answer::STOP,
            (json_field::FROM): from.as_str(),
            (json_field::TO): to.as_str(),
        }),
    }
}

pub fn answer_question(
    process: &Process,
    task: &Task,
    question_id: Id,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::WaitingForInput],
        "answer",
        CoreError::hint("the task is not waiting for input"),
    )?;
    let mut m = transition(
        process,
        task,
        process_condition::HUMAN_RESUMED,
        event_kind::QUESTION_ANSWERED,
        actor,
        now,
        json!({ "question_id": question_id.to_string() }),
    )?;
    m.task.return_state = None;
    Ok(m)
}

/// The attempt limit tripped (REQ-AL-05): one role completed `attempts`
/// executions without a substantive shift, so the platform stops BEFORE the
/// next launch and asks ONE question — role, attempts, limit, and exactly two
/// stored options. Nothing is retried automatically and no role/model switch
/// is promised. The question row rides in the SAME mutation as the parked
/// state (the empty-rework / agent-failure discipline: a held task is always
/// answerable).
pub fn park_attempt_limit(
    process: &Process,
    task: &Task,
    question_id: Id,
    role_slug: &str,
    attempts: u32,
    limit: u32,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &ACTIVE_STATES,
        "park-attempt-limit",
        CoreError::hint("only an active stage can be stopped by the attempt limit"),
    )?;
    let payload = json!({
        (json_field::QUESTION_ID): question_id.to_string(),
        "blocking": true,
        (json_field::GATE): "attempt-limit",
        (json_field::ROLE): role_slug,
        (json_field::ATTEMPT): attempts,
        (json_field::LIMIT): limit,
    });
    let mut m = hold(
        process,
        task,
        HoldKind::Question,
        event_kind::QUESTION_RAISED,
        actor,
        now,
        payload,
    )?;
    m.events.push(EventDraft {
        kind: event_kind::ATTEMPT_LIMIT_TRIPPED,
        actor: actor.to_string(),
        payload: json!({
            (json_field::ROLE): role_slug,
            (json_field::ATTEMPT): attempts,
            (json_field::LIMIT): limit,
            (json_field::QUESTION_ID): question_id.to_string(),
        }),
    });
    m.questions.push(QuestionDraft {
        id: question_id,
        text: format!(
            "Что случилось: роль `{role_slug}` отработала {attempts} попыток без прогресса \
             (предел {limit}) — ни стадия, ни вердикт, ни сходимость не сдвинулись.\n\
             Почему важно: платформа не продолжает сама, не меняет роль и не меняет модель; \
             следующий запуск упрётся в тот же предел.\n\
             Что сделать: ответьте `{proceed}` — счётчик этой роли начнётся с нуля, задача \
             вернётся в прерванную стадию и запустится; или `{halt}` — задача останется в \
             удержании у человека (не отмена и не провал; это отдельные действия).",
            proceed = attempt_limit_answer::CONTINUE,
            halt = attempt_limit_answer::STOP,
        ),
        context: Some(format!(
            "gate=attempt-limit role={role_slug} attempts={attempts} limit={limit}"
        )),
        options: attempt_limit_answer::ALL
            .iter()
            .map(|option| (*option).to_string())
            .collect(),
        blocking: true,
    });
    Ok(m)
}

/// The human answered «остановить» to the attempt-limit question (REQ-AL-06):
/// the task leaves the question hold for the DECLARED human-custody address
/// (`holds.block`) and keeps the remembered working stage. It is NOT cancelled
/// and NOT failed — both stay separate human actions; nothing launches from a
/// held state, so no automatic continuation exists.
pub fn answer_attempt_limit_stop(
    process: &Process,
    task: &Task,
    question_id: Id,
    role_slug: &str,
    attempts: u32,
    limit: u32,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[TaskState::WaitingForInput],
        "stop-on-attempt-limit",
        CoreError::hint("the task is not waiting for the attempt-limit answer"),
    )?;
    let to = process.hold_target(HoldKind::Block)?;
    let from = task.state;
    let mut next = task.clone();
    next.state = to;
    next.updated_at = now;
    next.lock_version += 1;
    // The remembered WORKING stage of the question hold carries over: a later
    // human release returns to it, not to this hold.
    let stage = task.return_state;
    next.return_state = stage.or(Some(from));
    Ok(Mutation {
        task: next,
        events: vec![
            EventDraft {
                kind: event_kind::QUESTION_ANSWERED,
                actor: actor.to_string(),
                payload: json!({
                    (json_field::QUESTION_ID): question_id.to_string(),
                    (json_field::ANSWER): attempt_limit_answer::STOP,
                    (json_field::FROM): from.as_str(),
                    (json_field::TO): to.as_str(),
                }),
            },
            EventDraft {
                kind: event_kind::ATTEMPT_LIMIT_STOPPED,
                actor: actor.to_string(),
                payload: json!({
                    (json_field::QUESTION_ID): question_id.to_string(),
                    (json_field::ROLE): role_slug,
                    (json_field::ATTEMPT): attempts,
                    (json_field::LIMIT): limit,
                    (json_field::ANSWER): attempt_limit_answer::STOP,
                    (json_field::FROM): from.as_str(),
                    (json_field::TO): to.as_str(),
                }),
            },
        ],
        artifact_status: Vec::new(),
        questions: Vec::new(),
    })
}

/// The response-form correction loop exhausted its configured attempts
/// (OQ-FG-08, ratified): the task parks in WAITING_FOR_INPUT on a blocking
/// question carrying the FULL violation list of the last attempt — a bare
/// FAILED leaves the operator no "what to fix" list. Same loudness discipline
/// as the empty-rework gate (REQ-RG-02 precedent): the parked state is a real,
/// answerable question persisted in the SAME mutation/transaction, never a
/// log-only exit. The workflow effect of a form exhaustion is exactly this
/// park — the stage itself is replayed by the next `advance` once answered.
pub fn escalate_form_rejection(
    process: &Process,
    task: &Task,
    question_id: Id,
    role_slug: &str,
    attempts: u32,
    violations: &[String],
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &ACTIVE_STATES,
        "escalate-form-rejection",
        CoreError::hint("only an active stage can park on a form escalation"),
    )?;
    let bullet_list = violations
        .iter()
        .map(|v| format!("\n  - {v}"))
        .collect::<String>();
    // Ratified OQ-HP-5: the escalation is the MOST human place in the loop —
    // it must carry a plain-words retelling of WHY the platform refused, not
    // only the formal violation paths. Deterministic template over the
    // machine list (no model): the shape of the failure is classified from
    // the violation texts themselves, which are platform-owned literals.
    let retelling = form_escalation_retelling(role_slug, attempts, violations);
    let mut m = hold(
        process,
        task,
        HoldKind::Question,
        event_kind::QUESTION_RAISED,
        actor,
        now,
        json!({
            (json_field::QUESTION_ID): question_id.to_string(),
            "blocking": true,
            (json_field::GATE): "response-form-loop",
            (json_field::ROLE): role_slug,
            (json_field::ATTEMPT): attempts,
        }),
    )?;
    m.events.push(EventDraft {
        kind: event_kind::EXECUTION_FORM_ESCALATED,
        actor: actor.to_string(),
        payload: json!({
            (json_field::ROLE): role_slug,
            (json_field::ATTEMPT): attempts,
            (json_field::VIOLATIONS): violations,
            (json_field::QUESTION_ID): question_id.to_string(),
        }),
    });
    m.questions.push(QuestionDraft {
        id: question_id,
        text: format!(
            "{retelling}\nRole `{role_slug}` failed its reply-shape contract gate on ALL {attempts} attempt(s) of the response-form correction loop — the task is parked, nothing was published. Full violation list of the last attempt:{bullet_list}\n\nFix the FORM source (the stored contract, the role prompt, or `config/workflow/response-form-loop.yaml`) and answer this question, then re-run `devai task run`: the remembered stage replays from the answer. This is protocol noise, not a content judgement — do NOT count it as the role failing its task.",
        ),
        context: Some(format!("gate=response-form-loop role={role_slug} attempts={attempts}")),
        options: vec![
            "fix contract/prompt/config and re-run this role".into(),
            "answer with correction guidance for the next attempt".into(),
        ],
        blocking: true,
    });
    Ok(m)
}

/// What one agent-failure parking carries into the human question
/// (task 01a1b60c, REQ-AF-05 AC5): agent, class, counts, time span, tail and
/// the class action. Plain data — the core owns the wording.
pub struct AgentFailureParking<'a> {
    pub agent: &'a str,
    pub class: &'a str,
    pub series_count: i64,
    pub threshold: i64,
    pub first_at: Timestamp,
    pub last_at: Timestamp,
    pub tail: &'a str,
    pub action: &'a str,
    /// The latest execution the platform observed failing — cited in the
    /// question context so the operator can open its full row.
    pub execution_id: Option<Id>,
}

/// The `gate` token of the parking question raised by the agent-failure
/// threshold (task 01a1b60c) — ONE literal for the producer (the question
/// payload) and the reader (the status surface tells this park apart from
/// every other question hold, REQ-PK-06 AC3).
pub const AGENT_FAILURE_GATE: &str = "agent-failure";

/// N consecutive agent failures park the task (task 01a1b60c, REQ-AF-05):
/// WAITING_FOR_INPUT on a blocking question in the accepted human form
/// («что случилось / почему важно / что сделать»). The stage is remembered
/// by `transition` and restored on answer; the SERIES is NOT reset by an
/// answer (REQ-AF-05 AC6) — only a successful execution resets it. No gate
/// verdict is produced, no terminal status is given, and no automatic switch
/// is promised (REQ-AF-09).
pub fn park_agent_failure(
    process: &Process,
    task: &Task,
    question_id: Id,
    p: AgentFailureParking<'_>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &ACTIVE_STATES,
        "park-agent-failure",
        CoreError::hint("only an active stage can be parked by an agent failure"),
    )?;
    let word = crate::agent_failure::word(p.class);
    let tail = if p.tail.trim().is_empty() {
        "(хвост вывода пуст — драйвер ничего не сказал; сохранённый код возврата и журнал драйвера остаются в событии agent.failed)".to_string()
    } else {
        p.tail.to_string()
    };
    let mut m = hold(
        process,
        task,
        HoldKind::Question,
        event_kind::QUESTION_RAISED,
        actor,
        now,
        json!({
            (json_field::QUESTION_ID): question_id.to_string(),
            "blocking": true,
            (json_field::GATE): AGENT_FAILURE_GATE,
            (json_field::AGENT): p.agent,
            (json_field::CLASS): p.class,
            (json_field::SERIES_COUNT): p.series_count,
            (json_field::THRESHOLD): p.threshold,
            "execution_id": p.execution_id.map(|e| e.to_string()),
        }),
    )?;
    m.questions.push(QuestionDraft {
        id: question_id,
        text: format!(
            "Что случилось: агент `{agent}` отказал {count} раз подряд на этой задаче (порог {threshold}); последний класс — {word} (`{class}`). Первый отказ {first}, последний {last}.\n\
             Почему важно: задача не продвигается, а платформа ничего не чинит сама — не переключает модель, провайдера или ключ и не меняет гейты. Пока причина не устранена, следующий прогон упрётся в тот же отказ.\n\
             Что сделать: {action}; затем ответьте на этот вопрос — стадия вернётся, и прогон можно повторить (`devai task run`).\n\
             Последний сохранённый вывод: {tail}",
            agent = p.agent,
            count = p.series_count,
            threshold = p.threshold,
            word = word,
            class = p.class,
            first = p.first_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            last = p.last_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            action = p.action,
            tail = tail,
        ),
        context: Some(format!(
            "gate=agent-failure agent={} class={} count={} threshold={} execution={}",
            p.agent,
            p.class,
            p.series_count,
            p.threshold,
            p.execution_id
                .map(|e| e.to_string())
                .unwrap_or_else(|| "-".into()),
        )),
        options: vec![
            "устранить причину и повторить прогон".into(),
            "ответить с указанием, что делать дальше".into(),
        ],
        blocking: true,
    });
    Ok(m)
}

/// The human retelling of a form exhaustion (ratified OQ-HP-5): simple
/// words, what happened and what changes, BEFORE the formal violation list.
/// Deterministic by construction — categories are classified from the
/// platform's OWN violation literals (adapters/humanize texts), never from
/// a model and never from free-form role output. The bullet list stays
/// below: the paragraph adds the readable half, it hides no machine fact.
fn form_escalation_retelling(role_slug: &str, attempts: u32, violations: &[String]) -> String {
    let mut missing: Vec<&str> = Vec::new();
    let mut paragraph = false;
    let mut mistyped = false;
    let mut not_json = false;
    for v in violations {
        if let Some(path) = v
            .strip_prefix("$.")
            .and_then(|s| s.strip_suffix(": missing required key"))
        {
            missing.push(path);
        } else if v.starts_with("$.")
            && (v.contains("paragraph is")
                || v.contains("explanation slot")
                || v.contains("repeat the formal body")
                || v.contains("formal-protocol marker"))
        {
            paragraph = true;
        } else if v.contains("expected object, got")
            || v.contains("expected string, got")
            || v.contains("expected array, got")
            || v.contains("expected integer, got")
            || v.contains("expected number, got")
            || v.contains("not in enum")
            || v.contains(", minimum")
        {
            // A declared field carries the wrong shape (type/enum/cardinality).
            mistyped = true;
        } else {
            // The whole-reply literals of the gate: not JSON at all, or
            // JSON but not one object (OQ-FG-02).
            not_json = true;
        }
    }
    let mut causes: Vec<String> = Vec::new();
    if !missing.is_empty() {
        causes.push(format!(
            "в ответе не было обязательных полей ({})",
            missing.join(", ")
        ));
    }
    if paragraph {
        causes.push(
            "человеческий абзац не прошёл проверку читаемости (пустая болтовня или пересказ формализма)"
                .into(),
        );
    }
    if mistyped {
        causes.push("часть полей была заполнена не того типа или вне разрешённых значений".into());
    }
    if not_json {
        causes.push("ответ вообще не читался как один JSON-объект".into());
    }
    if causes.is_empty() {
        causes.push("форма ответа не совпала с хранящимся контрактом".into());
    }
    format!(
        "Простыми словами: роль «{role_slug}» {attempts} раз подряд не смогла отдать ответ нужной формы — платформа не сохранила ни одного артефакта и ждёт твоего решения. Отклонена ФОРМА ответа, а не содержание: {}. Полный список формальных причин — ниже. Что изменится после твоего ответа: та же стадия будет сыграна заново с учётом ответа; чинить нужно источник формы (хранящийся контракт, промпт роли или config/workflow) — не работу роли по существу.",
        causes.join("; ")
    )
}

// ---------------------------------------------------------------------------
// holds: pause / block / cancel / fail
// ---------------------------------------------------------------------------

pub fn pause(
    process: &Process,
    task: &Task,
    reason: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &ACTIVE_STATES,
        "pause",
        CoreError::hint("cannot pause a terminal or already-held task"),
    )?;
    hold(
        process,
        task,
        HoldKind::Pause,
        event_kind::TASK_PAUSED,
        actor,
        now,
        json!({ "reason": reason }),
    )
}

pub fn block(
    process: &Process,
    task: &Task,
    reason: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &ACTIVE_STATES,
        "block",
        CoreError::hint("cannot block a terminal or already-held task"),
    )?;
    hold(
        process,
        task,
        HoldKind::Block,
        event_kind::TASK_BLOCKED,
        actor,
        now,
        json!({ "reason": reason }),
    )
}

pub fn cancel(
    process: &Process,
    task: &Task,
    reason: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    // Отменить можно и стоящее дело: PAUSED/BLOCKED/FAILED/WAITING_FOR_INPUT —
    // это удержание, а не приговор. Раньше человек не мог закрыть задачу,
    // которую платформа сама остановила, и должен был сначала «вернуть в
    // работу» — а возврат запускал новый прогон. Терминальные (CANCELLED,
    // ACCEPTED, REJECTED) по-прежнему не отменяются.
    if !ACTIVE_STATES.contains(&task.state) && !task.state.is_hold() {
        return Err(CoreError::Guard("cannot cancel a terminal task".into()));
    }
    // Отмена запоминает стадию, на которой случилась, хотя CANCELLED и не
    // входит в `is_hold()`: иначе «вернуть в работу» не знало бы, куда.
    let mut m = hold(
        process,
        task,
        HoldKind::Cancel,
        event_kind::TASK_CANCELLED,
        actor,
        now,
        json!({ "reason": reason }),
    )?;
    // Из удержания возвращаемся на САМУ стадию, а не в удержание: иначе
    // «вернуть в работу» вернуло бы в PAUSED/BLOCKED, и дело застряло бы.
    m.task.return_state = Some(task.return_state.unwrap_or(task.state));
    Ok(m)
}

/// Releases a hold state (PAUSED / BLOCKED / FAILED → remembered stage).
/// REQ-03: an open `blocks` dependency forbids the release; the refusal
/// carries the blocking task ids as data. The human-escape of RATIFIED
/// DECISION OQ2 is the only exception — an explicit `dependency_override`
/// decision covering every open blocker, read from stored decisions.
/// RATIFIED DECISION OQ2 also FORBIDS auto-unpause: nothing in this
/// function (or anywhere else in the platform) releases a hold state when
/// the last blocker closes — resume stays a human act until a human issues
/// it, the platform never decides on the operator's behalf.
pub fn resume(
    process: &Process,
    task: &Task,
    deps: &[TaskDependency],
    decisions: &[Decision],
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &[
            TaskState::Paused,
            TaskState::Blocked,
            TaskState::Failed,
            // Отмена не приговор: человек вправе вернуть дело в работу.
            TaskState::Cancelled,
            // «Ждём ответа» БЕЗ вопроса — это не ожидание, а тупик: выйти из
            // него человек обязан уметь (декларация даёт WAITING_FOR_INPUT →
            // RETURN_STATE на human_resumed). Когда вопрос открыт, выйти нельзя
            // — это проверяет дверь API, а не ядро.
            TaskState::WaitingForInput,
        ],
        "resume",
        CoreError::hint(
            "nothing to resume: task is not PAUSED/BLOCKED/FAILED/CANCELLED/WAITING_FOR_INPUT",
        ),
    )?;
    let blockers = effective_blockers(task, deps, decisions);
    if !blockers.is_empty() {
        return Err(CoreError::OpenBlockers { blockers });
    }
    let mut m = transition(
        process,
        task,
        process_condition::HUMAN_RESUMED,
        event_kind::TASK_RESUMED,
        actor,
        now,
        json!({}),
    )?;
    m.task.return_state = None;
    Ok(m)
}

/// Порядок стадий пути: по нему считается, что «после» цели перепройти —
/// и потому перестаёт быть свежим. Один ряд и для стадий, и для видов
/// артефактов, чтобы STALE ставился по СМЫСЛУ стадии.
fn stage_rank(state: TaskState) -> Option<u8> {
    match state {
        TaskState::Draft => Some(0),
        TaskState::Statement => Some(1),
        TaskState::Analysis => Some(2),
        TaskState::Review => Some(3),
        TaskState::Approval => Some(4),
        TaskState::Implementation | TaskState::Rework => Some(5),
        TaskState::Qa => Some(6),
        _ => None,
    }
}

fn artifact_rank(kind: ArtifactKind) -> Option<u8> {
    match kind {
        ArtifactKind::StatementReview => Some(1),
        ArtifactKind::RequirementsSpec => Some(2),
        ArtifactKind::ReviewReport => Some(3),
        ArtifactKind::ImplementationReport => Some(5),
        ArtifactKind::QualityReport => Some(6),
        _ => None,
    }
}

/// Адрес перехода для каждой цели откатa: имя условия — ДАННЫЕ объявления,
/// код не вычисляет адрес сам.
fn rewind_condition(target: TaskState) -> Option<&'static str> {
    match target {
        TaskState::Statement => Some(process_condition::REWIND_TO_STATEMENT),
        TaskState::Analysis => Some(process_condition::REWIND_TO_ANALYSIS),
        TaskState::Review => Some(process_condition::REWIND_TO_REVIEW),
        TaskState::Approval => Some(process_condition::REWIND_TO_APPROVAL),
        TaskState::Implementation => Some(process_condition::REWIND_TO_IMPLEMENTATION),
        TaskState::Qa => Some(process_condition::REWIND_TO_QA),
        _ => None,
    }
}

/// Человек велел пройти путь заново с названной стадии. Стадия — адрес
/// объявления; результаты этой стадии и всех следующих помечаются STALE
/// (ничего не удаляется: история остаётся читаемой). Причина обязательна —
/// иначе в журнале непонятно, зачем шли дважды.
pub fn rewind(
    process: &Process,
    task: &Task,
    target: TaskState,
    reason: &str,
    artifacts: &[Artifact],
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    if task.state == TaskState::Accepted {
        return Err(CoreError::guard(
            "a finished task is history: start a new one instead of replaying it",
        ));
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(CoreError::guard(
            "rewind needs a reason: the journal must say why the path is walked twice",
        ));
    }
    if task.state == target {
        return Err(CoreError::guard(format!(
            "task is already at {}",
            target.as_str()
        )));
    }
    let condition = rewind_condition(target).ok_or_else(|| {
        CoreError::guard(format!(
            "{} cannot be replayed: it is not a stage of the path",
            target.as_str()
        ))
    })?;
    let from = task.state;
    let mut m = transition(
        process,
        task,
        condition,
        event_kind::TASK_REWOUND,
        actor,
        now,
        json!({
            (json_field::FROM): from.as_str(),
            (json_field::TO): target.as_str(),
            (json_field::REASON): reason,
        }),
    )?;
    m.task.return_state = None;

    let target_rank = stage_rank(target).unwrap_or(0);
    let staled: Vec<Id> = artifacts
        .iter()
        .filter(|a| a.status != ArtifactStatus::Superseded)
        .filter(|a| a.status != ArtifactStatus::Stale)
        .filter(|a| artifact_rank(a.kind).is_some_and(|r| r >= target_rank))
        .map(|a| a.id)
        .collect();
    if !staled.is_empty() {
        m.artifact_status
            .extend(staled.iter().map(|id| (*id, ArtifactStatus::Stale)));
        m.events.push(EventDraft {
            kind: event_kind::ARTIFACTS_STALED,
            actor: actor.to_string(),
            payload: json!({
                (json_field::STALED): staled.iter().map(|i| i.to_string()).collect::<Vec<_>>(),
                (json_field::CAUSE): stale_cause::REWIND,
            }),
        });
    }
    Ok(m)
}

/// Правка изначальной постановки человеком. Если путь ещё не начат — просто
/// новые поля; если начат — постановка переписана и путь идёт заново со
/// стадии STATEMENT (результаты ниже помечаются STALE тем же механизмом).
pub fn restate(
    process: &Process,
    task: &Task,
    title: Option<&str>,
    description: Option<&str>,
    reason: &str,
    artifacts: &[Artifact],
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    if task.state == TaskState::Accepted {
        return Err(CoreError::guard(
            "a finished task is history: restate a new one instead",
        ));
    }
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(CoreError::guard(
            "restate needs a reason: the journal must say why the statement changed",
        ));
    }
    let new_title = title.map(str::trim).filter(|t| !t.is_empty());
    if new_title.is_none() && description.is_none() {
        return Err(CoreError::guard(
            "nothing to restate: give a new title or a new description",
        ));
    }

    let replay = !matches!(task.state, TaskState::Draft | TaskState::Statement);
    let mut m = if replay {
        rewind(
            process,
            task,
            TaskState::Statement,
            reason,
            artifacts,
            actor,
            now,
        )?
    } else {
        note(
            task,
            event_kind::TASK_RESTATED,
            actor,
            now,
            json!({ (json_field::REASON): reason }),
        )
    };

    if let Some(t) = new_title {
        m.task.title = t.to_string();
    }
    if let Some(d) = description {
        m.task.business_description = d.to_string();
    }
    m.events.push(EventDraft {
        kind: event_kind::TASK_RESTATED,
        actor: actor.to_string(),
        payload: json!({
            (json_field::REASON): reason,
            "title": title.map(str::trim),
            "description": description,
            "replayed": replay,
        }),
    });
    Ok(m)
}

pub fn fail(
    process: &Process,
    task: &Task,
    reason: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    require_state(
        task,
        &ACTIVE_STATES,
        "fail",
        CoreError::hint("only an active stage can fail"),
    )?;
    hold(
        process,
        task,
        HoldKind::Fail,
        event_kind::TASK_FAILED,
        actor,
        now,
        json!({ "reason": reason }),
    )
}

/// Park a task on a PLATFORM-side stop: a failed launch walks the declared
/// `launch_failed` edge of its state (the declaration says where a failed
/// launch sends each role state); a brake that is not an outcome parks in the
/// declared `brakes.park_state`. Both addresses are data.
pub fn park_on_launch_failure(
    process: &Process,
    task: &Task,
    reason: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    let declared = process
        .target(task.state.as_str(), process_condition::LAUNCH_FAILED)
        .ok();
    match declared {
        Some(Target::State(_)) => transition(
            process,
            task,
            process_condition::LAUNCH_FAILED,
            event_kind::TASK_BLOCKED,
            actor,
            now,
            json!({ "reason": reason }),
        ),
        _ => {
            let to = process.park_state()?;
            park_at(
                process,
                task,
                to,
                event_kind::TASK_BLOCKED,
                actor,
                now,
                json!({ "reason": reason }),
            )
        }
    }
}

/// Park in the declared brake address regardless of the current state — the
/// shape a tripped brake uses (rounds without a shift, consecutive failures).
pub fn park(
    process: &Process,
    task: &Task,
    reason: Option<&str>,
    actor: &str,
    now: Timestamp,
) -> CoreResult<Mutation> {
    let to = process.park_state()?;
    park_at(
        process,
        task,
        to,
        event_kind::TASK_BLOCKED,
        actor,
        now,
        json!({ "reason": reason }),
    )
}

/// One explicit address for a platform park (already resolved by the caller,
/// so a brake that names its own park state and a declared outcome edge share
/// the same body).
fn park_at(
    _process: &Process,
    task: &Task,
    to: TaskState,
    kind: &'static str,
    actor: &str,
    now: Timestamp,
    mut payload: serde_json::Value,
) -> CoreResult<Mutation> {
    if !ACTIVE_STATES.contains(&task.state) {
        return Err(CoreError::InvalidTransition {
            op: "park",
            from: task.state.as_str().to_string(),
            hint: CoreError::hint("only an active stage can be parked"),
        });
    }
    let from = task.state;
    let mut next = task.clone();
    next.state = to;
    next.updated_at = now;
    next.lock_version += 1;
    next.return_state = Some(from);
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("from".into(), json!(from.as_str()));
        obj.insert("to".into(), json!(to.as_str()));
    }
    Ok(Mutation {
        task: next,
        events: vec![EventDraft {
            kind,
            actor: actor.to_string(),
            payload,
        }],
        artifact_status: Vec::new(),
        questions: Vec::new(),
    })
}

// ---------------------------------------------------------------------------
// role execution guards
// ---------------------------------------------------------------------------

/// Whether `slug` may be executed while the task stands in `task.state` — the
/// DECLARATION's answer, never a code-side role/stage table (REQ-AR-09 AC1:
/// «правка процесса — правка объявления, не кода»; QA rework R1 of task
/// 01a1b7dc). The engine keeps NO role→stage map: `config/workflow/process.yaml`
/// is the only place a role is bound to a state, so a home that declares
/// another executor for a state really changes who may run there, and a
/// refusal can only mean «the declaration does not name this role here».
/// A state declared `human`/`none` admits no role at all.
pub fn check_execution_allowed(process: &Process, slug: &str, task: &Task) -> CoreResult<()> {
    let state = task.state.as_str();
    match process.role_for(state) {
        Some(declared) if declared == slug => Ok(()),
        Some(declared) => Err(CoreError::InvalidTransition {
            op: "run-role-execution",
            from: state.to_string(),
            hint: Some(format!(
                "state {state} is declared as executed by role `{declared}` \
                 (config/workflow/process.yaml), not by `{slug}` — the declaration is the only \
                 role/stage authority; edit the declaration to change it"
            )),
        }),
        None => {
            let executor = process.executor_for(state).unwrap_or("undeclared");
            Err(CoreError::InvalidTransition {
                op: "run-role-execution",
                from: state.to_string(),
                hint: Some(format!(
                    "state {state} is declared with executor `{executor}` \
                     (config/workflow/process.yaml) — no role runs there"
                )),
            })
        }
    }
}

/// The artifact a stage publishes — STAGE SEMANTICS, not role authority
/// (REQ-AR-17): the platform knows what analyst/reviewer/implementer/auditor
/// work produces; WHO does it is the declaration's answer (`Process::role_for`).
/// `Process::validate` cross-checks that every declared role state is a stage
/// this table can drive, so a declaration the run loop cannot walk is refused
/// at init instead of dying halfway through a run.
///
/// The SECOND place of a new role stage, named plainly (rework R2): adding
/// one means a row with `executor: role` in `config/workflow/process.yaml`
/// AND a branch here (+ the `TaskState` variant) — the declaration says who
/// runs the stage, this table says what the stage yields. They cannot diverge
/// silently: `Process::validate_role_stage` refuses a declared role state
/// this table cannot drive, and `config/workflow/process.yaml` documents the
/// pair at its `states:` section.
pub fn stage_artifact_kind(state: TaskState) -> Option<ArtifactKind> {
    match state {
        TaskState::Statement => Some(ArtifactKind::StatementReview),
        TaskState::Analysis => Some(ArtifactKind::RequirementsSpec),
        TaskState::Review => Some(ArtifactKind::ReviewReport),
        TaskState::Implementation | TaskState::Rework => Some(ArtifactKind::ImplementationReport),
        TaskState::Qa => Some(ArtifactKind::QualityReport),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// staleness propagation over the artifact dependency graph
// ---------------------------------------------------------------------------

/// Transitive dependents of `roots` that must be marked STALE. Formal
/// artifacts (and work checkpoints) downstream of a superseded result become
/// stale; caches are recoverable and stay as-is. Nothing is deleted.
pub fn stale_closure(artifacts: &[Artifact], roots: &[Id]) -> Vec<Id> {
    let mut out = Vec::new();
    let mut frontier: Vec<Id> = roots.to_vec();
    let mut seen: Vec<Id> = roots.to_vec();
    while let Some(id) = frontier.pop() {
        for a in artifacts {
            if a.status != ArtifactStatus::Current {
                continue;
            }
            if a.kind == ArtifactKind::RequirementsSpec || a.category == DataCategory::Cache {
                continue;
            }
            if seen.contains(&a.id) {
                continue;
            }
            if a.depends_on.contains(&id) {
                seen.push(a.id);
                out.push(a.id);
                frontier.push(a.id);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// status projection
// ---------------------------------------------------------------------------

/// The forward pipeline spine in domain order (the declared `TaskState`
/// order, types.rs): the stages a task moves through toward acceptance.
/// Owned by the engine so display layers draw position from domain data and
/// never from a CLI-local copy of the sequence (REQ-PROG-03; a step toward
/// action-discovery in the roadmap API seam). Orthogonal states are not on
/// the spine: REWORK is the QA return loop, the hold family waits on a
/// release, CANCELLED ends the cycle off-spine.
pub fn pipeline_order() -> &'static [TaskState] {
    &[
        TaskState::Draft,
        TaskState::Analysis,
        TaskState::Review,
        TaskState::Approval,
        TaskState::Implementation,
        TaskState::Qa,
        TaskState::Accepted,
    ]
}

/// The spine state the task is positioned at for display:
/// - an on-spine state is its own position (ACCEPTED = the final node);
/// - REWORK sits in the QA return loop: it re-enters QA via an
///   implementation report (`implementation_reported` accepts Rework → Qa);
/// - a hold state (WAITING_FOR_INPUT / PAUSED / BLOCKED / FAILED) is
///   positioned at the stage its `return_state` releases back to;
/// - CANCELLED ends the cycle off-spine: no position.
pub fn pipeline_position(task: &Task) -> Option<TaskState> {
    let order = pipeline_order();
    if order.contains(&task.state) {
        return Some(task.state);
    }
    match task.state {
        TaskState::Rework => Some(TaskState::Qa),
        s if s.is_hold() => task.return_state,
        _ => None,
    }
}

/// True when the task is off the spine but the workflow re-enters it
/// (REWORK loop or a hold state): the renderer marks the re-entry stage,
/// not the current state, and must say so (REQ-PROG-02).
pub fn pipeline_off_spine(task: &Task) -> bool {
    !pipeline_order().contains(&task.state) && !task.state.is_terminal()
}

/// Which operations the platform currently permits for the task — the
/// answer to `GET /tasks/{id}/status`: the next allowed domain operations.
///
/// The `run-role-execution(…)` entries name the role the DECLARATION binds to
/// the state (`Process::role_for`), so the listing cannot advertise an executor
/// the process does not have (REQ-AR-09 AC1, rework R1 of task 01a1b7dc). A
/// role state with no declared role gets no run entry: nothing may run there.
pub fn allowed_ops(process: &Process, task: &Task) -> Vec<String> {
    let run = |state: TaskState| -> Option<String> {
        process
            .role_for(state.as_str())
            .map(|role| format!("run-role-execution({role})"))
    };
    let mut v: Vec<String> = match task.state {
        TaskState::Draft => vec!["start".into()],
        TaskState::Statement => {
            let mut v = vec!["publish-statement-review".to_string()];
            v.extend(run(TaskState::Statement));
            v.push("raise-question".into());
            v
        }
        TaskState::Analysis => {
            let mut v = vec!["publish-requirements".to_string()];
            v.extend(run(TaskState::Analysis));
            v.push("raise-question".into());
            v
        }
        TaskState::Review => {
            let mut v = vec!["record-review".to_string()];
            v.extend(run(TaskState::Review));
            v.push("revise".into());
            v.push("raise-question".into());
            v
        }
        TaskState::Approval => vec!["approve".into(), "reject".into(), "revise".into()],
        TaskState::Implementation => {
            let mut v = vec!["publish-implementation-report".to_string()];
            v.extend(run(TaskState::Implementation));
            v.push("revise".into());
            v.push("raise-question".into());
            v
        }
        TaskState::Qa => {
            let mut v = vec!["accept".to_string(), "return".to_string()];
            v.extend(run(TaskState::Qa));
            v.push("revise".into());
            v
        }
        // REQ-RG-05: the empty-rework gate's loud primitive is the blocking
        // question, so the REWORK row of this table names it (the gate itself
        // raises it at publication; the listing is the operator's surface).
        TaskState::Rework => {
            let mut v = vec!["publish-implementation-report".to_string()];
            v.extend(run(TaskState::Rework));
            v.push("revise".into());
            v.push("raise-question".into());
            // Возврат — не билет в один конец: человек может взять его назад,
            // пока ничего нового не сделано (см. workflow::undo_return).
            v.push("unreturn".into());
            v
        }
        TaskState::WaitingForInput => vec!["answer".into()],
        TaskState::Paused | TaskState::Failed => vec!["resume".into()],
        TaskState::Blocked => vec!["resume".into()],
        // The merge gate (REQ-WT-07) is deliberately NOT a workflow
        // operation: merging the task's `rework/<task-id>` branch into the
        // baseline is a repository act performed by the human `devai task
        // merge` command — available via the CLI at any time, recorded as a
        // decision + event, and moving no task state. An ACCEPTED task
        // awaits nothing from it, and no state "passes" by merging.
        TaskState::Accepted => vec![],
        TaskState::Cancelled => vec![],
    };
    if !task.state.is_terminal() && !task.state.is_hold() {
        v.push("pause".into());
        v.push("block".into());
        v.push("cancel".into());
    }
    v
}
