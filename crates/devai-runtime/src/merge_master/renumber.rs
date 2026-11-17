//! Template 1: a migration step whose rank is already taken (REQ-MM-04 AC1/2).
//!
//! Only the rank and its derivations move (the step file's number, the
//! manifest record). The prepared side's bytes stay exactly as they were; the
//! result is re-parsed and proven before the case is called resolved.

use std::collections::BTreeSet;
use std::path::Path;

use devai_store::config::MergeTemplateDef;

use super::git::{GitRunner, read_side, sides};
use super::{MergeError, MergeResult, Probe};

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
        Some((dir, rest.to_string()))
    } else {
        None
    }
}

fn template_error(template: &MergeTemplateDef, reason: impl Into<String>) -> MergeError {
    MergeError::Template {
        template: template.name.clone(),
        reason: reason.into(),
    }
}

fn manifest_parameter(template: &MergeTemplateDef) -> MergeResult<String> {
    template
        .parameters
        .get("manifest")
        .cloned()
        .ok_or_else(|| template_error(template, "параметр `manifest` не объявлен"))
}

/// The three parsed manifests of the collision.
struct Sides {
    base: Vec<Rung>,
    ours: Vec<Rung>,
    theirs: Vec<Rung>,
}

fn read_sides(
    runner: &dyn GitRunner,
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
    manifest: &str,
) -> MergeResult<Sides> {
    // The PREPARED side is read from the commit, never from the working file:
    // at this point git has already written conflict markers into the
    // worktree, and those markers are not a manifest. The three sides come
    // through the ONE reader every template shares (mt/dry), so «a side that
    // does not exist» and «a side that could not be read» mean the same here
    // as in the union and in the diagnosis (rel/error-handling).
    let (base, ours, theirs) = sides(runner, preview, probe, manifest)?;
    let rungs =
        |text: &str| manifest_rungs(text).map_err(|reason| template_error(template, reason));
    Ok(Sides {
        base: rungs(&base)?,
        ours: rungs(&ours)?,
        theirs: rungs(&theirs)?,
    })
}

/// Does the marker hold: the branch adds a step whose rank is already taken by
/// the prepared set?
pub(crate) fn detect(
    runner: &dyn GitRunner,
    repo: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> Result<(), String> {
    let manifest = manifest_parameter(template).map_err(|e| e.to_string())?;
    let sides = read_sides(runner, repo, probe, template, &manifest).map_err(|e| e.to_string())?;
    let base_ids: BTreeSet<&String> = sides.base.iter().map(|r| &r.id).collect();
    let ours_ranks: BTreeSet<i64> = sides.ours.iter().map(|r| r.from).collect();
    let collides = sides
        .theirs
        .iter()
        .filter(|r| !base_ids.contains(&r.id))
        .any(|r| ours_ranks.contains(&r.from) || ours_ranks.contains(&r.to));
    if collides {
        Ok(())
    } else {
        Err("в перечне миграций нет добавленной ступени, чей номер уже занят подготовленным набором"
            .into())
    }
}

/// One rung the renumbering moved: the object and the paths it produced.
struct Renamed {
    old: String,
    new: String,
}

fn moved_rungs(ours: &[Rung], theirs: &[Rung], base: &[Rung]) -> (Vec<Rung>, Vec<Renamed>) {
    let base_ids: BTreeSet<&String> = base.iter().map(|r| &r.id).collect();
    // The next free step is `max(from) + 1`: the ladder's `from` values are the
    // ranks that are taken, and a step's file/manifest prefix is the `to` value
    // it produces (the repository's own naming, `016_execution_usage.sql`).
    let mut next_rank = ours.iter().map(|r| r.from).max().unwrap_or(1) + 1;
    let mut added = Vec::new();
    let mut renamed = Vec::new();
    for rung in theirs.iter().filter(|r| !base_ids.contains(&r.id)) {
        // «Свободная ступень берётся из текущего подготовленного набора»: the
        // next rank derives from the prepared manifest, never from the branch's
        // own (parallel) numbering.
        let mut moved = rung.clone();
        moved.from = next_rank;
        moved.to = next_rank + 1;
        next_rank += 1;
        if let Some((dir, rest)) = split_rank(&rung.script) {
            moved.script = format!("{dir}{:03}_{rest}", moved.to);
            renamed.push(Renamed {
                old: rung.script.clone(),
                new: moved.script.clone(),
            });
        }
        if let Some((_prefix, rest)) = split_rank(&rung.id) {
            moved.id = format!("{:03}_{rest}", moved.to);
        }
        added.push(moved);
    }
    (added, renamed)
}

/// Write the step files the renumbering produced and remove the old ones — a
/// leftover old-numbered file would keep two steps with one body.
fn write_steps(
    runner: &dyn GitRunner,
    preview: &Path,
    probe: &Probe,
    renamed: &[Renamed],
) -> MergeResult<Vec<String>> {
    let mut written = Vec::new();
    for rename in renamed {
        let content = read_side(runner, preview, &probe.tip, &rename.old)
            .map_err(|e| e.context(format!("чтение ступени {}", rename.old)))?;
        let target = preview.join(&rename.new);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, content.as_bytes()).map_err(|e| {
            MergeError::Io(e).context(format!("запись перенумерованной ступени {}", rename.new))
        })?;
        if rename.old != rename.new {
            match std::fs::remove_file(preview.join(&rename.old)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(
                        MergeError::Io(e).context(format!("удаление старого файла {}", rename.old))
                    );
                }
            }
            written.push(rename.old.clone());
        }
        written.push(rename.new.clone());
    }
    Ok(written)
}

/// The declared proof: both steps kept, ranks continuous and unique, the
/// prepared rungs untouched byte for byte, every added script present.
fn prove(
    preview: &Path,
    template: &MergeTemplateDef,
    ours: &[Rung],
    added: &[Rung],
    merged: &str,
) -> MergeResult<()> {
    let check = manifest_rungs(merged).map_err(|reason| template_error(template, reason))?;
    prove_ladder(template, ours, &check)?;
    prove_added(preview, template, added, &check)
}

/// The ladder itself: continuous, unique, and the prepared rungs untouched
/// byte for byte.
fn prove_ladder(template: &MergeTemplateDef, ours: &[Rung], check: &[Rung]) -> MergeResult<()> {
    let mut ranks: Vec<i64> = check.iter().map(|r| r.from).collect();
    ranks.sort_unstable();
    let continuous = ranks.windows(2).all(|w| w[1] == w[0] + 1);
    let unique = check.iter().map(|r| r.from).collect::<BTreeSet<_>>().len() == check.len();
    if !continuous || !unique {
        return Err(template_error(
            template,
            "после перенумерации номера ступеней не непрерывны или повторяются",
        ));
    }
    if !ours.iter().all(|r| {
        check
            .iter()
            .any(|c| c.id == r.id && c.from == r.from && c.to == r.to && c.script == r.script)
    }) {
        return Err(template_error(
            template,
            "перенумерация задела чужую (уже подготовленную) ступень",
        ));
    }
    Ok(())
}

/// Every moved rung exists on disk AND in the rewritten manifest — the proof
/// that the rename and the record agree.
fn prove_added(
    preview: &Path,
    template: &MergeTemplateDef,
    added: &[Rung],
    check: &[Rung],
) -> MergeResult<()> {
    for rung in added {
        if !preview.join(&rung.script).exists() {
            return Err(template_error(
                template,
                format!("ступень `{}` не имеет файла `{}`", rung.id, rung.script),
            ));
        }
        if !check.iter().any(|c| c.id == rung.id && c.from == rung.from) {
            return Err(template_error(
                template,
                format!("ступень `{}` не попала в перечень", rung.id),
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
    let manifest = manifest_parameter(template)?;
    let sides = read_sides(runner, preview, probe, template, &manifest)?;
    let (added, renamed) = moved_rungs(&sides.ours, &sides.theirs, &sides.base);
    if added.is_empty() {
        return Err(template_error(
            template,
            "в ветке нет добавленной ступени, которую можно перенумеровать",
        ));
    }
    let ours_text = read_side(runner, preview, &probe.into, &manifest)
        .map_err(|e| e.context(format!("чтение {manifest}")))?;
    let merged =
        insert_rungs(&ours_text, &added).map_err(|reason| template_error(template, reason))?;
    std::fs::write(preview.join(&manifest), merged.as_bytes())
        .map_err(|e| MergeError::Io(e).context(format!("запись {manifest}")))?;
    let mut written = vec![manifest.clone()];
    written.extend(write_steps(runner, preview, probe, &renamed)?);
    prove(preview, template, &sides.ours, &added, &merged)?;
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
            .map(|line| format!("    {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        text.push_str(",\n");
        text.push_str(&indented);
    }
    text.push_str("\n  ");
    text.push_str(tail);
    Ok(text)
}
