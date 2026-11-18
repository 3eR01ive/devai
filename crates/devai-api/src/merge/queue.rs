//! The queue (REQ-MM-01): accepted tasks with unmerged work, ordered by the
//! dependency graph, acceptance time as the only tie-break.
//!
//! Every fact is read ONCE per call: the merged set comes from one decision
//! query, the edges from one graph read, the acceptance clock from one grouped
//! event query — the queue is not a per-row fan-out on the store.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use devai_core::types::*;
use devai_runtime::merge_master::{self, Edge, GitRepo, OrderedRow};

use super::{
    Api, ApiError, ApiResult, MergeQueueReq, MergeQueueRowView, MergeQueueView, QueueFacts,
    QueueRow, UnavailableRow,
};

impl Api {
    /// The queue as stored data. Two reads produce the same rows in the same
    /// order — nothing here reads the clock for ordering.
    pub(crate) fn queue_facts(&self, repo: &Path) -> ApiResult<QueueFacts> {
        let base_ref = merge_master::current_branch(&GitRepo, repo)
            .map_err(super::git_refusal("текущая ветка"))?;
        let base_head = merge_master::head_of(&GitRepo, repo)
            .map_err(super::git_refusal("точка основной ветки"))?;
        let tasks = self.store.list_tasks()?;
        let merged = self.merged_tasks()?;
        let accepted = self.store.acceptance_times()?;
        let edges_by_task = self.dependency_edges()?;
        let (rows, unavailable) =
            self.queue_candidates(repo, &base_ref, &tasks, &merged, &accepted)?;
        let edges = queue_edges(&rows, &edges_by_task, &merged);
        Ok(QueueFacts {
            base_ref,
            base_head,
            rows,
            edges,
            unavailable,
        })
    }

    /// Accepted, unmerged work split into the placeable rows and the tasks whose
    /// branch is gone. Every fact is read from the maps above — no per-task
    /// store call (pf/io-churn).
    fn queue_candidates(
        &self,
        repo: &Path,
        base_ref: &str,
        tasks: &[devai_core::types::Task],
        merged: &BTreeSet<Id>,
        accepted: &BTreeMap<Id, Timestamp>,
    ) -> ApiResult<(Vec<QueueRow>, Vec<UnavailableRow>)> {
        let mut rows = Vec::new();
        let mut unavailable = Vec::new();
        for task in tasks {
            if task.state != TaskState::Accepted || merged.contains(&task.id) {
                continue;
            }
            let branch = devai_runtime::worktree::branch_name(task.id);
            if !merge_master::has_branch(&GitRepo, repo, &branch) {
                unavailable.push(missing_branch(task));
                continue;
            }
            rows.push(self.queue_row(repo, base_ref, task, branch, accepted)?);
        }
        Ok((rows, unavailable))
    }

    /// One placeable row: the start point read from git, the acceptance time
    /// from the map.
    fn queue_row(
        &self,
        repo: &Path,
        base_ref: &str,
        task: &devai_core::types::Task,
        branch: String,
        accepted: &BTreeMap<Id, Timestamp>,
    ) -> ApiResult<QueueRow> {
        Ok(QueueRow {
            name: task.display_sign(),
            // A git that cannot answer is an error here, not a row without a
            // start point (rl/error-handling); only «нет общей истории»
            // leaves the point unnamed.
            start_point: merge_master::start_point(&GitRepo, repo, &branch, base_ref)
                .map_err(super::git_refusal("точка старта ветки"))?,
            branch,
            accepted_at: accepted.get(&task.id).copied().unwrap_or(task.updated_at),
            task: task.clone(),
        })
    }

    pub(crate) fn ordered(
        &self,
        facts: &QueueFacts,
    ) -> ApiResult<(Vec<OrderedRow>, Option<String>)> {
        let candidates: Vec<merge_master::Candidate> = facts
            .rows
            .iter()
            .map(|row| merge_master::Candidate {
                task_id: row.task.id,
                name: row.name.clone(),
                branch: row.branch.clone(),
                accepted_at: row.accepted_at,
            })
            .collect();
        match merge_master::order(&candidates, &facts.edges) {
            Ok(rows) => Ok((rows, None)),
            Err(cycle) => Ok((Vec::new(), Some(self.cycle_note(facts, &cycle.tasks)))),
        }
    }

    fn cycle_note(&self, facts: &QueueFacts, tasks: &[Id]) -> String {
        let names: Vec<String> = tasks
            .iter()
            .map(|id| {
                facts
                    .rows
                    .iter()
                    .find(|row| row.task.id == *id)
                    .map(|row| format!("{} ({})", row.name, row.task.id))
                    .unwrap_or_else(|| id.to_string())
            })
            .collect();
        format!(
            "в графе зависимостей цикл: {}. Порядок вливания не существует, пока цикл стоит — разберите зависимости и запустите очередь заново.",
            names.join(", ")
        )
    }

    pub(crate) fn queue_view_unavailable(facts: &QueueFacts) -> Vec<MergeQueueRowView> {
        facts
            .unavailable
            .iter()
            .map(|row| MergeQueueRowView {
                task_id: row.task_id,
                name: row.name.clone(),
                branch: row.branch.clone(),
                start_point: None,
                status: merge_row_status::STOPPED.into(),
                status_word: merge_status_word(merge_row_status::STOPPED).to_string(),
                wait_on: Vec::new(),
                reason: Some(row.reason.clone()),
            })
            .collect()
    }

    /// One queue row: the graph fact, and — when a run already exists — the
    /// status that run gave this branch.
    fn queue_row_view(
        &self,
        facts: &QueueFacts,
        row: &OrderedRow,
        statuses: &BTreeMap<Id, (String, String)>,
    ) -> ApiResult<MergeQueueRowView> {
        let source = facts
            .rows
            .iter()
            .find(|source| source.task.id == row.candidate.task_id)
            .ok_or_else(|| {
                ApiError::refused(
                    "internal",
                    format!(
                        "строка {} исчезла из очереди между проходами",
                        row.candidate.task_id
                    ),
                )
            })?;
        let mut status = if row.wait_on.is_empty() {
            merge_row_status::READY.to_string()
        } else {
            merge_row_status::WAITING.to_string()
        };
        let mut reason = (!row.wait_on.is_empty()).then(|| self.waiting_reason(&row.wait_on));
        if let Some((run_status, explanation)) = statuses.get(&row.candidate.task_id) {
            status = run_status.clone();
            reason = Some(explanation.clone());
        }
        Ok(MergeQueueRowView {
            task_id: row.candidate.task_id,
            name: source.name.clone(),
            branch: source.branch.clone(),
            start_point: source.start_point.clone(),
            status_word: merge_status_word(&status).to_string(),
            status,
            wait_on: row.wait_on.clone(),
            reason,
        })
    }

    pub(crate) fn waiting_reason(&self, wait_on: &[Id]) -> String {
        format!(
            "ждёт вливания работы задач: {}",
            wait_on
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    /// The task→(status, explanation) map of the newest run, read once.
    fn latest_statuses(&self) -> ApiResult<BTreeMap<Id, (String, String)>> {
        let Some(run) = self.store.list_merge_runs()?.pop() else {
            return Ok(BTreeMap::new());
        };
        Ok(self
            .store
            .merge_run_items(run.id)?
            .into_iter()
            .map(|item| (item.task_id, (item.status, item.explanation)))
            .collect())
    }

    pub fn merge_queue(&self, req: MergeQueueReq) -> ApiResult<MergeQueueView> {
        let repo = self.merge_repo_path(&req.workspace)?;
        let facts = self.queue_facts(&repo)?;
        let (ordered, cycle) = self.ordered(&facts)?;
        let statuses = self.latest_statuses()?;
        let mut rows = Vec::with_capacity(ordered.len());
        for row in &ordered {
            rows.push(self.queue_row_view(&facts, row, &statuses)?);
        }
        let note = if rows.is_empty() {
            "в очереди нет принятых задач с невлитой работой".to_string()
        } else {
            format!(
                "порядок выведен из зависимостей, независимые — по времени приёмки; всего строк: {}",
                rows.len()
            )
        };
        let unavailable = Self::queue_view_unavailable(&facts);
        Ok(MergeQueueView {
            repo: repo.display().to_string(),
            base_ref: facts.base_ref,
            base_head: facts.base_head,
            rows,
            unavailable,
            cycle,
            note,
        })
    }
}

/// A task with no branch: not a queue row (the queue is «accepted WITH work»),
/// but never silent either — the view names it with the missing branch
/// (ratified Q5). Nothing is guessed about a point it might have started from.
fn missing_branch(task: &devai_core::types::Task) -> UnavailableRow {
    UnavailableRow {
        task_id: task.id,
        name: task.display_sign(),
        branch: devai_runtime::worktree::branch_name(task.id),
        reason: "ветка этой задачи не найдена в репозитории — вливать нечего; строка не ставится в очередь и не угадывается".into(),
    }
}

/// The dependency edges among the placeable rows. A dependency that is not
/// merged keeps the row waiting — its work is not in the baseline, no matter
/// which state its task sits in. A dependency INSIDE the queue is ordered
/// before it and propagates its own wait (transitive).
fn queue_edges(
    rows: &[QueueRow],
    edges_by_task: &BTreeMap<Id, Vec<Id>>,
    merged: &BTreeSet<Id>,
) -> Vec<Edge> {
    let mut edges = Vec::new();
    for row in rows {
        for dep in edges_by_task.get(&row.task.id).into_iter().flatten() {
            if !merged.contains(dep) {
                edges.push(Edge {
                    task: row.task.id,
                    needs: *dep,
                });
            }
        }
    }
    edges
}
