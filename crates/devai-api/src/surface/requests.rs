// Request models of the published operation surface (REQ-SRV-03).
//
// These structs ARE the API: the same type is what the server deserializes a
// call into, what each client builds its call out of, and what the OpenAPI
// request body is generated from (`schemars`). A field that is not here does
// not travel on the wire — the parser refuses it — so the published document
// cannot promise a shape the server would reject, and the server cannot
// accept a shape the document never declared.
//
// Operations whose request is already a published domain type (`TaskCreateReq`,
// `PublishReq`, `RoleDefinition`, `BundleFormInput`, …) use that type directly
// instead of a mirror: one model, one meaning.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use devai_core::types::Verdict;
/// AgentListReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentListReq {
    // no arguments
}

/// AgentStatusReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct AgentStatusReq {
    // no arguments
}

/// ArtifactCatReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactCatReq {
    pub artifact_id: String,
}

/// ArtifactCatTextReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactCatTextReq {
    pub artifact_id: String,
}

/// ArtifactListReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactListReq {
    pub id_prefix: String,
}

/// ContractGetReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ContractGetReq {
    pub name: String,
    pub version: u32,
}

/// EvalRulesReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct EvalRulesReq {
    // no arguments
}

/// ExecCancelReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecCancelReq {
    pub exec_id: String,
    pub reason: Option<String>,
}

/// ExecFailReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecFailReq {
    pub exec_id: String,
    pub error: String,
}

/// ExecFinishReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecFinishReq {
    pub exec_id: String,
    pub summary: Option<String>,
}

/// ExecGetReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecGetReq {
    pub exec_id: String,
}

/// ExecListReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecListReq {
    pub task: Option<String>,
}

/// ExecLivenessReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecLivenessReq {
    pub exec_id: String,
}

/// ExecReapReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecReapReq {
    pub task: Option<String>,
}

/// ExecTranscriptReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecTranscriptReq {
    pub id_prefix: String,
    pub execution: String,
}

/// ExportBundleReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExportBundleReq {
    pub id_prefix: String,
    /// Каталог, куда пишется бандл (абсолютный путь).
    pub out_dir: String,
}

/// ImportBundleReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ImportBundleReq {
    /// Каталог бандла для импорта (абсолютный путь).
    pub dir: String,
}

/// InboxSnapshotReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct InboxSnapshotReq {
    // no arguments
}

/// ModelBundleDeleteReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelBundleDeleteReq {
    pub bundle_id: String,
    pub file_revision: String,
}

/// ModelBundleHandleReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelBundleHandleReq {
    pub label: String,
}

/// ModelProbeReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelProbeReq {
    pub bundle_id: String,
}

/// ModelSnapshotReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelSnapshotReq {
    // no arguments
}

/// ModelSwitchReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ModelSwitchReq {
    pub bundle_id: String,
    pub reason: String,
}

/// ProfileStateReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProfileStateReq {
    pub project_id_or_name: String,
}

/// ProjectGetReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProjectGetReq {
    pub id_or_name: String,
}

/// ProjectListReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ProjectListReq {
    // no arguments
}

/// QuestionAnswerReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct QuestionAnswerReq {
    pub question_id: String,
    pub text: String,
}

/// QuestionListReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct QuestionListReq {
    pub id_prefix: String,
}

/// RoleGetReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RoleGetReq {
    pub slug: String,
}

/// RoleListReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct RoleListReq {
    // no arguments
}

/// SourceSliceReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SourceSliceReq {
    pub id_prefix: String,
    pub rev: String,
    pub path: String,
    pub from: u32,
    pub to: u32,
}

/// TaskAcceptReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskAcceptReq {
    pub id_prefix: String,
    pub rationale: Option<String>,
}

/// TaskActiveReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskActiveReq {
    // no arguments
}

/// TaskApproveReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskApproveReq {
    pub id_prefix: String,
    pub rationale: Option<String>,
}

/// TaskBlockReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskBlockReq {
    pub id_prefix: String,
    pub reason: Option<String>,
}

/// TaskCancelReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskCancelReq {
    pub id_prefix: String,
    pub reason: Option<String>,
}

/// TaskDecisionsReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskDecisionsReq {
    pub id_prefix: String,
}

/// TaskDependenciesReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskDependenciesReq {
    pub id_prefix: String,
}

/// TaskEpicsReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskEpicsReq {
    // no arguments
}

/// TaskEventsReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskEventsReq {
    pub id_prefix: String,
    pub limit: Option<usize>,
}

/// TaskFailReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskFailReq {
    pub id_prefix: String,
    pub reason: Option<String>,
}

/// TaskGetReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskGetReq {
    pub id_prefix: String,
}

/// TaskGraphReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskGraphReq {
    // no arguments
}

/// TaskListReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskListReq {
    // no arguments
}

/// TaskOverrideReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskOverrideReq {
    pub id_prefix: String,
    pub rationale: Option<String>,
    pub blockers: Vec<String>,
}

/// TaskPauseReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskPauseReq {
    pub id_prefix: String,
    pub reason: Option<String>,
}

/// TaskProgressReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskProgressReq {
    pub id_prefix: String,
}

/// TaskProjectBackfillReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskProjectBackfillReq {
    pub id_or_name: String,
}

/// TaskRatifyEmptyReworkReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskRatifyEmptyReworkReq {
    pub id_prefix: String,
    pub rationale: Option<String>,
}

/// TaskRejectReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskRejectReq {
    pub id_prefix: String,
    pub rationale: Option<String>,
}

/// TaskReportReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskReportReq {
    pub id_prefix: String,
}

/// TaskRestateReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskRestateReq {
    pub id_prefix: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub reason: String,
}

/// TaskResumeReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskResumeReq {
    pub id_prefix: String,
}

/// TaskReturnReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskReturnReq {
    pub id_prefix: String,
    pub rationale: Option<String>,
}

/// ExecContinueReq — «продолжить»: тот же прогон той же сессией драйвера.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ExecContinueReq {
    pub exec_id: String,
}

/// UsageBudgetSetReq — правка объявленных бюджетов дома актом человека.
/// `None` — не менять уровень; `0` — снять лимит; причина обязательна.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UsageBudgetSetReq {
    pub day: Option<u64>,
    pub reason: String,
    pub run: Option<u64>,
    pub task: Option<u64>,
}

/// TaskUnreturnReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskUnreturnReq {
    pub id_prefix: String,
    pub rationale: Option<String>,
}

/// TaskReviewReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskReviewReq {
    pub id_prefix: String,
    pub summary: Option<String>,
    pub verdict: Verdict,
}

/// TaskRewindReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskRewindReq {
    pub id_prefix: String,
    pub to: String,
    pub reason: String,
}

/// TaskSignatureReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskSignatureReq {
    pub id_prefix: String,
}

/// TaskStartReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskStartReq {
    pub id_prefix: String,
}

/// TaskStatusReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskStatusReq {
    pub id_prefix: String,
}

/// TaskUsageReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskUsageReq {
    pub id_prefix: String,
}

/// TaskWorkspaceChangesReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskWorkspaceChangesReq {
    pub id_prefix: String,
    /// Сузить диапазон до коммита ВЫБРАННОГО прогона: без него все прогоны
    /// показывали бы работу последнего (16.11).
    pub execution: Option<String>,
}

/// TaskWorkspaceDiffFullReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskWorkspaceDiffFullReq {
    pub id_prefix: String,
    pub path: String,
    pub execution: Option<String>,
}

/// TaskWorkspaceDiffReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskWorkspaceDiffReq {
    pub id_prefix: String,
    pub path: String,
    pub execution: Option<String>,
}

/// TaskWorkspaceLiveDiffReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskWorkspaceLiveDiffReq {
    pub id_prefix: String,
    pub path: String,
}

/// TaskWorkspaceLiveReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct TaskWorkspaceLiveReq {
    pub id_prefix: String,
}

/// UsageOverviewReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UsageOverviewReq {
    // no arguments
}

/// UsageSummaryReq
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct UsageSummaryReq {
    pub period: String,
    pub group_by: String,
    pub task: Option<String>,
}
