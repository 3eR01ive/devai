//! Human explanations — one per case, clean ones included (REQ-MM-08 AC2/3).
//!
//! The explanation slots live HERE as data-shaped sentences, never as machine
//! tokens: the operator reads what happened and why it was mechanical. The same
//! words feed the console and the window, so the two surfaces cannot drift.

use super::{HumanChoice, MergeError, MergeResult, Probe, templates::Marker};
use devai_store::config::MergeTemplateDef;

/// How much of one side's diff a diagnosis carries: the operator reads it, no
/// tool parses it.
pub const DIFF_READ_LIMIT: usize = 6000;

pub fn explain_clean(name: &str, fast_forward: bool) -> String {
    if fast_forward {
        format!(
            "Ветка «{name}» выросла из той же точки, что уже подготовлена: дерево просто догнало её, переписывать было нечего. История ветки сохранена как есть."
        )
    } else {
        format!(
            "Ветка «{name}» меняет не те места, которые уже подготовлены: общий коммит собрался без столкновений, содержимое ветки не переписывалось."
        )
    }
}

/// The sentence about one mechanical resolution. The marker is validated when
/// the declaration is loaded (`validate_declared`) and dispatched by the same
/// vocabulary when the transform runs, so an unrecognised marker is a
/// CONTRADICTION of the declaration, not a case with a default word: it is
/// refused by name here instead of a sentence claiming the template did
/// something it never did (log/completeness).
pub fn explain_mechanical(
    name: &str,
    template: &MergeTemplateDef,
    probe: &Probe,
) -> MergeResult<String> {
    let sentence = match Marker::parse(&template.marker) {
        Some(Marker::CollidingRank) => format!(
            "Ветка «{name}» добавила миграцию с номером, который в подготовленном наборе уже занят другой веткой. Номер сдвинут на свободный, вместе с ним переименованы файл ступени и запись в перечне миграций; тело чужой ступени не тронуто. Проверено: номера идут подряд и не повторяются."
        ),
        Some(Marker::AdditiveEntries) => format!(
            "Ветка «{name}» и подготовленный набор только добавили записи в один и тот же словарь — ни одна сторона ничего не удаляла и не меняла по смыслу. В итоге остались обе стороны, порядок записей одинаков при каждом прогоне."
        ),
        Some(Marker::SnapshotDrift) => format!(
            "Снимок в ветке «{name}» и в подготовленном наборе разошёлся. Он пересобран штатным генератором проекта, а не поправлен руками; повторный прогон генератора дал тот же файл."
        ),
        None => {
            return Err(MergeError::Template {
                template: template.name.clone(),
                reason: format!(
                    "признак `{}` не разобран исполнителем, хотя шаблон объявлен — объяснение не выдумывается, столкновение в {} остаётся без шаблона",
                    template.marker,
                    probe.conflicted.join(", ")
                ),
            });
        }
    };
    Ok(sentence)
}

pub fn explain_semantic(name: &str, probe: &Probe, reason: &str) -> String {
    format!(
        "Ветка «{name}» меняет те же места, что уже подготовлены ({paths}), и разобрать это правилом нельзя: {reason}. Ничего не переписано — выбор между прочтениями остаётся за человеком.",
        paths = probe.conflicted.join(", "),
        reason = reason
    )
}

/// A case the operator already decided (REQ-MM-06): the sentence says WHICH
/// side was kept and that the choice was the human's, not the platform's.
pub fn explain_resolved(name: &str, choice: HumanChoice, answer: &str, by: &str) -> String {
    let side = match choice {
        HumanChoice::Prepared => "прочтение подготовленного набора",
        HumanChoice::Branch => "прочтение ветки",
    };
    format!(
        "Ветка «{name}» столкнулась с подготовленным набором, и выбор был за человеком. {by} выбрал: {side} («{answer}»). Платформа исполнила этот выбор и оставила след — ничего сверх ответа не решено."
    )
}
