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
use devai_api::bundle::{BundleManifest, ImportOutcome};
use devai_api::{
    AdvanceReq, AgentAddReq, AgentStatusView, ApiError, ApiResult, ApproveOutcome, ArtifactView,
    AskReq, BundleHandleView, BundleMutationView, ContractAddReq, ContractRegistration, DependReq,
    DependenciesView, ExecStartReq, ExecStarted, ExecTranscriptView, ExecutionView, GraphView,
    InboxSnapshotView, LiveDiffView, LiveWorktreeView, LivenessView, MergeRecordReq, MergeResult,
    ModelSnapshot, MutationResult, OverrideResult, ProbeView, ProfileRatifyOutcome,
    ProfileRatifyReq, ProfileRevokeOutcome, ProfileRevokeReq, ProfileState, ProgressView,
    PublishOutcome, PublishReq, PublishedRow, QualityReportView, QuestionAsked, RatifyResult,
    ReviseOutcome, ReviseReq, RulebookView, RunReq, RunStartOutcome, SignatureView,
    SourceSliceView, StatusView, SwitchResultView, TaskCreateReq, TaskCreated,
    TaskProjectBackfillOutcome, TaskProjectSetOutcome, TaskProjectSetReq, TaskRenameOutcome,
    TaskRenameReq, TaskUsageView, UnlinkResult, UsageOverviewView, UsageSummaryView,
    WorkspaceChangesView, WorkspaceDiffView,
};
use devai_core::types::{
    AgentInstance, Decision, Project, Question, RoleDefinition, RoleExecution, Task,
    TaskDependency, Verdict, WorkflowEvent,
};
use serde_json::{Value, json};

/// The published registry, read as DATA from the server (REQ-SRV-03 AC3).
/// The console only prints it — it never owns the table and cannot drift from
/// the server's version.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RegistryDoc {
    pub surface_version: String,
    pub operations: Vec<OpDoc>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OpDoc {
    pub name: String,
    pub class: String,
    pub input: String,
    pub output: String,
    pub description: String,
}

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

    /// The published operation table as RAW JSON: the registry is data the
    /// clients render, never a list they keep.
    pub fn api_registry(&self) -> ApiResult<Value> {
        let doc = self.client()?.get_raw("/v1/registry")?;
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
        let cancelled: RoleExecution = self.call(
            "exec.cancel",
            json!({ "exec_id": exec_id, "reason": reason }),
        )?;
        let rows: Vec<ExecutionView> = self.call("exec.list", json!({ "task": null }))?;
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
    /// run (REQ-SRV-03 AC3). The console reads it as DATA (the local mirror
    /// below); it does not carry its own copy of the table.
    pub fn api_registry_publication(&self) -> ApiResult<RegistryDoc> {
        let doc = self.client()?.get_raw("/v1/registry")?;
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
        self.call("project.get", json!({ "id_or_name": id_or_name }))
    }

    // ---- tasks: reads ---------------------------------------------------

    pub fn task_list(&self) -> ApiResult<Vec<Task>> {
        self.call("task.list", json!({}))
    }

    pub fn task_get(&self, id_prefix: &str) -> ApiResult<Task> {
        self.call("task.get", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_status(&self, id_prefix: &str) -> ApiResult<StatusView> {
        self.call("task.status", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_signature(&self, id_prefix: &str) -> ApiResult<SignatureView> {
        self.call("task.signature", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_progress(&self, id_prefix: &str) -> ApiResult<ProgressView> {
        self.call("task.progress", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_active(&self) -> ApiResult<devai_api::ActiveSnapshot> {
        self.call("task.active", json!({}))
    }

    pub fn task_report(&self, id_prefix: &str) -> ApiResult<QualityReportView> {
        self.call("task.report", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_usage(&self, id_prefix: &str) -> ApiResult<TaskUsageView> {
        self.call("task.usage", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_events(
        &self,
        id_prefix: &str,
        limit: Option<usize>,
    ) -> ApiResult<Vec<WorkflowEvent>> {
        self.call(
            "task.events",
            json!({ "id_prefix": id_prefix, "limit": limit }),
        )
    }

    pub fn task_decisions(&self, id_prefix: &str) -> ApiResult<Vec<Decision>> {
        self.call("task.decisions", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_dependencies(&self, id_prefix: &str) -> ApiResult<DependenciesView> {
        self.call("task.dependencies", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_epics(&self) -> ApiResult<Vec<devai_core::types::EpicVertex>> {
        self.call("task.epics", json!({}))
    }

    pub fn task_graph(&self) -> ApiResult<GraphView> {
        self.call("task.graph", json!({}))
    }

    pub fn task_workspace_changes(&self, id_prefix: &str) -> ApiResult<WorkspaceChangesView> {
        self.call("task.workspace_changes", json!({ "id_prefix": id_prefix }))
    }

    pub fn task_workspace_diff(&self, id_prefix: &str, path: &str) -> ApiResult<WorkspaceDiffView> {
        self.call(
            "task.workspace_diff",
            json!({ "id_prefix": id_prefix, "path": path }),
        )
    }

    pub fn task_workspace_diff_full(
        &self,
        id_prefix: &str,
        path: &str,
    ) -> ApiResult<WorkspaceDiffView> {
        self.call(
            "task.workspace_diff_full",
            json!({ "id_prefix": id_prefix, "path": path }),
        )
    }

    pub fn workspace_live(&self, id_prefix: &str) -> ApiResult<LiveWorktreeView> {
        self.call("task.workspace_live", json!({ "id_prefix": id_prefix }))
    }

    pub fn workspace_live_diff(&self, id_prefix: &str, path: &str) -> ApiResult<LiveDiffView> {
        self.call(
            "task.workspace_live_diff",
            json!({ "id_prefix": id_prefix, "path": path }),
        )
    }

    // ---- tasks: mutations ----------------------------------------------

    pub fn task_create(&self, req: TaskCreateReq) -> ApiResult<TaskCreated> {
        self.call("task.create", json!(req))
    }

    pub fn task_start(&self, id: &str) -> ApiResult<MutationResult> {
        self.call("task.start", json!({ "id_prefix": id }))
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
        self.call(
            "task.review",
            json!({ "id_prefix": id, "verdict": verdict, "summary": summary }),
        )
    }

    pub fn task_approve(&self, id: &str, rationale: Option<String>) -> ApiResult<ApproveOutcome> {
        self.call(
            "task.approve",
            json!({ "id_prefix": id, "rationale": rationale }),
        )
    }

    pub fn task_reject(&self, id: &str, rationale: Option<String>) -> ApiResult<MutationResult> {
        self.call(
            "task.reject",
            json!({ "id_prefix": id, "rationale": rationale }),
        )
    }

    pub fn task_accept(&self, id: &str, rationale: Option<String>) -> ApiResult<MutationResult> {
        self.call(
            "task.accept",
            json!({ "id_prefix": id, "rationale": rationale }),
        )
    }

    pub fn task_return(&self, id: &str, rationale: Option<String>) -> ApiResult<MutationResult> {
        self.call(
            "task.return",
            json!({ "id_prefix": id, "rationale": rationale }),
        )
    }

    pub fn task_pause(&self, id: &str, reason: Option<String>) -> ApiResult<MutationResult> {
        self.call("task.pause", json!({ "id_prefix": id, "reason": reason }))
    }

    pub fn task_resume(&self, id: &str) -> ApiResult<MutationResult> {
        self.call("task.resume", json!({ "id_prefix": id }))
    }

    pub fn task_block(&self, id: &str, reason: Option<String>) -> ApiResult<MutationResult> {
        self.call("task.block", json!({ "id_prefix": id, "reason": reason }))
    }

    pub fn task_cancel(&self, id: &str, reason: Option<String>) -> ApiResult<MutationResult> {
        self.call("task.cancel", json!({ "id_prefix": id, "reason": reason }))
    }

    pub fn task_fail(&self, id: &str, reason: Option<String>) -> ApiResult<MutationResult> {
        self.call("task.fail", json!({ "id_prefix": id, "reason": reason }))
    }

    pub fn task_rewind(&self, id: &str, to: &str, reason: &str) -> ApiResult<MutationResult> {
        self.call(
            "task.rewind",
            json!({ "id_prefix": id, "to": to, "reason": reason }),
        )
    }

    pub fn task_restate(
        &self,
        id: &str,
        title: Option<String>,
        description: Option<String>,
        reason: &str,
    ) -> ApiResult<MutationResult> {
        self.call(
            "task.restate",
            json!({ "id_prefix": id, "title": title, "description": description, "reason": reason }),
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
        self.call(
            "task.override",
            json!({ "id_prefix": id, "blockers": blocker, "rationale": rationale }),
        )
    }

    pub fn task_merge_record(&self, req: MergeRecordReq) -> ApiResult<MergeResult> {
        self.call("task.merge", json!(req))
    }

    pub fn task_ratify_empty_rework(
        &self,
        id: &str,
        rationale: Option<String>,
    ) -> ApiResult<RatifyResult> {
        self.call(
            "task.ratify_empty_rework",
            json!({ "id_prefix": id, "rationale": rationale }),
        )
    }

    pub fn task_project_set(&self, req: TaskProjectSetReq) -> ApiResult<TaskProjectSetOutcome> {
        self.call("task.project.set", json!(req))
    }

    pub fn task_project_backfill(&self, project: &str) -> ApiResult<TaskProjectBackfillOutcome> {
        self.call("task.project.backfill", json!({ "id_or_name": project }))
    }

    /// The async launch (REQ-AR-04): the RUN belongs to the server, so the
    /// handle comes back at once and the run keeps going when the console —
    /// or the window — goes away (REQ-SRV-07).
    pub fn task_run(&self, req: RunReq) -> ApiResult<RunStartOutcome> {
        self.call("task.run", json!(req))
    }

    // ---- artifacts ------------------------------------------------------

    pub fn artifact_list(&self, id_prefix: &str) -> ApiResult<Vec<ArtifactView>> {
        self.call("artifact.list", json!({ "id_prefix": id_prefix }))
    }

    pub fn artifact_bytes(&self, artifact_id: &str) -> ApiResult<Vec<u8>> {
        self.call("artifact.cat", json!({ "artifact_id": artifact_id }))
    }

    pub fn artifact_text(&self, artifact_id: &str) -> ApiResult<String> {
        self.call("artifact.cat_text", json!({ "artifact_id": artifact_id }))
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
        self.call("question.list", json!({ "id_prefix": id_prefix }))
    }

    pub fn question_ask(&self, req: AskReq) -> ApiResult<QuestionAsked> {
        self.call("question.ask", json!(req))
    }

    pub fn question_answer(
        &self,
        question_id: &str,
        text: &str,
    ) -> ApiResult<devai_api::AnsweredOutcome> {
        self.call(
            "question.answer",
            json!({ "question_id": question_id, "text": text }),
        )
    }

    // ---- roles / agents / contracts -------------------------------------

    pub fn role_list(&self) -> ApiResult<Vec<RoleDefinition>> {
        self.call("role.list", json!({}))
    }

    pub fn role_get(&self, slug: &str) -> ApiResult<Option<RoleDefinition>> {
        self.call("role.get", json!({ "slug": slug }))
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
        self.call("contract.get", json!({ "name": name, "version": version }))
    }

    // ---- executions -----------------------------------------------------

    pub fn exec_start(&self, req: ExecStartReq) -> ApiResult<ExecStarted> {
        self.call("exec.start", json!(req))
    }

    pub fn exec_finish(&self, exec_id: &str, summary: Option<String>) -> ApiResult<RoleExecution> {
        self.call(
            "exec.finish",
            json!({ "exec_id": exec_id, "summary": summary }),
        )
    }

    pub fn exec_fail(&self, exec_id: &str, error: &str) -> ApiResult<RoleExecution> {
        self.call("exec.fail", json!({ "exec_id": exec_id, "error": error }))
    }

    pub fn exec_cancel(&self, exec_id: &str, reason: Option<&str>) -> ApiResult<RoleExecution> {
        self.call(
            "exec.cancel",
            json!({ "exec_id": exec_id, "reason": reason }),
        )
    }

    pub fn exec_list(&self, task_ref: Option<&str>) -> ApiResult<Vec<ExecutionView>> {
        self.call("exec.list", json!({ "task": task_ref }))
    }

    pub fn exec_get(&self, exec_id: &str) -> ApiResult<RoleExecution> {
        self.call("exec.get", json!({ "exec_id": exec_id }))
    }

    pub fn exec_liveness(&self, exec_id: &str) -> ApiResult<LivenessView> {
        self.call("exec.liveness", json!({ "exec_id": exec_id }))
    }

    pub fn exec_reap(
        &self,
        task_ref: Option<&str>,
    ) -> ApiResult<Vec<devai_runtime::reclaim::Reclaimed>> {
        self.call("exec.reap", json!({ "task": task_ref }))
    }

    pub fn exec_transcript(
        &self,
        id_prefix: &str,
        execution: &str,
    ) -> ApiResult<ExecTranscriptView> {
        self.call(
            "exec.transcript",
            json!({ "id_prefix": id_prefix, "execution": execution }),
        )
    }

    // ---- usage / inbox / evaluation / sources ---------------------------

    pub fn usage_summary(
        &self,
        period: &str,
        group_by: &str,
        task_ref: Option<&str>,
    ) -> ApiResult<UsageSummaryView> {
        self.call(
            "usage.summary",
            json!({ "period": period, "group_by": group_by, "task": task_ref }),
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
        self.call(
            "source.slice",
            json!({ "id_prefix": id_prefix, "rev": rev, "path": path, "from": from, "to": to }),
        )
    }

    // ---- model bundles --------------------------------------------------

    pub fn model_snapshot(&self) -> ApiResult<ModelSnapshot> {
        self.call("model.snapshot", json!({}))
    }

    /// The id a NEW bundle will carry, derived by the SERVER (ASM-9): the
    /// window prints it verbatim instead of mirroring the rule.
    pub fn model_bundle_handle(&self, label: &str) -> ApiResult<BundleHandleView> {
        self.call("model.bundle_handle", json!({ "label": label }))
    }

    pub fn model_probe(&self, id: &str) -> ApiResult<ProbeView> {
        self.call("model.probe", json!({ "bundle_id": id }))
    }

    pub fn model_switch(&self, id: &str, reason: &str) -> ApiResult<SwitchResultView> {
        self.call("model.switch", json!({ "bundle_id": id, "reason": reason }))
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
        self.call(
            "model.bundle_delete",
            json!({ "bundle_id": id, "file_revision": file_revision }),
        )
    }

    // ---- profiles / bundles ---------------------------------------------

    pub fn profile_state(&self, project: &str) -> ApiResult<ProfileState> {
        self.call("profile.state", json!({ "project_id_or_name": project }))
    }

    pub fn profile_ratify(&self, req: ProfileRatifyReq) -> ApiResult<ProfileRatifyOutcome> {
        self.call("profile.ratify", json!(req))
    }

    pub fn profile_revoke(&self, req: ProfileRevokeReq) -> ApiResult<ProfileRevokeOutcome> {
        self.call("profile.revoke", json!(req))
    }

    pub fn export_bundle(&self, id_prefix: &str, out_dir: &Path) -> ApiResult<BundleManifest> {
        self.call(
            "export.bundle",
            json!({ "id_prefix": id_prefix, "out_dir": out_dir }),
        )
    }

    pub fn import_bundle(&self, dir: &Path) -> ApiResult<ImportOutcome> {
        self.call("import.bundle", json!({ "dir": dir }))
    }
}
