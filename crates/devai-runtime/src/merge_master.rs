//! The merge master (task 01a1a40a): ordering, non-destructive classification
//! and the three declared mechanical resolutions.
//!
//! This module is REPOSITORY MECHANICS ONLY — no workflow state, no decisions,
//! no judgment about meaning. It answers three questions for the API plane,
//! each from real git data:
//!
//! * in which order do the accepted branches go in (the dependency graph, with
//!   acceptance time as the tie-break; a cycle is stated, never guessed);
//! * what does one branch do to the CUMULATIVE prepared state — a clean
//!   integration, a collapsed rank, an additive dictionary, a drifted snapshot,
//!   or something only a human may decide;
//! * for the declared templates, what exactly is the rewritten result and what
//!   proves it (REQ-MM-04).
//!
//! Everything below is non-destructive by construction: probing is
//! `git merge-tree` (no index, no working tree), and every edit happens in the
//! run's OWN preview worktree. The baseline is never addressed here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use devai_core::types::{Id, MergeCheckOutcome};
use devai_store::config::{MergeCheckDef, MergeTemplateDef, MergeTemplates};
use sha2::Digest;

/// Branch namespace of a prepared set: one branch per run, under `merge/`.
pub const PREVIEW_BRANCH_PREFIX: &str = "merge/preview";

/// Commit identity the platform stamps its own merge commits with — the same
/// clearly-platform address the writing stage uses (`worktree.rs`), passed via
/// `git -c`, never written into config.
const PLATFORM_NAME: &str = "devai-platform";
const PLATFORM_EMAIL: &str = "devai@platform.local";

pub fn preview_branch(run_id: Id) -> String {
    format!("{PREVIEW_BRANCH_PREFIX}/{run_id}")
}

/// The run's own worktree, on the DEVAI_HOME side of the wall — never inside
/// the user's checkout (the `worktree::path_for` discipline).
pub fn preview_dir(home: &Path, run_id: Id) -> PathBuf {
    home.join("merge-runs").join(run_id.to_string())
}

// ---------------------------------------------------------------------------
// Git plumbing
// ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum MergeError {
    #[error("git {cmd}: {reason}")]
    Git { cmd: String, reason: String },
    #[error(
        "ветка `{0}` недоступна: её нет в репозитории или у неё нет общей истории с основной веткой"
    )]
    BranchUnavailable(String),
    #[error("шаблон `{template}` не применим к этому столкновению: {reason}")]
    Template { template: String, reason: String },
    #[error("проверка `{name}` не прошла: {reason}")]
    Check { name: String, reason: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type MergeResult<T> = Result<T, MergeError>;

fn git(dir: &Path, args: &[&str]) -> MergeResult<String> {
    let out = Command::new("git").args(args).current_dir(dir).output()?;
    if !out.status.success() {
        return Err(MergeError::Git {
            cmd: format!("git {}", args.join(" ")),
            reason: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// The exit code plus both streams — for the commands whose NON-ZERO exit is a
/// meaningful answer (merge-tree conflict, generator failure).
fn git_out(dir: &Path, args: &[&str]) -> MergeResult<(Option<i32>, String, String)> {
    let out = Command::new("git").args(args).current_dir(dir).output()?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    ))
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .is_ok_and(|o| o.status.success())
}

pub fn head_of(dir: &Path) -> MergeResult<String> {
    git(dir, &["rev-parse", "HEAD"])
}

pub fn current_branch(dir: &Path) -> MergeResult<String> {
    let branch = git(dir, &["branch", "--show-current"])?;
    if branch.is_empty() {
        return Err(MergeError::Git {
            cmd: "git branch --show-current".into(),
            reason: "репозиторий не на ветке (detached HEAD) — вливать некуда".into(),
        });
    }
    Ok(branch)
}

pub fn is_git_repo(dir: &Path) -> bool {
    git_ok(dir, &["rev-parse", "--git-dir"])
}

pub fn has_branch(repo: &Path, branch: &str) -> bool {
    git_ok(
        repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
}

pub fn branch_tip(repo: &Path, branch: &str) -> MergeResult<String> {
    git(
        repo,
        &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
    )
    .map_err(|_| MergeError::BranchUnavailable(branch.to_string()))
}

/// The point a branch started from, in the CURRENT baseline: the merge base.
/// `None` when the histories are unrelated — the caller stops the row instead
/// of guessing (ratified Q5: «ветка недоступна» with a diagnosis).
pub fn start_point(repo: &Path, branch: &str, base: &str) -> Option<String> {
    git(repo, &["merge-base", base, branch])
        .ok()
        .filter(|s| !s.is_empty())
}

/// Create the run's preview worktree at `base_head` on its own branch. The
/// caller owns reuse: an existing directory is refused here rather than
/// silently re-attached to a different prepared set.
pub fn create_preview(
    repo: &Path,
    home: &Path,
    run_id: Id,
    base_head: &str,
) -> MergeResult<String> {
    let dir = preview_dir(home, run_id);
    let branch = preview_branch(run_id);
    if dir.exists() {
        let found = current_branch(&dir).unwrap_or_default();
        if found != branch {
            return Err(MergeError::Git {
                cmd: "git worktree add".into(),
                reason: format!(
                    "{} уже занят деревом `{found}`, а не подготовкой `{branch}` — чужое дерево не переиспользуется",
                    dir.display()
                ),
            });
        }
        return Ok(branch);
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git_ok(repo, &["worktree", "prune"]);
    // A leftover branch of an earlier directory-less run would make `-b` fail;
    // the preview is reconstructible, so it is deleted when the directory is
    // gone — the same "branch is the durable fact" rule, inverted for a tree
    // that intentionally has no history of its own.
    if has_branch(repo, &branch) && !dir.exists() {
        git_ok(repo, &["branch", "-D", &branch]);
    }
    git(
        repo,
        &[
            "worktree",
            "add",
            &dir.display().to_string(),
            "-b",
            &branch,
            base_head,
        ],
    )?;
    Ok(branch)
}

/// Remove the preview worktree of a run whose preparation failed before it
/// began: no half-prepared tree is left behind for a human to mistake for a
/// result.
pub fn discard_preview(repo: &Path, home: &Path, run_id: Id) {
    let dir = preview_dir(home, run_id);
    if dir.exists() {
        let _ = git(
            repo,
            &["worktree", "remove", "--force", &dir.display().to_string()],
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    let _ = git(repo, &["worktree", "prune"]);
    let _ = git(repo, &["branch", "-D", &preview_branch(run_id)]);
}

// ---------------------------------------------------------------------------
// Queue ordering (REQ-MM-01)
// ---------------------------------------------------------------------------

/// One accepted branch waiting in the queue. `accepted_at` is the stored
/// acceptance time and is the ONLY tie-break — the order is never configured
/// by hand.
#[derive(Debug, Clone)]
pub struct Candidate {
    pub task_id: Id,
    pub name: String,
    pub branch: String,
    pub accepted_at: chrono::DateTime<chrono::Utc>,
}

/// One ordered row: the candidate and the dependencies that keep it waiting.
#[derive(Debug, Clone)]
pub struct OrderedRow {
    pub candidate: Candidate,
    /// Dependencies NOT satisfied by already-merged work — named, so the row
    /// can say what it waits for instead of an anonymous hold.
    pub wait_on: Vec<Id>,
}

/// A dependency edge among the queue: `task` needs `needs`.
#[derive(Debug, Clone, Copy)]
pub struct Edge {
    pub task: Id,
    pub needs: Id,
}

#[derive(Debug, Clone)]
pub struct Cycle {
    pub tasks: Vec<Id>,
}

/// Kahn's algorithm with a deterministic tie-break (acceptance time, then id).
/// A dependency inside the queue orders rows; a dependency OUTSIDE it only
/// marks the row waiting (its state was already judged by the caller). When no
/// row can be picked while rows remain, the remaining vertices form a cycle —
/// returned with their ids, never silently reordered (REQ-MM-01 AC5).
pub fn order(candidates: &[Candidate], edges: &[Edge]) -> Result<Vec<OrderedRow>, Cycle> {
    let by_id: BTreeMap<Id, &Candidate> = candidates.iter().map(|c| (c.task_id, c)).collect();
    let mut preds: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    let mut succs: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    let mut external_wait: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    for c in candidates {
        preds.entry(c.task_id).or_default();
        succs.entry(c.task_id).or_default();
        external_wait.entry(c.task_id).or_default();
    }
    for e in edges {
        if by_id.contains_key(&e.task) && by_id.contains_key(&e.needs) {
            preds.entry(e.task).or_default().push(e.needs);
            succs.entry(e.needs).or_default().push(e.task);
        } else if by_id.contains_key(&e.task) {
            external_wait.entry(e.task).or_default().push(e.needs);
        }
    }
    let mut done: BTreeSet<Id> = BTreeSet::new();
    let mut out: Vec<OrderedRow> = Vec::new();
    while done.len() < candidates.len() {
        let mut ready: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| !done.contains(&c.task_id))
            .filter(|c| {
                preds[&c.task_id]
                    .iter()
                    .all(|p| done.contains(p) && by_id.contains_key(p))
            })
            .collect();
        ready.sort_by(|a, b| {
            a.accepted_at
                .cmp(&b.accepted_at)
                .then_with(|| a.task_id.to_string().cmp(&b.task_id.to_string()))
        });
        let Some(next) = ready.first() else {
            let tasks = candidates
                .iter()
                .filter(|c| !done.contains(&c.task_id))
                .map(|c| c.task_id)
                .collect();
            return Err(Cycle { tasks });
        };
        let next = (*next).clone();
        done.insert(next.task_id);
        let wait_on = external_wait[&next.task_id].clone();
        out.push(OrderedRow {
            candidate: next,
            wait_on,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Non-destructive probe and classification (REQ-MM-02)
// ---------------------------------------------------------------------------

/// What one branch does to the CUMULATIVE prepared state, measured BEFORE any
/// edit: `git merge-tree --write-tree` runs a real merge in memory and reports
/// the conflicted paths; nothing in the repository moves.
#[derive(Debug, Clone)]
pub struct Probe {
    /// The prepared state the branch was measured against.
    pub into: String,
    pub base: String,
    pub tip: String,
    pub clean: bool,
    /// The prepared state is an ancestor of the branch: a merge would only
    /// move the ref forward.
    pub fast_forward: bool,
    pub conflicted: Vec<String>,
}

pub fn probe(repo: &Path, into: &str, branch: &str) -> MergeResult<Probe> {
    let tip = branch_tip(repo, branch)?;
    let Some(base) = start_point(repo, branch, into) else {
        return Err(MergeError::BranchUnavailable(branch.to_string()));
    };
    let fast_forward = git_ok(repo, &["merge-base", "--is-ancestor", into, &tip]);
    let (code, stdout, stderr) = if fast_forward {
        (Some(0), String::new(), String::new())
    } else {
        git_out(
            repo,
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "--no-messages",
                into,
                &tip,
            ],
        )?
    };
    let conflicted: Vec<String> = match code {
        Some(0) => Vec::new(),
        Some(1) => stdout
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect(),
        _ => {
            return Err(MergeError::Git {
                cmd: "git merge-tree --write-tree".into(),
                reason: stderr.trim().to_string(),
            });
        }
    };
    Ok(Probe {
        into: into.to_string(),
        base,
        tip,
        clean: conflicted.is_empty(),
        fast_forward,
        conflicted,
    })
}

/// What the classification says about one case — exactly one of the three
/// classes, placed before any edit.
#[derive(Debug, Clone)]
pub enum Class {
    /// No conflict. `fast_forward` distinguishes the two clean shapes a human
    /// must be able to tell apart in the report (REQ-MM-03 AC2).
    Clean {
        fast_forward: bool,
    },
    Mechanical(MergeTemplateDef),
    Semantic {
        reason: String,
    },
}

/// Classify a probe against the DECLARED templates: a template only wins when
/// its scope covers EVERY conflicted path and its marker actually holds in the
/// three sides. Anything else is semantic — there is no third "don't know".
pub fn classify(repo: &Path, probe: &Probe, templates: &MergeTemplates) -> Class {
    if probe.clean {
        return Class::Clean {
            fast_forward: probe.fast_forward,
        };
    }
    let mut candidates: Vec<&MergeTemplateDef> = Vec::new();
    for template in &templates.templates {
        if probe.conflicted.iter().all(|path| {
            template
                .scope
                .iter()
                .any(|g| devai_store::config::glob_match(g, path))
        }) {
            candidates.push(template);
        }
    }
    let mut reasons: Vec<String> = Vec::new();
    for template in candidates {
        match detect(repo, probe, template) {
            Ok(()) => return Class::Mechanical(template.clone()),
            Err(reason) => reasons.push(format!("{}: {reason}", template.name)),
        }
    }
    if reasons.is_empty() {
        reasons.push(format!(
            "ни один объявленный шаблон не покрывает столкновение в {}",
            probe.conflicted.join(", ")
        ));
    }
    Class::Semantic {
        reason: reasons.join("; "),
    }
}

fn show(repo: &Path, rev: &str, path: &str) -> MergeResult<String> {
    // A path that does not exist on one side is an EMPTY side, not a git
    // failure: both sides of an addition are legitimate three-way inputs.
    match git_out(repo, &["show", &format!("{rev}:{path}")])? {
        (Some(0), stdout, _) => Ok(stdout),
        _ => Ok(String::new()),
    }
}

fn sides(repo: &Path, probe: &Probe, path: &str) -> MergeResult<(String, String, String)> {
    Ok((
        show(repo, &probe.base, path)?,
        show(repo, &probe.into, path)?,
        show(repo, &probe.tip, path)?,
    ))
}

/// Does the template's declared marker actually hold for this probe?
/// No transform runs here — detection reads the three sides and says yes/no.
fn detect(repo: &Path, probe: &Probe, template: &MergeTemplateDef) -> Result<(), String> {
    match template.marker.as_str() {
        "colliding_rank" => {
            let manifest = template
                .parameters
                .get("manifest")
                .cloned()
                .unwrap_or_default();
            let (base, ours, theirs) = sides(repo, probe, &manifest).map_err(|e| e.to_string())?;
            let base = manifest_rungs(&base)?;
            let ours = manifest_rungs(&ours)?;
            let theirs = manifest_rungs(&theirs)?;
            let base_ids: BTreeSet<String> = base.iter().map(|r| r.id.clone()).collect();
            let ours_ranks: BTreeSet<i64> = ours.iter().map(|r| r.from).collect();
            let collisions: Vec<String> = theirs
                .iter()
                .filter(|r| !base_ids.contains(&r.id))
                .filter(|r| ours_ranks.contains(&r.from) || ours_ranks.contains(&r.to))
                .map(|r| r.id.clone())
                .collect();
            if collisions.is_empty() {
                return Err("в перечне миграций нет добавленной ступени, чей номер уже занят подготовленным набором".into());
            }
            Ok(())
        }
        "additive_entries" => {
            let mut additive = 0usize;
            for path in &probe.conflicted {
                let (base, ours, theirs) = sides(repo, probe, path).map_err(|e| e.to_string())?;
                let plan = union_plan(&base, &ours, &theirs)?;
                additive += plan.added_theirs.len();
            }
            if additive == 0 {
                return Err(
                    "ни одна сторона не добавляет записей — объединение тут ни при чём".into(),
                );
            }
            Ok(())
        }
        "snapshot_drift" => {
            // The marker holds when every conflicted path lives in the declared
            // scope and the generator is declared; whether the generator
            // SUCCEEDS is a transform-time fact (a failing generator refuses,
            // it never guesses).
            if template
                .parameters
                .get("command")
                .map(|c| c.trim().is_empty())
                .unwrap_or(true)
            {
                return Err("генератор снимка не объявлен".into());
            }
            Ok(())
        }
        other => Err(format!("неизвестный признак `{other}`")),
    }
}

/// Apply the declared transform in the run's preview worktree and return the
/// paths it rewrote. Only called AFTER [`classify`] named the template.
pub fn resolve(
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    match template.transform.as_str() {
        "renumber_manifest_step" => renumber(preview, probe, template),
        "union_added_entries" => union_resolve(preview, probe, template),
        "regenerate_declared" => regenerate(preview, probe, template),
        other => Err(MergeError::Template {
            template: template.name.clone(),
            reason: format!("неизвестное преобразование `{other}`"),
        }),
    }
}

// ---------------------------------------------------------------------------
// Template 1: colliding rank of a migration step (REQ-MM-04 AC1/AC2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct Rung {
    id: String,
    from: i64,
    to: i64,
    script: String,
    #[serde(default)]
    apply: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct Manifest {
    #[serde(default)]
    rungs: Vec<Rung>,
}

fn manifest_rungs(text: &str) -> Result<Vec<Rung>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Manifest =
        serde_json::from_str(text).map_err(|e| format!("перечень миграций не разобран: {e}"))?;
    Ok(parsed.rungs)
}

/// The rank prefix of a file name (`017_merge_runs.sql` → `017`) and the name
/// without it; a file without the prefix cannot be renumbered mechanically.
fn split_rank(path: &str) -> Option<(String, String)> {
    let (dir, name) = match path.rsplit_once('/') {
        Some((d, n)) => (format!("{d}/"), n.to_string()),
        None => (String::new(), path.to_string()),
    };
    let (prefix, rest) = name.split_once('_')?;
    if prefix.len() == 3 && prefix.chars().all(|c| c.is_ascii_digit()) {
        Some((dir, format!("{rest}")))
    } else {
        None
    }
}

fn renumber(
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    let manifest_path = template
        .parameters
        .get("manifest")
        .cloned()
        .ok_or_else(|| MergeError::Template {
            template: template.name.clone(),
            reason: "параметр `manifest` не объявлен".into(),
        })?;
    let full = preview.join(&manifest_path);
    // The PREPARED side is read from the commit, never from the working file:
    // at this point git has already written conflict markers into the worktree,
    // and those markers are not a manifest. The rewritten result below replaces
    // the marker file in one write.
    let ours_text = show(preview, &probe.into, &manifest_path)?;
    let theirs_text = show(preview, &probe.tip, &manifest_path)?;
    let base_text = show(preview, &probe.base, &manifest_path)?;
    let base = manifest_rungs(&base_text).map_err(|reason| MergeError::Template {
        template: template.name.clone(),
        reason,
    })?;
    let ours = manifest_rungs(&ours_text).map_err(|reason| MergeError::Template {
        template: template.name.clone(),
        reason,
    })?;
    let theirs = manifest_rungs(&theirs_text).map_err(|reason| MergeError::Template {
        template: template.name.clone(),
        reason,
    })?;
    let base_ids: BTreeSet<String> = base.iter().map(|r| r.id.clone()).collect();
    // The next free step is `max(from) + 1`: the ladder's `from` values are the
    // ranks that are taken, and a step's file/manifest prefix is the `to` value
    // it produces (the repository's own naming, `016_execution_usage.sql`).
    let mut next_rank = ours.iter().map(|r| r.from).max().unwrap_or(1) + 1;
    let mut added: Vec<Rung> = Vec::new();
    let mut renamed: Vec<(String, String)> = Vec::new();
    for rung in theirs.iter().filter(|r| !base_ids.contains(&r.id)) {
        // "Свободная ступень берётся из текущего подготовленного набора":
        // the next rank is derived from the prepared manifest, never from the
        // branch's own (parallel) numbering.
        let mut moved = rung.clone();
        moved.from = next_rank;
        moved.to = next_rank + 1;
        next_rank += 1;
        let old_script = rung.script.clone();
        if let Some((dir, rest)) = split_rank(&rung.script) {
            moved.script = format!("{dir}{:03}_{rest}", moved.to);
            renamed.push((old_script, moved.script.clone()));
        }
        if let Some((_prefix, rest)) = split_rank(&rung.id) {
            moved.id = format!("{:03}_{rest}", moved.to);
        }
        added.push(moved);
    }
    if added.is_empty() {
        return Err(MergeError::Template {
            template: template.name.clone(),
            reason: "в ветке нет добавленной ступени, которую можно перенумеровать".into(),
        });
    }
    // The rewritten manifest is INSERTED textually before the closing bracket of
    // `rungs`: the prepared side's bytes stay exactly as they were (AC1:
    // "чужое тело не правится"). The result is re-parsed for the continuity
    // proof below.
    let merged = insert_rungs(&ours_text, &added).map_err(|reason| MergeError::Template {
        template: template.name.clone(),
        reason,
    })?;
    std::fs::write(&full, merged.as_bytes())?;
    let mut written = vec![manifest_path.clone()];
    for (old, new) in &renamed {
        let content = show(preview, &probe.tip, old)?;
        let target = preview.join(new);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, content.as_bytes())?;
        // The merge carried the branch's own file in under its old number;
        // leaving it behind would keep TWO steps with one body, so the old
        // path is removed as part of the same renumbering.
        if old != new {
            let _ = std::fs::remove_file(preview.join(old));
        }
        written.push(new.clone());
    }
    // Proof (declared `proof`): ranks continuous and unique, both steps kept,
    // the prepared side's rungs untouched.
    let check = manifest_rungs(&merged).map_err(|reason| MergeError::Template {
        template: template.name.clone(),
        reason,
    })?;
    let mut ranks: Vec<i64> = check.iter().map(|r| r.from).collect();
    ranks.sort_unstable();
    let continuous = ranks.windows(2).all(|w| w[1] == w[0] + 1);
    let unique = check.iter().map(|r| r.from).collect::<BTreeSet<_>>().len() == check.len();
    if !continuous || !unique {
        return Err(MergeError::Template {
            template: template.name.clone(),
            reason: "после перенумерации номера ступеней не непрерывны или повторяются".into(),
        });
    }
    if !ours.iter().all(|r| {
        check
            .iter()
            .any(|c| c.id == r.id && c.from == r.from && c.to == r.to && c.script == r.script)
    }) {
        return Err(MergeError::Template {
            template: template.name.clone(),
            reason: "перенумерация задела чужую (уже подготовленную) ступень".into(),
        });
    }
    Ok(written)
}

/// Insert the renumbered rung objects before the closing `]` of the `rungs`
/// array, preserving every byte of the prepared text.
fn insert_rungs(ours_text: &str, added: &[Rung]) -> Result<String, String> {
    let close = ours_text
        .rfind(']')
        .ok_or_else(|| "перечень миграций не содержит закрывающей скобки".to_string())?;
    let head = ours_text[..close].trim_end();
    let tail = &ours_text[close..];
    let mut text = head.to_string();
    for rung in added {
        let pretty = serde_json::to_string_pretty(rung)
            .map_err(|e| format!("запись миграции не сериализуется: {e}"))?;
        let indented = pretty
            .lines()
            .map(|l| format!("    {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        text.push_str(",\n");
        text.push_str(&indented);
    }
    text.push_str("\n  ");
    text.push_str(tail);
    Ok(text)
}

// ---------------------------------------------------------------------------
// Template 2: additive dictionaries (REQ-MM-04 AC3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    key: String,
    line: String,
}

#[derive(Debug, Default)]
struct UnionPlan {
    added_ours: Vec<Entry>,
    added_theirs: Vec<Entry>,
}

fn entry_of(line: &str) -> Option<Entry> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with("//") {
        return None;
    }
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        let quote = trimmed.chars().next()?;
        let rest = &trimmed[1..];
        let end = rest.find(quote)?;
        return Some(Entry {
            key: rest[..end].to_string(),
            line: trimmed.to_string(),
        });
    }
    let key: String = trimmed
        .chars()
        .take_while(|c| *c != ':' && *c != '=' && !c.is_whitespace())
        .collect();
    if key.is_empty() {
        None
    } else {
        Some(Entry {
            key,
            line: trimmed.to_string(),
        })
    }
}

fn entries(text: &str) -> Vec<Entry> {
    text.lines().filter_map(entry_of).collect()
}

/// The additive proof, run BEFORE anything is written: both sides must only
/// ADD lines, and a key added on both sides with DIFFERENT text is not
/// additive — it is a meaning choice, so the case is refused here (it then
/// falls to semantic at detection time).
fn union_plan(base: &str, ours: &str, theirs: &str) -> Result<UnionPlan, String> {
    let base_lines: BTreeSet<String> = base.lines().map(str::to_string).collect();
    let base_entries: BTreeSet<String> = entries(base).into_iter().map(|e| e.key).collect();
    let ours_entries = entries(ours);
    let theirs_entries = entries(theirs);
    let removed_ours = base_entries
        .iter()
        .any(|k| !ours_entries.iter().any(|e| &e.key == k));
    let removed_theirs = base_entries
        .iter()
        .any(|k| !theirs_entries.iter().any(|e| &e.key == k));
    if removed_ours || removed_theirs {
        return Err("одна из сторон удаляет записи — это не аддитивное столкновение".into());
    }
    let ours_added: Vec<Entry> = ours
        .lines()
        .filter(|l| !base_lines.contains(*l))
        .filter_map(entry_of)
        .collect();
    let theirs_added: Vec<Entry> = theirs
        .lines()
        .filter(|l| !base_lines.contains(*l))
        .filter_map(entry_of)
        .collect();
    for a in &ours_added {
        if let Some(b) = theirs_added.iter().find(|b| b.key == a.key) {
            if b.line != a.line {
                return Err(format!(
                    "ключ `{}` добавлен обеими сторонами с разным значением — это выбор смысла",
                    a.key
                ));
            }
        }
    }
    Ok(UnionPlan {
        added_ours: ours_added,
        added_theirs: theirs_added,
    })
}

fn union_resolve(
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    let mut written = Vec::new();
    for path in &probe.conflicted {
        let (base, ours, theirs) = sides(preview, probe, path)?;
        let plan = union_plan(&base, &ours, &theirs).map_err(|reason| MergeError::Template {
            template: template.name.clone(),
            reason,
        })?;
        let mut out = ours.clone();
        for entry in &plan.added_theirs {
            if plan.added_ours.iter().any(|o| o.key == entry.key) {
                continue; // identical on both sides — already present
            }
            out = append_before_trailer(&out, &entry.line);
        }
        std::fs::write(preview.join(path), out.as_bytes())?;
        written.push(path.clone());
    }
    Ok(written)
}

/// Deterministic placement: a dictionary's closing line (`};`, `]`, `}`) stays
/// last; when there is none the entry is appended. This is structure, not a
/// guess about the author's intent.
fn append_before_trailer(text: &str, line: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut trailer: Vec<String> = Vec::new();
    loop {
        let Some(last) = lines.last().cloned() else {
            break;
        };
        let t = last.trim();
        if t.is_empty() || t == "};" || t == "]" || t == "}" || t == ");" {
            lines.pop();
            trailer.push(last);
        } else {
            break;
        }
    }
    lines.push(line.to_string());
    lines.extend(trailer.into_iter().rev());
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

// ---------------------------------------------------------------------------
// Template 3: snapshot regeneration (REQ-MM-04 AC4/AC5)
// ---------------------------------------------------------------------------

fn regenerate(
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    let command =
        template
            .parameters
            .get("command")
            .cloned()
            .ok_or_else(|| MergeError::Template {
                template: template.name.clone(),
                reason: "параметр `command` не объявлен".into(),
            })?;
    let run = || -> MergeResult<String> {
        let out = Command::new("sh")
            .arg("-c")
            .arg(&command)
            .current_dir(preview)
            .output()?;
        if !out.status.success() {
            return Err(MergeError::Template {
                template: template.name.clone(),
                reason: format!(
                    "генератор снимка завершился с ошибкой: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    };
    run()?;
    // Determinism proof: the declared generator is run a SECOND time and must
    // not change the files it produced — "итог совпадает с выводом генератора".
    let hashes = |paths: &[String]| -> MergeResult<Vec<(String, String)>> {
        paths
            .iter()
            .map(|p| {
                let bytes = std::fs::read(preview.join(p))?;
                let sha = format!("{:x}", sha2::Sha256::digest(&bytes));
                Ok((p.clone(), sha))
            })
            .collect()
    };
    let first = hashes(&probe.conflicted)?;
    run()?;
    let second = hashes(&probe.conflicted)?;
    if first != second {
        return Err(MergeError::Template {
            template: template.name.clone(),
            reason: "генератор снимка недетерминирован — повторный прогон меняет файл".into(),
        });
    }
    Ok(probe.conflicted.clone())
}

// ---------------------------------------------------------------------------
// Clean integration and the readiness checks
// ---------------------------------------------------------------------------

/// Apply a CLEAN branch as it is: a fast-forward when the prepared state is an
/// ancestor, else an ordinary merge commit. `before`/`after` are the prepared
/// points the case moved between (the report's exact evidence).
pub fn integrate_clean(
    preview: &Path,
    probe: &Probe,
    subject: &str,
) -> MergeResult<(String, String)> {
    let before = head_of(preview)?;
    if probe.fast_forward {
        git(
            preview,
            &[
                "-c",
                &format!("user.name={PLATFORM_NAME}"),
                "-c",
                &format!("user.email={PLATFORM_EMAIL}"),
                "merge",
                "--ff-only",
                &probe.tip,
            ],
        )?;
    } else {
        git(
            preview,
            &[
                "-c",
                &format!("user.name={PLATFORM_NAME}"),
                "-c",
                &format!("user.email={PLATFORM_EMAIL}"),
                "merge",
                "--no-ff",
                "--no-edit",
                "-m",
                subject,
                &probe.tip,
            ],
        )?;
    }
    let after = head_of(preview)?;
    Ok((before, after))
}

/// Start the real three-way merge for a MECHANICAL case: `--no-commit`, then
/// the conflicted path list is compared with the PROBED one. A path that
/// surfaced only now was not classified, so the merge is aborted and the caller
/// restarts the classification — no edit happens against an unclassified state
/// (REQ-MM-02 AC3).
pub fn begin_mechanical(preview: &Path, probe: &Probe) -> MergeResult<()> {
    let (code, _, stderr) = git_out(
        preview,
        &[
            "-c",
            &format!("user.name={PLATFORM_NAME}"),
            "-c",
            &format!("user.email={PLATFORM_EMAIL}"),
            "merge",
            "--no-ff",
            "--no-commit",
            &probe.tip,
        ],
    )?;
    // Exit 1 is the expected conflicted outcome; anything else is a git error.
    if code != Some(1) {
        abort_merge(preview);
        return Err(MergeError::Git {
            cmd: "git merge --no-commit".into(),
            reason: stderr.trim().to_string(),
        });
    }
    let mut actual = conflicted_paths(preview)?;
    actual.sort();
    let mut expected = probe.conflicted.clone();
    expected.sort();
    if actual != expected {
        abort_merge(preview);
        return Err(MergeError::Template {
            template: "(укладка)".into(),
            reason: format!(
                "при укладке всплыло иное столкновение: ожидалось {expected:?}, получено {actual:?} — класс ставится заново до правки"
            ),
        });
    }
    Ok(())
}

pub fn conflicted_paths(dir: &Path) -> MergeResult<Vec<String>> {
    let out = git(dir, &["diff", "--name-only", "--diff-filter=U"])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

pub fn abort_merge(dir: &Path) {
    let _ = git(dir, &["merge", "--abort"]);
}

/// Stage the rewritten files and close the mechanical case with a commit that
/// NAMES the template and the branch — the trace a human reads afterwards.
pub fn commit_mechanical(
    preview: &Path,
    branch: &str,
    template: &MergeTemplateDef,
    run_id: Id,
) -> MergeResult<(String, String)> {
    // The prepared point BEFORE this case: the head we were on when the merge
    // started (computing `HEAD^1` here would name ITS parent instead).
    let before = head_of(preview)?;
    git(preview, &["add", "-A"])?;
    let subject = format!(
        "devai: merge-master: {template_name} ({branch})",
        template_name = template.name
    );
    git(
        preview,
        &[
            "-c",
            &format!("user.name={PLATFORM_NAME}"),
            "-c",
            &format!("user.email={PLATFORM_EMAIL}"),
            "commit",
            "-q",
            "--no-gpg-sign",
            "-m",
            &subject,
            "-m",
            &format!(
                "template: {}\nbranch: {branch}\nrun: {run_id}\nproof: {}",
                template.name, template.proof
            ),
        ],
    )?;
    let after = head_of(preview)?;
    Ok((before, after))
}

/// No conflict markers may survive in the files a template rewrote — the last
/// mechanical proof before the case is called resolved.
pub fn assert_no_markers(preview: &Path, paths: &[String]) -> MergeResult<()> {
    for path in paths {
        let text = std::fs::read_to_string(preview.join(path)).unwrap_or_default();
        if text.lines().any(|l| {
            l.starts_with("<<<<<<< ")
                || l.starts_with("||||||| ")
                || l.starts_with("=======")
                || l.starts_with(">>>>>>> ")
        }) {
            return Err(MergeError::Template {
                template: "(маркеры)".into(),
                reason: format!("в `{path}` остались маркеры столкновения"),
            });
        }
    }
    Ok(())
}

/// Run the DECLARED readiness checks in the prepared tree. A failed check is
/// data (the report names it), never an exception that hides the rest.
pub fn run_checks(preview: &Path, checks: &[MergeCheckDef]) -> Vec<MergeCheckOutcome> {
    checks
        .iter()
        .map(|check| {
            let out = Command::new("sh")
                .arg("-c")
                .arg(&check.command)
                .current_dir(preview)
                .output();
            match out {
                Ok(out) => {
                    let mut tail = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
                    let err = String::from_utf8_lossy(&out.stderr).trim_end().to_string();
                    if !err.is_empty() {
                        if !tail.is_empty() {
                            tail.push('\n');
                        }
                        tail.push_str(&err);
                    }
                    MergeCheckOutcome {
                        name: check.name.clone(),
                        command: check.command.clone(),
                        ok: out.status.success(),
                        exit_code: out.status.code(),
                        tail: tail.chars().take(2000).collect(),
                    }
                }
                Err(e) => MergeCheckOutcome {
                    name: check.name.clone(),
                    command: check.command.clone(),
                    ok: false,
                    exit_code: None,
                    tail: e.to_string(),
                },
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Human explanations — one per case, clean ones included (REQ-MM-08 AC2/3)
// ---------------------------------------------------------------------------

/// The explanation slots live HERE as data-shaped sentences, never as machine
/// tokens: the operator reads what happened and why it was mechanical.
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

pub fn explain_mechanical(name: &str, template: &MergeTemplateDef, probe: &Probe) -> String {
    match template.marker.as_str() {
        "colliding_rank" => format!(
            "Ветка «{name}» добавила миграцию с номером, который в подготовленном наборе уже занят другой веткой. Номер сдвинут на свободный, вместе с ним переименованы файл ступени и запись в перечне миграций; тело чужой ступени не тронуто. Проверено: номера идут подряд и не повторяются."
        ),
        "additive_entries" => format!(
            "Ветка «{name}» и подготовленный набор только добавили записи в один и тот же словарь — ни одна сторона ничего не удаляла и не меняла по смыслу. В итоге остались обе стороны, порядок записей одинаков при каждом прогоне."
        ),
        "snapshot_drift" => format!(
            "Снимок в ветке «{name}» и в подготовленном наборе разошёлся. Он пересобран штатным генератором проекта, а не поправлен руками; повторный прогон генератора дал тот же файл."
        ),
        _ => format!(
            "Ветка «{name}» столкнулась в {paths}, и объявленный шаблон «{template_name}» разобрал столкновение по своему правилу.",
            paths = probe.conflicted.join(", "),
            template_name = template.name
        ),
    }
}

pub fn explain_semantic(name: &str, probe: &Probe, reason: &str) -> String {
    format!(
        "Ветка «{name}» меняет те же места, что уже подготовлены ({paths}), и разобрать это правилом нельзя: {reason}. Ничего не переписано — выбор между прочтениями остаётся за человеком.",
        paths = probe.conflicted.join(", "),
        reason = reason
    )
}

/// Restore the prepared tree exactly where it stood before a failed attempt.
/// A refused case leaves no half-merge behind (REQ-MM-07 AC4).
pub fn reset_hard(dir: &Path, sha: &str) {
    let _ = git(dir, &["reset", "--hard", sha]);
    let _ = git(dir, &["clean", "-fd"]);
}

/// The CURRENT point of the baseline ref — the fact a signature is checked
/// against (a moved baseline invalidates it; ratified Q4).
pub fn base_head(repo: &Path, base_ref: &str) -> MergeResult<String> {
    git(
        repo,
        &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
    )
}

/// Advance the baseline to the prepared branch — fast-forward ONLY. If the
/// baseline is not the ancestor of the prepared tree the act is refused by git
/// itself instead of producing an unexpected merge commit.
pub fn fast_forward(repo: &Path, branch: &str) -> MergeResult<String> {
    git(repo, &["merge", "--ff-only", branch])
}

/// One side's readable diff of a conflicted path, bounded: the diagnosis is
/// read by a human, not piped into another tool.
pub fn diff_between(repo: &Path, from: &str, to: &str, path: &str) -> String {
    git(repo, &["diff", &format!("{from}..{to}"), "--", path])
        .map(|text| text.chars().take(6000).collect())
        .unwrap_or_default()
}

/// Is this conflicted path additive on both sides (no removal, no same-key
/// value clash)? The diagnosis names it as data; it never becomes a resolution
/// by itself.
pub fn is_additive(repo: &Path, probe: &Probe, path: &str) -> bool {
    match sides(repo, probe, path) {
        Ok((base, ours, theirs)) => union_plan(&base, &ours, &theirs).is_ok(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(id: Id, name: &str, secs: u32) -> Candidate {
        Candidate {
            task_id: id,
            name: name.into(),
            branch: format!("rework/{id}"),
            accepted_at: chrono::DateTime::parse_from_rfc3339(&format!(
                "2026-11-17T10:00:{secs:02}+00:00"
            ))
            .unwrap()
            .with_timezone(&chrono::Utc),
        }
    }

    #[test]
    fn order_follows_dependencies_then_acceptance_time() {
        let a = devai_core::types::new_id();
        let b = devai_core::types::new_id();
        let c = devai_core::types::new_id();
        // c accepted first, but depends on b; b depends on a.
        let rows = order(
            &[
                candidate(a, "a", 3),
                candidate(b, "b", 2),
                candidate(c, "c", 1),
            ],
            &[Edge { task: b, needs: a }, Edge { task: c, needs: b }],
        )
        .unwrap();
        assert_eq!(
            rows.iter().map(|r| r.candidate.task_id).collect::<Vec<_>>(),
            vec![a, b, c]
        );
    }

    #[test]
    fn order_is_stable_across_reads_and_reports_cycles() {
        let a = devai_core::types::new_id();
        let b = devai_core::types::new_id();
        let cands = [candidate(a, "a", 1), candidate(b, "b", 1)];
        let first = order(&cands, &[]).unwrap();
        let second = order(&cands, &[]).unwrap();
        assert_eq!(
            first
                .iter()
                .map(|r| r.candidate.task_id)
                .collect::<Vec<_>>(),
            second
                .iter()
                .map(|r| r.candidate.task_id)
                .collect::<Vec<_>>()
        );
        let cycle = order(
            &cands,
            &[Edge { task: a, needs: b }, Edge { task: b, needs: a }],
        )
        .unwrap_err();
        assert_eq!(cycle.tasks.len(), 2);
    }

    #[test]
    fn an_unsatisfied_external_dependency_marks_the_row_waiting() {
        let a = devai_core::types::new_id();
        let outside = devai_core::types::new_id();
        let rows = order(
            &[candidate(a, "a", 1)],
            &[Edge {
                task: a,
                needs: outside,
            }],
        )
        .unwrap();
        assert_eq!(rows[0].wait_on, vec![outside]);
    }

    #[test]
    fn additive_union_is_the_both_sides_result_and_a_value_clash_is_semantic() {
        let base = "a: 1\n";
        let ours = "a: 1\nb: 2\n";
        let theirs = "a: 1\nc: 3\n";
        let plan = union_plan(base, ours, theirs).unwrap();
        assert_eq!(plan.added_theirs.len(), 1);
        let out = append_before_trailer(ours, &plan.added_theirs[0].line);
        assert!(out.contains("b: 2") && out.contains("c: 3"));
        let clash = union_plan(base, "a: 1\nb: 2\n", "a: 1\nb: 9\n").unwrap_err();
        assert!(clash.contains("выбор смысла"), "{clash}");
        let removal = union_plan("a: 1\nb: 2\n", "a: 1\n", "a: 1\nb: 2\n").unwrap_err();
        assert!(removal.contains("удаляет"), "{removal}");
    }

    /// REQ-MM-03 AC2: both clean shapes are CLEAN, and the report tells them
    /// apart in plain words (a fast-forward vs a merge commit).
    #[test]
    fn the_two_clean_shapes_are_named_differently() {
        let ff = explain_clean("Основа", true);
        let commit = explain_clean("Основа", false);
        assert_ne!(ff, commit);
        assert!(ff.contains("Основа") && commit.contains("Основа"));
        assert!(ff.contains("догнало"));
        assert!(commit.contains("без столкновений"));
    }

    #[test]
    fn globs_cover_the_declared_scopes() {
        use devai_store::config::glob_match;
        assert!(glob_match(
            "crates/devai-store/migrations/*.sql",
            "crates/devai-store/migrations/017_x.sql"
        ));
        assert!(glob_match(
            "config/**/*.yaml",
            "config/workflow/merge-templates.yaml"
        ));
        assert!(!glob_match(
            "config/**/*.yaml",
            "crates/devai-store/migrations/017_x.sql"
        ));
    }
}
