//! Probing, classification and the two ways a case lands in the prepared tree.
//!
//! Nothing here edits a state that has not been classified: probing is
//! `git merge-tree` (memory only), the real merge starts only after a class
//! named the case, and a refused attempt restores the tree to the exact point
//! it started from — with the restore's own failure named, never swallowed.

use std::path::{Path, PathBuf};

use devai_core::types::Id;
use devai_store::config::{MergeTemplateDef, MergeTemplates};

use super::git::{
    GitRunner, base_head, branch_tip, current_branch, git, git_ok, git_out, has_branch, head_of,
    sides, start_point,
};
use super::templates::{apply_transform, classify_declared};
use super::{MergeError, MergeResult, PLATFORM_EMAIL, PLATFORM_NAME};

pub fn preview_branch(run_id: Id) -> String {
    format!("{}/{}", super::PREVIEW_BRANCH_PREFIX, run_id)
}

/// The run's own worktree, on the DEVAI_HOME side of the wall — never inside
/// the user's checkout (the `worktree::path_for` discipline).
pub fn preview_dir(home: &Path, run_id: Id) -> PathBuf {
    home.join("merge-runs").join(run_id.to_string())
}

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

pub fn probe(runner: &dyn GitRunner, repo: &Path, into: &str, branch: &str) -> MergeResult<Probe> {
    let tip = branch_tip(runner, repo, branch)?;
    // «No common ancestor» is git's answer, not a failed read (rl/error-handling).
    let Some(base) = start_point(runner, repo, branch, into)? else {
        return Err(MergeError::BranchUnavailable(branch.to_string()));
    };
    let fast_forward = git_ok(runner, repo, &["merge-base", "--is-ancestor", into, &tip]);
    if fast_forward {
        return Ok(Probe {
            into: into.to_string(),
            base,
            tip,
            clean: true,
            fast_forward: true,
            conflicted: Vec::new(),
        });
    }
    let (code, stdout, stderr) = git_out(
        runner,
        repo,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            into,
            &tip,
        ],
    )?;
    let conflicted = conflicted_of(code, &stdout, &stderr)?;
    Ok(Probe {
        into: into.to_string(),
        base,
        tip,
        clean: conflicted.is_empty(),
        fast_forward,
        conflicted,
    })
}

/// `merge-tree` answers in its exit code: 0 clean, 1 conflicted (the paths on
/// stdout after the tree line), anything else a git failure with its reason.
fn conflicted_of(code: Option<i32>, stdout: &str, stderr: &str) -> MergeResult<Vec<String>> {
    match code {
        Some(0) => Ok(Vec::new()),
        Some(1) => Ok(stdout
            .lines()
            .skip(1)
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()),
        _ => Err(MergeError::Git {
            cmd: "git merge-tree --write-tree".into(),
            reason: stderr.trim().to_string(),
        }),
    }
}

/// What the classification says about one case — exactly one of the three
/// classes, placed before any edit. There is no "unknown".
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

pub fn classify(
    runner: &dyn GitRunner,
    repo: &Path,
    probe: &Probe,
    templates: &MergeTemplates,
) -> Class {
    if probe.clean {
        return Class::Clean {
            fast_forward: probe.fast_forward,
        };
    }
    match classify_declared(runner, repo, probe, templates) {
        Ok(template) => Class::Mechanical(template),
        Err(reasons) => Class::Semantic {
            reason: reasons.join("; "),
        },
    }
}

/// Create the run's preview worktree at `base_head` on its own branch. An
/// existing directory is refused rather than silently re-attached to a
/// different prepared set.
pub fn create_preview(
    runner: &dyn GitRunner,
    repo: &Path,
    home: &Path,
    run_id: Id,
    base_head: &str,
) -> MergeResult<String> {
    let dir = preview_dir(home, run_id);
    let branch = preview_branch(run_id);
    if dir.exists() {
        return reattach(runner, &dir, &branch).map(|()| branch);
    }
    new_preview(runner, repo, &dir, &branch, base_head)?;
    Ok(branch)
}

/// An existing directory may only be THIS run's preview: anything else is
/// refused with the branch it actually carries.
fn reattach(runner: &dyn GitRunner, dir: &Path, branch: &str) -> MergeResult<()> {
    let found = current_branch(runner, dir).unwrap_or_default();
    if found == branch {
        return Ok(());
    }
    Err(MergeError::Context {
        what: format!("worktree {}", dir.display()),
        reason: format!("дерево занято веткой `{found}`, а не подготовкой `{branch}`"),
    })
}

/// A fresh preview: its own branch at the baseline, in a directory of its own.
fn new_preview(
    runner: &dyn GitRunner,
    repo: &Path,
    dir: &Path,
    branch: &str,
    base_head: &str,
) -> MergeResult<()> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git_ok(runner, repo, &["worktree", "prune"]);
    // A leftover branch of an earlier directory-less run would make `-b` fail;
    // the preview is reconstructible, so it is deleted when the directory is
    // gone — the same "branch is the durable fact" rule, inverted for a tree
    // that intentionally has no history of its own.
    if has_branch(runner, repo, branch) {
        git_ok(runner, repo, &["branch", "-D", branch]);
    }
    git(
        runner,
        repo,
        &[
            "worktree",
            "add",
            dir.to_str().unwrap_or_default(),
            "-b",
            branch,
            base_head,
        ],
    )?;
    Ok(())
}

/// Remove the preview worktree of a run whose preparation failed: no
/// half-prepared tree is left behind for a human to mistake for a result.
pub fn discard_preview(
    runner: &dyn GitRunner,
    repo: &Path,
    home: &Path,
    run_id: Id,
) -> MergeResult<()> {
    let dir = preview_dir(home, run_id);
    if dir.exists() {
        git(
            runner,
            repo,
            &["worktree", "remove", "--force", &dir.display().to_string()],
        )
        .map_err(|e| e.context(format!("удаление подготовленного дерева {}", dir.display())))?;
    }
    git_ok(runner, repo, &["worktree", "prune"]);
    if has_branch(runner, repo, &preview_branch(run_id)) {
        git(runner, repo, &["branch", "-D", &preview_branch(run_id)])
            .map_err(|e| e.context("удаление ветки подготовки"))?;
    }
    Ok(())
}

/// Stage exactly the paths the case rewrote and close it with a commit that
/// NAMES the template and the branch — the trace a human reads afterwards.
/// `git add -A` is deliberately not used: a stray file outside the declared
/// scope must never ride into the commit.
pub fn commit_mechanical(
    runner: &dyn GitRunner,
    preview: &Path,
    branch: &str,
    template: &MergeTemplateDef,
    run_id: Id,
    paths: &[String],
) -> MergeResult<(String, String)> {
    let before = head_of(runner, preview)?;
    let mut add = vec!["add", "-A", "--"];
    add.extend(paths.iter().map(String::as_str));
    git(runner, preview, &add)?;
    let subject = format!("devai: merge-master: {} ({branch})", template.name);
    let body = format!(
        "template: {}\nbranch: {branch}\nrun: {run_id}\nproof: {}\nrewritten: {}",
        template.name,
        template.proof,
        paths.join(", ")
    );
    commit(runner, preview, &subject, &body)?;
    let after = head_of(runner, preview)?;
    Ok((before, after))
}

fn commit(runner: &dyn GitRunner, dir: &Path, subject: &str, body: &str) -> MergeResult<()> {
    git(
        runner,
        dir,
        &[
            "-c",
            &format!("user.name={PLATFORM_NAME}"),
            "-c",
            &format!("user.email={PLATFORM_EMAIL}"),
            "commit",
            "-q",
            "--no-gpg-sign",
            "-m",
            subject,
            "-m",
            body,
        ],
    )
    .map(|_| ())
}

/// Apply a CLEAN branch as it is: a fast-forward when the prepared state is an
/// ancestor, else an ordinary merge commit.
pub fn integrate_clean(
    runner: &dyn GitRunner,
    preview: &Path,
    probe: &Probe,
    subject: &str,
) -> MergeResult<(String, String)> {
    let before = head_of(runner, preview)?;
    let mode = if probe.fast_forward {
        "--ff-only"
    } else {
        "--no-ff"
    };
    git(
        runner,
        preview,
        &[
            "-c",
            &format!("user.name={PLATFORM_NAME}"),
            "-c",
            &format!("user.email={PLATFORM_EMAIL}"),
            "merge",
            mode,
            "--no-edit",
            "-m",
            subject,
            &probe.tip,
        ],
    )?;
    let after = head_of(runner, preview)?;
    Ok((before, after))
}

/// Start the real three-way merge for a MECHANICAL case: `--no-commit`, then
/// the conflicted path list is compared with the PROBED one. A path that
/// surfaced only now was not classified, so the merge is aborted and the caller
/// restarts the classification.
pub fn begin_mechanical(runner: &dyn GitRunner, preview: &Path, probe: &Probe) -> MergeResult<()> {
    let (code, _, stderr) = git_out(
        runner,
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
    if code != Some(1) {
        abort_merge(runner, preview)?;
        return Err(MergeError::Git {
            cmd: "git merge --no-commit".into(),
            reason: stderr.trim().to_string(),
        });
    }
    let mut actual = conflicted_paths(runner, preview)?;
    actual.sort();
    let mut expected = probe.conflicted.clone();
    expected.sort();
    if actual != expected {
        abort_merge(runner, preview)?;
        return Err(MergeError::Template {
            template: "(укладка)".into(),
            reason: format!(
                "при укладке всплыло иное столкновение: ожидалось {expected:?}, получено {actual:?} — класс ставится заново до правки"
            ),
        });
    }
    Ok(())
}

pub fn conflicted_paths(runner: &dyn GitRunner, dir: &Path) -> MergeResult<Vec<String>> {
    let out = git(runner, dir, &["diff", "--name-only", "--diff-filter=U"])?;
    Ok(out
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

pub fn abort_merge(runner: &dyn GitRunner, dir: &Path) -> MergeResult<()> {
    // `merge --abort` on a clean tree is a no-op with exit 0; a FAILED abort is
    // a fact the caller must see, not a swallowed `let _`.
    let out = runner.run(dir, &["merge", "--abort"])?;
    if out.status.success() {
        return Ok(());
    }
    let reason = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if reason.contains("MERGE_HEAD") || reason.is_empty() {
        return Ok(());
    }
    Err(MergeError::Context {
        what: "откат слияния".into(),
        reason,
    })
}

/// Restore the prepared tree exactly where it stood before a failed attempt.
pub fn reset_hard(runner: &dyn GitRunner, dir: &Path, sha: &str) -> MergeResult<()> {
    git(runner, dir, &["reset", "--hard", sha])
        .map_err(|e| e.context(format!("возврат дерева на {sha}")))?;
    git(runner, dir, &["clean", "-fd"]).map_err(|e| e.context("очистка дерева после отката"))?;
    Ok(())
}

/// No conflict markers may survive in the files a template rewrote. A path the
/// template MOVED is absent by design (the old step file was renamed and staged
/// as a deletion), so absence is not a marker; the proof of that move is the
/// template's own `prove`.
pub fn assert_no_markers(preview: &Path, paths: &[String]) -> MergeResult<()> {
    for path in paths {
        let text = match std::fs::read_to_string(preview.join(path)) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(MergeError::Io(e).context(format!("чтение {path} после правки")));
            }
        };
        if text.lines().any(|line| {
            line.starts_with("<<<<<<< ")
                || line.starts_with("||||||| ")
                || line.starts_with("=======")
                || line.starts_with(">>>>>>> ")
        }) {
            return Err(MergeError::Template {
                template: "(маркеры)".into(),
                reason: format!("в `{path}` остались маркеры столкновения"),
            });
        }
    }
    Ok(())
}

/// The human's choice among two incompatible readings (REQ-MM-06). It is not a
/// fourth class: the case stays SEMANTIC, and the operator's act is executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HumanChoice {
    /// Keep the prepared side's reading.
    Prepared,
    /// Keep the branch's reading.
    Branch,
}

impl HumanChoice {
    pub fn from_answer(answer: &str) -> Option<Self> {
        match devai_core::types::merge_choice::parse(answer) {
            Some(devai_core::types::merge_choice::PREPARED) => Some(HumanChoice::Prepared),
            Some(devai_core::types::merge_choice::BRANCH) => Some(HumanChoice::Branch),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            HumanChoice::Prepared => "prepared",
            HumanChoice::Branch => "branch",
        }
    }
}

/// Execute the operator's choice: merge the branch, keep the chosen side of
/// every conflicted path, and commit with a trace that names the answer.
pub fn resolve_by_choice(
    runner: &dyn GitRunner,
    preview: &Path,
    probe: &Probe,
    choice: HumanChoice,
    question: Id,
    answer: &str,
) -> MergeResult<(String, String)> {
    let before = head_of(runner, preview)?;
    begin_mechanical(runner, preview, probe)?;
    let flag = match choice {
        HumanChoice::Prepared => "--ours",
        HumanChoice::Branch => "--theirs",
    };
    let mut add = vec!["add", "--"];
    for path in &probe.conflicted {
        git(runner, preview, &["checkout", flag, "--", path])
            .map_err(|e| e.context(format!("выбор прочтения для {path}")))?;
        add.push(path.as_str());
    }
    git(runner, preview, &add)?;
    let subject = format!(
        "devai: merge-master: человек выбрал прочтение {} ({})",
        choice.as_str(),
        probe.tip.get(..8).unwrap_or(&probe.tip)
    );
    let body = format!(
        "choice: {}\nquestion: {question}\nanswer: {answer}\nconflicted: {}",
        choice.as_str(),
        probe.conflicted.join(", ")
    );
    commit(runner, preview, &subject, &body)?;
    let after = head_of(runner, preview)?;
    Ok((before, after))
}

/// Advance the baseline to the prepared branch — fast-forward ONLY, and only
/// in the repository whose CHECKED OUT branch is the signed one. Returns the
/// points before/after so the caller can roll back a mismatch.
pub fn fast_forward(
    runner: &dyn GitRunner,
    repo: &Path,
    base_ref: &str,
    preview_branch: &str,
) -> MergeResult<(String, String)> {
    let current = current_branch(runner, repo)?;
    if current != base_ref {
        return Err(MergeError::WrongBranch {
            current,
            expected: base_ref.to_string(),
        });
    }
    let before = base_head(runner, repo, base_ref)?;
    git(runner, repo, &["merge", "--ff-only", preview_branch])?;
    let after = head_of(runner, repo)?;
    Ok((before, after))
}

/// Is this conflicted path additive on both sides (no removal, no same-key
/// value clash)? The diagnosis names it as data; it never becomes a resolution
/// by itself. A side that could not be READ is an error the diagnosis carries,
/// not an "additive = false" answer (rel/error-handling).
pub fn is_additive(
    runner: &dyn GitRunner,
    repo: &Path,
    probe: &Probe,
    path: &str,
) -> Result<bool, String> {
    let (base, ours, theirs) = sides(runner, repo, probe, path).map_err(|e| e.to_string())?;
    Ok(super::union::union_plan(&base, &ours, &theirs).is_ok())
}

/// Every path a mechanical transform touched must live inside the template's
/// declared scope (REQ-MM-04 AC5).
pub fn outside_scope(paths: &[String], template: &MergeTemplateDef) -> Vec<String> {
    paths
        .iter()
        .filter(|path| {
            !template
                .scope
                .iter()
                .any(|glob| devai_store::config::glob_match(glob, path))
        })
        .cloned()
        .collect()
}

/// The transform itself, through the single dispatch table.
pub fn transform(
    runner: &dyn GitRunner,
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    apply_transform(runner, preview, probe, template)
}
