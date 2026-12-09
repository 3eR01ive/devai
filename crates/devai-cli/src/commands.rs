//! The CLI surface. Cycle 2 (REQ-MUT-02/04): the command layer owns NO
//! store handle and touches NO store — every read AND every write runs as
//! a typed operation of `devai_api::Api`, and the handlers below only
//! render results (workflow rules stay where the API delegates:
//! `core::workflow` + the store, unchanged). Bootstrap is encapsulated too
//! (human-ratified Q2): `Api::open` owns the home, `Api::seed_config`
//! seeds it; `init`/seed are not registry operations, they are the
//! ratified OQ-10 bootstrap pair behind the API surface.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context as _, Result, bail};
use devai_core::types::*;
use devai_core::workflow;
use devai_runtime::Gate;
use uuid::Uuid;

use crate::outln;
use crate::{
    AgentCmd, ApiCmd, ArtifactCmd, Cmd, ContractCmd, ExecCmd, MergeCmd, ModelCmd, ProfileCmd,
    ProjectCmd, QuestionCmd, RoleCmd, TaskCmd,
};
use devai_api::{
    AdvanceReq, AgentAddReq, Api, ApiError, AskReq, ContractAddReq, DependReq, ExecStartReq,
    MutationResult, ProfileRatifyReq, ProfileRevokeReq, ProjectAddReq, PublishReq, ReviseReq,
    RunLaunch, RunReq, SupervisedRunReq, TaskCreateReq, TaskMergeReq, TaskProjectSetReq,
    TaskRenameReq,
};

pub struct Ctx {
    platform: crate::platform::Platform,
    home: PathBuf,
    actor: String,
}

impl Ctx {
    pub fn new(home: Option<&Path>, actor: Option<String>) -> Result<Ctx> {
        let dir = match home {
            Some(p) => p.to_path_buf(),
            None => {
                let base =
                    dirs::home_dir().context("no home directory; pass --home or set DEVAI_HOME")?;
                base.join(".devai")
            }
        };
        let actor =
            actor.unwrap_or_else(|| std::env::var("USER").unwrap_or_else(|_| "user".into()));
        // Since the server split (REQ-SRV-05) the console is a THIN CLIENT:
        // it opens no home, holds no store and reads no rule of its own. It
        // connects to `devai demon` on the first operation that needs it, and
        // a missing server is a typed `no_server` refusal naming the command
        // (REQ-SRV-02 AC1) — never a silent local shortcut.
        Ok(Ctx {
            platform: crate::platform::Platform::new(dir.clone(), actor.clone()),
            home: dir,
            actor,
        })
    }

    /// The platform door the console calls operations through. After the
    /// server split this is a CLIENT handle, not a store: reads and mutations
    /// alike are one published operation each, executed by the server.
    pub fn api(&self) -> &crate::platform::Platform {
        &self.platform
    }

    /// The one home the console was pointed at — the DIRECTORY a server is
    /// discovered in. Reading it opens nothing.
    pub fn home_dir(&self) -> &Path {
        &self.home
    }

    pub fn actor(&self) -> &str {
        &self.actor
    }

    /// The BOOTSTRAP door (ratified OQ-10, kept out of the operation
    /// registry): `devai init` seeds a home BEFORE any server can exist, and
    /// the hidden `__supervise` runner is the platform's own child process —
    /// both are the platform, not clients of it. Nothing else may use this.
    pub fn bootstrap_api(&self) -> Result<Api> {
        let session = if std::env::var_os("DEVAI_EVIDENCE_DIR").is_some() {
            devai_api::SessionKind::Role
        } else {
            devai_api::SessionKind::Human
        };
        Ok(Api::open_session(&self.home, &self.actor, session).context("open local store")?)
    }
}

/// Render an API error the way the CLI rendered the store error before the
/// API layer existed: `devai: <message>` on stderr, nonzero exit
/// (REQ-API-04 AC2 — an API failure is an explicit message, never an empty
/// or truncated output). `ApiError` Display forwards the inner text, so the
/// human-visible message is byte-identical to the pre-API path; mutation
/// refusals carry the operator text with a machine-readable code beside it
/// (REQ-MUT-08).
pub fn render_api_error(e: devai_api::ApiError) -> anyhow::Error {
    anyhow::anyhow!("{e}")
}

pub fn run(ctx: &Ctx, cmd: Cmd, json: bool) -> Result<()> {
    match cmd {
        // RATIFIED OQ-10 + human-ratified cycle-2 Q2: `init` seeds through
        // `Api::seed_config` — the bootstrap pair is encapsulated behind
        // the API (no consumer-side Store) yet never an operation of the
        // registry.
        Cmd::Init { config } => init(ctx, config.as_deref(), json),
        Cmd::Upgrade { apply } => upgrade(ctx, apply),
        Cmd::Project(c) => project(ctx, c, json),
        Cmd::Profile(c) => profile(ctx, c, json),
        Cmd::Task(c) => task(ctx, c, json),
        Cmd::Merge(c) => merge(ctx, c, json),
        Cmd::Artifact(c) => artifact(ctx, c, json),
        Cmd::Question(c) => question(ctx, c, json),
        Cmd::Role(c) => role(ctx, c, json),
        Cmd::Agent(c) => agent(ctx, c, json),
        Cmd::Model(c) => model(ctx, c, json),
        Cmd::Contract(c) => contract(ctx, c, json),
        Cmd::Exec(c) => exec(ctx, c, json),
        // PLATFORM INTERNAL (hidden): one detached runner. Its stdout/stderr
        // are the run's evidence log, so this arm prints only facts.
        Cmd::Supervise {
            task,
            run,
            ack,
            agent,
            workspace,
            force_reaudit,
            resume,
        } => supervise(
            ctx,
            task,
            run,
            ack,
            agent,
            workspace,
            force_reaudit,
            resume,
            json,
        ),
        Cmd::Api(c) => api_registry(ctx, c, json),
        Cmd::Budget {
            run,
            task,
            day,
            reason,
        } => budget(ctx, run, task, day, reason.as_deref(), json),
        // THE SERVER (REQ-SRV-02): the one command that brings the platform
        // up. Everything else in this binary is a client of it.
        Cmd::Demon { addr, scope } => demon(ctx, addr.as_deref(), scope.as_deref()),
        Cmd::Openapi { write } => openapi(write),
        Cmd::Usage {
            task,
            day,
            week,
            month,
            by,
        } => usage(ctx, task.as_deref(), day, week, month, by.as_deref(), json),
        Cmd::Export { task, out } => export(ctx, &task, &out, json),
        Cmd::Import { dir } => import(ctx, &dir, json),
    }
}

// ---------------------------------------------------------------------------
// usage (task 01a1b851, REQ-USG-09): the SAME numbers the window shows
// ---------------------------------------------------------------------------

/// `devai usage [--task ID] [--day|--week|--month] [--by task|role|model]`.
///
/// Two surfaces of ONE read: with `--task` the task card's numbers (spent,
/// limit, models, runs, unknown), without it the period summary. Both come
/// from the store through the published read operations — the CLI adds no
/// arithmetic of its own (REQ-USG-09 AC3).
fn usage(
    ctx: &Ctx,
    task: Option<&str>,
    day: bool,
    week: bool,
    month: bool,
    by: Option<&str>,
    json: bool,
) -> Result<()> {
    if let Some(id) = task {
        let v = ctx.api().task_usage(id).map_err(render_api_error)?;
        return print_task_usage(&v, json);
    }
    let v = ctx
        .api()
        .usage_summary(period_of(day, week, month), by.unwrap_or("totals"), None)
        .map_err(render_api_error)?;
    print_period_usage(&v, json)
}

/// The period the flags name. `--day` is explicit so the flag is not a silent
/// no-op; with no flag at all the command reads today (REQ-USG-09 AC2).
fn period_of(day: bool, week: bool, month: bool) -> &'static str {
    match (month, week, day) {
        (true, _, _) => "month",
        (_, true, _) => "week",
        _ => "day",
    }
}

/// The task's card numbers on the terminal: «израсходовано X из Y», the
/// models, the runs and — honestly — how many runs have no spend at all.
fn print_task_usage(v: &devai_api::TaskUsageView, json: bool) -> Result<()> {
    if json {
        outln!("{}", serde_json::to_string_pretty(v)?);
        return Ok(());
    }
    outln!("{}: {}", short_str(&v.task), v.task_name);
    outln!(
        "  {} · модель: {} · прогонов {}",
        v.line,
        if v.models.is_empty() {
            "неизвестна".to_string()
        } else {
            v.models.join(", ")
        },
        v.runs
    );
    if v.unknown > 0 {
        outln!(
            "  расход неизвестен у {} из {} прогонов (не ноль)",
            v.unknown,
            v.runs
        );
    }
    outln!("  стоимость: {}", cost_text(v.cost_usd, v.cost_unknown));
    if let Some(raised) = v.raised_to {
        outln!("  бюджет поднят решением человека до {raised} токенов");
    }
    Ok(())
}

/// The period summary on the terminal: totals first, then the rows of the
/// requested grouping. An empty period says so instead of printing an empty
/// table (REQ-USG-09 AC4).
fn print_period_usage(v: &devai_api::UsageSummaryView, json: bool) -> Result<()> {
    if json {
        outln!("{}", serde_json::to_string_pretty(v)?);
        return Ok(());
    }
    let says = match v.period.as_str() {
        "week" => "с начала недели",
        "month" => "с начала месяца",
        "all" => "за всё время",
        _ => "за текущие сутки",
    };
    outln!(
        "{}: {} токенов · прогонов {} · неизвестен расход у {}",
        says,
        v.totals.total_tokens,
        v.totals.runs,
        v.totals.unknown
    );
    outln!(
        "  вход {} · выход {} · стоимость {}",
        v.totals.prompt_tokens,
        v.totals.completion_tokens,
        cost_text(v.totals.cost_usd, v.totals.cost_unknown)
    );
    if v.totals.runs == 0 {
        outln!(
            "  прогонов за период не было — считать нечего (это не «ноль потрачено» от \
             провайдера)"
        );
        return Ok(());
    }
    print_bucket_rows(&v.rows);
    Ok(())
}

/// One line per bucket of the requested grouping: the key (named for a task),
/// its tokens, its runs and — beside the sum — the runs with no spend at all.
fn print_bucket_rows(rows: &[devai_api::UsageBucketView]) {
    for r in rows {
        let name = r.name.clone().unwrap_or_else(|| r.key.clone());
        outln!(
            "  {name}: {} токенов · прогонов {} · неизвестно {}",
            r.total_tokens,
            r.runs,
            r.unknown
        );
    }
}

/// The money of a read: the known sum, or «неизвестна» when the runs carried
/// no price — never "$0.00" standing in for an unknown (REQ-USG-02 AC1).
fn cost_text(sum_usd: f64, cost_unknown: i64) -> String {
    let mut text = if sum_usd > 0.0 {
        format!("${sum_usd:.2}")
    } else if cost_unknown > 0 {
        "неизвестна (нет цены модели в конфиге)".to_string()
    } else {
        "—".to_string()
    };
    if sum_usd > 0.0 && cost_unknown > 0 {
        text.push_str(&format!(" (у {cost_unknown} прогонов цены нет)"));
    }
    text
}

// ---------------------------------------------------------------------------
// api registry (REQ-API-06 AC4: the published contract, one command)
// ---------------------------------------------------------------------------

fn api_registry(ctx: &Ctx, cmd: ApiCmd, json: bool) -> Result<()> {
    match cmd {
        ApiCmd::Registry => {
            // R3 QA (da/api-contract): the machine-readable rendering is
            // the versioned PUBLICATION (single source SURFACE_VERSION);
            // the human view stays byte-identical — the version belongs to
            // the contract artifact, not to operator prose.
            let publication = ctx
                .api()
                .api_registry_publication()
                .map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&publication)?);
            } else {
                let ops = publication.operations;
                for o in &ops {
                    // The class token comes from the server, verbatim: the
                    // console does not map classes of its own.
                    let class = o.class.token();
                    outln!("{}  [{class}]  in={}  out={}", o.name, o.input, o.output);
                    outln!("    {}", o.description);
                }
                outln!(
                    "--- {} operations published (RATIFIED OQ-10 init/seed stay the bootstrap pair encapsulated behind the API, not operations of this registry)",
                    ops.len()
                );
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// demon — the platform SERVER (REQ-SRV-02 AC1/AC2)
// ---------------------------------------------------------------------------

/// `devai demon`: bring the platform up. The command is the ONLY way the
/// server exists (no unit, no autostart), it prints the address it bound and
/// the OpenAPI document, and a second start against the same home is refused
/// with the running one — never a silent second server.
fn demon(ctx: &Ctx, addr: Option<&str>, scope: Option<&str>) -> Result<()> {
    let scope = match scope {
        Some(text) => devai_server::Scope::parse(text)
            .with_context(|| format!("unknown scope `{text}`: use `write` (default) or `read`"))?,
        None => devai_server::Scope::Write,
    };
    let bind = addr.unwrap_or("127.0.0.1:0");
    devai_server::serve(devai_server::Options {
        home: ctx.home_dir().to_path_buf(),
        actor: Some(ctx.actor().to_string()),
        bind: bind.to_string(),
        scope,
    })
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// `devai openapi [--write]` — the contract artifact (REQ-SRV-03 AC2). The
/// document is the server's own generator, so there is no second hand-written
/// spec to drift: `--write` refreshes `docs/openapi.json`, and the server's
/// test fails when the tree is stale.
fn openapi(write: bool) -> Result<()> {
    if write {
        let root = std::env::current_dir()?;
        devai_server::openapi::write_artifact(&root)
            .with_context(|| format!("запись {}", devai_server::openapi::ARTIFACT_PATH))?;
        outln!("{} обновлён", devai_server::openapi::ARTIFACT_PATH);
        return Ok(());
    }
    let document = devai_server::openapi::artifact();
    outln!("{}", serde_json::to_string_pretty(&document)?);
    Ok(())
}

// ---------------------------------------------------------------------------
// init
// ---------------------------------------------------------------------------

/// Свести дерево дома с тем, что несёт сборка: платформенные декларации
/// (процесс и его компаньоны) обновляются, настройки человека не перетираются.
fn report_sync(ctx: &Ctx, home: &Path, apply: bool) -> Result<()> {
    let _ = home;
    let r = ctx.bootstrap_api()?.sync_platform_config(apply)?;
    let verb = if apply {
        "обновлено"
    } else {
        "будет обновлено"
    };
    if !r.written.is_empty() {
        outln!("{} ({}): {}", verb, r.written.len(), r.written.join(", "));
    }
    if !r.pending.is_empty() {
        // Это не проблема, а норма: файлы принадлежат человеку, обновление их
        // не касается. Рядом лежит вариант сборки — сравнить, если захочется.
        outln!(
            "ваши настройки (обновление их не трогает): {}",
            r.pending.join(", ")
        );
    }
    if r.written.is_empty() && r.pending.is_empty() {
        outln!("конфигурация дома совпадает со сборкой");
    }
    Ok(())
}

/// `devai upgrade [--apply]` — тот же свод, что делает `init`, но отдельным
/// явным шагом: сначала посмотреть, потом применить.
fn upgrade(ctx: &Ctx, apply: bool) -> Result<()> {
    let home = ctx.home_dir();
    outln!("дом: {}", home.display());
    if !apply {
        outln!("режим просмотра: ничего не пишется (добавьте --apply, чтобы применить)");
    }
    report_sync(ctx, &home.join("config"), apply)
}

fn init(ctx: &Ctx, config_dir: Option<&Path>, json: bool) -> Result<()> {
    // The bootstrap pair (ratified OQ-10) is the ONE thing that runs BEFORE a
    // server can exist: initialising the home is what creates the store the
    // server will own. It stays local by design (spec open question 1) and is
    // not an operation of the registry.
    let api = ctx.bootstrap_api()?;
    let (seeded, cfg_path) = match config_dir {
        Some(dir) => (
            api.seed_config(Some(dir)).map_err(render_api_error)?,
            dir.to_path_buf(),
        ),
        None => {
            let dir = api.home().join("config");
            (api.seed_config(None).map_err(render_api_error)?, dir)
        }
    };
    if json {
        outln!(
            "{}",
            serde_json::json!({"home": api.home(), "config": cfg_path, "roles_seeded": seeded})
        );
    } else {
        outln!("devai home: {}", api.home().display());
        outln!("config tree: {}", cfg_path.display());
        // Софт мог обновиться: дом догоняем ЗДЕСЬ, а не молчаливым падением
        // «process.version N is not supported by this build».
        report_sync(ctx, &cfg_path, true)?;
        if seeded > 0 {
            outln!("seeded/updated {seeded} role version(s) from config");
            outln!(
                "edit {}/criteria/*.yaml, evaluation/*.yaml or roles/*.yaml and re-run `devai init` to bump versions",
                cfg_path.display()
            );
            if config_dir.is_some() {
                outln!(
                    "the engine reads evaluation profiles from $DEVAI_CONFIG — export DEVAI_CONFIG={}",
                    cfg_path.display()
                );
            }
        } else {
            outln!("store already initialized (config unchanged)");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// project
// ---------------------------------------------------------------------------

fn project(ctx: &Ctx, cmd: ProjectCmd, json: bool) -> Result<()> {
    match cmd {
        ProjectCmd::Add {
            name,
            description,
            repo,
        } => {
            let p = ctx
                .api()
                .project_add(ProjectAddReq {
                    name,
                    description,
                    repos: repo,
                })
                .map_err(render_api_error)?;
            outln!("project {} ({})", p.name, short(&p.id));
        }
        ProjectCmd::List => {
            let ps = ctx.api().project_list().map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&ps)?);
            } else if ps.is_empty() {
                outln!("(no projects)");
            } else {
                for p in ps {
                    outln!("{}  {}  repos={}", short(&p.id), p.name, p.repos.len());
                }
            }
        }
        ProjectCmd::Get { id } => match ctx.api().project_get(&id).map_err(render_api_error)? {
            Some(p) => {
                if json {
                    outln!("{}", serde_json::to_string_pretty(&p)?);
                } else {
                    outln!("id:          {}", p.id);
                    outln!("name:        {}", p.name);
                    outln!("description: {}", p.description);
                    for r in p.repos {
                        outln!("repo:        {r}");
                    }
                }
            }
            None => bail!("project `{id}` not found"),
        },
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// profile rules ratification (task 01a1bacf)
// ---------------------------------------------------------------------------

/// The HUMAN door to the project overlay. `status` is a read; `ratify` and
/// `revoke` are human-only operations of the API registry (no engine, role
/// or agent path reaches them). Presentation only: the fingerprint, the
/// force rule and the decision row all come from the API.
fn profile(ctx: &Ctx, cmd: ProfileCmd, json: bool) -> Result<()> {
    match cmd {
        ProfileCmd::Status { project } => profile_status(ctx, &project, json),
        ProfileCmd::Ratify {
            task,
            project,
            items,
            all,
            rationale,
        } => profile_ratify(
            ctx,
            ProfileRatifyReq {
                task,
                project,
                items,
                all,
                rationale,
            },
            json,
        ),
        ProfileCmd::Revoke {
            decision,
            rationale,
        } => profile_revoke(
            ctx,
            ProfileRevokeReq {
                decision,
                rationale,
            },
            json,
        ),
    }
}

/// `profile status`: the edition fingerprint and every item's force. One line
/// per item, and the OUT line always carries the reason, so a narrowed profile
/// is never silent (RV9).
fn profile_status(ctx: &Ctx, project: &str, json: bool) -> Result<()> {
    let s = ctx.api().profile_state(project).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&s)?);
        return Ok(());
    }
    outln!("project: {} ({})", s.project_name, s.project_id);
    outln!("rules:   {}", s.file);
    outln!("edition: {}", s.edition);
    outln!(
        "items:   {} (in force: {})",
        s.items.len(),
        s.items.iter().filter(|i| i.in_force).count()
    );
    for i in &s.items {
        match (&i.in_force, &i.decision, &i.actor) {
            (true, Some(d), Some(a)) => {
                outln!("  IN FORCE  {}  by {}  decision {}", i.target_id, a, d)
            }
            _ => outln!(
                "  OUT       {}  {}",
                i.target_id,
                i.reason.as_deref().unwrap_or("нератифицирован")
            ),
        }
    }
    Ok(())
}

/// `profile ratify`: the human act. The line says whether the decision was
/// RECORDED now or reused, so an operator can tell a fresh act from a repeat.
fn profile_ratify(ctx: &Ctx, req: ProfileRatifyReq, json: bool) -> Result<()> {
    let r = ctx.api().profile_ratify(req).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    outln!(
        "ratified: decision {} ({})",
        r.decision.id,
        if r.recorded_now {
            "recorded"
        } else {
            "already recorded — reused"
        }
    );
    outln!("project: {}  file: {}", r.project_id, r.file);
    outln!("edition: {}", r.edition);
    outln!("items:   {}", r.items.join(", "));
    outln!(
        "actor:   {}  rationale: {}",
        r.decision.actor,
        r.decision.rationale.as_deref().unwrap_or("")
    );
    outln!(
        "next:    profile status {} — the items are now in force",
        r.project_id
    );
    Ok(())
}

/// `profile revoke`: the separate human act that takes a ratification out of
/// force. The closing line also states that the rules file was NOT rewritten —
/// that is the promise of RV6, not an implementation detail.
fn profile_revoke(ctx: &Ctx, req: ProfileRevokeReq, json: bool) -> Result<()> {
    let r = ctx.api().profile_revoke(req).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&r)?);
        return Ok(());
    }
    outln!(
        "revoked: decision {} takes {} out of force",
        r.decision.id,
        r.revoked.id
    );
    outln!(
        "project: {}  file: {}  edition: {}",
        r.project_id,
        r.file,
        r.edition
    );
    outln!(
        "items:   {} — now OUT of force; the rules file was not touched",
        r.items.join(", ")
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// task
// ---------------------------------------------------------------------------

/// Cycle 2 (REQ-MUT-02): every mutation arm below calls an `Api` operation;
/// the handler owns only presentation. Reads were routed the same way since
/// cycle 1 — the CYCLE-2 PENDING marks are gone because the plane moved.
/// R4 QA (cl/short-units): the arm bodies live in private handlers grouped
/// by subcommand plane — intake, reads, lifecycle, requirements revision,
/// execution, the dependency plane. This is the routing table only; every
/// statement moved VERBATIM, stdout is unchanged (the cli-snapshot parity
/// pins that). R1 rework: the table names the planes and `task_verbs` names
/// the verbs, so a new subcommand adds one arm, not a longer body.
fn task(ctx: &Ctx, cmd: TaskCmd, json: bool) -> Result<()> {
    match cmd {
        cmd @ TaskCmd::New { .. } => task_new(ctx, cmd, json)?,
        cmd @ TaskCmd::Revise { .. } => task_revise(ctx, cmd)?,
        cmd @ TaskCmd::Rename { .. } => task_rename_arm(ctx, cmd, json)?,
        cmd @ (TaskCmd::SetProject { .. } | TaskCmd::BackfillProject { .. }) => {
            task_binding_plane(ctx, cmd, json)?
        }
        cmd @ (TaskCmd::List
        | TaskCmd::Get { .. }
        | TaskCmd::Status { .. }
        | TaskCmd::Signature { .. }
        | TaskCmd::Progress { .. }
        | TaskCmd::Active
        | TaskCmd::Workspace { .. }
        | TaskCmd::WorkspaceDiff { .. }
        | TaskCmd::Report { .. }
        | TaskCmd::Events { .. }
        | TaskCmd::Decisions { .. }) => task_reads(ctx, cmd, json)?,
        cmd => task_verbs(ctx, cmd, json)?,
    }
    Ok(())
}

/// The verbs of the remaining planes: role execution and merge, the human
/// gate verdicts, the lifecycle holds and the dependency plane. Each plane
/// keeps its own handler — this only picks one.
fn task_verbs(ctx: &Ctx, cmd: TaskCmd, json: bool) -> Result<()> {
    match cmd {
        cmd @ (TaskCmd::Run { .. } | TaskCmd::Merge { .. } | TaskCmd::RatifyEmptyRework { .. }) => {
            task_execution(ctx, cmd, json)?
        }
        cmd @ (TaskCmd::Review { .. }
        | TaskCmd::Approve { .. }
        | TaskCmd::Reject { .. }
        | TaskCmd::Accept { .. }
        | TaskCmd::Return { .. }
        | TaskCmd::Unreturn { .. }) => task_verdicts(ctx, cmd)?,
        cmd @ (TaskCmd::Start { .. }
        | TaskCmd::Pause { .. }
        | TaskCmd::Resume { .. }
        | TaskCmd::Block { .. }
        | TaskCmd::Cancel { .. }
        | TaskCmd::Rewind { .. }
        | TaskCmd::Restate { .. }
        | TaskCmd::Fail { .. }) => task_state_ops(ctx, cmd)?,
        cmd @ (TaskCmd::Depend { .. }
        | TaskCmd::Dependencies { .. }
        | TaskCmd::Unlink { .. }
        | TaskCmd::Override { .. }
        | TaskCmd::Epics
        | TaskCmd::Graph) => task_dependency_plane(ctx, cmd, json)?,
        _ => unreachable!("the router sends only plane verbs to `task_verbs`"),
    }
    Ok(())
}

/// The task READ arms (R1 rework: the two `workspace` bodies used to sit
/// inline in `task` and every new arm grew the router). Statements are the
/// same as before, stdout unchanged.
fn task_reads(ctx: &Ctx, cmd: TaskCmd, json: bool) -> Result<()> {
    match cmd {
        TaskCmd::List => task_list(ctx, json)?,
        TaskCmd::Get { id } => task_get(ctx, &id, json)?,
        TaskCmd::Status { id } => status(ctx, &id, json)?,
        TaskCmd::Signature { id } => task_signature(ctx, &id, json)?,
        TaskCmd::Progress { id } => progress(ctx, &id, json)?,
        TaskCmd::Active => active_overview(ctx, json)?,
        TaskCmd::Workspace { id, execution } => {
            task_workspace(ctx, &id, execution.as_deref(), json)?
        }
        TaskCmd::WorkspaceDiff {
            id,
            path,
            full,
            execution,
        } => task_workspace_diff(ctx, &id, &path, execution.as_deref(), full, json)?,
        TaskCmd::Report { id } => show_report(ctx, &id, json)?,
        TaskCmd::Events { id, limit } => task_events(ctx, &id, limit, json)?,
        TaskCmd::Decisions { id } => task_decisions(ctx, &id, json)?,
        _ => unreachable!("the dispatcher routes only read arms to `task_reads`"),
    }
    Ok(())
}

/// `task workspace` — API task.workspace_changes, the committed changeset of
/// the task's isolated branch against the stored bound baseline (read-only
/// view; REQ-WV-01/03/07). The CLI renders the state verdicts as data, never
/// as errors.
fn task_workspace(ctx: &Ctx, id: &str, execution: Option<&str>, json: bool) -> Result<()> {
    let v = ctx
        .api()
        .task_workspace_changes(id, execution)
        .map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        render_workspace_changes(&v);
    }
    Ok(())
}

/// `task workspace-diff` — API task.workspace_diff: one file's diff over
/// exactly the range the changeset used (REQ-WV-02). A path outside the list
/// keeps the platform's not_found refusal (code + text).
fn task_workspace_diff(
    ctx: &Ctx,
    id: &str,
    path: &str,
    execution: Option<&str>,
    full: bool,
    json: bool,
) -> Result<()> {
    let v = if full {
        ctx.api().task_workspace_diff_full(id, path, execution)
    } else {
        ctx.api().task_workspace_diff(id, path, execution)
    }
    .map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&v)?);
    } else if let Some(diff) = &v.diff {
        outln!("{}", diff);
    } else if v.binary {
        outln!(
            "(modified, binary — {} bytes; raw bytes are not rendered)",
            v.size_bytes
                .map(|s| s.to_string())
                .unwrap_or_else(|| "size unknown".into())
        );
    } else {
        outln!("(state {} — no diffable content)", v.state);
        if let Some(n) = &v.note {
            outln!("  {n}");
        }
    }
    Ok(())
}

/// The `task new` intake arm: project resolution, description source, the
/// ATOMIC compound create (REQ-API-01), and presentation.
fn task_new(ctx: &Ctx, cmd: TaskCmd, json: bool) -> Result<()> {
    let TaskCmd::New {
        title,
        project,
        description,
        description_file,
        parent,
        blocked_by,
        idempotency_key,
    } = cmd
    else {
        unreachable!("the dispatcher routes only the New arm to `task_new`");
    };
    // REQ-DEP-07: a derived task records WHY it exists at the moment
    // it is created — the genealogy/blocking never leaves for the
    // operator chat. Dangling references fail loudly in the
    // operation, exactly as they would via `task depend`.
    let created = ctx
        .api()
        .task_create(TaskCreateReq {
            title,
            project_id: resolve_new_task_project(ctx, project.as_deref())?,
            description: read_task_description(description, description_file)?,
            parent,
            blocked_by,
            idempotency_key,
        })
        .map_err(render_api_error)?;
    render_task_created(&created.task, &created.linked, json)
}

/// The project name resolves through the API read FIRST, so its
/// not-found refusal keeps the exact position the command had.
/// Without `--project`, the ratified OQ-BIND-1 default applies (REQ-BIND-01,
/// C5 D1): the working directory is matched against the registered projects'
/// `repos` — repo=home — and an unambiguous single match binds the new task
/// to that project. Ambiguity binds NOTHING (the explicit flag is then the
/// only source of truth), no match keeps yesterday's projectless create.
fn resolve_new_task_project(ctx: &Ctx, project: Option<&str>) -> Result<Option<Id>> {
    let id = match project {
        Some(name) => Some(
            ctx.api()
                .project_get(name)
                .map_err(render_api_error)?
                .context(format!("project `{name}` not found"))?
                .id,
        ),
        None => default_project_for_cwd(ctx)?,
    };
    Ok(id)
}

/// REQ-BIND-01 (ratified OQ-BIND-1, mechanism (a)): auto-resolve the
/// owning project of a NEW task by the working directory. A project
/// matches when one of its `repos` EQUALS the cwd or is a DIRECTORY
/// ANCESTOR of it (component-wise, so `/home/a/dev` never matches a cwd
/// of `/home/a/development`). Exactly one matching project → bind it;
/// zero or several → bind nothing and let the explicit `--project` be
/// the source of truth. This read lives BEFORE creation; it never writes.
fn default_project_for_cwd(ctx: &Ctx) -> Result<Option<Id>> {
    let cwd =
        std::env::current_dir().context("resolve the working directory for the default project")?;
    let cwd = cwd.canonicalize().unwrap_or(cwd);
    let projects = ctx.api().project_list().map_err(render_api_error)?;
    let mut matched: Vec<Id> = Vec::new();
    for p in projects {
        for repo in &p.repos {
            if repo.is_empty() {
                continue;
            }
            let raw = Path::new(repo);
            let r = raw.canonicalize().unwrap_or_else(|_| raw.to_path_buf());
            if r.as_os_str().is_empty() {
                continue;
            }
            if cwd == r || cwd.starts_with(&r) {
                if !matched.contains(&p.id) {
                    matched.push(p.id);
                }
                break;
            }
        }
    }
    if matched.len() == 1 {
        Ok(matched.pop())
    } else {
        Ok(None)
    }
}

/// Description source: `--description-file` wins over `--description`.
fn read_task_description(description: String, file: Option<std::path::PathBuf>) -> Result<String> {
    match file {
        Some(f) => std::fs::read_to_string(&f).with_context(|| format!("read {}", f.display())),
        None => Ok(description),
    }
}

/// The `task new` rendering, both output modes (stdout parity).
fn render_task_created(t: &Task, linked: &[TaskDependency], json: bool) -> Result<()> {
    if json {
        outln!("{}", serde_json::to_string_pretty(&t)?);
    } else {
        outln!(
            "task {} created in DRAFT — workflow is owned by devai",
            short(&t.id)
        );
        for d in linked {
            outln!(
                "  depends {} {} ({} in {})",
                d.kind.as_str(),
                short(&d.depends_on_id),
                d.depends_on_state.as_str(),
                d.depends_on_display
            );
        }
        outln!("start it with: devai task start {}", short(&t.id));
    }
    Ok(())
}

fn task_list(ctx: &Ctx, json: bool) -> Result<()> {
    let ts = ctx.api().task_list().map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&ts)?);
    } else if ts.is_empty() {
        outln!("(no tasks)");
    } else {
        for t in ts {
            // REQ-TN-03: the list SIGNS tasks with the human name — the ONE
            // rule from core over stored task fields (name / draft showcase
            // / title), never a per-renderer copy.
            outln!(
                "{}  {:<17}  v{:>2}  {}",
                short(&t.id),
                t.state.as_str(),
                t.requirements_seq,
                t.display_sign()
            );
        }
    }
    Ok(())
}

fn task_get(ctx: &Ctx, id: &str, json: bool) -> Result<()> {
    let t = ctx.api().task_get(id).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&t)?);
    } else {
        print_task(&t);
    }
    Ok(())
}

fn task_events(ctx: &Ctx, id: &str, limit: Option<usize>, json: bool) -> Result<()> {
    let evs = ctx.api().task_events(id, limit).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&evs)?);
    } else {
        for e in evs {
            outln!(
                "{}  {:<28} {:<12} {}",
                e.created_at.format("%Y-%m-%d %H:%M:%S"),
                e.kind,
                e.actor,
                compact(&e.payload)
            );
        }
    }
    Ok(())
}

fn task_decisions(ctx: &Ctx, id: &str, json: bool) -> Result<()> {
    // New CLI surface over the API task.decisions read: the human
    // decision rows as data, available to any consumer.
    let ds = ctx.api().task_decisions(id).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&ds)?);
    } else if ds.is_empty() {
        outln!("(no decisions)");
    } else {
        for d in ds {
            outln!(
                "{}  {:<26} {:<10} by {}  {}",
                d.created_at.format("%Y-%m-%d %H:%M:%S"),
                d.kind,
                d.verdict.as_str(),
                d.actor,
                d.rationale.map(|s| ellipsis(&s, 100)).unwrap_or_default()
            );
            if !d.refs.is_empty() {
                outln!("    refs: {}", d.refs.join(", "));
            }
            // RV5 (task 01a1bacf): a ratification shows the EDITION it bound
            // and, for a revocation, the decision it took out of force — the
            // payload is the decision's own fact, not a re-derivation.
            if let Some(edition) = d.payload.get("edition").and_then(|v| v.as_str()) {
                outln!("    edition: {edition}");
            }
            if let Some(revokes) = d.payload.get("revokes").and_then(|v| v.as_str()) {
                outln!("    revokes: {revokes}");
            }
        }
    }
    Ok(())
}

/// Execution arms: role runs, the merge gate, the empty-rework ratification.
/// Each forwards to its existing dedicated handler (bodies untouched).
fn task_execution(ctx: &Ctx, cmd: TaskCmd, json: bool) -> Result<()> {
    match cmd {
        TaskCmd::Run {
            id,
            agent,
            workspace,
            force_reaudit,
            wait,
        } => task_run(
            ctx,
            &id,
            agent.as_deref().unwrap_or(""),
            workspace.as_deref(),
            force_reaudit,
            wait,
            json,
        )?,
        TaskCmd::Merge {
            id,
            workspace,
            rationale,
        } => task_merge(ctx, &id, workspace.as_deref(), rationale, json)?,
        TaskCmd::RatifyEmptyRework { id, rationale } => {
            ratify_empty_rework(ctx, &id, rationale, json)?
        }
        _ => unreachable!("the dispatcher routes only execution arms here"),
    }
    Ok(())
}

/// The single error path of an `Api` call in the task handlers — identical
/// rendering to the inline `.map_err(render_api_error)` the arms had before
/// (REQ-MUT-08: refusals keep the operator text and machine code).
fn op<T>(r: std::result::Result<T, ApiError>) -> Result<T> {
    r.map_err(render_api_error)
}

/// The human gate verdicts: review, approve, reject, accept, return — every
/// one is a single `Api` mutation rendered through `render_mutation`
/// (bodies moved verbatim).
fn task_verdicts(ctx: &Ctx, cmd: TaskCmd) -> Result<()> {
    match cmd {
        TaskCmd::Review {
            id,
            verdict,
            summary,
        } => {
            let v = Api::parse_verdict(&verdict).map_err(render_api_error)?;
            render_mutation(&op(ctx.api().task_review(&id, v, summary))?)?;
        }
        TaskCmd::Approve { id, rationale } => {
            // The approve act is persisted like every other human-gate act:
            // a workflow event AND a stored requirements_approval decision
            // row — the row is what makes the rationale a fact the QA
            // auditor is fed (precedent 01a1a0b5-0fcf). The API operation
            // owns both writes in the old order.
            let o = op(ctx.api().task_approve(&id, rationale))?;
            render_mutation(&o.mutation)?;
        }
        TaskCmd::Reject { id, rationale } => {
            render_mutation(&op(ctx.api().task_reject(&id, rationale))?)?
        }
        TaskCmd::Accept { id, rationale } => {
            // REQ-DEP-03: the human acceptance gate reads the stored
            // dependency graph — an open 'blocks' edge refuses the gate and
            // the refusal enumerates the blocking task ids as data. The one
            // release (RATIFIED DECISION OQ2) is the operator's explicit
            // `dependency_override` decision (see `task override` below).
            render_mutation(&op(ctx.api().task_accept(&id, rationale))?)?;
        }
        TaskCmd::Return { id, rationale } => {
            render_mutation(&op(ctx.api().task_return(&id, rationale))?)?;
        }
        TaskCmd::Unreturn { id, rationale } => {
            render_mutation(&op(ctx.api().task_unreturn(&id, rationale))?)?
        }
        _ => unreachable!("the dispatcher routes only verdict arms here"),
    }
    Ok(())
}

/// The lifecycle transitions and holds: start, pause, resume, block, cancel,
/// fail (bodies moved verbatim).
fn task_state_ops(ctx: &Ctx, cmd: TaskCmd) -> Result<()> {
    match cmd {
        TaskCmd::Start { id } => render_mutation(&op(ctx.api().task_start(&id))?)?,
        TaskCmd::Pause { id, reason } => render_mutation(&op(ctx.api().task_pause(&id, reason))?)?,
        TaskCmd::Resume { id } => {
            // REQ-DEP-03: resume from a hold state consults the stored graph
            // (open blockers enumerate into the refusal; "closed" = blocker
            // ACCEPTED per ratified OQ1). The only escape is the operator's
            // own `task override` ratification (ratified OQ2). Closing the
            // last blocker does NOT resume the task by itself — auto-unpause
            // is forbidden, resume stays a human command.
            render_mutation(&op(ctx.api().task_resume(&id))?)?;
        }
        TaskCmd::Block { id, reason } => render_mutation(&op(ctx.api().task_block(&id, reason))?)?,
        TaskCmd::Cancel { id, reason } => {
            render_mutation(&op(ctx.api().task_cancel(&id, reason))?)?
        }
        TaskCmd::Rewind { id, to, reason } => {
            render_mutation(&op(ctx.api().task_rewind(&id, &to, &reason))?)?
        }
        TaskCmd::Restate {
            id,
            title,
            description,
            reason,
        } => {
            // «-» = постановка целиком из stdin: длинный текст не должен
            // зависеть от экранирования кавычек в оболочке.
            let description = match description.as_deref() {
                Some("-") => {
                    use std::io::Read;
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s)?;
                    Some(s)
                }
                other => other.map(str::to_string),
            };
            render_mutation(&op(ctx.api().task_restate(
                &id,
                title,
                description,
                &reason,
            ))?)?
        }
        TaskCmd::Fail { id, reason } => render_mutation(&op(ctx.api().task_fail(&id, reason))?)?,
        _ => unreachable!("the dispatcher routes only state arms here"),
    }
    Ok(())
}

/// The `task revise` arm: publish a new REQUIREMENTS_SPEC version.
fn task_revise(ctx: &Ctx, cmd: TaskCmd) -> Result<()> {
    let TaskCmd::Revise { id, file, reason } = cmd else {
        unreachable!("the dispatcher routes only the Revise arm to `task_revise`");
    };
    let task_ref = ctx.api().task_get(&id).map_err(render_api_error)?;
    let content = std::fs::read(&file).with_context(|| format!("read {}", file.display()))?;
    let o = ctx
        .api()
        .task_revise(ReviseReq {
            id: task_ref.id.to_string(),
            name: file.display().to_string(),
            content,
            reason,
        })
        .map_err(render_api_error)?;
    outln!(
        "requirements v{} published → REVIEW",
        o.task.requirements_seq
    );
    if !o.staled_ids.is_empty() {
        outln!(
            "consequences: {} artifact(s) marked STALE:",
            o.staled_ids.len()
        );
        for s in &o.staled_ids {
            outln!("  stale  {s}");
        }
        outln!("old versions are kept in history; nothing was deleted");
    }
    outln!("next: {}", o.allowed_operations.join(" | "));
    Ok(())
}

/// The project-binding plane (C5 D1, REQ-BIND-02/03): the explicit
/// `task set-project` write and the ratified `task backfill-project`.
/// Both delegate to the registered API operations — this layer owns
/// presentation, never a second copy of the binding rules.
fn task_binding_plane(ctx: &Ctx, cmd: TaskCmd, json: bool) -> Result<()> {
    match cmd {
        TaskCmd::SetProject { id, project } => task_set_project(ctx, &id, &project, json),
        TaskCmd::BackfillProject { project } => task_backfill_project(ctx, &project, json),
        _ => unreachable!("the dispatcher routes only the binding arms here"),
    }
}

/// The `task rename` arm (REQ-TN, ratified OQ-TN-1): the human door to the
/// signboard, delegating to the registered `task.rename` operation. This
/// layer owns presentation only — the name window is the API's contract-
/// gated refusal (`contract_violation` renders the violation list), never a
/// CLI-side copy.
fn task_rename_arm(ctx: &Ctx, cmd: TaskCmd, json: bool) -> Result<()> {
    let TaskCmd::Rename {
        id,
        name,
        expected_lock,
    } = cmd
    else {
        unreachable!("the dispatcher routes only the Rename arm here");
    };
    let o = ctx
        .api()
        .task_rename(TaskRenameReq {
            id,
            name,
            expected_lock,
        })
        .map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&o)?);
    } else if o.changed {
        outln!(
            "task {} renamed → `{}` (title keeps the creator's words, lock {})",
            short(&o.task.id),
            o.human_name,
            o.task.lock_version
        );
    } else {
        outln!(
            "task {} already carries the name `{}` — nothing changed (lock {})",
            short(&o.task.id),
            o.human_name,
            o.task.lock_version
        );
    }
    Ok(())
}

fn task_set_project(ctx: &Ctx, id: &str, project: &str, json: bool) -> Result<()> {
    let o = ctx
        .api()
        .task_project_set(TaskProjectSetReq {
            id: id.to_string(),
            project: project.to_string(),
            expected_lock: None,
        })
        .map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&o)?);
    } else if o.changed {
        outln!(
            "task {} bound to project `{project}` (lock {})",
            short(&o.task.id),
            o.task.lock_version
        );
    } else {
        outln!(
            "task {} already carries project `{project}` — nothing changed (lock {})",
            short(&o.task.id),
            o.task.lock_version
        );
    }
    Ok(())
}

fn task_backfill_project(ctx: &Ctx, project: &str, json: bool) -> Result<()> {
    let o = ctx
        .api()
        .task_project_backfill(project)
        .map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&o)?);
        return Ok(());
    }
    outln!("backfill `{project}` (ratified rule: unbound NON-TERMINAL tasks only):");
    for id in &o.bound {
        outln!("  bound     {}", short(id));
    }
    for id in &o.already_bound {
        outln!("  already   {}", short(id));
    }
    for id in &o.skipped_terminal {
        outln!(
            "  terminal  {} — closed history keeps its old address",
            short(id)
        );
    }
    for id in &o.skipped_other_project {
        outln!(
            "  owned     {} — another project, never re-bound",
            short(id)
        );
    }
    outln!(
        "--- bound now {} · already {} · terminal {} · other {}",
        o.bound.len(),
        o.already_bound.len(),
        o.skipped_terminal.len(),
        o.skipped_other_project.len()
    );
    Ok(())
}

/// The dependency plane: edge registration, views, supersession, the
/// operator override, the epic registry and the graph (bodies moved
/// verbatim).
fn task_dependency_plane(ctx: &Ctx, cmd: TaskCmd, json: bool) -> Result<()> {
    match cmd {
        TaskCmd::Depend { id, on, kind } => task_depend(ctx, id, on, kind, json),
        TaskCmd::Dependencies { id } => task_dependencies_view(ctx, &id, json),
        TaskCmd::Unlink { id, on, kind } => task_unlink(ctx, id, on, kind, json),
        TaskCmd::Override {
            id,
            blocker,
            rationale,
        } => task_override(ctx, &id, blocker, rationale, json),
        TaskCmd::Epics => task_epics(ctx, json),
        TaskCmd::Graph => task_graph_view(ctx, json),
        _ => unreachable!("the dispatcher routes only dependency arms here"),
    }
}

fn task_depend(ctx: &Ctx, id: String, on: String, kind: String, json: bool) -> Result<()> {
    let kind = DependencyKind::parse(&kind).map_err(anyhow::Error::new)?;
    // Registration is LOUD at write (REQ-DEP-07 AC2): self-reference,
    // a duplicate edge, a dangling id or a cycle WITHIN one kind
    // (ratified OQ4: parent-DAG and blocks-DAG; a mixed
    // parent↔blocks cycle — the standard backfill/gate case — is
    // legal) never land in the store.
    let d = ctx
        .api()
        .task_depend(DependReq { id, on, kind })
        .map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&d)?);
    } else {
        outln!(
            "task {} —{}→ task {} recorded ({} in {}, by {}, {})",
            short(&d.task_id),
            d.kind.as_str(),
            short(&d.depends_on_id),
            d.depends_on_state.as_str(),
            d.depends_on_display,
            d.actor,
            d.created_at.format("%Y-%m-%d %H:%M:%S")
        );
    }
    Ok(())
}

fn task_dependencies_view(ctx: &Ctx, id: &str, json: bool) -> Result<()> {
    let v = ctx.api().task_dependencies(id).map_err(render_api_error)?;
    let t = v.task;
    let outgoing = v.outgoing;
    let incoming = v.incoming;
    if json {
        outln!(
            "{}",
            serde_json::json!({"task": t.id.to_string(), "outgoing": outgoing, "incoming": incoming})
        );
    } else {
        print_task(&t);
        outln!("---");
        print_dependency_edges(&outgoing, &incoming)?;
        print_epic_role(&outgoing, &incoming)?;
    }
    Ok(())
}

fn print_dependency_edges(outgoing: &[TaskDependency], incoming: &[TaskDependency]) -> Result<()> {
    outln!("depends on (outgoing): {}", outgoing.len());
    for d in outgoing {
        outln!(
            "  {:<7} {}  {:<13} {}  by {}",
            d.kind.as_str(),
            short(&d.depends_on_id),
            d.depends_on_state.as_str(),
            d.depends_on_display,
            d.actor
        );
    }
    outln!("dependents (incoming): {}", incoming.len());
    for d in incoming {
        outln!(
            "  {:<7} {}  {:<13} {}  by {}",
            d.kind.as_str(),
            short(&d.task_id),
            d.task_state.as_str(),
            d.task_display,
            d.actor
        );
    }
    Ok(())
}

fn print_epic_role(outgoing: &[TaskDependency], incoming: &[TaskDependency]) -> Result<()> {
    // REQ-DEP-06 + RATIFIED DECISION OQ8: no epic entity exists —
    // an epic VERTEX is a task with no outgoing ACTIVE 'parent'
    // edge and at least one incoming one — named by this same
    // dependency read; `task epics` lists the whole registry.
    let epic_children = incoming
        .iter()
        .filter(|d| d.kind == DependencyKind::Parent)
        .count();
    let own_parents = outgoing
        .iter()
        .filter(|d| d.kind == DependencyKind::Parent)
        .count();
    if epic_children > 0 && own_parents == 0 {
        outln!(
            "epic role: {epic_children} task(s) carry a 'parent' edge into this vertex, the vertex has no parent of its own (the registry is this view, not a table)"
        );
    }
    Ok(())
}

fn task_unlink(ctx: &Ctx, id: String, on: String, kind: String, json: bool) -> Result<()> {
    // RATIFIED DECISION OQ7: dependency edges are IMMUTABLE —
    // "removal" is a SUPERSEDED marker. The edge row keeps author
    // and created_at, gains who/when superseded it, and stays in
    // the table forever; only the live graph stops seeing it.
    let kind = DependencyKind::parse(&kind).map_err(anyhow::Error::new)?;
    let u = ctx
        .api()
        .task_unlink(DependReq { id, on, kind })
        .map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&u.edge)?);
    } else {
        outln!(
            "task {} —{}→ task {} superseded (edge {} stays as history, by {})",
            short(&u.edge.task_id),
            kind.as_str(),
            short(&u.edge.depends_on_id),
            short(&u.edge.id),
            u.superseded_by
        );
    }
    Ok(())
}

fn task_override(
    ctx: &Ctx,
    id: &str,
    blocker: Vec<String>,
    rationale: Option<String>,
    json: bool,
) -> Result<()> {
    // RATIFIED DECISION OQ2 — the human-escape of the dependency
    // gate. The refusal of resume/acceptance is unconditional, the
    // ONE release is this explicit operator ratification ("continue
    // despite"), recorded with the same decisions mechanism every
    // other human gate act uses. `refs` = the FULL task ids it
    // covers, so a NEW blocker opened later is NOT covered by an
    // old decision; closing the last blocker never resumes the task
    // by itself (auto-unpause forbidden) — resume stays a human act.
    let r = ctx
        .api()
        .task_override(id, blocker, rationale)
        .map_err(render_api_error)?;
    let blockers = r.override_blockers;
    if json {
        outln!(
            "{}",
            serde_json::json!({"task": r.task.id.to_string(), "override_blockers": blockers})
        );
    } else {
        outln!(
            "override recorded for task {}: continuing despite {} — the gate stands for any NEW blocker",
            short(&r.task.id),
            blockers.join(", ")
        );
        outln!(
            "the task stays in its hold state until a human runs `devai task resume {}`",
            short(&r.task.id)
        );
    }
    Ok(())
}

fn task_epics(ctx: &Ctx, json: bool) -> Result<()> {
    // REQ-DEP-06 + RATIFIED DECISION OQ8: the epic registry is a
    // VIEW over the same stored graph — epic = a task vertex with no
    // outgoing ACTIVE 'parent' edge and at least one incoming one,
    // derived by one dependency-table query. No epic entity exists.
    // (API task.epics read.)
    let epics = ctx.api().task_epics().map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&epics)?);
    } else {
        for e in &epics {
            outln!(
                "{}  {:<13} {}  ({} derived child/ren via 'parent')",
                short(&e.task.id),
                e.task.state.as_str(),
                e.task.display_sign(),
                e.derived_children
            );
        }
        if epics.is_empty() {
            outln!("(no epic vertices — no 'parent' tree roots in the graph)");
        }
    }
    Ok(())
}

fn task_graph_view(ctx: &Ctx, json: bool) -> Result<()> {
    // REQ-DEP-04/05: the planning-level "what is happening" is built
    // purely from the stored graph in ONE query — node = task +
    // state, edge = typed dependency; readiness needs no external
    // information. The epic registry (OQ8) is the same data shaped
    // by `task epics`; the READY mark below is blocker-purity (an
    // operator override releases the GATE, not the readiness view —
    // the blockers stay open until the blocker is ACCEPTED, OQ1).
    // (API task.graph read.)
    let gv = ctx.api().task_graph().map_err(render_api_error)?;
    let nodes = gv.graph;
    if json {
        outln!("{}", serde_json::json!({"graph": nodes, "ready": gv.ready}));
    } else {
        print_graph_human(&nodes)?;
    }
    Ok(())
}

fn print_graph_human(nodes: &[DependencyNode]) -> Result<()> {
    for n in nodes {
        let blockers = workflow::open_blockers(&n.task, &n.dependencies);
        let mark = if n.task.state.is_terminal() {
            "terminal".to_string()
        } else if blockers.is_empty() {
            "ready".to_string()
        } else {
            format!("open blockers: {}", blockers.join(", "))
        };
        outln!(
            "{}  {:<13} {}  [{mark}]",
            short(&n.task.id),
            n.task.state.as_str(),
            n.task.display_sign()
        );
        for d in &n.dependencies {
            // Ratified OQ-TN-5: BOTH ends of an edge carry the signboard.
            outln!(
                "    —{:<7}→ {}  {:<13} {}",
                d.kind.as_str(),
                short(&d.depends_on_id),
                d.depends_on_state.as_str(),
                d.depends_on_display
            );
        }
    }
    if nodes.is_empty() {
        outln!("(no tasks)");
    }
    Ok(())
}

/// Render the committed workflow mutation exactly as the old CLI `op()`
/// helper printed it: transition line, STALE/SUPERSEDED consequences, the
/// next allowed operations. The facts arrive typed from the API
/// (REQ-MUT-01: the operation returns the workflow result, not a store
/// proxy; REQ-MUT-08: one rendering path for success and refusal).
fn render_mutation(m: &MutationResult) -> Result<()> {
    if m.task.state != m.previous_state {
        outln!(
            "state: {} → {}",
            m.previous_state.as_str(),
            m.task.state.as_str()
        );
    } else {
        outln!("recorded ({})", m.event_kinds[0]);
    }
    if m.staled > 0 {
        outln!(
            "marked STALE: {} dependent artifact(s) — history preserved",
            m.staled
        );
    }
    if m.superseded > 0 {
        outln!("superseded: {}", m.superseded);
    }
    if !m.allowed_operations.is_empty() {
        outln!("next: {}", m.allowed_operations.join(" | "));
    }
    Ok(())
}

/// Text rendering of `task.workspace_changes` — the state verdict is a
/// presented fact (REQ-WV-07), the file list arrives in the operation's
/// path order, and the commit stamps show the per-run history.
fn render_workspace_changes(v: &devai_api::WorkspaceChangesView) {
    outln!("state: {}  (task {})", v.state, ellipsis(&v.task, 8));
    if let Some(b) = &v.branch {
        outln!("branch: {b}");
    }
    if let Some(h) = &v.bound_head {
        outln!("baseline (stored bound head): {h}");
    }
    if let Some(t) = &v.tip {
        outln!("tip: {t}");
    }
    if v.partial {
        outln!("partial: the branch is gone — rebuilt from stored commit stamps");
    }
    if let (Some(before), Some(after)) = (&v.head_before, &v.head_after) {
        outln!("merged into main: {before} -> {after}");
    }
    if let Some(n) = &v.note {
        outln!("note: {n}");
    }
    if v.zero_changes {
        outln!(
            "(isolation happened; zero changes against the baseline — a legitimate empty result)"
        );
    }
    for c in &v.commits {
        outln!(
            "  run {}  commit {}  {}",
            ellipsis(&c.execution, 8),
            ellipsis(&c.commit, 12),
            c.at.format("%Y-%m-%d %H:%M:%S")
        );
    }
    for f in &v.files {
        outln!("  {}  {}", f.status, f.path);
    }
}

/// Drive the task through every AUTONOMOUS stage with a real role
/// execution (API `task.run` — the engine drive including the single-writer
/// guard, which moved into the operation and keeps its labeled refusal
/// text). Stops at human gates (APPROVAL, acceptance) — never past them.
fn task_run(
    ctx: &Ctx,
    id: &str,
    agent: &str,
    workspace: Option<&Path>,
    force_reaudit: bool,
    wait: bool,
    json: bool,
) -> Result<()> {
    // REQ-AR-04: the launch is ASYNCHRONOUS. The command returns a handle and
    // exits; the role process belongs to the platform (REQ-AR-01) and is not
    // in this command's session or process group any more. `--wait` is the
    // separate, explicit wish to stay.
    let o = ctx
        .api()
        .task_run(RunReq {
            id: id.to_string(),
            agent: agent.to_string(),
            workspace: workspace.map(|p| p.to_path_buf()),
            force_reaudit,
        })
        .map_err(render_api_error)?;
    if json && (!wait || o.outcome == RunLaunch::Refused) {
        outln!("{}", serde_json::to_string_pretty(&o)?);
    } else if !json {
        render_launch_outcome(&o, id);
    }
    if o.outcome == RunLaunch::Refused || !wait {
        return Ok(());
    }
    // `--wait` on a task that already had a run waits for THAT run's owner
    // (the handle in `execution_id` is the execution that owns the task).
    let Some(first) = o.execution_id.as_deref() else {
        return Ok(());
    };
    wait_for_run(ctx, first, json)
}

/// The human rendering of the typed launch outcome (REQ-AR-04). The VERDICT
/// sentence is the platform's own (`RunStartOutcome::line`, the very string the
/// window's «перезапустить» prints) — the terminal does not re-word «что
/// произошло при запуске», it only adds the ids and hints a terminal can act
/// on. Extracted from `task_run` so the command's own body stays the launch +
/// the optional wait.
fn render_launch_outcome(o: &devai_api::RunStartOutcome, task: &str) {
    outln!("{}", o.line);
    if o.outcome == RunLaunch::Started {
        outln!(
            "run {}, state {}, task {} — the role runs in its own session; status: \
             `devai exec get <id>`, log tail: $DEVAI_HOME/evidence/<task>/<run>/supervisor.log; \
             wait: --wait",
            short(&Uuid::parse_str(&o.run_id).unwrap_or_else(|_| Uuid::nil())),
            o.state,
            short(&Uuid::parse_str(task).unwrap_or_else(|_| Uuid::nil())),
        );
    }
}

/// `--wait`: stay with the launched run until its PLATFORM-OWNED runner is
/// gone, then render the settled outcome the runner stored. It waits on the
/// runner PROCESS (REQ-AR-03), not on «no RUNNING row»: between two stages of
/// one chain there is a moment with no row, and that moment is not the end.
/// Closing this terminal does not disturb the run (REQ-AR-01/07).
///
/// The wait is a COURIER, not the owner: it is bounded by [`WAIT_MAX`], so a
/// process whose liveness never becomes provable cannot pin this terminal
/// forever (log/dead-ends). Hitting the bound says so and leaves the run
/// untouched — the platform-owned process keeps going either way.
fn wait_for_run(ctx: &Ctx, first_exec: &str, json: bool) -> Result<()> {
    let row = ctx.api().exec_get(first_exec).map_err(render_api_error)?;
    let since = std::time::Instant::now();
    loop {
        let state = devai_runtime::liveness::check_owner(
            row.owner_pid,
            row.owner_host.as_deref(),
            row.owner_process_start,
        );
        if state != devai_runtime::liveness::Liveness::Alive {
            break;
        }
        if since.elapsed() >= WAIT_MAX {
            outln!(
                "--wait stopped after {}h: execution {first_exec} is still owned by pid {:?} on \
                 {:?} and the run is NOT affected — check it later with `devai exec get {first_exec}`",
                WAIT_MAX.as_secs() / 3600,
                row.owner_pid,
                row.owner_host.as_deref().unwrap_or("-")
            );
            return Ok(());
        }
        std::thread::sleep(WAIT_POLL_INTERVAL);
    }
    let task_ref = row.task_id.to_string();
    let run_id = row
        .run_id
        .map(|r| r.to_string())
        .unwrap_or_else(|| row.id.to_string());
    match stored_outcome(ctx, &task_ref, &run_id)? {
        StoredOutcome::Settled(view) => render_run_outcome(&view, &run_id, json),
        StoredOutcome::Absent => {
            // No stored outcome: the runner stopped without finishing the chain
            // (killed, refused, engine error). The rows carry the reason — show
            // them.
            report_unfinished_run(ctx, &task_ref, &run_id, json)
        }
        StoredOutcome::Damaged(reason) => bail!(
            "run {run_id} stored an outcome that cannot be read ({reason}) — that is damaged \
             evidence, not a run without an outcome"
        ),
    }
}

/// What the run's `outcome.json` says: the settled report, its honest ABSENCE,
/// or the fact that a file is there and cannot be read. The three are different
/// facts (rl/error-handling) — a damaged file must never be reported as «the
/// runner stopped first», which would blame the run for a broken evidence file.
enum StoredOutcome {
    Settled(devai_api::RunOutcome),
    Absent,
    Damaged(String),
}

fn stored_outcome(ctx: &Ctx, task_ref: &str, run_id: &str) -> Result<StoredOutcome> {
    let path = devai_runtime::launch::run_evidence_dir(&ctx.api().home(), task_ref, run_id)
        .join(devai_runtime::launch::OUTCOME_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(StoredOutcome::Absent),
        Err(e) => return Ok(StoredOutcome::Damaged(format!("{}: {e}", path.display()))),
    };
    match serde_json::from_str(&text) {
        Ok(view) => Ok(StoredOutcome::Settled(view)),
        Err(e) => Ok(StoredOutcome::Damaged(format!("{}: {e}", path.display()))),
    }
}

/// The runner is gone and left no `outcome.json`: list the run's executions
/// and fail with the first recorded error. A separate function so
/// `wait_for_run` reads as «wait, then render» (short units).
fn report_unfinished_run(ctx: &Ctx, task_ref: &str, run_id: &str, json: bool) -> Result<()> {
    let es = ctx
        .api()
        .exec_list(Some(task_ref))
        .map_err(render_api_error)?;
    let of_run: Vec<&devai_api::ExecutionView> = es
        .iter()
        .filter(|e| e.execution.run_id.map(|r| r.to_string()).as_deref() == Some(run_id))
        .collect();
    if json {
        outln!("{}", serde_json::to_string_pretty(&of_run)?);
    } else {
        outln!("run {run_id} produced no outcome — the runner stopped first:");
        for e in &of_run {
            let row = &e.execution;
            outln!(
                "  {}  {:<22} {}{}",
                short(&row.id),
                row.role_slug,
                row.status.as_str(),
                row.error
                    .as_deref()
                    .map(|err| format!(" — {}", ellipsis(err, 200)))
                    .unwrap_or_default()
            );
        }
    }
    if let Some(row) = of_run.first() {
        if let Some(err) = &row.execution.error {
            bail!("the run did not finish: {err}");
        }
    }
    bail!("the run did not produce an outcome")
}

/// Render a SETTLED run the way the synchronous `task run` used to: the step
/// lines, then the human gate (paragraphs first — ratified OQ-HP-1) with the
/// stored quality report. `--json` keeps printing exactly the `RunReport`.
fn render_run_outcome(o: &devai_api::RunOutcome, run_id: &str, json: bool) -> Result<()> {
    if json {
        outln!("{}", serde_json::to_string_pretty(&o.report)?);
        return Ok(());
    }
    for s in &o.report.steps {
        outln!(
            "{} → {}: `{}` on `{}`  artifact {} ({})",
            s.from.as_str(),
            s.to.as_str(),
            s.role,
            s.agent,
            short(&s.artifact_id),
            s.artifact_kind.as_str(),
        );
        if let Some(sum) = &s.summary {
            outln!("   ↳ {}", ellipsis(sum, 160));
        }
    }
    render_gate(o);
    if !o.allowed_operations.is_empty() {
        outln!("next: {}", o.allowed_operations.join(" | "));
    }
    outln!("run: {run_id} (status: `devai exec list --run {run_id}`)");
    Ok(())
}

/// The gate block of a settled run: the stored human paragraphs FIRST
/// (ratified OQ-HP-1 — the operator reads them before anything else), then
/// what the gate is and what can be done at it. A flat dispatch over the
/// declared gate: each arm prints its own facts and shares only the two
/// helpers below.
fn render_gate(o: &devai_api::RunOutcome) {
    for (label, text) in &o.gate_human_paragraphs {
        outln!("── {label}: человеческий абзац ──");
        outln!("{text}");
    }
    match o.report.gate {
        Gate::WaitingApproval => {
            outln!("⏸ APPROVAL is a human gate — approve or reject the requirements");
        }
        Gate::WaitingAccept => {
            // Человеческий абзац того кода, который принимают, — первым
            // (ratified OQ-HP-1: implementation-report читается на этом гейте),
            // дальше идёт машинная половина отчёта.
            for (label, text) in &o.gate_human_paragraphs {
                outln!("── {label}: человеческий абзац ──");
                outln!("{text}");
            }
            render_freshness(o);
            render_quality_text(o);
            outln!("⏸ решение твоё: принять работу или вернуть её на переделку");
        }
        Gate::ReportFresh => {
            match &o.current_quality_report {
                Some(a) => outln!(
                    "⏸ quality report v{} ({}) is FRESH — it is bound to exactly the recomputed workspace revision; the auditor was NOT re-run",
                    a.seq,
                    short(&a.id)
                ),
                None => outln!(
                    "⏸ quality report is FRESH for the current workspace revision — the auditor was NOT re-run"
                ),
            }
            render_freshness(o);
            render_quality_text(o);
            outln!(
                "   decide explicitly: accept/return this report, or re-audit an unchanged workspace with `devai task run {} --force-reaudit`",
                short(&o.report.task_id)
            );
        }
        Gate::Terminal(st) => outln!("task finished: {}", st.as_str()),
        Gate::Hold(st) => outln!("task held in {} — release it first", st.as_str()),
    }
}

/// The freshness marker of the quality report, when the platform computed one.
fn render_freshness(o: &devai_api::RunOutcome) {
    if let Some(marker) = freshness_marker(o.gate_report_freshness.as_ref()) {
        outln!("{marker}");
    }
}

/// The platform-assembled quality report text, when the gate carries one.
fn render_quality_text(o: &devai_api::RunOutcome) {
    if let Some(text) = &o.gate_report_text {
        outln!("── quality report (platform-assembled) ──");
        outln!("{text}");
    }
}

/// The hidden runner arm (`supervise`, REQ-AR-01/03): open the execution
/// row owned by THIS detached process, hand the caller the id, drive the
/// chain, and close the row with the role's own outcome. Everything it prints
/// lands in the run's `supervisor.log` under the home's evidence tree.
fn supervise(
    ctx: &Ctx,
    task: String,
    run: String,
    ack: std::path::PathBuf,
    agent: Option<String>,
    workspace: Option<std::path::PathBuf>,
    force_reaudit: bool,
    resume: Option<String>,
    json: bool,
) -> Result<()> {
    let task_ref = task.clone();
    let run_ref = run.clone();
    let req = SupervisedRunReq {
        task_id: task,
        agent: agent.unwrap_or_default(),
        workspace,
        force_reaudit,
        run_id: run,
        ack,
        resume,
    };
    let api = ctx.bootstrap_api()?;
    let result = api.task_run_supervised(&req).map_err(render_api_error);
    let code = if matches!(&result, Ok(Some(_)) | Ok(None)) {
        0
    } else {
        1
    };
    record_runner_exit(&ctx.api().home(), &task_ref, &run_ref, code);
    render_supervised_result(result, json)
}

/// REQ-AR-03: the platform KEEPS the outcome in evidence — the runner's own
/// exit code and the bounded TAIL of this transcript (the ratified 4096
/// lines), written next to `supervisor.log` and `outcome.json` through the
/// SAME address `exec get` reads. The caller may be long gone; these files
/// are the platform's record.
fn record_runner_exit(home: &Path, task: &str, run: &str, code: i32) {
    let ev = devai_runtime::launch::run_evidence_dir(home, task, run);
    // ONE tail rule (QA R3); an unreadable transcript is named in the file
    // instead of being written as an empty tail.
    let tail = match devai_runtime::tail::read_tail(
        &ev.join(devai_runtime::launch::SUPERVISOR_LOG),
        devai_runtime::tail::TAIL_LINES,
    ) {
        Ok(tail) => tail,
        Err(e) => format!("(transcript unreadable: {e})"),
    };
    // R5: the record is best effort — the runner's exit is not cancelled by a
    // failed write — but the failure is NOT silence: it lands in this
    // process's stderr, which is the run's own `supervisor.log`.
    let tail_path = devai_runtime::launch::runner_tail_path(home, task, run);
    if let Err(e) = std::fs::write(&tail_path, format!("exit_code: {code}\n{tail}\n")) {
        devai_runtime::trace::note_failure("runner exit record", &tail_path, &e);
    }
}

/// What the runner prints to its own transcript once the chain is over: the
/// settled report, or the fact that the refusal travelled through the
/// handshake and there was nothing to drive.
fn render_supervised_result(
    result: Result<Option<devai_runtime::RunReport>>,
    json: bool,
) -> Result<()> {
    match result? {
        Some(report) => {
            if json {
                outln!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                outln!(
                    "run finished: task {} now {}",
                    short(&report.task_id),
                    report.now.as_str()
                );
                for s in &report.steps {
                    outln!("{} → {} ({})", s.from.as_str(), s.to.as_str(), s.role);
                }
            }
        }
        None => {
            // The refusal was handed to the caller through the handshake
            // (busy / not a role state / tripped brake); this process exits
            // cleanly, it has nothing to drive.
            outln!("nothing started — the caller was told through the handshake");
        }
    }
    Ok(())
}

/// The merge gate (REQ-WT-07): a plain `git merge` of the task's
/// platform-created `rework/<task-id>` branch into the workspace's current
/// baseline branch, performed ONLY because a human invoked this command.
///
/// This is the single merge path in the platform and it stays behind a human
/// subcommand — but the ACT now runs on the SERVER (`task.merge`), because the
/// console is a thin client like the window and the phone (REQ-SRV-05 AC2/AC4,
/// REQ-SRV-01): the CLI names the operation and the checkout, and holds no git
/// act of its own. It rewrites nothing: fast-forward or ordinary merge commit
/// made with the HUMAN's git identity; a conflict leaves the merge to the human,
/// unrecorded. The target baseline is the branch checked out when the command
/// runs (OQ-9: the business does not fix a configured baseline — what the human
/// has checked out is theirs to merge into). Task state is untouched by design:
/// the merge is a repository act, recorded as a decision + event, not a
/// workflow transition.
fn task_merge(
    ctx: &Ctx,
    id: &str,
    workspace: Option<&Path>,
    rationale: Option<String>,
    json: bool,
) -> Result<()> {
    let repo = match workspace {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().context("no current directory; pass --workspace")?,
    };
    let r = ctx
        .api()
        .task_merge_run(TaskMergeReq {
            id_prefix: id.to_string(),
            workspace: Some(repo.display().to_string()),
            rationale,
        })
        .map_err(render_api_error)?;
    if json {
        outln!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "task": r.task_id.to_string(), "branch": r.branch, "workspace": r.workspace,
                "head_before": r.head_before, "head_after": r.head_after,
            }))?
        );
    } else {
        outln!(
            "merged `{}` into {}  {} → {}",
            r.branch,
            r.workspace,
            r.head_before,
            r.head_after
        );
        outln!(
            "branch and worktree persist — their removal is a lifecycle decision the platform does not automate (OQ-1)"
        );
    }
    Ok(())
}

/// The EMPTY-REWORK GATE escape (REQ-RG-03), human-only like the merge gate:
/// the API `task.ratify_empty_rework` operation records (or reuses) the
/// pair-bound `rework_noop_ratified` Decision for the exact report pair
/// named by the most recent `qa.rework_gate_tripped` event of the latest
/// report, releases the gate's blocking question, and runs the withheld
/// REWORK → QA transition through the same core command
/// (`implementation_reported`), which now finds the pair-bound ratification
/// and cites its decision id on the transition event (AC3). No engine or
/// agent path reaches this handler — the decision can only be created by a
/// human invoking the CLI (AC2), and there is no timeout auto-pass (AC
/// constraint): without the explicit act the task simply stays parked.
fn ratify_empty_rework(ctx: &Ctx, id: &str, rationale: Option<String>, json: bool) -> Result<()> {
    let r = ctx
        .api()
        .task_ratify_empty_rework(id, rationale)
        .map_err(render_api_error)?;
    if json {
        outln!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "task": r.task.id.to_string(),
                "decision": r.decision.id.to_string(),
                "recorded_now": r.recorded_now,
                "prev_report": r.prev_report,
                "current_report": r.current_report,
                "state": r.state.as_str(),
            }))?
        );
    } else {
        outln!(
            "ratified: decision {} ({}) — the no-op rework is now a conscious operator passage",
            r.decision.id,
            if r.recorded_now {
                "recorded"
            } else {
                "reused stored"
            }
        );
        outln!(
            "pair: report {} → report {} on the same commit",
            r.prev_report,
            r.current_report
        );
        outln!(
            "state: {} → QA; the transition event cites the decision",
            r.task.state.as_str()
        );
        outln!("next: {}", r.allowed_operations.join(" | "));
    }
    Ok(())
}

fn task_signature(ctx: &Ctx, id: &str, json: bool) -> Result<()> {
    // API task.signature — the ONE read the window's signature card renders
    // (REQ-SIGN-07/10: the CLI mirror is part of the same delivery). Each
    // block is rendered by its own function, so no step hides another.
    let v = ctx.api().task_signature(id).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    outln!(
        "state: {}  may_approve: {}  may_reject: {}",
        v.state.as_str(),
        v.may_approve,
        v.may_reject
    );
    if let Some(d) = &v.may_approve_denied {
        outln!("approve denied: {d}");
    }
    if let Some(d) = &v.may_reject_denied {
        outln!("reject denied: {d}");
    }
    print_signature_spec(v.spec.as_ref());
    print_signature_review(v.review.as_ref(), v.review_note.as_deref());
    print_signature_previous(v.previous.as_ref(), v.previous_note.as_deref());
    print_signature_fact(v.signature.as_ref());
    Ok(())
}

fn print_signature_spec(spec: Option<&devai_api::SpecView>) {
    let Some(s) = spec else {
        outln!("--- spec: утверждать нечего (нет REQUIREMENTS_SPEC)");
        return;
    };
    outln!(
        "--- spec v{} ({})  current: {}",
        s.artifact.seq,
        s.artifact.name,
        s.current
    );
    if let Some(note) = &s.unavailable_note {
        outln!("  {note}");
    }
    outln!("{}", s.human_paragraph.as_deref().unwrap_or("(абзаца нет)"));
    for r in &s.requirements {
        outln!("  [{}] {}", r.id, r.statement);
        for ac in &r.acceptance_criteria {
            outln!("      AC: {ac}");
        }
        for c in &r.constraints {
            outln!("      · {c}");
        }
    }
    if let Some(note) = &s.requirements_note {
        outln!("  {note}");
    }
    if !s.open_questions.is_empty() {
        outln!("--- open questions ({})", s.open_questions.len());
        for (i, q) in s.open_questions.iter().enumerate() {
            outln!("  {}. {q}", i + 1);
        }
    }
}

fn print_signature_review(review: Option<&devai_api::ReviewView>, note: Option<&str>) {
    let Some(r) = review else {
        outln!("--- review: {}", note.unwrap_or("отчёта ревьювера нет"));
        return;
    };
    outln!(
        "--- review v{}  verdict: {}  current: {}",
        r.artifact.seq,
        r.verdict.as_deref().unwrap_or("—"),
        r.current
    );
    if let Some(note) = &r.note {
        outln!("  {note}");
    }
    if let Some(p) = &r.human_paragraph {
        outln!("{p}");
    }
}

fn print_signature_previous(previous: Option<&devai_api::PreviousView>, note: Option<&str>) {
    let Some(p) = previous else {
        outln!("--- previous: {}", note.unwrap_or("прошлой версии нет"));
        return;
    };
    outln!("--- previous: v{}", p.artifact.seq);
    // Rework R1: the paragraph slot of each side is stated by its typed
    // state — a readable pre-protocol version has no paragraph of its own,
    // and the business-description fallback is never printed as one.
    outln!(
        "  абзац: прошлая версия — {}, текущая — {}",
        p.diff.paragraph_previous,
        p.diff.paragraph_current
    );
    // A refused comparison states its reason instead of printing an
    // empty (and therefore misleading) diff (rework R3/R8).
    if let Some(note) = &p.diff.note {
        outln!("  {note}");
    }
    if let Some(note) = &p.diff.paragraph_note {
        outln!("  {note}");
    }
    for l in p.diff.paragraph.iter().chain(p.diff.requirements.iter()) {
        outln!("{} {}  {}", l.mark, l.label, l.text);
    }
}

fn print_signature_fact(fact: Option<&devai_api::SignatureFact>) {
    match fact {
        Some(s) => outln!(
            "--- signature: {} by {} at {} ({})  spec_seq: {:?}",
            s.kind,
            s.actor,
            s.at.to_rfc3339(),
            s.source,
            s.spec_seq
        ),
        None => outln!("--- signature: ещё не подписывалась"),
    }
}

fn status(ctx: &Ctx, id: &str, json: bool) -> Result<()> {
    // (API task.status read — StatusView is the machine-complete form.)
    let v = ctx.api().task_status(id).map_err(render_api_error)?;
    // REQ-PK-01/02: the stop facts ride the SAME read as the state — no
    // second operation, no second counter (REQ-PK-04 AC2).
    let stop = v.stop;
    let launch_failure = v.launch_failure;
    let t = v.task;
    let ops: Vec<String> = v.allowed_operations;
    let current: Vec<devai_api::ArtifactView> = v.current_artifacts;
    let open_q: Vec<Question> = v.open_questions;
    // REQ-AL-07: the attempt counter travels with the status read.
    let attempt_limit = v.attempt_limit;
    // REQ-QG-08: the gate's public availability is part of the status read —
    // a second console consumer reads the same fact the window sees.
    let quality_gate = v.quality_gate;
    // REQ-LV-05: the state read itself answers «идёт ли работа» — the words
    // are the platform's (`liveness_line`), never re-spelled here.
    let running = v.running_executions;
    if json {
        outln!(
            "{}",
            serde_json::json!({
                "task": t,
                "allowed_operations": ops,
                "current_artifacts": current,
                "open_questions": open_q,
                "attempt_limit": attempt_limit,
                "quality_gate": quality_gate,
                "running_executions": running,
                "stop": stop,
                "launch_failure": launch_failure,
            })
        );
    } else {
        print_task(&t);
        for r in &running {
            outln!("work:  {} · {}", r.role, r.liveness_line);
        }
        outln!("---");
        if let Some(a) = &attempt_limit {
            outln!("attempts: role {} — {}", a.role, a.line);
        }
        outln!("artifacts (current): {}", current.len());
        for a in &current {
            // REQ-NM-01: the human label leads; the id and the technical kind
            // stay beside it, muted, for reconciliation.
            outln!(
                "  {}  ({} v{} · {})",
                a.display,
                a.artifact.kind.as_str(),
                a.artifact.seq,
                short(&a.artifact.id)
            );
        }
        for q in &open_q {
            // REQ-NM-01: the question's own text is the line; the id closes it.
            outln!(
                "open question: {}{}  ({})",
                q.text,
                if q.blocking { " [BLOCKING]" } else { "" },
                short(&q.id)
            );
        }
        // REQ-PK-05: the stop is printed in HUMAN words — never the raw
        // event JSON. The numbers come from the same view the machine mode
        // serializes, so the two forms cannot disagree.
        if let Some(s) = &stop {
            print_stop(s);
        }
        if let Some(f) = &launch_failure {
            print_launch_failure(f);
        }
        outln!(
            "allowed operations: {}",
            if ops.is_empty() {
                "(none — task is terminal)".to_string()
            } else {
                ops.join(" | ")
            }
        );
    }
    Ok(())
}

/// The STOP section of `task status` (REQ-PK-05 AC1/AC2, ratified OQ-PK-6):
/// the declared phrase, the counter pair, the time, the actor, the stored
/// reason VERBATIM and the proposed action — the raw event is never dumped,
/// and the human form carries the declared PHRASE ONLY (the machine token
/// rides `--json`). The absence sentence is declared too, never a literal.
fn print_stop(s: &devai_api::StopView) {
    outln!("--- остановка: {}", s.why);
    outln!("  счётчик: {}", s.counter_text);
    outln!("  когда:   {}", s.at.format("%Y-%m-%d %H:%M:%S"));
    outln!("  кто:     {}", s.actor_word);
    if let Some(word) = &s.failure_class_word {
        outln!("  класс:   {word}");
    }
    outln!(
        "  причина: {}",
        s.reason.as_deref().unwrap_or(s.reason_absent.as_str())
    );
    outln!("  делать:  {}", s.action);
}

/// The failed-launch section of `task status` (REQ-PK-02 AC1/AC3): class,
/// time, counter pair, the stored reason verbatim and the action, plus the
/// declared sentence saying whether the task kept going or was parked by it.
/// The class PHRASE is what a human reads; its token stays in `--json`.
fn print_launch_failure(f: &devai_api::LaunchFailureView) {
    outln!("--- запуск не состоялся: {}", f.class_word);
    outln!("  когда:   {}", f.at.format("%Y-%m-%d %H:%M:%S"));
    outln!("  счётчик: {}", f.counter_text);
    if let Some(reason) = &f.reason {
        outln!("  причина: {reason}");
    }
    outln!("  делать:  {}", f.action);
    outln!("  задача:  {}", f.aftermath);
}

/// The human gate's viewing channel: the CURRENT quality report. A verdict
/// that must be signed must also be readable — after the run printed it, on
/// demand, forever (history is never deleted; only CURRENT is shown).
fn show_report(ctx: &Ctx, id: &str, json: bool) -> Result<()> {
    // (API task.report read — QualityReportView is the machine-complete
    // form; REQ-005 CURRENT-by-status selection lives in the API layer.)
    let v = ctx.api().task_report(id).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    outln!(
        "quality report v{}  artifact {}  contract {}  execution {}",
        v.seq,
        short_str(&v.artifact),
        v.contract,
        v.execution
            .as_deref()
            .map(short_str)
            .unwrap_or_else(|| "-".to_string())
    );
    outln!("---");
    // REQ-QH-05: the on-demand report channel takes the freshness fact from
    // the API view — a report the line has already left behind is announced
    // here too, never passed off as the current decision.
    if let Some(marker) = freshness_marker(v.freshness.as_ref()) {
        outln!("{marker}");
    }
    match v.report_text {
        Some(text) => outln!("{text}"),
        // Reports assembled before @2 carry no rendering: show the machine
        // JSON rather than pretend there is nothing to read.
        None => outln!(
            "{}",
            serde_json::to_string_pretty(&v.report).unwrap_or_default()
        ),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// artifacts
// ---------------------------------------------------------------------------

fn artifact(ctx: &Ctx, cmd: ArtifactCmd, json: bool) -> Result<()> {
    match cmd {
        ArtifactCmd::Publish {
            id,
            kind,
            file,
            name,
            depends,
            contract,
            execution,
            verdict,
            category,
        } => {
            let kind = ArtifactKind::parse(&kind.replace('-', "_")).map_err(anyhow::Error::new)?;
            let category =
                DataCategory::parse(&category.replace('-', "_")).map_err(anyhow::Error::new)?;
            // The task ref resolves before the file read — the exact order
            // the pre-cycle-2 handler had (error-position parity).
            ctx.api().task_get(&id).map_err(render_api_error)?;
            let content =
                std::fs::read(&file).with_context(|| format!("read {}", file.display()))?;
            // The publication runs in two API operations so the artifact
            // row prints BEFORE a failing advance — the store effects and
            // their order match the compound `artifact.publish` exactly.
            let row = ctx
                .api()
                .artifact_publish_row(PublishReq {
                    id: id.clone(),
                    kind,
                    name: name.unwrap_or_else(|| file.display().to_string()),
                    content,
                    depends,
                    contract,
                    execution,
                    verdict: verdict.clone(),
                    category,
                })
                .map_err(|e| {
                    // Gate parity (ratified OQ-FG-05, REQ-FG-08): the manual
                    // path runs the SAME contract gate as the engine loop — the
                    // API enforces, the CLI renders the ratified PRESENTATION:
                    // warning + the FULL violation list, then the refusal.
                    if let ApiError::ContractRejected {
                        contract,
                        violations,
                    } = &e
                    {
                        for v in violations {
                            eprintln!(
                                "warning: {contract} contract gate rejected this artifact: {v}"
                            );
                        }
                    }
                    render_api_error(e)
                })?;
            let a = row.artifact;
            if json {
                outln!("{}", serde_json::to_string_pretty(&a)?);
            } else {
                outln!(
                    "artifact {} {} v{} ({})",
                    a.kind.as_str(),
                    short(&a.id),
                    a.seq,
                    a.name
                );
            }
            // Some kinds carry the workflow forward — the advancing set is
            // owned by core (`ArtifactKind::advances_state`, QA R4): this
            // render derives membership from the SAME single source the
            // API compound and the standalone advance use.
            if kind.advances_state() {
                let adv = ctx
                    .api()
                    .artifact_advance(AdvanceReq {
                        id,
                        artifact_id: a.id.to_string(),
                        kind,
                        verdict,
                    })
                    .map_err(render_api_error)?;
                outln!("state: {} → {}", adv.from.as_str(), adv.to.as_str());
                if kind == ArtifactKind::ImplementationReport && adv.rework_gate {
                    outln!(
                        "⏸ EMPTY-REWORK GATE: report {} names the SAME commit as the previous one — the rework captured no new work; QA is withheld.",
                        short(&a.id)
                    );
                    outln!(
                        "   operator: ratify the no-op explicitly with `devai task ratify-empty-rework {} --rationale \"...\"`, or answer the question and re-run the implementation with real fixes",
                        short(&a.task_id)
                    );
                }
            } else if kind == ArtifactKind::QualityReport {
                outln!("quality report recorded; user decides via `devai task accept|return`");
            }
        }
        ArtifactCmd::List { id } => {
            // (API artifact.list read.)
            let as_ = ctx.api().artifact_list(&id).map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&as_)?);
            } else if as_.is_empty() {
                outln!("(no artifacts)");
            } else {
                for a in as_ {
                    // REQ-NM-01: «название · vN» leads; kind, status, id and
                    // the creator follow as the machine's second position.
                    outln!(
                        "{}  ({} {} · {} · {})  {}  {}",
                        a.display,
                        a.artifact.kind.as_str(),
                        a.artifact.status.as_str(),
                        short(&a.artifact.id),
                        a.artifact.created_by,
                        a.artifact.seq,
                        a.artifact.name
                    );
                }
            }
        }
        ArtifactCmd::Cat { artifact_id } => {
            // (API artifact.bytes read — the raw stored content, identical
            // bytes to the pre-API path; the central raw-bytes path stays a
            // closed reader dies quietly (REQ-PIPE-01).)
            let bytes = ctx
                .api()
                .artifact_bytes(&artifact_id)
                .map_err(render_api_error)?;
            crate::out::write_bytes_all(&bytes)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// questions
// ---------------------------------------------------------------------------

fn question(ctx: &Ctx, cmd: QuestionCmd, json: bool) -> Result<()> {
    match cmd {
        QuestionCmd::Ask {
            id,
            text,
            context,
            options,
            blocking,
            execution,
        } => {
            let asked = ctx
                .api()
                .question_ask(AskReq {
                    id,
                    text,
                    context,
                    options,
                    blocking,
                    execution,
                })
                .map_err(render_api_error)?;
            let q = asked.question;
            if asked.parked {
                outln!(
                    "question {} raised; task parked in WAITING_FOR_INPUT",
                    short(&q.id)
                );
                outln!("answer with: devai question answer {}", short(&q.id));
            } else {
                outln!("question {} recorded", short(&q.id));
            }
        }
        QuestionCmd::Answer { question_id, text } => {
            let o = ctx
                .api()
                .question_answer(&question_id, &text)
                .map_err(render_api_error)?;
            outln!(
                "answer recorded; state: {} → {}",
                o.from_state.as_str(),
                o.to_state.as_str()
            );
        }
        QuestionCmd::List { id } => {
            // (API question.list read.)
            let qs = ctx.api().question_list(&id).map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&qs)?);
            } else if qs.is_empty() {
                outln!("(no questions)");
            } else {
                for q in qs {
                    outln!(
                        "{} {:<8} {}{}",
                        short(&q.id),
                        q.status.as_str(),
                        q.text,
                        if q.blocking && q.status == QuestionStatus::Open {
                            " [BLOCKING]"
                        } else {
                            ""
                        }
                    );
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// roles / agents / contracts
// ---------------------------------------------------------------------------

fn role(ctx: &Ctx, cmd: RoleCmd, json: bool) -> Result<()> {
    match cmd {
        RoleCmd::Add { file } => {
            let body = std::fs::read_to_string(&file)
                .with_context(|| format!("read {}", file.display()))?;
            let r: RoleDefinition =
                serde_json::from_str(&body).context("invalid RoleDefinition JSON")?;
            // The version override (0 = latest+1 for the slug) and the
            // id/timestamp defaulting run inside the API `role.add`.
            let r = ctx.api().role_add(r).map_err(render_api_error)?;
            outln!("role {}@{} registered", r.slug, r.version);
        }
        RoleCmd::List => {
            // (API role.list read.)
            let rs = ctx.api().role_list().map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&rs)?);
            } else if rs.is_empty() {
                outln!("(no roles — run `devai init`)");
            } else {
                for r in rs {
                    outln!(
                        "{:<24} v{:<3} {}  in={} out={}",
                        r.slug,
                        r.version,
                        r.name,
                        r.input_contract
                            .map(|c| c.to_string())
                            .unwrap_or("-".into()),
                        r.output_contract
                            .map(|c| c.to_string())
                            .unwrap_or("-".into())
                    );
                }
            }
        }
        RoleCmd::Get { slug } => match ctx.api().role_get(&slug).map_err(render_api_error)? {
            Some(r) => outln!("{}", serde_json::to_string_pretty(&r)?),
            None => bail!("role `{slug}` not found"),
        },
    }
    Ok(())
}

fn agent(ctx: &Ctx, cmd: AgentCmd, json: bool) -> Result<()> {
    match cmd {
        AgentCmd::Add {
            name,
            provider,
            model,
            runtime,
        } => {
            let a = ctx
                .api()
                .agent_add(AgentAddReq {
                    name,
                    provider,
                    model,
                    runtime,
                })
                .map_err(render_api_error)?;
            outln!(
                "agent {} registered (credentials stay outside the store)",
                a.name
            );
        }
        AgentCmd::List => {
            // REQ-AF-07: the status line is the platform-derived row — the
            // same words `agent.status` publishes to the window.
            let as_ = ctx.api().agent_status_list().map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&as_)?);
            } else {
                for a in as_ {
                    outln!("{}", a.line);
                    outln!(
                        "  driver={}  provider={}  model={}  failures={}  series={}",
                        a.driver,
                        if a.llm_provider.trim().is_empty() {
                            "-"
                        } else {
                            &a.llm_provider
                        },
                        if a.model.trim().is_empty() {
                            "-"
                        } else {
                            &a.model
                        },
                        a.failures,
                        a.series,
                    );
                }
            }
        }
    }
    Ok(())
}

/// The console error of the model section: the OPERATION and the TYPED code
/// lead, so the console shows the same machine token the API answer carries
/// (REQ-MS-07 AC6: «с теми же вердиктами и кодами») and the failing step is
/// never lost on the way out (R7).
fn model_error(op: &'static str, e: devai_api::ApiError) -> anyhow::Error {
    anyhow::anyhow!("model.{op}: {}: {e}", e.code())
}

/// The model-bundle section (REQ-MS-07): the console mirror of the window.
/// Every line is a stored fact or a platform-computed field of the ONE
/// snapshot; nothing is re-derived here. Each part is its own renderer
/// (R1 quality return: one responsibility per step).
fn model(ctx: &Ctx, cmd: ModelCmd, json: bool) -> Result<()> {
    match cmd {
        ModelCmd::List => model_list(ctx, json),
        ModelCmd::Probe { id } => model_probe(ctx, &id, json),
        ModelCmd::Switch { id, reason } => model_switch(ctx, &id, &reason, json),
    }
}

fn model_list(ctx: &Ctx, json: bool) -> Result<()> {
    let s = ctx
        .api()
        .model_snapshot()
        .map_err(|e| model_error("list", e))?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&s)?);
        return Ok(());
    }
    print_active(&s.active);
    print_status(&s.status);
    print_banner(s.failures.as_ref());
    print_declared(&s.declared);
    print_running(&s.running);
    print_history(&s.history);
    Ok(())
}

/// The record in force; a record outside the declared list says so instead of
/// borrowing a label.
fn print_active(active: &Option<devai_api::ActiveBundleView>) {
    match active {
        None => outln!("связка не выбрана — `devai model switch <id>`"),
        Some(a) => {
            let label = a
                .label
                .clone()
                .unwrap_or_else(|| "(не объявлена в конфиге)".into());
            let id = a.id.clone().unwrap_or_else(|| "—".into());
            outln!("действующая связка: {label} [{id}]");
            outln!("  агент: {}", a.agent);
            outln!("  драйвер: {}", a.driver);
            outln!("  LLM-провайдер: {}", a.llm_provider_text);
            outln!("  модель: {}", a.model_text);
            outln!("  уровень размышления: {}", a.reasoning_text);
        }
    }
}

/// The ONE status field, with latency, reason, evidence and freshness — all
/// words the platform computed.
fn print_status(st: &devai_api::BundleStatusView) {
    let latency = st
        .latency_ms
        .map(|l| format!(" {l} мс"))
        .unwrap_or_default();
    outln!("статус: {}{latency}", st.state_text);
    if let Some(reason) = &st.reason_text {
        outln!("  причина: {reason}");
    }
    if let Some(at) = st.evidence_at {
        outln!(
            "  доказательство: {} · {}",
            st.evidence.as_deref().unwrap_or("—"),
            at.format("%Y-%m-%d %H:%M:%S")
        );
    }
    if st.probe_older {
        outln!("  проба старее проваленной строки исполнения");
    }
    outln!("  свежесть: {}", st.freshness_text);
}

/// The refusal banner and its offer; it never applies anything.
fn print_banner(banner: Option<&devai_api::FailuresBanner>) {
    let Some(b) = banner else { return };
    outln!("▲ {}", b.text);
    match &b.suggestion {
        Some(id) => outln!("  предложение: `devai model switch {id}`"),
        None => outln!("  живой связки со свежей пробой нет — предложения нет"),
    }
}

/// The declared list — all rows, no paging and no «+N ещё».
fn print_declared(declared: &[devai_api::ModelBundleView]) {
    outln!("объявленные связки:");
    for b in declared {
        outln!(
            "  {}{}  {} · {} · {} · уровень {} · агент {}",
            if b.active { "* " } else { "  " },
            b.id,
            b.driver,
            b.llm_provider_text,
            b.model_text,
            b.reasoning_text,
            b.agent
        );
    }
}

/// The runs in flight: they never decide status, they name the blast radius.
fn print_running(running: &[devai_api::RunningBundleRow]) {
    if running.is_empty() {
        return;
    }
    outln!("идущие прогоны:");
    for r in running {
        outln!(
            "  {}  агент {}  с {}",
            short_str(&r.execution_id),
            r.agent.as_deref().unwrap_or("—"),
            r.started_at.format("%Y-%m-%d %H:%M:%S")
        );
    }
}

/// The append-only history: each row is a stored fact, the words are the
/// platform's.
fn print_history(history: &[devai_api::ModelEventView]) {
    outln!("история:");
    for e in history {
        let verdict = e
            .verdict
            .as_deref()
            .map(|v| format!(" вердикт={v}"))
            .unwrap_or_default();
        let outcome = e
            .outcome
            .as_deref()
            .map(|o| format!(" {o}"))
            .unwrap_or_default();
        let cause = e
            .reason
            .as_deref()
            .map(|r| format!(" причина={}", model_failure_word(r)))
            .unwrap_or_default();
        outln!(
            "  {}  {:<14} {:<10} {}{}{}{}",
            e.at.format("%Y-%m-%d %H:%M:%S"),
            e.kind,
            e.actor,
            e.bundle_id.as_deref().unwrap_or("—"),
            verdict,
            outcome,
            cause
        );
        if e.agent_changed {
            outln!("     смена имени агента: идущие прогоны остаются на прежнем");
        }
    }
}

fn model_probe(ctx: &Ctx, id: &str, json: bool) -> Result<()> {
    let p = ctx
        .api()
        .model_probe(id)
        .map_err(|e| model_error("probe", e))?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&p)?);
        return Ok(());
    }
    let latency = if p.verdict == devai_core::types::ProbeVerdict::Ok.as_str() {
        format!("  {} мс", p.latency_ms)
    } else {
        String::new()
    };
    outln!(
        "{}  {}{}  exit={:?}",
        p.bundle_id,
        p.verdict,
        latency,
        p.exit_code
    );
    if !p.output_excerpt.is_empty() {
        outln!("  {}", p.output_excerpt.replace('\n', " "));
    }
    Ok(())
}

fn model_switch(ctx: &Ctx, id: &str, reason: &str, json: bool) -> Result<()> {
    let r = ctx
        .api()
        .model_switch(id, reason)
        .map_err(|e| model_error("switch", e))?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&r)?);
    } else if r.outcome == devai_core::types::switch_outcome::APPLIED {
        outln!(
            "переключено на {} (проба ok, {} мс, причина {})",
            r.bundle_id,
            r.latency_ms,
            reason
        );
    } else {
        outln!(
            "не переключено: проба {} — {} мс; запись и отметка не менялись",
            r.verdict,
            r.latency_ms
        );
    }
    Ok(())
}

/// A reason is named only when the evidence proves it; the words come from
/// the ONE dictionary in core (R3) — never a local copy.
fn model_failure_word(code: &str) -> &str {
    devai_core::types::failure_word(code)
}

fn contract(ctx: &Ctx, cmd: ContractCmd, json: bool) -> Result<()> {
    match cmd {
        ContractCmd::Add {
            name,
            version,
            file,
        } => {
            let schema = std::fs::read_to_string(&file)
                .with_context(|| format!("read {}", file.display()))?;
            serde_json::from_str::<serde_json::Value>(&schema)
                .context("contract file must be valid JSON")?;
            let r = ctx
                .api()
                .contract_add(ContractAddReq {
                    name,
                    version,
                    schema,
                })
                .map_err(render_api_error)?;
            outln!("contract {}@{} registered", r.name, r.version);
        }
        ContractCmd::Get { name, version } => match ctx
            .api()
            .contract_get(&name, version)
            .map_err(render_api_error)?
        {
            Some(s) => {
                if json {
                    outln!("{s}");
                } else {
                    // QA R1b: no unwrap — a corrupt stored schema propagates
                    // through the render path as an operator-visible error
                    // instead of panicking the binary.
                    let v: serde_json::Value = serde_json::from_str(&s)
                        .with_context(|| format!("stored contract {name}@{version} schema is not valid JSON — re-register it with `devai contract add`"))?;
                    outln!("{}", serde_json::to_string_pretty(&v)?);
                }
            }
            None => bail!("contract {name}@{version} not found"),
        },
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// role executions
// ---------------------------------------------------------------------------

/// How many lines of a stored stream `exec get` shows. A diagnostic slice,
/// deliberately far below the evidence bound (`TAIL_LINES` = 4096): the
/// operator scans it in the terminal, the full tail stays in evidence.
const EXEC_TAIL_LINES: usize = 20;
/// The stderr slice is narrower than stdout's: errors are the sharp end, and
/// the combined ordering matters more than volume.
const EXEC_STDERR_TAIL_LINES: usize = 10;

/// How often `--wait` re-observes the owner process of the launched run.
/// The wait is on the PROCESS (REQ-AR-03), and the store is the record of
/// which process it is — so this is a poll of platform data, not a pipe.
const WAIT_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(200);

/// The ceiling of `--wait`. The observed death window is 12–59 minutes, so a
/// working role never reaches this; the bound exists so a liveness verdict
/// that never becomes provable (`unknown` forever, e.g. a foreign pid) cannot
/// keep a terminal in a loop with no exit (log/dead-ends). Hitting it is not
/// a failure of the run: the runner is detached and keeps working.
const WAIT_MAX: std::time::Duration = std::time::Duration::from_secs(12 * 60 * 60);

fn exec(ctx: &Ctx, cmd: ExecCmd, json: bool) -> Result<()> {
    match cmd {
        ExecCmd::Start {
            id,
            role,
            agent,
            inputs,
        } => {
            // The API `exec.start` operation validates the role/stage
            // matrix, runs the labeled single-writer refusal (REQ-SW-02
            // AC2 — the enforcement point stays the store index), computes
            // the workspace revision and the owner columns platform-side
            // (REQ-001/REQ-006, REQ-SW-03) and opens the row as its own
            // root attempt (REQ-FG-06) — exactly the path the CLI drove
            // directly before cycle 2.
            let s = ctx
                .api()
                .exec_start(ExecStartReq {
                    id,
                    role,
                    agent,
                    inputs,
                    // A manual start is its own run.
                    run_id: None,
                })
                .map_err(render_api_error)?;
            outln!(
                "execution {} for role {}@{} started in state {}",
                short(&s.execution.id),
                s.execution.role_slug,
                s.execution.role_version,
                s.task.state.as_str()
            );
            outln!(
                "publish its output artifact with: devai artifact publish {} --execution {}",
                short(&s.task.id),
                short(&s.execution.id)
            );
        }
        ExecCmd::Finish { exec_id, summary } => {
            let e = ctx
                .api()
                .exec_finish(&exec_id, summary)
                .map_err(render_api_error)?;
            outln!("execution {} completed", short(&e.id));
        }
        ExecCmd::Continue { exec_id } => {
            let out = ctx
                .api()
                .exec_continue(&exec_id)
                .map_err(render_api_error)?;
            outln!("{}", out.line);
        }
        ExecCmd::Transcript { id, execution } => {
            let t = ctx
                .api()
                .exec_transcript(&id, &execution)
                .map_err(render_api_error)?;
            outln!(
                "execution {} · {} · {} · {}{}",
                short_str(&t.execution),
                t.role,
                t.status,
                if t.running {
                    "идёт"
                } else {
                    "завершён"
                },
                t.note
                    .as_deref()
                    .map(|n| format!(" · {n}"))
                    .unwrap_or_default()
            );
            let both = if t.stderr.is_empty() {
                t.stdout.clone()
            } else {
                format!("{}\n— stderr —\n{}", t.stdout, t.stderr)
            };
            // Поток печатается как есть, байт в байт: это текст роли, а не
            // наша выжимка. JSON-режим печатает всю структуру отдельно.
            print!("{both}");
        }
        ExecCmd::Fail { exec_id, error } => {
            let e = ctx
                .api()
                .exec_fail(&exec_id, &error)
                .map_err(render_api_error)?;
            outln!(
                "execution {} failed (task workflow state unchanged; the stage may be retried)",
                short(&e.id)
            );
        }
        ExecCmd::Cancel { exec_id, reason } => {
            let e = ctx
                .api()
                .exec_cancel(&exec_id, reason.as_deref())
                .map_err(render_api_error)?;
            outln!(
                "execution {} cancelled (cooperative stop acknowledged)",
                short(&e.id)
            );
        }
        ExecCmd::List { task, run } => {
            // (API exec.list read; `--run` keeps the executions of ONE run —
            // including the later stages a chain produced, REQ-AR-04 AC2.)
            let mut es = ctx
                .api()
                .exec_list(task.as_deref())
                .map_err(render_api_error)?;
            if let Some(run) = &run {
                es.retain(|e| {
                    e.execution
                        .run_id
                        .map(|r| r.to_string().starts_with(&run.to_lowercase()))
                        .unwrap_or(false)
                });
            }
            if json {
                outln!("{}", serde_json::to_string_pretty(&es)?);
            } else if es.is_empty() {
                outln!("(no executions)");
            } else {
                for e in es {
                    let row = &e.execution;
                    // The form loop is readable from ROW DATA (REQ-FG-07):
                    // attempt number and failure class are stored columns,
                    // not something the display reconstructs by parsing text.
                    let mut flags = String::new();
                    if row.attempt > 1 {
                        flags.push_str(&format!(" attempt#{}", row.attempt));
                    }
                    if let Some(fc) = &row.failure_class {
                        flags.push_str(&format!(" [{fc}]"));
                    }
                    // REQ-LV-06 AC1/AC4: an UNFINISHED row carries the
                    // platform's liveness sentence; a finished row carries
                    // none (the platform did not check it at all).
                    let live = e
                        .liveness_line
                        .as_deref()
                        .map(|line| format!("  {line}"))
                        .unwrap_or_default();
                    outln!(
                        "{}  {:<22} {:<12} {:<10}{}{} {}",
                        short(&row.id),
                        row.role_slug,
                        row.run_id.map(|r| short(&r)).unwrap_or_else(|| "-".into()),
                        row.status.as_str(),
                        live,
                        flags,
                        row.summary
                            .as_deref()
                            .or(row.error.as_deref())
                            .map(|s| ellipsis(s, 60))
                            .unwrap_or_default()
                    );
                }
            }
        }
        ExecCmd::Reap { task } => {
            // REQ-AR-05: prove dead owners gone and close their rows. The
            // verdicts are typed rows (class + evidence), never a kill.
            let closed = ctx
                .api()
                .exec_reap(task.as_deref())
                .map_err(render_api_error)?;
            if json {
                let rows: Vec<serde_json::Value> = closed
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "execution_id": r.execution.id.to_string(),
                            "task_id": r.execution.task_id.to_string(),
                            "role": r.execution.role_slug,
                            "failure_class": r.class,
                            "evidence": r.evidence,
                        })
                    })
                    .collect();
                outln!("{}", serde_json::to_string_pretty(&rows)?);
            } else if closed.is_empty() {
                outln!("nothing to reap: no RUNNING execution is provably dead");
            } else {
                for r in &closed {
                    outln!(
                        "closed {} ({}) as FAILED [{}] — {}",
                        short(&r.execution.id),
                        r.execution.role_slug,
                        r.class,
                        ellipsis(&r.evidence, 120)
                    );
                }
                outln!(
                    "{} execution(s) closed; unprovable rows were left untouched and keep their slot",
                    closed.len()
                );
            }
        }
        ExecCmd::Get { exec_id } => {
            // (API exec.get read: one execution row by id/prefix — a second
            // consumer sees the same row the launching CLI saw, REQ-API-07 AC1.)
            let e = ctx.api().exec_get(&exec_id).map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&e)?);
            } else {
                outln!("id:        {}", e.id);
                outln!("task:      {}", e.task_id);
                outln!("role:      {}@{}", e.role_slug, e.role_version);
                outln!(
                    "run:       {}",
                    e.run_id
                        .map(|r| r.to_string())
                        .unwrap_or_else(|| "-".into())
                );
                outln!("agent:     {}", e.agent_name.as_deref().unwrap_or("-"));
                outln!("status:    {}", e.status.as_str());
                outln!("attempt:   {}", e.attempt);
                outln!("started:   {}", e.started_at.format("%Y-%m-%d %H:%M:%S"));
                if let Some(f) = e.finished_at {
                    outln!("finished:  {}", f.format("%Y-%m-%d %H:%M:%S"));
                }
                if let Some(s) = &e.summary {
                    outln!("summary:   {}", s);
                }
                if let Some(err) = &e.error {
                    outln!("error:     {}", err);
                }
                if let Some(fc) = &e.failure_class {
                    outln!("failure:   [{fc}]");
                }
                // REQ-AR-07: the stored tail and the last-activity time are
                // readable without the launching terminal and survive any
                // wrapper restart — they are evidence files, not process
                // memory. The block has ONE home (`render_evidence`), and
                // every path it reads comes from `launch::*` — the same
                // functions the writers use.
                render_evidence(&e, &ctx.api().home());
            }
        }
        ExecCmd::Liveness { exec_id } => {
            // (API exec.liveness read.) Read-only triage of the recorded
            // owner: alive | dead | unknown — an orphan RUNNING row is
            // distinguishable by stored data, not operator pgrep
            // (REQ-API-07 AC3). Never signals the process (REQ-SW-06).
            let v = ctx
                .api()
                .exec_liveness(&exec_id)
                .map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&v)?);
            } else {
                outln!(
                    "execution {}  status {}  owner pid={:?} host={:?}  liveness: {}",
                    v.id,
                    v.status,
                    v.owner_pid,
                    v.owner_host,
                    v.liveness
                );
                // REQ-LV-02 AC3: the same sentence the card and `task active`
                // print for the same verdict.
                outln!("{}", v.line);
            }
        }
    }
    Ok(())
}

/// The evidence block of `exec get` in HUMAN form (REQ-AR-07): every stored
/// file that exists, announced with its own header and its last lines, in a
/// fixed order — the settled `role_output.txt`, the runner's exit record, the
/// live stdout, the live stderr — then the last-activity line. Two dirs are
/// involved and each address comes from ONE source: the execution's own dir
/// (`launch::run_evidence_dir` with the execution id) and the RUN's dir
/// (`launch::run_evidence_dir`/`launch::runner_tail_path` with the run id) —
/// exactly where `supervise` and the adapters wrote them.
fn render_evidence(e: &RoleExecution, home: &Path) {
    let task_id = e.task_id.to_string();
    let ev = devai_runtime::launch::run_evidence_dir(home, &task_id, &e.id.to_string());
    print_tail(
        &ev.join("role_output.txt"),
        "role_output.txt",
        EXEC_TAIL_LINES,
    );
    let mut candidates = vec![
        ev.join("role_output.txt"),
        ev.join(devai_runtime::LIVE_STDOUT_FILE),
        ev.join(devai_runtime::LIVE_STDERR_FILE),
    ];
    // The runner's own record (exit code + transcript tail) is written by
    // `supervise` under the RUN's dir; the same address is read here, so
    // the record the platform wrote is the record the operator sees.
    if let Some(run_id) = e.run_id {
        let run = run_id.to_string();
        print_tail(
            &devai_runtime::launch::runner_tail_path(home, &task_id, &run),
            devai_runtime::launch::RUNNER_TAIL_FILE,
            EXEC_TAIL_LINES,
        );
        candidates.push(
            devai_runtime::launch::run_evidence_dir(home, &task_id, &run)
                .join(devai_runtime::launch::SUPERVISOR_LOG),
        );
    }
    print_tail(
        &ev.join(devai_runtime::LIVE_STDOUT_FILE),
        "role_stdout.txt (live)",
        EXEC_TAIL_LINES,
    );
    print_tail(
        &ev.join(devai_runtime::LIVE_STDERR_FILE),
        "role_stderr.txt (live)",
        EXEC_STDERR_TAIL_LINES,
    );
    report_activity(&candidates, e);
}

/// ONE tail rule (QA R3): a missing evidence file is silence (normal before
/// the role writes), an UNREADABLE one is said out loud — the two are
/// different facts. An empty file prints nothing either.
fn print_tail(path: &Path, label: &str, lines: usize) {
    match devai_runtime::tail::read_tail(path, lines) {
        Ok(text) if text.trim().is_empty() => {}
        Ok(text) => {
            outln!("── output tail ({label}) ──");
            for line in text.lines() {
                outln!("{line}");
            }
        }
        Err(devai_runtime::tail::TailError::NotFound(_)) => {}
        Err(e) => outln!("── output tail ({label}) unavailable: {e} ──"),
    }
}

/// The last-activity line: the newest evidence mtime, or — the ratified
/// answer «по последней строке, до неё — старт» — the start, because no output
/// file yet is not «no activity».
fn report_activity(paths: &[PathBuf], e: &RoleExecution) {
    match last_activity(paths) {
        Some(t) => {
            let ago = SystemTime::now()
                .duration_since(t)
                .unwrap_or_default()
                .as_secs();
            outln!("activity:  {ago}s ago");
        }
        None => outln!(
            "activity:  no output yet; started {}",
            e.started_at.format("%Y-%m-%d %H:%M:%S")
        ),
    }
}

/// The newest mtime over the evidence files — the «когда роль последний раз
/// подавала голос» fact. A MISSING file is simply not a candidate; a file
/// whose metadata/mtime cannot be read is NAMED, never folded into «no
/// output» (same discipline as the tail rule above).
fn last_activity(paths: &[PathBuf]) -> Option<SystemTime> {
    let mut newest: Option<SystemTime> = None;
    for p in paths {
        let at = match std::fs::metadata(p) {
            Ok(m) => match m.modified() {
                Ok(t) => t,
                Err(e) => {
                    outln!("── activity unavailable for {}: {e} ──", p.display());
                    continue;
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                outln!("── activity unavailable for {}: {e} ──", p.display());
                continue;
            }
        };
        newest = Some(newest.map_or(at, |cur| cur.max(at)));
    }
    newest
}

/// `devai task active [--json]` — «что сейчас активно» in one view: a
/// read-only snapshot of every RUNNING execution in this store (REQ-ACT-01).
/// OQ-1 as ratified: a separate `task` subcommand, not a flag on `exec list`
/// — the listing of execution rows and the view of running work stay apart.
/// Like the progress view, the renderer owns no state-machine knowledge: the
/// stage is the task's live `TaskState::as_str()`, resolved through
/// `store.resolve_task` per row (REQ-ACT-02/05), and the worktree link is
/// printed only where the platform recorded the `worktree.prepared` fact for
/// that task — otherwise a dash, never an invented directory. Rows come in
/// elapsed-descending order, oldest work first, ties by id — deterministic
/// (OQ-3 as ratified). The `stale?` mark is the guard task's shipped
/// detect (REQ-SW-04, ratified OQ-5: ADDITIVE, never a replacement): a row
/// is stale where the task is already in a terminal state while its
/// execution is still RUNNING — the store-proven contradiction the view
/// always marked — OR where the row's recorded owner process is provably
/// DEAD on this host (pid gone, or pid recycled under the OQ-3 start-time
/// check). An owner that cannot be checked (other host, no /proc, a row
/// predating rung 007) is NOT dead: it renders `owner?` as a separate
/// triage marker and `owner_liveness: "unknown"` in json, as-is. Detection
/// is READ-ONLY (REQ-SW-06): this view writes nothing and kills no one, and
/// it never closes a row — closing the row of an owner proven gone is the
/// separate `exec reap` act, while a row it cannot prove gone stays open for
/// a human (`exec fail|cancel`). Every row also
/// carries the platform's ONE sentence for its verdict (`liveness_line`,
/// REQ-LV-05/06): the same words the card and `exec list` print, so the two
/// surfaces never describe one execution differently. The command
/// writes nothing and waits for nothing: print the snapshot, exit 0 — an
/// empty list is the normal idle state, not an error (REQ-ACT-04). It
/// deliberately stops short of the per-task pipeline: `task progress <id>`
/// stays the single owner of that detail, so the row carries the short task
/// id and no title (REQ-ACT-06; OQ-6 as ratified).
fn active_overview(ctx: &Ctx, json: bool) -> Result<()> {
    // (API task.active read — ActiveSnapshot is the machine-complete form:
    // REQ-ACT-01 AC1 this store, all tasks; OQ-3 ordering and the one
    // liveness observation per row live in the API layer. Read-only:
    // REQ-SW-06 — detection never writes and never signals a process.)
    let snap = ctx.api().task_active().map_err(render_api_error)?;

    if json {
        // REQ-ACT-03 / OQ-4 (ratified): exactly one JSON object on stdout —
        // snapshot_at and a flat list of RUNNING rows, nothing before or
        // after: early return, the progress-view precedent.
        outln!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(());
    }
    if snap.rows.is_empty() {
        outln!("(no running executions)");
        return Ok(());
    }
    for e in &snap.rows {
        // OQ-6 (ratified): the row carries short task id, role@version,
        // elapsed and stage — never the title (it is one `task progress <id>`
        // away); the worktree link only on the platform fact. The trailing
        // `stale?` is the REQ-SW-04 additive mark: terminal task (the mark
        // this view always had) OR provably-dead owner (orphan). A row whose
        // owner cannot be checked gets the separate `owner?` triage mark —
        // never `stale?`, never assumed dead (OQ-3).
        let link = match (&e.branch, &e.worktree) {
            (Some(b), Some(w)) => format!("{b}  {w}"),
            _ => "—".to_string(),
        };
        let stale = if e.stale {
            "  stale?"
        } else if e.owner_liveness == "unknown" {
            "  owner?"
        } else {
            ""
        };
        // REQ-LV-05/06: the row answers «идёт ли работа» in the platform's own
        // words — the SAME string the card prints for this execution, so the
        // two surfaces can never disagree about one row.
        outln!(
            "  {:<12} {:<24} {:<16} {:<13} {}{}  {}",
            short_str(&e.task_id),
            format!("{}@{}", e.role_slug, e.role_version),
            e.state,
            format!("elapsed {}", human_elapsed(e.elapsed_seconds)),
            link,
            stale,
            e.liveness_line,
        );
    }
    Ok(())
}

/// Readable elapsed from a raw seconds count: `42s`, `3m 07s`, `2h 05m`.
fn human_elapsed(total: i64) -> String {
    let s = total.max(0);
    if s >= 3600 {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

// ---------------------------------------------------------------------------
// export / import
// ---------------------------------------------------------------------------

fn export(ctx: &Ctx, id: &str, out: &Path, json: bool) -> Result<()> {
    // (API export.bundle — the same bundle path over the same store:
    // identical data and artifact version identity via the API, REQ-API-02 AC3.)
    let manifest = ctx.api().export_bundle(id, out).map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&manifest)?);
    } else {
        outln!("bundle exported to {}", out.display());
        outln!(
            "task {} — {} events, {} artifacts, {} executions, {} roles, {} contracts",
            short(&manifest.task_id),
            manifest.counts.events,
            manifest.counts.artifacts,
            manifest.counts.executions,
            manifest.counts.roles,
            manifest.counts.contracts
        );
        outln!("manifest carries sha256 for every file; caches and credentials are never included");
    }
    Ok(())
}

fn import(ctx: &Ctx, dir: &Path, json: bool) -> Result<()> {
    // (API import.bundle — the store side-effect moved behind the operation;
    // single-CURRENT and single-writer invariants are enforced inside.)
    let o = ctx.api().import_bundle(dir).map_err(render_api_error)?;
    if json {
        outln!(
            "{}",
            serde_json::json!({"task_id": o.task_id.to_string(), "artifacts": o.imported_artifacts, "events": o.imported_events, "skipped_existing": o.skipped_existing})
        );
    } else if o.skipped_existing {
        outln!(
            "task {} already present — nothing imported",
            short(&o.task_id)
        );
    } else {
        outln!(
            "task {} imported: {} artifacts, {} events restored",
            short(&o.task_id),
            o.imported_artifacts,
            o.imported_events
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn print_task(t: &Task) {
    outln!("id:        {}", t.id);
    // Ratified OQ-TN-4: the DETAIL view shows the human signboard AND the
    // formal title side by side — the operator can always compare the
    // signboard with the creator's verbatim words.
    outln!("name:      {}", t.display_sign());
    outln!("title:     {}", t.title);
    outln!(
        "state:     {}{}",
        t.state.as_str(),
        t.return_state
            .map(|r| format!(" (returns to {})", r.as_str()))
            .unwrap_or_default()
    );
    outln!("requirements: v{}", t.requirements_seq);
    outln!(
        "project:   {}",
        t.project_id
            .map(|i| short(&i))
            .unwrap_or_else(|| "-".into())
    );
    outln!("lock:      {}", t.lock_version);
    outln!(
        "created:   {}  updated: {}",
        t.created_at.format("%Y-%m-%d %H:%M:%S"),
        t.updated_at.format("%Y-%m-%d %H:%M:%S")
    );
    if !t.business_description.is_empty() {
        outln!("business:  {}", ellipsis(&t.business_description, 200));
    }
}

/// `devai task progress <ID>` — pipeline position at a glance. The view data
/// comes from the API task.progress operation (the machine-complete
/// ProgressView); the renderer owns no state-machine knowledge of its own:
/// the spine order, position/re-entry and the running-execution snapshot are
/// computed in the API layer from `workflow::pipeline_*` / `allowed_ops` /
/// `store.list_executions`, change the engine's op set and the view follows.
fn progress(ctx: &Ctx, id: &str, json: bool) -> Result<()> {
    let v = ctx.api().task_progress(id).map_err(render_api_error)?;

    if json {
        outln!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }

    let t = &v.task;
    let ops = &v.allowed_operations;
    let order = &v.pipeline.order;
    let pos_idx = v.pipeline.position_index;
    let running: Vec<_> = v.running_executions.iter().collect();

    outln!("id:    {}", t.id);
    outln!("name:  {}", t.display_sign());
    outln!("title: {}", t.title);
    outln!(
        "state: {}{}",
        t.state.as_str(),
        t.return_state
            .map(|r| format!(" (returns to {})", r.as_str()))
            .unwrap_or_default()
    );
    let mut nodes = Vec::with_capacity(order.len());
    for (i, name) in order.iter().enumerate() {
        if Some(i) == pos_idx && !t.state.is_terminal() {
            nodes.push(format!("[{name}]"));
        } else if pos_idx.is_some_and(|p| p > i) {
            nodes.push(format!("✓ {name}"));
        } else {
            nodes.push(name.clone());
        }
    }
    outln!("pipeline: {}", nodes.join(" → "));
    if t.state.is_terminal() {
        outln!(
            "cycle ended in {} — terminal state, no open pipeline step",
            t.state.as_str()
        );
    } else if v.pipeline.off_spine {
        // REWORK loop / hold state: the bracket marks where it re-enters.
        match v.pipeline.position.as_deref() {
            Some(p) => outln!(
                "note:  {} is off the spine — it returns to [{}]",
                t.state.as_str(),
                p
            ),
            None => outln!(
                "note:  {} holds no remembered stage (state corruption — check `devai task events`)",
                t.state.as_str()
            ),
        }
    }
    outln!("---");
    // REQ-AL-07: the counter is visible below the limit too — role, attempts,
    // limit, in the same words the stop question uses.
    if let Some(a) = &v.attempt_limit {
        outln!("attempts: role {} — {}", a.role, a.line);
    }
    // REQ-AF-05 AC3: a failure BELOW the threshold is a progress line. The
    // row is stored data (`task.progress.agent_failure`), the words come from
    // the ONE class dictionary.
    if let Some(f) = &v.agent_failure {
        outln!(
            "agent:  отказ агента: {} ({}), {} из {}",
            f.class_word,
            f.class,
            f.series_count,
            f.threshold
        );
        outln!(
            "agent:  {} — {}; последний {}; всего отказов {}",
            f.agent,
            f.action,
            f.last_at,
            f.total_failures
        );
        if !f.tail.trim().is_empty() {
            outln!("agent:  хвост: {}", f.tail.replace('\n', " / "));
        }
        if let Some(log) = &f.driver_log_tail {
            outln!("agent:  журнал драйвера: {}", log.replace('\n', " / "));
        } else if let Some(note) = &f.driver_log_note {
            outln!("agent:  журнал драйвера: {note}");
        }
    }
    outln!("running executions:");
    if running.is_empty() {
        outln!("  (no running executions)");
    } else {
        for e in &running {
            // REQ-LV-05: the same liveness sentence the card shows, straight
            // from the progress read (no second call).
            outln!(
                "  {:<24} {:<12} elapsed {}  {}",
                format!("{}@{}", e.role_slug, e.role_version),
                short_str(&e.id),
                human_elapsed(e.elapsed_seconds),
                e.liveness_line
            );
        }
    }
    outln!(
        "allowed operations: {}",
        if ops.is_empty() {
            "(none — task is terminal)".to_string()
        } else {
            ops.join(" | ")
        }
    );
    Ok(())
}

/// REQ-QH-05: the one freshness line a CLI channel prints before the report
/// — the stored marker when the report is outdated, nothing when it is not.
/// `None`/fresh report => no line, never an empty marker pretending to be one.
fn freshness_marker(f: Option<&devai_api::ReportFreshness>) -> Option<&str> {
    f.filter(|f| f.stale).map(|f| f.marker.as_str())
}

fn ellipsis(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    if c.len() <= n {
        s.to_string()
    } else {
        format!("{}…", c[..n].iter().collect::<String>())
    }
}

fn compact(v: &serde_json::Value) -> String {
    let s = match v {
        serde_json::Value::Object(_) => serde_json::to_string(v).unwrap_or_default(),
        other => other.to_string(),
    };
    ellipsis(&s, 120)
}

pub(crate) fn short(id: &Uuid) -> String {
    // The canonical width + rationale live in devai_core::types::ID_PREFIX_CHARS
    // (single source, shared with devai-api — R1 QA no-magic).
    devai_core::types::short_id(id)
}

/// Display-short of an id that already arrives as a string (API views).
pub(crate) fn short_str(id: &str) -> String {
    devai_core::types::short_id_str(id)
}

#[cfg(test)]
mod freshness_line_tests {
    //! REQ-QH-05 (rework R3): the gate/report freshness line is printed for a
    //! stale report and for nothing else. Both failing branches live here so a
    //! regression in the filter is caught without a full engine drive.
    use super::freshness_marker;
    use devai_api::ReportFreshness;

    fn freshness(stale: bool, marker: &str) -> ReportFreshness {
        ReportFreshness {
            stale,
            marker: marker.to_string(),
            report_seq: 1,
            report_status: "STALE".to_string(),
            task_state: "REWORK".to_string(),
            execution: None,
            execution_status: None,
        }
    }

    #[test]
    fn only_a_stale_report_prints_a_marker_line() {
        assert_eq!(freshness_marker(None), None, "no report, no line");
        assert_eq!(
            freshness_marker(Some(&freshness(false, ""))),
            None,
            "a CURRENT report prints no staleness line"
        );
        let stale = freshness(
            true,
            "⚠ отчёт v1 УСТАРЕЛ — задача в REWORK: ре-аудит не завершён",
        );
        assert_eq!(
            freshness_marker(Some(&stale)),
            Some("⚠ отчёт v1 УСТАРЕЛ — задача в REWORK: ре-аудит не завершён"),
            "the stored marker is printed verbatim"
        );
    }
}

/// `devai budget [--run N] [--task N] [--day N] [--reason "…"]`.
///
/// Without flags: what the home declares right now (the same numbers the
/// «Расход» screen shows). With flags: the HUMAN act of declaring them —
/// refused without a reason, recorded with the previous numbers in history.
fn budget(
    ctx: &Ctx,
    run: Option<u64>,
    task: Option<u64>,
    day: Option<u64>,
    reason: Option<&str>,
    json: bool,
) -> Result<()> {
    let writing = run.is_some() || task.is_some() || day.is_some();
    let limits = if writing {
        let reason = reason.unwrap_or("").trim();
        if reason.is_empty() {
            bail!(
                "изменение бюджета — акт человека: нужна причина (--reason), она останется в истории"
            );
        }
        ctx.api().usage_budget_set(&devai_api::BudgetSetReq {
            run,
            task,
            day,
            reason: reason.to_string(),
        })?
    } else {
        // Чтение: те же лимиты, что видит экран расхода — из объявленной
        // политики дома (без прогонов и без побочных эффектов).
        ctx.api().usage_limits()?
    };
    if json {
        outln!(
            "{}",
            serde_json::to_string_pretty(&limits).unwrap_or_default()
        );
        return Ok(());
    }
    let word = |v: Option<u64>| match v {
        Some(n) => format!("{n}"),
        None => "без лимита".to_string(),
    };
    outln!(
        "бюджеты дома: прогон {} · задача {} · сутки {}",
        word(limits.run),
        word(limits.task),
        word(limits.day)
    );
    if writing {
        outln!("записано в декларацию дома; следующий прогон уже считает по этим числам");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Очередь вливания (task 01a1a40a). The console renders the server's prepared
// set verbatim: statuses, classes, explanations, checks and the button all come
// from the operation; nothing is recomputed here.
// ---------------------------------------------------------------------------

fn merge_workspace(workspace: Option<&Path>) -> Result<String> {
    let repo = match workspace {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().context("нет текущего каталога; назовите --workspace")?,
    };
    Ok(repo.display().to_string())
}

/// The first eight CHARACTERS of a point — a byte slice would panic on a
/// non-ASCII value read from a stored diagnosis (rl/crash-free).
fn short_sha(value: &str) -> &str {
    value
        .char_indices()
        .nth(8)
        .map_or(value, |(index, _)| &value[..index])
}

fn merge(ctx: &Ctx, cmd: MergeCmd, json: bool) -> Result<()> {
    match cmd {
        MergeCmd::Queue { workspace } => {
            let view: devai_api::MergeQueueView = ctx
                .api()
                .op(
                    "merge.queue",
                    &devai_api::MergeQueueReq {
                        workspace: merge_workspace(workspace.as_deref())?,
                    },
                )
                .map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&view)?);
            } else {
                outln!(
                    "очередь вливания: {} (основная ветка «{}» @ {})",
                    view.repo,
                    view.base_ref,
                    short_sha(&view.base_head)
                );
                if let Some(cycle) = &view.cycle {
                    outln!("  остановка: {cycle}");
                    return Ok(());
                }
                for (i, row) in view.rows.iter().enumerate() {
                    let start = row.start_point.as_deref().map(short_sha).unwrap_or("—");
                    outln!(
                        "  {}. {} — {}  [{}]  {}  от {}",
                        i + 1,
                        row.name,
                        row.branch,
                        row.status_word,
                        row.task_id,
                        start
                    );
                    if let Some(reason) = &row.reason {
                        outln!("     {reason}");
                    }
                }
                if !view.unavailable.is_empty() {
                    outln!("  вне очереди (работа не вливается):");
                    for row in &view.unavailable {
                        outln!(
                            "   • {} — {} [{}] {}",
                            row.name,
                            row.branch,
                            row.status_word,
                            row.task_id
                        );
                        if let Some(reason) = &row.reason {
                            outln!("     {reason}");
                        }
                    }
                }
                outln!("{}", view.note);
            }
            Ok(())
        }
        MergeCmd::Prepare { workspace } => {
            let view: devai_api::MergePrepareView = ctx
                .api()
                .op(
                    "merge.prepare",
                    &devai_api::MergePrepareReq {
                        workspace: merge_workspace(workspace.as_deref())?,
                    },
                )
                .map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&view)?);
                return Ok(());
            }
            merge_render_view(ctx, &view.run.id.to_string(), json)
        }
        MergeCmd::Show { run } => merge_render_view(ctx, run.as_deref().unwrap_or(""), json),
        MergeCmd::Sign { run, rationale } => {
            let view: devai_api::MergePrepareView = ctx
                .api()
                .op(
                    "merge.sign",
                    &devai_api::MergeSignReq {
                        run: run.clone(),
                        rationale,
                    },
                )
                .map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&view)?);
                return Ok(());
            }
            outln!("подписан набор {}", view.run.id);
            merge_render_view(ctx, &run, json)
        }
        MergeCmd::Apply { run, rationale } => {
            let view: devai_api::MergePreviewView = ctx
                .api()
                .op(
                    "merge.apply",
                    &devai_api::MergeApplyReq {
                        run: run.clone(),
                        rationale,
                    },
                )
                .map_err(render_api_error)?;
            if !json {
                outln!(
                    "влито: основная ветка «{}» теперь @ {}",
                    view.base_ref,
                    view.preview_head.as_deref().map(short_sha).unwrap_or("—")
                );
            }
            merge_render_view(ctx, &run, json)
        }
        MergeCmd::Answer {
            run,
            task,
            question,
            answer,
        } => {
            let view: devai_api::MergePrepareView = ctx
                .api()
                .op(
                    "merge.answer",
                    &devai_api::MergeAnswerReq {
                        run: run.clone(),
                        task,
                        question,
                        answer,
                    },
                )
                .map_err(render_api_error)?;
            if json {
                outln!("{}", serde_json::to_string_pretty(&view)?);
                return Ok(());
            }
            outln!(
                "ответ записан; набор {} ждёт пересборки предпросмотра",
                view.run.id
            );
            merge_render_view(ctx, &run, json)
        }
    }
}

/// The prepared set as a human reads it: points, every case with its
/// explanation (clean ones included), the diffs it brought, a stop's diagnosis
/// and question, the checks and the ONE button.
fn merge_render_view(ctx: &Ctx, run: &str, json: bool) -> Result<()> {
    let req = devai_api::MergePreviewReq {
        run: (!run.is_empty()).then(|| run.to_string()),
    };
    let view: devai_api::MergePreviewView = ctx
        .api()
        .op("merge.preview", &req)
        .map_err(render_api_error)?;
    if json {
        outln!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(());
    }
    let head = short_sha;
    outln!(
        "набор {}: {} ({})",
        head(&view.run.id.to_string()),
        view.run_status_word,
        view.run.id
    );
    outln!(
        "основная ветка «{}» @ {} — не сдвинута подготовкой",
        view.base_ref,
        head(&view.base_head)
    );
    outln!(
        "подготовленное дерево: {} (ветка {}, @ {})",
        view.preview_dir,
        view.run.preview_branch,
        view.preview_head.as_deref().map(head).unwrap_or("—")
    );
    if let Some(error) = &view.preview_head_error {
        outln!("  точка подготовленного дерева не прочитана: {error}");
    }
    if view.run.status == "APPLIED" {
        outln!(
            "итог: влито {}, остановлено {}, ждёт {}",
            view.totals.merged,
            view.totals.stopped,
            view.totals.waiting
        );
    } else {
        outln!(
            "итог: подготовлено {}, остановлено {}, ждёт {}",
            view.totals.prepared,
            view.totals.stopped,
            view.totals.waiting
        );
    }
    for item in &view.items {
        outln!(
            "\n  • {} — {} [{}]{}",
            item.name,
            item.class_word,
            item.status_word,
            item.template
                .as_deref()
                .map(|t| format!(", шаблон «{t}»"))
                .unwrap_or_default()
        );
        outln!("    {}", item.explanation);
        if let Some(against) = &item.probed_against {
            outln!(
                "    класс поставлен против состояния {}",
                short_sha(against)
            );
        }
        for file in &item.files {
            outln!("    файл {} ({})", file.path, file.status);
            if let Some(error) = &file.diff_error {
                outln!("      дифф не прочитан: {error}");
            }
        }
        if let Some(question) = &item.question {
            outln!("    вопрос человеку: {}", question.text);
            outln!("    варианты: {}", question.options.join(" | "));
            if let Some(answer) = &question.answer {
                outln!("    ответ: {answer}");
            }
        }
        if item.class.as_deref() == Some("semantic") {
            if let Some(sides) = item.diagnosis.get("sides").and_then(|s| s.as_array()) {
                for side in sides {
                    if let Some(path) = side.get("path").and_then(|p| p.as_str()) {
                        outln!(
                            "    расхождение в {path}: аддитивно с обеих сторон — {}",
                            if side
                                .get("additive")
                                .and_then(|a| a.as_bool())
                                .unwrap_or(false)
                            {
                                "да"
                            } else {
                                "нет"
                            }
                        );
                    }
                }
            }
        }
    }
    for row in &view.unavailable {
        outln!("\n  не вливается: {} — {}", row.name, row.branch);
        if let Some(reason) = &row.reason {
            outln!("    {reason}");
        }
    }
    for waiting in &view.waiting {
        outln!(
            "\n  ждёт: {} — {}",
            waiting
                .get("name")
                .and_then(|n| n.as_str())
                .unwrap_or("строка"),
            waiting
                .get("reason")
                .and_then(|r| r.as_str())
                .unwrap_or("причина не названа")
        );
    }
    outln!("\nпроверки:");
    if view.checks.is_empty() {
        outln!("  не объявлены (причина — в строке кнопки ниже)");
    }
    for check in &view.checks {
        outln!(
            "  {} — {} (код {:?})",
            check.name,
            if check.ok {
                "зелено"
            } else {
                "красно"
            },
            check.exit_code
        );
        if !check.ok && !check.tail.is_empty() {
            outln!("     {}", check.tail.lines().last().unwrap_or(""));
        }
    }
    outln!(
        "\nкнопка «{}»: {}",
        view.button.label,
        if view.button.available {
            "доступна".to_string()
        } else {
            format!(
                "недоступна — {}",
                view.button.reason.clone().unwrap_or_default()
            )
        }
    );
    outln!("{}", view.note);
    Ok(())
}
