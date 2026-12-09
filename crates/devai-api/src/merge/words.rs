//! The SIGN gate of the merge plane (REQ-MM-08 AC5, REQ-MM-09 AC1): why a
//! prepared set cannot be signed yet, in ONE place.
//!
//! The words of a status and of a class live in `devai_core::types` beside the
//! tokens (`merge_status_word` / `merge_class_word`), like the task signboard;
//! what stays HERE is the protocol's own rule, because it reads a run and its
//! totals. It used to be three copies — the console's word table, the window's
//! `signBlock` and the API's refusal — and they had already drifted (mt/dry,
//! corr/spec-fidelity). The button's reason, the signature's refusal and both
//! surfaces now read this function.

use devai_core::types::*;

use super::MergeTotals;

/// Why this set cannot be SIGNED yet, in words; `None` when it may be signed
/// now. A SIGNED set is refused a SECOND signature while being exactly what may
/// be applied, so the apply gate is not this gate.
pub(crate) fn sign_block(run: &MergeRun, totals: &MergeTotals) -> Option<String> {
    match run.status.as_str() {
        merge_run_status::PREPARED => prepared_block(run, totals),
        merge_run_status::SIGNED => {
            Some("набор уже подписан — подпись не выдаётся второй раз, вливайте подписанное".into())
        }
        merge_run_status::APPLIED => Some("этот набор уже влит в основную ветку".into()),
        merge_run_status::NEEDS_REBUILD => Some(
            "основная ветка сдвинулась после подготовки — подпись больше не действует; пересоберите предпросмотр"
                .into(),
        ),
        merge_run_status::ANSWERED => Some(
            "ответ получен; пересоберите предпросмотр, чтобы увидеть итог исполненного выбора".into(),
        ),
        other => Some(format!(
            "набор в состоянии «{}», подписать его нельзя",
            merge_status_word(other)
        )),
    }
}

/// The PREPARED gate, in the order the operator would hit the refusals.
fn prepared_block(run: &MergeRun, totals: &MergeTotals) -> Option<String> {
    if totals.prepared == 0 {
        return Some("нечего подписывать: все строки набора остановлены и ждут человека".into());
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

/// The paths a refusal names: a few in words, the rest as a count (never a
/// silent truncation).
pub(crate) fn named_paths(paths: &[String], limit: usize) -> String {
    let head: Vec<&str> = paths.iter().take(limit).map(String::as_str).collect();
    if paths.len() > limit {
        format!("{} и ещё {}", head.join(", "), paths.len() - limit)
    } else {
        head.join(", ")
    }
}
