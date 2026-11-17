//! The merge-master plane (task 01a1a40a): the queue of accepted branches, the
//! prepared set, the signature and the one application act.
//!
//! The division of labour is the requirement's own: `devai_runtime::merge_master`
//! knows git and the three declared transformations, this plane knows the STORE
//! (which tasks are accepted and unmerged, which dependencies stand, what the
//! human ratified) and the PROTOCOL (one class before any edit, a question
//! addressed to the run, one signature over one prepared set, a decision row per
//! applied case). No workflow state of any task is moved: an accepted task stays
//! accepted — the collision is a property of the merge, not a defect of the work
//! (REQ-MM-11).
//!
//! Preparation writes ONLY into the run's own worktree (`merge/preview/<run>`),
//! so the baseline is not moved by a single commit before the operator signs
//! (REQ-MM-07). The signature binds the exact baseline and preview points plus
//! every prepared case; applying is a fast-forward of the baseline to that tree,
//! and any drift between the two is a refusal with a recorded reason (ratified
//! Q4: no silent re-apply).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use chrono::Utc;
use devai_core::types::*;
use devai_runtime::merge_master::{self, Class, Edge, OrderedRow, Probe};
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
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergePrepareView {
    pub run: MergeRun,
    pub items: Vec<MergeRunItem>,
    pub questions: Vec<MergeRunQuestion>,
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
}

/// One case as the operator reads it: what it was, what it became and why.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergeCaseView {
    pub task_id: Id,
    pub name: String,
    pub branch: String,
    pub status: String,
    pub class: Option<String>,
    pub template: Option<String>,
    pub explanation: String,
    pub diagnosis: serde_json::Value,
    pub files: Vec<MergeCaseFileView>,
    pub commit: Option<String>,
    pub question: Option<MergeRunQuestion>,
}

/// `merge.preview` / `merge.show`: the prepared set with its diffs, its
/// explanations and the button.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct MergePreviewView {
    pub run: MergeRun,
    pub base_ref: String,
    pub base_head: String,
    pub preview_head: Option<String>,
    pub preview_dir: String,
    pub items: Vec<MergeCaseView>,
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
// The queue facts
// ---------------------------------------------------------------------------

struct QueueFacts {
    base_ref: String,
    base_head: String,
    rows: Vec<QueueRow>,
    edges: Vec<Edge>,
}

struct QueueRow {
    task: Task,
    name: String,
    branch: String,
    start_point: Option<String>,
    accepted_at: chrono::DateTime<Utc>,
}

impl Api {
    fn merge_repo_path(&self, workspace: &str) -> ApiResult<PathBuf> {
        // Canonicalize: the run's stored repository must compare equal to the
        // next call's path (relative vs absolute is not a different queue).
        let repo = std::fs::canonicalize(workspace).unwrap_or_else(|_| PathBuf::from(workspace));
        if !merge_master::is_git_repo(&repo) {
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

    fn merge_templates(&self) -> ApiResult<devai_store::config::MergeTemplates> {
        Ok(devai_store::config::load_merge_templates(
            &self.config_dir().join("workflow"),
        )?)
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
            .filter(|s| !s.is_empty())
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

    /// Which tasks already have their work in the baseline: the stored merge
    /// decision is the ONLY mark (`rework_merge`), the same row the human merge
    /// gate writes.
    fn merged_tasks(&self, tasks: &[Task]) -> ApiResult<BTreeSet<Id>> {
        let mut merged = BTreeSet::new();
        for task in tasks {
            if self
                .store
                .list_decisions(task.id)?
                .iter()
                .any(|d| d.kind == decision_kind::REWORK_MERGE && d.verdict == Verdict::Approved)
            {
                merged.insert(task.id);
            }
        }
        Ok(merged)
    }

    fn acceptance_time(&self, task: &Task) -> ApiResult<chrono::DateTime<Utc>> {
        let events = self.store.all_events_for_task(task.id)?;
        Ok(events
            .iter()
            .filter(|e| e.kind == event_kind::TASK_ACCEPTED)
            .map(|e| e.created_at)
            .min()
            .unwrap_or(task.updated_at))
    }

    /// The queue as stored data: accepted tasks whose branch exists and whose
    /// work is not in the baseline yet, plus the dependency shape among them.
    /// Two reads produce the same rows in the same order — nothing here reads
    /// the clock for ordering (REQ-MM-01 AC2).
    fn queue_facts(&self, repo: &Path) -> ApiResult<QueueFacts> {
        let base_ref = merge_master::current_branch(repo)
            .map_err(|e| ApiError::refused("git", e.to_string()))?;
        let base_head =
            merge_master::head_of(repo).map_err(|e| ApiError::refused("git", e.to_string()))?;
        let tasks = self.store.list_tasks()?;
        let merged = self.merged_tasks(&tasks)?;
        let mut rows = Vec::new();
        for task in &tasks {
            if task.state != TaskState::Accepted || merged.contains(&task.id) {
                continue;
            }
            let branch = devai_runtime::worktree::branch_name(task.id);
            if !merge_master::has_branch(repo, &branch) {
                // No branch — no work to merge. Not a queue row: the queue is
                // "accepted WITH unmerged work", and nothing is invented.
                continue;
            }
            rows.push(QueueRow {
                task: task.clone(),
                name: task.display_sign(),
                start_point: merge_master::start_point(repo, &branch, &base_ref),
                branch,
                accepted_at: self.acceptance_time(task)?,
            });
        }
        let mut edges = Vec::new();
        let mut candidates = Vec::new();
        for row in &rows {
            candidates.push(merge_master::Candidate {
                task_id: row.task.id,
                name: row.name.clone(),
                branch: row.branch.clone(),
                accepted_at: row.accepted_at,
            });
            for dep in self.store.task_dependencies(row.task.id)? {
                // A dependency that is not merged keeps the row waiting — its
                // work is not in the baseline, no matter which state its task
                // sits in. A dependency INSIDE the queue is ordered before it
                // by the run itself (the cumulative state is what it probes).
                if !merged.contains(&dep.depends_on_id) {
                    edges.push(Edge {
                        task: row.task.id,
                        needs: dep.depends_on_id,
                    });
                }
            }
        }
        Ok(QueueFacts {
            base_ref,
            base_head,
            rows,
            edges,
        })
    }

    fn ordered(&self, facts: &QueueFacts) -> ApiResult<(Vec<OrderedRow>, Option<String>)> {
        let candidates: Vec<merge_master::Candidate> = facts
            .rows
            .iter()
            .map(|r| merge_master::Candidate {
                task_id: r.task.id,
                name: r.name.clone(),
                branch: r.branch.clone(),
                accepted_at: r.accepted_at,
            })
            .collect();
        match merge_master::order(&candidates, &facts.edges) {
            Ok(rows) => Ok((rows, None)),
            Err(cycle) => {
                let names: Vec<String> = cycle
                    .tasks
                    .iter()
                    .map(|id| {
                        facts
                            .rows
                            .iter()
                            .find(|r| r.task.id == *id)
                            .map(|r| format!("{} ({})", r.name, r.task.id))
                            .unwrap_or_else(|| id.to_string())
                    })
                    .collect();
                Ok((
                    Vec::new(),
                    Some(format!(
                        "в графе зависимостей цикл: {}. Порядок вливания не существует, пока цикл стоит — разберите зависимости и запустите очередь заново.",
                        names.join(", ")
                    )),
                ))
            }
        }
    }

    // -----------------------------------------------------------------------
    // merge.queue
    // -----------------------------------------------------------------------

    pub fn merge_queue(&self, req: MergeQueueReq) -> ApiResult<MergeQueueView> {
        let repo = self.merge_repo_path(&req.workspace)?;
        let facts = self.queue_facts(&repo)?;
        let (ordered, cycle) = self.ordered(&facts)?;
        let latest = self.store.list_merge_runs()?.pop();
        let mut rows = Vec::new();
        for row in &ordered {
            let source = facts
                .rows
                .iter()
                .find(|r| r.task.id == row.candidate.task_id)
                .expect("ordered rows come from the queue");
            let mut status = if row.wait_on.is_empty() {
                merge_row_status::READY.to_string()
            } else {
                merge_row_status::WAITING.to_string()
            };
            let mut reason = (!row.wait_on.is_empty()).then(|| {
                format!(
                    "ждёт вливания работы задач: {}",
                    row.wait_on
                        .iter()
                        .map(|id| id.to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            });
            if let Some(run) = &latest {
                if let Some(item) = self
                    .store
                    .merge_run_items(run.id)?
                    .into_iter()
                    .find(|i| i.task_id == row.candidate.task_id)
                {
                    status = item.status;
                    reason = Some(item.explanation);
                }
            }
            rows.push(MergeQueueRowView {
                task_id: row.candidate.task_id,
                name: source.name.clone(),
                branch: source.branch.clone(),
                start_point: source.start_point.clone(),
                status,
                wait_on: row.wait_on.clone(),
                reason,
            });
        }
        let note = if rows.is_empty() {
            "в очереди нет принятых задач с невлитой работой".to_string()
        } else {
            format!(
                "порядок выведен из зависимостей, независимые — по времени приёмки; всего строк: {}",
                rows.len()
            )
        };
        Ok(MergeQueueView {
            repo: repo.display().to_string(),
            base_ref: facts.base_ref,
            base_head: facts.base_head,
            rows,
            cycle,
            note,
        })
    }

    // -----------------------------------------------------------------------
    // merge.prepare
    // -----------------------------------------------------------------------

    /// An identical PREPARED/SIGNED set already exists for this exact baseline
    /// and queue: reuse it instead of writing a second run (REQ-MM-07 AC5).
    fn reusable_run(
        &self,
        repo: &Path,
        facts: &QueueFacts,
        ordered: &[OrderedRow],
        templates: &devai_store::config::MergeTemplates,
    ) -> ApiResult<Option<MergeRun>> {
        // The prepared set is the ATTEMPTED rows: a row whose dependency is not
        // merged was never placed and has no case, so it is not part of the
        // identity of the set (it waits in the report instead).
        let wanted: Vec<Id> = ordered
            .iter()
            .filter(|r| r.wait_on.is_empty())
            .map(|r| r.candidate.task_id)
            .collect();
        let mut candidates: Vec<MergeRun> = self
            .store
            .list_merge_runs()?
            .into_iter()
            .filter(|run| {
                run.repo == repo.display().to_string()
                    && run.base_head == facts.base_head
                    && run.prepared_at.is_some()
                    && (run.status == merge_run_status::PREPARED
                        || run.status == merge_run_status::SIGNED)
            })
            .collect();
        candidates.reverse();
        for run in candidates {
            let items = self.store.merge_run_items(run.id)?;
            let mut have: Vec<Id> = items.iter().map(|i| i.task_id).collect();
            let mut want = wanted.clone();
            have.sort();
            want.sort();
            let declared: Vec<(String, String)> = templates
                .checks
                .iter()
                .map(|c| (c.name.clone(), c.command.clone()))
                .collect();
            let stored: Vec<(String, String)> = run
                .checks
                .iter()
                .map(|c| (c.name.clone(), c.command.clone()))
                .collect();
            if have == want && declared == stored && Path::new(&run.preview_dir).exists() {
                return Ok(Some(run));
            }
        }
        Ok(None)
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
        let run_id = new_id();
        let preview_branch =
            merge_master::create_preview(&repo, self.home(), run_id, &facts.base_head)
                .map_err(|e| ApiError::refused("git", e.to_string()))?;
        let preview_dir = merge_master::preview_dir(self.home(), run_id);
        let mut run = MergeRun {
            id: run_id,
            repo: repo.display().to_string(),
            base_ref: facts.base_ref.clone(),
            base_head: facts.base_head.clone(),
            preview_branch,
            preview_dir: preview_dir.display().to_string(),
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

        let mut items: Vec<MergeRunItem> = Vec::new();
        let mut pending: Vec<serde_json::Value> = Vec::new();
        for (ord, row) in ordered.iter().enumerate() {
            let source = facts
                .rows
                .iter()
                .find(|r| r.task.id == row.candidate.task_id)
                .expect("ordered rows come from the queue");
            if !row.wait_on.is_empty() {
                pending.push(serde_json::json!({
                    "task_id": row.candidate.task_id,
                    "name": source.name,
                    "branch": source.branch,
                    "wait_on": row.wait_on,
                    "reason": format!(
                        "работа задач {} ещё не влита — строка ждёт",
                        row.wait_on.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(", ")
                    ),
                }));
                continue;
            }
            let item =
                self.prepare_case(&preview_dir, run_id, ord as u32, source, &templates, &items)?;
            self.store.put_merge_run_item(&item)?;
            items.push(item);
        }

        // The gates run over the WHOLE prepared tree, after the last case: a
        // green set is the only thing that opens the signature (REQ-MM-03 AC5).
        run.checks = merge_master::run_checks(&preview_dir, &templates.checks);
        let preview_head = merge_master::head_of(&preview_dir).ok();
        run.prepared_at = Some(Utc::now());
        run.report = self.build_report(
            &run,
            &facts,
            &ordered,
            &items,
            &pending,
            preview_head.as_deref(),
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
                "cases": items.len(),
                "waiting": pending.len(),
            }),
        )?;
        self.view_of_run(&run, false)
    }

    /// Prepare ONE case: probe, classify, then — and only then — edit the
    /// prepared tree. A collision that first surfaces during placement is
    /// re-classified before any edit; an unresolvable one stops the row while
    /// the independent rows keep going (REQ-MM-02 AC3, REQ-MM-06 AC5).
    #[allow(clippy::too_many_arguments)]
    fn prepare_case(
        &self,
        preview: &Path,
        run_id: Id,
        ord: u32,
        source: &QueueRow,
        templates: &devai_store::config::MergeTemplates,
        prepared: &[MergeRunItem],
    ) -> ApiResult<MergeRunItem> {
        let branch = source.branch.clone();
        let into_before =
            merge_master::head_of(preview).map_err(|e| ApiError::refused("git", e.to_string()))?;
        let probe = match merge_master::probe(preview, &into_before, &branch) {
            Ok(probe) => probe,
            Err(e) => {
                // Ratified Q5: a branch that cannot be placed is stopped with a
                // diagnosis — the start point is never guessed.
                let explanation = format!(
                    "Ветка «{}» не найдена в репозитории или у неё нет общей истории с подготовленным набором ({}). Ничего не изменено: гадать, откуда она выросла, нельзя.",
                    source.name, e
                );
                let mut item = MergeRunItem {
                    run_id,
                    task_id: source.task.id,
                    ord,
                    name: source.name.clone(),
                    branch,
                    start_point: source.start_point.clone(),
                    status: merge_row_status::STOPPED.into(),
                    class: Some(merge_class::SEMANTIC.into()),
                    template: None,
                    explanation,
                    diagnosis: serde_json::json!({
                        "reason": e.to_string(),
                        "into_before": into_before,
                    }),
                    into_before: Some(into_before),
                    into_after: None,
                    commit: None,
                };
                self.stop_case_events(&mut item, &[])?;
                return Ok(item);
            }
        };
        let mut class = merge_master::classify(preview, &probe, templates);
        let mut placement_note: Option<String> = None;
        // At most one re-classification: a second surprise is not a template's
        // business any more.
        for attempt in 0..2 {
            match class.clone() {
                Class::Clean { fast_forward } => {
                    let subject = format!("devai: merge-master: {} ({branch})", source.name);
                    match merge_master::integrate_clean(preview, &probe, &subject) {
                        Ok((before, after)) => {
                            let mut item = self.case_item(
                                run_id,
                                ord,
                                source,
                                &probe,
                                merge_class::CLEAN,
                                None,
                                merge_master::explain_clean(&source.name, fast_forward),
                                serde_json::json!({
                                    "fast_forward": fast_forward,
                                    "into_before": before,
                                    "into_after": after,
                                    "conflicted": Vec::<String>::new(),
                                }),
                                Some(after.clone()),
                            );
                            item.into_before = Some(before);
                            item.commit = Some(after);
                            self.integrated_event(&item, &probe, fast_forward)?;
                            return Ok(item);
                        }
                        Err(e) => {
                            merge_master::abort_merge(preview);
                            merge_master::reset_hard(preview, &into_before);
                            placement_note = Some(e.to_string());
                            break;
                        }
                    }
                }
                Class::Mechanical(template) => {
                    match merge_master::begin_mechanical(preview, &probe) {
                        Ok(()) => {
                            match merge_master::resolve(preview, &probe, &template) {
                                Ok(paths) => {
                                    // REQ-MM-04 AC5: a transform may touch ONLY
                                    // its declared area; anything outside is a
                                    // refusal, and the case falls to semantic.
                                    let outside: Vec<&String> = paths
                                        .iter()
                                        .filter(|p| {
                                            !template
                                                .scope
                                                .iter()
                                                .any(|g| devai_store::config::glob_match(g, p))
                                        })
                                        .collect();
                                    if !outside.is_empty() {
                                        merge_master::abort_merge(preview);
                                        merge_master::reset_hard(preview, &into_before);
                                        placement_note = Some(format!(
                                            "шаблон `{}` вышел за объявленную область: {}",
                                            template.name,
                                            outside
                                                .iter()
                                                .map(|p| p.as_str())
                                                .collect::<Vec<_>>()
                                                .join(", ")
                                        ));
                                        break;
                                    }
                                    if let Err(e) = merge_master::assert_no_markers(preview, &paths)
                                    {
                                        merge_master::abort_merge(preview);
                                        merge_master::reset_hard(preview, &into_before);
                                        placement_note = Some(e.to_string());
                                        break;
                                    }
                                    match merge_master::commit_mechanical(
                                        preview, &branch, &template, run_id,
                                    ) {
                                        Ok((before, after)) => {
                                            let mut item = self.case_item(
                                                run_id,
                                                ord,
                                                source,
                                                &probe,
                                                merge_class::MECHANICAL,
                                                Some(template.name.clone()),
                                                merge_master::explain_mechanical(
                                                    &source.name,
                                                    &template,
                                                    &probe,
                                                ),
                                                serde_json::json!({
                                                    "template": template.name,
                                                    "marker": template.marker,
                                                    "proof": template.proof,
                                                    "rewritten": paths,
                                                    "conflicted": probe.conflicted,
                                                    "into_before": before,
                                                    "into_after": after,
                                                }),
                                                Some(after.clone()),
                                            );
                                            item.into_before = Some(before);
                                            item.commit = Some(after);
                                            self.integrated_event(&item, &probe, false)?;
                                            return Ok(item);
                                        }
                                        Err(e) => {
                                            merge_master::abort_merge(preview);
                                            merge_master::reset_hard(preview, &into_before);
                                            placement_note = Some(e.to_string());
                                            break;
                                        }
                                    }
                                }
                                Err(e) => {
                                    merge_master::abort_merge(preview);
                                    merge_master::reset_hard(preview, &into_before);
                                    placement_note = Some(e.to_string());
                                    break;
                                }
                            }
                        }
                        Err(e) => {
                            placement_note = Some(e.to_string());
                            if attempt == 1 {
                                break;
                            }
                            // The placement surfaced something the probe did
                            // not: classify THAT state again, before any edit.
                            match merge_master::probe(preview, &into_before, &branch) {
                                Ok(fresh) => {
                                    class = merge_master::classify(preview, &fresh, templates);
                                    continue;
                                }
                                Err(e) => {
                                    placement_note = Some(e.to_string());
                                    break;
                                }
                            }
                        }
                    }
                }
                Class::Semantic { reason } => {
                    let reason = placement_note.clone().unwrap_or(reason);
                    let diagnosis =
                        self.diagnosis(preview, &probe, &reason, source.task.id, prepared)?;
                    let mut item = self.case_item(
                        run_id,
                        ord,
                        source,
                        &probe,
                        merge_class::SEMANTIC,
                        None,
                        merge_master::explain_semantic(&source.name, &probe, &reason),
                        diagnosis,
                        None,
                    );
                    item.status = merge_row_status::STOPPED.into();
                    item.into_before = Some(into_before.clone());
                    self.stop_case_events(
                        &mut item,
                        &prepared.iter().map(|i| i.task_id).collect::<Vec<_>>(),
                    )?;
                    return Ok(item);
                }
            }
        }
        // A template claimed the collision but could not deliver it, or the
        // placement kept disagreeing with the probe: the case is semantic and
        // the prepared tree stands exactly where it stood before the attempt.
        let reason = placement_note
            .unwrap_or_else(|| "шаблон не смог разрешить столкновение при укладке".to_string());
        merge_master::abort_merge(preview);
        merge_master::reset_hard(preview, &into_before);
        let diagnosis = self.diagnosis(preview, &probe, &reason, source.task.id, prepared)?;
        let mut item = self.case_item(
            run_id,
            ord,
            source,
            &probe,
            merge_class::SEMANTIC,
            None,
            merge_master::explain_semantic(&source.name, &probe, &reason),
            diagnosis,
            None,
        );
        item.status = merge_row_status::STOPPED.into();
        item.into_before = Some(into_before);
        self.stop_case_events(
            &mut item,
            &prepared.iter().map(|i| i.task_id).collect::<Vec<_>>(),
        )?;
        Ok(item)
    }

    #[allow(clippy::too_many_arguments)]
    fn case_item(
        &self,
        run_id: Id,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        class: &str,
        template: Option<String>,
        explanation: String,
        diagnosis: serde_json::Value,
        _commit: Option<String>,
    ) -> MergeRunItem {
        MergeRunItem {
            run_id,
            task_id: source.task.id,
            ord,
            name: source.name.clone(),
            branch: source.branch.clone(),
            start_point: source.start_point.clone(),
            status: merge_row_status::PREPARED.into(),
            class: Some(class.into()),
            template,
            explanation,
            diagnosis,
            into_before: Some(probe.into.clone()),
            into_after: None,
            commit: None,
        }
    }

    fn integrated_event(
        &self,
        item: &MergeRunItem,
        probe: &Probe,
        fast_forward: bool,
    ) -> ApiResult<()> {
        self.store.insert_event(
            None,
            event_kind::MERGE_CASE_INTEGRATED,
            &self.actor,
            serde_json::json!({
                "run": item.run_id,
                "task": item.task_id,
                "branch": item.branch,
                "class": item.class,
                "template": item.template,
                "fast_forward": fast_forward,
                "into_before": item.into_before,
                "into_after": item.commit,
                "probed_against": probe.into,
                "conflicted": probe.conflicted,
            }),
        )?;
        Ok(())
    }

    /// A semantic stop: one question ADDRESSED TO THE RUN (never to the task),
    /// one event, and no edit anywhere.
    fn stop_case_events(&self, item: &mut MergeRunItem, prepared_tasks: &[Id]) -> ApiResult<()> {
        let reason = item
            .diagnosis
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("столкновение требует выбора человека")
            .to_string();
        let question = MergeRunQuestion {
            id: new_id(),
            run_id: item.run_id,
            task_id: Some(item.task_id),
            text: format!(
                "Ветка «{}» меняет те же места, что уже подготовлены, и правила для этого нет. Что оставляем? Предлагаю оставить прочтение подготовленного набора, а ветку поправить отдельно.",
                item.name
            ),
            context: Some(format!(
                "столкновение: {}; причина: {reason}",
                item.diagnosis
                    .get("conflicted")
                    .map(|v| v.to_string())
                    .unwrap_or_default()
            )),
            options: vec![
                "оставить прочтение подготовленного набора".into(),
                "оставить прочтение ветки".into(),
                "решу в дереве сам".into(),
            ],
            status: "OPEN".into(),
            answer: None,
            answered_by: None,
            answered_at: None,
            created_at: Utc::now(),
        };
        self.store.put_merge_run_question(&question)?;
        item.diagnosis["question"] = serde_json::json!(question.id);
        item.diagnosis["proposal"] = serde_json::json!(
            "оставить прочтение подготовленного набора, ветку поправить отдельно"
        );
        item.diagnosis["prepared_tasks"] = serde_json::json!(prepared_tasks);
        self.store.insert_event(
            None,
            event_kind::MERGE_CASE_STOPPED,
            &self.actor,
            serde_json::json!({
                "run": item.run_id,
                "task": item.task_id,
                "branch": item.branch,
                "class": item.class,
                "reason": reason,
                "question": question.id,
            }),
        )?;
        Ok(())
    }

    /// The diagnosis a human reads at a semantic stop: both sides' diffs, what
    /// is additive, whose ratifications the case touches, and the proposal.
    fn diagnosis(
        &self,
        preview: &Path,
        probe: &Probe,
        reason: &str,
        case_task: Id,
        prepared: &[MergeRunItem],
    ) -> ApiResult<serde_json::Value> {
        let mut sides = Vec::new();
        for path in &probe.conflicted {
            sides.push(serde_json::json!({
                "path": path,
                "prepared": merge_master::diff_between(preview, &probe.base, &probe.into, path),
                "branch": merge_master::diff_between(preview, &probe.base, &probe.tip, path),
                "additive": merge_master::is_additive(preview, probe, path),
            }));
        }
        let mut decisions = Vec::new();
        let mut consider: Vec<Id> = prepared.iter().map(|i| i.task_id).collect();
        consider.push(case_task);
        for task_id in consider {
            for d in self.store.list_decisions(task_id)? {
                if matches!(
                    d.kind.as_str(),
                    decision_kind::REQUIREMENTS_APPROVAL | decision_kind::PROFILE_RATIFICATION
                ) {
                    decisions.push(serde_json::json!({
                        "task": task_id,
                        "kind": d.kind,
                        "verdict": d.verdict.as_str(),
                        "actor": d.actor,
                        "rationale": d.rationale,
                    }));
                }
            }
        }
        Ok(serde_json::json!({
            "reason": reason,
            "conflicted": probe.conflicted,
            "sides": sides,
            "ratifications": decisions,
            "prepared_cases": prepared.len(),
        }))
    }

    fn build_report(
        &self,
        run: &MergeRun,
        facts: &QueueFacts,
        ordered: &[OrderedRow],
        items: &[MergeRunItem],
        pending: &[serde_json::Value],
        preview_head: Option<&str>,
    ) -> serde_json::Value {
        let cases: Vec<serde_json::Value> = items
            .iter()
            .map(|i| {
                serde_json::json!({
                    "task_id": i.task_id,
                    "name": i.name,
                    "branch": i.branch,
                    "class": i.class,
                    "template": i.template,
                    "status": i.status,
                    "explanation": i.explanation,
                    "commit": i.commit,
                    // A stop's diagnosis travels WITH the report: the human
                    // reads what collided without opening the store.
                    "diagnosis": if i.status == merge_row_status::STOPPED {
                        i.diagnosis.clone()
                    } else {
                        serde_json::Value::Null
                    },
                })
            })
            .collect();
        let queue: Vec<serde_json::Value> = ordered
            .iter()
            .filter_map(|row| {
                facts
                    .rows
                    .iter()
                    .find(|r| r.task.id == row.candidate.task_id)
            })
            .map(|r| {
                serde_json::json!({
                    "task_id": r.task.id,
                    "name": r.name,
                    "branch": r.branch,
                    "start_point": r.start_point,
                    "accepted_at": r.accepted_at,
                })
            })
            .collect();
        serde_json::json!({
            "queue": queue,
            "order_reason": "порядок выведен из зависимостей; независимые строки — по времени приёмки",
            "cases": cases,
            "waiting": pending,
            "checks": run.checks,
            "base": { "ref": run.base_ref, "head": run.base_head },
            "preview": {
                "branch": run.preview_branch,
                "dir": run.preview_dir,
                "head": preview_head,
            },
            "totals": {
                "prepared": items.iter().filter(|i| i.status == merge_row_status::PREPARED).count(),
                "stopped": items.iter().filter(|i| i.status == merge_row_status::STOPPED).count(),
                "waiting": pending.len(),
            },
        })
    }
}

// ---------------------------------------------------------------------------
// Reads and the two human acts
// ---------------------------------------------------------------------------

impl Api {
    /// One run by full id or unique prefix; absent names the newest run.
    fn merge_run_at(&self, id: Option<&str>) -> ApiResult<MergeRun> {
        let runs = self.store.list_merge_runs()?;
        match id {
            None => runs.into_iter().next_back().ok_or_else(|| {
                ApiError::refused("not_found", "в доме ещё не было ни одного прогона вливания")
            }),
            Some(prefix) => {
                let matches: Vec<MergeRun> = runs
                    .into_iter()
                    .filter(|r| r.id.to_string().starts_with(&prefix.to_lowercase()))
                    .collect();
                match matches.len() {
                    0 => Err(ApiError::refused(
                        "not_found",
                        format!("прогон вливания `{prefix}` не найден"),
                    )),
                    1 => Ok(matches.into_iter().next().unwrap()),
                    _ => Err(ApiError::refused(
                        "conflict",
                        format!(
                            "префикс `{prefix}` совпадает с несколькими прогонами — назовите полный id"
                        ),
                    )),
                }
            }
        }
    }

    fn merge_totals(&self, run: &MergeRun, items: &[MergeRunItem]) -> MergeTotals {
        let prepared = items
            .iter()
            .filter(|i| i.status == merge_row_status::PREPARED)
            .count() as u32;
        let merged = items
            .iter()
            .filter(|i| i.status == merge_row_status::MERGED)
            .count() as u32;
        let stopped = items
            .iter()
            .filter(|i| i.status == merge_row_status::STOPPED)
            .count() as u32;
        let waiting = run
            .report
            .get("waiting")
            .and_then(|w| w.as_array())
            .map(|a| a.len())
            .unwrap_or(0) as u32;
        MergeTotals {
            prepared,
            merged,
            stopped,
            waiting,
            total: prepared + merged + stopped + waiting,
        }
    }

    /// The button's one sentence: what pressing it does, whether it can be
    /// pressed, and — when it cannot — the reason in human words.
    fn merge_button(&self, run: &MergeRun, totals: &MergeTotals) -> MergeButtonView {
        let label = format!(
            "влить: {} ветк(и) в основную ветку «{}»",
            totals.prepared.max(totals.merged),
            run.base_ref
        );
        match run.status.as_str() {
            merge_run_status::APPLIED => MergeButtonView {
                label: "влито".into(),
                available: false,
                reason: Some("этот набор уже влит в основную ветку".into()),
            },
            merge_run_status::NEEDS_REBUILD => MergeButtonView {
                label,
                available: false,
                reason: Some(
                    "основная ветка сдвинулась после подготовки — подпись больше не действует; пересоберите предпросмотр".into(),
                ),
            },
            merge_run_status::SIGNED => MergeButtonView {
                label,
                available: true,
                reason: None,
            },
            _ => {
                if totals.prepared == 0 {
                    return MergeButtonView {
                        label,
                        available: false,
                        reason: Some("нечего вливать: все строки остановлены и ждут человека".into()),
                    };
                }
                if run.checks.is_empty() {
                    return MergeButtonView {
                        label,
                        available: false,
                        reason: Some(
                            "проверки не объявлены в перечне шаблонов — подпись недоступна, пока гейт не объявлен".into(),
                        ),
                    };
                }
                let red: Vec<&str> = run
                    .checks
                    .iter()
                    .filter(|c| !c.ok)
                    .map(|c| c.name.as_str())
                    .collect();
                if !red.is_empty() {
                    return MergeButtonView {
                        label,
                        available: false,
                        reason: Some(format!("не зелёные проверки: {}", red.join(", "))),
                    };
                }
                MergeButtonView {
                    label,
                    available: false,
                    reason: Some(format!(
                        "проверки зелёные; сначала подпишите набор: devai merge sign {} --rationale ...",
                        run.id
                    )),
                }
            }
        }
    }

    fn case_view(
        &self,
        repo: &Path,
        item: &MergeRunItem,
        questions: &[MergeRunQuestion],
    ) -> MergeCaseView {
        let files = match (&item.into_before, &item.commit) {
            (Some(before), Some(after)) => {
                devai_runtime::worktree::diff_name_status(repo, before, after)
                    .map(|pairs| {
                        pairs
                            .into_iter()
                            .map(|(status, path)| MergeCaseFileView {
                                diff: devai_runtime::worktree::diff_text(
                                    repo, before, after, &path,
                                )
                                .map(|d| d.chars().take(20_000).collect())
                                .unwrap_or_default(),
                                path,
                                status,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        };
        MergeCaseView {
            task_id: item.task_id,
            name: item.name.clone(),
            branch: item.branch.clone(),
            status: item.status.clone(),
            class: item.class.clone(),
            template: item.template.clone(),
            explanation: item.explanation.clone(),
            diagnosis: item.diagnosis.clone(),
            files,
            commit: item.commit.clone(),
            question: questions
                .iter()
                .find(|q| q.task_id == Some(item.task_id))
                .cloned(),
        }
    }

    fn view_of_run(&self, run: &MergeRun, reused: bool) -> ApiResult<MergePrepareView> {
        let items = self.store.merge_run_items(run.id)?;
        let questions = self.store.merge_run_questions(run.id)?;
        let totals = self.merge_totals(run, &items);
        let button = self.merge_button(run, &totals);
        let note = if reused {
            "подготовленный набор для этой же основной ветки уже существует — он возвращён без второго прогона".to_string()
        } else {
            format!(
                "подготовлено {} случаев, остановлено {}, ждёт {}; основная ветка не сдвинута ни на коммит",
                totals.prepared, totals.stopped, totals.waiting
            )
        };
        Ok(MergePrepareView {
            run: run.clone(),
            items,
            questions,
            button,
            totals,
            reused,
            note,
        })
    }

    /// `merge.preview`: the prepared tree as data — worktree path, per-case
    /// files and diffs, the explanation of every case (clean ones included) and
    /// the button. Nothing is written and nothing is recomputed as a verdict.
    pub fn merge_preview(&self, req: MergePreviewReq) -> ApiResult<MergePreviewView> {
        let run = self.merge_run_at(req.run.as_deref())?;
        let repo = PathBuf::from(&run.repo);
        let items = self.store.merge_run_items(run.id)?;
        let questions = self.store.merge_run_questions(run.id)?;
        let cases: Vec<MergeCaseView> = items
            .iter()
            .map(|i| self.case_view(&repo, i, &questions))
            .collect();
        let preview_head = merge_master::head_of(Path::new(&run.preview_dir)).ok();
        let waiting = run
            .report
            .get("waiting")
            .and_then(|w| w.as_array())
            .cloned()
            .unwrap_or_default();
        let totals = self.merge_totals(&run, &items);
        let button = self.merge_button(&run, &totals);
        let note = format!(
            "рабочее дерево подготовленного набора: {}. Файлы и диффы читаются без правок; основная ветка не тронута.",
            run.preview_dir
        );
        Ok(MergePreviewView {
            base_ref: run.base_ref.clone(),
            base_head: run.base_head.clone(),
            preview_head,
            preview_dir: run.preview_dir.clone(),
            items: cases,
            waiting,
            questions,
            checks: run.checks.clone(),
            button,
            totals,
            report: run.report.clone(),
            run,
            note,
        })
    }

    /// `merge.sign` — HUMAN ONLY. Binds the exact baseline and preview points,
    /// the case list and the operator's reason; nothing is merged here.
    pub fn merge_sign(&self, req: MergeSignReq) -> ApiResult<MergePrepareView> {
        self.human_only("merge.sign")?;
        let rationale = Self::merge_reason(req.rationale.as_deref(), "подпись набора вливания")?;
        let mut run = self.merge_run_at(Some(&req.run))?;
        if run.status != merge_run_status::PREPARED {
            return Err(ApiError::refused(
                "conflict",
                format!(
                    "набор в состоянии {}, а подписать можно только подготовленный",
                    run.status
                ),
            ));
        }
        let items = self.store.merge_run_items(run.id)?;
        let totals = self.merge_totals(&run, &items);
        if totals.prepared == 0 {
            return Err(ApiError::refused(
                "conflict",
                "нечего подписывать: все строки набора остановлены",
            ));
        }
        if run.checks.is_empty() {
            return Err(ApiError::refused(
                "conflict",
                "проверки не объявлены в перечне шаблонов — набор нельзя назвать готовым",
            ));
        }
        let red: Vec<&str> = run
            .checks
            .iter()
            .filter(|c| !c.ok)
            .map(|c| c.name.as_str())
            .collect();
        if !red.is_empty() {
            return Err(ApiError::refused(
                "conflict",
                format!(
                    "не зелёные проверки: {} — подпись недоступна",
                    red.join(", ")
                ),
            ));
        }
        let preview = Path::new(&run.preview_dir);
        let preview_head =
            merge_master::head_of(preview).map_err(|e| ApiError::refused("git", e.to_string()))?;
        let prepared_head = run
            .report
            .get("preview")
            .and_then(|p| p.get("head"))
            .and_then(|h| h.as_str())
            .map(str::to_string);
        if prepared_head.as_deref() != Some(preview_head.as_str()) {
            self.refuse_drift(
                &mut run,
                "подготовленное дерево сдвинулось после подготовки",
            )?;
            return Err(ApiError::refused(
                "merge_drift",
                "подготовленное дерево сдвинулось после подготовки — подписывать нечего, пересоберите предпросмотр",
            ));
        }
        let current_base = merge_master::base_head(Path::new(&run.repo), &run.base_ref)
            .map_err(|e| ApiError::refused("git", e.to_string()))?;
        if current_base != run.base_head {
            self.refuse_drift(&mut run, "основная ветка сдвинулась после подготовки")?;
            return Err(ApiError::refused(
                "merge_drift",
                format!(
                    "основная ветка «{}» сдвинулась после подготовки ({} → {}) — подпись не выдаётся, пересоберите предпросмотр",
                    run.base_ref, run.base_head, current_base
                ),
            ));
        }
        run.signature_actor = Some(self.actor.clone());
        run.signature_rationale = Some(rationale);
        run.signed_base_head = Some(run.base_head.clone());
        run.signed_preview_head = Some(preview_head.clone());
        run.signed_cases = items
            .iter()
            .filter(|i| i.status == merge_row_status::PREPARED)
            .map(|i| MergeCaseSignature {
                task_id: i.task_id,
                class: i.class.clone().unwrap_or_default(),
                template: i.template.clone(),
                commit: i.commit.clone(),
            })
            .collect();
        run.status = merge_run_status::SIGNED.into();
        run.signed_at = Some(Utc::now());
        self.store.update_merge_run(&run)?;
        self.store.insert_event(
            None,
            event_kind::MERGE_RUN_SIGNED,
            &self.actor,
            serde_json::json!({
                "run": run.id,
                "actor": self.actor,
                "rationale": run.signature_rationale,
                "base_ref": run.base_ref,
                "base_head": run.signed_base_head,
                "preview_head": run.signed_preview_head,
                "cases": run.signed_cases,
            }),
        )?;
        self.view_of_run(&run, false)
    }

    fn refuse_drift(&self, run: &mut MergeRun, reason: &str) -> ApiResult<()> {
        run.status = merge_run_status::NEEDS_REBUILD.into();
        self.store.update_merge_run(run)?;
        self.store.insert_event(
            None,
            event_kind::MERGE_RUN_REFUSED,
            &self.actor,
            serde_json::json!({ "run": run.id, "reason": reason }),
        )?;
        Ok(())
    }

    /// `merge.apply` — HUMAN ONLY. A fast-forward of the baseline to the signed
    /// prepared tree, then one decision + one event per applied case. Any drift
    /// refuses and records why; no half-merged state is left behind.
    pub fn merge_apply(&self, req: MergeApplyReq) -> ApiResult<MergePreviewView> {
        self.human_only("merge.apply")?;
        let rationale =
            Self::merge_reason(req.rationale.as_deref(), "вливание подписанного набора")?;
        let mut run = self.merge_run_at(Some(&req.run))?;
        if run.status == merge_run_status::APPLIED {
            return Err(ApiError::refused(
                "conflict",
                "этот набор уже влит — повторное вливание ничего не делает",
            ));
        }
        if run.status != merge_run_status::SIGNED {
            return Err(ApiError::refused(
                "conflict",
                format!(
                    "набор в состоянии {} — вливать можно только подписанный",
                    run.status
                ),
            ));
        }
        let repo = PathBuf::from(&run.repo);
        let current_base = merge_master::base_head(&repo, &run.base_ref)
            .map_err(|e| ApiError::refused("git", e.to_string()))?;
        let signed_base = run.signed_base_head.clone().unwrap_or_default();
        if current_base != signed_base {
            self.refuse_drift(&mut run, "основная ветка сдвинулась после подписи")?;
            return Err(ApiError::refused(
                "merge_drift",
                format!(
                    "основная ветка «{}» сдвинулась после подписи ({} → {}) — вливание отменено, ничего не изменено, пересоберите предпросмотр",
                    run.base_ref, signed_base, current_base
                ),
            ));
        }
        let preview_head = merge_master::head_of(Path::new(&run.preview_dir))
            .map_err(|e| ApiError::refused("git", e.to_string()))?;
        if run.signed_preview_head.as_deref() != Some(preview_head.as_str()) {
            self.refuse_drift(&mut run, "подготовленное дерево сдвинулось после подписи")?;
            return Err(ApiError::refused(
                "merge_drift",
                "подготовленное дерево сдвинулось после подписи — вливание отменено",
            ));
        }
        merge_master::fast_forward(&repo, &run.preview_branch)
            .map_err(|e| ApiError::refused("merge_failed", e.to_string()))?;
        let head_after =
            merge_master::head_of(&repo).map_err(|e| ApiError::refused("git", e.to_string()))?;
        if head_after != preview_head {
            return Err(ApiError::refused(
                "merge_failed",
                format!(
                    "основная ветка встала на {head_after}, а подготовлено было {preview_head}"
                ),
            ));
        }
        let items = self.store.merge_run_items(run.id)?;
        let applied: Vec<&MergeRunItem> = items
            .iter()
            .filter(|i| i.status == merge_row_status::PREPARED)
            .collect();
        for item in &applied {
            self.store.record_decision(&Decision {
                id: new_id(),
                task_id: item.task_id,
                kind: decision_kind::REWORK_MERGE.into(),
                verdict: Verdict::Approved,
                actor: self.actor.clone(),
                rationale: Some(format!(
                    "{rationale} (набор вливания {}, класс {}, шаблон {})",
                    run.id,
                    item.class.clone().unwrap_or_default(),
                    item.template.clone().unwrap_or_else(|| "—".into())
                )),
                refs: vec![
                    item.branch.clone(),
                    item.commit.clone().unwrap_or_default(),
                    run.id.to_string(),
                ],
                created_at: Utc::now(),
                payload: serde_json::json!({
                    "run": run.id,
                    "class": item.class,
                    "template": item.template,
                }),
            })?;
            let mut applied_item = (*item).clone();
            applied_item.status = merge_row_status::MERGED.into();
            self.store.put_merge_run_item(&applied_item)?;
            self.store.insert_event(
                Some(item.task_id),
                event_kind::REWORK_MERGED,
                &self.actor,
                serde_json::json!({
                    "run": run.id,
                    "branch": item.branch,
                    "head_before": signed_base,
                    "head_after": head_after,
                    "commit": item.commit,
                    "class": item.class,
                }),
            )?;
        }
        run.status = merge_run_status::APPLIED.into();
        run.applied_at = Some(Utc::now());
        self.store.update_merge_run(&run)?;
        self.store.insert_event(
            None,
            event_kind::MERGE_RUN_APPLIED,
            &self.actor,
            serde_json::json!({
                "run": run.id,
                "base_ref": run.base_ref,
                "head_before": signed_base,
                "head_after": head_after,
                "cases": applied.iter().map(|i| serde_json::json!({
                    "task": i.task_id,
                    "branch": i.branch,
                    "commit": i.commit,
                    "class": i.class,
                })).collect::<Vec<_>>(),
                "actor": self.actor,
                "rationale": rationale,
            }),
        )?;
        self.merge_preview(MergePreviewReq {
            run: Some(run.id.to_string()),
        })
    }

    /// `merge.answer` — HUMAN ONLY. The answer is data of the RUN; the stalled
    /// case still needs a fresh preparation, which is exactly the honest state
    /// after "независимые идут дальше, остановленная ждёт ответа".
    pub fn merge_answer(&self, req: MergeAnswerReq) -> ApiResult<MergePrepareView> {
        self.human_only("merge.answer")?;
        let answer = req.answer.trim();
        if answer.is_empty() {
            return Err(ApiError::refused(
                "bad_request",
                "пустой ответ ничего не решает",
            ));
        }
        let mut run = self.merge_run_at(Some(&req.run))?;
        let questions = self.store.merge_run_questions(run.id)?;
        let question = match (req.question.as_deref(), req.task.as_deref()) {
            (Some(qid), _) => questions
                .iter()
                .find(|q| q.id.to_string().starts_with(&qid.to_lowercase()))
                .cloned(),
            (None, Some(task)) => {
                let task_id = self.store.resolve_task(task)?.id;
                questions
                    .iter()
                    .find(|q| q.task_id == Some(task_id) && q.status == "OPEN")
                    .cloned()
            }
            (None, None) => questions.iter().find(|q| q.status == "OPEN").cloned(),
        }
        .ok_or_else(|| ApiError::refused("not_found", "у этого прогона нет открытого вопроса"))?;
        if !self.store.answer_merge_run_question(
            &question.id.to_string(),
            answer,
            &self.actor,
            &Utc::now(),
        )? {
            return Err(ApiError::refused(
                "conflict",
                "этот вопрос уже отвечен — второй ответ не записывается",
            ));
        }
        self.store.insert_event(
            None,
            event_kind::MERGE_QUESTION_ANSWERED,
            &self.actor,
            serde_json::json!({
                "run": run.id,
                "question": question.id,
                "task": question.task_id,
                "answer": answer,
                "actor": self.actor,
            }),
        )?;
        if run.status == merge_run_status::PREPARED {
            run.status = merge_run_status::ANSWERED.into();
            self.store.update_merge_run(&run)?;
        }
        self.view_of_run(&run, false)
    }
}
