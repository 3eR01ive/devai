//! The two human acts of the merge master (REQ-MM-09): the signature over one
//! prepared set and the ONE application that moves the baseline. Plus the
//! answer to a run's question, which is data of the run until the next
//! preparation executes it.
//!
//! Nothing here is ever called by a role: the session provenance is the refusal
//! (`human_only`), not a sentence in the output.

use std::path::Path;

use chrono::Utc;
use devai_core::types::*;
use devai_runtime::merge_master::GitRepo;

use super::{
    Api, ApiError, ApiResult, MergeAnswerReq, MergeApplyReq, MergePrepareView, MergePreviewReq,
    MergePreviewView, MergeSignReq,
};

impl Api {
    /// `merge.sign` — HUMAN ONLY. Binds the exact baseline and preview points,
    /// the case list and the operator's reason; nothing is merged here.
    pub fn merge_sign(&self, req: MergeSignReq) -> ApiResult<MergePrepareView> {
        self.human_only("merge.sign")?;
        let rationale = Self::merge_reason(req.rationale.as_deref(), "подпись набора вливания")?;
        let mut run = self.merge_run_at(Some(&req.run))?;
        self.assert_signable(&run)?;
        let items = self.store.merge_run_items(run.id)?;
        let preview_head = self.verified_points(&mut run)?;
        run.signature_actor = Some(self.actor.clone());
        run.signature_rationale = Some(rationale);
        run.signed_base_head = Some(run.base_head.clone());
        run.signed_preview_head = Some(preview_head.clone());
        run.signed_cases = self.signature_cases(&items)?;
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

    /// What may be signed: a PREPARED set with at least one case and a green
    /// DECLARED gate. The rule is `words::sign_block` — the same sentence the
    /// «влить» button and both surfaces show — so the refusal and the disabled
    /// button cannot disagree (mt/dry).
    fn assert_signable(&self, run: &MergeRun) -> ApiResult<()> {
        let items = self.store.merge_run_items(run.id)?;
        let totals = self.merge_totals(run, &items)?;
        match super::words::sign_block(run, &totals) {
            Some(reason) => Err(ApiError::refused("conflict", reason)),
            None => Ok(()),
        }
    }

    /// The signature binds the POINTS; a moved baseline or a moved prepared
    /// tree refuses with a recorded reason (ratified Q4).
    fn verified_points(&self, run: &mut MergeRun) -> ApiResult<String> {
        let preview = Path::new(&run.preview_dir);
        let preview_head = devai_runtime::merge_master::head_of(&GitRepo, preview)
            .map_err(super::git_refusal("точка подготовленного дерева"))?;
        let prepared_head = run
            .report
            .get("preview")
            .and_then(|preview| preview.get("head"))
            .and_then(|head| head.as_str())
            .ok_or_else(|| {
                ApiError::refused("merge_drift", "в отчёте набора нет подготовленной точки")
            })?;
        if prepared_head != preview_head {
            self.refuse_drift(run, "подготовленное дерево сдвинулось после подготовки")?;
            return Err(ApiError::refused(
                "merge_drift",
                "подготовленное дерево сдвинулось после подготовки — подписывать нечего, пересоберите предпросмотр",
            ));
        }
        let repo = Path::new(&run.repo);
        let current_base = devai_runtime::merge_master::base_head(&GitRepo, repo, &run.base_ref)
            .map_err(super::git_refusal("точка основной ветки"))?;
        if current_base != run.base_head {
            self.refuse_drift(run, "основная ветка сдвинулась после подготовки")?;
            return Err(ApiError::refused(
                "merge_drift",
                format!(
                    "основная ветка «{}» сдвинулась после подготовки ({} → {}) — подпись не выдаётся, пересоберите предпросмотр",
                    run.base_ref, run.base_head, current_base
                ),
            ));
        }
        Ok(preview_head)
    }

    /// Every prepared case as the signature binds it. A prepared case without
    /// a commit is an internal contradiction, refused rather than signed.
    fn signature_cases(&self, items: &[MergeRunItem]) -> ApiResult<Vec<MergeCaseSignature>> {
        items
            .iter()
            .filter(|item| item.status == merge_row_status::PREPARED)
            .map(|item| {
                let class = item.class.clone().ok_or_else(|| {
                    ApiError::refused(
                        "conflict",
                        format!(
                            "случай {} подготовлен без класса — подписывать нечего",
                            item.task_id
                        ),
                    )
                })?;
                Ok(MergeCaseSignature {
                    task_id: item.task_id,
                    class,
                    template: item.template.clone(),
                    commit: item.commit.clone(),
                })
            })
            .collect()
    }

    pub(crate) fn refuse_drift(&self, run: &mut MergeRun, reason: &str) -> ApiResult<()> {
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
    /// refuses and records why; a mismatch AFTER the fast-forward is rolled back
    /// to the exact signed point — no half-merged baseline is left behind.
    pub fn merge_apply(&self, req: MergeApplyReq) -> ApiResult<MergePreviewView> {
        self.human_only("merge.apply")?;
        let rationale =
            Self::merge_reason(req.rationale.as_deref(), "вливание подписанного набора")?;
        let mut run = self.merge_run_at(Some(&req.run))?;
        self.assert_appliable(&run)?;
        let items = self.store.merge_run_items(run.id)?;
        let signed_base = self.verified_signature(&mut run, &items)?;
        let (before, after) = self.advance(&mut run, &signed_base)?;
        self.record_applied(&run, &items, &before, &after, &rationale)?;
        self.merge_preview(MergePreviewReq {
            run: Some(run.id.to_string()),
        })
    }

    fn assert_appliable(&self, run: &MergeRun) -> ApiResult<()> {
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
        Ok(())
    }

    /// The signature must still describe THIS set: the baseline, the prepared
    /// tree and every case's identity (class, template, commit).
    fn verified_signature(&self, run: &mut MergeRun, items: &[MergeRunItem]) -> ApiResult<String> {
        let signed_base = run.signed_base_head.clone().unwrap_or_default();
        let repo = Path::new(&run.repo);
        let current_base = devai_runtime::merge_master::base_head(&GitRepo, repo, &run.base_ref)
            .map_err(super::git_refusal("точка основной ветки"))?;
        if current_base != signed_base {
            self.refuse_drift(run, "основная ветка сдвинулась после подписи")?;
            return Err(ApiError::refused(
                "merge_drift",
                format!(
                    "основная ветка «{}» сдвинулась после подписи ({} → {}) — вливание отменено, ничего не изменено, пересоберите предпросмотр",
                    run.base_ref, signed_base, current_base
                ),
            ));
        }
        let preview_head =
            devai_runtime::merge_master::head_of(&GitRepo, Path::new(&run.preview_dir))
                .map_err(super::git_refusal("точка подготовленного дерева"))?;
        if run.signed_preview_head.as_deref() != Some(preview_head.as_str()) {
            self.refuse_drift(run, "подготовленное дерево сдвинулось после подписи")?;
            return Err(ApiError::refused(
                "merge_drift",
                "подготовленное дерево сдвинулось после подписи — вливание отменено",
            ));
        }
        let current = self.signature_cases(items)?;
        if current != run.signed_cases {
            self.refuse_drift(run, "набор случаев изменился после подписи")?;
            return Err(ApiError::refused(
                "merge_drift",
                "состав подготовленного набора изменился после подписи — вливание отменено, пересоберите предпросмотр",
            ));
        }
        Ok(signed_base)
    }

    /// Move the baseline and PROVE it landed exactly on the prepared point; a
    /// surprise is rolled back to the signed point before the refusal.
    ///
    /// The rollback is `reset --hard` + `clean -fd` IN THE OPERATOR'S OWN
    /// directory, so it may only run on a tree with no uncommitted work: the
    /// guard refuses BEFORE the baseline moves, naming what it found. Silent
    /// destruction of the operator's uncommitted files is not an acceptable
    /// price of a rollback (rl/edge-cases).
    fn advance(&self, run: &mut MergeRun, signed_base: &str) -> ApiResult<(String, String)> {
        let repo = Path::new(&run.repo);
        self.assert_clean_baseline_tree(repo, &run.base_ref)?;
        let (before, after) = devai_runtime::merge_master::fast_forward(
            &GitRepo,
            repo,
            &run.base_ref,
            &run.preview_branch,
        )
        .map_err(super::git_refusal("вливание в основную ветку"))?;
        let expected = run.signed_preview_head.clone().unwrap_or_default();
        if after != expected {
            // The tree was proven clean above and a fast-forward commits what
            // it wrote, so the rollback cannot destroy work that existed before.
            devai_runtime::merge_master::reset_hard(&GitRepo, repo, &before).map_err(|e| {
                ApiError::refused(
                    "merge_failed",
                    format!(
                        "основная ветка встала на {after}, а подготовлено было {expected}; откат на {signed_base} не удался: {e}"
                    ),
                )
            })?;
            return Err(ApiError::refused(
                "merge_failed",
                format!(
                    "основная ветка встала на {after}, а подготовлено было {expected} — вливание откатано на {before}, ничего не изменено"
                ),
            ));
        }
        Ok((before, after))
    }

    /// The operator's tree must hold no uncommitted work before an act whose
    /// worst case is a hard reset of it. A failed read is the same refusal, not
    /// «clean».
    fn assert_clean_baseline_tree(&self, repo: &Path, base_ref: &str) -> ApiResult<()> {
        let dirty =
            devai_runtime::merge_master::uncommitted_paths(&GitRepo, repo).map_err(|e| {
                ApiError::refused(
                    "git",
                    format!(
                        "не удалось прочитать состояние рабочего дерева {} перед вливанием: {e}",
                        repo.display()
                    ),
                )
            })?;
        if dirty.is_empty() {
            return Ok(());
        }
        Err(ApiError::refused(
            "dirty_worktree",
            format!(
                "в рабочем дереве «{}» (ветка «{}») есть незакоммиченные правки или неотслеживаемые файлы: {}; вливание не начинается, потому что при сбое откат вернул бы ветку на прежнюю точку и стёр бы их. Закоммитьте или уберите их и повторите.",
                repo.display(),
                base_ref,
                super::words::named_paths(&dirty, 8)
            ),
        ))
    }

    /// One decision + one event per applied case, then the run's own verdict.
    fn record_applied(
        &self,
        run: &MergeRun,
        items: &[MergeRunItem],
        before: &str,
        after: &str,
        rationale: &str,
    ) -> ApiResult<()> {
        for item in items
            .iter()
            .filter(|item| item.status == merge_row_status::PREPARED)
        {
            self.apply_one(item, run, before, after, rationale)?;
        }
        self.close_applied(run, items, before, after, rationale)
    }

    /// ONE applied case: the task's merge decision, its event, and the row that
    /// now reads «влито» — the trace a human audits afterwards.
    fn apply_one(
        &self,
        item: &MergeRunItem,
        run: &MergeRun,
        before: &str,
        after: &str,
        rationale: &str,
    ) -> ApiResult<()> {
        self.store
            .record_decision(&self.merge_decision(item, run, rationale))?;
        let mut applied = item.clone();
        applied.status = merge_row_status::MERGED.into();
        self.store.put_merge_run_item(&applied)?;
        self.store.insert_event(
            Some(item.task_id),
            event_kind::REWORK_MERGED,
            &self.actor,
            serde_json::json!({
                "run": run.id,
                "branch": item.branch,
                "head_before": before,
                "head_after": after,
                "commit": item.commit,
                "class": item.class,
            }),
        )?;
        Ok(())
    }

    /// The decision row a merged case leaves: the human's reason, the run, the
    /// class and the template — the trace an audit reads.
    fn merge_decision(&self, item: &MergeRunItem, run: &MergeRun, rationale: &str) -> Decision {
        Decision {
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
        }
    }

    /// The run's own verdict once every case landed.
    fn close_applied(
        &self,
        run: &MergeRun,
        items: &[MergeRunItem],
        before: &str,
        after: &str,
        rationale: &str,
    ) -> ApiResult<()> {
        let mut run = run.clone();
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
                "head_before": before,
                "head_after": after,
                "cases": items
                    .iter()
                    .filter(|item| item.status == merge_row_status::MERGED || item.status == merge_row_status::PREPARED)
                    .map(|item| serde_json::json!({
                        "task": item.task_id,
                        "branch": item.branch,
                        "commit": item.commit,
                        "class": item.class,
                    }))
                    .collect::<Vec<_>>(),
                "actor": self.actor,
                "rationale": rationale,
            }),
        )?;
        Ok(())
    }

    /// `merge.answer` — HUMAN ONLY. The answer must be one of the question's
    /// DECLARED options: free phrasing would be executed as nothing, so it is
    /// refused with the list the human may choose from.
    pub fn merge_answer(&self, req: MergeAnswerReq) -> ApiResult<MergePrepareView> {
        self.human_only("merge.answer")?;
        let chosen = declared_choice(req.answer.trim())?;
        let mut run = self.merge_run_at(Some(&req.run))?;
        let question = self.open_question(&run, &req)?;
        let recorded = self.store.answer_merge_run_question(
            &question.id.to_string(),
            chosen,
            &self.actor,
            &Utc::now(),
        )?;
        if !recorded {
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
                "answer": chosen,
                "actor": self.actor,
            }),
        )?;
        if run.status == merge_run_status::PREPARED {
            run.status = merge_run_status::ANSWERED.into();
            self.store.update_merge_run(&run)?;
        }
        self.view_of_run(&run, false)
    }

    /// The question the answer is about. An OPEN one is preferred; an
    /// ALREADY ANSWERED one is returned when it is the only match, so the
    /// caller refuses with «уже отвечен» instead of pretending no question
    /// exists (log/completeness).
    fn open_question(&self, run: &MergeRun, req: &MergeAnswerReq) -> ApiResult<MergeRunQuestion> {
        let questions = self.store.merge_run_questions(run.id)?;
        let matching: Vec<&MergeRunQuestion> = match (req.question.as_deref(), req.task.as_deref())
        {
            (Some(qid), _) => questions
                .iter()
                .filter(|question| question.id.to_string().starts_with(&qid.to_lowercase()))
                .collect(),
            (None, Some(task)) => {
                let task_id = self.store.resolve_task(task)?.id;
                questions
                    .iter()
                    .filter(|question| question.task_id == Some(task_id))
                    .collect()
            }
            (None, None) => questions.iter().collect(),
        };
        matching
            .iter()
            .find(|question| question.status == merge_question_status::OPEN)
            .or_else(|| matching.last())
            .map(|question| (*question).clone())
            .ok_or_else(|| ApiError::refused("not_found", "у этого прогона нет вопроса"))
    }
}

/// The answer must NAME one of the question's declared readings (REQ-MM-06):
/// free phrasing would be executed as nothing, so it is refused with the list.
fn declared_choice(answer: &str) -> ApiResult<&'static str> {
    if answer.is_empty() {
        return Err(ApiError::refused(
            "bad_request",
            "пустой ответ ничего не решает",
        ));
    }
    merge_choice::parse(answer).ok_or_else(|| {
        ApiError::refused(
            "bad_request",
            format!(
                "ответ должен назвать одно из прочтений: {}",
                merge_choice::ALL.join(" | ")
            ),
        )
    })
}
