//! The reads (REQ-MM-08): the prepared set as data — the worktree path, every
//! case's files and diffs, the explanation of every case (clean ones included),
//! a stop's diagnosis and question, the checks and the ONE button.
//!
//! Every human word in these views is computed ONCE — the status and class
//! words in `devai_core::types` beside their dictionaries, the sign gate in
//! `words` — and carried as data, so the console and the window cannot drift
//! (mt/dry).

use std::path::Path;

use devai_core::types::*;
use devai_runtime::merge_master::{self, GitRepo};

use super::{
    Api, ApiError, ApiResult, MergeButtonView, MergeCaseFileView, MergeCaseView, MergePrepareView,
    MergePreviewReq, MergePreviewView, MergeQueueRowView, MergeTotals, words,
};

/// How much of one file's diff the window and the console carry: the operator
/// reads it, nothing parses it.
pub(crate) const CASE_DIFF_LIMIT: usize = 20_000;

impl Api {
    /// One run by full id or unique prefix; absent names the newest run.
    pub(crate) fn merge_run_at(&self, id: Option<&str>) -> ApiResult<MergeRun> {
        let runs = self.store.list_merge_runs()?;
        match id {
            None => runs.into_iter().next_back().ok_or_else(|| {
                ApiError::refused("not_found", "в доме ещё не было ни одного прогона вливания")
            }),
            Some(prefix) => {
                let mut matches = runs
                    .into_iter()
                    .filter(|run| run.id.to_string().starts_with(&prefix.to_lowercase()));
                let first = matches.next().ok_or_else(|| {
                    ApiError::refused("not_found", format!("прогон вливания `{prefix}` не найден"))
                })?;
                if matches.next().is_some() {
                    return Err(ApiError::refused(
                        "conflict",
                        format!(
                            "префикс `{prefix}` совпадает с несколькими прогонами — назовите полный id"
                        ),
                    ));
                }
                Ok(first)
            }
        }
    }

    pub(crate) fn merge_totals(
        &self,
        run: &MergeRun,
        items: &[MergeRunItem],
    ) -> ApiResult<MergeTotals> {
        let count = |status: &str| items.iter().filter(|item| item.status == status).count() as u32;
        let prepared = count(merge_row_status::PREPARED);
        let merged = count(merge_row_status::MERGED);
        let stopped = count(merge_row_status::STOPPED);
        let waiting = report_list_len(run, "waiting")?;
        let unavailable = report_list_len(run, "unavailable")?;
        Ok(MergeTotals {
            prepared,
            merged,
            stopped,
            waiting,
            unavailable,
            total: prepared + merged + stopped + waiting + unavailable,
        })
    }

    /// The button's one sentence: what pressing it does, whether it can be
    /// pressed, and — when it cannot — the reason in human words. The rule
    /// behind the reason is `words::sign_block`, the same one the signature
    /// itself refuses with (mt/dry): the surface never restates it.
    pub(crate) fn merge_button(&self, run: &MergeRun, totals: &MergeTotals) -> MergeButtonView {
        let label = format!(
            "влить: {} ветк(и) в основную ветку «{}»",
            totals.prepared.max(totals.merged),
            run.base_ref
        );
        // A SIGNED set is refused a SECOND signature but is exactly what may be
        // applied, so its gate is the apply gate, not the sign gate.
        if run.status == merge_run_status::SIGNED {
            return MergeButtonView {
                label,
                available: true,
                reason: None,
            };
        }
        match words::sign_block(run, totals) {
            Some(reason) => MergeButtonView {
                label,
                available: false,
                reason: Some(reason),
            },
            None => MergeButtonView {
                label,
                available: false,
                reason: Some(format!(
                    "проверки зелёные; сначала подпишите набор: devai merge sign {} --rationale ...",
                    run.id
                )),
            },
        }
    }

    fn case_files(&self, repo: &Path, item: &MergeRunItem) -> Vec<MergeCaseFileView> {
        let (Some(before), Some(after)) = (&item.into_before, &item.commit) else {
            return Vec::new();
        };
        match devai_runtime::worktree::diff_name_status(repo, before, after) {
            Ok(pairs) => pairs
                .into_iter()
                .map(|(status, path)| {
                    let diff = devai_runtime::worktree::diff_text(repo, before, after, &path);
                    MergeCaseFileView {
                        diff: diff
                            .as_ref()
                            .map(|text| text.chars().take(CASE_DIFF_LIMIT).collect())
                            .unwrap_or_default(),
                        diff_error: diff.err().map(|e| e.to_string()),
                        path,
                        status,
                    }
                })
                .collect(),
            Err(e) => vec![MergeCaseFileView {
                path: String::new(),
                status: "не прочитано".into(),
                diff: String::new(),
                diff_error: Some(e.to_string()),
            }],
        }
    }

    fn case_view(
        &self,
        repo: &Path,
        item: &MergeRunItem,
        questions: &[MergeRunQuestion],
    ) -> MergeCaseView {
        MergeCaseView {
            task_id: item.task_id,
            name: item.name.clone(),
            branch: item.branch.clone(),
            status: item.status.clone(),
            status_word: merge_status_word(&item.status).to_string(),
            class_word: merge_class_word(item.class.as_deref()).to_string(),
            class: item.class.clone(),
            template: item.template.clone(),
            explanation: item.explanation.clone(),
            diagnosis: item.diagnosis.clone(),
            probed_against: item.into_before.clone(),
            files: self.case_files(repo, item),
            commit: item.commit.clone(),
            question: questions
                .iter()
                .find(|question| question.task_id == Some(item.task_id))
                .cloned(),
        }
    }

    pub(crate) fn view_of_run(&self, run: &MergeRun, reused: bool) -> ApiResult<MergePrepareView> {
        let items = self.store.merge_run_items(run.id)?;
        let questions = self.store.merge_run_questions(run.id)?;
        let totals = self.merge_totals(run, &items)?;
        let button = self.merge_button(run, &totals);
        let note = if reused {
            "подготовленный набор для этой же основной ветки уже существует — он возвращён без второго прогона".to_string()
        } else {
            format!(
                "подготовлено {}, остановлено {}, ждёт {}; основная ветка не сдвинута ни на коммит",
                totals.prepared, totals.stopped, totals.waiting
            )
        };
        Ok(MergePrepareView {
            run: run.clone(),
            run_status_word: merge_status_word(&run.status).to_string(),
            sign_block: words::sign_block(run, &totals),
            items,
            questions,
            unavailable: self.unavailable_rows(run)?,
            button,
            totals,
            reused,
            note,
        })
    }

    /// The `unavailable` rows stored with the report (REQ-MM-01: a task without
    /// a branch is NAMED, not silently missing).
    pub(crate) fn unavailable_rows(&self, run: &MergeRun) -> ApiResult<Vec<MergeQueueRowView>> {
        let rows = run
            .report
            .get("unavailable")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(MergeQueueRowView {
                task_id: serde_json::from_value(row.get("task_id").cloned().unwrap_or_default())
                    .map_err(|e| {
                        ApiError::refused("corrupt", format!("unavailable row task id: {e}"))
                    })?,
                name: row
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                branch: row
                    .get("branch")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                start_point: None,
                status: merge_row_status::STOPPED.into(),
                status_word: merge_status_word(merge_row_status::STOPPED).to_string(),
                wait_on: Vec::new(),
                reason: row
                    .get("reason")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            });
        }
        Ok(out)
    }

    /// `merge.preview`: the prepared tree as data — worktree path, per-case
    /// files and diffs, the explanation of every case (clean ones included) and
    /// the button. Nothing is written and nothing is recomputed as a verdict.
    pub fn merge_preview(&self, req: MergePreviewReq) -> ApiResult<MergePreviewView> {
        let run = self.merge_run_at(req.run.as_deref())?;
        let items = self.store.merge_run_items(run.id)?;
        let questions = self.store.merge_run_questions(run.id)?;
        let cases = self.case_views(&items, &questions, Path::new(&run.repo));
        let (preview_head, preview_head_error) = prepared_point(&run);
        let waiting = report_list(&run, "waiting")?;
        let totals = self.merge_totals(&run, &items)?;
        let button = self.merge_button(&run, &totals);
        let unavailable = self.unavailable_rows(&run)?;
        Ok(MergePreviewView {
            run_status_word: merge_status_word(&run.status).to_string(),
            sign_block: words::sign_block(&run, &totals),
            base_ref: run.base_ref.clone(),
            base_head: run.base_head.clone(),
            preview_head,
            preview_head_error,
            preview_dir: run.preview_dir.clone(),
            items: cases,
            unavailable,
            waiting,
            questions,
            checks: run.checks.clone(),
            button,
            totals,
            report: run.report.clone(),
            note: format!(
                "рабочее дерево подготовленного набора: {}. Файлы и диффы читаются без правок; основная ветка не тронута.",
                run.preview_dir
            ),
            run,
        })
    }

    /// Every case as the operator reads it — one view per stored item, with the
    /// diffs it brought.
    fn case_views(
        &self,
        items: &[MergeRunItem],
        questions: &[MergeRunQuestion],
        repo: &Path,
    ) -> Vec<MergeCaseView> {
        items
            .iter()
            .map(|item| self.case_view(repo, item, questions))
            .collect()
    }
}

/// The point of the prepared tree, and — when the tree EXISTS but its point
/// cannot be read — the reason. An absent tree is an honest absence (a run that
/// never produced a set); a failed read is not «—» (rel/error-context).
fn prepared_point(run: &MergeRun) -> (Option<String>, Option<String>) {
    let dir = Path::new(&run.preview_dir);
    match merge_master::head_of(&GitRepo, dir) {
        Ok(head) => (Some(head), None),
        Err(_) if !dir.exists() => (None, None),
        Err(e) => (None, Some(e.to_string())),
    }
}

/// One list of the run report, read ONCE. A field that is not a list is
/// REFUSED instead of read as «nothing»; a run whose preparation refused
/// carries the refusal (`error`) and has no set, so its lists are empty.
fn report_list(run: &MergeRun, field: &str) -> ApiResult<Vec<serde_json::Value>> {
    match run.report.get(field) {
        Some(value) => value.as_array().cloned().ok_or_else(|| {
            ApiError::refused(
                "corrupt",
                format!("в отчёте набора `{field}` — не список; итог по догадке не считается"),
            )
        }),
        None if run.report.get("error").is_some() => Ok(Vec::new()),
        None => Err(ApiError::refused(
            "corrupt",
            format!("в отчёте набора нет `{field}`; итог по догадке не считается"),
        )),
    }
}

/// The length of one report list as a count.
fn report_list_len(run: &MergeRun, field: &str) -> ApiResult<u32> {
    Ok(report_list(run, field)?.len() as u32)
}
