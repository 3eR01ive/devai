//! Row <-> domain conversions.

use chrono::{DateTime, SecondsFormat, Utc};
use devai_core::types::*;
use rusqlite::Row;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::error::{StoreError, StoreResult};

pub fn ts(t: &Timestamp) -> String {
    t.to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub fn parse_ts(s: String) -> StoreResult<Timestamp> {
    DateTime::parse_from_rfc3339(&s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| StoreError::Corrupt(format!("bad timestamp: {e}")))
}

pub(crate) fn parse_id(s: String) -> StoreResult<Id> {
    Uuid::parse_str(&s).map_err(|e| StoreError::Corrupt(format!("bad uuid `{s}`: {e}")))
}

fn opt_id(s: Option<String>) -> StoreResult<Option<Id>> {
    s.map(|v| parse_id(v)).transpose()
}

fn opt_ts(s: Option<String>) -> StoreResult<Option<Timestamp>> {
    s.map(parse_ts).transpose()
}

pub(crate) fn get<'a, T: rusqlite::types::FromSql>(r: &'a Row, i: usize) -> StoreResult<T> {
    r.get::<usize, T>(i).map_err(|e| match e {
        rusqlite::Error::InvalidColumnType(..) | rusqlite::Error::InvalidQuery => {
            StoreError::Corrupt(format!("column {i}: {e}"))
        }
        other => StoreError::Sql(other),
    })
}

/// Adapts a `StoreResult` row conversion for rusqlite closures.
pub fn r2sql<T>(v: StoreResult<T>) -> rusqlite::Result<T> {
    v.map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

/// Unwraps a query_row(..).optional() whose closure may embed a StoreError.
pub fn unwrap_row<T>(res: Result<Option<T>, rusqlite::Error>) -> StoreResult<Option<T>> {
    match res {
        Ok(o) => Ok(o),
        Err(rusqlite::Error::ToSqlConversionFailure(b)) => match b.downcast::<StoreError>() {
            Ok(e) => Err(*e),
            Err(other) => Err(StoreError::Corrupt(other.to_string())),
        },
        Err(other) => Err(StoreError::Sql(other)),
    }
}

/// A JSON array column read FAIL-LOUD (QA return7 п.(г)): NULL/empty is
/// `[]`, but a non-empty corrupt value is an error — never a silently
/// emptied `depends_on`/`tools`/`repos` list.
fn arr<T: DeserializeOwned>(s: Option<String>) -> StoreResult<Vec<T>> {
    json_array(s.as_deref()).map_err(|e| StoreError::Corrupt(e.to_string()))
}

pub fn enum_col<T: Copy>(
    ty: &'static str,
    s: String,
    f: impl Fn(&str) -> Result<T, devai_core::error::CoreError>,
) -> StoreResult<T> {
    f(&s).map_err(|_| StoreError::Corrupt(format!("bad {ty} variant `{s}`")))
}

fn opt_enum<T: Copy>(
    s: Option<String>,
    ty: &'static str,
    f: impl Fn(&str) -> Result<T, devai_core::error::CoreError>,
) -> StoreResult<Option<T>> {
    s.map(|v| enum_col(ty, v, &f)).transpose()
}

pub fn task_from_row(r: &Row) -> StoreResult<Task> {
    Ok(Task {
        id: parse_id(get(r, 0)?)?,
        project_id: opt_id(get(r, 1)?)?,
        title: get(r, 2)?,
        business_description: get(r, 3)?,
        state: enum_col("TaskState", get(r, 4)?, TaskState::parse)?,
        return_state: opt_enum(get(r, 5)?, "TaskState", TaskState::parse)?,
        requirements_seq: get::<i64>(r, 6)? as u32,
        lock_version: get::<i64>(r, 7)? as u64,
        created_at: parse_ts(get(r, 8)?)?,
        updated_at: parse_ts(get(r, 9)?)?,
        // v9 (REQ-TN-01): the optional human signboard, last column of every
        // explicit task projection.
        human_name: get(r, 10)?,
    })
}

/// One stored `agent_failures` row (task 01a1b60c): the shared 21-column
/// projection of `AgentFailureRow`.
pub fn agent_failure_from_row(r: &Row) -> StoreResult<AgentFailureRow> {
    Ok(AgentFailureRow {
        id: parse_id(get(r, 0)?)?,
        task_id: parse_id(get(r, 1)?)?,
        execution_id: opt_id(get(r, 2)?)?,
        agent_name: get(r, 3)?,
        driver: get(r, 4)?,
        llm_provider: get(r, 5)?,
        model: get(r, 6)?,
        class: get(r, 7)?,
        message: get(r, 8)?,
        exit_code: get(r, 9)?,
        duration_ms: get(r, 10)?,
        tail: get(r, 11)?,
        output_empty: get::<i64>(r, 12)? != 0,
        driver_log_tail: get(r, 13)?,
        driver_log_note: get(r, 14)?,
        basis: get(r, 15)?,
        window_count: get(r, 16)?,
        window_started_at: parse_ts(get(r, 17)?)?,
        first_at: parse_ts(get(r, 18)?)?,
        last_at: parse_ts(get(r, 19)?)?,
        threshold: get(r, 20)?,
        created_at: parse_ts(get(r, 21)?)?,
    })
}

/// One `agent_failure_series` row (task 01a1b60c): the CURRENT consecutive
/// failure counter of one (task, agent) pair.
pub fn agent_failure_series_from_row(r: &Row) -> StoreResult<AgentFailureSeries> {
    Ok(AgentFailureSeries {
        task_id: parse_id(get(r, 0)?)?,
        agent_name: get(r, 1)?,
        consecutive_count: get(r, 2)?,
        first_at: parse_ts(get(r, 3)?)?,
        last_at: parse_ts(get(r, 4)?)?,
        last_class: get(r, 5)?,
        parked_at: opt_ts(get(r, 6)?)?,
    })
}

pub fn project_from_row(r: &Row) -> StoreResult<Project> {
    Ok(Project {
        id: parse_id(get(r, 0)?)?,
        name: get(r, 1)?,
        description: get(r, 2)?,
        repos: arr(get(r, 3)?)?,
        created_at: parse_ts(get(r, 4)?)?,
        updated_at: parse_ts(get(r, 5)?)?,
    })
}

/// A dependency edge row from the shared 14-column projection
/// (`DEPENDENCY_EDGE_SELECT` in lib.rs): edge columns interleaved with the
/// JOINed states/titles of BOTH endpoint tasks plus the v9 fields the
/// signboard rule needs (human name + business description of each end).
/// The `task_display` / `depends_on_display` halves are the ONE REQ-TN-03
/// rule computed on the read plane — consumers render finished signboards
/// (ratified OQ-TN-5: both edge ends carry human names, `id` + title stay
/// the machine-readable traceability). An unknown `kind` literal is a loud
/// read error, never a silently dropped edge.
pub fn dependency_from_row(r: &Row) -> StoreResult<TaskDependency> {
    let task_state: TaskState = enum_col("TaskState", get(r, 2)?, TaskState::parse)?;
    let task_title: String = get(r, 3)?;
    let task_human: Option<String> = get(r, 10)?;
    let task_business: String = get(r, 11)?;
    let depends_on_state: TaskState = enum_col("TaskState", get(r, 5)?, TaskState::parse)?;
    let depends_on_title: String = get(r, 6)?;
    let depends_on_human: Option<String> = get(r, 12)?;
    let depends_on_business: String = get(r, 13)?;
    Ok(TaskDependency {
        id: parse_id(get(r, 0)?)?,
        task_id: parse_id(get(r, 1)?)?,
        task_state,
        task_display: task_display_sign(
            task_state,
            task_human.as_deref(),
            &task_business,
            &task_title,
        ),
        task_title,
        depends_on_id: parse_id(get(r, 4)?)?,
        depends_on_state,
        depends_on_display: task_display_sign(
            depends_on_state,
            depends_on_human.as_deref(),
            &depends_on_business,
            &depends_on_title,
        ),
        depends_on_title,
        kind: enum_col("DependencyKind", get(r, 7)?, DependencyKind::parse)?,
        actor: get(r, 8)?,
        created_at: parse_ts(get(r, 9)?)?,
    })
}

/// The edge tail of the dependency-graph node projection (columns 11..19 —
/// `d.id, d.kind, d.depends_on_id, d.actor, d.created_at, p.state, p.title,
/// p.human_name, p.business_description`; column 10 is the node task's own
/// `human_name`, read by `task_from_row`). `None` is the LEFT JOIN's honest
/// answer for a task with no stored edges: rows written before v4 read as
/// an EMPTY dependency set, never as corrupt (REQ-08 AC2). The endpoint
/// task fields come from the node itself; the signboards are the ONE
/// REQ-TN-03 rule applied on the read plane (see `dependency_from_row`).
pub fn dependency_tail_from_row(r: &Row, task: &Task) -> StoreResult<Option<TaskDependency>> {
    let edge_id: Option<String> = get(r, 11)?;
    let Some(edge_id) = edge_id else {
        return Ok(None);
    };
    let depends_on_state: String = get(r, 16)?;
    let depends_on_state = enum_col("TaskState", depends_on_state, TaskState::parse)?;
    let depends_on_title: String = get(r, 17)?;
    let depends_on_human: Option<String> = get(r, 18)?;
    let depends_on_business: String = get(r, 19)?;
    Ok(Some(TaskDependency {
        id: parse_id(edge_id)?,
        task_id: task.id,
        task_state: task.state,
        task_display: task.display_sign(),
        task_title: task.title.clone(),
        depends_on_id: parse_id(get(r, 13)?)?,
        depends_on_state,
        depends_on_display: task_display_sign(
            depends_on_state,
            depends_on_human.as_deref(),
            &depends_on_business,
            &depends_on_title,
        ),
        depends_on_title,
        kind: enum_col("DependencyKind", get(r, 12)?, DependencyKind::parse)?,
        actor: get(r, 14)?,
        created_at: parse_ts(get(r, 15)?)?,
    }))
}

pub fn artifact_from_row(r: &Row) -> StoreResult<Artifact> {
    let contract: Option<String> = get(r, 10)?;
    let version: Option<i64> = get(r, 11)?;
    Ok(Artifact {
        id: parse_id(get(r, 0)?)?,
        task_id: parse_id(get(r, 1)?)?,
        kind: enum_col("ArtifactKind", get(r, 2)?, ArtifactKind::parse)?,
        name: get(r, 3)?,
        seq: get::<i64>(r, 4)? as u32,
        category: enum_col("DataCategory", get(r, 5)?, DataCategory::parse)?,
        status: enum_col("ArtifactStatus", get(r, 6)?, ArtifactStatus::parse)?,
        sha256: get(r, 7)?,
        size: get::<i64>(r, 8)? as u64,
        media_type: get(r, 9)?,
        contract: match (contract, version) {
            (Some(name), Some(v)) => Some(ContractRef {
                name,
                version: v as u32,
            }),
            _ => None,
        },
        created_by: get(r, 12)?,
        execution_id: opt_id(get(r, 13)?)?,
        depends_on: arr(get(r, 14)?)?,
        created_at: parse_ts(get(r, 15)?)?,
    })
}

pub fn event_from_row(r: &Row) -> StoreResult<WorkflowEvent> {
    Ok(WorkflowEvent {
        id: parse_id(get(r, 0)?)?,
        task_id: opt_id(get(r, 1)?)?,
        kind: get(r, 2)?,
        actor: get(r, 3)?,
        payload: serde_json::from_str(&get::<String>(r, 4)?)
            .map_err(|e| StoreError::Corrupt(format!("bad event payload: {e}")))?,
        created_at: parse_ts(get(r, 5)?)?,
    })
}

pub fn role_from_row(r: &Row) -> StoreResult<RoleDefinition> {
    let c = |s: Option<String>| -> StoreResult<Option<ContractRef>> {
        match s.as_deref() {
            None | Some("") => Ok(None),
            Some(v) => ContractRef::parse(v)
                .map(Some)
                .map_err(|e| StoreError::Corrupt(e.to_string())),
        }
    };
    Ok(RoleDefinition {
        id: parse_id(get(r, 0)?)?,
        slug: get(r, 1)?,
        version: get::<i64>(r, 2)? as u32,
        name: get(r, 3)?,
        purpose: get(r, 4)?,
        instructions: get(r, 5)?,
        tools: arr(get(r, 6)?)?,
        input_contract: c(get(r, 7)?)?,
        output_contract: c(get(r, 8)?)?,
        done_criteria: get(r, 9)?,
        created_at: parse_ts(get(r, 10)?)?,
    })
}

pub fn agent_from_row(r: &Row) -> StoreResult<AgentInstance> {
    Ok(AgentInstance {
        id: parse_id(get(r, 0)?)?,
        name: get(r, 1)?,
        provider: get(r, 2)?,
        model: get(r, 3)?,
        runtime: get(r, 4)?,
        reasoning: get(r, 5)?,
        created_at: parse_ts(get(r, 6)?)?,
        active: get::<i64>(r, 7)? != 0,
    })
}

pub fn execution_from_row(r: &Row) -> StoreResult<RoleExecution> {
    let revision: Option<String> = get(r, 11)?;
    Ok(RoleExecution {
        id: parse_id(get(r, 0)?)?,
        task_id: parse_id(get(r, 1)?)?,
        role_slug: get(r, 2)?,
        role_version: get::<i64>(r, 3)? as u32,
        agent_name: get(r, 4)?,
        status: enum_col("ExecutionStatus", get(r, 5)?, ExecutionStatus::parse)?,
        inputs: arr(get(r, 6)?)?,
        summary: get(r, 7)?,
        error: get(r, 8)?,
        started_at: parse_ts(get(r, 9)?)?,
        finished_at: opt_ts(get(r, 10)?)?,
        // Pre-v2 rows carry NULL: the revision is absent, never guessed.
        workspace_revision: revision
            .as_deref()
            .map(|s| {
                serde_json::from_str::<WorkspaceRevision>(s)
                    .map_err(|e| StoreError::Corrupt(format!("bad workspace_revision: {e}")))
            })
            .transpose()?,
        // Pre-v5 rows read as their single attempt (DEFAULT 1) with no loop
        // lineage and no recorded failure class — never guessed (REQ-FG-01).
        attempt: get::<i64>(r, 12)? as u32,
        parent_execution: opt_id(get(r, 13)?)?,
        failure_class: get(r, 14)?,
        // Pre-v7 rows keep NULL owner columns: «owner unknown», a triage
        // signal — never coerced into «owner dead» (REQ-SW-03 AC2, REQ-SW-04
        // AC3). The liveness question is answered by the reader, not here.
        owner_pid: get(r, 15)?,
        owner_host: get(r, 16)?,
        owner_process_start: get(r, 17)?,
        // The v11 run stamp: NULL columns read as «связка не записана» —
        // never as an empty identity and never re-derived from the agent
        // name (REQ-MS-05).
        bundle: bundle_stamp(
            get::<Option<String>>(r, 18)?,
            get::<Option<String>>(r, 19)?,
            get::<Option<String>>(r, 20)?,
            get::<Option<String>>(r, 21)?,
        ),
        // Pre-v14 rows carry NULL: no run identity, never a guessed one.
        run_id: opt_id(get(r, 22)?)?,
    })
}

/// A stamp exists only when the driver column does: the four columns are
/// written together by the platform, so a NULL driver is the pre-v11 row.
fn bundle_stamp(
    driver: Option<String>,
    llm_provider: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
) -> Option<devai_core::types::ExecutionBundle> {
    driver.map(|driver| devai_core::types::ExecutionBundle {
        driver,
        llm_provider: llm_provider.unwrap_or_default(),
        model: model.unwrap_or_default(),
        reasoning: reasoning.unwrap_or_default(),
    })
}

pub fn decision_from_row(r: &Row) -> StoreResult<Decision> {
    Ok(Decision {
        id: parse_id(get(r, 0)?)?,
        task_id: parse_id(get(r, 1)?)?,
        kind: get(r, 2)?,
        verdict: enum_col("Verdict", get(r, 3)?, Verdict::parse)?,
        actor: get(r, 4)?,
        rationale: get(r, 5)?,
        refs: arr(get(r, 6)?)?,
        created_at: parse_ts(get(r, 7)?)?,
        payload: match get::<Option<String>>(r, 8)? {
            Some(text) => serde_json::from_str(&text).map_err(|e| {
                crate::error::StoreError::Corrupt(format!("decision payload is not JSON: {e}"))
            })?,
            None => serde_json::Value::Null,
        },
    })
}

pub fn question_from_row(r: &Row) -> StoreResult<Question> {
    Ok(Question {
        id: parse_id(get(r, 0)?)?,
        task_id: parse_id(get(r, 1)?)?,
        execution_id: opt_id(get(r, 2)?)?,
        text: get(r, 3)?,
        context: get(r, 4)?,
        options: arr(get(r, 5)?)?,
        blocking: get::<i64>(r, 6)? != 0,
        status: enum_col("QuestionStatus", get(r, 7)?, QuestionStatus::parse)?,
        answer: get(r, 8)?,
        answered_by: get(r, 9)?,
        answered_at: opt_ts(get(r, 10)?)?,
        created_at: parse_ts(get(r, 11)?)?,
    })
}

// ---------------------------------------------------------------------------
// Merge runs (task 01a1a40a) — the platform-level integration process.
// ---------------------------------------------------------------------------

/// The SELECT column list of [`merge_run_from_row`], in ONE place so the
/// reader and every query cannot drift.
pub const DECISION_COLUMNS: &str =
    "id,task_id,kind,verdict,actor,rationale,refs,created_at,payload";

pub const MERGE_RUN_COLUMNS: &str = "id,repo,base_ref,base_head,preview_branch,preview_dir,status,checks,report,signature_actor,signature_rationale,signed_base_head,signed_preview_head,signed_cases,created_at,prepared_at,signed_at,applied_at";

fn json_array_or_default<T: DeserializeOwned>(s: Option<String>) -> StoreResult<Vec<T>> {
    match s {
        Some(text) if !text.trim().is_empty() => serde_json::from_str(&text)
            .map_err(|e| StoreError::Corrupt(format!("merge run JSON column: {e}"))),
        _ => Ok(Vec::new()),
    }
}

pub fn merge_run_from_row(r: &Row) -> StoreResult<MergeRun> {
    Ok(MergeRun {
        id: parse_id(get(r, 0)?)?,
        repo: get(r, 1)?,
        base_ref: get(r, 2)?,
        base_head: get(r, 3)?,
        preview_branch: get(r, 4)?,
        preview_dir: get(r, 5)?,
        status: get(r, 6)?,
        checks: json_array_or_default(get(r, 7)?)?,
        report: match get::<Option<String>>(r, 8)? {
            Some(text) if !text.trim().is_empty() => serde_json::from_str(&text)
                .map_err(|e| StoreError::Corrupt(format!("merge run report: {e}")))?,
            _ => serde_json::Value::Null,
        },
        signature_actor: get(r, 9)?,
        signature_rationale: get(r, 10)?,
        signed_base_head: get(r, 11)?,
        signed_preview_head: get(r, 12)?,
        signed_cases: json_array_or_default(get(r, 13)?)?,
        created_at: parse_ts(get(r, 14)?)?,
        prepared_at: opt_ts(get(r, 15)?)?,
        signed_at: opt_ts(get(r, 16)?)?,
        applied_at: opt_ts(get(r, 17)?)?,
    })
}

pub const MERGE_ITEM_COLUMNS: &str = "run_id,task_id,ord,name,branch,start_point,status,class,template,explanation,diagnosis,into_before,into_after,commit_sha";

pub fn merge_item_from_row(r: &Row) -> StoreResult<MergeRunItem> {
    Ok(MergeRunItem {
        run_id: parse_id(get(r, 0)?)?,
        task_id: parse_id(get(r, 1)?)?,
        ord: get::<i64>(r, 2)? as u32,
        name: get(r, 3)?,
        branch: get(r, 4)?,
        start_point: get(r, 5)?,
        status: get(r, 6)?,
        class: get(r, 7)?,
        template: get(r, 8)?,
        explanation: get(r, 9)?,
        diagnosis: match get::<Option<String>>(r, 10)? {
            Some(text) if !text.trim().is_empty() => serde_json::from_str(&text)
                .map_err(|e| StoreError::Corrupt(format!("merge item diagnosis: {e}")))?,
            _ => serde_json::Value::Null,
        },
        into_before: get(r, 11)?,
        into_after: get(r, 12)?,
        commit: get(r, 13)?,
    })
}

pub const MERGE_QUESTION_COLUMNS: &str =
    "id,run_id,task_id,text,context,options,status,answer,answered_by,answered_at,created_at";

pub fn merge_question_from_row(r: &Row) -> StoreResult<MergeRunQuestion> {
    Ok(MergeRunQuestion {
        id: parse_id(get(r, 0)?)?,
        run_id: parse_id(get(r, 1)?)?,
        task_id: opt_id(get(r, 2)?)?,
        text: get(r, 3)?,
        context: get(r, 4)?,
        options: arr(get(r, 5)?)?,
        status: get(r, 6)?,
        answer: get(r, 7)?,
        answered_by: get(r, 8)?,
        answered_at: opt_ts(get(r, 9)?)?,
        created_at: parse_ts(get(r, 10)?)?,
    })
}
