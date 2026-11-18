//! The merge-master plane (task 01a1a40a): the queue of accepted branches, the
//! prepared set, the signature and the one application act.
//!
//! The division of labour is the requirement's own: `devai_runtime::merge_master`
//! knows the repository and the three declared transformations, this plane knows
//! the STORE (which tasks are accepted and unmerged, which dependencies stand,
//! what the human ratified) and the PROTOCOL (one class before any edit, a
//! question addressed to the run, one signature over one prepared set, a
//! decision row per applied case). No workflow state of any task is moved: an
//! accepted task stays accepted — the collision is a property of the merge, not
//! a defect of the work (REQ-MM-11).
//!
//! Preparation writes ONLY into the run's own worktree (`merge-runs/<run>`), so
//! the baseline is not moved by a single commit before the operator signs
//! (REQ-MM-07). The signature binds the exact baseline and preview points plus
//! every prepared case; applying is a fast-forward of the baseline to that
//! tree, and any drift between the two is a refusal with a recorded reason
//! (ratified Q4: no silent re-apply).
//!
//! The module is split by step — queue, preparation, one case, the reads, the
//! two human acts, the report — so every function is one step of the protocol
//! and reads top to bottom.

mod cases;
mod human;
mod prepare;
mod queue;
mod report;
mod views;
mod words;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use devai_core::types::*;
use devai_runtime::merge_master::{self, Edge, GitRepo};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Api, ApiError, ApiResult, SessionKind};

// ---------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------

/// `merge.queue`: the repository whose checked-out branch is the baseline.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeQueueReq {
    pub workspace: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeQueueRowView {
    pub task_id: Id,
    pub name: String,
    pub branch: String,
    pub start_point: Option<String>,
    pub status: String,
    /// `status` in the operator's words — computed once, by this plane
    /// (`devai_core::types::merge_status_word`), and printed verbatim by every surface (mt/dry).
    pub status_word: String,
    pub wait_on: Vec<Id>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeQueueView {
    pub repo: String,
    pub base_ref: String,
    pub base_head: String,
    /// The stored queue, in the order the run will place it.
    pub rows: Vec<MergeQueueRowView>,
    /// Accepted tasks whose work can never be placed because the branch is
    /// gone. Named, never silently dropped (ratified Q5).
    pub unavailable: Vec<MergeQueueRowView>,
    /// Set when the graph holds a cycle: the queue cannot be ordered and the
    /// run would stop, so no run exists (REQ-MM-01 AC5).
    pub cycle: Option<String>,
    pub note: String,
}

/// `merge.prepare`: builds (or reuses) the prepared set for one baseline.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergePrepareReq {
    pub workspace: String,
}

/// The «влить» button: what it will do and whether it is available, in the
/// platform's own words (REQ-MM-08 AC4/5).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeButtonView {
    pub label: String,
    pub available: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeTotals {
    pub prepared: u32,
    pub merged: u32,
    pub stopped: u32,
    pub waiting: u32,
    pub unavailable: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergePrepareView {
    pub run: MergeRun,
    /// The run's status in the operator's words (`devai_core::types::merge_status_word`).
    pub run_status_word: String,
    /// Why the set cannot be SIGNED right now, in words; `None` — it can. A
    /// SIGNED set is refused a second signature and is applied from here.
    pub sign_block: Option<String>,
    pub items: Vec<MergeRunItem>,
    pub questions: Vec<MergeRunQuestion>,
    pub unavailable: Vec<MergeQueueRowView>,
    pub button: MergeButtonView,
    pub totals: MergeTotals,
    /// True when an identical prepared set already existed and was returned
    /// instead of a second run (REQ-MM-07 AC5: no duplicate facts).
    pub reused: bool,
    pub note: String,
}

/// One file a case changed, with the readable diff from the case's own points.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeCaseFileView {
    pub path: String,
    pub status: String,
    pub diff: String,
    /// Set when the diff could not be read: an empty `diff` must never stand
    /// for "no changes" (rel/error-context).
    pub diff_error: Option<String>,
}

/// One case as the operator reads it: what it was, what it became and why.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeCaseView {
    pub task_id: Id,
    pub name: String,
    pub branch: String,
    pub status: String,
    /// `status` and `class` in the operator's words, computed HERE — the
    /// console and the window print them and keep no copy of their own.
    pub status_word: String,
    pub class_word: String,
    pub class: Option<String>,
    pub template: Option<String>,
    pub explanation: String,
    pub diagnosis: serde_json::Value,
    /// The prepared point the class was measured against (REQ-MM-10 AC2).
    pub probed_against: Option<String>,
    pub files: Vec<MergeCaseFileView>,
    pub commit: Option<String>,
    pub question: Option<MergeRunQuestion>,
}

/// `merge.preview` / `merge.show`: the prepared set with its diffs, its
/// explanations and the button.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergePreviewView {
    pub run: MergeRun,
    /// The run's status in the operator's words (`devai_core::types::merge_status_word`).
    pub run_status_word: String,
    /// Why the set cannot be SIGNED right now, in words; `None` — it can (the
    /// ONE rule, `words::sign_block`: the hold button, the signature's own
    /// refusal and both surfaces read it).
    pub sign_block: Option<String>,
    pub base_ref: String,
    pub base_head: String,
    pub preview_head: Option<String>,
    /// Set when the prepared tree's point could not be read while the tree
    /// itself exists: an unreadable point is a fact, not «—» (rel/error-context).
    pub preview_head_error: Option<String>,
    pub preview_dir: String,
    pub items: Vec<MergeCaseView>,
    pub unavailable: Vec<MergeQueueRowView>,
    pub waiting: Vec<serde_json::Value>,
    pub questions: Vec<MergeRunQuestion>,
    pub checks: Vec<MergeCheckOutcome>,
    pub button: MergeButtonView,
    pub totals: MergeTotals,
    pub report: serde_json::Value,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergePreviewReq {
    /// Full run id (or unique prefix). Absent: the newest run of this home.
    pub run: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeSignReq {
    pub run: String,
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeApplyReq {
    pub run: String,
    pub rationale: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeAnswerReq {
    pub run: String,
    /// The case the question is about; absent when `question` names the row.
    pub task: Option<String>,
    pub question: Option<String>,
    pub answer: String,
}

// ---------------------------------------------------------------------------
// The queue facts, read ONCE per call
// ---------------------------------------------------------------------------

/// One accepted task whose branch must be placed.
pub(crate) struct QueueRow {
    pub(crate) task: Task,
    pub(crate) name: String,
    pub(crate) branch: String,
    pub(crate) start_point: Option<String>,
    pub(crate) accepted_at: Timestamp,
}

/// Accepted work that cannot be placed at all: the branch is gone. A row of
/// its own so the operator SEES it instead of wondering where the task went.
pub(crate) struct UnavailableRow {
    pub(crate) task_id: Id,
    pub(crate) name: String,
    pub(crate) branch: String,
    pub(crate) reason: String,
}

pub(crate) struct QueueFacts {
    pub(crate) base_ref: String,
    pub(crate) base_head: String,
    pub(crate) rows: Vec<QueueRow>,
    pub(crate) edges: Vec<Edge>,
    pub(crate) unavailable: Vec<UnavailableRow>,
}

pub(crate) fn git_refusal(what: &str) -> impl Fn(merge_master::MergeError) -> ApiError + '_ {
    move |e| ApiError::refused("git", format!("{what}: {e}"))
}

impl Api {
    /// The repository to integrate into, canonicalised so two calls naming the
    /// same directory build one queue.
    fn merge_repo_path(&self, workspace: &str) -> ApiResult<PathBuf> {
        let repo = std::fs::canonicalize(workspace).unwrap_or_else(|_| PathBuf::from(workspace));
        if !merge_master::is_git_repo(&GitRepo, &repo) {
            return Err(ApiError::refused(
                "not_a_git_repo",
                format!(
                    "{} не является git-репозиторием — вливать некуда",
                    repo.display()
                ),
            ));
        }
        Ok(repo)
    }

    /// The declared templates, validated against the executor's ONE vocabulary
    /// before a single probe runs (REQ-MM-05 AC2). An unknown marker or
    /// transform, a mismatched pair or a missing transform parameter refuses
    /// here, naming the key.
    fn merge_templates(&self) -> ApiResult<devai_store::config::MergeTemplates> {
        let templates =
            devai_store::config::load_merge_templates(&self.config_dir().join("workflow"))?;
        merge_master::validate_declared(&templates)
            .map_err(|reason| ApiError::refused("merge_templates", reason))?;
        Ok(templates)
    }

    fn human_only(&self, act: &str) -> ApiResult<()> {
        if self.session == SessionKind::Human {
            return Ok(());
        }
        Err(ApiError::refused(
            "human_only",
            format!(
                "{act} — акт человека: сессия, из которой пришёл вызов, является прогоном роли, а не рукой оператора. Подпись и вливание не создаются ни движком, ни ролью, ни агентом."
            ),
        ))
    }

    fn merge_reason(rationale: Option<&str>, act: &str) -> ApiResult<String> {
        rationale
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                ApiError::refused(
                    "bad_request",
                    format!(
                        "`--rationale` обязателен: {act} записывает, ПОЧЕМУ оператор так решил"
                    ),
                )
            })
    }

    /// Tasks whose work is already in the baseline: the stored merge decision
    /// is the ONLY mark (`rework_merge`, the row the human merge gate writes) —
    /// read ONCE for the whole queue, not once per task.
    fn merged_tasks(&self) -> ApiResult<BTreeSet<Id>> {
        let rows = self.store.decisions_by_kind(decision_kind::REWORK_MERGE)?;
        Ok(rows
            .into_iter()
            .filter(|d| d.verdict == Verdict::Approved)
            .map(|d| d.task_id)
            .collect())
    }

    /// The outgoing ACTIVE edges of every task, in ONE graph read.
    fn dependency_edges(&self) -> ApiResult<BTreeMap<Id, Vec<Id>>> {
        let nodes = self.store.dependency_graph()?;
        Ok(nodes
            .into_iter()
            .map(|node| {
                (
                    node.task.id,
                    node.dependencies
                        .into_iter()
                        .map(|edge| edge.depends_on_id)
                        .collect(),
                )
            })
            .collect())
    }
}
