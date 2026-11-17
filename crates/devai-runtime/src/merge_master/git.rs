//! The git seam: ONE trait every mechanic goes through.
//!
//! Production uses [`GitRepo`]; tests replay output. No function in this module
//! reaches for `Command` itself, so the merge logic has exactly one boundary
//! with the operating system and it can be substituted (ts/di-seams).

use std::io;
use std::path::Path;
use std::process::{Command, Output};

use super::{MergeError, MergeResult};

/// Runs one git command in `dir` and returns its raw output.
pub trait GitRunner: Send + Sync {
    fn run(&self, dir: &Path, args: &[&str]) -> io::Result<Output>;
}

/// The real repository: the only implementation that spawns a process.
pub struct GitRepo;

impl GitRunner for GitRepo {
    fn run(&self, dir: &Path, args: &[&str]) -> io::Result<Output> {
        Command::new("git").args(args).current_dir(dir).output()
    }
}

/// A git command whose NON-ZERO exit is already an error.
pub fn git(runner: &dyn GitRunner, dir: &Path, args: &[&str]) -> MergeResult<String> {
    let out = runner.run(dir, args)?;
    if !out.status.success() {
        return Err(MergeError::Git {
            cmd: format!("git {}", args.join(" ")),
            reason: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// The exit code plus both streams — for commands whose NON-ZERO exit is a
/// meaningful answer (merge-tree conflict, a failing generator).
pub fn git_out(
    runner: &dyn GitRunner,
    dir: &Path,
    args: &[&str],
) -> MergeResult<(Option<i32>, String, String)> {
    let out = runner.run(dir, args)?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    ))
}

pub fn git_ok(runner: &dyn GitRunner, dir: &Path, args: &[&str]) -> bool {
    runner.run(dir, args).is_ok_and(|out| out.status.success())
}

pub fn head_of(runner: &dyn GitRunner, dir: &Path) -> MergeResult<String> {
    git(runner, dir, &["rev-parse", "HEAD"])
}

pub fn current_branch(runner: &dyn GitRunner, dir: &Path) -> MergeResult<String> {
    let branch = git(runner, dir, &["branch", "--show-current"])?;
    if branch.is_empty() {
        return Err(MergeError::Git {
            cmd: "git branch --show-current".into(),
            reason: "репозиторий не на ветке (detached HEAD) — вливать некуда".into(),
        });
    }
    Ok(branch)
}

pub fn is_git_repo(runner: &dyn GitRunner, dir: &Path) -> bool {
    git_ok(runner, dir, &["rev-parse", "--git-dir"])
}

pub fn has_branch(runner: &dyn GitRunner, repo: &Path, branch: &str) -> bool {
    git_ok(
        runner,
        repo,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
}

pub fn branch_tip(runner: &dyn GitRunner, repo: &Path, branch: &str) -> MergeResult<String> {
    git(
        runner,
        repo,
        &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
    )
    .map_err(|_| MergeError::BranchUnavailable(branch.to_string()))
}

/// The point a branch started from, in the CURRENT baseline: the merge base.
/// `None` when the histories are unrelated — the caller stops the row instead
/// of guessing (ratified Q5: «ветка недоступна» with a diagnosis).
pub fn start_point(
    runner: &dyn GitRunner,
    repo: &Path,
    branch: &str,
    base: &str,
) -> Option<String> {
    git(runner, repo, &["merge-base", base, branch])
        .ok()
        .filter(|s| !s.is_empty())
}

/// One side's file content. A path that does not exist on one side is an EMPTY
/// side, not a failure: both sides of an addition are legitimate three-way
/// inputs.
pub(crate) fn read_side(runner: &dyn GitRunner, repo: &Path, rev: &str, path: &str) -> String {
    match git_out(runner, repo, &["show", &format!("{rev}:{path}")]) {
        Ok((Some(0), stdout, _)) => stdout,
        _ => String::new(),
    }
}

/// The three sides of one conflicted path: base, prepared, incoming.
pub(crate) fn sides(
    runner: &dyn GitRunner,
    repo: &Path,
    probe: &super::Probe,
    path: &str,
) -> (String, String, String) {
    (
        read_side(runner, repo, &probe.base, path),
        read_side(runner, repo, &probe.into, path),
        read_side(runner, repo, &probe.tip, path),
    )
}

/// Every path whose content differs from HEAD in the worktree, including
/// untracked ones. The caller uses it to prove a transform stayed inside its
/// declared scope.
pub fn worktree_changes(runner: &dyn GitRunner, dir: &Path) -> MergeResult<Vec<String>> {
    let out = git(
        runner,
        dir,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    Ok(out
        .lines()
        .filter_map(|line| {
            if line.len() < 4 {
                return None;
            }
            let path = line[3..].trim();
            Some(
                path.rsplit(" -> ")
                    .next()
                    .unwrap_or(path)
                    .trim_matches('"')
                    .to_string(),
            )
        })
        .filter(|p| !p.is_empty())
        .collect())
}

/// The CURRENT point of the baseline ref.
pub fn base_head(runner: &dyn GitRunner, repo: &Path, base_ref: &str) -> MergeResult<String> {
    git(
        runner,
        repo,
        &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
    )
}

/// One side's readable diff of a path, bounded: the diagnosis is read by a
/// human, not piped into another tool. A failure names the cause instead of
/// turning into an empty diff (rel/error-context).
pub fn diff_between(
    runner: &dyn GitRunner,
    repo: &Path,
    from: &str,
    to: &str,
    path: &str,
) -> MergeResult<String> {
    git(
        runner,
        repo,
        &["diff", &format!("{from}..{to}"), "--", path],
    )
    .map(|text| text.chars().take(super::DIFF_READ_LIMIT).collect())
    .map_err(|e| e.context(format!("diff {path}")))
}
