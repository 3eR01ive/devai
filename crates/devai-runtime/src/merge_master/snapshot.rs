//! Template 3: a drifted snapshot (REQ-MM-04 AC4/5).
//!
//! The snapshot is rebuilt by the project's OWN declared generator, never by
//! hand. Three facts are proven before the case is called resolved: the
//! generator succeeded, it stayed inside the template's declared scope, and a
//! second run produced the same bytes (a non-deterministic generator refuses
//! instead of writing a fresh guess).

use std::path::Path;
use std::process::Command;

use devai_store::config::MergeTemplateDef;
use sha2::Digest;

use super::git::{GitRunner, worktree_changes};
use super::{MergeError, MergeResult, Probe};

fn template_error(template: &MergeTemplateDef, reason: impl Into<String>) -> MergeError {
    MergeError::Template {
        template: template.name.clone(),
        reason: reason.into(),
    }
}

fn command_of(template: &MergeTemplateDef) -> Result<String, String> {
    template
        .parameters
        .get("command")
        .map(|command| command.trim().to_string())
        .filter(|command| !command.is_empty())
        .ok_or_else(|| "генератор снимка не объявлен".to_string())
}

/// The marker holds when the generator is declared. Whether it SUCCEEDS is a
/// transform-time fact: a failing generator refuses, it never guesses.
pub(crate) fn detect(template: &MergeTemplateDef) -> Result<(), String> {
    command_of(template).map(|_| ())
}

fn run_generator(command: &str, template: &MergeTemplateDef, preview: &Path) -> MergeResult<()> {
    let out = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(preview)
        .output()?;
    if out.status.success() {
        return Ok(());
    }
    Err(template_error(
        template,
        format!(
            "генератор снимка завершился с ошибкой: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
    ))
}

fn hashes(
    preview: &Path,
    paths: &[String],
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    paths
        .iter()
        .map(|path| {
            let bytes = std::fs::read(preview.join(path)).map_err(|e| {
                template_error(
                    template,
                    format!("снимок `{path}` не прочитан после генератора: {e}"),
                )
            })?;
            Ok(format!("{:x}", sha2::Sha256::digest(&bytes)))
        })
        .collect()
}

/// Paths the generator touched that its scope does not cover — a template may
/// rewrite ONLY what it declared.
fn outside_scope(
    changed: &[String],
    template: &MergeTemplateDef,
    before: &[String],
) -> Vec<String> {
    changed
        .iter()
        .filter(|path| !before.contains(path))
        .filter(|path| {
            !template
                .scope
                .iter()
                .any(|glob| devai_store::config::glob_match(glob, path))
        })
        .cloned()
        .collect()
}

fn assert_regenerated(
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<()> {
    for path in &probe.conflicted {
        let text = std::fs::read_to_string(preview.join(path)).map_err(|e| {
            template_error(
                template,
                format!("снимок `{path}` не прочитан после генератора: {e}"),
            )
        })?;
        if text
            .lines()
            .any(|line| line.starts_with("<<<<<<< ") || line.starts_with(">>>>>>> "))
        {
            return Err(template_error(
                template,
                format!("генератор не пересобрал `{path}`: в файле остались маркеры"),
            ));
        }
    }
    Ok(())
}

pub(crate) fn resolve(
    runner: &dyn GitRunner,
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    let command = command_of(template).map_err(|reason| template_error(template, reason))?;
    let before = worktree_changes(runner, preview)?;
    run_generator(&command, template, preview)?;
    let after = worktree_changes(runner, preview)?;
    let outside = outside_scope(&after, template, &before);
    if !outside.is_empty() {
        return Err(template_error(
            template,
            format!(
                "генератор написал вне объявленной области: {}",
                outside.join(", ")
            ),
        ));
    }
    assert_regenerated(preview, probe, template)?;
    let first = hashes(preview, &probe.conflicted, template)?;
    run_generator(&command, template, preview)?;
    let second = hashes(preview, &probe.conflicted, template)?;
    if first != second {
        return Err(template_error(
            template,
            "генератор снимка недетерминирован — повторный прогон меняет файл",
        ));
    }
    Ok(probe.conflicted.clone())
}
