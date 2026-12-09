//! TOKEN CONTROL of a run (task 01a1b851): the driver's usage report, the
//! cost of a run, and the budget check that happens BEFORE any model call.
//!
//! Three things live here, all of them platform-side and provider-agnostic:
//!
//! * [`parse_usage_report`] — the ONE reader of the driver's own usage file.
//!   The report format is the DRIVER's business (its name arrives as data),
//!   the store's `execution_usage` shape is the platform's: this module is the
//!   boundary where the first becomes the second.
//! * [`usage_record`] — one execution's spend record: the tokens, the identity
//!   stamp and the cost. The cost is computed from the CONFIG price table
//!   (ratified OQ-3); a model with no declared price falls back to the number
//!   the report itself carried, and with neither the cost stays UNKNOWN — a
//!   zero is never substituted for an unknown price.
//! * [`check_budget`] — «стоп до траты» (REQ-USG-05): the remaining budget of
//!   each level against the EXPECTED cost of this run (the historical average
//!   of the task+role, else of the role, else the run budget as the
//!   conservative upper bound — ratified OQ-8). The caller refuses the launch
//!   when this answers `Some`, so no execution row, no prompt and no money
//!   ever exist for a run the budget cannot pay.

use chrono::Utc;
use devai_core::types::{Id, RoleExecution, Timestamp};
use devai_store::config::UsagePolicy;
use devai_store::{Store, StoreResult, UsageGroup, UsageQuery, UsageRecord};

/// What one driver usage report says, in the platform's own words. Absent
/// numbers stay `None` (unknown), never 0.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageReport {
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub total_tokens: Option<i64>,
    pub cost_usd: Option<f64>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub api_calls: Option<i64>,
}

/// Why a usage report could not be read. Both cases are FACTS about the run,
/// recorded as the honest «расход неизвестен» row — never as a silent zero.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageReportError(pub String);

impl std::fmt::Display for UsageReportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Read the driver's usage report. The hermes report carries the token
/// counters at the top level (`input_tokens` / `output_tokens` /
/// `total_tokens`), the provider's own cost estimate and the model/provider
/// identity. A field that is missing is unknown — an absent report is the
/// CALLER's decision (it records `None`), not an error of this function.
pub fn parse_usage_report(text: &str) -> Result<UsageReport, UsageReportError> {
    let v: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| UsageReportError(format!("usage report is not JSON: {e}")))?;
    if !v.is_object() {
        return Err(UsageReportError(
            "usage report is not a JSON object".to_string(),
        ));
    }
    let num = |key: &str| v.get(key).and_then(|x| x.as_i64());
    let prompt = num("input_tokens");
    let completion = num("output_tokens");
    let total = num("total_tokens").or_else(|| match (prompt, completion) {
        // A report that carries both halves but no sum is not a lie: the sum
        // is arithmetic on two stored numbers, not a guess.
        (Some(p), Some(c)) => Some(p + c),
        _ => None,
    });
    Ok(UsageReport {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: total,
        cost_usd: v.get("estimated_cost_usd").and_then(|x| x.as_f64()),
        model: v.get("model").and_then(|x| x.as_str()).map(str::to_string),
        provider: v
            .get("provider")
            .and_then(|x| x.as_str())
            .map(str::to_string),
        api_calls: num("api_calls"),
    })
}

/// Read the driver's usage report of ONE execution at `path`.
///
/// Three answers, three facts: `Ok(Some(_))` — a report is there and parses;
/// `Ok(None)` — there is no report at all (the driver wrote none, the caller's
/// decision is an UNKNOWN record); `Err(_)` — the file EXISTS but cannot be
/// read or parsed, which is a DIFFERENT fact and keeps its own reason, so a
/// corrupt report is never silently reported as «отчёта не было».
pub fn read_usage_report(path: &std::path::Path) -> Result<Option<UsageReport>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "the usage report at {} cannot be read: {e} — spend unknown, not zero",
                path.display()
            ));
        }
    };
    parse_usage_report(&text).map(Some).map_err(|e| {
        format!(
            "the usage report at {} does not parse: {e} — spend unknown, not zero",
            path.display()
        )
    })
}

/// The cost of a run (ratified OQ-3 answer): the CONFIG price table first —
/// dollars per million tokens, split into prompt and completion. With no
/// declared price the driver's own estimate is the measured fact; with
/// neither, the cost is UNKNOWN (`None`) — never 0.0 as a placeholder.
pub fn cost_of(report: &UsageReport, model: Option<&str>, policy: &UsagePolicy) -> Option<f64> {
    if let Some(price) = model.and_then(|m| policy.price_of(m)) {
        let prompt = report.prompt_tokens.unwrap_or(0) as f64;
        let completion = report.completion_tokens.unwrap_or(0) as f64;
        return Some(
            (prompt * price.input_per_million + completion * price.output_per_million)
                / TOKENS_PER_PRICE_UNIT,
        );
    }
    report.cost_usd.filter(|c| c.is_finite() && *c >= 0.0)
}

/// The denominator the config price table is declared in: USD per ONE MILLION
/// tokens (`config/workflow/usage.yaml`). Named here because the same divisor
/// decides every computed cost — a changed unit must change one number.
const TOKENS_PER_PRICE_UNIT: f64 = 1_000_000.0;

/// The spend record of one execution — measured when a report was read, the
/// honest unknown record when it was not.
#[allow(clippy::too_many_arguments)]
pub fn usage_record(
    execution: &RoleExecution,
    provider: Option<String>,
    model: Option<String>,
    duration_ms: Option<i64>,
    report: Option<&UsageReport>,
    policy: &UsagePolicy,
) -> UsageRecord {
    match report {
        None => UsageRecord::unknown(
            execution.id,
            execution.task_id,
            &execution.role_slug,
            execution.run_id.map(|r| r.to_string()),
            provider,
            model,
            duration_ms,
            "the run produced no usage report — spend unknown, not zero",
        ),
        Some(r) => {
            let model = model.or_else(|| r.model.clone());
            let provider = provider.or_else(|| r.provider.clone());
            // A report that PARSES but carries no token numbers is not a
            // measured run: «отчёт есть, цифр нет» must read as the honest
            // unknown, otherwise the row would be summed as zero tokens while
            // the unknown counter — which counts `measured = 0` — would never
            // mention it (rl/edge-cases, REQ-USG-02 AC1/AC3).
            if r.prompt_tokens.is_none()
                && r.completion_tokens.is_none()
                && r.total_tokens.is_none()
            {
                return UsageRecord::unknown(
                    execution.id,
                    execution.task_id,
                    &execution.role_slug,
                    execution.run_id.map(|r| r.to_string()),
                    provider,
                    model,
                    duration_ms,
                    "the usage report carried no token numbers — spend unknown, not zero",
                );
            }
            UsageRecord {
                execution_id: execution.id,
                task_id: execution.task_id,
                role_slug: execution.role_slug.clone(),
                run_id: execution.run_id.map(|r| r.to_string()),
                provider,
                model: model.clone(),
                prompt_tokens: r.prompt_tokens,
                completion_tokens: r.completion_tokens,
                total_tokens: r.total_tokens,
                duration_ms,
                cost_usd: cost_of(r, model.as_deref(), policy),
                measured: true,
                unknown_reason: None,
            }
        }
    }
}

/// The budget LEVEL a refusal names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetLevel {
    Run,
    Task,
    Day,
}

impl BudgetLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Task => "task",
            Self::Day => "day",
        }
    }

    /// The human name of the level, used in the ONE refusal sentence.
    pub fn word(self) -> &'static str {
        match self {
            Self::Run => "прогона",
            Self::Task => "задачи",
            Self::Day => "суточный",
        }
    }
}

/// The runtime's level IS the core's level: the stop value carries it into the
/// question, the event and the decision, so both spellings never diverge.
impl From<BudgetLevel> for devai_core::workflow::UsageLevel {
    fn from(level: BudgetLevel) -> Self {
        match level {
            BudgetLevel::Run => Self::Run,
            BudgetLevel::Task => Self::Task,
            BudgetLevel::Day => Self::Day,
        }
    }
}

/// Where the EXPECTED cost of this run came from — printed in the refusal so
/// the operator knows whether the platform reasoned from history or from the
/// declared upper bound (REQ-USG-05 AC2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpectationBasis {
    TaskRole,
    Role,
    RunBudget,
    /// The day screen's expectation: today's own average run. Used by
    /// [`day_gate`], the screen's reading of the very same day rule.
    DayAverage,
}

impl ExpectationBasis {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TaskRole => "task_role",
            Self::Role => "role",
            Self::RunBudget => "run_budget",
            Self::DayAverage => "day_average",
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::TaskRole => "историческое среднее по паре задача+роль",
            Self::Role => "историческое среднее по роли (по паре история не набралась)",
            Self::RunBudget => "бюджет прогона как оценка сверху (истории нет)",
            Self::DayAverage => "средний прогон за сутки",
        }
    }
}

/// A refusal to start a run: the numbers, the level and the ONE sentence the
/// operator reads on every surface (ack, event payload, report). The refusing
/// ROLE travels with it — the park question and the event both name it, and no
/// caller has to carry the same fact beside the refusal.
#[derive(Clone, Debug, PartialEq)]
pub struct BudgetRefusal {
    pub level: BudgetLevel,
    /// The role whose run was refused.
    pub role: String,
    /// What this level already spent (0 for the run level — nothing ran yet).
    pub spent: i64,
    pub limit: u64,
    /// The expected cost of the run that was refused.
    pub expected: i64,
    pub basis: ExpectationBasis,
    pub line: String,
}

impl BudgetRefusal {
    /// The refusal sentence. It names the exhausted level, the numbers and
    /// the expectation — REQ-USG-05 AC4 («отказ называет цифры»).
    pub fn sentence(
        level: BudgetLevel,
        spent: i64,
        limit: u64,
        expected: i64,
        basis: ExpectationBasis,
    ) -> String {
        match level {
            BudgetLevel::Run => format!(
                "бюджет прогона исчерпан: прогон стоит ~{expected} токенов при лимите {limit} \
                 ({}) — нужен новый бюджет; прогон не начат, модель не вызывалась",
                basis.words()
            ),
            BudgetLevel::Task => format!(
                "бюджет задачи исчерпан: на задаче израсходовано {spent} из {limit}, прогон \
                 стоит ~{expected} ({}) — нужен новый бюджет; прогон не начат, модель не \
                 вызывалась",
                basis.words()
            ),
            BudgetLevel::Day => format!(
                "суточный бюджет исчерпан: за сутки израсходовано {spent} из {limit}, прогон \
                 стоит ~{expected} ({}) — новые прогоны не запускаются до новых суток; прогон \
                 не начат, модель не вызывалась",
                basis.words()
            ),
        }
    }
}

/// How much this run is expected to cost, and on what basis (ratified OQ-8:
/// the task+role average when the pair has history, else the role's average,
/// else the declared run budget as the conservative upper bound).
pub fn expected_run_cost(
    store: &Store,
    task_id: Id,
    role: &str,
    policy: &UsagePolicy,
) -> StoreResult<(i64, ExpectationBasis)> {
    if let Some((avg, n)) = store.usage_average(Some(task_id), role)? {
        if n > 0 {
            return Ok((avg, ExpectationBasis::TaskRole));
        }
    }
    if let Some((avg, n)) = store.usage_average(None, role)? {
        if n > 0 {
            return Ok((avg, ExpectationBasis::Role));
        }
    }
    Ok((
        policy.budgets.run.unwrap_or(0) as i64,
        ExpectationBasis::RunBudget,
    ))
}

/// The effective TASK budget: the declared config value, raised only by a
/// stored human decision of the TASK level (REQ-USG-06 AC3 — «никаких
/// автоматических подъёмов»).
pub fn effective_task_budget(
    store: &Store,
    task_id: Id,
    policy: &UsagePolicy,
) -> StoreResult<Option<u64>> {
    let raised = store
        .usage_budget_raise_for_level(task_id, BudgetLevel::Task.as_str())?
        .map(|(amount, _)| amount);
    Ok(raised_limit(policy.budgets.task, raised))
}

/// The effective RUN budget: the declared config value, raised only by a
/// stored human decision of the RUN level for THIS task. A run-level raise is
/// what a «поднять до N» answer to a run-level refusal means — without it the
/// next [`check_budget`] of the same task would refuse again, forever.
pub fn effective_run_budget(
    store: &Store,
    task_id: Id,
    policy: &UsagePolicy,
) -> StoreResult<Option<u64>> {
    let raised = store
        .usage_budget_raise_for_level(task_id, BudgetLevel::Run.as_str())?
        .map(|(amount, _)| amount);
    Ok(raised_limit(policy.budgets.run, raised))
}

/// The effective DAY budget: the declared config value, raised only by a
/// stored human decision of the DAY level. The day is ONE shared capacity of
/// the home, so the latest such decision of any task is the day's limit for
/// every gate — the launch, the screen ([`day_gate`]) and the next check.
pub fn effective_day_budget(store: &Store, policy: &UsagePolicy) -> StoreResult<Option<u64>> {
    let raised = store
        .usage_budget_raise_any(BudgetLevel::Day.as_str())?
        .map(|(amount, _)| amount);
    Ok(raised_limit(policy.budgets.day, raised))
}

/// A declared limit with the human's raise applied: the larger of the two,
/// and the raise alone when nothing was declared. The platform never invents
/// a raise — `raised` is `None` unless the human answered.
fn raised_limit(declared: Option<u64>, raised: Option<u64>) -> Option<u64> {
    match (declared, raised) {
        (Some(config), Some(raised)) => Some(config.max(raised)),
        (None, Some(raised)) => Some(raised),
        (config, None) => config,
    }
}

/// CHECK BEFORE ANY SPEND (REQ-USG-05). `None` = the run may start; `Some` =
/// the run is refused with the numbers, before the model is called and before
/// any execution row exists.
///
/// Levels are checked from the narrowest: a run that cannot pay for itself is
/// refused on the run level even when the task still has room; a task that
/// cannot pay for one more run is refused; the DAY budget refuses new runs for
/// the rest of the day (ratified OQ-1: already-started runs are allowed to
/// finish). EVERY refusal — whatever its level and whoever asked for the run —
/// is then parked with ONE human question by [`stop_task`]: a refusal the
/// human never sees is a task that just stands still.
pub fn check_budget(
    store: &Store,
    task_id: Id,
    role: &str,
    policy: &UsagePolicy,
    now: Timestamp,
) -> StoreResult<Option<BudgetRefusal>> {
    let (expected, basis) = expected_run_cost(store, task_id, role, policy)?;
    if let Some(refusal) = run_level_refusal(store, task_id, policy, role, expected, basis)? {
        return Ok(Some(refusal));
    }
    if let Some(refusal) = task_level_refusal(store, task_id, role, policy, expected, basis)? {
        return Ok(Some(refusal));
    }
    Ok(day_level_refusal(
        store, policy, role, expected, basis, now,
    )?)
}

/// The RUN level: this one run cannot pay for itself. The limit is the
/// declared run budget raised by a stored human answer to an EARLIER run-level
/// stop — otherwise «поднять до N» would change nothing.
fn run_level_refusal(
    store: &Store,
    task_id: Id,
    policy: &UsagePolicy,
    role: &str,
    expected: i64,
    basis: ExpectationBasis,
) -> StoreResult<Option<BudgetRefusal>> {
    let Some(limit) = effective_run_budget(store, task_id, policy)? else {
        return Ok(None);
    };
    if expected <= limit as i64 {
        return Ok(None);
    }
    Ok(Some(BudgetRefusal {
        level: BudgetLevel::Run,
        role: role.to_string(),
        spent: 0,
        limit,
        expected,
        basis,
        line: BudgetRefusal::sentence(BudgetLevel::Run, 0, limit, expected, basis),
    }))
}

/// The TASK level: what the task already spent plus one more run does not fit
/// in its budget. `spent >= limit` also refuses when the expected cost is
/// unknown (zero) — an exhausted budget never re-opens the door.
fn task_level_refusal(
    store: &Store,
    task_id: Id,
    role: &str,
    policy: &UsagePolicy,
    expected: i64,
    basis: ExpectationBasis,
) -> StoreResult<Option<BudgetRefusal>> {
    let Some(limit) = effective_task_budget(store, task_id, policy)? else {
        return Ok(None);
    };
    let spent = task_spent(store, task_id)?;
    if !budget_cannot_pay(spent, limit, expected) {
        return Ok(None);
    }
    Ok(Some(BudgetRefusal {
        level: BudgetLevel::Task,
        role: role.to_string(),
        spent,
        limit,
        expected,
        basis,
        line: BudgetRefusal::sentence(BudgetLevel::Task, spent, limit, expected, basis),
    }))
}

/// The DAY level: the rest of today cannot pay for one more run; already
/// started runs are not killed (ratified OQ-1/OQ-2). The limit is the declared
/// day budget raised by a stored human answer to an earlier day-level stop, so
/// a raised day keeps its room to the end of the day.
fn day_level_refusal(
    store: &Store,
    policy: &UsagePolicy,
    role: &str,
    expected: i64,
    basis: ExpectationBasis,
    now: Timestamp,
) -> StoreResult<Option<BudgetRefusal>> {
    let Some(limit) = effective_day_budget(store, policy)? else {
        return Ok(None);
    };
    let spent = day_spent(store, now)?;
    if !budget_cannot_pay(spent, limit, expected) {
        return Ok(None);
    }
    Ok(Some(BudgetRefusal {
        level: BudgetLevel::Day,
        role: role.to_string(),
        spent,
        limit,
        expected,
        basis,
        line: BudgetRefusal::sentence(BudgetLevel::Day, spent, limit, expected, basis),
    }))
}

/// The ONE comparison every level makes: the remaining budget against the
/// expected cost of the run. An expected cost of zero (no history and no run
/// budget declared) means «неизвестно», so only an ALREADY exhausted budget
/// stops the run — a spend that reached the limit is never «room for one more».
fn budget_cannot_pay(spent: i64, limit: u64, expected: i64) -> bool {
    spent >= limit as i64 || spent.saturating_add(expected.max(0)) > limit as i64
}

/// The DAY LEVEL as the SCREEN reads it — the very same predicate, arithmetic
/// and words as the launch gate ([`check_budget`]), over the day's own typical
/// run instead of one role's expectation. `Some(sentence)` = the day cannot pay
/// for one more run; the overview screen shows that sentence (ratified OQ-1:
/// ONE line with the numbers, no per-task questions). Split apart, the two
/// doors drifted: the screen said «исчерпан» only once the spend had REACHED
/// the limit, while the launch already refused a run the remainder could not
/// pay for, so the operator met a blocked launch with a quiet screen.
pub fn day_gate(
    store: &Store,
    policy: &UsagePolicy,
    now: Timestamp,
) -> StoreResult<Option<String>> {
    let Some(limit) = effective_day_budget(store, policy)? else {
        return Ok(None);
    };
    let (expected, basis) = typical_day_run_cost(store, policy, now)?;
    let spent = day_spent(store, now)?;
    if !budget_cannot_pay(spent, limit, expected) {
        return Ok(None);
    }
    Ok(Some(BudgetRefusal::sentence(
        BudgetLevel::Day,
        spent,
        limit,
        expected,
        basis,
    )))
}

/// What one more run typically costs TODAY: the average of today's MEASURED
/// runs. With no measured run yet the declared run budget is the conservative
/// bound — the same fallback the launch ladder uses for a role without history.
pub fn typical_day_run_cost(
    store: &Store,
    policy: &UsagePolicy,
    now: Timestamp,
) -> StoreResult<(i64, ExpectationBasis)> {
    let (from, to) = devai_store::calendar_window("day", now)
        .unwrap_or((now, now + chrono::Duration::seconds(1)));
    let bucket = rollup_bucket(
        store,
        &UsageQuery {
            from: Some(from),
            to: Some(to),
            task_id: None,
            group: UsageGroup::Totals,
        },
    )?;
    if bucket.measured > 0 {
        return Ok((
            bucket.total_tokens / bucket.measured,
            ExpectationBasis::DayAverage,
        ));
    }
    Ok((
        policy.budgets.run.unwrap_or(0) as i64,
        ExpectationBasis::RunBudget,
    ))
}

/// The ONE totals rollup of a window — the read the budget checks, the day
/// gate and the card all rest on.
pub(crate) fn rollup_bucket(
    store: &Store,
    q: &UsageQuery,
) -> StoreResult<devai_store::UsageBucket> {
    Ok(store
        .usage_rollup(q)?
        .into_iter()
        .next()
        .unwrap_or_default())
}

/// The task's measured spend over its whole life, from the store (never from
/// the filesystem): the sum of the known token counts of its runs.
pub fn task_spent(store: &Store, task_id: Id) -> StoreResult<i64> {
    rollup_spent(
        store,
        &UsageQuery {
            from: None,
            to: None,
            task_id: Some(task_id),
            group: UsageGroup::Totals,
        },
    )
}

/// Today's spend in the operator's LOCAL calendar day (ratified OQ-4).
pub fn day_spent(store: &Store, now: Timestamp) -> StoreResult<i64> {
    let (from, to) = devai_store::calendar_window("day", now)
        .unwrap_or((now, now + chrono::Duration::seconds(1)));
    rollup_spent(
        store,
        &UsageQuery {
            from: Some(from),
            to: Some(to),
            task_id: None,
            group: UsageGroup::Totals,
        },
    )
}

/// The total tokens of ONE totals rollup — the read the budget check and the
/// card both rest on, so «израсходовано» has a single arithmetic home.
pub(crate) fn rollup_spent(store: &Store, q: &UsageQuery) -> StoreResult<i64> {
    Ok(rollup_bucket(store, q)?.total_tokens)
}

/// The provider's «квота исчерпана» answer, as EVIDENCE (REQ-USG-02 AC2): the
/// matched text, if the failure carries a 429 or a quota word. The caller
/// records it as its own event — the run's spend stays whatever the report
/// said (or unknown), it is never turned into «потрачено ноль».
pub fn quota_exhausted_evidence(text: &str) -> Option<String> {
    let haystack = text.to_lowercase();
    const MARKERS: &[&str] = &[
        "429",
        "insufficient_quota",
        "quota exceeded",
        "exceeded your current quota",
        "quota exhausted",
        "квота исчерпана",
        "rate limit",
    ];
    MARKERS
        .iter()
        .find(|m| haystack.contains(**m))
        .map(|m| format!("matched `{m}` in the provider answer"))
}

/// The duration of one execution in whole milliseconds, from stored times —
/// `None` when the row has no finish time (it never closed).
pub fn duration_ms(started: Timestamp, finished: Option<Timestamp>) -> Option<i64> {
    let finished = finished?;
    Some((finished - started).num_milliseconds().max(0))
}

/// «Сейчас» in one place, so the writer and the tests agree.
pub fn now() -> Timestamp {
    Utc::now()
}

/// The stop a refusal describes, with the absolute budget the human is
/// offered and the LEVEL that ran out. The raise is always the new limit of
/// THAT level, and it is exactly enough for the refused run to fit:
///
/// * RUN — the expected cost of the refused run (`N = expected`): the run the
///   platform just refused becomes payable, nothing more;
/// * TASK — what the task already spent plus its DECLARED budget
///   (`N = spent + declared`): the raise keeps the room the task was given;
/// * DAY — what the day already spent plus the refused run
///   (`N = day_spent + expected`): the rest of the day can pay for this run.
///
/// `declared` is the declared TASK budget; the run and day raises do not use
/// it (their arithmetic is the level's own fact).
pub fn task_stop(
    refusal: &BudgetRefusal,
    declared: Option<u64>,
) -> devai_core::workflow::UsageStop {
    let spent = refusal.spent.max(0) as u64;
    let expected = refusal.expected.max(0) as u64;
    let raise_to = match refusal.level {
        BudgetLevel::Run => expected,
        BudgetLevel::Task => spent.saturating_add(declared.unwrap_or(refusal.limit)),
        BudgetLevel::Day => spent.saturating_add(expected),
    };
    devai_core::workflow::UsageStop::for_level(
        refusal.level.into(),
        &refusal.role,
        spent,
        refusal.limit,
        expected,
        raise_to,
    )
}

/// The ONE door both budget gates go through (REQ-USG-05/06): EVERY refusal —
/// the run level, the task level, the day level — parks the task with its ONE
/// human question, and the refusal is recorded with the same numbers on every
/// surface. Whoever asked for the run (a human command, a UI button, the
/// platform's autostart after a return to rework) meets this same door, so no
/// initiator can leave a task standing still with no question to answer.
///
/// Parking happens only when it is answerable (the state has a role, the task
/// is not already in a custody hold) and no human question is already open:
/// one question per exhaustion FACT, never a stack of them (ratified
/// assumption). A refusal that was not parked is recorded as its own event.
/// Returns `true` when the task was parked.
pub fn stop_task(
    store: &Store,
    process: &devai_core::process::Process,
    task: &devai_core::types::Task,
    refusal: &BudgetRefusal,
    declared: Option<u64>,
    actor: &str,
    at: Timestamp,
) -> crate::RuntimeResult<bool> {
    let stop = task_stop(refusal, declared);
    let parked = answerable_park(store, process, task, &stop, actor, at)?;
    // The event is written once per refusal; when the task was parked the park
    // mutation already carries it with the question id.
    if !parked {
        record_refusal(store, task.id, refusal, stop.raise_to, actor)?;
    }
    Ok(parked)
}

/// Park the task with its budget question when it is answerable — one
/// mutation, one commit — and answer `false` when it is not (the caller then
/// records the refusal as its own event instead).
fn answerable_park(
    store: &Store,
    process: &devai_core::process::Process,
    task: &devai_core::types::Task,
    stop: &devai_core::workflow::UsageStop,
    actor: &str,
    at: Timestamp,
) -> crate::RuntimeResult<bool> {
    if !parking_is_answerable(store, task)? {
        return Ok(false);
    }
    let m = devai_core::workflow::park_usage_budget(
        process,
        task,
        devai_core::types::new_id(),
        stop,
        actor,
        at,
    )?;
    store.commit(task.lock_version, &m)?;
    Ok(true)
}

/// A task is answerable when it is not ALREADY waiting for an answer, it is not
/// finished, and no human question is open — one question per exhaustion fact.
/// The state's role is NOT a condition: a budget refuses to start a run, and
/// the stage it stands on (a working stage, a rework return, even a custody
/// hold a human left) is remembered by the park itself, so the answer always
/// has a stage to return to. Whoever asked for the run — a human command, a UI
/// button, the platform's own autostart — is asked in one voice.
fn parking_is_answerable(store: &Store, task: &devai_core::types::Task) -> StoreResult<bool> {
    if task.state == devai_core::types::TaskState::WaitingForInput || task.state.is_terminal() {
        return Ok(false);
    }
    Ok(!store
        .list_questions(task.id)?
        .iter()
        .any(|q| q.status == devai_core::types::QuestionStatus::Open))
}

/// Record a refusal that did NOT park the task (the task was already in a hold,
/// or already asking — one question per exhaustion fact) as its own event, with
/// the same numbers the operator's sentence carries (REQ-USG-05 AC4) — the
/// level, the spent/limit pair, the expectation AND the absolute limit the
/// human would have been offered, so one refusal reads the same whether or not
/// it could ask.
pub fn record_refusal(
    store: &Store,
    task_id: Id,
    refusal: &BudgetRefusal,
    raise_to: u64,
    actor: &str,
) -> StoreResult<()> {
    store.insert_event(
        Some(task_id),
        devai_core::types::event_kind::USAGE_BUDGET_REFUSED,
        actor,
        serde_json::json!({
            (devai_core::types::json_field::ROLE): refusal.role,
            (devai_core::types::json_field::LEVEL): refusal.level.as_str(),
            (devai_core::types::json_field::SPENT): refusal.spent,
            (devai_core::types::json_field::LIMIT): refusal.limit,
            (devai_core::types::json_field::EXPECTED): refusal.expected,
            (devai_core::types::json_field::TOKEN_BUDGET): raise_to,
            (devai_core::types::json_field::BASIS): refusal.basis.as_str(),
            (devai_core::types::json_field::REASON): refusal.line,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use devai_store::config::{ModelPrice, TokenBudgets};

    fn report(json: &str) -> UsageReport {
        parse_usage_report(json).expect("report parses")
    }

    /// The real hermes report shape (an observed file): the tokens, the cost
    /// estimate and the identity are read; absent fields are unknown.
    #[test]
    fn the_driver_report_shape_is_read_without_inventing_numbers() {
        let r = report(
            r#"{"estimated_cost_usd":0.08,"input_tokens":9872773,"output_tokens":49670,
                "total_tokens":9922443,"api_calls":90,"model":"deepseek-flash",
                "provider":"deepseek"}"#,
        );
        assert_eq!(r.prompt_tokens, Some(9_872_773));
        assert_eq!(r.completion_tokens, Some(49_670));
        assert_eq!(r.total_tokens, Some(9_922_443));
        assert_eq!(r.cost_usd, Some(0.08));
        assert_eq!(r.model.as_deref(), Some("deepseek-flash"));
        assert_eq!(r.provider.as_deref(), Some("deepseek"));

        // A report with no token fields: every number is UNKNOWN, not zero.
        let empty = report(r#"{"model":"m"}"#);
        assert_eq!(empty.prompt_tokens, None);
        assert_eq!(empty.total_tokens, None);
        assert_eq!(empty.cost_usd, None);

        // A sum can be computed from the two halves — that is arithmetic on
        // stored numbers, not a guess.
        let halves = report(r#"{"input_tokens":10,"output_tokens":5}"#);
        assert_eq!(halves.total_tokens, Some(15));

        // Not JSON at all is a stated error, never an empty report.
        assert!(parse_usage_report("not json").is_err());
        assert!(parse_usage_report("[]").is_err());
    }

    /// Ratified OQ-3 answer: the config table prices the run when the model is
    /// declared; without a declared price the report's own estimate is used;
    /// with neither the cost is UNKNOWN — never 0.
    #[test]
    fn cost_prefers_the_config_table_then_the_report_and_never_invents_zero() {
        let mut policy = UsagePolicy::default();
        policy.prices = vec![ModelPrice {
            model: "priced".into(),
            input_per_million: 1.0,
            output_per_million: 2.0,
        }];
        let r = UsageReport {
            prompt_tokens: Some(2_000_000),
            completion_tokens: Some(1_000_000),
            total_tokens: Some(3_000_000),
            cost_usd: Some(9.99),
            ..UsageReport::default()
        };
        // 2M * 1.0 + 1M * 2.0, per million => 4.0 (the report's 9.99 is not used).
        assert_eq!(cost_of(&r, Some("priced"), &policy), Some(4.0));
        // Not in the table: the report's own cost is the measured fact.
        assert_eq!(cost_of(&r, Some("unknown-model"), &policy), Some(9.99));
        // Neither: UNKNOWN, not zero.
        let no_cost = UsageReport {
            cost_usd: None,
            ..r
        };
        assert_eq!(cost_of(&no_cost, Some("unknown-model"), &policy), None);
    }

    /// The refusal sentence names the level and the numbers — the ONE text the
    /// operator reads on every surface (REQ-USG-05 AC4).
    #[test]
    fn the_refusal_sentence_carries_the_numbers_and_the_level() {
        let line = BudgetRefusal::sentence(
            BudgetLevel::Task,
            18_000_000,
            20_000_000,
            3_000_000,
            ExpectationBasis::Role,
        );
        assert!(line.contains("бюджет задачи"));
        assert!(line.contains("18000000"));
        assert!(line.contains("20000000"));
        assert!(line.contains("~3000000"));
        assert!(line.contains("модель не вызывалась"));

        let run = BudgetRefusal::sentence(
            BudgetLevel::Run,
            0,
            1_000,
            5_000,
            ExpectationBasis::RunBudget,
        );
        assert!(run.contains("бюджет прогона"));
        assert!(run.contains("лимите 1000"));
        assert!(run.contains("~5000"));

        let day = BudgetRefusal::sentence(
            BudgetLevel::Day,
            199_000_000,
            200_000_000,
            4_000_000,
            ExpectationBasis::TaskRole,
        );
        assert!(day.contains("суточный бюджет"));
        assert!(day.contains("до новых суток"));
    }

    /// The 429/quota answer is recognised as its own evidence, and a plain
    /// failure is not mistaken for it.
    #[test]
    fn the_provider_quota_answer_is_recognised_as_its_own_fact() {
        assert!(quota_exhausted_evidence("HTTP 429 Too Many Requests").is_some());
        assert!(
            quota_exhausted_evidence("{\"error\":\"insufficient_quota\"}").is_some(),
            "the OpenAI-style quota code"
        );
        assert!(quota_exhausted_evidence("exit code 1: syntax error").is_none());
    }

    /// REQ-USG-02 AC1/AC5: no report, an unreadable report and a good report
    /// are THREE facts. A corrupt file must not be reported as «отчёта не
    /// было» — its own reason says what happened.
    #[test]
    fn a_missing_report_and_a_corrupt_one_are_different_facts() {
        let dir = std::env::temp_dir().join(format!("devai-usage-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("usage.json");

        // No file: the driver wrote none — the caller records its own UNKNOWN.
        assert_eq!(read_usage_report(&path), Ok(None));

        // A file that does not parse: a DIFFERENT fact with a stated reason.
        std::fs::write(&path, "not a report").unwrap();
        let err = read_usage_report(&path).expect_err("corrupt is not absent");
        assert!(err.contains("does not parse"), "{err}");
        assert!(
            err.contains("not zero"),
            "the reason names the honesty: {err}"
        );

        // A readable report: the numbers, and nothing invented.
        std::fs::write(
            &path,
            r#"{"input_tokens":10,"output_tokens":5,"model":"m"}"#,
        )
        .unwrap();
        let report = read_usage_report(&path)
            .unwrap()
            .expect("a report was there");
        assert_eq!(report.total_tokens, Some(15));
        assert_eq!(report.model.as_deref(), Some("m"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The expectation walks the ratified ladder: the pair's history, then the
    /// role's, then the declared run budget (REQ-USG-05 AC2).
    #[test]
    fn the_expectation_falls_back_from_the_pair_to_the_role_to_the_run_budget() {
        let (store, task) = store_with_task("ladder");
        let policy = UsagePolicy::default();

        // No history at all: the run budget is the conservative expectation.
        let (expected, basis) = expected_run_cost(&store, task.id, "role-a", &policy).unwrap();
        assert_eq!(basis, ExpectationBasis::RunBudget);
        assert_eq!(expected, policy.budgets.run.unwrap() as i64);

        // One MEASURED run: the pair (task+role) now has a history.
        measured_run(&store, task.id, "role-a", 900, 100);
        let (expected, basis) = expected_run_cost(&store, task.id, "role-a", &policy).unwrap();
        assert_eq!((expected, basis), (1_000, ExpectationBasis::TaskRole));
    }

    /// The check refuses BEFORE any spend and names the level with its numbers
    /// (REQ-USG-05 AC3/AC4) — the task level first, because it is the narrowest
    /// limit that is already spent.
    #[test]
    fn the_task_level_refuses_before_any_spend_with_its_numbers() {
        let (store, task) = store_with_task("refuse-task");
        let policy = UsagePolicy::default();
        measured_run(&store, task.id, "role-a", 900, 100);

        // The declared task budget (50M in the factory policy) is far above
        // 1k: nothing is refused.
        assert_eq!(
            check_budget(&store, task.id, "role-a", &policy, Utc::now()).unwrap(),
            None
        );

        // A task budget of 1.5k cannot pay for a 1k run after 1k is already
        // spent: refused on the TASK level, with the numbers, before any row.
        let tight = UsagePolicy {
            budgets: TokenBudgets {
                run: Some(10_000),
                task: Some(1_500),
                day: Some(1_000_000),
            },
            ..policy.clone()
        };
        let refusal = check_budget(&store, task.id, "role-a", &tight, Utc::now())
            .unwrap()
            .expect("refused");
        assert_eq!(refusal.level, BudgetLevel::Task);
        assert_eq!(refusal.role, "role-a", "the refusal names the role");
        assert_eq!(refusal.spent, 1_000);
        assert_eq!(refusal.limit, 1_500);
        assert_eq!(refusal.expected, 1_000);
        assert!(refusal.line.contains("бюджет задачи исчерпан"));
    }

    /// The run and day levels refuse with their own words, and a budget that is
    /// ALREADY reached refuses even when the expected cost is unknown (zero) —
    /// an exhausted budget never re-opens the door.
    #[test]
    fn the_run_day_and_already_spent_limits_name_themselves() {
        let (store, task) = store_with_task("refuse-levels");
        let policy = UsagePolicy::default();
        measured_run(&store, task.id, "role-a", 900, 100);

        // The run level refuses a run whose expectation exceeds the run limit.
        let run_tight = UsagePolicy {
            budgets: TokenBudgets {
                run: Some(500),
                task: None,
                day: None,
            },
            ..policy.clone()
        };
        let refusal = check_budget(&store, task.id, "role-a", &run_tight, Utc::now())
            .unwrap()
            .expect("refused");
        assert_eq!(refusal.level, BudgetLevel::Run);
        assert_eq!(refusal.spent, 0, "nothing ran at the run level");

        // The day level refuses new runs when today's spend cannot cover one
        // more run, and names the day.
        let day_tight = UsagePolicy {
            budgets: TokenBudgets {
                run: Some(10_000),
                task: None,
                day: Some(1_200),
            },
            ..policy.clone()
        };
        let refusal = check_budget(&store, task.id, "role-a", &day_tight, Utc::now())
            .unwrap()
            .expect("refused");
        assert_eq!(refusal.level, BudgetLevel::Day);
        assert!(refusal.line.contains("до новых суток"));
    }

    /// A budget that is ALREADY reached refuses even when the expected cost is
    /// unknown (zero): an exhausted budget never re-opens the door.
    #[test]
    fn an_already_spent_task_budget_refuses_even_with_no_expectation() {
        let (store, task) = store_with_task("refuse-spent");
        let policy = UsagePolicy::default();
        measured_run(&store, task.id, "role-a", 900, 100);

        // No history for the role and no run budget: the expectation is zero,
        // and a task budget already reached still refuses.
        let spent_out = UsagePolicy {
            budgets: TokenBudgets {
                run: None,
                task: Some(1_000),
                day: None,
            },
            ..policy.clone()
        };
        let refusal = check_budget(&store, task.id, "role-b", &spent_out, Utc::now())
            .unwrap()
            .expect("refused on an exhausted task budget");
        assert_eq!(refusal.level, BudgetLevel::Task);
        assert_eq!(refusal.expected, 0, "no history and no run budget");
    }

    /// REQ-USG-02 AC1: the honest row of a run that closed without a report is
    /// UNKNOWN, and it is never summed into the spend.
    #[test]
    fn a_run_that_closed_without_a_report_is_unknown_and_never_summed() {
        let (store, task) = store_with_task("unknown");
        measured_run(&store, task.id, "role-a", 900, 100);
        let bare = bare_run(&store, task.id, "role-b");
        let row = store.execution_usage(bare.id).unwrap().expect("row exists");
        assert!(!row.measured);
        assert_eq!(row.total_tokens, None);
        assert_eq!(row.cost_usd, None);
        assert_eq!(task_spent(&store, task.id).unwrap(), 1_000);
    }

    /// REQ-USG-02 AC1/AC3 + rl/edge-cases: «отчёт есть, цифр нет» is the honest
    /// unknown — not a measured zero. The row must be counted among the unknown
    /// runs, otherwise the aggregate would sum it as 0 and never mention it.
    #[test]
    fn a_report_without_numbers_is_unknown_not_a_measured_zero() {
        let task_id = devai_core::types::new_id();
        let e = closed_execution(task_id, "role-a");
        let policy = UsagePolicy::default();

        let empty = UsageReport {
            model: Some("m".into()),
            provider: Some("hermes".into()),
            ..UsageReport::default()
        };
        let rec = usage_record(&e, None, None, Some(7), Some(&empty), &policy);
        assert!(!rec.measured, "a report with no numbers is not a measure");
        assert_eq!(rec.total_tokens, None, "unknown stays NULL, never 0");
        assert_eq!(rec.cost_usd, None);
        assert!(
            rec.unknown_reason
                .as_deref()
                .is_some_and(|r| r.contains("no token numbers")),
            "the row says WHY it is unknown: {:?}",
            rec.unknown_reason
        );
        assert_eq!(rec.model.as_deref(), Some("m"));

        // One number is enough to be measured: the halves are arithmetic.
        let halves = UsageReport {
            prompt_tokens: Some(10),
            completion_tokens: Some(5),
            total_tokens: Some(15),
            ..UsageReport::default()
        };
        let rec = usage_record(&e, None, None, Some(7), Some(&halves), &policy);
        assert!(rec.measured);
        assert_eq!(rec.total_tokens, Some(15));
        assert_eq!(rec.unknown_reason, None);
    }

    /// The SCREEN's day gate and the LAUNCH gate are one rule (mt/dry): a day
    /// whose remainder cannot pay for one more typical run is exhausted on both
    /// doors, even though the spend has NOT yet reached the limit.
    #[test]
    fn the_day_gate_and_the_launch_gate_agree_before_the_limit_is_reached() {
        let (store, task) = store_with_task("day-gate");
        let policy = UsagePolicy::default();
        // One run of 1_100 tokens today: the pair's history says the next run
        // costs ~1_100.
        measured_run(&store, task.id, "role-a", 1_000, 100);

        let limit = 2_000;
        let day_policy = UsagePolicy {
            budgets: TokenBudgets {
                run: None,
                task: None,
                day: Some(limit),
            },
            ..policy.clone()
        };
        // The launch refuses: 1_100 spent + 1_100 expected > 2_000.
        let refusal = check_budget(&store, task.id, "role-a", &day_policy, Utc::now())
            .unwrap()
            .expect("the launch is refused before the limit is reached");
        assert_eq!(refusal.level, BudgetLevel::Day);
        // The screen says the same thing, with the same arithmetic.
        let gate = day_gate(&store, &day_policy, Utc::now())
            .unwrap()
            .expect("the screen paints the day the launch refuses");
        assert!(
            gate.contains("1100") && gate.contains("2000"),
            "the gate names the numbers: {gate}"
        );
        // Same numbers, same predicate, one sentence builder. The only word that
        // differs is the BASIS: the launch reads the pair's history, the screen
        // has no role and reads today's own average run — both are 1_100 here,
        // and both doors refuse on exactly this comparison.
        let (screen_expected, screen_basis) =
            typical_day_run_cost(&store, &day_policy, Utc::now()).unwrap();
        assert_eq!(screen_expected, refusal.expected);
        assert_eq!(screen_basis, ExpectationBasis::DayAverage);
        assert_eq!(
            gate,
            BudgetRefusal::sentence(
                BudgetLevel::Day,
                refusal.spent,
                limit,
                screen_expected,
                screen_basis
            ),
            "one sentence, one arithmetic"
        );
        // A day with room has NO gate on either door.
        let roomy = UsagePolicy {
            budgets: TokenBudgets {
                run: None,
                task: None,
                day: Some(1_000_000),
            },
            ..policy.clone()
        };
        assert_eq!(
            check_budget(&store, task.id, "role-a", &roomy, Utc::now()).unwrap(),
            None
        );
        assert_eq!(day_gate(&store, &roomy, Utc::now()).unwrap(), None);
        // No declared day budget: nothing to exhaust, no gate.
        assert_eq!(day_gate(&store, &policy, Utc::now()).unwrap(), None);
    }

    /// A store with one task standing on a WORKING stage — the fixture the
    /// budget-stop tests share, so each test states only what it is about.
    fn store_with_task_in(
        title: &str,
        state: devai_core::types::TaskState,
    ) -> (Store, devai_core::types::Task) {
        let dir = std::env::temp_dir().join(format!("devai-usage-park-{}", uuid::Uuid::now_v7()));
        let store = Store::open(&dir).unwrap();
        let task = devai_core::types::Task {
            id: devai_core::types::new_id(),
            project_id: None,
            title: title.into(),
            business_description: String::new(),
            human_name: None,
            state,
            return_state: None,
            requirements_seq: 0,
            lock_version: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        store.create_task(&task).unwrap();
        (store, task)
    }

    /// A stored human answer to a token-budget question, of ONE level.
    fn budget_decision(
        task: &devai_core::types::Task,
        level: &str,
        token_budget: Option<u64>,
        verdict: devai_core::types::Verdict,
    ) -> devai_core::types::Decision {
        devai_core::types::Decision {
            id: devai_core::types::new_id(),
            task_id: task.id,
            kind: devai_core::types::decision_kind::USAGE_BUDGET.to_string(),
            verdict,
            actor: "human".into(),
            rationale: Some("the operator's answer".into()),
            refs: Vec::new(),
            created_at: Utc::now(),
            payload: serde_json::json!({
                (devai_core::types::json_field::LEVEL): level,
                (devai_core::types::json_field::TOKEN_BUDGET): token_budget,
            }),
        }
    }

    /// The policy with a run limit too small for the fixture's ~1000-token run.
    fn run_tight() -> UsagePolicy {
        UsagePolicy {
            budgets: TokenBudgets {
                run: Some(500),
                task: None,
                day: None,
            },
            ..UsagePolicy::default()
        }
    }

    /// REQ-USG-05/06: a RUN-level refusal is a human gate exactly like the task
    /// level — the question offers the refused run's own cost as the new run
    /// limit, and the task remembers the stage it was stopped on.
    #[test]
    fn a_run_level_refusal_parks_the_task_with_one_question() {
        let (store, task) = store_with_task_in("park-run", devai_core::types::TaskState::Rework);
        measured_run(&store, task.id, "role-a", 900, 100);
        let policy = run_tight();

        let refusal = check_budget(&store, task.id, "role-a", &policy, Utc::now())
            .unwrap()
            .expect("the run level refuses");
        assert_eq!(refusal.level, BudgetLevel::Run);

        let stop = task_stop(&refusal, policy.budgets.task);
        assert_eq!(stop.level, devai_core::workflow::UsageLevel::Run);
        assert_eq!(stop.raise_to, 1_000, "N is the cost of the refused run");

        let parked = stop_task(
            &store,
            devai_core::process::Process::factory(),
            &task,
            &refusal,
            policy.budgets.task,
            "platform",
            Utc::now(),
        )
        .unwrap();
        assert!(parked, "the task is parked before anything is spent");

        let after = store.get_task(&task.id.to_string()).unwrap();
        assert_eq!(after.state, devai_core::types::TaskState::WaitingForInput);
        assert_eq!(
            after.return_state,
            Some(devai_core::types::TaskState::Rework),
            "the stage it was stopped on is remembered"
        );
        let questions = store.list_questions(task.id).unwrap();
        assert_eq!(questions.len(), 1, "exactly one question");
        assert_eq!(questions[0].status, devai_core::types::QuestionStatus::Open);
        assert!(questions[0].blocking, "the task waits for an answer");
        assert!(
            questions[0]
                .options
                .contains(&"поднять до 1000".to_string()),
            "the raise names the same N as the refusal: {:?}",
            questions[0].options
        );
        assert!(questions[0].options.contains(&"остановиться".to_string()));
        assert!(
            questions[0].text.contains("бюджет прогона"),
            "the question names the capacity: {}",
            questions[0].text
        );
    }

    /// ONE question per exhaustion fact: a refusal that meets a task already
    /// asking is recorded as its own event and adds no second question.
    #[test]
    fn a_second_refusal_opens_no_second_question() {
        let (store, task) = store_with_task_in("park-twice", devai_core::types::TaskState::Rework);
        measured_run(&store, task.id, "role-a", 900, 100);
        let policy = run_tight();
        let refusal = check_budget(&store, task.id, "role-a", &policy, Utc::now())
            .unwrap()
            .expect("refused");
        stop_task(
            &store,
            devai_core::process::Process::factory(),
            &task,
            &refusal,
            None,
            "platform",
            Utc::now(),
        )
        .unwrap();

        // The same refusal meets the parked task (it is already asking).
        let parked = store.get_task(&task.id.to_string()).unwrap();
        let again = stop_task(
            &store,
            devai_core::process::Process::factory(),
            &parked,
            &refusal,
            None,
            "platform",
            Utc::now(),
        )
        .unwrap();
        assert!(!again, "a task already asking is not asked a second time");
        assert_eq!(
            store.list_questions(task.id).unwrap().len(),
            1,
            "still ONE question"
        );
        let refusals: Vec<_> = store
            .events(task.id, None)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == devai_core::types::event_kind::USAGE_BUDGET_REFUSED)
            .collect();
        assert_eq!(refusals.len(), 2, "both refusals are recorded as facts");
        assert!(
            refusals
                .iter()
                .all(|e| e.payload[devai_core::types::json_field::TOKEN_BUDGET] == 1_000),
            "the same N is on both facts, parked or not: {refusals:?}"
        );
    }

    /// «Поднять до N» on a RUN stop raises the RUN limit: the very same check
    /// lets the next run through — and the task budget is not touched.
    #[test]
    fn a_run_level_raise_opens_the_run_gate_of_the_same_task() {
        let (store, task) = store_with_task_in("raise-run", devai_core::types::TaskState::Rework);
        measured_run(&store, task.id, "role-a", 900, 100);
        let policy = run_tight();
        let refusal = check_budget(&store, task.id, "role-a", &policy, Utc::now())
            .unwrap()
            .expect("refused");

        // Nobody answered yet: the platform raises nothing by itself.
        assert_eq!(
            effective_run_budget(&store, task.id, &policy).unwrap(),
            Some(500)
        );
        assert!(
            check_budget(&store, task.id, "role-a", &policy, Utc::now())
                .unwrap()
                .is_some()
        );

        store
            .record_decision(&budget_decision(
                &task,
                "run",
                Some(task_stop(&refusal, None).raise_to),
                devai_core::types::Verdict::Approved,
            ))
            .unwrap();

        assert_eq!(
            effective_run_budget(&store, task.id, &policy).unwrap(),
            Some(1_000),
            "the stored answer is the new run limit"
        );
        assert_eq!(
            check_budget(&store, task.id, "role-a", &policy, Utc::now()).unwrap(),
            None,
            "the same run passes now, with no new refusal"
        );
        assert_eq!(
            effective_task_budget(&store, task.id, &policy).unwrap(),
            None,
            "a run-level raise is not a task-level raise"
        );
    }

    /// The DAY level is answered the same way: N is what the day spent plus the
    /// refused run, and an answered raise of the DAY level carries the rest of
    /// the day — the door and the screen read the same raised limit.
    #[test]
    fn a_day_level_answer_raises_the_day_budget_for_the_rest_of_the_day() {
        let (store, task) = store_with_task_in("day-raise", devai_core::types::TaskState::Rework);
        // One run of 1_100 tokens today: the next one is expected to cost 1_100.
        measured_run(&store, task.id, "role-a", 1_000, 100);
        let policy = UsagePolicy {
            budgets: TokenBudgets {
                run: Some(10_000),
                task: None,
                day: Some(1_500),
            },
            ..UsagePolicy::default()
        };
        let refusal = check_budget(&store, task.id, "role-a", &policy, Utc::now())
            .unwrap()
            .expect("the day level refuses");
        assert_eq!(refusal.level, BudgetLevel::Day);
        let stop = task_stop(&refusal, None);
        assert_eq!(
            stop.raise_to, 2_200,
            "N is what the day spent plus the refused run"
        );
        assert!(
            day_gate(&store, &policy, Utc::now()).unwrap().is_some(),
            "the screen paints the exhausted day"
        );

        store
            .record_decision(&budget_decision(
                &task,
                "day",
                Some(stop.raise_to),
                devai_core::types::Verdict::Approved,
            ))
            .unwrap();

        assert_eq!(effective_day_budget(&store, &policy).unwrap(), Some(2_200));
        assert_eq!(
            check_budget(&store, task.id, "role-a", &policy, Utc::now()).unwrap(),
            None,
            "the raised day pays for the refused run"
        );
        assert_eq!(
            day_gate(&store, &policy, Utc::now()).unwrap(),
            None,
            "the door and the screen read the same raised limit"
        );
    }

    /// «Остановиться» raises nothing: the limit stays declared, and the task
    /// stays in the hold the stop put it in — with the human.
    #[test]
    fn a_stop_answer_raises_nothing_and_leaves_the_task_with_the_human() {
        let (store, task) = store_with_task_in("stop-run", devai_core::types::TaskState::Rework);
        measured_run(&store, task.id, "role-a", 900, 100);
        let policy = run_tight();
        let refusal = check_budget(&store, task.id, "role-a", &policy, Utc::now())
            .unwrap()
            .expect("refused");
        let stop = task_stop(&refusal, None);
        let qid = devai_core::types::new_id();
        let process = devai_core::process::Process::factory();
        let m = devai_core::workflow::park_usage_budget(
            &process,
            &task,
            qid,
            &stop,
            "platform",
            Utc::now(),
        )
        .unwrap();
        store.commit(task.lock_version, &m).unwrap();

        store
            .record_decision(&budget_decision(
                &task,
                "run",
                None,
                devai_core::types::Verdict::Rejected,
            ))
            .unwrap();
        let stopped_task = store.get_task(&task.id.to_string()).unwrap();
        let released = devai_core::workflow::answer_usage_budget_stop(
            &process,
            &stopped_task,
            qid,
            &stop,
            "human",
            Utc::now(),
        )
        .unwrap();
        store.commit(stopped_task.lock_version, &released).unwrap();

        assert!(
            store
                .get_task(&task.id.to_string())
                .unwrap()
                .state
                .is_hold(),
            "the task stays with the human"
        );
        assert_eq!(
            effective_run_budget(&store, task.id, &policy).unwrap(),
            Some(500),
            "«остановиться» raises nothing"
        );
        assert!(
            check_budget(&store, task.id, "role-a", &policy, Utc::now())
                .unwrap()
                .is_some()
        );
    }

    /// A store with one draft task on it — the fixture the three checks above
    /// share, so each test states only what it is about.
    fn store_with_task(title: &str) -> (Store, devai_core::types::Task) {
        let dir = std::env::temp_dir().join(format!("devai-usage-x-{}", uuid::Uuid::now_v7()));
        let store = Store::open(&dir).unwrap();
        let task = devai_core::types::Task {
            id: devai_core::types::new_id(),
            project_id: None,
            title: title.into(),
            business_description: String::new(),
            human_name: None,
            state: devai_core::types::TaskState::Draft,
            return_state: None,
            requirements_seq: 0,
            lock_version: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        store.create_task(&task).unwrap();
        (store, task)
    }

    /// One completed MEASURED run of `role` with the given token counts.
    fn measured_run(
        store: &Store,
        task_id: devai_core::types::Id,
        role: &str,
        prompt: i64,
        completion: i64,
    ) -> devai_core::types::RoleExecution {
        let e = open_run(store, task_id, role);
        store
            .finish_execution(
                &e,
                devai_core::types::ExecutionStatus::Completed,
                None,
                None,
                Utc::now(),
            )
            .unwrap();
        store
            .record_execution_usage(&UsageRecord {
                execution_id: e.id,
                task_id,
                role_slug: role.into(),
                run_id: None,
                provider: Some("hermes".into()),
                model: Some("m".into()),
                prompt_tokens: Some(prompt),
                completion_tokens: Some(completion),
                total_tokens: Some(prompt + completion),
                duration_ms: Some(5),
                cost_usd: None,
                measured: true,
                unknown_reason: None,
            })
            .unwrap();
        e
    }

    /// One FAILED run that closed with no report at all.
    fn bare_run(
        store: &Store,
        task_id: devai_core::types::Id,
        role: &str,
    ) -> devai_core::types::RoleExecution {
        let e = open_run(store, task_id, role);
        store
            .finish_execution(
                &e,
                devai_core::types::ExecutionStatus::Failed,
                None,
                Some("boom"),
                Utc::now(),
            )
            .unwrap();
        e
    }

    /// A closed (completed) execution value without touching a store — the
    /// identity a spend record is built from.
    fn closed_execution(
        task_id: devai_core::types::Id,
        role: &str,
    ) -> devai_core::types::RoleExecution {
        devai_core::types::RoleExecution {
            id: devai_core::types::new_id(),
            task_id,
            role_slug: role.into(),
            role_version: 1,
            agent_name: None,
            status: devai_core::types::ExecutionStatus::Completed,
            inputs: Vec::new(),
            summary: None,
            error: None,
            started_at: Utc::now() - chrono::Duration::seconds(5),
            finished_at: Some(Utc::now()),
            workspace_revision: None,
            attempt: 1,
            parent_execution: None,
            failure_class: None,
            owner_pid: None,
            owner_host: None,
            owner_process_start: None,
            bundle: None,
            run_id: None,
        }
    }

    /// Start a RUNNING execution row of `role` on `task_id`.
    fn open_run(
        store: &Store,
        task_id: devai_core::types::Id,
        role: &str,
    ) -> devai_core::types::RoleExecution {
        let e = devai_core::types::RoleExecution {
            id: devai_core::types::new_id(),
            task_id,
            role_slug: role.into(),
            role_version: 1,
            agent_name: None,
            status: devai_core::types::ExecutionStatus::Running,
            inputs: Vec::new(),
            summary: None,
            error: None,
            started_at: Utc::now(),
            finished_at: None,
            workspace_revision: None,
            attempt: 1,
            parent_execution: None,
            failure_class: None,
            owner_pid: None,
            owner_host: None,
            owner_process_start: None,
            bundle: None,
            run_id: None,
        };
        store.start_execution(&e).unwrap();
        e
    }
}
