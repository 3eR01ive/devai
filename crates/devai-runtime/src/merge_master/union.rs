//! Template 2: additive dictionaries (REQ-MM-04 AC3).
//!
//! "Additive" is a PROOF, not a guess: every key the base had must still be
//! there with the SAME value on both sides, every new key must come from one
//! side only, and both sides must agree when they add the same key. A changed
//! value, a removal or an edit outside the entries is a meaning choice — the
//! case becomes semantic instead of being "unioned" into a duplicate key.
//!
//! An entry is a BLOCK: the key line plus the lines that belong to it (a nested
//! record). The block is copied with its original lines, so the indentation of
//! a nested record survives the union.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use devai_store::config::MergeTemplateDef;

use super::git::{GitRunner, read_side};
use super::{MergeError, MergeResult, Probe};

/// One key block of a dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    key: String,
    /// The block exactly as it stands in the file, indentation included.
    raw: String,
}

impl Entry {
    /// The block's meaning: lines trimmed, indentation dropped.
    fn value(&self) -> String {
        self.raw
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The key of a keyed line, ignoring comments and structure.
fn key_of(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.starts_with("/*")
        || trimmed.starts_with('*')
    {
        return None;
    }
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        let quote = trimmed.chars().next()?;
        let rest = &trimmed[1..];
        let end = rest.find(quote)?;
        return Some(rest[..end].to_string());
    }
    let key: String = trimmed
        .chars()
        .take_while(|c| *c != ':' && *c != '=' && !c.is_whitespace() && *c != '"')
        .collect();
    if key.is_empty() { None } else { Some(key) }
}

/// A parsed dictionary: its key blocks and the structure around them.
#[derive(Debug, Default)]
struct Doc {
    entries: BTreeMap<String, Entry>,
    /// Comments, braces and blank lines, trimmed, in order.
    structure: Vec<String>,
    /// A key block that repeats a key inside one file.
    duplicate: Option<String>,
}

fn parse(text: &str) -> Doc {
    let base_indent = text
        .lines()
        .filter(|line| key_of(line).is_some())
        .map(indent_of)
        .min()
        .unwrap_or(0);
    let mut doc = Doc::default();
    let mut current: Option<Entry> = None;
    let mut keys: BTreeMap<String, ()> = BTreeMap::new();
    for line in text.lines() {
        let starts_block = indent_of(line) == base_indent && key_of(line).is_some();
        if starts_block {
            flush(current.take(), &mut doc, &mut keys);
            current = key_of(line).map(|key| Entry {
                key,
                raw: line.to_string(),
            });
            continue;
        }
        match current.as_mut() {
            Some(entry) => {
                entry.raw.push('\n');
                entry.raw.push_str(line);
            }
            None => {
                let trimmed = line.trim();
                if !trimmed.is_empty() {
                    doc.structure.push(trimmed.to_string());
                }
            }
        }
    }
    flush(current.take(), &mut doc, &mut keys);
    doc
}

fn flush(entry: Option<Entry>, doc: &mut Doc, keys: &mut BTreeMap<String, ()>) {
    let Some(mut entry) = entry else {
        return;
    };
    entry.raw = entry.raw.trim_end().to_string();
    if keys.insert(entry.key.clone(), ()).is_some() {
        doc.duplicate = Some(entry.key.clone());
    }
    doc.entries.entry(entry.key.clone()).or_insert(entry);
}

#[derive(Debug, Default)]
pub(crate) struct UnionPlan {
    /// Blocks the incoming side adds and the prepared side does not have.
    pub(crate) added_theirs: Vec<Entry>,
    /// Blocks present on both sides with the same meaning — kept once.
    pub(crate) shared: usize,
}

fn template_error(template: &MergeTemplateDef, reason: impl Into<String>) -> MergeError {
    MergeError::Template {
        template: template.name.clone(),
        reason: reason.into(),
    }
}

/// The additive proof, run BEFORE anything is written.
pub(crate) fn union_plan(base: &str, ours: &str, theirs: &str) -> Result<UnionPlan, String> {
    let base = parse(base);
    let ours = parse(ours);
    let theirs = parse(theirs);
    prove_side("подготовленного набора", &base, &ours)?;
    prove_side("ветки", &base, &theirs)?;
    let base_keys: BTreeSet<&String> = base.entries.keys().collect();
    let ours_added = new_entries(&base_keys, &ours);
    let theirs_added = new_entries(&base_keys, &theirs);
    let mut plan = UnionPlan::default();
    for (key, entry) in &theirs_added {
        match ours_added.get(key) {
            Some(same) if same.value() == entry.value() => plan.shared += 1,
            Some(_) => {
                return Err(format!(
                    "ключ `{key}` добавлен обеими сторонами с разным значением — это выбор смысла"
                ));
            }
            None => plan.added_theirs.push((*entry).clone()),
        }
    }
    Ok(plan)
}

/// One side against the base: no repeated key, the same structure, and every
/// base entry present with the SAME meaning. Anything else is not additive.
fn prove_side(side: &str, base: &Doc, doc: &Doc) -> Result<(), String> {
    if let Some(key) = &doc.duplicate {
        return Err(format!(
            "в «{side}» ключ `{key}` повторяется — это не аддитивная правка"
        ));
    }
    if doc.structure != base.structure {
        return Err("правится не только запись словаря — это смысловое изменение".into());
    }
    for (key, entry) in &base.entries {
        let Some(found) = doc.entries.get(key) else {
            return Err(format!(
                "сторона «{side}» удаляет запись `{key}` — это не аддитивное столкновение"
            ));
        };
        if found.value() != entry.value() {
            return Err(format!(
                "запись `{key}` изменена в «{side}» — это выбор смысла, а не добавление"
            ));
        }
    }
    Ok(())
}

/// The blocks a side adds beyond the base's keys.
fn new_entries<'a>(base_keys: &BTreeSet<&String>, doc: &'a Doc) -> BTreeMap<&'a String, &'a Entry> {
    doc.entries
        .iter()
        .filter(|(key, _)| !base_keys.contains(*key))
        .collect()
}

/// Both sides' new blocks, appended after the prepared side's last entry, order
/// fixed by the key so two runs write the same bytes.
pub(crate) fn union_text(ours: &str, plan: &UnionPlan) -> String {
    let mut out = ours.to_string();
    let mut added: Vec<&Entry> = plan.added_theirs.iter().collect();
    added.sort_by(|a, b| a.key.cmp(&b.key));
    for entry in added {
        out = append_before_trailer(&out, &entry.raw);
    }
    out
}

/// Deterministic placement: a dictionary's closing line (`};`, `]`, `}`) stays
/// last; when there is none the block is appended. This is structure, not a
/// guess about the author's intent.
fn append_before_trailer(text: &str, block: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut trailer: Vec<String> = Vec::new();
    while let Some(last) = lines.last().cloned() {
        let trimmed = last.trim();
        if trimmed.is_empty()
            || trimmed == "};"
            || trimmed == "]"
            || trimmed == "}"
            || trimmed == ");"
        {
            lines.pop();
            trailer.push(last);
        } else {
            break;
        }
    }
    lines.extend(block.lines().map(str::to_string));
    let mut out = lines.join("\n");
    out.push('\n');
    for tail in trailer.into_iter().rev() {
        out.push_str(&tail);
        out.push('\n');
    }
    out
}

fn sides(
    runner: &dyn GitRunner,
    repo: &Path,
    probe: &Probe,
    path: &str,
) -> (String, String, String) {
    (
        read_side(runner, repo, &probe.base, path),
        read_side(runner, repo, &probe.into, path),
        read_side(runner, repo, &probe.tip, path),
    )
}

pub(crate) fn detect(
    runner: &dyn GitRunner,
    repo: &Path,
    probe: &Probe,
    _template: &MergeTemplateDef,
) -> Result<(), String> {
    let mut additions = 0usize;
    for path in &probe.conflicted {
        let (base, ours, theirs) = sides(runner, repo, probe, path);
        let plan = union_plan(&base, &ours, &theirs)?;
        additions += plan.added_theirs.len();
    }
    if additions == 0 {
        return Err("ни одна сторона не добавляет записей — объединение тут ни при чём".into());
    }
    Ok(())
}

pub(crate) fn resolve(
    runner: &dyn GitRunner,
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    let mut written = Vec::new();
    for path in &probe.conflicted {
        let (base, ours, theirs) = sides(runner, preview, probe, path);
        let plan =
            union_plan(&base, &ours, &theirs).map_err(|reason| template_error(template, reason))?;
        let out = union_text(&ours, &plan);
        std::fs::write(preview.join(path), out.as_bytes())
            .map_err(|e| MergeError::Io(e).context(format!("запись {path}")))?;
        written.push(path.clone());
    }
    Ok(written)
}
