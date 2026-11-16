//! The server's operation door: ONE place that turns `(operation name, JSON
//! args)` into a call on the platform API. This is the only mapping from a
//! published name to working code in the whole system — the clients name an
//! operation and send its input; they hold no table (REQ-SRV-05 AC3), and the
//! class that decides whether a write is allowed is read from the registry,
//! never from the caller (REQ-SRV-04 AC5).
//!
//! Every arm answers with the operation's OWN output type serialized to JSON
//! (`serde_json::to_value`), so the wire shape and the published shape cannot
//! drift: the OpenAPI document is generated from the same registry table that
//! this match implements.

use std::path::{Path, PathBuf};

use devai_api::{
    AdvanceReq, AgentAddReq, Api, ApiError, ApiResult, AskReq, ContractAddReq, DependReq,
    ExecStartReq, Homes, MergeRecordReq, ProfileRatifyReq, ProfileRevokeReq, ProjectAddReq,
    PublishReq, ReviseReq, RunReq, TaskCreateReq, TaskProjectSetReq, TaskRenameReq,
};
use devai_core::types::Verdict;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Why a call did not produce a value. The distinction is the wire contract:
/// an unknown name is NOT the same fact as a domain refusal, and a read-only
/// server says so instead of pretending the operation does not exist.
#[derive(Debug)]
pub enum Failure {
    /// Not in the published registry at all.
    Unknown,
    /// Published, and this server build has no route for it (honest gap).
    NotImplemented,
    /// The server was started read-only and the operation writes.
    ReadOnly { class: &'static str },
    /// The operation ran and refused (or failed) — the platform's own error.
    Api(ApiError),
}

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Failure {
        Failure::Api(e)
    }
}

fn to_value<T: serde::Serialize>(v: T) -> Result<Value, Failure> {
    serde_json::to_value(v)
        .map_err(|e| Failure::Api(ApiError::from_server("bad_response", e.to_string())))
}

fn missing(key: &str) -> ApiError {
    ApiError::from_server(
        "invalid_input",
        format!("в вызове операции нет обязательного поля `{key}`"),
    )
}

fn s(args: &Value, key: &str) -> ApiResult<String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .ok_or_else(|| missing(key))
}

fn opt_s(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn flag(args: &Value, key: &str) -> bool {
    args.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn opt_u32(args: &Value, key: &str) -> Option<u32> {
    args.get(key)
        .and_then(|v| v.as_u64())
        .and_then(|n| u32::try_from(n).ok())
}

fn u32v(args: &Value, key: &str) -> ApiResult<u32> {
    opt_u32(args, key).ok_or_else(|| missing(key))
}

fn opt_usize(args: &Value, key: &str) -> Option<usize> {
    args.get(key).and_then(|v| v.as_u64()).map(|n| n as usize)
}

/// The whole args object IS the request shape (the client sent `json!(req)`).
fn req<T: DeserializeOwned>(args: &Value) -> ApiResult<T> {
    serde_json::from_value(args.clone()).map_err(|e| {
        ApiError::from_server("invalid_input", format!("вход операции не разобрался: {e}"))
    })
}

fn path_of(args: &Value, key: &str) -> ApiResult<PathBuf> {
    Ok(PathBuf::from(s(args, key)?))
}

/// Run one operation. `class` is already authorised by the caller (the server
/// checks the registry class before it gets here).
pub fn call(api: &Api, homes: &mut Homes, name: &str, args: &Value) -> Result<Value, Failure> {
    match name {
        // ---- registry / self-description ------------------------------
        "api.registry" => to_value(devai_api::publication()),

        // ---- projects -------------------------------------------------
        "project.add" => to_value(api.project_add(req::<ProjectAddReq>(args)?)?),
        "project.list" => to_value(api.project_list()?),
        "project.get" => to_value(api.project_get(&s(args, "id_or_name")?)?),

        // ---- tasks: reads ---------------------------------------------
        "task.list" => to_value(api.task_list()?),
        "task.get" => to_value(api.task_get(&s(args, "id_prefix")?)?),
        "task.status" => to_value(api.task_status(&s(args, "id_prefix")?)?),
        "task.signature" => to_value(api.task_signature(&s(args, "id_prefix")?)?),
        "task.progress" => to_value(api.task_progress(&s(args, "id_prefix")?)?),
        "task.active" => to_value(api.task_active()?),
        "task.report" => to_value(api.task_report(&s(args, "id_prefix")?)?),
        "task.usage" => to_value(api.task_usage(&s(args, "id_prefix")?)?),
        "task.events" => {
            to_value(api.task_events(&s(args, "id_prefix")?, opt_usize(args, "limit"))?)
        }
        "task.decisions" => to_value(api.task_decisions(&s(args, "id_prefix")?)?),
        "task.dependencies" => to_value(api.task_dependencies(&s(args, "id_prefix")?)?),
        "task.epics" => to_value(api.task_epics()?),
        "task.graph" => to_value(api.task_graph()?),
        "task.workspace_changes" => to_value(api.task_workspace_changes(&s(args, "id_prefix")?)?),
        "task.workspace_diff" => {
            to_value(api.task_workspace_diff(&s(args, "id_prefix")?, &s(args, "path")?)?)
        }
        "task.workspace_diff_full" => {
            to_value(api.task_workspace_diff_full(&s(args, "id_prefix")?, &s(args, "path")?)?)
        }
        "task.workspace_live" => to_value(api.workspace_live(&s(args, "id_prefix")?)?),
        "task.workspace_live_diff" => {
            to_value(api.workspace_live_diff(&s(args, "id_prefix")?, &s(args, "path")?)?)
        }

        // ---- tasks: mutations -----------------------------------------
        "task.create" => to_value(api.task_create(req::<TaskCreateReq>(args)?)?),
        "task.start" => to_value(api.task_start(&s(args, "id_prefix")?)?),
        "task.revise" => to_value(api.task_revise(req::<ReviseReq>(args)?)?),
        "task.review" => to_value(api.task_review(
            &s(args, "id_prefix")?,
            req::<Verdict>(args.get("verdict").ok_or_else(|| missing("verdict"))?)?,
            opt_s(args, "summary"),
        )?),
        "task.approve" => {
            to_value(api.task_approve(&s(args, "id_prefix")?, opt_s(args, "rationale"))?)
        }
        "task.reject" => {
            to_value(api.task_reject(&s(args, "id_prefix")?, opt_s(args, "rationale"))?)
        }
        "task.accept" => {
            to_value(api.task_accept(&s(args, "id_prefix")?, opt_s(args, "rationale"))?)
        }
        "task.return" => {
            to_value(api.task_return(&s(args, "id_prefix")?, opt_s(args, "rationale"))?)
        }
        "task.pause" => to_value(api.task_pause(&s(args, "id_prefix")?, opt_s(args, "reason"))?),
        "task.resume" => to_value(api.task_resume(&s(args, "id_prefix")?)?),
        "task.block" => to_value(api.task_block(&s(args, "id_prefix")?, opt_s(args, "reason"))?),
        "task.cancel" => to_value(api.task_cancel(&s(args, "id_prefix")?, opt_s(args, "reason"))?),
        "task.fail" => to_value(api.task_fail(&s(args, "id_prefix")?, opt_s(args, "reason"))?),
        "task.rewind" => to_value(api.task_rewind(
            &s(args, "id_prefix")?,
            &s(args, "to")?,
            &s(args, "reason")?,
        )?),
        "task.restate" => to_value(api.task_restate(
            &s(args, "id_prefix")?,
            opt_s(args, "title"),
            opt_s(args, "description"),
            &s(args, "reason")?,
        )?),
        "task.rename" => to_value(api.task_rename(req::<TaskRenameReq>(args)?)?),
        "task.depend" => to_value(api.task_depend(req::<DependReq>(args)?)?),
        "task.unlink" => to_value(api.task_unlink(req::<DependReq>(args)?)?),
        "task.override" => to_value(
            api.task_override(
                &s(args, "id_prefix")?,
                args.get("blockers")
                    .and_then(|v| v.as_array())
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                opt_s(args, "rationale"),
            )?,
        ),
        "task.merge" => to_value(api.task_merge_record(req::<MergeRecordReq>(args)?)?),
        "task.ratify_empty_rework" => to_value(
            api.task_ratify_empty_rework(&s(args, "id_prefix")?, opt_s(args, "rationale"))?,
        ),
        "task.project.set" => to_value(api.task_project_set(req::<TaskProjectSetReq>(args)?)?),
        "task.project.backfill" => to_value(api.task_project_backfill(&s(args, "id_or_name")?)?),
        // The run belongs to the server (REQ-SRV-07): the API's async launch
        // hands back the handle, the detached runner it spawns is a child of
        // THIS process, and a closing client never takes it down.
        "task.run" => to_value(api.task_run(req::<RunReq>(args)?)?),

        // ---- artifacts ------------------------------------------------
        "artifact.list" => to_value(api.artifact_list(&s(args, "id_prefix")?)?),
        "artifact.cat" => to_value(api.artifact_bytes(&s(args, "artifact_id")?)?),
        "artifact.cat_text" => to_value(api.artifact_text(&s(args, "artifact_id")?)?),
        "artifact.publish" => to_value(api.artifact_publish(req::<PublishReq>(args)?)?),
        "artifact.publish_row" => to_value(api.artifact_publish_row(req::<PublishReq>(args)?)?),
        "artifact.advance" => to_value(api.artifact_advance(req::<AdvanceReq>(args)?)?),

        // ---- questions -------------------------------------------------
        "question.ask" => to_value(api.question_ask(req::<AskReq>(args)?)?),
        "question.answer" => {
            to_value(api.question_answer(&s(args, "question_id")?, &s(args, "text")?)?)
        }
        "question.list" => to_value(api.question_list(&s(args, "id_prefix")?)?),

        // ---- roles / agents / contracts --------------------------------
        "role.add" => to_value(api.role_add(req::<devai_core::types::RoleDefinition>(args)?)?),
        "role.list" => to_value(api.role_list()?),
        "role.get" => to_value(api.role_get(&s(args, "slug")?)?),
        "agent.add" => to_value(api.agent_add(req::<AgentAddReq>(args)?)?),
        "agent.list" => to_value(api.agent_list()?),
        "agent.status" => to_value(api.agent_status_list()?),
        "contract.add" => to_value(api.contract_add(req::<ContractAddReq>(args)?)?),
        "contract.get" => to_value(api.contract_get(&s(args, "name")?, u32v(args, "version")?)?),

        // ---- executions ------------------------------------------------
        "exec.start" => to_value(api.exec_start(req::<ExecStartReq>(args)?)?),
        "exec.finish" => to_value(api.exec_finish(&s(args, "exec_id")?, opt_s(args, "summary"))?),
        "exec.fail" => to_value(api.exec_fail(&s(args, "exec_id")?, &s(args, "error")?)?),
        "exec.cancel" => to_value(api.exec_cancel(
            &s(args, "exec_id")?,
            args.get("reason").and_then(|v| v.as_str()),
        )?),
        "exec.list" => to_value(api.exec_list(args.get("task").and_then(|v| v.as_str()))?),
        "exec.get" => to_value(api.exec_get(&s(args, "exec_id")?)?),
        "exec.liveness" => to_value(api.exec_liveness(&s(args, "exec_id")?)?),
        "exec.reap" => to_value(api.exec_reap(args.get("task").and_then(|v| v.as_str()))?),
        "exec.transcript" => {
            to_value(api.exec_transcript(&s(args, "id_prefix")?, &s(args, "execution")?)?)
        }

        // ---- usage / inbox / evaluation / sources ----------------------
        "usage.summary" => to_value(api.usage_summary(
            &s(args, "period")?,
            &s(args, "group_by")?,
            args.get("task").and_then(|v| v.as_str()),
        )?),
        "usage.overview" => to_value(api.usage_overview()?),
        "inbox.snapshot" => to_value(api.inbox_snapshot()?),
        "eval.rules" => to_value(api.evaluation_rules()?),
        "source.slice" => to_value(api.source_slice(
            &s(args, "id_prefix")?,
            &s(args, "rev")?,
            &s(args, "path")?,
            u32v(args, "from")?,
            u32v(args, "to")?,
        )?),

        // ---- model bundles ---------------------------------------------
        "model.snapshot" => to_value(api.model_snapshot()?),
        "model.probe" => to_value(api.model_probe(&s(args, "bundle_id")?)?),
        "model.switch" => to_value(api.model_switch(&s(args, "bundle_id")?, &s(args, "reason")?)?),
        "model.bundle_handle" => to_value(api.model_bundle_handle(&s(args, "label")?)),
        "model.bundle_check" => {
            to_value(api.model_bundle_check(&req::<devai_api::BundleFormInput>(args)?)?)
        }
        "model.bundle_create" => {
            to_value(api.model_bundle_create(&req::<devai_api::BundleFormInput>(args)?)?)
        }
        "model.bundle_update" => {
            to_value(api.model_bundle_update(&req::<devai_api::BundleFormInput>(args)?)?)
        }
        "model.bundle_delete" => {
            to_value(api.model_bundle_delete(&s(args, "bundle_id")?, &s(args, "file_revision")?)?)
        }

        // ---- project rules ---------------------------------------------
        "profile.state" => to_value(api.profile_state(&s(args, "project_id_or_name")?)?),
        "profile.ratify" => to_value(api.profile_ratify(req::<ProfileRatifyReq>(args)?)?),
        "profile.revoke" => to_value(api.profile_revoke(req::<ProfileRevokeReq>(args)?)?),

        // ---- export / import -------------------------------------------
        "export.bundle" => {
            to_value(api.export_bundle(&s(args, "id_prefix")?, &path_of(args, "out_dir")?)?)
        }
        "import.bundle" => to_value(api.import_bundle(&path_of(args, "dir")?)?),

        // ---- homes registry (platform data, REQ-HOME-05) ----------------
        "home.list" => to_value(homes.records()?),
        "home.projects_all" => {
            to_value(homes.projects_all(args.get("home").and_then(|v| v.as_str()))?)
        }
        "home.tasks_all" => to_value(homes.tasks_all(args.get("home").and_then(|v| v.as_str()))?),
        "home.add" => to_value(homes.add(Path::new(&s(args, "path")?))?),
        "home.set_enabled" => {
            to_value(homes.set_enabled(&s(args, "path")?, flag(args, "enabled"))?)
        }

        _ => Err(Failure::NotImplemented),
    }
}
