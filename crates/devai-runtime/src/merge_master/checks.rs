//! The declared readiness checks of a prepared set (REQ-MM-03 AC5).
//!
//! A failed check is DATA (the report names it), never an exception that hides
//! the rest: the caller decides what a red gate means for the queue.

use std::path::Path;
use std::process::Command;

use devai_core::types::MergeCheckOutcome;
use devai_store::config::MergeCheckDef;

/// How much of a check's output the report keeps: enough for the sentence a
/// human reads, not a build log.
pub const CHECK_TAIL_LIMIT: usize = 2000;

pub fn run_checks(preview: &Path, checks: &[MergeCheckDef]) -> Vec<MergeCheckOutcome> {
    checks.iter().map(|check| run_one(preview, check)).collect()
}

fn run_one(preview: &Path, check: &MergeCheckDef) -> MergeCheckOutcome {
    let out = Command::new("sh")
        .arg("-c")
        .arg(&check.command)
        .current_dir(preview)
        .output();
    match out {
        Ok(out) => MergeCheckOutcome {
            name: check.name.clone(),
            command: check.command.clone(),
            ok: out.status.success(),
            exit_code: out.status.code(),
            tail: tail_of(&out.stdout, &out.stderr),
        },
        Err(e) => MergeCheckOutcome {
            name: check.name.clone(),
            command: check.command.clone(),
            ok: false,
            exit_code: None,
            tail: e.to_string(),
        },
    }
}

/// stdout and stderr as one readable tail, bounded once.
fn tail_of(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(stdout).trim_end().to_string();
    let err = String::from_utf8_lossy(stderr).trim_end().to_string();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err);
    }
    text.chars().take(CHECK_TAIL_LIMIT).collect()
}
