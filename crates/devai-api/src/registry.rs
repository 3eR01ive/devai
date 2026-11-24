//! The machine-readable operation registry (REQ-API-06 AC1/AC4, REQ-MUT-05).
//!
//! One entry per API operation: its name, whether it reads or mutates, the
//! typed request/response shapes by name, and a TEXTUAL description of its
//! semantics. The registry is the published contract artifact — a second
//! consumer writes against it without reading CLI code, and the description
//! is stored data, never re-derived from source at read time
//! (no-read-time-rederivation doctrine).
//!
//! Cycle 2 moved the mutation plane onto the surface: every entry whose
//! class is Mutation is working code (`crates/devai-api/src/mutations.rs`),
//! and the shape names below are the actual request/result types.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Whether the operation writes to the store through workflow rules.
/// `Registry` is the platform plane introduced by the homes-registry cycle
/// (REQ-HOME-05: reading domain records and managing the registry are NOT
/// mixed in one operation): a Registry operation's single writable target
/// is the homes-registry file of the control home — it never touches any
/// home's domain rows, which stay governed by Read (UI) and Mutation
/// (CLI/engine) exactly as before.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OpClass {
    Read,
    Mutation,
    Registry,
}

impl OpClass {
    /// The wire token of the class — the SAME string the registry publishes and
    /// the OpenAPI document stamps, so a consumer cannot invent a third one.
    pub fn token(self) -> &'static str {
        match self {
            OpClass::Read => "read",
            OpClass::Mutation => "mutation",
            OpClass::Registry => "registry",
        }
    }

    /// The token back into the class: the surface declaration stores the token,
    /// and an unknown one is `None` — the reader refuses it loudly instead of
    /// guessing the widest class.
    pub fn parse(token: &str) -> Option<OpClass> {
        match token {
            "read" => Some(OpClass::Read),
            "mutation" => Some(OpClass::Mutation),
            "registry" => Some(OpClass::Registry),
            _ => None,
        }
    }
}

/// One API operation as published contract.
///
/// Owned (not `&'static str`) on purpose: the SAME type is what the API builds,
/// what the server serializes into its publication and what a thin client
/// DESERIALIZES — one model for the contract on both sides of the wire, so no
/// client mirrors the descriptor in its own struct (rework of 01a1e0d0,
/// authored after the quality return "no single source for the API data").
#[derive(Serialize, Deserialize, Clone, Debug, JsonSchema)]
pub struct OpDescriptor {
    /// Stable operation name, `area.action` (e.g. `task.list`).
    pub name: String,
    pub class: OpClass,
    /// Name of the request MODEL the call is parsed into (`NoArgs` for an
    /// operation that takes no arguments).
    pub input: String,
    /// Name of the response MODEL the answer is serialized from.
    pub output: String,
    /// Textual semantics — what the operation does and mutates. Required
    /// for every operation (REQ-API-01 AC2: a code reference is never a
    /// substitute for a description).
    pub description: String,
}

/// R3 QA (da/api-contract): THE version of the published API surface —
/// the single source every machine-readable registry publication stamps.
/// Bump MECHANICS (QA R5, da/api-contract): the surface is a contract for
/// second consumers (devai-ui dogfoods it), so the constant moves when
/// the published contract changes shape for them — a new operation joins
/// or leaves the table, or a request/response shape gains/loses a field a
/// consumer reads. It is bumped AT the publication of that increment (in
/// the same change as the operations/shape entries it versions), never
/// lazily later and never for a prose-only edit; grep finds ONE
/// declaration — there is no second copy to drift.
/// `@2` named the cycle that moved the mutation plane onto the surface
/// (REQ-MUT-*). `@3` named the human-signboard increment: the surface
/// gained the rename/advance name doors (`task.rename`, the spec-advance
/// signboard stamp) and the read shapes now carry the name plane
/// (`Task.human_name`, `TaskDependency.task_display`/
/// `depends_on_display`). `@4` names the homes-registry increment built
/// ON TOP of that main surface: the operation vocabulary grew a class
/// token (`registry`) and the `home.*` plane (list/projects_all/tasks_all
/// plus the add/set_enabled/activate management doors) — additive for
/// tolerant readers, but wire-visible, so the version says so (a
/// vocabulary change never travels without the stamp). `@5` names the
/// project-rules ratification increment (task 01a1bacf): `profile.state` /
/// `profile.ratify` / `profile.revoke` join the table, and `Decision` gains
/// the `payload` field a ratification's `<project, edition, items>` binding
/// is read from — a wire-visible shape change for second consumers.
/// `@6` names the model-bundle increment (task 01a1b71f): the surface
/// gained `model.snapshot` / `model.probe` / `model.switch` and the run
/// stamp (`RoleExecution.bundle`) second consumers read — wire-visible, so
/// the version says so.
/// `@7` names the bundle-authoring increment (task 01a1be5c): the owner's
/// form gained `model.bundle_check` / `model.bundle_create` /
/// `model.bundle_update` / `model.bundle_delete`, `ModelSnapshot` gained
/// `file_revision` + `form`, and `ModelEventView` gained `outcome_text` —
/// wire-visible additions, so the stamp says so.
/// `@8` names the single-source follow-up of the same task: the form no
/// longer derives a handle itself — `model.bundle_handle` is the ONE read
/// that answers «what id will the save write?», so the window's copy of the
/// rule could be deleted rather than kept in sync. Wire-visible addition
/// (one Read operation), so the stamp says so.
/// `@9` named the convergence increment (task 01a1b5be, REQ-CV-14): NO
/// operation joined or left the table — the slice rode on `task.progress` and
/// `inbox.snapshot`, whose output shapes gained `convergence`.

/// `@10` names the quality-gate increment (task 01a1bfa0, REQ-QG-01..09): NO
/// operation joins or leaves the table — the gate's availability rides on
/// `task.status` (`quality_gate`), a live audit is named on `task.active`
/// rows (`note`), and `inbox.snapshot` facts gain `audit_running` so a running
/// audit is not presented as a human wait. Wire-visible additions, so the
/// stamp says so.
///
/// `@11` names the agent-failure increment (task 01a1b60c, REQ-AF-01..10):
/// the surface gains `agent.status` (the derived availability/class line),
/// `task.progress` and `inbox.snapshot` facts gain `agent_failure`, and the
/// agent-failure vocabulary (`agent.failed` events and their payload) is
/// published as data. Wire-visible additions, so the stamp says so.
///
/// `@12` names the liveness indicator increment (task 01a1b75d, REQ-LV-01/02/
/// 05/06): NO operation joins or leaves the table — `exec.list` rows gain
/// `liveness`/`liveness_line` (present only on an UNFINISHED row),
/// `task.status` gains `running_executions` (the same typed rows
/// `task.progress` already carried, now with owner+liveness facts), and
/// `exec.liveness` gains the platform's sentence `line`.
///
/// `@13` (same task, rework R2): `task.run` gains `line` — the platform's ONE
/// sentence for its typed outcome, so the card's «перезапустить» act prints
/// the platform's words instead of re-wording `started|already_running|
/// refused`. A wire-visible addition, so the stamp says so.
///
/// `@14` names the task-path + names-first increment (task 01a1b5e1,
/// REQ-RG-01..06 / REQ-NM-01): NO operation joins or leaves the table —
/// `task.progress` gains the folded `graph` (stages, role/gate nodes, edges,
/// the ONE position, the rework loop, running roles, human waits, blocking
/// count, notes), `task.active` rows gain `task_display`/`role_display`,
/// `task.status` artifacts and `artifact.list` rows publish the finished
/// `display` label, `exec.list` rows gain `role_display`, and the
/// APPROVAL/QA presentations gain `label`. Wire-visible additions, so the
/// stamp says so.
/// @17: `source.slice` отдаёт `candidates`, когда сокращённый путь совпал с
/// несколькими файлами — выбор вместо догадки. Только чтение.
///
/// `@20` names the single-source increment (rework of task 01a1e0d0): the
/// operation table became TYPED MODELS (`crate::surface`) — every operation
/// carries the request model its call is parsed into and the response model its
/// answer is serialized from, and this publication plus the OpenAPI document
/// are rendered from those types instead of from free prose. Wire-visible in
/// two ways, so the stamp says so: every descriptor's `input`/`output` is now
/// the model's own type name, and `exec.active_rows` LEFT the table — it named
/// no callable operation (`task.active` is the one read of that data), and a
/// published-but-unroutable entry is exactly what the typed table makes
/// impossible.
///
/// `@21` names the thin-client increment of the same task (REQ-SRV-05 AC4):
/// `task.merge` stopped being the RECORD half only — the operation now performs
/// the repository act on the SERVER and its request model is `TaskMergeReq`
/// (`id_prefix`, optional `workspace`, `rationale`), so the window and the
/// console hold no git act of their own. Wire-visible (the request model
/// changed), so the stamp says so.
///
/// `@22` — МУТАЦИЯ `task.unreturn`: человек берёт назад свой возврат на
/// доработку, и потушенный этим возвратом отчёт приёмки снова становится
/// CURRENT. Дверь появилась из живого тупика: принять можно только в QA, а
/// возврат оставлял дело в REWORK без отчёта (16.11).
///
/// `@23` — ОЧЕРЕДЬ ВЛИВАНИЯ (task 01a1a40a): `merge.queue`, `merge.prepare`,
/// `merge.preview`, `merge.sign`, `merge.apply`, `merge.answer`. Принятая
/// задача больше не требует ручной разборки: очередь выстраивается по графу,
/// класс ставится до правки, механические шаблоны объявлены данными, подпись
/// человека открывает одно вливание. Задача о вливании не узнаёт.
///
/// `@24` — ТЕ ЖЕ ОПЕРАЦИИ, ГОТОВЫЕ СЛОВА (rework задачи 01a1a40a, mt/dry):
/// `MergeQueueRowView.status_word`, `MergeCaseView.status_word`/`class_word`,
/// `MergePrepareView.run_status_word`/`MergePreviewView.run_status_word` —
/// слово оператора считается плоскостью протокола, а консоль и окно его
/// печатают. Плюс `MergePreviewView.preview_head_error`: нечитаемая точка
/// подготовленного дерева едет фактом, а не «—». Потребители старых полей не
/// сломаны — поля добавлены.
/// `@25` — ВХОД ПРОГОНА: `exec.transcript` отдаёт промпт, с которым роль
/// стартовала (`prompt`, `prompt_bytes`), вместе с потоками. Без входа нельзя
/// ни увидеть, на что роль отвечала, ни сверить её отчёт с заданием (19.11).
pub const SURFACE_VERSION: &str = "api-surface@25";

/// The published registry as ONE machine-readable artifact: the surface
/// version beside the full operation table. `devai api registry --json`
/// renders exactly this (R3: the version lands in the registry OUTPUT;
/// no separate dump file is maintained — the registry IS the artifact).
/// The SAME type is what a client reads back (`Deserialize`), so the console
/// and the window consume the server's document instead of a local mirror of
/// its shape.
#[derive(Serialize, Deserialize, Clone, Debug, JsonSchema)]
pub struct RegistryPublication {
    pub surface_version: String,
    pub operations: Vec<OpDescriptor>,
}

/// The publication assembled from the single-source constant and the
/// single-source operation table — no consumer may restamp either.
pub fn publication() -> RegistryPublication {
    RegistryPublication {
        surface_version: SURFACE_VERSION.to_string(),
        operations: operations(),
    }
}

/// The full registry of operations the API surface publishes. Cycle 1 ships
/// the read plane as working code; every other entry names the operation
/// whose implementation lands with the mutation plane (cycle 2).
pub fn operations() -> Vec<OpDescriptor> {
    // A PROJECTION of the typed surface table: the row that publishes the name
    // also carries the handler and the two models, so an entry without a route
    // (or a route without an entry) cannot exist, and the class a caller is
    // judged by is the class published here (REQ-SRV-04 AC5).
    crate::surface::rows()
        .into_iter()
        .map(|row| OpDescriptor {
            name: row.name.to_string(),
            class: row.class,
            input: row.input,
            output: row.output,
            description: row.description.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every property name the response MODEL of `name` declares — the root
    /// object's own fields plus every nested definition's, because a published
    /// answer carries its nested shapes too. This is what a consumer generated
    /// from the document sees; a fact the model carries is asserted HERE
    /// instead of in a free-text shape string.
    fn response_fields(name: &str) -> Vec<String> {
        let row = crate::surface::rows()
            .into_iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("{name}: published"));
        let schema = (row.response_schema)();
        let mut fields = Vec::new();
        collect_properties(&schema, &mut fields);
        fields
    }

    fn collect_properties(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(object) => {
                if let Some(serde_json::Value::Object(properties)) = object.get("properties") {
                    out.extend(properties.keys().cloned());
                }
                for child in object.values() {
                    collect_properties(child, out);
                }
            }
            serde_json::Value::Array(rows) => {
                for child in rows {
                    collect_properties(child, out);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn operation_names_are_unique_and_area_prefixed() {
        let ops = operations();
        let mut seen: Vec<&str> = ops.iter().map(|o| o.name.as_str()).collect();
        let total = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(
            seen.len(),
            total,
            "duplicate operation names in the registry"
        );
        for o in operations() {
            assert!(o.name.contains('.'), "{}: name must be area.action", o.name);
        }
    }

    #[test]
    fn every_operation_carries_textual_semantics() {
        // REQ-API-01 AC2 / REQ-API-06 AC1: a description is stored data,
        // never a bare code reference.
        for o in operations() {
            assert!(
                o.description.trim().len() >= 20,
                "{}: description too thin",
                o.name
            );
            assert!(
                !o.input.is_empty() && !o.output.is_empty(),
                "{}: shapes must be named",
                o.name
            );
        }
    }

    #[test]
    fn registry_serializes_as_machine_readable_json() {
        // REQ-API-06 AC4: the published artifact shape. Every row serializes
        // with the lowercase class token, a name and its description; the
        // TABLE ORDER is not part of the contract, so nothing is pinned to
        // index 0 (the order became alphabetical with the typed table).
        let v: serde_json::Value = serde_json::to_value(operations()).unwrap();
        let rows = v.as_array().unwrap();
        assert_eq!(rows.len(), operations().len());
        for row in rows {
            let class = row["class"].as_str().expect("class token");
            assert!(
                matches!(class, "read" | "mutation" | "registry"),
                "unexpected class token `{class}`"
            );
            assert!(row["name"].is_string() && row["description"].is_string());
        }
    }

    #[test]
    fn publication_stamps_the_single_source_surface_version() {
        // R3 QA (da/api-contract) parity: the machine-readable registry
        // publication CARRIES the declared version, and the constant is
        // its only source — a registry output without the version, or a
        // version restated anywhere else in the published document,
        // fails here.
        let v: serde_json::Value = serde_json::to_value(publication()).unwrap();
        assert_eq!(
            v["surface_version"].as_str().unwrap(),
            SURFACE_VERSION,
            "the publication names the declared surface version"
        );
        assert_eq!(
            v["operations"].as_array().unwrap().len(),
            operations().len(),
            "the versioned publication wraps the FULL operation table"
        );
        assert!(
            !SURFACE_VERSION.is_empty(),
            "the version constant must be a real contract stamp"
        );
        // The RENDERED document is machine-readable for second consumers:
        // serialize → re-parse shows both contract fields as data.
        let text = serde_json::to_string(&publication()).unwrap();
        let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(doc["surface_version"].as_str().unwrap(), SURFACE_VERSION);
        assert!(doc["operations"].is_array());
    }

    #[test]
    fn surface_version_v8_ships_the_name_plane_homes_profile_ratification_and_model_bundles() {
        // QA R5 (da/api-contract): the stamp and its increment are
        // pinned TOGETHER — @6 is by this test defined as "the @5
        // human-signboard + homes + ratification surface PLUS the
        // model-bundle plane" (task 01a1b71f): if the constant moves without
        // the new operations moving with it, or the model-bundle doors leave
        // the table while the stamp claims them, this fails. The literal is
        // the deliberate second writing of the version: bumping the
        // constant is an author's decision documented at the declaration
        // (see the bump mechanics comment there), and this test forces
        // that decision to be taken consciously, twice, in one change.
        // @15 (окно нового экрана): три ЧТЕНИЯ — правила оценки дома,
        // расход токенов по прогонам и кусок исходника по ссылке отчёта.
        // @16: ещё одно ЧТЕНИЕ — diff того же диапазона с полным контекстом
        // файла, чтобы окно разворачивало скрытые строки без второго чтения.
        // Ни одна версия не пишет: мутации @14 остаются как были.
        // @20: типизированная таблица поверхности; @21 (тонкие клиенты):
        // `task.merge` выполняет слияние НА СЕРВЕРЕ и принимает `TaskMergeReq`
        // — запись модели изменилась, поэтому штамп двигается.
        // @22: новая МУТАЦИЯ — `task.unreturn` (человек берёт назад свой
        // возврат: потушенный отчёт приёмки снова CURRENT). Дверь появилась
        // из живого тупика: принять можно только в QA, а возврат оставлял
        // дело в REWORK без отчёта (16.11).
        // @23: очередь вливания — шесть операций (queue/prepare/preview/
        // sign/apply/answer), человеческие подпись и вливание остаются
        // дверями человека.
        // @24 (rework mt/dry): те же операции, но человеческие слова и
        // нечитаемая точка подготовленного дерева приходят ПОЛЯМИ ответа.
        // @25: чтение прогона отдаёт ВХОД (промпт роли) — без него не видно,
        // на что роль отвечала (19.11).
        assert_eq!(SURFACE_VERSION, "api-surface@25");
        assert!(
            operations().iter().any(|o| o.name == "task.unreturn"),
            "@22 must publish task.unreturn: без него возврат — билет в один конец"
        );
        for op in [
            "merge.queue",
            "merge.prepare",
            "merge.preview",
            "merge.sign",
            "merge.apply",
            "merge.answer",
        ] {
            assert!(
                operations().iter().any(|o| o.name == op),
                "@23 must publish {op}"
            );
        }
        let rename = operations()
            .into_iter()
            .find(|o| o.name == "task.rename")
            .expect("@3 surface must publish task.rename (ratified OQ-TN-1)");
        assert_eq!(rename.class, OpClass::Mutation);
        assert!(
            response_fields("task.rename")
                .iter()
                .any(|f| f == "human_name"),
            "the rename outcome MODEL must carry the signboard: {}",
            rename.output
        );
        let homes = operations()
            .into_iter()
            .find(|o| o.name == "home.list")
            .expect("@4 surface must publish home.list (the homes registry plane)");
        assert_eq!(homes.class, OpClass::Read);
        // @5's own increment: the profile-rules ratification doors are
        // part of what the stamp claims.
        for name in ["profile.state", "profile.ratify", "profile.revoke"] {
            assert!(
                operations().iter().any(|o| o.name == name),
                "@5 surface must publish {name} (project-rules ratification plane)"
            );
        }
        // @6's own increment (task 01a1b71f): the model-bundle doors — one
        // read and the two writes — are part of what the stamp claims.
        let ops = operations();
        let snapshot = ops
            .iter()
            .find(|o| o.name == "model.snapshot")
            .expect("@6 surface must publish model.snapshot (REQ-MS-07)");
        assert_eq!(snapshot.class, OpClass::Read);
        for name in ["model.probe", "model.switch"] {
            let op = ops
                .iter()
                .find(|o| o.name == name)
                .unwrap_or_else(|| panic!("@6 surface must publish {name} (REQ-MS-03/04)"));
            assert_eq!(op.class, OpClass::Mutation);
        }
        // @7's own increment (task 01a1be5c): the bundle-authoring doors are
        // part of what the stamp claims.
        for name in [
            "model.bundle_check",
            "model.bundle_create",
            "model.bundle_update",
            "model.bundle_delete",
        ] {
            let op = ops
                .iter()
                .find(|o| o.name == name)
                .unwrap_or_else(|| panic!("@7 surface must publish {name} (REQ-MC-01..05)"));
            assert_eq!(op.class, OpClass::Mutation);
        }
        // @8's own increment: the form's handle read is part of what the
        // stamp claims (the window no longer derives it).
        let handle = ops
            .iter()
            .find(|o| o.name == "model.bundle_handle")
            .expect("@8 surface must publish model.bundle_handle (ASM-9)");
        assert_eq!(handle.class, OpClass::Read);
        // @11's own increment (task 01a1b60c): the derived agent status row is
        // a read, and the failure fact rides the two reads that already
        // existed (progress + the wait snapshot) — no separate mutation.
        let status = ops
            .iter()
            .find(|o| o.name == "agent.status")
            .expect("@11 surface must publish agent.status (REQ-AF-07)");
        assert_eq!(status.class, OpClass::Read);
        for name in ["task.progress", "inbox.snapshot"] {
            let op = ops
                .iter()
                .find(|o| o.name == name)
                .unwrap_or_else(|| panic!("@11: {name} stays published"));
            assert!(
                response_fields(name).iter().any(|f| f == "agent_failure"),
                "@11: {name} must carry the agent-failure fact: {}",
                op.output
            );
        }
    }

    #[test]
    fn profile_ratification_operations_are_human_only_and_published() {
        // RV4: the act is marked HUMAN-ONLY in the published registry (the
        // enforcement is the actor rights of the human session, the registry
        // is where a second consumer SEES the constraint), and the state
        // view is a plain read.
        let ops = operations();
        for name in ["profile.ratify", "profile.revoke"] {
            let op = ops
                .iter()
                .find(|o| o.name == name)
                .unwrap_or_else(|| panic!("{name} must be published"));
            assert_eq!(op.class, OpClass::Mutation);
            assert!(
                op.description.starts_with("HUMAN-ONLY"),
                "{name}: a human-only act must say so in the registry"
            );
            // RV4 AC2: the registry names the SESSION gate too — a second
            // consumer reads here that a role run is refused by the API, not
            // told off by the transport.
            assert!(
                op.description.contains("human_only"),
                "{name}: the published constraint must name the typed refusal"
            );
        }
        let state = ops
            .iter()
            .find(|o| o.name == "profile.state")
            .expect("the rules state view is published");
        assert_eq!(state.class, OpClass::Read);
        // RV5: the ratification is a DISTINCT decision kind from the spec
        // approval — the vocabulary itself keeps them apart.
        assert_ne!(
            devai_core::types::decision_kind::PROFILE_RATIFICATION,
            devai_core::types::decision_kind::REQUIREMENTS_APPROVAL
        );
    }

    #[test]
    fn surface_version_v7_rides_the_slice_on_existing_reads() {
        // Task 01a1b5be (REQ-CV-14): the increment and its stamp move
        // together, but NO operation joins the table — the slice is carried
        // by the two reads that already existed.
        assert!(
            !operations().iter().any(|o| o.name == "task.convergence"),
            "REQ-CV-14: the convergence slice must not become its own operation"
        );
        for name in ["task.progress", "inbox.snapshot"] {
            assert!(
                response_fields(name).iter().any(|f| f == "convergence"),
                "{name}: the published response MODEL must carry the slice"
            );
        }
    }

    #[test]
    fn init_seed_exception_is_not_an_operation() {
        // RATIFIED OQ-10 (encapsulated per cycle-2 Q2): the bootstrap pair
        // is not an operation of the registry in either class — the API
        // owns the handle (`Api::open`/`seed_config`), consumers never do.
        for o in operations() {
            assert!(
                !o.name.starts_with("init") && !o.name.starts_with("seed"),
                "{}: OQ-10 exception leaked into the registry",
                o.name
            );
        }
    }

    #[test]
    fn mutation_plane_is_fully_registered() {
        // REQ-MUT-05: every mutation the cycle-2 surface implements has a
        // registry entry of class Mutation. The list mirrors the public
        // operations in crates/devai-api/src/mutations.rs.
        let ops = operations();
        let muts: std::collections::HashSet<&str> = ops
            .iter()
            .filter(|o| o.class == OpClass::Mutation)
            .map(|o| o.name.as_str())
            .collect();
        for n in [
            "project.add",
            "task.create",
            "task.start",
            "task.run",
            "task.revise",
            "task.review",
            "task.approve",
            "task.reject",
            "task.accept",
            "task.return",
            "task.unreturn",
            "task.pause",
            "task.resume",
            "task.block",
            "task.cancel",
            "task.fail",
            "task.project.set",
            "task.project.backfill",
            "task.depend",
            "task.unlink",
            "task.override",
            "task.ratify_empty_rework",
            "task.merge",
            "profile.ratify",
            "profile.revoke",
            "artifact.publish",
            "artifact.publish_row",
            "artifact.advance",
            "question.ask",
            "question.answer",
            "role.add",
            "agent.add",
            "contract.add",
            "exec.start",
            "exec.finish",
            "exec.fail",
            "exec.cancel",
            "import.bundle",
        ] {
            assert!(
                muts.contains(n),
                "{n}: mutation of the API surface missing from the registry"
            );
        }
    }

    /// R1 quality return (da/api-contract): a descriptor must not declare
    /// `()` for an operation that hands a value back. `home.activate`
    /// declared `()` while the act returns the reopened `Api` handle — a
    /// second consumer building on the descriptor would have discarded it.
    /// The mechanical keeper: any operation whose own description promises
    /// a return cannot declare the empty output, and the one operation this
    /// cycle fixed is pinned by name.
    #[test]
    fn value_returning_operations_never_declare_the_empty_output() {
        let ops = operations();
        for o in &ops {
            let promises_a_value = o.description.contains("RETURN")
                || o.description.contains("Returns ")
                || o.description.contains("returns the")
                || o.description.contains("returns a");
            if promises_a_value {
                assert_ne!(
                    o.output, "()",
                    "{}: the description promises a value while output says ()",
                    o.name
                );
            }
        }
        // `home.activate` answers the home the SERVER now serves — a typed
        // model, not a handle a client could hold (`Api` left the wire with the
        // server split: a client cannot own a store handle at all).
        let activate = ops
            .iter()
            .find(|o| o.name == "home.activate")
            .expect("home.activate is published");
        assert_eq!(
            activate.output, "HomeActivated",
            "home.activate answers the activated home as a typed value"
        );
        assert!(
            response_fields("home.activate").iter().any(|f| f == "home"),
            "the activation answer names the home it switched to"
        );
    }

    /// REQ-HOME-05/06: the homes plane is published, and its Registry class
    /// covers ONLY the home.* management operations — reading home records
    /// stays class Read, managing the registry stays class Registry, and no
    /// domain mutation ever hides in the registry plane.
    #[test]
    fn homes_plane_is_published_and_separated() {
        let ops = operations();
        let by_name: std::collections::HashMap<&str, &OpDescriptor> =
            ops.iter().map(|o| (o.name.as_str(), o)).collect();
        for (name, class) in [
            ("home.list", OpClass::Read),
            ("home.projects_all", OpClass::Read),
            ("home.tasks_all", OpClass::Read),
            ("home.add", OpClass::Registry),
            ("home.set_enabled", OpClass::Registry),
            ("home.activate", OpClass::Registry),
        ] {
            let d = by_name
                .get(name)
                .unwrap_or_else(|| panic!("{name}: not published"));
            assert_eq!(d.class, class, "{name}: wrong class in the homes plane");
        }
        // Separation invariant: Registry exists only under `home.`.
        for o in &ops {
            if o.class == OpClass::Registry {
                assert!(
                    o.name.starts_with("home."),
                    "{}: a Registry-class op must live in the homes plane",
                    o.name
                );
            }
        }
    }
}
