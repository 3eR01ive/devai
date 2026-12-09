//! The run's report (REQ-MM-10): the artifact a human reads after the run.
//!
//! It names the queue and WHY it has that order, every case with its class,
//! template, explanation and the prepared point the class was measured against,
//! every stop with its diagnosis, the tasks that could not be placed at all,
//! and the totals — «влито N, остановлено M, ждёт K».

use devai_core::types::*;
use devai_runtime::merge_master::OrderedRow;

use super::{Api, QueueFacts};

impl Api {
    pub(crate) fn build_report(
        &self,
        run: &MergeRun,
        facts: &QueueFacts,
        ordered: &[OrderedRow],
        items: &[MergeRunItem],
        pending: &[serde_json::Value],
        preview_head: Option<&str>,
    ) -> serde_json::Value {
        let cases: Vec<serde_json::Value> =
            items.iter().map(|item| self.report_case(item)).collect();
        let queue = report_queue(facts, ordered);
        let unavailable = report_unavailable(facts);
        serde_json::json!({
            "queue": queue,
            "order_reason": "порядок выведен из зависимостей; независимые строки — по времени приёмки; ожидание транзитивно",
            "cases": cases,
            "waiting": pending,
            "unavailable": unavailable,
            "checks": run.checks,
            "base": { "ref": run.base_ref, "head": run.base_head },
            "preview": {
                "branch": run.preview_branch,
                "dir": run.preview_dir,
                "head": preview_head,
            },
            "totals": report_totals(items, pending, unavailable.len()),
        })
    }

    /// ONE case in the report. `probed_against` is the prepared point the class
    /// was measured against; the diagnosis travels WITH the case (a stop's
    /// both sides, a resolved case's answer), so the human reads what happened
    /// without opening the store.
    fn report_case(&self, item: &MergeRunItem) -> serde_json::Value {
        serde_json::json!({
            "task_id": item.task_id,
            "name": item.name,
            "branch": item.branch,
            "status": item.status,
            "class": item.class,
            "template": item.template,
            "explanation": item.explanation,
            "commit": item.commit,
            "probed_against": item.into_before,
            "diagnosis": item.diagnosis,
        })
    }
}

/// The queue the run placed, in the order it placed it — with the acceptance
/// time that broke the tie.
fn report_queue(facts: &QueueFacts, ordered: &[OrderedRow]) -> Vec<serde_json::Value> {
    ordered
        .iter()
        .filter_map(|row| {
            facts
                .rows
                .iter()
                .find(|source| source.task.id == row.candidate.task_id)
        })
        .map(|source| {
            serde_json::json!({
                "task_id": source.task.id,
                "name": source.name,
                "branch": source.branch,
                "start_point": source.start_point,
                "accepted_at": source.accepted_at,
            })
        })
        .collect()
}

/// Accepted work that cannot be placed at all — named, never silently absent.
fn report_unavailable(facts: &QueueFacts) -> Vec<serde_json::Value> {
    facts
        .unavailable
        .iter()
        .map(|row| {
            serde_json::json!({
                "task_id": row.task_id,
                "name": row.name,
                "branch": row.branch,
                "reason": row.reason,
            })
        })
        .collect()
}

/// «влито N, остановлено M, ждёт K» — read by the human, never re-derived.
fn report_totals(
    items: &[MergeRunItem],
    pending: &[serde_json::Value],
    unavailable: usize,
) -> serde_json::Value {
    let count = |status: &str| items.iter().filter(|item| item.status == status).count();
    serde_json::json!({
        "prepared": count(merge_row_status::PREPARED),
        "merged": count(merge_row_status::MERGED),
        "stopped": count(merge_row_status::STOPPED),
        "waiting": pending.len(),
        "unavailable": unavailable,
    })
}
