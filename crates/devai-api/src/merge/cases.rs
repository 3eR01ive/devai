//! One case of the prepared set (REQ-MM-02/03/04/06).
//!
//! The shape is the same for every branch: probe → classify against the
//! CUMULATIVE prepared state → then, and only then, edit. A collision that
//! first surfaces during placement is re-classified before any edit; a case no
//! template recognises stops with a diagnosis and a question addressed to the
//! RUN. The operator's answer, when it exists, is executed instead of asked
//! again — that is the exit from the "answer → prepare → same stop" loop.

use std::path::PathBuf;

use chrono::Utc;
use devai_core::types::*;
use devai_runtime::merge_master::{
    self, Class, GitRepo, HumanChoice, MAX_RECLASSIFICATIONS, Probe,
};
use devai_store::config::{MergeTemplateDef, MergeTemplates};

use super::{Api, ApiError, ApiResult, MergeRunItem, MergeRunQuestion, QueueRow};

/// What one placement attempt did: it landed, or it refused with a sentence a
/// human reads (the caller restores the tree and re-classifies once).
pub(crate) enum Placement {
    Placed(MergeRunItem),
    Refused(String),
}

/// Everything one stopped case must say, with ONE builder for all of them
/// (mt/dry): an unavailable branch, a semantic collision, and a queue halted by
/// a red check differ in their words, not in their construction.
pub(crate) struct StopSpec<'a> {
    pub(crate) ord: u32,
    pub(crate) source: &'a QueueRow,
    pub(crate) class: Option<&'static str>,
    pub(crate) into_before: Option<String>,
    pub(crate) reason: String,
    pub(crate) explanation: String,
    pub(crate) diagnosis: serde_json::Value,
    pub(crate) ask: bool,
}

impl Api {
    /// Prepare ONE case: probe, classify, then — and only then — edit the
    /// prepared tree. An answered semantic stop is executed first: the human's
    /// choice wins over a fresh question.
    pub(crate) fn prepare_case(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        templates: &MergeTemplates,
        prepared: &[MergeRunItem],
    ) -> ApiResult<MergeRunItem> {
        let preview = PathBuf::from(&run.preview_dir);
        let into_before = merge_master::head_of(&GitRepo, &preview)
            .map_err(super::git_refusal("точка подготовленного дерева"))?;
        let probe = match merge_master::probe(&GitRepo, &preview, &into_before, &source.branch) {
            Ok(probe) => probe,
            Err(e) => return self.unavailable_stop(run, ord, source, into_before, e),
        };
        // An answer is executed only for the collision it was given about
        // (same branch point, same conflicted paths). A word the operator said
        // about another collision is not a licence to place this one.
        if !probe.clean {
            if let Some((choice, question)) = self.answered_choice(source, &probe)? {
                return self.place_choice(run, ord, source, &probe, choice, question, into_before);
            }
        }
        self.place_probed(run, ord, source, templates, prepared, probe, into_before)
    }

    /// Ratified Q5: a branch that cannot be placed is stopped with a diagnosis —
    /// the start point is never guessed, and the row is never silently missing.
    fn unavailable_stop(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        into_before: String,
        error: merge_master::MergeError,
    ) -> ApiResult<MergeRunItem> {
        self.stopped_case(
            run,
            StopSpec {
                ord,
                source,
                class: None,
                into_before: Some(into_before),
                reason: error.to_string(),
                explanation: format!(
                    "У ветки «{}» не нашлось общей истории с подготовленным набором ({error}). Ничего не изменено: гадать, откуда она выросла, нельзя.",
                    source.name
                ),
                diagnosis: serde_json::json!({ "reason": error.to_string() }),
                ask: false,
            },
        )
    }

    /// Classify and place with at most ONE re-classification: a second surprise
    /// during placement is not a template's business any more.
    fn place_probed(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        templates: &MergeTemplates,
        prepared: &[MergeRunItem],
        probe: Probe,
        into_before: String,
    ) -> ApiResult<MergeRunItem> {
        let preview = PathBuf::from(&run.preview_dir);
        let mut current = probe;
        let mut attempt = 0;
        let mut note: Option<String>;
        loop {
            match self.attempt_placement(run, ord, source, templates, prepared, &current)? {
                Placement::Placed(item) => return Ok(item),
                Placement::Refused(reason) => {
                    note = Some(reason);
                    self.restore(&preview, &into_before)?;
                    attempt += 1;
                    if attempt > MAX_RECLASSIFICATIONS {
                        break;
                    }
                    // The placement surfaced something the probe did not:
                    // classify THAT state again, before any edit.
                    match merge_master::probe(&GitRepo, &preview, &into_before, &source.branch) {
                        Ok(fresh) => current = fresh,
                        Err(e) => {
                            note = Some(e.to_string());
                            break;
                        }
                    }
                }
            }
        }
        let reason =
            note.unwrap_or_else(|| "шаблон не смог разрешить столкновение при укладке".to_string());
        self.semantic_stop(run, ord, source, &current, Some(reason), prepared, "")
    }

    /// One classified attempt. A semantic class is a stop, not a placement;
    /// the caller turns that into the row's case directly.
    fn attempt_placement(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        templates: &MergeTemplates,
        prepared: &[MergeRunItem],
        probe: &Probe,
    ) -> ApiResult<Placement> {
        let preview = PathBuf::from(&run.preview_dir);
        match merge_master::classify(&GitRepo, &preview, probe, templates) {
            Class::Clean { fast_forward } => self.try_clean(run, ord, source, probe, fast_forward),
            Class::Mechanical(template) => self.try_mechanical(run, ord, source, probe, &template),
            Class::Semantic { reason } => Ok(Placement::Placed(
                self.semantic_stop(run, ord, source, probe, None, prepared, &reason)?,
            )),
        }
    }

    /// A clean branch is applied AS IT IS: contents untouched, history kept.
    fn try_clean(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        fast_forward: bool,
    ) -> ApiResult<Placement> {
        let preview = PathBuf::from(&run.preview_dir);
        let subject = format!("devai: merge-master: {} ({})", source.name, source.branch);
        match merge_master::integrate_clean(&GitRepo, &preview, probe, &subject) {
            Ok((before, after)) => {
                let diagnosis = serde_json::json!({
                    "fast_forward": fast_forward,
                    "conflicted": Vec::<String>::new(),
                    "into_before": before,
                    "into_after": after,
                });
                let item = self.placed_case(
                    run,
                    ord,
                    source,
                    probe,
                    merge_class::CLEAN,
                    None,
                    merge_master::explain_clean(&source.name, fast_forward),
                    diagnosis,
                    Some(before),
                    Some(after),
                );
                self.integrated_event(&item, probe, fast_forward)?;
                Ok(Placement::Placed(item))
            }
            Err(e) => Ok(Placement::Refused(e.to_string())),
        }
    }

    /// A mechanical template rewrites ONLY its declared area, then the case is
    /// committed with a trace that names the template. The human sentence is
    /// built BEFORE the tree is touched: a declaration whose marker the
    /// executor cannot word is a refusal, not a rewrite followed by a guess
    /// (log/completeness).
    fn try_mechanical(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        template: &MergeTemplateDef,
    ) -> ApiResult<Placement> {
        let explanation = match merge_master::explain_mechanical(&source.name, template, probe) {
            Ok(text) => text,
            Err(e) => return Ok(Placement::Refused(e.to_string())),
        };
        let preview = PathBuf::from(&run.preview_dir);
        let paths = match self.rewrite_mechanically(&preview, probe, template) {
            Ok(paths) => paths,
            Err(reason) => return Ok(Placement::Refused(reason)),
        };
        self.place_mechanical(run, ord, source, probe, template, explanation, paths)
    }

    /// Commit the rewritten case with its trace and record it as placed; a
    /// refused commit is a placement refusal, not an error of the whole run.
    #[allow(clippy::too_many_arguments)]
    fn place_mechanical(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        template: &MergeTemplateDef,
        explanation: String,
        paths: Vec<String>,
    ) -> ApiResult<Placement> {
        let preview = PathBuf::from(&run.preview_dir);
        let points = match merge_master::commit_mechanical(
            &GitRepo,
            &preview,
            &source.branch,
            template,
            run.id,
            &paths,
        ) {
            Ok(points) => points,
            Err(e) => return Ok(Placement::Refused(e.to_string())),
        };
        let item = self.mechanical_item(
            run,
            ord,
            source,
            probe,
            template,
            explanation,
            paths,
            points.0,
            points.1,
        );
        self.integrated_event(&item, probe, false)?;
        Ok(Placement::Placed(item))
    }

    /// Start the merge, apply the declared transform and prove what it touched.
    /// Any refusal leaves the caller to restore the tree — nothing is committed
    /// here.
    fn rewrite_mechanically(
        &self,
        preview: &std::path::Path,
        probe: &Probe,
        template: &MergeTemplateDef,
    ) -> Result<Vec<String>, String> {
        merge_master::begin_mechanical(&GitRepo, preview, probe).map_err(|e| e.to_string())?;
        let paths = merge_master::transform(&GitRepo, preview, probe, template)
            .map_err(|e| e.to_string())?;
        let outside = merge_master::outside_scope(&paths, template);
        if !outside.is_empty() {
            return Err(format!(
                "шаблон `{}` вышел за объявленную область: {}",
                template.name,
                outside.join(", ")
            ));
        }
        merge_master::assert_no_markers(preview, &paths).map_err(|e| e.to_string())?;
        Ok(paths)
    }

    #[allow(clippy::too_many_arguments)]
    fn mechanical_item(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        template: &MergeTemplateDef,
        explanation: String,
        paths: Vec<String>,
        before: String,
        after: String,
    ) -> MergeRunItem {
        let diagnosis = serde_json::json!({
            "template": template.name,
            "marker": template.marker,
            "proof": template.proof,
            "rewritten": paths,
            "conflicted": probe.conflicted,
            "into_before": before,
            "into_after": after,
        });
        self.placed_case(
            run,
            ord,
            source,
            probe,
            merge_class::MECHANICAL,
            Some(template.name.clone()),
            explanation,
            diagnosis,
            Some(before),
            Some(after),
        )
    }

    /// The choice itself: execute it in the tree and place the case — or stop
    /// the case with the failure after restoring the tree exactly.
    #[allow(clippy::too_many_arguments)]
    fn place_choice(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        choice: HumanChoice,
        question: MergeRunQuestion,
        into_before: String,
    ) -> ApiResult<MergeRunItem> {
        let preview = PathBuf::from(&run.preview_dir);
        let answer = question.answer.clone().unwrap_or_default();
        let by = question
            .answered_by
            .clone()
            .unwrap_or_else(|| "оператор".to_string());
        match execute_choice(&preview, probe, choice, &question, &answer) {
            Ok((before, after)) => self.choice_placed(
                run, ord, source, probe, choice, &question, answer, by, before, after,
            ),
            Err(e) => {
                self.restore(&preview, &into_before)?;
                self.choice_failed_stop(run, ord, source, into_before, question, e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn choice_placed(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        choice: HumanChoice,
        question: &MergeRunQuestion,
        answer: String,
        by: String,
        before: String,
        after: String,
    ) -> ApiResult<MergeRunItem> {
        let diagnosis = serde_json::json!({
            "choice": choice.as_str(),
            "answer": answer,
            "question": question.id,
            "resolved_by": question.answered_by,
            "conflicted": probe.conflicted,
            "into_before": before,
            "into_after": after,
        });
        let item = self.placed_case(
            run,
            ord,
            source,
            probe,
            merge_class::SEMANTIC,
            None,
            merge_master::explain_resolved(&source.name, choice, &answer, &by),
            diagnosis,
            Some(before),
            Some(after),
        );
        self.record_resolution(run, &item, choice, question, &answer)?;
        self.integrated_event(&item, probe, false)?;
        Ok(item)
    }

    fn choice_failed_stop(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        into_before: String,
        question: MergeRunQuestion,
        error: merge_master::MergeError,
    ) -> ApiResult<MergeRunItem> {
        self.stopped_case(
            run,
            StopSpec {
                ord,
                source,
                class: Some(merge_class::SEMANTIC),
                into_before: Some(into_before),
                reason: error.to_string(),
                explanation: format!(
                    "Выбор человека по ветке «{}» не удалось исполнить: {error}. Дерево возвращено на исходную точку, ничего не применено.",
                    source.name
                ),
                diagnosis: serde_json::json!({ "reason": error.to_string(), "question": question.id }),
                ask: false,
            },
        )
    }

    /// The latest ANSWERED question of this task whose collision is THIS
    /// collision: the same branch point measured against the same conflicted
    /// paths. A word given about another collision is NOT executed here — the
    /// operator is asked about the state they actually see.
    fn answered_choice(
        &self,
        source: &QueueRow,
        probe: &Probe,
    ) -> ApiResult<Option<(HumanChoice, MergeRunQuestion)>> {
        let mut conflicted = probe.conflicted.clone();
        conflicted.sort();
        for question in self
            .store
            .merge_questions_for_task(source.task.id)?
            .into_iter()
            .rev()
        {
            if question.status != merge_question_status::ANSWERED {
                continue;
            }
            let Some(answer) = question.answer.as_deref() else {
                continue;
            };
            let Some(choice) = HumanChoice::from_answer(answer) else {
                continue;
            };
            if self.asked_about(&question, source, probe, &conflicted)? {
                return Ok(Some((choice, question)));
            }
        }
        Ok(None)
    }

    /// Is this question about exactly the collision now in front of us? Read
    /// from the stored stop that raised it: the branch, its point and the
    /// conflicted paths the operator was shown.
    fn asked_about(
        &self,
        question: &MergeRunQuestion,
        source: &QueueRow,
        probe: &Probe,
        conflicted: &[String],
    ) -> ApiResult<bool> {
        let Some(task_id) = question.task_id else {
            return Ok(false);
        };
        let Some(item) = self
            .store
            .merge_run_items(question.run_id)?
            .into_iter()
            .find(|item| item.task_id == task_id)
        else {
            return Ok(false);
        };
        if item.branch != source.branch {
            return Ok(false);
        }
        let mut asked: Vec<String> = item
            .diagnosis
            .get("conflicted")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();
        asked.sort();
        let asked_at = item
            .diagnosis
            .get("probed_tip")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        Ok(asked_at == probe.tip && asked == conflicted)
    }

    /// Restore the prepared tree exactly where it stood before a failed attempt.
    pub(crate) fn restore(&self, preview: &std::path::Path, into_before: &str) -> ApiResult<()> {
        merge_master::abort_merge(&GitRepo, preview)
            .map_err(|e| ApiError::refused("merge_restore", e.to_string()))?;
        merge_master::reset_hard(&GitRepo, preview, into_before)
            .map_err(|e| ApiError::refused("merge_restore", e.to_string()))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn placed_case(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        class: &str,
        template: Option<String>,
        explanation: String,
        diagnosis: serde_json::Value,
        into_before: Option<String>,
        into_after: Option<String>,
    ) -> MergeRunItem {
        let mut diagnosis = diagnosis;
        diagnosis["probed_against"] = serde_json::json!(probe.into);
        MergeRunItem {
            run_id: run.id,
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
            into_before,
            commit: into_after.clone(),
            into_after,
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
                "into_after": item.into_after,
                "probed_against": probe.into,
                "conflicted": probe.conflicted,
            }),
        )?;
        Ok(())
    }

    /// The diagnosis a human reads at a semantic stop: both sides' diffs, what
    /// is additive, whose ratifications the case touches, and the proposal.
    fn diagnosis(
        &self,
        preview: &std::path::Path,
        probe: &Probe,
        reason: &str,
        case_task: Id,
        prepared: &[MergeRunItem],
    ) -> ApiResult<serde_json::Value> {
        let sides: Vec<serde_json::Value> = probe
            .conflicted
            .iter()
            .map(|path| self.side_of(preview, probe, path))
            .collect();
        let mut involved: Vec<Id> = prepared.iter().map(|item| item.task_id).collect();
        involved.push(case_task);
        Ok(serde_json::json!({
            "reason": reason,
            "conflicted": probe.conflicted,
            // The branch point the collision was measured at: the answer to
            // this question is bound to THIS collision, not to the task.
            "probed_tip": probe.tip,
            "sides": sides,
            "ratifications": self.ratifications_of(&involved)?,
            "prepared_cases": prepared.len(),
        }))
    }

    /// ONE conflicted path as the human's diagnosis shows it. A side that could
    /// not be READ is named next to its diff: an empty string never stands for
    /// «no changes», and «could not be read» never for «not additive».
    fn side_of(&self, preview: &std::path::Path, probe: &Probe, path: &str) -> serde_json::Value {
        let prepared =
            merge_master::diff_between(&GitRepo, preview, &probe.base, &probe.into, path);
        let branch = merge_master::diff_between(&GitRepo, preview, &probe.base, &probe.tip, path);
        let (additive, additive_error) =
            match merge_master::is_additive(&GitRepo, preview, probe, path) {
                Ok(value) => (Some(value), None),
                Err(reason) => (None, Some(reason)),
            };
        serde_json::json!({
            "path": path,
            "prepared": prepared.as_ref().ok().cloned().unwrap_or_default(),
            "prepared_error": prepared.as_ref().err().map(|e| e.to_string()),
            "branch": branch.as_ref().ok().cloned().unwrap_or_default(),
            "branch_error": branch.as_ref().err().map(|e| e.to_string()),
            "additive": additive,
            "additive_error": additive_error,
        })
    }

    /// The stored human ratifications of the tasks involved — ONE batch query
    /// per decision kind, filtered in memory, never one query per task.
    fn ratifications_of(&self, involved: &[Id]) -> ApiResult<Vec<serde_json::Value>> {
        let mut out = Vec::new();
        for kind in [
            decision_kind::REQUIREMENTS_APPROVAL,
            decision_kind::PROFILE_RATIFICATION,
        ] {
            for decision in self.store.decisions_by_kind(kind)? {
                if !involved.contains(&decision.task_id) {
                    continue;
                }
                out.push(serde_json::json!({
                    "task": decision.task_id,
                    "kind": decision.kind,
                    "verdict": decision.verdict.as_str(),
                    "actor": decision.actor,
                    "rationale": decision.rationale,
                }));
            }
        }
        Ok(out)
    }

    fn semantic_stop(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        probe: &Probe,
        placement_note: Option<String>,
        prepared: &[MergeRunItem],
        reason: &str,
    ) -> ApiResult<MergeRunItem> {
        let reason = placement_note.unwrap_or_else(|| reason.to_string());
        let diagnosis = self.diagnosis(
            std::path::Path::new(&run.preview_dir),
            probe,
            &reason,
            source.task.id,
            prepared,
        )?;
        self.stopped_case(
            run,
            StopSpec {
                ord,
                source,
                class: Some(merge_class::SEMANTIC),
                into_before: Some(probe.into.clone()),
                reason: reason.clone(),
                explanation: merge_master::explain_semantic(&source.name, probe, &reason),
                diagnosis,
                ask: true,
            },
        )
    }

    /// A row the queue never attempted because a check went red: stopped with
    /// the check's name, no question, no commit.
    pub(crate) fn halted_case(
        &self,
        run: &MergeRun,
        ord: u32,
        source: &QueueRow,
        check: &str,
    ) -> ApiResult<MergeRunItem> {
        self.stopped_case(run, StopSpec {
            ord,
            source,
            class: None,
            into_before: None,
            reason: format!("проверка `{check}` покраснела после предыдущей укладки"),
            explanation: format!(
                "Очередь остановлена: после предыдущей укладки проверка «{check}» стала красной. Эта ветка не применялась и ничего в подготовленном дереве не изменила — сначала разберите причину красноты."
            ),
            diagnosis: serde_json::json!({ "halted_by_check": check }),
            ask: false,
        })
    }

    /// ONE construction for every stopped case (unavailable branch, semantic
    /// collision, queue halt): the words differ, the shape does not.
    pub(crate) fn stopped_case(
        &self,
        run: &MergeRun,
        spec: StopSpec<'_>,
    ) -> ApiResult<MergeRunItem> {
        let mut item = MergeRunItem {
            run_id: run.id,
            task_id: spec.source.task.id,
            ord: spec.ord,
            name: spec.source.name.clone(),
            branch: spec.source.branch.clone(),
            start_point: spec.source.start_point.clone(),
            status: merge_row_status::STOPPED.into(),
            class: spec.class.map(str::to_string),
            template: None,
            explanation: spec.explanation,
            diagnosis: spec.diagnosis,
            into_before: spec.into_before.clone(),
            into_after: None,
            commit: None,
        };
        item.diagnosis["probed_against"] = serde_json::json!(spec.into_before);
        if spec.ask {
            self.attach_question(&mut item)?;
        }
        self.store.insert_event(
            None,
            event_kind::MERGE_CASE_STOPPED,
            &self.actor,
            serde_json::json!({
                "run": item.run_id,
                "task": item.task_id,
                "branch": item.branch,
                "class": item.class,
                "reason": spec.reason,
                "question": item.diagnosis.get("question"),
            }),
        )?;
        Ok(item)
    }

    /// A question addressed to the RUN (never to the task): the options are the
    /// ONE answer dictionary the execution accepts.
    fn attach_question(&self, item: &mut MergeRunItem) -> ApiResult<()> {
        let question = MergeRunQuestion {
            id: new_id(),
            run_id: item.run_id,
            task_id: Some(item.task_id),
            text: format!(
                "Ветка «{}» меняет те же места, что уже подготовлены, и правила для этого нет. Что оставляем?",
                item.name
            ),
            context: Some(format!(
                "столкновение: {}",
                item.diagnosis
                    .get("conflicted")
                    .map(|value| value.to_string())
                    .unwrap_or_default()
            )),
            options: merge_choice::ALL
                .iter()
                .map(|option| option.to_string())
                .collect(),
            status: merge_question_status::OPEN.into(),
            answer: None,
            answered_by: None,
            answered_at: None,
            created_at: Utc::now(),
        };
        self.store.put_merge_run_question(&question)?;
        item.diagnosis["question"] = serde_json::json!(question.id);
        item.diagnosis["proposal"] = serde_json::json!(merge_choice::PREPARED);
        Ok(())
    }

    /// The human's executed choice is a DECISION row, attributed to the human,
    /// citing the run, the question and the branch (REQ-MM-09/10).
    fn record_resolution(
        &self,
        run: &MergeRun,
        item: &MergeRunItem,
        choice: HumanChoice,
        question: &MergeRunQuestion,
        answer: &str,
    ) -> ApiResult<()> {
        self.store.record_decision(&Decision {
            id: new_id(),
            task_id: item.task_id,
            kind: decision_kind::MERGE_CASE_RESOLVED.into(),
            verdict: Verdict::Approved,
            actor: question
                .answered_by
                .clone()
                .unwrap_or_else(|| self.actor.clone()),
            rationale: Some(format!(
                "выбор человека по смысловому столкновению: «{answer}»"
            )),
            refs: vec![
                run.id.to_string(),
                question.id.to_string(),
                item.branch.clone(),
            ],
            created_at: Utc::now(),
            payload: serde_json::json!({
                "run": run.id,
                "question": question.id,
                "choice": choice.as_str(),
                "answer": answer,
                "class": merge_class::SEMANTIC,
            }),
        })?;
        Ok(())
    }
}

/// Execute one human choice in the preview tree: the merge plus the chosen side
/// of every conflicted path. Nothing is decided here — the answer already is.
fn execute_choice(
    preview: &std::path::Path,
    probe: &Probe,
    choice: HumanChoice,
    question: &MergeRunQuestion,
    answer: &str,
) -> merge_master::MergeResult<(String, String)> {
    merge_master::resolve_by_choice(&GitRepo, preview, probe, choice, question.id, answer)
}
