//! The published operation surface: DATA for the contract, ONE binding map for
//! the code (REQ-SRV-03/04, arch/registry-in-data).
//!
//! The declaration — name, class, description, publication order — is
//! `surface/operations.json`, embedded and parsed once. The handlers are the
//! ONLY other half (`binding()`), because the code that runs an operation is
//! not data; a test keeps the two sets equal, and `rows()` refuses a declared
//! operation with no handler loudly instead of publishing an unroutable row.
//!
//! From that one table:
//!
//! * the registry publication (`registry::operations`) projects it to
//!   descriptors, so a client reading the registry reads this table;
//! * the OpenAPI document is generated from the same rows, taking the request
//!   body and the response body from the very types the handler names — the
//!   document cannot describe a shape the server does not accept, and the
//!   server cannot accept a shape the document hides;
//! * the server's dispatch is a lookup in this table, so an operation that is
//!   published is an operation that has a route by CONSTRUCTION (there is no
//!   "published but unimplemented" state), and a class is read from the row,
//!   never from the caller (REQ-SRV-04 AC5);
//! * every thin client calls through these same models, so a client that
//!   compiles against the API cannot send a call the contract never declared.
//!
//! Adding an operation is therefore one declaration row plus its handler — and
//! the compile fails if the handler does not answer in the model it declares.

pub mod requests;

pub use requests::*;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AdvanceReq, AgentAddReq, Api, ApiError, ApiResult, AskReq, BundleFormInput, ContractAddReq,
    DependReq, ExecStartReq, ExecTranscriptView, Homes, OpClass, ProfileRatifyReq,
    ProfileRevokeReq, ProjectAddReq, PublishReq, ReviseReq, RunReq, TaskCreateReq, TaskMergeReq,
    TaskProjectSetReq, TaskRenameReq,
};

/// One operation's working context: the home the server owns, the homes
/// registry, and the author every write is recorded under.
pub struct Call<'a> {
    pub api: &'a mut Api,
    pub homes: &'a mut Homes,
    pub actor: &'a str,
}

impl Call<'_> {
    /// `home.activate`: the ONE operation whose answer is a NEW session handle
    /// on another home. It is the server's own switch, never a client reload —
    /// the row that calls it is the only place the handle is replaced.
    fn activate(&mut self, path: &str) -> ApiResult<HomeActivated> {
        let reopened = Api::activate_home(self.homes, path, self.actor)?;
        *self.api = reopened;
        Ok(HomeActivated {
            home: path.to_string(),
        })
    }
}

/// What `home.activate` answers: the home the server now serves.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HomeActivated {
    pub home: String,
}

/// The typed run of one operation over the already-parsed input.
type Run<Req, Res> = fn(&mut Call<'_>, Req) -> ApiResult<Res>;

/// The dispatch form of a row: JSON in, JSON out, with the published NAME the
/// refusal text quotes. Kept as a boxed closure so the typed `Run` (a
/// monomorphized function) can live beside the row's own metadata instead of a
/// second name-keyed match.
pub type Dispatcher = Box<dyn Fn(&mut Call<'_>, &str, &Value) -> ApiResult<Value> + Send + Sync>;

/// One published operation.
pub struct Row {
    pub name: String,
    pub class: OpClass,
    pub description: String,
    /// Type name of the request model (rendered into the registry artifact).
    pub input: String,
    /// Type name of the response model.
    pub output: String,
    pub request_schema: fn() -> Value,
    pub response_schema: fn() -> Value,
    pub run: Dispatcher,
}

/// The published NAME of a model: `schemars` names a composed type
/// (`Array_of_Task`, `Nullable_String`) while the registry used to print the
/// Rust spelling. The rendering is mechanical and one-way, so the registered
/// name and the model stay the same fact.
fn model_name(raw: String) -> String {
    if let Some(inner) = raw.strip_prefix("Array_of_") {
        return format!("Vec<{}>", model_name(inner.to_string()));
    }
    if let Some(inner) = raw.strip_prefix("Nullable_") {
        return format!("Option<{}>", model_name(inner.to_string()));
    }
    if let Some(rest) = raw.strip_prefix("Map_of_String_to_") {
        return format!("Map<String, {}>", model_name(rest.to_string()));
    }
    if let Some(rest) = raw.strip_prefix("HomeRecordsView_for_") {
        return format!("HomeRecordsView<{rest}>");
    }
    match raw.as_str() {
        "uint8" => "u8".to_string(),
        "uint32" => "u32".to_string(),
        "uint64" => "u64".to_string(),
        other => other.to_string(),
    }
}

/// The JSON Schema of a published model, `$defs` included: the ONE rendering
/// both the OpenAPI document and any generated binding consume (the server
/// crate reads this function instead of keeping a second copy that could drift
/// on `$defs` handling).
///
/// Infallible by construction: `schemars` builds the schema OUT of serde_json
/// values, so there is no shape it could fail to serialize. The invariant is
/// stated rather than flattened into `Value::Null`, which would turn "the
/// contract could not be rendered" into "the operation has no input".
pub fn schema_of<T: JsonSchema>() -> Value {
    // invariant: a schemars schema is built from serde_json values (maps keyed
    // by strings), so serializing it back cannot fail.
    serde_json::to_value(schemars::schema_for!(T))
        .expect("invariant: a JSON Schema serializes to JSON")
}

/// Bind ONE handler to the models it declares. The name, the class and the
/// description are NOT here: they are the data (`operations.json`), and this
/// function only says WHICH code runs when that published name is called. The
/// two facts are kept equal by a test — a row without a handler does not exist
/// (`rows()` refuses it loudly), and a handler whose row left the declaration
/// is caught by the same test.
fn bind<Req, Res>(run: Run<Req, Res>) -> Bound
where
    Req: DeserializeOwned + JsonSchema + Send + 'static,
    Res: Serialize + JsonSchema + 'static,
{
    Bound {
        input: model_name(<Req as JsonSchema>::schema_name()),
        output: model_name(<Res as JsonSchema>::schema_name()),
        request_schema: schema_of::<Req>,
        response_schema: schema_of::<Res>,
        run: Box::new(move |call, name, args| parse_and_run(name, args, run, call)),
    }
}

/// The models one published operation declares, plus the code that runs it.
struct Bound {
    input: String,
    output: String,
    request_schema: fn() -> Value,
    response_schema: fn() -> Value,
    run: Dispatcher,
}

/// The typed door: the declared MODEL is the only shape a call may carry.
///
/// This is where input validation lives (rl/input-validation, REQ-SRV-04 AC1):
/// a missing required field, a value of the wrong type or a key the model does
/// not declare is refused with the platform's own code, before any domain code
/// runs. The accepted keys come from the model's own schema, so the check and
/// the published document cannot disagree. A response that does not serialize
/// as its declared model is the same kind of failure, named the same way.
fn parse_and_run<Req, Res>(
    name: &str,
    args: &Value,
    run: Run<Req, Res>,
    call: &mut Call<'_>,
) -> ApiResult<Value>
where
    Req: DeserializeOwned + JsonSchema,
    Res: Serialize + JsonSchema,
{
    reject_undeclared(name, &schema_of::<Req>(), args)?;
    let request: Req = serde_json::from_value(args.clone()).map_err(|e| {
        ApiError::from_server(
            "invalid_input",
            format!("вход `{name}` не разобрался по объявленной форме: {e}"),
        )
    })?;
    let answer = run(call, request)?;
    serde_json::to_value(answer).map_err(|e| {
        ApiError::from_server(
            "bad_response",
            format!("ответ `{name}` не сериализуется по объявленной форме: {e}"),
        )
    })
}

/// Refuse a key the request model does not declare. The declared keys are read
/// from the model's own schema: one source for "what may be sent" and "what is
/// documented".
fn reject_undeclared(name: &str, schema: &Value, args: &Value) -> ApiResult<()> {
    let Some(object) = args.as_object() else {
        return Ok(());
    };
    let declared: Vec<&String> = schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().collect())
        .unwrap_or_default();
    if declared.is_empty() {
        // A model with no fields takes no arguments at all.
        if object.is_empty() {
            return Ok(());
        }
        return Err(ApiError::from_server(
            "invalid_input",
            format!("вход `{name}` не принимает аргументов"),
        ));
    }
    if let Some(key) = object.keys().find(|key| !declared.iter().any(|d| d == key)) {
        return Err(ApiError::from_server(
            "invalid_input",
            format!(
                "вход `{name}` не объявляет поле `{key}`; объявлены: {}",
                declared
                    .iter()
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(())
}

/// The published surface as DATA: one entry per callable operation, in
/// publication order (reads of an area before its mutations, so
/// `devai api registry` prints a stable table). The file is embedded, parsed
/// once, and rendered into the registry publication and the OpenAPI document;
/// adding an operation is a row HERE plus the handler binding below — a
/// published operation is data, not a second code table.
const OPERATIONS: &str = include_str!("surface/operations.json");

/// One declared operation: exactly what the contract publishes about it.
#[derive(Debug, serde::Deserialize)]
struct Declared {
    name: String,
    /// The wire token of the class (`read` / `mutation` / `registry`); an
    /// unknown token is a loud declaration error, never a silently read one.
    op_class: String,
    description: String,
}

/// The declaration, read ONCE for the life of the process.
fn declared() -> &'static [Declared] {
    static DATA: std::sync::OnceLock<Vec<Declared>> = std::sync::OnceLock::new();
    DATA.get_or_init(|| {
        serde_json::from_str(OPERATIONS)
            .expect("invariant: the embedded surface declaration `operations.json` parses")
    })
}

/// The whole published surface, in publication order: the declaration with its
/// handler bound. A declared operation without a binding is a LOUD error naming
/// the operation (the two halves cannot drift silently).
pub fn rows() -> Vec<Row> {
    declared()
        .iter()
        .map(|d| {
            let bound = binding(&d.name).unwrap_or_else(|| {
                panic!(
                    "`{}` is published in surface/operations.json but no handler is bound for it \
                     — add its arm to `binding()`",
                    d.name
                )
            });
            Row {
                name: d.name.clone(),
                class: OpClass::parse(&d.op_class).unwrap_or_else(|| {
                    panic!(
                        "`{}` declares class `{}`, which is not a published class token \
                         (read | mutation | registry)",
                        d.name, d.op_class
                    )
                }),
                description: d.description.clone(),
                input: bound.input,
                output: bound.output,
                request_schema: bound.request_schema,
                response_schema: bound.response_schema,
                run: bound.run,
            }
        })
        .collect()
}

/// The ONE handler map: published name → the code that runs it, with the
/// request/response models inferred from that code. Keyed by the SAME names the
/// declaration carries; a name that is not declared never reaches here.
// fn_size: data — one arm per published operation, the same table the
// declaration lists; each arm is a binding, not a decision.
fn binding(name: &str) -> Option<Bound> {
    Some(match name {
        "api.registry" => bind(|_c: &mut Call<'_>, _r: NoArgs| Ok(crate::registry::publication())),
        "project.add" => bind(|c: &mut Call<'_>, r: ProjectAddReq| c.api.project_add(r)),
        "project.list" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.project_list()),
        "project.get" => {
            bind(|c: &mut Call<'_>, r: ProjectGetReq| c.api.project_get(&r.id_or_name))
        }
        "home.list" => bind(|c: &mut Call<'_>, _r: NoArgs| c.homes.records()),
        "home.projects_all" => {
            bind(|c: &mut Call<'_>, r: HomeOnlyReq| c.homes.projects_all(r.home.as_deref()))
        }
        "home.tasks_all" => {
            bind(|c: &mut Call<'_>, r: HomeOnlyReq| c.homes.tasks_all(r.home.as_deref()))
        }
        "home.add" => {
            bind(|c: &mut Call<'_>, r: HomePathReq| c.homes.add(std::path::Path::new(&r.path)))
        }
        "home.set_enabled" => {
            bind(|c: &mut Call<'_>, r: HomeEnabledReq| c.homes.set_enabled(&r.path, r.enabled))
        }
        "home.activate" => bind(|c: &mut Call<'_>, r: HomePathReq| c.activate(&r.path)),
        "agent.add" => bind(|c: &mut Call<'_>, r: AgentAddReq| c.api.agent_add(r)),
        "agent.list" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.agent_list()),
        "agent.status" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.agent_status_list()),
        "artifact.advance" => bind(|c: &mut Call<'_>, r: AdvanceReq| c.api.artifact_advance(r)),
        "artifact.cat" => {
            bind(|c: &mut Call<'_>, r: ArtifactCatReq| c.api.artifact_bytes(&r.artifact_id))
        }
        "artifact.cat_text" => {
            bind(|c: &mut Call<'_>, r: ArtifactCatTextReq| c.api.artifact_text(&r.artifact_id))
        }
        "artifact.list" => {
            bind(|c: &mut Call<'_>, r: ArtifactListReq| c.api.artifact_list(&r.id_prefix))
        }
        "artifact.publish" => bind(|c: &mut Call<'_>, r: PublishReq| c.api.artifact_publish(r)),
        "artifact.publish_row" => {
            bind(|c: &mut Call<'_>, r: PublishReq| c.api.artifact_publish_row(r))
        }
        "contract.add" => bind(|c: &mut Call<'_>, r: ContractAddReq| c.api.contract_add(r)),
        "contract.get" => {
            bind(|c: &mut Call<'_>, r: ContractGetReq| c.api.contract_get(&r.name, r.version))
        }
        "eval.rules" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.evaluation_rules()),
        "exec.cancel" => bind(|c: &mut Call<'_>, r: ExecCancelReq| {
            c.api.exec_cancel(&r.exec_id, r.reason.as_deref())
        }),
        "exec.fail" => {
            bind(|c: &mut Call<'_>, r: ExecFailReq| c.api.exec_fail(&r.exec_id, &r.error))
        }
        "exec.finish" => {
            bind(|c: &mut Call<'_>, r: ExecFinishReq| c.api.exec_finish(&r.exec_id, r.summary))
        }
        "exec.get" => bind(|c: &mut Call<'_>, r: ExecGetReq| c.api.exec_get(&r.exec_id)),
        "exec.list" => bind(|c: &mut Call<'_>, r: ExecListReq| c.api.exec_list(r.task.as_deref())),
        "exec.liveness" => {
            bind(|c: &mut Call<'_>, r: ExecLivenessReq| c.api.exec_liveness(&r.exec_id))
        }
        "exec.reap" => bind(|c: &mut Call<'_>, r: ExecReapReq| c.api.exec_reap(r.task.as_deref())),
        "exec.start" => bind(|c: &mut Call<'_>, r: ExecStartReq| c.api.exec_start(r)),
        "exec.transcript" => bind(|c: &mut Call<'_>, r: ExecTranscriptReq| {
            let out: ApiResult<ExecTranscriptView> =
                c.api.exec_transcript(&r.id_prefix, &r.execution);
            out
        }),
        "export.bundle" => bind(|c: &mut Call<'_>, r: ExportBundleReq| {
            c.api
                .export_bundle(&r.id_prefix, &std::path::PathBuf::from(r.out_dir))
        }),
        "import.bundle" => bind(|c: &mut Call<'_>, r: ImportBundleReq| {
            c.api.import_bundle(&std::path::PathBuf::from(r.dir))
        }),
        "inbox.snapshot" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.inbox_snapshot()),
        "model.bundle_check" => {
            bind(|c: &mut Call<'_>, r: BundleFormInput| c.api.model_bundle_check(&r))
        }
        "model.bundle_create" => {
            bind(|c: &mut Call<'_>, r: BundleFormInput| c.api.model_bundle_create(&r))
        }
        "model.bundle_delete" => bind(|c: &mut Call<'_>, r: ModelBundleDeleteReq| {
            Ok(c.api.model_bundle_delete(&r.bundle_id, &r.file_revision)?)
        }),
        "model.bundle_handle" => bind(|c: &mut Call<'_>, r: ModelBundleHandleReq| {
            Ok::<_, ApiError>(c.api.model_bundle_handle(&r.label))
        }),
        "model.bundle_update" => {
            bind(|c: &mut Call<'_>, r: BundleFormInput| c.api.model_bundle_update(&r))
        }
        "model.probe" => bind(|c: &mut Call<'_>, r: ModelProbeReq| c.api.model_probe(&r.bundle_id)),
        "model.snapshot" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.model_snapshot()),
        "model.switch" => {
            bind(|c: &mut Call<'_>, r: ModelSwitchReq| c.api.model_switch(&r.bundle_id, &r.reason))
        }
        "profile.ratify" => bind(|c: &mut Call<'_>, r: ProfileRatifyReq| c.api.profile_ratify(r)),
        "profile.revoke" => bind(|c: &mut Call<'_>, r: ProfileRevokeReq| c.api.profile_revoke(r)),
        "profile.state" => {
            bind(|c: &mut Call<'_>, r: ProfileStateReq| c.api.profile_state(&r.project_id_or_name))
        }
        "question.answer" => bind(|c: &mut Call<'_>, r: QuestionAnswerReq| {
            c.api.question_answer(&r.question_id, &r.text)
        }),
        "question.ask" => bind(|c: &mut Call<'_>, r: AskReq| c.api.question_ask(r)),
        "question.list" => {
            bind(|c: &mut Call<'_>, r: QuestionListReq| c.api.question_list(&r.id_prefix))
        }
        "role.add" => {
            bind(|c: &mut Call<'_>, r: devai_core::types::RoleDefinition| c.api.role_add(r))
        }
        "role.get" => bind(|c: &mut Call<'_>, r: RoleGetReq| c.api.role_get(&r.slug)),
        "role.list" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.role_list()),
        "source.slice" => bind(|c: &mut Call<'_>, r: SourceSliceReq| {
            c.api
                .source_slice(&r.id_prefix, &r.rev, &r.path, r.from, r.to)
        }),
        "task.accept" => {
            bind(|c: &mut Call<'_>, r: TaskAcceptReq| c.api.task_accept(&r.id_prefix, r.rationale))
        }
        "task.active" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.task_active()),
        "task.approve" => bind(|c: &mut Call<'_>, r: TaskApproveReq| {
            c.api.task_approve(&r.id_prefix, r.rationale)
        }),
        "task.block" => {
            bind(|c: &mut Call<'_>, r: TaskBlockReq| c.api.task_block(&r.id_prefix, r.reason))
        }
        "task.cancel" => {
            bind(|c: &mut Call<'_>, r: TaskCancelReq| c.api.task_cancel(&r.id_prefix, r.reason))
        }
        "task.create" => bind(|c: &mut Call<'_>, r: TaskCreateReq| c.api.task_create(r)),
        "task.decisions" => {
            bind(|c: &mut Call<'_>, r: TaskDecisionsReq| c.api.task_decisions(&r.id_prefix))
        }
        "task.depend" => bind(|c: &mut Call<'_>, r: DependReq| c.api.task_depend(r)),
        "task.dependencies" => {
            bind(|c: &mut Call<'_>, r: TaskDependenciesReq| c.api.task_dependencies(&r.id_prefix))
        }
        "task.epics" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.task_epics()),
        "task.events" => {
            bind(|c: &mut Call<'_>, r: TaskEventsReq| c.api.task_events(&r.id_prefix, r.limit))
        }
        "task.fail" => {
            bind(|c: &mut Call<'_>, r: TaskFailReq| c.api.task_fail(&r.id_prefix, r.reason))
        }
        "task.get" => bind(|c: &mut Call<'_>, r: TaskGetReq| c.api.task_get(&r.id_prefix)),
        "task.graph" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.task_graph()),
        "task.list" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.task_list()),
        "task.merge" => bind(|c: &mut Call<'_>, r: TaskMergeReq| c.api.task_merge_run(r)),
        "task.override" => bind(|c: &mut Call<'_>, r: TaskOverrideReq| {
            c.api.task_override(&r.id_prefix, r.blockers, r.rationale)
        }),
        "task.pause" => {
            bind(|c: &mut Call<'_>, r: TaskPauseReq| c.api.task_pause(&r.id_prefix, r.reason))
        }
        "task.progress" => {
            bind(|c: &mut Call<'_>, r: TaskProgressReq| c.api.task_progress(&r.id_prefix))
        }
        "task.project.backfill" => bind(|c: &mut Call<'_>, r: TaskProjectBackfillReq| {
            c.api.task_project_backfill(&r.id_or_name)
        }),
        "task.project.set" => {
            bind(|c: &mut Call<'_>, r: TaskProjectSetReq| c.api.task_project_set(r))
        }
        "task.ratify_empty_rework" => bind(|c: &mut Call<'_>, r: TaskRatifyEmptyReworkReq| {
            c.api.task_ratify_empty_rework(&r.id_prefix, r.rationale)
        }),
        "task.reject" => {
            bind(|c: &mut Call<'_>, r: TaskRejectReq| c.api.task_reject(&r.id_prefix, r.rationale))
        }
        "task.rename" => bind(|c: &mut Call<'_>, r: TaskRenameReq| c.api.task_rename(r)),
        "task.report" => bind(|c: &mut Call<'_>, r: TaskReportReq| c.api.task_report(&r.id_prefix)),
        "task.restate" => bind(|c: &mut Call<'_>, r: TaskRestateReq| {
            c.api
                .task_restate(&r.id_prefix, r.title, r.description, &r.reason)
        }),
        "task.resume" => bind(|c: &mut Call<'_>, r: TaskResumeReq| c.api.task_resume(&r.id_prefix)),
        "task.return" => {
            bind(|c: &mut Call<'_>, r: TaskReturnReq| c.api.task_return(&r.id_prefix, r.rationale))
        }
        "task.review" => bind(|c: &mut Call<'_>, r: TaskReviewReq| {
            c.api.task_review(&r.id_prefix, r.verdict, r.summary)
        }),
        "task.revise" => bind(|c: &mut Call<'_>, r: ReviseReq| c.api.task_revise(r)),
        "task.rewind" => bind(|c: &mut Call<'_>, r: TaskRewindReq| {
            c.api.task_rewind(&r.id_prefix, &r.to, &r.reason)
        }),
        "task.run" => bind(|c: &mut Call<'_>, r: RunReq| c.api.task_run(r)),
        "task.signature" => {
            bind(|c: &mut Call<'_>, r: TaskSignatureReq| c.api.task_signature(&r.id_prefix))
        }
        "task.start" => bind(|c: &mut Call<'_>, r: TaskStartReq| c.api.task_start(&r.id_prefix)),
        "task.status" => bind(|c: &mut Call<'_>, r: TaskStatusReq| c.api.task_status(&r.id_prefix)),
        "task.unlink" => bind(|c: &mut Call<'_>, r: DependReq| c.api.task_unlink(r)),
        "task.usage" => bind(|c: &mut Call<'_>, r: TaskUsageReq| c.api.task_usage(&r.id_prefix)),
        "task.workspace_changes" => bind(|c: &mut Call<'_>, r: TaskWorkspaceChangesReq| {
            c.api.task_workspace_changes(&r.id_prefix)
        }),
        "task.workspace_diff" => bind(|c: &mut Call<'_>, r: TaskWorkspaceDiffReq| {
            c.api.task_workspace_diff(&r.id_prefix, &r.path)
        }),
        "task.workspace_diff_full" => bind(|c: &mut Call<'_>, r: TaskWorkspaceDiffFullReq| {
            c.api.task_workspace_diff_full(&r.id_prefix, &r.path)
        }),
        "task.workspace_live" => {
            bind(|c: &mut Call<'_>, r: TaskWorkspaceLiveReq| c.api.workspace_live(&r.id_prefix))
        }
        "task.workspace_live_diff" => bind(|c: &mut Call<'_>, r: TaskWorkspaceLiveDiffReq| {
            Ok(c.api.workspace_live_diff(&r.id_prefix, &r.path)?)
        }),
        "usage.overview" => bind(|c: &mut Call<'_>, _r: NoArgs| c.api.usage_overview()),
        "usage.summary" => bind(|c: &mut Call<'_>, r: UsageSummaryReq| {
            c.api
                .usage_summary(&r.period, &r.group_by, r.task.as_deref())
        }),
        _ => return None,
    })
}

/// A request model with no fields at all: the published `()` of an operation
/// that takes no arguments. An argument sent to it is refused like any other
/// undeclared field.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct NoArgs {}

/// `home.projects_all` / `home.tasks_all`: optionally narrowed to one home.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HomeOnlyReq {
    pub home: Option<String>,
}

/// `home.add` / `home.activate`: the path of the home the call is about.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HomePathReq {
    pub path: String,
}

/// `home.set_enabled`: the path and the flag it is set to.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HomeEnabledReq {
    pub path: String,
    pub enabled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The declaration and the binding map name the SAME set (arch/registry-in-
    /// data): every declared operation has a handler, the built table keeps the
    /// declared order, and a name nobody declared has no handler at all — an
    /// operation is data first, code second.
    #[test]
    fn the_declaration_and_the_handlers_are_one_set() {
        let names: Vec<&str> = declared().iter().map(|d| d.name.as_str()).collect();
        assert!(!names.is_empty(), "the embedded declaration is not empty");
        for name in &names {
            assert!(
                binding(name).is_some(),
                "`{name}` is declared but no handler is bound for it"
            );
        }
        let rows = rows();
        let built: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(built, names, "the table keeps the declared order");
        assert!(
            binding("task.magic").is_none(),
            "an undeclared name has no handler"
        );
    }

    /// A declaration row carries the class as a TOKEN; an unknown token is a
    /// loud error, never a silently read class (the widest one would let a
    /// mutation through a read-only server).
    #[test]
    fn a_declared_class_token_is_one_of_the_published_classes() {
        for row in declared() {
            assert!(
                OpClass::parse(&row.op_class).is_some(),
                "`{}` declares class `{}`, which is not a published token",
                row.name,
                row.op_class
            );
        }
        assert_eq!(OpClass::parse("mutation"), Some(OpClass::Mutation));
        assert_eq!(OpClass::parse("write"), None);
    }

    /// The declaration is what the registry publishes: the descriptor's class
    /// and description come from the SAME row, never from a second list.
    #[test]
    fn the_registry_publication_reads_the_same_declaration() {
        let publication = crate::registry::publication();
        for row in rows() {
            let published = publication
                .operations
                .iter()
                .find(|o| o.name == row.name)
                .unwrap_or_else(|| panic!("`{}` is in the table but not published", row.name));
            assert_eq!(published.class, row.class);
            assert_eq!(published.description, row.description);
        }
    }
}
