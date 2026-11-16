//! The published operation surface as ONE typed table (REQ-SRV-03/04).
//!
//! Every row is one published operation: its name, its class, its description,
//! the TYPED model of its input and of its answer, and the code that runs it.
//! There is no second list anywhere in the system:
//!
//! * the registry publication (`registry::operations`) is this table projected
//!   to descriptors, so a client reading the registry reads this table;
//! * the OpenAPI document is generated from the same rows, taking the request
//!   body and the response body from the very types the server deserializes
//!   and serializes — the document cannot describe a shape the server does
//!   not accept, and the server cannot accept a shape the document hides;
//! * the server's dispatch is a lookup in this table, so an operation that is
//!   published is an operation that has a route by CONSTRUCTION (there is no
//!   "published but unimplemented" state any more), and a class is read from
//!   the row, never from the caller (REQ-SRV-04 AC5);
//! * every thin client calls through these same models, so a client that
//!   compiles against the API cannot send a call the contract never declared.
//!
//! Adding an operation is therefore one row plus the models it names — and the
//! compile fails if the handler does not answer in the declared response type.

pub mod requests;

pub use requests::*;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AdvanceReq, AgentAddReq, Api, ApiError, ApiResult, AskReq, BundleFormInput, ContractAddReq,
    DependReq, ExecStartReq, ExecTranscriptView, Homes, MergeRecordReq, OpClass, ProfileRatifyReq,
    ProfileRevokeReq, ProjectAddReq, PublishReq, ReviseReq, RunReq, TaskCreateReq,
    TaskProjectSetReq, TaskRenameReq,
};

/// One operation's working context: the home the server owns, the homes
/// registry, and the author every write is recorded under.
pub struct Call<'a> {
    pub api: &'a mut Api,
    pub homes: &'a mut Homes,
    pub actor: &'a str,
}

impl Call<'_> {
    /// `home.activate`: the ONE operation whose answer is a NEW session handle
    /// on another home. It is the server's own switch, never a client reload —
    /// the row that calls it is the only place the handle is replaced.
    fn activate(&mut self, path: &str) -> ApiResult<HomeActivated> {
        let reopened = Api::activate_home(self.homes, path, self.actor)?;
        *self.api = reopened;
        Ok(HomeActivated {
            home: path.to_string(),
        })
    }
}

/// What `home.activate` answers: the home the server now serves.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HomeActivated {
    pub home: String,
}

/// The typed run of one operation over the already-parsed input.
type Run<Req, Res> = fn(&mut Call<'_>, Req) -> ApiResult<Res>;

/// The dispatch form of a row: JSON in, JSON out. Kept as a boxed closure so
/// the typed `Run` (a monomorphized function) can live beside the row's own
/// metadata instead of a second name-keyed match.
pub type Dispatcher = Box<dyn Fn(&mut Call<'_>, &Value) -> ApiResult<Value> + Send + Sync>;

/// One published operation.
pub struct Row {
    pub name: &'static str,
    pub class: OpClass,
    pub description: &'static str,
    /// Type name of the request model (rendered into the registry artifact).
    pub input: String,
    /// Type name of the response model.
    pub output: String,
    pub request_schema: fn() -> Value,
    pub response_schema: fn() -> Value,
    pub run: Dispatcher,
}

/// The published NAME of a model: `schemars` names a composed type
/// (`Array_of_Task`, `Nullable_String`) while the registry used to print the
/// Rust spelling. The rendering is mechanical and one-way, so the registered
/// name and the model stay the same fact.
fn model_name(raw: String) -> String {
    if let Some(inner) = raw.strip_prefix("Array_of_") {
        return format!("Vec<{}>", model_name(inner.to_string()));
    }
    if let Some(inner) = raw.strip_prefix("Nullable_") {
        return format!("Option<{}>", model_name(inner.to_string()));
    }
    if let Some(rest) = raw.strip_prefix("Map_of_String_to_") {
        return format!("Map<String, {}>", model_name(rest.to_string()));
    }
    if let Some(rest) = raw.strip_prefix("HomeRecordsView_for_") {
        return format!("HomeRecordsView<{rest}>");
    }
    match raw.as_str() {
        "uint8" => "u8".to_string(),
        "uint32" => "u32".to_string(),
        "uint64" => "u64".to_string(),
        other => other.to_string(),
    }
}

/// The JSON Schema of a published model, `$defs` included: the ONE rendering
/// both the OpenAPI document and any generated binding consume (the server
/// crate reads this function instead of keeping a second copy that could drift
/// on `$defs` handling).
///
/// Infallible by construction: `schemars` builds the schema OUT of serde_json
/// values, so there is no shape it could fail to serialize. The invariant is
/// stated rather than flattened into `Value::Null`, which would turn "the
/// contract could not be rendered" into "the operation has no input".
pub fn schema_of<T: JsonSchema>() -> Value {
    // invariant: a schemars schema is built from serde_json values (maps keyed
    // by strings), so serializing it back cannot fail.
    serde_json::to_value(schemars::schema_for!(T))
        .expect("invariant: a JSON Schema serializes to JSON")
}

/// Declare one published operation. `Req` and `Res` are inferred from the
/// handler, so the request model, the answer model and the code that runs it
/// cannot name three different things.
pub fn row<Req, Res>(
    name: &'static str,
    class: OpClass,
    description: &'static str,
    run: Run<Req, Res>,
) -> Row
where
    Req: DeserializeOwned + JsonSchema + Send + 'static,
    Res: Serialize + JsonSchema + 'static,
{
    Row {
        name,
        class,
        description,
        input: model_name(<Req as JsonSchema>::schema_name()),
        output: model_name(<Res as JsonSchema>::schema_name()),
        request_schema: schema_of::<Req>,
        response_schema: schema_of::<Res>,
        run: Box::new(move |call, args| parse_and_run(name, args, run, call)),
    }
}

/// The typed door: the declared MODEL is the only shape a call may carry.
///
/// This is where input validation lives (rl/input-validation, REQ-SRV-04 AC1):
/// a missing required field, a value of the wrong type or a key the model does
/// not declare is refused with the platform's own code, before any domain code
/// runs. The accepted keys come from the model's own schema, so the check and
/// the published document cannot disagree. A response that does not serialize
/// as its declared model is the same kind of failure, named the same way.
fn parse_and_run<Req, Res>(
    name: &'static str,
    args: &Value,
    run: Run<Req, Res>,
    call: &mut Call<'_>,
) -> ApiResult<Value>
where
    Req: DeserializeOwned + JsonSchema,
    Res: Serialize + JsonSchema,
{
    reject_undeclared(name, &schema_of::<Req>(), args)?;
    let request: Req = serde_json::from_value(args.clone()).map_err(|e| {
        ApiError::from_server(
            "invalid_input",
            format!("вход `{name}` не разобрался по объявленной форме: {e}"),
        )
    })?;
    let answer = run(call, request)?;
    serde_json::to_value(answer).map_err(|e| {
        ApiError::from_server(
            "bad_response",
            format!("ответ `{name}` не сериализуется по объявленной форме: {e}"),
        )
    })
}

/// Refuse a key the request model does not declare. The declared keys are read
/// from the model's own schema: one source for "what may be sent" and "what is
/// documented".
fn reject_undeclared(name: &str, schema: &Value, args: &Value) -> ApiResult<()> {
    let Some(object) = args.as_object() else {
        return Ok(());
    };
    let declared: Vec<&String> = schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().collect())
        .unwrap_or_default();
    if declared.is_empty() {
        // A model with no fields takes no arguments at all.
        if object.is_empty() {
            return Ok(());
        }
        return Err(ApiError::from_server(
            "invalid_input",
            format!("вход `{name}` не принимает аргументов"),
        ));
    }
    if let Some(key) = object.keys().find(|key| !declared.iter().any(|d| d == key)) {
        return Err(ApiError::from_server(
            "invalid_input",
            format!(
                "вход `{name}` не объявляет поле `{key}`; объявлены: {}",
                declared
                    .iter()
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(())
}

/// The whole published surface, in publication order.
///
/// The order is the registry's `api-surface@N` order: reads of an area before
/// its mutations, so `devai api registry` prints a stable table.
// fn_size: data — the published table, one row per operation.
pub fn rows() -> Vec<Row> {
    vec![
        // ---- self-description -----------------------------------------
        row(
            "api.registry",
            OpClass::Read,
            "The published operation registry itself — every operation with typed input/output names and textual semantics. Backs `devai api registry`.",
            |_c: &mut Call<'_>, _r: NoArgs| Ok(crate::registry::publication()),
        ),
        // ---- projects --------------------------------------------------
        row(
            "project.add",
            OpClass::Mutation,
            "Register a project with optional local repository paths; inserts one projects row. No workflow state involved.",
            |c: &mut Call<'_>, r: ProjectAddReq| c.api.project_add(r),
        ),
        row(
            "project.list",
            OpClass::Read,
            "List all registered projects ordered by name.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.project_list(),
        ),
        row(
            "project.get",
            OpClass::Read,
            "Look up one project by full id or name; None when absent.",
            |c: &mut Call<'_>, r: ProjectGetReq| c.api.project_get(&r.id_or_name),
        ),
        // ---- homes registry (platform data, REQ-HOME-05) ---------------
        row(
            "home.list",
            OpClass::Read,
            "Enumerate the stored homes registry with attributes: path, project, project_source and project_error (how the project label was derived — store / path / unreadable — plus the read cause when the store could not be read), added_at, enabled, the single stored active marker, plus live-probed available, the home's schema_version and a version_note; read_error carries the typed cause of an unreadable home. The stored document is re-read at each enumeration (a registration committed by another session is visible without a restart); availability is the only read-time probe; activity is a saved fact, never process memory. An absent home renders with its path and cause and stays registered (REQ-HOME-07).",
            |c: &mut Call<'_>, _r: NoArgs| c.homes.records(),
        ),
        row(
            "home.projects_all",
            OpClass::Read,
            "Merged projects plane of all enabled homes (or one home when a path filter is given): one attributed block per home — home_path, home_project, active marker, schema version note — with the projects read LIVE from that home's store at snapshot_at. A home that cannot be read localizes its error in its own block and keeps an honestly empty records list; other homes keep rendering. No copies are stored in the control plane (REQ-HOME-08).",
            |c: &mut Call<'_>, r: HomeOnlyReq| c.homes.projects_all(r.home.as_deref()),
        ),
        row(
            "home.tasks_all",
            OpClass::Read,
            "Merged tasks plane across enabled homes with the same per-home attribution, live resolution and localized-error semantics as home.projects_all; same-named tasks from different homes are distinct rows because blocks never collapse (per-home identity is the block, task ids stay inside it).",
            |c: &mut Call<'_>, r: HomeOnlyReq| c.homes.tasks_all(r.home.as_deref()),
        ),
        row(
            "home.add",
            OpClass::Registry,
            "Register an existing devai home in the registry: writes the home descriptor into homes.json of the control home ONLY. A missing directory refuses typed invalid_input, a directory without devai.db refuses typed home_no_store — the managed home's content is never copied or migrated by adding it. Re-adding a known path re-enables the record and keeps its original added_at (recent-homes).",
            |c: &mut Call<'_>, r: HomePathReq| c.homes.add(std::path::Path::new(&r.path)),
        ),
        row(
            "home.set_enabled",
            OpClass::Registry,
            "Include/exclude a registered home from the merged observation without restarting the process; the registry row itself survives (removal from the registry IS disabling — ratified OQ-HOME-3, physical deletion is out of scope) and the home's data on disk is untouched. Switching the ACTIVE home off is a normal action with a defined outcome (ratified OQ-HOME-8): the next ENABLED record in registry order becomes active (wrapping to the first enabled record when the tail holds none), and when no enabled record remains the registry holds the honest no-active-home state — `home.list` then reports every record with active=false and domain records stay unavailable until the operator enables or adds a home. No home is chosen silently. Returns the fresh records.",
            |c: &mut Call<'_>, r: HomeEnabledReq| c.homes.set_enabled(&r.path, r.enabled),
        ),
        row(
            "home.activate",
            OpClass::Registry,
            "Store the selected enabled home as the single active home (exactly-one-active flip in homes.json of the control home — the only registry write) and RETURN the home the SERVER now serves. The act is the server's own session switch, not a client reload: the whole transaction — validate the record, re-probe the store on disk, reopen the chosen home as an observation (`Api::open_observed` over the store's read-only open), commit the flip — runs inside this one call, and a failed reopen returns before the commit, so the registry can never point at a home the server does not hold. Activation selects what the session watches; it never opens the target with the migrating bootstrap, so a home of any schema rank keeps its rank and rows untouched (`home.list` stamps the version note). No domain data of any other home is mutated here; activation of a missing/disabled home refuses typed home_unavailable/home_disabled.",
            |c: &mut Call<'_>, r: HomePathReq| c.activate(&r.path),
        ),
        row(
            "agent.add",
            OpClass::Mutation,
            "Register a local agent instance; credentials stay outside the store. Mirrors `agent add`.",
            |c: &mut Call<'_>, r: AgentAddReq| c.api.agent_add(r),
        ),
        row(
            "agent.list",
            OpClass::Read,
            "List registered agents.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.agent_list(),
        ),
        row(
            "agent.status",
            OpClass::Read,
            "The derived agent status row (task 01a1b60c, REQ-AF-07): availability from the latest executed outcome (available / unavailable / unknown), the last failure class in human words and the ONE rendered line, the failure counters and the time. No stored status exists — the row folds stored executions and failure windows at read time. Mirrors `devai agent list`.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.agent_status_list(),
        ),
        row(
            "artifact.advance",
            OpClass::Mutation,
            "The second phase of `artifact.publish`: the workflow advance certain kinds carry (requirements → REVIEW, review report → gate, implementation report → QA through the empty-rework gate). Same core commands as the compound and the engine.",
            |c: &mut Call<'_>, r: AdvanceReq| c.api.artifact_advance(r),
        ),
        row(
            "artifact.cat",
            OpClass::Read,
            "Fetch the stored content bytes of one artifact. Mirrors `artifact cat`.",
            |c: &mut Call<'_>, r: ArtifactCatReq| c.api.artifact_bytes(&r.artifact_id),
        ),
        row(
            "artifact.cat_text",
            OpClass::Read,
            "Text presentation of artifact content; NotUtf8 error when the bytes are not text.",
            |c: &mut Call<'_>, r: ArtifactCatTextReq| c.api.artifact_text(&r.artifact_id),
        ),
        row(
            "artifact.list",
            OpClass::Read,
            "All artifact rows of the task with versions and statuses, each carrying its finished human label («название вида · vN» from the declarative table) so a consumer never builds a second heading. Mirrors `artifact list`.",
            |c: &mut Call<'_>, r: ArtifactListReq| c.api.artifact_list(&r.id_prefix),
        ),
        row(
            "artifact.publish",
            OpClass::Mutation,
            "Publish a versioned artifact through the contract gate; certain kinds advance the workflow through the SAME core commands. Requires a RUNNING execution row when execution is given. Mirrors `artifact publish`.",
            |c: &mut Call<'_>, r: PublishReq| c.api.artifact_publish(r),
        ),
        row(
            "artifact.publish_row",
            OpClass::Mutation,
            "The first phase of `artifact.publish` alone: the row through the contract gate, no workflow advance. Exists beside the compound so a consumer that renders between the phases (the CLI, printing the artifact row before the advance) keeps output parity even when the advance fails.",
            |c: &mut Call<'_>, r: PublishReq| c.api.artifact_publish_row(r),
        ),
        row(
            "contract.add",
            OpClass::Mutation,
            "Register a versioned contract schema. Mirrors `contract add`.",
            |c: &mut Call<'_>, r: ContractAddReq| c.api.contract_add(r),
        ),
        row(
            "contract.get",
            OpClass::Read,
            "Fetch a stored contract schema. Mirrors `contract get`.",
            |c: &mut Call<'_>, r: ContractGetReq| c.api.contract_get(&r.name, r.version),
        ),
        row(
            "eval.rules",
            OpClass::Read,
            "Правила оценки дома как данные: группы, вес каждого пункта, шкала 1.0/0.7/0.4/0.0, полы и типы ошибок — из профиля оценки (config/evaluation). Это то, чем судит качество-аудитор; окно показывает правила рядом с результатом, ничего не пересчитывая.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.evaluation_rules(),
        ),
        row(
            "exec.cancel",
            OpClass::Mutation,
            "Close a RUNNING row as CANCELLED (cooperative; the process is never touched, REQ-SW-06). Mirrors `exec cancel`.",
            |c: &mut Call<'_>, r: ExecCancelReq| c.api.exec_cancel(&r.exec_id, r.reason.as_deref()),
        ),
        row(
            "exec.fail",
            OpClass::Mutation,
            "Close a RUNNING row as FAILED with the error text. Mirrors `exec fail`.",
            |c: &mut Call<'_>, r: ExecFailReq| c.api.exec_fail(&r.exec_id, &r.error),
        ),
        row(
            "exec.finish",
            OpClass::Mutation,
            "Close a RUNNING row as COMPLETED. Mirrors `exec finish`.",
            |c: &mut Call<'_>, r: ExecFinishReq| c.api.exec_finish(&r.exec_id, r.summary),
        ),
        row(
            "exec.get",
            OpClass::Read,
            "One execution row by full id or unique prefix — machine observation of a running process's state without the launching terminal (REQ-API-07). Backs `exec get`.",
            |c: &mut Call<'_>, r: ExecGetReq| c.api.exec_get(&r.exec_id),
        ),
        row(
            "exec.list",
            OpClass::Read,
            "Execution rows, optionally for one task; attempt/failure_class lineage ships in the rows, each row carries «имя роли · vN» as the human signboard beside the slug, and every UNFINISHED row carries the liveness verdict of its recorded owner plus the platform's sentence for it (a finished row is not checked and carries no mark). Mirrors `exec list`.",
            |c: &mut Call<'_>, r: ExecListReq| c.api.exec_list(r.task.as_deref()),
        ),
        row(
            "exec.liveness",
            OpClass::Read,
            "Liveness verdict (alive/dead/unknown) for the recorded owner of one execution, plus the platform's ONE sentence for it — orphans distinguishable by data, not pgrep. Backs `exec liveness`.",
            |c: &mut Call<'_>, r: ExecLivenessReq| c.api.exec_liveness(&r.exec_id),
        ),
        row(
            "exec.reap",
            OpClass::Mutation,
            "Close every RUNNING execution whose owner process is PROVABLY gone (host-restarted, process_vanished, or lost_before_ownership for pre-owner rows) with its failure class and an `execution.lost` event; unprovable rows stay untouched and the slot stays held (REQ-AR-05). Never signals a process. Backs `exec reap`.",
            |c: &mut Call<'_>, r: ExecReapReq| c.api.exec_reap(r.task.as_deref()),
        ),
        row(
            "exec.start",
            OpClass::Mutation,
            "Start a role execution: role/stage matrix validated, workspace revision and owner columns captured platform-side, single-writer guard enforced. Mirrors `exec start`.",
            |c: &mut Call<'_>, r: ExecStartReq| c.api.exec_start(r),
        ),
        row(
            "exec.transcript",
            OpClass::Read,
            "Консоль прогона: что роль пишет в свои потоки прямо сейчас. Читаются те же улики, что пишет исполнение (`role_stdout.txt`/`role_stderr.txt` в каталоге прогона), поэтому живой прогон виден по мере записи. Хвост с потолком 128 КиБ на поток; обрезка и отсутствие потока названы (truncated/note), а не выданы за пустоту.",
            |c: &mut Call<'_>, r: ExecTranscriptReq| {
                let out: ApiResult<ExecTranscriptView> =
                    c.api.exec_transcript(&r.id_prefix, &r.execution);
                out
            },
        ),
        row(
            "export.bundle",
            OpClass::Read,
            "Export the task bundle (domain data + artifacts, no caches/credentials) — identity and versions identical to the CLI path (REQ-API-02 AC3). Mirrors `export`.",
            |c: &mut Call<'_>, r: ExportBundleReq| {
                c.api
                    .export_bundle(&r.id_prefix, &std::path::PathBuf::from(r.out_dir))
            },
        ),
        row(
            "import.bundle",
            OpClass::Mutation,
            "Import a bundle, respecting single-CURRENT and single-writer invariants. Mirrors `import`.",
            |c: &mut Call<'_>, r: ImportBundleReq| {
                c.api.import_bundle(&std::path::PathBuf::from(r.dir))
            },
        ),
        row(
            "inbox.snapshot",
            OpClass::Read,
            "The human-wait section in ONE batch read: the declarative demand table of the home (config/workflow/inbox-waits.yaml) plus every task's stored questions and its gate presentation (CURRENT/LAST REQUIREMENTS_SPEC body for APPROVAL, CURRENT quality report for QA — each headed by its finished «название вида · vN» label) and the task's convergence slice — the SAME object task.progress answers, null on terminal tasks and on rows outside the wait section. One snapshot per data type instead of a per-task fan-out; membership is decided by the caller on exact stored tokens.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.inbox_snapshot(),
        ),
        row(
            "model.bundle_check",
            OpClass::Mutation,
            "The form's «Проверить»: ONE real probe of the CURRENT form values, one `model.probe` event, and NOTHING written to config/models.yaml. A create draft does not need a declared record; an edit draft is addressed by its id. The save probes again — a passed check never authorizes a save (REQ-MC-02).",
            |c: &mut Call<'_>, r: BundleFormInput| c.api.model_bundle_check(&r),
        ),
        row(
            "model.bundle_create",
            OpClass::Mutation,
            "Create a declared bundle from the window (REQ-MC-01): validate the fields (model and reasoning level required, `mock` refused, no provider for a self-providing driver, positive probe policy), derive the handle from the name once (ASM-9), refuse a taken handle or a duplicate identity NAMING both records, PROBE the exact values and only on `ok` write config/models.yaml atomically (comments preserved). The bundle does not become active. Every attempt is a `model.bundle_created` fact.",
            |c: &mut Call<'_>, r: BundleFormInput| c.api.model_bundle_create(&r),
        ),
        row(
            "model.bundle_delete",
            OpClass::Mutation,
            "Delete one DECLARED bundle from config/models.yaml (REQ-MC-05): atomic and comment-preserving; agent records are untouched and runs in flight are not stopped. The bundle in force refuses with «сначала переключитесь». Every attempt is a `model.bundle_deleted` fact.",
            |c: &mut Call<'_>, r: ModelBundleDeleteReq| {
                Ok(c.api.model_bundle_delete(&r.bundle_id, &r.file_revision)?)
            },
        ),
        row(
            "model.bundle_handle",
            OpClass::Read,
            "The handle a NEW bundle will carry, derived from the label by the store's ONE rule (ASM-9). A pure read: no file read, no event, no write. The window prints this value verbatim instead of mirroring the rule, so the id shown in the form is by construction the id a save writes.",
            |c: &mut Call<'_>, r: ModelBundleHandleReq| {
                Ok::<_, ApiError>(c.api.model_bundle_handle(&r.label))
            },
        ),
        row(
            "model.bundle_update",
            OpClass::Mutation,
            "Edit a declared bundle (REQ-MC-03): the same probe-before-write path; the handle never changes. Editing the record IN FORCE applies the new identity to the marked agent record after the successful probe (marker stays; a name change marks the new record and leaves the old one unmarked). A stale `file_revision` refuses without touching the file. Every attempt is a `model.bundle_updated` fact.",
            |c: &mut Call<'_>, r: BundleFormInput| c.api.model_bundle_update(&r),
        ),
        row(
            "model.probe",
            OpClass::Mutation,
            "One real non-interactive driver call of a DECLARED bundle (claude -p / hermes -z) with the bundle's reasoning level and a hard timeout; records exactly one `model.probe` event. Changes no agent record and no marker; `mock` is not_probeable without starting a process. Mirrors `devai model probe`.",
            |c: &mut Call<'_>, r: ModelProbeReq| c.api.model_probe(&r.bundle_id),
        ),
        row(
            "model.snapshot",
            OpClass::Read,
            "The whole model-bundle section in ONE read: the marked agent record (driver, LLM-provider, model, reasoning level), the SINGLE computed status, the bundles declared in config/models.yaml, the probe/switch history, the refusal banner with a live suggestion, and the runs in flight. No network call; no store access outside this operation. Mirrors `devai model list`.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.model_snapshot(),
        ),
        row(
            "model.switch",
            OpClass::Mutation,
            "ONE platform operation: probe the declared target, and only on `ok` upsert the agent record by name (driver, LLM-provider, model AND reasoning level), move the single active marker, and append `model.switched` — all in one verified transaction (a failure rolls the whole switch back). A dead verdict writes `refused_probe` and changes nothing; unknown id / no_op / not_probeable refuse before any event. Mirrors `devai model switch`.",
            |c: &mut Call<'_>, r: ModelSwitchReq| c.api.model_switch(&r.bundle_id, &r.reason),
        ),
        row(
            "profile.ratify",
            OpClass::Mutation,
            "HUMAN-ONLY: records the `profile_ratification`/APPROVED decision covering the named items of the CURRENT rules edition (the fingerprint is computed platform-side, never typed), then writes the ratification pointers into the file. Rationale is mandatory; an unknown item refuses; the same edition + item set reuses the stored decision instead of writing a second one. Enforced by the API against the CALLING SESSION (a role/engine run is refused typed `human_only`), not by the transport; no role tool grants it. Mirrors `profile ratify`.",
            |c: &mut Call<'_>, r: ProfileRatifyReq| c.api.profile_ratify(r),
        ),
        row(
            "profile.revoke",
            OpClass::Mutation,
            "HUMAN-ONLY: takes an APPROVED profile_ratification out of force with a separate decision row citing it. The rules file is not rewritten or deleted; a second revocation of the same row refuses. Same session gate as `profile.ratify` (a role/engine run is refused typed `human_only`). Mirrors `profile revoke`.",
            |c: &mut Call<'_>, r: ProfileRevokeReq| c.api.profile_revoke(r),
        ),
        row(
            "profile.state",
            OpClass::Read,
            "READ-ONLY state of a project's rules file: the current EDITION fingerprint and every item's force state (in force with the decision + actor, or out with the RV8 reason). Computes nothing the loader would compute differently: same fingerprint, same force rule. Mirrors `profile status`; needs no role run.",
            |c: &mut Call<'_>, r: ProfileStateReq| c.api.profile_state(&r.project_id_or_name),
        ),
        row(
            "question.answer",
            OpClass::Mutation,
            "Answer an OPEN question and run the answer-driven transition. Mirrors `question answer`.",
            |c: &mut Call<'_>, r: QuestionAnswerReq| c.api.question_answer(&r.question_id, &r.text),
        ),
        row(
            "question.ask",
            OpClass::Mutation,
            "Raise a question; a blocking one parks the task in WAITING_FOR_INPUT through workflow::raise_question. Mirrors `question ask`.",
            |c: &mut Call<'_>, r: AskReq| c.api.question_ask(r),
        ),
        row(
            "question.list",
            OpClass::Read,
            "All questions of the task. Mirrors `question list`.",
            |c: &mut Call<'_>, r: QuestionListReq| c.api.question_list(&r.id_prefix),
        ),
        row(
            "role.add",
            OpClass::Mutation,
            "Register a versioned RoleDefinition; version 0 in the file means latest+1 for the slug. Mirrors `role add`.",
            |c: &mut Call<'_>, r: devai_core::types::RoleDefinition| c.api.role_add(r),
        ),
        row(
            "role.get",
            OpClass::Read,
            "Latest definition for a role slug.",
            |c: &mut Call<'_>, r: RoleGetReq| c.api.role_get(&r.slug),
        ),
        row(
            "role.list",
            OpClass::Read,
            "List all registered role versions.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.role_list(),
        ),
        row(
            "source.slice",
            OpClass::Read,
            "Кусок исходника на зафиксированном коммите (git show <rev>:<path>) по ссылке «путь:строки» из отчёта: окно показывает ровно тот код, о котором говорит проверка.",
            |c: &mut Call<'_>, r: SourceSliceReq| {
                c.api
                    .source_slice(&r.id_prefix, &r.rev, &r.path, r.from, r.to)
            },
        ),
        row(
            "task.accept",
            OpClass::Mutation,
            "QA → ACCEPTED; refuses while open 'blocks' dependencies stand unless a dependency_override decision covers every blocker. Mirrors `task accept`.",
            |c: &mut Call<'_>, r: TaskAcceptReq| c.api.task_accept(&r.id_prefix, r.rationale),
        ),
        row(
            "task.active",
            OpClass::Read,
            "Cross-task read-only snapshot of every RUNNING execution with liveness triage (alive/dead/unknown), worktree link only where the platform recorded worktree.prepared, and the platform's note for a live quality audit («идёт аудит»). Mirrors `task active`.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.task_active(),
        ),
        row(
            "task.approve",
            OpClass::Mutation,
            "APPROVAL → IMPLEMENTATION: requires a CURRENT REQUIREMENTS_SPEC; persists the workflow event AND a requirements_approval decision row. Mirrors `task approve`.",
            |c: &mut Call<'_>, r: TaskApproveReq| c.api.task_approve(&r.id_prefix, r.rationale),
        ),
        row(
            "task.block",
            OpClass::Mutation,
            "Move the task to BLOCKED. Mirrors `task block`.",
            |c: &mut Call<'_>, r: TaskBlockReq| c.api.task_block(&r.id_prefix, r.reason),
        ),
        row(
            "task.cancel",
            OpClass::Mutation,
            "Terminal CANCELLED. Mirrors `task cancel`.",
            |c: &mut Call<'_>, r: TaskCancelReq| c.api.task_cancel(&r.id_prefix, r.reason),
        ),
        row(
            "task.create",
            OpClass::Mutation,
            "Create a task in DRAFT and register 'parent'/'blocks' dependency edges at the moment of creation (REQ-DEP-07); dangling references fail loudly. The project name resolves through the `project.get` read, so its not-found refusal keeps the exact position the command had. A NULL `project_id` means unbound: the CLI applies the ratified OQ-BIND-1 default BEFORE this operation (working directory matched against the projects' repos — explicit `--project` always wins), the operation itself stays neutral.",
            |c: &mut Call<'_>, r: TaskCreateReq| c.api.task_create(r),
        ),
        row(
            "task.decisions",
            OpClass::Read,
            "Decision rows recorded for the task (approvals, overrides, ratifications). Backs APPROVED_DECISIONS delivery to roles; the CLI exposes it as `task decisions`.",
            |c: &mut Call<'_>, r: TaskDecisionsReq| c.api.task_decisions(&r.id_prefix),
        ),
        row(
            "task.depend",
            OpClass::Mutation,
            "Register a typed ACTIVE dependency edge, loud at write on self-reference, duplicate, dangling or intra-kind cycles. Mirrors `task depend`.",
            |c: &mut Call<'_>, r: DependReq| c.api.task_depend(r),
        ),
        row(
            "task.dependencies",
            OpClass::Read,
            "Typed dependency view of one task (outgoing/incoming ACTIVE edges); the epic vertex role reads out of the same data. Mirrors `task dependencies`.",
            |c: &mut Call<'_>, r: TaskDependenciesReq| c.api.task_dependencies(&r.id_prefix),
        ),
        row(
            "task.epics",
            OpClass::Read,
            "Epic registry as a VIEW over the dependency graph (no epic entity exists). Mirrors `task epics`.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.task_epics(),
        ),
        row(
            "task.events",
            OpClass::Read,
            "Immutable event history of the task, newest tail limited. Mirrors `task events`.",
            |c: &mut Call<'_>, r: TaskEventsReq| c.api.task_events(&r.id_prefix, r.limit),
        ),
        row(
            "task.fail",
            OpClass::Mutation,
            "Record a runtime failure; the task parks in FAILED for `resume`. Mirrors `task fail`.",
            |c: &mut Call<'_>, r: TaskFailReq| c.api.task_fail(&r.id_prefix, r.reason),
        ),
        row(
            "task.get",
            OpClass::Read,
            "Resolve one task by full id or unique id prefix; fails with not_found/ambiguous. Mirrors `task get`.",
            |c: &mut Call<'_>, r: TaskGetReq| c.api.task_get(&r.id_prefix),
        ),
        row(
            "task.graph",
            OpClass::Read,
            "The task dependency graph with states and the ready set (no open blockers, non-terminal), built purely from stored data. Mirrors `task graph`.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.task_graph(),
        ),
        row(
            "task.list",
            OpClass::Read,
            "List all tasks ordered by most recently updated.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.task_list(),
        ),
        row(
            "task.merge",
            OpClass::Mutation,
            "HUMAN-ONLY (OQ-13): the persistence half of the single merge path — records the `rework_merge` decision and `rework.merged` event for a merge of the platform rework/<task-id> branch into the checked-out baseline. The repository act itself stays in the human-invoked command (REQ-WT-07 keeps the git invocation behind the CLI subcommand so no engine path reaches it); this operation never touches task state. Mirrors the recording inside `task merge`.",
            |c: &mut Call<'_>, r: MergeRecordReq| c.api.task_merge_record(r),
        ),
        row(
            "task.override",
            OpClass::Mutation,
            "HUMAN-ONLY (OQ-13): record a dependency_override ratification to continue despite open blockers; refs bound to exactly the covered ids. Mirrors `task override`.",
            |c: &mut Call<'_>, r: TaskOverrideReq| {
                c.api.task_override(&r.id_prefix, r.blockers, r.rationale)
            },
        ),
        row(
            "task.pause",
            OpClass::Mutation,
            "Park the task in PAUSED. Mirrors `task pause`.",
            |c: &mut Call<'_>, r: TaskPauseReq| c.api.task_pause(&r.id_prefix, r.reason),
        ),
        row(
            "task.progress",
            OpClass::Read,
            "Pipeline position, re-entry note, the whole task PATH folded once from stored facts (`graph`: declared stage axis with positional statuses, role nodes only for executed roles, human gates born from the declaration, edges carrying one artifact/decision/event, the ONE position, the rework loop with round count, running roles, human waits with requirement/hint/presentation, open blocking-question count and notes), the snapshot of RUNNING executions (each with its owner, liveness fact and the platform's sentence) and the convergence slice of the task (per repeatable stage the rounds read out of stored carriers, their computed modes and honest gaps; null on terminal tasks). Drawn purely from engine data. Mirrors `task progress`.",
            |c: &mut Call<'_>, r: TaskProgressReq| c.api.task_progress(&r.id_prefix),
        ),
        row(
            "task.project.backfill",
            OpClass::Mutation,
            "REQ-BIND-03 under the ratified OQ-BIND-2 rule: bind the given project to every task that lives UNBOUND and NON-TERMINAL, each through `task.project.set` (one event, one lock bump per task). Terminal history keeps the address it lived and judged at; tasks owned by another project are never re-bound. Re-application finds no candidates and changes nothing (idempotent). Mirrors `task backfill-project`.",
            |c: &mut Call<'_>, r: TaskProjectBackfillReq| {
                c.api.task_project_backfill(&r.id_or_name)
            },
        ),
        row(
            "task.project.set",
            OpClass::Mutation,
            "Assign or replace the OWNING project of an existing task: refs resolve first (unknown task or project refuses typed `not_found`), a stale `expected_lock` refuses typed `conflict`, re-applying the already-bound project is a side-effect-free NO-OP (`changed=false`, no lock bump, no event), an effective change bumps lock_version and appends one `task.project.set` event in the SAME transaction. Touches no workflow state. Mirrors `task set-project`.",
            |c: &mut Call<'_>, r: TaskProjectSetReq| c.api.task_project_set(r),
        ),
        row(
            "task.ratify_empty_rework",
            OpClass::Mutation,
            "HUMAN-ONLY (OQ-13): the EMPTY-REWORK GATE escape — records rework_noop_ratified for the exact report pair, releases the gate question, runs the withheld REWORK → QA transition. Mirrors `task ratify-empty-rework`.",
            |c: &mut Call<'_>, r: TaskRatifyEmptyReworkReq| {
                c.api.task_ratify_empty_rework(&r.id_prefix, r.rationale)
            },
        ),
        row(
            "task.reject",
            OpClass::Mutation,
            "APPROVAL → ANALYSIS: persists the workflow event AND a requirements_rejection decision row (REJECTED, actor, rationale, refs to the CURRENT REQUIREMENTS_SPEC when one exists; refs empty otherwise). Rights are the state alone — a missing or non-CURRENT spec does not narrow reject. Mirrors `task reject`; the window's `task_reject` calls this same operation.",
            |c: &mut Call<'_>, r: TaskRejectReq| c.api.task_reject(&r.id_prefix, r.rationale),
        ),
        row(
            "task.rename",
            OpClass::Mutation,
            "HUMAN door to the signboard (ratified OQ-TN-1): set or replace the task's human name directly — no rework cycle, the workflow state is never touched. The name is validated against the SAME declarative window as spec publication (config/workflow/task-name.yaml: blank / too-short / too-long / multi-line values refuse typed `contract_violation`); refs resolve first, a stale `expected_lock` refuses typed `conflict`, re-applying the name the task already carries is a side-effect-free NO-OP (`changed=false`), an effective change bumps lock_version and appends one `task.human_name.set` event in the SAME transaction. The formal title is never rewritten (REQ-TN-01). Mirrors `task rename`.",
            |c: &mut Call<'_>, r: TaskRenameReq| c.api.task_rename(r),
        ),
        row(
            "task.report",
            OpClass::Read,
            "The quality report shown at the QA gate: the CURRENT report, or — when the task was returned to rework and no re-audit has published yet — the STALE predecessor under an explicit freshness marker (never passed off as the decision). Artifact identity, the finished «название вида · vN» heading, contract, machine body and the stored human rendering. Mirrors `task report`.",
            |c: &mut Call<'_>, r: TaskReportReq| c.api.task_report(&r.id_prefix),
        ),
        row(
            "task.restate",
            OpClass::Mutation,
            "Человек переписывает изначальную постановку задачи. В DRAFT/STATEMENT меняются только поля; на начатом пути это rewind в STATEMENT (результаты ниже → STALE), чтобы постановщик проверил новую постановку. Причина обязательна. Mirrors `task restate`.",
            |c: &mut Call<'_>, r: TaskRestateReq| {
                c.api
                    .task_restate(&r.id_prefix, r.title, r.description, &r.reason)
            },
        ),
        row(
            "task.resume",
            OpClass::Mutation,
            "Resume a PAUSED/BLOCKED/FAILED task or answer-driven restore, subject to the dependency gate. Mirrors `task resume`.",
            |c: &mut Call<'_>, r: TaskResumeReq| c.api.task_resume(&r.id_prefix),
        ),
        row(
            "task.return",
            OpClass::Mutation,
            "QA → REWORK. Mirrors `task return`.",
            |c: &mut Call<'_>, r: TaskReturnReq| c.api.task_return(&r.id_prefix, r.rationale),
        ),
        row(
            "task.review",
            OpClass::Mutation,
            "Record the reviewer verdict in REVIEW. Mirrors `task review`.",
            |c: &mut Call<'_>, r: TaskReviewReq| {
                c.api.task_review(&r.id_prefix, r.verdict, r.summary)
            },
        ),
        row(
            "task.revise",
            OpClass::Mutation,
            "Publish/replace the REQUIREMENTS_SPEC and move to REVIEW through the contract gate. Mirrors `task revise`.",
            |c: &mut Call<'_>, r: ReviseReq| c.api.task_revise(r),
        ),
        row(
            "task.rewind",
            OpClass::Mutation,
            "Человек проходит путь заново с названной стадии: адрес перехода берётся из объявления процесса (rewind_to_*), результаты этой стадии и всех следующих помечаются STALE (ничего не удаляется), причина обязательна и ложится в журнал. Только человек; принятую задачу перепройти нельзя. Mirrors `task rewind`.",
            |c: &mut Call<'_>, r: TaskRewindReq| c.api.task_rewind(&r.id_prefix, &r.to, &r.reason),
        ),
        row(
            "task.run",
            OpClass::Mutation,
            "ASYNC launch (REQ-AR-04): starts a detached platform runner in its own session, returns the run number and the execution handle as soon as the runner opened the row — never waits for a role, never leaves the role in the caller's process group. A second launch is the typed `already_running` outcome naming the execution that owns the task (REQ-AR-06); a human-executed state is `refused` with a reason. `line` is the platform's one sentence for the outcome (a window prints it verbatim). force_reaudit carries the --force-reaudit gate semantics. Mirrors `devai task run`.",
            |c: &mut Call<'_>, r: RunReq| c.api.task_run(r),
        ),
        row(
            "task.signature",
            OpClass::Read,
            "The APPROVAL card's signable surface, from stored facts only: the presented REQUIREMENTS_SPEC (CURRENT, else the last one with current=false) with its human paragraph, requirements (id/statement/acceptance_criteria/constraints) and document open_questions; the reviewer block (verdict as stored, human paragraph or its summary, honest note per missing/unreadable branch); the previous spec version with a human field diff that also states, per side, whether that side carries its own paragraph at all (a readable pre-protocol version has none — the business-description fallback is never diffed as one); the two independent signature rights may_approve/may_reject with the first denial code; and the newest stored signature fact (decision row preferred over event, spec_seq only from resolvable refs). One read for the whole card — no per-item artifact reads, no writes, no re-derivation. Mirrors `task signature`.",
            |c: &mut Call<'_>, r: TaskSignatureReq| c.api.task_signature(&r.id_prefix),
        ),
        row(
            "task.start",
            OpClass::Mutation,
            "DRAFT → ANALYSIS through workflow::start. Mirrors `task start`.",
            |c: &mut Call<'_>, r: TaskStartReq| c.api.task_start(&r.id_prefix),
        ),
        row(
            "task.status",
            OpClass::Read,
            "Current state plus the operations the platform permits next, the CURRENT artifacts, open questions, the RUNNING executions with their liveness fact and the platform's sentence for it (checked at every read), and — at the QA gate — each action's public availability and platform refusal. Mirrors `task status`.",
            |c: &mut Call<'_>, r: TaskStatusReq| c.api.task_status(&r.id_prefix),
        ),
        row(
            "task.unlink",
            OpClass::Mutation,
            "Supersede an ACTIVE edge; the row stays as history immutable (OQ7) and the edge is returned AS IT WAS while ACTIVE — the row's own actor is the original author, the superseder is `superseded_by`. Mirrors `task unlink`.",
            |c: &mut Call<'_>, r: DependReq| c.api.task_unlink(r),
        ),
        row(
            "task.usage",
            OpClass::Read,
            "Расход токенов задачи из СТОРА (execution_usage), без разбора логов: «израсходовано X из Y» одной строкой, эффективный лимит задачи (объявленный в конфиге плюс поднятый решением человека), модели прогонов, число прогонов, число прогонов с НЕИЗВЕСТНЫМ расходом (не ноль) и стоимость с числом прогонов без цены. Без лимита отдаёт «без лимита». Прогоны, закрытые без отчёта, присутствуют с measured=false и причиной.",
            |c: &mut Call<'_>, r: TaskUsageReq| c.api.task_usage(&r.id_prefix),
        ),
        row(
            "task.workspace_changes",
            OpClass::Read,
            "The committed changeset of the task's isolated workspace: file list with A/M/D status markers between the stored bound baseline (the bound_head of the first worktree.prepared) and the branch tip — or, once the branch is gone, between the baseline and the last stored worktree.committed stamp when those shas still resolve (state 'historical', partial marker). Verdicts in data: no_isolation / live / historical / unavailable; a zero-change run is an empty list with the zero_changes marker, never an error. Read-only git plumbing over stored facts; nothing is written. Mirrors `task workspace`.",
            |c: &mut Call<'_>, r: TaskWorkspaceChangesReq| {
                c.api.task_workspace_changes(&r.id_prefix)
            },
        ),
        row(
            "task.workspace_diff",
            OpClass::Read,
            "Readable unified diff of ONE changeset-listed file of the task's rework branch between exactly the baseline and tip task.workspace_changes used (same resolution, so list and diff are consistent by construction). A path outside the changeset is a typed not_found the consumer branches on by code; binary content is a binary fact with the stored size — raw bytes are never rendered. Mirrors `task workspace-diff`.",
            |c: &mut Call<'_>, r: TaskWorkspaceDiffReq| {
                c.api.task_workspace_diff(&r.id_prefix, &r.path)
            },
        ),
        row(
            "task.workspace_diff_full",
            OpClass::Read,
            "The same single-file diff as task.workspace_diff over the same baseline..tip range and changeset check, printed with the WHOLE file as unchanged context (`git diff -U<whole>`). Exists so a reader can unfold the lines the compact diff hides without a second resolution and without recomputing git: range, verdicts and binary handling are identical by construction. Mirrors `task workspace-diff --full`.",
            |c: &mut Call<'_>, r: TaskWorkspaceDiffFullReq| {
                c.api.task_workspace_diff_full(&r.id_prefix, &r.path)
            },
        ),
        row(
            "task.workspace_live",
            OpClass::Read,
            "Живое рабочее дерево задачи: ветка, HEAD и изменённые файлы с числом строк, как их видит git ПРЯМО СЕЙЧАС (рабочее + индекс). `task.workspace_changes` показывает закоммиченный changeset, а у идущего прогона он ещё пуст, хотя роль уже правит файлы. Ничего не пишет; отсутствие дерева и чистое дерево названы (note).",
            |c: &mut Call<'_>, r: TaskWorkspaceLiveReq| c.api.workspace_live(&r.id_prefix),
        ),
        row(
            "task.workspace_live_diff",
            OpClass::Read,
            "Дифф одного файла ЖИВОГО рабочего дерева задачи: правки, которых ещё нет в коммите. Существует потому, что `task.workspace_diff` читает baseline..tip, а у идущего прогона там пусто, хотя файл уже меняется. Пустой дифф назван (note), отсутствие дерева — типизированный отказ.",
            |c: &mut Call<'_>, r: TaskWorkspaceLiveDiffReq| {
                Ok(c.api.workspace_live_diff(&r.id_prefix, &r.path)?)
            },
        ),
        row(
            "usage.overview",
            OpClass::Read,
            "Один снимок экрана расхода: сутки и месяц, топ-задачи по расходу за месяц, прогноз «на сколько хватит» по суточному бюджету (с честной пометкой оценки и «данных мало», когда прогонов с известным расходом меньше объявленного порога) и строка суточного гейта с цифрами, когда суточный бюджет исчерпан. Только чтение.",
            |c: &mut Call<'_>, _r: NoArgs| c.api.usage_overview(),
        ),
        row(
            "usage.summary",
            OpClass::Read,
            "Расход токенов по задаче / роли / модели за сутки, неделю, месяц или всё время: суммы входных и выходных токенов, стоимость известных прогонов, число прогонов, число прогонов с неизвестным расходом и число прогонов без цены, плюс та же выборка одной строкой totals. Только чтение: операция ничего не запускает, не меняет бюджеты и не пишет строк — суммы считаются из строк расхода стора, число прогонов из role_executions, поэтому сумма всегда сходится с числом прогонов.",
            |c: &mut Call<'_>, r: UsageSummaryReq| {
                c.api
                    .usage_summary(&r.period, &r.group_by, r.task.as_deref())
            },
        ),
    ]
}

/// A request model with no fields at all: the published `()` of an operation
/// that takes no arguments. An argument sent to it is refused like any other
/// undeclared field.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
pub struct NoArgs {}

/// `home.projects_all` / `home.tasks_all`: optionally narrowed to one home.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HomeOnlyReq {
    pub home: Option<String>,
}

/// `home.add` / `home.activate`: the path of the home the call is about.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HomePathReq {
    pub path: String,
}

/// `home.set_enabled`: the path and the flag it is set to.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct HomeEnabledReq {
    pub path: String,
    pub enabled: bool,
}
