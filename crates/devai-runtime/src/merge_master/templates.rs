//! The declared mechanical vocabulary (REQ-MM-04/05): what a template may
//! recognise and what it may rewrite.
//!
//! The vocabulary is TWO enums, and each new marker or transform is ONE edit
//! site here — the loader's validation reads these enums, so there is no
//! second copy of the names in the store (mt/change-isolation). The heavy
//! lifting of each transform lives in its own module (`renumber`, `union`,
//! `snapshot`) and is reached through the enum.

use std::path::Path;

use devai_store::config::{MergeTemplateDef, MergeTemplates};

use super::git::GitRunner;
use super::{MergeError, MergeResult, Probe, renumber, snapshot, union};

/// What kind of collision a template claims to recognise. There is no
/// "unknown" marker: a name outside this enum fails the run's declaration
/// check loudly, before any probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Marker {
    CollidingRank,
    AdditiveEntries,
    SnapshotDrift,
}

impl Marker {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "colliding_rank" => Some(Marker::CollidingRank),
            "additive_entries" => Some(Marker::AdditiveEntries),
            "snapshot_drift" => Some(Marker::SnapshotDrift),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Marker::CollidingRank => "colliding_rank",
            Marker::AdditiveEntries => "additive_entries",
            Marker::SnapshotDrift => "snapshot_drift",
        }
    }

    /// The declared names, in the order a human reads refusals.
    pub(crate) fn all() -> Vec<&'static str> {
        vec![
            Marker::CollidingRank.name(),
            Marker::AdditiveEntries.name(),
            Marker::SnapshotDrift.name(),
        ]
    }

    /// A transform may only rewrite what its marker detected: a mismatched
    /// pair is a declaration error, not a silent second interpretation.
    pub(crate) fn accepts(self, transform: Transform) -> bool {
        matches!(
            (self, transform),
            (Marker::CollidingRank, Transform::RenumberManifestStep)
                | (Marker::AdditiveEntries, Transform::UnionAddedEntries)
                | (Marker::SnapshotDrift, Transform::RegenerateDeclared)
        )
    }

    /// Does the marker actually hold for this probe? No transform runs here:
    /// detection reads the three sides and says yes/no.
    fn detect(
        self,
        runner: &dyn GitRunner,
        repo: &Path,
        probe: &Probe,
        template: &MergeTemplateDef,
    ) -> Result<(), String> {
        match self {
            Marker::CollidingRank => renumber::detect(runner, repo, probe, template),
            Marker::AdditiveEntries => union::detect(runner, repo, probe, template),
            Marker::SnapshotDrift => snapshot::detect(template),
        }
    }
}

/// What a recognised collision is rewritten into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Transform {
    RenumberManifestStep,
    UnionAddedEntries,
    RegenerateDeclared,
}

impl Transform {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "renumber_manifest_step" => Some(Transform::RenumberManifestStep),
            "union_added_entries" => Some(Transform::UnionAddedEntries),
            "regenerate_declared" => Some(Transform::RegenerateDeclared),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Transform::RenumberManifestStep => "renumber_manifest_step",
            Transform::UnionAddedEntries => "union_added_entries",
            Transform::RegenerateDeclared => "regenerate_declared",
        }
    }

    pub(crate) fn all() -> Vec<&'static str> {
        vec![
            Transform::RenumberManifestStep.name(),
            Transform::UnionAddedEntries.name(),
            Transform::RegenerateDeclared.name(),
        ]
    }

    /// The parameters the transform cannot run without — the ONE place that
    /// list lives (the store loader no longer keeps a copy).
    pub(crate) fn required_parameters(self) -> &'static [&'static str] {
        match self {
            Transform::RenumberManifestStep => &["manifest", "script_dir"],
            Transform::UnionAddedEntries => &[],
            Transform::RegenerateDeclared => &["command"],
        }
    }

    fn apply(
        self,
        runner: &dyn GitRunner,
        preview: &Path,
        probe: &Probe,
        template: &MergeTemplateDef,
    ) -> MergeResult<Vec<String>> {
        match self {
            Transform::RenumberManifestStep => renumber::resolve(runner, preview, probe, template),
            Transform::UnionAddedEntries => union::resolve(runner, preview, probe, template),
            Transform::RegenerateDeclared => snapshot::resolve(runner, preview, probe, template),
        }
    }
}

/// Validate the declared list against the vocabulary and the transform
/// parameters. Called at the START of every run, before a probe; an incomplete
/// or mistyped declaration refuses loudly and names the key (REQ-MM-05 AC2).
pub fn validate_declared(declared: &MergeTemplates) -> Result<(), String> {
    for (index, template) in declared.templates.iter().enumerate() {
        validate_one(index, template)?;
    }
    Ok(())
}

/// One template against the ONE vocabulary: a known marker, a known transform,
/// a pair that belongs together, and the transform's own parameters.
fn validate_one(index: usize, template: &MergeTemplateDef) -> Result<(), String> {
    let marker = Marker::parse(&template.marker).ok_or_else(|| {
        format!(
            "templates[{index}] `{}`: `marker` = `{}` is not one of {}",
            template.name,
            template.marker,
            Marker::all().join(" | ")
        )
    })?;
    let transform = Transform::parse(&template.transform).ok_or_else(|| {
        format!(
            "templates[{index}] `{}`: `transform` = `{}` is not one of {}",
            template.name,
            template.transform,
            Transform::all().join(" | ")
        )
    })?;
    if !marker.accepts(transform) {
        return Err(format!(
            "template `{}`: marker `{}` is not resolved by transform `{}`",
            template.name,
            marker.name(),
            transform.name()
        ));
    }
    for key in transform.required_parameters() {
        if template
            .parameters
            .get(*key)
            .map(|value| value.trim().is_empty())
            .unwrap_or(true)
        {
            return Err(format!(
                "template `{}`: parameter `{key}` is missing or empty — the transform cannot run",
                template.name
            ));
        }
    }
    Ok(())
}

/// Classify one probe against the DECLARED templates: a template only wins when
/// its scope covers EVERY conflicted path and its marker actually holds in the
/// three sides. Anything else is semantic — there is no third "don't know".
pub(crate) fn classify_declared(
    runner: &dyn GitRunner,
    repo: &Path,
    probe: &Probe,
    templates: &MergeTemplates,
) -> Result<MergeTemplateDef, Vec<String>> {
    let mut reasons: Vec<String> = Vec::new();
    let covering: Vec<&MergeTemplateDef> = templates
        .templates
        .iter()
        .filter(|template| {
            probe.conflicted.iter().all(|path| {
                template
                    .scope
                    .iter()
                    .any(|glob| devai_store::config::glob_match(glob, path))
            })
        })
        .collect();
    for template in covering {
        let Some(marker) = Marker::parse(&template.marker) else {
            reasons.push(format!(
                "{}: неизвестный признак `{}`",
                template.name, template.marker
            ));
            continue;
        };
        match marker.detect(runner, repo, probe, template) {
            Ok(()) => return Ok(template.clone()),
            Err(reason) => reasons.push(format!("{}: {reason}", template.name)),
        }
    }
    if reasons.is_empty() {
        reasons.push(format!(
            "ни один объявленный шаблон не покрывает столкновение в {}",
            probe.conflicted.join(", ")
        ));
    }
    Err(reasons)
}

/// Apply the declared transform in the run's preview worktree and return the
/// paths it rewrote. Only called AFTER a class named the template.
pub(crate) fn apply_transform(
    runner: &dyn GitRunner,
    preview: &Path,
    probe: &Probe,
    template: &MergeTemplateDef,
) -> MergeResult<Vec<String>> {
    let transform = Transform::parse(&template.transform).ok_or_else(|| MergeError::Template {
        template: template.name.clone(),
        reason: format!("неизвестное преобразование `{}`", template.transform),
    })?;
    transform.apply(runner, preview, probe, template)
}
