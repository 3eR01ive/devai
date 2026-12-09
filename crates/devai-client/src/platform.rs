//! The thin-client facade (REQ-SRV-05): ONE method per published operation,
//! shared by every client — the console and the window call operations by
//! name and get the platform's own typed view back, so no client opens the
//! home, holds a store, or decides what it may write.
//!
//! The facade is deliberately NOT a permission layer: a method's presence
//! says nothing about whether the caller may run it. The server decides from
//! the registry class and its own scope, and refuses uniformly.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::Client;
use devai_api::BudgetLimits;
use devai_api::bundle::{BundleManifest, ImportOutcome};
use devai_api::surface::{
    ArtifactCatReq, ArtifactCatTextReq, ArtifactListReq, ContractGetReq, ExecCancelReq,
    ExecContinueReq, ExecFailReq, ExecFinishReq, ExecGetReq, ExecListReq, ExecLivenessReq,
    ExecReapReq, ExecTranscriptReq, ExportBundleReq, ImportBundleReq, ModelBundleDeleteReq,
    ModelBundleHandleReq, ModelProbeReq, ModelSwitchReq, ProfileStateReq, ProjectGetReq,
    QuestionAnswerReq, QuestionListReq, RoleGetReq, SourceSliceReq, TaskAcceptReq, TaskApproveReq,
    TaskBlockReq, TaskCancelReq, TaskDecisionsReq, TaskDependenciesReq, TaskEventsReq, TaskFailReq,
    TaskGetReq, TaskOverrideReq, TaskPauseReq, TaskProgressReq, TaskProjectBackfillReq,
    TaskRatifyEmptyReworkReq, TaskRejectReq, TaskReportReq, TaskRestateReq, TaskResumeReq,
    TaskReturnReq, TaskReviewReq, TaskRewindReq, TaskSignatureReq, TaskStartReq, TaskStatusReq,
    TaskUnreturnReq, TaskUsageReq, TaskWorkspaceChangesReq, TaskWorkspaceDiffFullReq,
    TaskWorkspaceDiffReq, TaskWorkspaceLiveDiffReq, TaskWorkspaceLiveReq, UsageBudgetSetReq,
    UsageSummaryReq,
};
use devai_api::{
    AdvanceReq, AgentAddReq, AgentStatusView, ApiError, ApiResult, ApproveOutcome, ArtifactView,
    AskReq, BundleHandleView, BundleMutationView, ContractAddReq, ContractRegistration, DependReq,
    DependenciesView, ExecStartReq, ExecStarted, ExecTranscriptView, ExecutionView, GraphView,
    InboxSnapshotView, LiveDiffView, LiveWorktreeView, LivenessView, MergeResult, ModelSnapshot,
    MutationResult, OverrideResult, ProbeView, ProfileRatifyOutcome, ProfileRatifyReq,
    ProfileRevokeOutcome, ProfileRevokeReq, ProfileState, ProgressView, PublishOutcome, PublishReq,
    PublishedRow, QualityReportView, QuestionAsked, RatifyResult, ReviseOutcome, ReviseReq,
    RulebookView, RunReq, RunStartOutcome, SignatureView, SourceSliceView, StatusView,
    SwitchResultView, TaskCreateReq, TaskCreated, TaskMergeReq, TaskProjectBackfillOutcome,
    TaskProjectSetOutcome, TaskProjectSetReq, TaskRenameOutcome, TaskRenameReq, TaskUsageView,
    UnlinkResult, UsageOverviewView, UsageSummaryView, WorkspaceChangesView, WorkspaceDiffView,
};
use devai_core::types::{
    AgentInstance, Decision, Project, Question, RoleDefinition, RoleExecution, Task,
    TaskDependency, Verdict, WorkflowEvent,
};
use serde_json::{Value, json};

/// The published registry is read as DATA from the server (REQ-SRV-03 AC3) in
/// the type the API itself publishes: `RegistryPublication` is serialized by
/// the server and DEserialized here, so the console prints the server's
/// document and cannot drift from its shape. (The local mirror that used to
/// live here — `RegistryDoc`/`OpDoc` — was deleted with the single-source
/// rework of 01a1e0d0.)

/// The client handle the console carries: it knows the home it was pointed
/// at and connects to the server ON FIRST USE, so a command that never
/// touches the platform (help, version, a syntax error) works without one,
/// while a command that does touch it gets the honest `no_server` refusal.
pub struct Platform {
    home: PathBuf,
    /// The attribution this process records its calls under (`--actor`).
    actor: String,
    /// The provenance this process declares (`human` | `role`). Declared, not
    /// claimed: the server records the actor and decides the right itself.
    session: &'static str,
    client: Mutex<Option<Client>>,
}

impl Platform {
    pub fn new(home: PathBuf, actor: String) -> Platform {
        // The same marker the API used in process: a `devai` invocation that
        // inherited the run's evidence sink IS a role run (RV4 AC2).
        let session = if std::env::var_os("DEVAI_EVIDENCE_DIR").is_some() {
            "role"
        } else {
            "human"
        };
        Platform {
            home,
            actor,
            session,
            client: Mutex::new(None),
        }
    }

    /// Клиент к платформе НА ДРУГОЙ МАШИНЕ (телефон, окно без локального дома):
    /// вызовы идут через её дверь `https://<addr>/rpc` с сессией спаривания.
    pub fn remote(addr: &str, cookie: Option<String>, actor: String) -> Platform {
        let mut client = crate::Client::connect_remote(addr, cookie, "human");
        client = client.with_actor(actor.clone());
        Platform {
            home: PathBuf::new(),
            actor,
            session: "human",
            client: Mutex::new(Some(client)),
        }
    }

    /// The home this console was pointed at. It is the DIRECTORY the server
    /// is discovered in — reading it opens nothing.
    pub fn home(&self) -> &Path {
        &self.home
    }

    fn client(&self) -> ApiResult<Client> {
        let mut slot = self.client.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(c) = slot.as_ref() {
            return Ok(c.clone());
        }
        let c = Client::connect_as(&self.home, self.session)?.with_actor(self.actor.clone());
        *slot = Some(c.clone());
        Ok(c)
    }

    pub fn call<T: serde::de::DeserializeOwned>(
        &self,
        operation: &str,
        args: serde_json::Value,
    ) -> ApiResult<T> {
        self.client()?.call(operation, args)
    }

    /// One published operation through its declared request MODEL: the same
    /// struct the server deserializes, so a renamed field breaks the client at
    /// COMPILE time instead of at runtime (REQ-SRV-03).
    pub fn op<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
        &self,
        operation: &str,
        request: &Req,
    ) -> ApiResult<Res> {
        self.client()?.op(operation, request)
    }

    /// The server's live subscription (REQ-SRV-06): the same typed events the
    /// HTTP stream carries, over the client's local door.
    pub fn subscribe(&self, task: Option<&str>) -> ApiResult<crate::Subscription> {
        self.client()?.subscribe(task)
    }

    /// The published operation table as RAW JSON: the registry is data the
    /// clients render, never a list they keep.
    pub fn api_registry(&self) -> ApiResult<Value> {
        let doc = self.client()?.document("registry")?;
        Ok(doc.get("operations").cloned().unwrap_or(Value::Null))
    }

    /// Stop a live run and answer with the row in the SAME shape `exec.list`
    /// publishes (role signboard + liveness) — presentation composed on the
    /// client from two published operations, never a store read.
    pub fn exec_cancel_view(
        &self,
        exec_id: &str,
        reason: Option<&str>,
    ) -> ApiResult<ExecutionView> {
        let cancelled: RoleExecution = self.op(
            "exec.cancel",
            &ExecCancelReq {
                exec_id: exec_id.to_string(),
                reason: reason.map(str::to_string),
            },
        )?;
        let rows: Vec<ExecutionView> = self.op("exec.list", &ExecListReq { task: None })?;
        let id = cancelled.id.to_string();
        rows.into_iter()
            .find(|r| r.execution.id.to_string() == id)
            .ok_or_else(|| {
                ApiError::from_server(
                    "not_found",
                    format!("исполнение `{exec_id}` закрыто, но строки в списке нет"),
                )
            })
    }

    // ---- registry / platform documents ---------------------------------

    /// The published registry with the surface version — the server's own
    /// document, so the console cannot print a version the server does not
    /// run (REQ-SRV-03 AC3). The console reads it in the API's own type; it
    /// does not carry a copy of the table or of the document's shape.
    pub fn api_registry_publication(&self) -> ApiResult<devai_api::RegistryPublication> {
        let doc = self.client()?.document("registry")?;
        serde_json::from_value(doc).map_err(|e| {
            ApiError::from_server("bad_response", format!("реестр не разобрался: {e}"))
        })
    }

    /// The server's own session facts (home, actor, scope, version).
    pub fn server_info(&self) -> ApiResult<crate::ServerInfo> {
        Ok(self.client()?.info().clone())
    }

    // ---- projects -------------------------------------------------------

    pub fn project_add(&self, req: devai_api::ProjectAddReq) -> ApiResult<Project> {
        self.call("project.add", json!(req))
    }

    pub fn project_list(&self) -> ApiResult<Vec<Project>> {
        self.call("project.list", json!({}))
    }

    pub fn project_get(&self, id_or_name: &str) -> ApiResult<Option<Project>> {
        self.op(
            "project.get",
            &ProjectGetReq {
                id_or_name: id_or_name.to_string(),
            },
        )
    }

    // ---- tasks: reads ---------------------------------------------------

    pub fn task_list(&self) -> ApiResult<Vec<Task>> {
        self.call("task.list", json!({}))
    }

    pub fn task_get(&self, id_prefix: &str) -> ApiResult<Task> {
        self.op(
            "task.get",
            &TaskGetReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn task_status(&self, id_prefix: &str) -> ApiResult<StatusView> {
        self.op(
            "task.status",
            &TaskStatusReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn task_signature(&self, id_prefix: &str) -> ApiResult<SignatureView> {
        self.op(
            "task.signature",
            &TaskSignatureReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn task_progress(&self, id_prefix: &str) -> ApiResult<ProgressView> {
        self.op(
            "task.progress",
            &TaskProgressReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn task_active(&self) -> ApiResult<devai_api::ActiveSnapshot> {
        self.call("task.active", json!({}))
    }

    pub fn task_report(&self, id_prefix: &str) -> ApiResult<QualityReportView> {
        self.op(
            "task.report",
            &TaskReportReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn task_usage(&self, id_prefix: &str) -> ApiResult<TaskUsageView> {
        self.op(
            "task.usage",
            &TaskUsageReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn task_events(
        &self,
        id_prefix: &str,
        limit: Option<usize>,
    ) -> ApiResult<Vec<WorkflowEvent>> {
        self.op(
            "task.events",
            &TaskEventsReq {
                id_prefix: id_prefix.to_string(),
                limit: limit,
            },
        )
    }

    pub fn task_decisions(&self, id_prefix: &str) -> ApiResult<Vec<Decision>> {
        self.op(
            "task.decisions",
            &TaskDecisionsReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn task_dependencies(&self, id_prefix: &str) -> ApiResult<DependenciesView> {
        self.op(
            "task.dependencies",
            &TaskDependenciesReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn task_epics(&self) -> ApiResult<Vec<devai_core::types::EpicVertex>> {
        self.call("task.epics", json!({}))
    }

    pub fn task_graph(&self) -> ApiResult<GraphView> {
        self.call("task.graph", json!({}))
    }

    /// Изменения ворктри; `execution` сужает диапазон до коммита выбранного
    /// прогона (иначе все прогоны показывали бы работу последнего).
    pub fn task_workspace_changes(
        &self,
        id_prefix: &str,
        execution: Option<&str>,
    ) -> ApiResult<WorkspaceChangesView> {
        self.op(
            "task.workspace_changes",
            &TaskWorkspaceChangesReq {
                id_prefix: id_prefix.to_string(),
                execution: execution.map(str::to_string),
            },
        )
    }

    pub fn task_workspace_diff(
        &self,
        id_prefix: &str,
        path: &str,
        execution: Option<&str>,
    ) -> ApiResult<WorkspaceDiffView> {
        self.op(
            "task.workspace_diff",
            &TaskWorkspaceDiffReq {
                id_prefix: id_prefix.to_string(),
                path: path.to_string(),
                execution: execution.map(str::to_string),
            },
        )
    }

    pub fn task_workspace_diff_full(
        &self,
        id_prefix: &str,
        path: &str,
        execution: Option<&str>,
    ) -> ApiResult<WorkspaceDiffView> {
        self.op(
            "task.workspace_diff_full",
            &TaskWorkspaceDiffFullReq {
                id_prefix: id_prefix.to_string(),
                path: path.to_string(),
                execution: execution.map(str::to_string),
            },
        )
    }

    pub fn workspace_live(&self, id_prefix: &str) -> ApiResult<LiveWorktreeView> {
        self.op(
            "task.workspace_live",
            &TaskWorkspaceLiveReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn workspace_live_diff(&self, id_prefix: &str, path: &str) -> ApiResult<LiveDiffView> {
        self.op(
            "task.workspace_live_diff",
            &TaskWorkspaceLiveDiffReq {
                id_prefix: id_prefix.to_string(),
                path: path.to_string(),
            },
        )
    }

    // ---- tasks: mutations ----------------------------------------------

    pub fn task_create(&self, req: TaskCreateReq) -> ApiResult<TaskCreated> {
        self.call("task.create", json!(req))
    }

    pub fn task_start(&self, id: &str) -> ApiResult<MutationResult> {
        self.op(
            "task.start",
            &TaskStartReq {
                id_prefix: id.to_string(),
            },
        )
    }

    pub fn task_revise(&self, req: ReviseReq) -> ApiResult<ReviseOutcome> {
        self.call("task.revise", json!(req))
    }

    pub fn task_review(
        &self,
        id: &str,
        verdict: Verdict,
        summary: Option<String>,
    ) -> ApiResult<MutationResult> {
        self.op(
            "task.review",
            &TaskReviewReq {
                id_prefix: id.to_string(),
                summary: summary,
                verdict: verdict,
            },
        )
    }

    pub fn task_approve(&self, id: &str, rationale: Option<String>) -> ApiResult<ApproveOutcome> {
        self.op(
            "task.approve",
            &TaskApproveReq {
                id_prefix: id.to_string(),
                rationale: rationale,
            },
        )
    }

    pub fn task_reject(&self, id: &str, rationale: Option<String>) -> ApiResult<MutationResult> {
        self.op(
            "task.reject",
            &TaskRejectReq {
                id_prefix: id.to_string(),
                rationale: rationale,
            },
        )
    }

    pub fn task_accept(&self, id: &str, rationale: Option<String>) -> ApiResult<MutationResult> {
        self.op(
            "task.accept",
            &TaskAcceptReq {
                id_prefix: id.to_string(),
                rationale: rationale,
            },
        )
    }

    /// Взять назад СВОЙ возврат на доработку (REWORK → QA).
    pub fn task_unreturn(&self, id: &str, rationale: Option<String>) -> ApiResult<MutationResult> {
        self.op(
            "task.unreturn",
            &TaskUnreturnReq {
                id_prefix: id.to_string(),
                rationale: rationale,
            },
        )
    }

    pub fn task_return(&self, id: &str, rationale: Option<String>) -> ApiResult<MutationResult> {
        self.op(
            "task.return",
            &TaskReturnReq {
                id_prefix: id.to_string(),
                rationale: rationale,
            },
        )
    }

    pub fn task_pause(&self, id: &str, reason: Option<String>) -> ApiResult<MutationResult> {
        self.op(
            "task.pause",
            &TaskPauseReq {
                id_prefix: id.to_string(),
                reason: reason,
            },
        )
    }

    pub fn task_resume(&self, id: &str) -> ApiResult<MutationResult> {
        self.op(
            "task.resume",
            &TaskResumeReq {
                id_prefix: id.to_string(),
            },
        )
    }

    pub fn task_block(&self, id: &str, reason: Option<String>) -> ApiResult<MutationResult> {
        self.op(
            "task.block",
            &TaskBlockReq {
                id_prefix: id.to_string(),
                reason: reason,
            },
        )
    }

    pub fn task_cancel(&self, id: &str, reason: Option<String>) -> ApiResult<MutationResult> {
        self.op(
            "task.cancel",
            &TaskCancelReq {
                id_prefix: id.to_string(),
                reason: reason,
            },
        )
    }

    pub fn task_fail(&self, id: &str, reason: Option<String>) -> ApiResult<MutationResult> {
        self.op(
            "task.fail",
            &TaskFailReq {
                id_prefix: id.to_string(),
                reason: reason,
            },
        )
    }

    pub fn task_rewind(&self, id: &str, to: &str, reason: &str) -> ApiResult<MutationResult> {
        self.op(
            "task.rewind",
            &TaskRewindReq {
                id_prefix: id.to_string(),
                to: to.to_string(),
                reason: reason.to_string(),
            },
        )
    }

    pub fn task_restate(
        &self,
        id: &str,
        title: Option<String>,
        description: Option<String>,
        reason: &str,
    ) -> ApiResult<MutationResult> {
        self.op(
            "task.restate",
            &TaskRestateReq {
                id_prefix: id.to_string(),
                title: title,
                description: description,
                reason: reason.to_string(),
            },
        )
    }

    pub fn task_rename(&self, req: TaskRenameReq) -> ApiResult<TaskRenameOutcome> {
        self.call("task.rename", json!(req))
    }

    pub fn task_depend(&self, req: DependReq) -> ApiResult<TaskDependency> {
        self.call("task.depend", json!(req))
    }

    pub fn task_unlink(&self, req: DependReq) -> ApiResult<UnlinkResult> {
        self.call("task.unlink", json!(req))
    }

    pub fn task_override(
        &self,
        id: &str,
        blocker: Vec<String>,
        rationale: Option<String>,
    ) -> ApiResult<OverrideResult> {
        self.op(
            "task.override",
            &TaskOverrideReq {
                id_prefix: id.to_string(),
                rationale: rationale,
                blockers: blocker,
            },
        )
    }

    /// `task.merge` — the whole human-ordered merge, performed by the SERVER:
    /// the client names the operation and the checkout, and holds no git act of
    /// its own (REQ-SRV-05 AC4).
    pub fn task_merge_run(&self, req: TaskMergeReq) -> ApiResult<MergeResult> {
        self.call("task.merge", json!(req))
    }

    pub fn task_ratify_empty_rework(
        &self,
        id: &str,
        rationale: Option<String>,
    ) -> ApiResult<RatifyResult> {
        self.op(
            "task.ratify_empty_rework",
            &TaskRatifyEmptyReworkReq {
                id_prefix: id.to_string(),
                rationale: rationale,
            },
        )
    }

    pub fn task_project_set(&self, req: TaskProjectSetReq) -> ApiResult<TaskProjectSetOutcome> {
        self.call("task.project.set", json!(req))
    }

    pub fn task_project_backfill(&self, project: &str) -> ApiResult<TaskProjectBackfillOutcome> {
        self.op(
            "task.project.backfill",
            &TaskProjectBackfillReq {
                id_or_name: project.to_string(),
            },
        )
    }

    /// The async launch (REQ-AR-04): the RUN belongs to the server, so the
    /// handle comes back at once and the run keeps going when the console —
    /// or the window — goes away (REQ-SRV-07).
    pub fn task_run(&self, req: RunReq) -> ApiResult<RunStartOutcome> {
        self.call("task.run", json!(req))
    }

    // ---- artifacts ------------------------------------------------------

    pub fn artifact_list(&self, id_prefix: &str) -> ApiResult<Vec<ArtifactView>> {
        self.op(
            "artifact.list",
            &ArtifactListReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn artifact_bytes(&self, artifact_id: &str) -> ApiResult<Vec<u8>> {
        self.op(
            "artifact.cat",
            &ArtifactCatReq {
                artifact_id: artifact_id.to_string(),
            },
        )
    }

    pub fn artifact_text(&self, artifact_id: &str) -> ApiResult<String> {
        self.op(
            "artifact.cat_text",
            &ArtifactCatTextReq {
                artifact_id: artifact_id.to_string(),
            },
        )
    }

    pub fn artifact_publish_row(&self, req: PublishReq) -> ApiResult<PublishedRow> {
        self.call("artifact.publish_row", json!(req))
    }

    pub fn artifact_advance(&self, req: AdvanceReq) -> ApiResult<devai_api::AdvanceOutcome> {
        self.call("artifact.advance", json!(req))
    }

    pub fn artifact_publish(&self, req: PublishReq) -> ApiResult<PublishOutcome> {
        self.call("artifact.publish", json!(req))
    }

    // ---- questions ------------------------------------------------------

    pub fn question_list(&self, id_prefix: &str) -> ApiResult<Vec<Question>> {
        self.op(
            "question.list",
            &QuestionListReq {
                id_prefix: id_prefix.to_string(),
            },
        )
    }

    pub fn question_ask(&self, req: AskReq) -> ApiResult<QuestionAsked> {
        self.call("question.ask", json!(req))
    }

    pub fn question_answer(
        &self,
        question_id: &str,
        text: &str,
    ) -> ApiResult<devai_api::AnsweredOutcome> {
        self.op(
            "question.answer",
            &QuestionAnswerReq {
                question_id: question_id.to_string(),
                text: text.to_string(),
            },
        )
    }

    // ---- roles / agents / contracts -------------------------------------

    pub fn role_list(&self) -> ApiResult<Vec<RoleDefinition>> {
        self.call("role.list", json!({}))
    }

    pub fn role_get(&self, slug: &str) -> ApiResult<Option<RoleDefinition>> {
        self.op(
            "role.get",
            &RoleGetReq {
                slug: slug.to_string(),
            },
        )
    }

    pub fn role_add(&self, role: RoleDefinition) -> ApiResult<RoleDefinition> {
        self.call("role.add", json!(role))
    }

    pub fn agent_list(&self) -> ApiResult<Vec<AgentInstance>> {
        self.call("agent.list", json!({}))
    }

    pub fn agent_add(&self, req: AgentAddReq) -> ApiResult<AgentInstance> {
        self.call("agent.add", json!(req))
    }

    pub fn agent_status_list(&self) -> ApiResult<Vec<AgentStatusView>> {
        self.call("agent.status", json!({}))
    }

    pub fn contract_add(&self, req: ContractAddReq) -> ApiResult<ContractRegistration> {
        self.call("contract.add", json!(req))
    }

    pub fn contract_get(&self, name: &str, version: u32) -> ApiResult<Option<String>> {
        self.op(
            "contract.get",
            &ContractGetReq {
                name: name.to_string(),
                version: version,
            },
        )
    }

    // ---- executions -----------------------------------------------------

    pub fn exec_start(&self, req: ExecStartReq) -> ApiResult<ExecStarted> {
        self.call("exec.start", json!(req))
    }

    pub fn exec_finish(&self, exec_id: &str, summary: Option<String>) -> ApiResult<RoleExecution> {
        self.op(
            "exec.finish",
            &ExecFinishReq {
                exec_id: exec_id.to_string(),
                summary: summary,
            },
        )
    }

    /// «Продолжить» упавший прогон: тот же заход, та же сессия драйвера.
    pub fn exec_continue(&self, exec_id: &str) -> ApiResult<RunStartOutcome> {
        self.op(
            "exec.continue",
            &ExecContinueReq {
                exec_id: exec_id.to_string(),
            },
        )
    }

    pub fn exec_fail(&self, exec_id: &str, error: &str) -> ApiResult<RoleExecution> {
        self.op(
            "exec.fail",
            &ExecFailReq {
                exec_id: exec_id.to_string(),
                error: error.to_string(),
            },
        )
    }

    pub fn exec_cancel(&self, exec_id: &str, reason: Option<&str>) -> ApiResult<RoleExecution> {
        self.op(
            "exec.cancel",
            &ExecCancelReq {
                exec_id: exec_id.to_string(),
                reason: reason.map(str::to_string),
            },
        )
    }

    /// Правка объявленных бюджетов дома (акт человека, причина обязательна).
    /// Что объявлено: бюджеты дома без правки.
    pub fn usage_limits(&self) -> ApiResult<BudgetLimits> {
        self.op("usage.budget", &devai_api::surface::NoArgs {})
    }

    pub fn usage_budget_set(&self, req: &devai_api::BudgetSetReq) -> ApiResult<BudgetLimits> {
        self.op(
            "usage.budget_set",
            &UsageBudgetSetReq {
                run: req.run,
                task: req.task,
                day: req.day,
                reason: req.reason.clone(),
            },
        )
    }

    pub fn exec_list(&self, task_ref: Option<&str>) -> ApiResult<Vec<ExecutionView>> {
        self.op(
            "exec.list",
            &ExecListReq {
                task: task_ref.map(str::to_string),
            },
        )
    }

    pub fn exec_get(&self, exec_id: &str) -> ApiResult<RoleExecution> {
        self.op(
            "exec.get",
            &ExecGetReq {
                exec_id: exec_id.to_string(),
            },
        )
    }

    pub fn exec_liveness(&self, exec_id: &str) -> ApiResult<LivenessView> {
        self.op(
            "exec.liveness",
            &ExecLivenessReq {
                exec_id: exec_id.to_string(),
            },
        )
    }

    pub fn exec_reap(
        &self,
        task_ref: Option<&str>,
    ) -> ApiResult<Vec<devai_runtime::reclaim::Reclaimed>> {
        self.op(
            "exec.reap",
            &ExecReapReq {
                task: task_ref.map(str::to_string),
            },
        )
    }

    pub fn exec_transcript(
        &self,
        id_prefix: &str,
        execution: &str,
    ) -> ApiResult<ExecTranscriptView> {
        self.op(
            "exec.transcript",
            &ExecTranscriptReq {
                id_prefix: id_prefix.to_string(),
                execution: execution.to_string(),
            },
        )
    }

    // ---- usage / inbox / evaluation / sources ---------------------------

    pub fn usage_summary(
        &self,
        period: &str,
        group_by: &str,
        task_ref: Option<&str>,
    ) -> ApiResult<UsageSummaryView> {
        self.op(
            "usage.summary",
            &UsageSummaryReq {
                period: period.to_string(),
                group_by: group_by.to_string(),
                task: task_ref.map(str::to_string),
            },
        )
    }

    pub fn usage_overview(&self) -> ApiResult<UsageOverviewView> {
        self.call("usage.overview", json!({}))
    }

    pub fn inbox_snapshot(&self) -> ApiResult<InboxSnapshotView> {
        self.call("inbox.snapshot", json!({}))
    }

    pub fn evaluation_rules(&self) -> ApiResult<RulebookView> {
        self.call("eval.rules", json!({}))
    }

    pub fn source_slice(
        &self,
        id_prefix: &str,
        rev: &str,
        path: &str,
        from: u32,
        to: u32,
    ) -> ApiResult<SourceSliceView> {
        self.op(
            "source.slice",
            &SourceSliceReq {
                id_prefix: id_prefix.to_string(),
                rev: rev.to_string(),
                path: path.to_string(),
                from: from,
                to: to,
            },
        )
    }

    // ---- model bundles --------------------------------------------------

    pub fn model_snapshot(&self) -> ApiResult<ModelSnapshot> {
        self.call("model.snapshot", json!({}))
    }

    /// The id a NEW bundle will carry, derived by the SERVER (ASM-9): the
    /// window prints it verbatim instead of mirroring the rule.
    pub fn model_bundle_handle(&self, label: &str) -> ApiResult<BundleHandleView> {
        self.op(
            "model.bundle_handle",
            &ModelBundleHandleReq {
                label: label.to_string(),
            },
        )
    }

    pub fn model_probe(&self, id: &str) -> ApiResult<ProbeView> {
        self.op(
            "model.probe",
            &ModelProbeReq {
                bundle_id: id.to_string(),
            },
        )
    }

    pub fn model_switch(&self, id: &str, reason: &str) -> ApiResult<SwitchResultView> {
        self.op(
            "model.switch",
            &ModelSwitchReq {
                bundle_id: id.to_string(),
                reason: reason.to_string(),
            },
        )
    }

    pub fn model_bundle_check(&self, input: &devai_api::BundleFormInput) -> ApiResult<ProbeView> {
        self.call("model.bundle_check", json!(input))
    }

    pub fn model_bundle_create(
        &self,
        input: &devai_api::BundleFormInput,
    ) -> ApiResult<BundleMutationView> {
        self.call("model.bundle_create", json!(input))
    }

    pub fn model_bundle_update(
        &self,
        input: &devai_api::BundleFormInput,
    ) -> ApiResult<BundleMutationView> {
        self.call("model.bundle_update", json!(input))
    }

    pub fn model_bundle_delete(
        &self,
        id: &str,
        file_revision: &str,
    ) -> ApiResult<BundleMutationView> {
        self.op(
            "model.bundle_delete",
            &ModelBundleDeleteReq {
                bundle_id: id.to_string(),
                file_revision: file_revision.to_string(),
            },
        )
    }

    // ---- profiles / bundles ---------------------------------------------

    pub fn profile_state(&self, project: &str) -> ApiResult<ProfileState> {
        self.op(
            "profile.state",
            &ProfileStateReq {
                project_id_or_name: project.to_string(),
            },
        )
    }

    pub fn profile_ratify(&self, req: ProfileRatifyReq) -> ApiResult<ProfileRatifyOutcome> {
        self.call("profile.ratify", json!(req))
    }

    pub fn profile_revoke(&self, req: ProfileRevokeReq) -> ApiResult<ProfileRevokeOutcome> {
        self.call("profile.revoke", json!(req))
    }

    pub fn export_bundle(&self, id_prefix: &str, out_dir: &Path) -> ApiResult<BundleManifest> {
        self.op(
            "export.bundle",
            &ExportBundleReq {
                id_prefix: id_prefix.to_string(),
                out_dir: out_dir.display().to_string(),
            },
        )
    }

    pub fn import_bundle(&self, dir: &Path) -> ApiResult<ImportOutcome> {
        self.op(
            "import.bundle",
            &ImportBundleReq {
                dir: dir.display().to_string(),
            },
        )
    }
}
