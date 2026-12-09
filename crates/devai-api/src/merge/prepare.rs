//! `merge.prepare` (REQ-MM-02/03/07): build ONE prepared set in the run's own
//! worktree, in queue order, and let the declared checks decide whether the
//! queue may continue.
//!
//! A red check STOPS the queue with the check's name: the rows that were not
//! attempted are stopped as a queue halt, not silently skipped.

use std::path::{Path, PathBuf};

use chrono::Utc;
use devai_core::types::*;
use devai_runtime::merge_master::{self, GitRepo, OrderedRow};
use devai_store::config::MergeTemplates;

use super::{Api, ApiError, ApiResult, MergePrepareReq, MergePrepareView, QueueFacts, QueueRow};

/// What one preparation produced: the cases it placed or stopped, the rows
/// that still wait, and the checks of the final state.
pub(crate) struct Prepared {
    pub(crate) items: Vec<MergeRunItem>,
    pub(crate) pending: Vec<serde_json::Value>,
    pub(crate) checks: Vec<MergeCheckOutcome>,
}

impl Api {
    /// The queue row a task names, or a loud refusal — the mapping is total by
    /// construction, and a broken invariant is an error, never a panic.
    pub(crate) fn row_of<'a>(&self, facts: &'a QueueFacts, task: Id) -> ApiResult<&'a QueueRow> {
        facts
            .rows
            .iter()
            .find(|row| row.task.id == task)
            .ok_or_else(|| {
                ApiError::refused(
                    "internal",
                    format!("задача {task} отсутствует в прочитанной очереди"),
                )
            })
    }

    /// An identical PREPARED/SIGNED set already exists for this exact baseline,
    /// queue and gate: reuse it instead of writing a second run (REQ-MM-07 AC5).
    fn reusable_run(
        &self,
        repo: &Path,
        facts: &QueueFacts,
        ordered: &[OrderedRow],
        templates: &MergeTemplates,
    ) -> ApiResult<Option<MergeRun>> {
        let wanted = attempted_rows(ordered);
        let declared = declared_checks(templates);
        let mut candidates = self.prepared_runs(repo, facts)?;
        candidates.reverse();
        for run in candidates {
            if self.same_set(&run, &wanted, &declared)? {
                return Ok(Some(run));
            }
        }
        Ok(None)
    }

    /// Every PREPARED/SIGNED run of THIS repository sitting on THIS baseline.
    fn prepared_runs(&self, repo: &Path, facts: &QueueFacts) -> ApiResult<Vec<MergeRun>> {
        Ok(self
            .store
            .list_merge_runs()?
            .into_iter()
            .filter(|run| {
                run.repo == repo.display().to_string()
                    && run.base_head == facts.base_head
                    && run.prepared_at.is_some()
                    && matches!(
                        run.status.as_str(),
                        merge_run_status::PREPARED | merge_run_status::SIGNED
                    )
            })
            .collect())
    }

    /// Is THIS run the same prepared set: the same attempted rows, the same
    /// DECLARED gate, and its prepared tree still on disk?
    fn same_set(
        &self,
        run: &MergeRun,
        wanted: &[Id],
        declared: &[(String, String)],
    ) -> ApiResult<bool> {
        let mut have: Vec<Id> = self
            .store
            .merge_run_items(run.id)?
            .into_iter()
            .map(|item| item.task_id)
            .collect();
        have.sort();
        let stored: Vec<(String, String)> = run
            .checks
            .iter()
            .map(|check| (check.name.clone(), check.command.clone()))
            .collect();
        Ok(have == wanted && declared == stored && Path::new(&run.preview_dir).exists())
    }

    pub fn merge_prepare(&self, req: MergePrepareReq) -> ApiResult<MergePrepareView> {
        let repo = self.merge_repo_path(&req.workspace)?;
        let facts = self.queue_facts(&repo)?;
        let (ordered, cycle) = self.ordered(&facts)?;
        if let Some(cycle) = cycle {
            return Err(ApiError::refused("merge_cycle", cycle));
        }
        if ordered.is_empty() {
            return Err(ApiError::refused(
                "empty_queue",
                "в очереди нет принятых задач с невлитой работой — готовить нечего",
            ));
        }
        let templates = self.merge_templates()?;
        if let Some(run) = self.reusable_run(&repo, &facts, &ordered, &templates)? {
            return self.view_of_run(&run, true);
        }
        let run = self.open_run(&repo, &facts)?;
        let prepared = self.prepare_all(&run, &facts, &ordered, &templates);
        let prepared = match prepared {
            Ok(prepared) => prepared,
            Err(error) => return Err(self.abandon_run(&repo, &run, error)),
        };
        self.finish_run(&run, &facts, &ordered, prepared)
    }

    /// Open the run row and its preview worktree — the baseline is untouched.
    fn open_run(&self, repo: &Path, facts: &QueueFacts) -> ApiResult<MergeRun> {
        let run_id = new_id();
        let preview_branch =
            merge_master::create_preview(&GitRepo, repo, self.home(), run_id, &facts.base_head)
                .map_err(super::git_refusal("создание подготовленного дерева"))?;
        let run = MergeRun {
            id: run_id,
            repo: repo.display().to_string(),
            base_ref: facts.base_ref.clone(),
            base_head: facts.base_head.clone(),
            preview_branch,
            preview_dir: merge_master::preview_dir(self.home(), run_id)
                .display()
                .to_string(),
            status: merge_run_status::PREPARED.into(),
            checks: Vec::new(),
            report: serde_json::Value::Null,
            signature_actor: None,
            signature_rationale: None,
            signed_base_head: None,
            signed_preview_head: None,
            signed_cases: Vec::new(),
            created_at: Utc::now(),
            prepared_at: None,
            signed_at: None,
            applied_at: None,
        };
        self.store.put_merge_run(&run)?;
        Ok(run)
    }

    /// A preparation that failed BEFORE a set existed leaves nothing behind:
    /// the preview tree is removed, the run is marked NEEDS_REBUILD and the
    /// reason is recorded. The cleanup's own failure is named, not swallowed.
    fn abandon_run(&self, repo: &Path, run: &MergeRun, error: ApiError) -> ApiError {
        let cleanup = merge_master::discard_preview(&GitRepo, repo, self.home(), run.id);
        let mut failed = run.clone();
        failed.status = merge_run_status::NEEDS_REBUILD.into();
        failed.report = serde_json::json!({ "error": error.to_string() });
        // The run's own record of the refusal is written even when the cleanup
        // fails; BOTH facts travel in the error a human reads.
        let recorded = self.store.update_merge_run(&failed).and_then(|()| {
            self.store.insert_event(
                None,
                event_kind::MERGE_RUN_REFUSED,
                &self.actor,
                serde_json::json!({ "run": run.id, "reason": error.to_string() }),
            )
        });
        let mut reason = error.to_string();
        if let Err(e) = recorded {
            reason.push_str(&format!("; отказ прогона не записан: {e}"));
        }
        if let Err(e) = cleanup {
            reason.push_str(&format!("; подготовленное дерево не удалено: {e}"));
        }
        ApiError::refused("merge_failed", reason)
    }

    /// Walk the queue in order. Independent rows keep going after a semantic
    /// stop; a RED check stops everything that was not attempted yet.
    fn prepare_all(
        &self,
        run: &MergeRun,
        facts: &QueueFacts,
        ordered: &[OrderedRow],
        templates: &MergeTemplates,
    ) -> ApiResult<Prepared> {
        let mut items: Vec<MergeRunItem> = Vec::new();
        let mut pending: Vec<serde_json::Value> = Vec::new();
        let mut checks: Vec<MergeCheckOutcome> = Vec::new();
        let mut halted_by: Option<(String, usize)> = None;
        for (index, row) in ordered.iter().enumerate() {
            let source = self.row_of(facts, row.candidate.task_id)?;
            if !row.wait_on.is_empty() {
                pending.push(self.waiting_entry(row, source));
                continue;
            }
            let item = self.prepare_case(run, index as u32, source, templates, &items)?;
            self.store.put_merge_run_item(&item)?;
            items.push(item);
            checks = merge_master::run_checks(Path::new(&run.preview_dir), &templates.checks);
            if let Some(red) = checks.iter().find(|check| !check.ok) {
                halted_by = Some((red.name.clone(), index + 1));
                break;
            }
        }
        if let Some((check, from)) = halted_by {
            self.halt_remaining(run, facts, ordered, from, &check, &mut items, &mut pending)?;
        }
        Ok(Prepared {
            items,
            pending,
            checks,
        })
    }

    /// A red check stops the queue: every row that was NOT attempted after it is
    /// stopped with the check's name, and the still-waiting rows stay waiting.
    #[allow(clippy::too_many_arguments)]
    fn halt_remaining(
        &self,
        run: &MergeRun,
        facts: &QueueFacts,
        ordered: &[OrderedRow],
        from: usize,
        check: &str,
        items: &mut Vec<MergeRunItem>,
        pending: &mut Vec<serde_json::Value>,
    ) -> ApiResult<()> {
        for (index, row) in ordered.iter().enumerate().skip(from) {
            let source = self.row_of(facts, row.candidate.task_id)?;
            if !row.wait_on.is_empty() {
                pending.push(self.waiting_entry(row, source));
                continue;
            }
            let item = self.halted_case(run, index as u32, source, check)?;
            self.store.put_merge_run_item(&item)?;
            items.push(item);
        }
        Ok(())
    }

    fn waiting_entry(&self, row: &OrderedRow, source: &QueueRow) -> serde_json::Value {
        serde_json::json!({
            "task_id": row.candidate.task_id,
            "name": source.name,
            "branch": source.branch,
            "wait_on": row.wait_on,
            "reason": format!(
                "работа задач {} ещё не влита — строка ждёт",
                row.wait_on.iter().map(|id| id.to_string()).collect::<Vec<_>>().join(", ")
            ),
        })
    }

    /// Persist the prepared set's outcome: the checks of the final state, the
    /// preview point, the human report and the prepared event.
    fn finish_run(
        &self,
        run: &MergeRun,
        facts: &QueueFacts,
        ordered: &[OrderedRow],
        prepared: Prepared,
    ) -> ApiResult<MergePrepareView> {
        let mut run = run.clone();
        let preview_path = PathBuf::from(&run.preview_dir);
        let preview_head = merge_master::head_of(&GitRepo, &preview_path)
            .map_err(super::git_refusal("точка подготовленного дерева"))?;
        run.checks = prepared.checks;
        run.prepared_at = Some(Utc::now());
        run.report = self.build_report(
            &run,
            facts,
            ordered,
            &prepared.items,
            &prepared.pending,
            Some(&preview_head),
        );
        self.store.update_merge_run(&run)?;
        self.store.insert_event(
            None,
            event_kind::MERGE_RUN_PREPARED,
            &self.actor,
            serde_json::json!({
                "run": run.id,
                "repo": run.repo,
                "base_ref": run.base_ref,
                "base_head": run.base_head,
                "preview_branch": run.preview_branch,
                "preview_head": preview_head,
                "cases": prepared.items.len(),
                "waiting": prepared.pending.len(),
                "checks": run.checks,
            }),
        )?;
        self.view_of_run(&run, false)
    }
}

/// The prepared set is the ATTEMPTED rows: a row whose dependency is not
/// merged was never placed and has no case.
fn attempted_rows(ordered: &[OrderedRow]) -> Vec<Id> {
    let mut rows: Vec<Id> = ordered
        .iter()
        .filter(|row| row.wait_on.is_empty())
        .map(|row| row.candidate.task_id)
        .collect();
    rows.sort();
    rows
}

/// The DECLARED gate as two runs compare it: the name and the command, in
/// declaration order.
fn declared_checks(templates: &MergeTemplates) -> Vec<(String, String)> {
    templates
        .checks
        .iter()
        .map(|check| (check.name.clone(), check.command.clone()))
        .collect()
}
