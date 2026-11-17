//! The reads (REQ-MM-08): the prepared set as data — the worktree path, every
//! case's files and diffs, the explanation of every case (clean ones included),
//! a stop's diagnosis and question, the checks and the ONE button.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use devai_core::types::*;
use devai_runtime::merge_master::{self, GitRepo};

use super::{
    Api, ApiError, ApiResult, MergeButtonView, MergeCaseFileView, MergeCaseView, MergePrepareView,
    MergePreviewReq, MergePreviewView, MergeQueueRowView, MergeTotals,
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

    pub(crate) fn merge_totals(&self, run: &MergeRun, items: &[MergeRunItem]) -> MergeTotals {
        let count = |status: &str| items.iter().filter(|item| item.status == status).count() as u32;
        let prepared = count(merge_row_status::PREPARED);
        let merged = count(merge_row_status::MERGED);
        let stopped = count(merge_row_status::STOPPED);
        let waiting = run
            .report
            .get("waiting")
            .and_then(|value| value.as_array())
            .map(|list| list.len())
            .unwrap_or(0) as u32;
        let unavailable = same_len(run, "unavailable");
        MergeTotals {
            prepared,
            merged,
            stopped,
            waiting,
            unavailable,
            total: prepared + merged + stopped + waiting + unavailable,
        }
    }

    /// The button's one sentence: what pressing it does, whether it can be
    /// pressed, and — when it cannot — the reason in human words. Every run
    /// status has its OWN arm: an answered set is told to rebuild the preview,
    /// never to sign a set the sign door would refuse (log/completeness).
    pub(crate) fn merge_button(&self, run: &MergeRun, totals: &MergeTotals) -> MergeButtonView {
        let label = format!(
            "влить: {} ветк(и) в основную ветку «{}»",
            totals.prepared.max(totals.merged),
            run.base_ref
        );
        match run.status.as_str() {
            merge_run_status::APPLIED => self.button(
                "влито",
                Some("этот набор уже влит в основную ветку"),
            ),
            merge_run_status::NEEDS_REBUILD => self.button(
                label,
                Some("основная ветка сдвинулась после подготовки — подпись больше не действует; пересоберите предпросмотр"),
            ),
            merge_run_status::ANSWERED => self.button(
                label,
                Some("ответ получен; пересоберите предпросмотр, чтобы увидеть итог исполненного выбора"),
            ),
            merge_run_status::SIGNED => MergeButtonView {
                label,
                available: true,
                reason: None,
            },
            _ => self.prepared_button(run, totals, label),
        }
    }

    fn button(&self, label: impl Into<String>, reason: Option<&str>) -> MergeButtonView {
        MergeButtonView {
            label: label.into(),
            available: false,
            reason: reason.map(str::to_string),
        }
    }

    /// A PREPARED set: only something with prepared cases and a green declared
    /// gate can be signed.
    fn prepared_button(
        &self,
        run: &MergeRun,
        totals: &MergeTotals,
        label: String,
    ) -> MergeButtonView {
        if run.status != merge_run_status::PREPARED {
            return self.button(
                label,
                Some(&format!(
                    "набор в состоянии {}, действие недоступно",
                    run.status
                )),
            );
        }
        if let Some(reason) = prepared_block(run, totals) {
            return self.button(label, Some(&reason));
        }
        self.button(
            label,
            Some(&format!(
                "проверки зелёные; сначала подпишите набор: devai merge sign {} --rationale ...",
                run.id
            )),
        )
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
        let totals = self.merge_totals(run, &items);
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
        let repo = PathBuf::from(&run.repo);
        let items = self.store.merge_run_items(run.id)?;
        let questions = self.store.merge_run_questions(run.id)?;
        let cases: Vec<MergeCaseView> = items
            .iter()
            .map(|item| self.case_view(&repo, item, &questions))
            .collect();
        let preview_head = merge_master::head_of(&GitRepo, Path::new(&run.preview_dir)).ok();
        let waiting = run
            .report
            .get("waiting")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default();
        let totals = self.merge_totals(&run, &items);
        let button = self.merge_button(&run, &totals);
        let unavailable = self.unavailable_rows(&run)?;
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
            unavailable,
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
}

/// The length of one array field of the run report, read once.
fn same_len(run: &MergeRun, field: &str) -> u32 {
    run.report
        .get(field)
        .and_then(|value| value.as_array())
        .map(|list| list.len())
        .unwrap_or(0) as u32
}

const _: fn() = || {
    // Keeps the map import honest for the report's own ordering helper.
    let _: BTreeMap<u8, u8> = BTreeMap::new();
};

/// Why a PREPARED set cannot be signed/filled yet, in the order the operator
/// would hit the refusals; `None` when the set is ready for the signature.
fn prepared_block(run: &MergeRun, totals: &MergeTotals) -> Option<String> {
    if totals.prepared == 0 {
        return Some("нечего вливать: все строки остановлены и ждут человека".into());
    }
    if run.checks.is_empty() {
        return Some(
            "проверки не объявлены в перечне шаблонов — подпись недоступна, пока гейт не объявлен"
                .into(),
        );
    }
    let red: Vec<&str> = run
        .checks
        .iter()
        .filter(|check| !check.ok)
        .map(|check| check.name.as_str())
        .collect();
    if !red.is_empty() {
        return Some(format!("не зелёные проверки: {}", red.join(", ")));
    }
    None
}
