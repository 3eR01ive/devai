//! The merge master (task 01a1a40a): ordering, non-destructive classification
//! and the three declared mechanical resolutions.
//!
//! This module is REPOSITORY MECHANICS ONLY — no workflow state, no decisions,
//! no judgment about meaning. It answers three questions for the API plane,
//! each from real repository data:
//!
//! * in which order do the accepted branches go in (the dependency graph, with
//!   acceptance time as the tie-break; a cycle is stated, never guessed);
//! * what does one branch do to the CUMULATIVE prepared state — a clean
//!   integration, a collapsed rank, an additive dictionary, a drifted snapshot,
//!   or something only a human may decide;
//! * for the declared templates, what exactly is the rewritten result and what
//!   proves it.
//!
//! Two seams keep this testable without a mock of the whole domain:
//!
//! * [`GitRunner`] is the ONE place git is executed. Production passes
//!   [`GitRepo`]; a test passes a runner that replays recorded output, so the
//!   ordering/classification/rewrite logic is exercised without a repository.
//! * the declared template vocabulary lives in [`templates`] as two enums —
//!   ONE edit site per new marker or transform, read by the loader's
//!   validation instead of a second copy in the store.
//!
//! Everything below is non-destructive by construction: probing is
//! `git merge-tree` (no index, no working tree), and every edit happens in the
//! run's OWN preview worktree. The baseline is never addressed here.

mod checks;
mod explain;
mod git;
mod integrate;
mod order;
mod renumber;
mod snapshot;
mod templates;
mod union;

#[cfg(test)]
mod tests;

pub use checks::{CHECK_TAIL_LIMIT, run_checks};
pub use explain::{
    DIFF_READ_LIMIT, explain_clean, explain_mechanical, explain_resolved, explain_semantic,
};
pub use git::{
    GitRepo, GitRunner, base_head, branch_tip, current_branch, diff_between, has_branch, head_of,
    is_git_repo, start_point, uncommitted_paths, worktree_changes,
};
pub use integrate::{
    Class, HumanChoice, Probe, abort_merge, assert_no_markers, begin_mechanical, classify,
    commit_mechanical, conflicted_paths, create_preview, discard_preview, fast_forward,
    integrate_clean, is_additive, outside_scope, preview_branch, preview_dir, probe, reset_hard,
    resolve_by_choice, transform,
};
pub use order::{Candidate, Cycle, Edge, OrderedRow, order};
pub use templates::validate_declared;

/// Branch namespace of a prepared set: one branch per run, under `merge/`.
pub const PREVIEW_BRANCH_PREFIX: &str = "merge/preview";

/// How many times one case may be re-classified after placement surfaced a
/// different collision than the probe: a second surprise is not a template's
/// business any more (REQ-MM-02 AC3).
pub const MAX_RECLASSIFICATIONS: u32 = 1;

/// Commit identity the platform stamps its own merge commits with — the same
/// clearly-platform address the writing stage uses (`worktree.rs`), passed via
/// `git -c`, never written into config.
pub(crate) const PLATFORM_NAME: &str = "devai-platform";
pub(crate) const PLATFORM_EMAIL: &str = "devai@platform.local";

#[derive(Debug, thiserror::Error)]
pub enum MergeError {
    #[error("git {cmd}: {reason}")]
    Git { cmd: String, reason: String },
    #[error(
        "ветка `{0}` недоступна: её нет в репозитории или у неё нет общей истории с подготовленным набором"
    )]
    BranchUnavailable(String),
    #[error("шаблон `{template}` не применим к этому столкновению: {reason}")]
    Template { template: String, reason: String },
    #[error("проверка `{name}` не прошла: {reason}")]
    Check { name: String, reason: String },
    /// A step refused with a sentence a human reads; the cause is never lost
    /// behind a generic failure (rel/error-context).
    #[error("{what}: {reason}")]
    Context { what: String, reason: String },
    /// The repository is not where the act must happen (a different branch is
    /// checked out): the fast-forward would move the wrong ref.
    #[error("репозиторий на ветке `{current}`, а вливать нужно в `{expected}`")]
    WrongBranch { current: String, expected: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type MergeResult<T> = Result<T, MergeError>;

impl MergeError {
    /// Attach WHAT was being attempted; the cause travels unchanged.
    pub fn context(self, what: impl Into<String>) -> Self {
        MergeError::Context {
            what: what.into(),
            reason: self.to_string(),
        }
    }
}
