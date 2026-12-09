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

/// Every path with uncommitted work — a modified tracked file or an untracked
/// one — as `git status --porcelain` sees it (ignored files are not listed,
/// and `git clean -fd` does not remove them either).
///
/// A FAILED read is an error, never «clean»: this answer decides whether a
/// `reset --hard` + `clean -fd` in that tree may run, and a swallowed failure
/// would authorise an act that destroys the operator's work
/// (rel/error-context).
pub fn uncommitted_paths(runner: &dyn GitRunner, dir: &Path) -> MergeResult<Vec<String>> {
    let out = git(runner, dir, &["status", "--porcelain"])?;
    Ok(out
        .lines()
        .filter(|line| !line.trim().is_empty())
        // `XY <path>`: the two status columns and one space are not the path,
        // so the prefix is dropped BEFORE trimming — a leading space is part
        // of `--porcelain`, not padding.
        .map(|line| line.get(3..).unwrap_or(line).trim().to_string())
        .collect())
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
/// `Ok(None)` is git's OWN answer «no common ancestor» — the caller stops the
/// row instead of guessing (ratified Q5: «ветка недоступна» with a diagnosis).
/// A failed command is an ERROR: «no common history» must never stand for
/// «git could not answer» (rl/error-handling).
pub fn start_point(
    runner: &dyn GitRunner,
    repo: &Path,
    branch: &str,
    base: &str,
) -> MergeResult<Option<String>> {
    let (code, stdout, stderr) = git_out(runner, repo, &["merge-base", base, branch])?;
    let found = stdout.trim();
    match code {
        Some(0) if !found.is_empty() => Ok(Some(found.to_string())),
        // Exit 1 with no output is the documented «unrelated histories».
        Some(1) if found.is_empty() => Ok(None),
        _ => Err(MergeError::Git {
            cmd: format!("git merge-base {base} {branch}"),
            reason: stderr.trim().to_string(),
        }),
    }
}

/// One side's file content. A path that does not exist on one side is an EMPTY
/// side, not a failure: both sides of an addition are legitimate three-way
/// inputs. A READ that failed is a failure, not an empty side — the two are
/// told apart by asking the object database whether the path is there at all
/// (rel/error-handling).
pub(crate) fn read_side(
    runner: &dyn GitRunner,
    repo: &Path,
    rev: &str,
    path: &str,
) -> MergeResult<String> {
    let object = format!("{rev}:{path}");
    let (code, stdout, stderr) = git_out(runner, repo, &["show", &object])?;
    if code == Some(0) {
        return Ok(stdout);
    }
    let reason = stderr.trim().to_string();
    if object_state(runner, repo, rev, path) == ObjectState::Absent {
        return Ok(String::new());
    }
    Err(MergeError::Git {
        cmd: format!("git show {object}"),
        reason: if reason.is_empty() {
            "сторона не прочитана".into()
        } else {
            reason
        },
    })
}

/// What the object database says about `rev:path` — the distinction a failed
/// `show` cannot carry by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectState {
    /// The path exists at that revision, so a failed read is a real failure.
    Present,
    /// The path is genuinely not part of that revision (a legitimate empty side).
    Absent,
    /// The revision itself does not resolve — never reported as "no file".
    Unknown,
}

fn object_state(runner: &dyn GitRunner, repo: &Path, rev: &str, path: &str) -> ObjectState {
    if !git_ok(
        runner,
        repo,
        &["cat-file", "-e", &format!("{rev}^{{commit}}")],
    ) {
        return ObjectState::Unknown;
    }
    if git_ok(runner, repo, &["cat-file", "-e", &format!("{rev}:{path}")]) {
        ObjectState::Present
    } else {
        ObjectState::Absent
    }
}

/// The three sides of one conflicted path: base, prepared, incoming. ONE
/// implementation for every template (mt/dry): each side is read through
/// [`read_side`], so absence and failure mean the same everywhere.
pub(crate) fn sides(
    runner: &dyn GitRunner,
    repo: &Path,
    probe: &super::Probe,
    path: &str,
) -> MergeResult<(String, String, String)> {
    Ok((
        read_side(runner, repo, &probe.base, path)?,
        read_side(runner, repo, &probe.into, path)?,
        read_side(runner, repo, &probe.tip, path)?,
    ))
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
