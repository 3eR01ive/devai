//! Unit tests of the merge mechanics. The repository is a `GitRunner` that
//! replays recorded `git show` output, so the ordering/classification/rewrite
//! logic runs without a repository — the seam the production path uses.

use std::collections::BTreeMap;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{ExitStatus, Output};

use chrono::{DateTime, TimeZone, Utc};
use devai_core::types::{Id, new_id};
use devai_store::config::{MergeTemplateDef, MergeTemplates};

use super::git::GitRunner;
use super::order::{Candidate, Cycle, Edge, order};
use super::templates::{Marker, Transform, validate_declared};
use super::union::union_plan;
use super::{GitRepo, MergeError, Probe};

fn candidate(id: Id, name: &str, secs: u32) -> Candidate {
    Candidate {
        task_id: id,
        name: name.into(),
        branch: format!("rework/{id}"),
        accepted_at: DateTime::<Utc>::from(
            Utc.with_ymd_and_hms(2026, 11, 17, 10, 0, secs)
                .single()
                .unwrap(),
        ),
    }
}

/// A git seam that answers `show <rev>:<path>` from a map and succeeds
/// everywhere else — enough to drive detection and the renumbering without a
/// repository.
struct FakeGit {
    show: BTreeMap<String, String>,
}

impl FakeGit {
    fn with(entries: &[(&str, &str)]) -> FakeGit {
        FakeGit {
            show: entries
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        }
    }
}

fn exit(code: i32) -> ExitStatus {
    ExitStatus::from_raw(code << 8)
}

impl GitRunner for FakeGit {
    fn run(&self, _dir: &Path, args: &[&str]) -> io::Result<Output> {
        let stdout = match args.first() {
            Some(&"show") => self
                .show
                .get(args.get(1).copied().unwrap_or_default())
                .cloned(),
            _ => None,
        }
        .unwrap_or_default();
        Ok(Output {
            status: exit(0),
            stdout: stdout.into_bytes(),
            stderr: Vec::new(),
        })
    }
}

fn template(name: &str, marker: &str, transform: &str) -> MergeTemplateDef {
    MergeTemplateDef {
        name: name.into(),
        marker: marker.into(),
        scope: vec!["migrations/*".into()],
        transform: transform.into(),
        proof: "proof".into(),
        parameters: BTreeMap::new(),
    }
}

#[test]
fn order_follows_dependencies_then_acceptance_time() {
    let a = new_id();
    let b = new_id();
    let c = new_id();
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
        rows.iter()
            .map(|row| row.candidate.task_id)
            .collect::<Vec<_>>(),
        vec![a, b, c]
    );
}

#[test]
fn order_is_stable_across_reads_and_reports_cycles() {
    let a = new_id();
    let b = new_id();
    let candidates = [candidate(a, "a", 1), candidate(b, "b", 1)];
    let ids = |rows: &[super::order::OrderedRow]| {
        rows.iter()
            .map(|row| row.candidate.task_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(&order(&candidates, &[]).unwrap()),
        ids(&order(&candidates, &[]).unwrap())
    );
    let cycle: Cycle = order(
        &candidates,
        &[Edge { task: a, needs: b }, Edge { task: b, needs: a }],
    )
    .unwrap_err();
    assert_eq!(cycle.tasks.len(), 2);
}

#[test]
fn an_unsatisfied_external_dependency_marks_the_row_waiting() {
    let a = new_id();
    let outside = new_id();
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

/// REQ-MM-01 AC: waiting is TRANSITIVE — a row whose in-queue dependency waits
/// is not placed before the branch it builds on.
#[test]
fn waiting_propagates_along_the_queue() {
    let a = new_id();
    let b = new_id();
    let outside = new_id();
    let rows = order(
        &[candidate(a, "a", 1), candidate(b, "b", 2)],
        &[
            // b depends on a, a waits on work that is not in the queue.
            Edge { task: b, needs: a },
            Edge {
                task: a,
                needs: outside,
            },
        ],
    )
    .unwrap();
    assert_eq!(rows[0].wait_on, vec![outside]);
    assert_eq!(
        rows[1].wait_on,
        vec![a],
        "the dependent row waits on the waiting row"
    );
}

#[test]
fn additive_union_keeps_both_sides_and_preserves_the_indentation() {
    let base = "a: 1\n";
    let ours = "a: 1\nb: 2\n";
    let theirs = "a: 1\nc:\n  deep: 3\n";
    let plan = union_plan(base, ours, theirs).unwrap();
    assert_eq!(plan.added_theirs.len(), 1);
    let out = super::union::union_text(ours, &plan);
    assert!(out.contains("b: 2"), "prepared side kept: {out}");
    assert!(
        out.contains("c:\n  deep: 3\n"),
        "the nested block keeps its own indentation: {out}"
    );
}

#[test]
fn a_changed_or_removed_entry_is_semantic_not_additive() {
    let clash = union_plan("a: 1\n", "a: 1\nb: 2\n", "a: 1\nb: 9\n").unwrap_err();
    assert!(clash.contains("выбор смысла"), "{clash}");
    let changed = union_plan("a: 1\n", "a: 2\nb: 3\n", "a: 1\nc: 4\n").unwrap_err();
    assert!(changed.contains("выбор смысла"), "{changed}");
    let removal = union_plan("a: 1\nb: 2\n", "a: 1\n", "a: 1\nb: 2\n").unwrap_err();
    assert!(removal.contains("удаляет"), "{removal}");
    let structure = union_plan(
        "# словарь\na: 1\n",
        "# словарь (правка)\na: 1\nb: 2\n",
        "# словарь\na: 1\nc: 3\n",
    )
    .unwrap_err();
    assert!(structure.contains("не только запись"), "{structure}");
}

/// REQ-MM-05: the vocabulary is ONE table, and every incomplete declaration
/// fails LOUDLY naming the key.
#[test]
fn the_declaration_vocabulary_is_one_table_and_fails_loudly() {
    assert_eq!(
        Marker::parse(Marker::CollidingRank.name()),
        Some(Marker::CollidingRank)
    );
    assert_eq!(
        Transform::parse(Transform::RegenerateDeclared.name()),
        Some(Transform::RegenerateDeclared)
    );
    assert!(Marker::parse("guess").is_none());
    assert!(Transform::parse("guess").is_none());

    let mut declared = MergeTemplates::default();
    declared
        .templates
        .push(template("t", "colliding_rank", "renumber_manifest_step"));
    let err = validate_declared(&declared).unwrap_err();
    assert!(
        err.contains("manifest"),
        "the missing parameter is named: {err}"
    );
    declared.templates[0]
        .parameters
        .insert("manifest".into(), "m.json".into());
    let err = validate_declared(&declared).unwrap_err();
    assert!(
        err.contains("script_dir"),
        "the next missing parameter is named: {err}"
    );
    declared.templates[0]
        .parameters
        .insert("script_dir".into(), "migrations".into());

    declared.templates[0].marker = "guess_it".into();
    assert!(
        validate_declared(&declared).unwrap_err().contains("marker"),
        "the marker refusal names the key"
    );

    declared.templates[0].marker = "colliding_rank".into();
    declared.templates[0].transform = "union_added_entries".into();
    assert!(
        validate_declared(&declared)
            .unwrap_err()
            .contains("not resolved by transform"),
        "a mismatched pair is a declaration error"
    );
}

/// ts/di-seams: git is reached ONLY through the trait, so a test runner is a
/// legitimate substitute — the fallback name resolution and the failure shape
/// come from the seam.
#[test]
fn the_git_seam_is_swappable() {
    let fake = FakeGit::with(&[("show", "")]);
    assert_eq!(super::git::head_of(&fake, Path::new(".")).unwrap(), "");
    let broken = BrokenGit;
    assert!(matches!(
        super::git::head_of(&broken, Path::new(".")),
        Err(MergeError::Git { .. })
    ));
    // The production implementation satisfies the same trait.
    fn takes(_runner: &dyn GitRunner) {}
    takes(&GitRepo);
    takes(&fake);
}

struct BrokenGit;

impl GitRunner for BrokenGit {
    fn run(&self, _dir: &Path, _args: &[&str]) -> io::Result<Output> {
        Ok(Output {
            status: exit(1),
            stdout: Vec::new(),
            stderr: b"boom".to_vec(),
        })
    }
}

/// REQ-MM-04 AC1/2: the colliding step is renumbered against the PREPARED
/// numbering, the branch's old file is gone, and the prepared rung is byte for
/// byte untouched.
#[test]
fn the_colliding_step_is_renumbered_and_proven() {
    let preview = tempfile::tempdir().unwrap();
    let base = "{\"rungs\":[{\"id\":\"002_init\",\"from\":1,\"to\":2,\"script\":\"migrations/002_init.sql\"}]}";
    let ours = "{\"rungs\":[{\"id\":\"002_init\",\"from\":1,\"to\":2,\"script\":\"migrations/002_init.sql\"},{\"id\":\"003_a\",\"from\":2,\"to\":3,\"script\":\"migrations/003_a.sql\"}]}";
    let theirs = "{\"rungs\":[{\"id\":\"002_init\",\"from\":1,\"to\":2,\"script\":\"migrations/002_init.sql\"},{\"id\":\"003_b\",\"from\":2,\"to\":3,\"script\":\"migrations/003_b.sql\"}]}";
    let fake = FakeGit::with(&[
        ("base:migrations/manifest.json", base),
        ("into:migrations/manifest.json", ours),
        ("tip:migrations/manifest.json", theirs),
        ("tip:migrations/003_b.sql", "-- b\n"),
    ]);
    std::fs::create_dir_all(preview.path().join("migrations")).unwrap();
    std::fs::write(preview.path().join("migrations/003_a.sql"), "-- a\n").unwrap();
    std::fs::write(preview.path().join("migrations/003_b.sql"), "-- b\n").unwrap();
    let probe = Probe {
        into: "into".into(),
        base: "base".into(),
        tip: "tip".into(),
        clean: false,
        fast_forward: false,
        conflicted: vec!["migrations/manifest.json".into()],
    };
    let mut def = template("renumber", "colliding_rank", "renumber_manifest_step");
    def.parameters
        .insert("manifest".into(), "migrations/manifest.json".into());
    def.parameters
        .insert("script_dir".into(), "migrations".into());

    let written = super::renumber::resolve(&fake, preview.path(), &probe, &def).unwrap();
    assert!(
        written.contains(&"migrations/004_b.sql".to_string()),
        "{written:?}"
    );
    assert!(!preview.path().join("migrations/003_b.sql").exists());
    assert_eq!(
        std::fs::read_to_string(preview.path().join("migrations/004_b.sql")).unwrap(),
        "-- b\n"
    );
    let after = std::fs::read_to_string(preview.path().join("migrations/manifest.json")).unwrap();
    assert!(
        after.contains("\"003_a\""),
        "the prepared rung is kept: {after}"
    );
    assert!(
        after.contains("\"004_b\"") && after.contains("\"from\": 3"),
        "the moved rung took the next free rank: {after}"
    );
}

#[test]
fn a_failing_generator_or_a_missing_parameter_refuses_instead_of_guessing() {
    let mut def = template("snapshot", "snapshot_drift", "regenerate_declared");
    assert!(
        super::snapshot::detect(&def)
            .unwrap_err()
            .contains("не объявлен"),
        "no generator — no template"
    );
    def.parameters.insert("command".into(), "exit 3".into());
    super::snapshot::detect(&def).unwrap();
    let preview = tempfile::tempdir().unwrap();
    // The prepared tree IS a repository in production; `worktree_changes` reads
    // its status, so the fixture is one too.
    let init = std::process::Command::new("git")
        .arg("init")
        .arg("-q")
        .current_dir(preview.path())
        .status()
        .unwrap();
    assert!(init.success());
    let probe = Probe {
        into: "into".into(),
        base: "base".into(),
        tip: "tip".into(),
        clean: false,
        fast_forward: false,
        conflicted: vec!["snapshots/registry.json".into()],
    };
    std::fs::create_dir_all(preview.path().join("snapshots")).unwrap();
    std::fs::write(preview.path().join("snapshots/registry.json"), "{}\n").unwrap();
    let err = super::snapshot::resolve(&GitRepo, preview.path(), &probe, &def).unwrap_err();
    assert!(err.to_string().contains("завершился с ошибкой"), "{err}");
}

#[test]
fn the_two_clean_shapes_are_named_differently() {
    let ff = super::explain_clean("Основа", true);
    let commit = super::explain_clean("Основа", false);
    assert_ne!(ff, commit);
    assert!(ff.contains("догнало") && commit.contains("без столкновений"));
}

#[test]
fn a_resolved_case_says_whose_choice_it_was() {
    let text = super::explain_resolved(
        "Смысл",
        super::HumanChoice::Branch,
        "оставить прочтение ветки",
        "guerrero",
    );
    assert!(text.contains("guerrero"), "{text}");
    assert!(text.contains("прочтение ветки"), "{text}");
    assert!(
        text.contains("за человеком"),
        "the platform never claims the decision: {text}"
    );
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

/// REQ-MM-04 AC4: a generator that changes its own output is NOT mechanical —
/// the template refuses instead of writing a fresh guess on every run.
#[test]
fn a_nondeterministic_generator_is_refused() {
    let preview = tempfile::tempdir().unwrap();
    let init = std::process::Command::new("git")
        .arg("init")
        .arg("-q")
        .current_dir(preview.path())
        .status()
        .unwrap();
    assert!(init.success());
    std::fs::create_dir_all(preview.path().join("snapshots")).unwrap();
    std::fs::write(preview.path().join("snapshots/registry.json"), "{}\n").unwrap();
    let mut def = template("snapshot", "snapshot_drift", "regenerate_declared");
    def.parameters.insert(
        "command".into(),
        "sh -c 'echo tick >> snapshots/registry.json'".into(),
    );
    let probe = Probe {
        into: "into".into(),
        base: "base".into(),
        tip: "tip".into(),
        clean: false,
        fast_forward: false,
        conflicted: vec!["snapshots/registry.json".into()],
    };
    let err = super::snapshot::resolve(&GitRepo, preview.path(), &probe, &def).unwrap_err();
    assert!(err.to_string().contains("недетерминирован"), "{err}");
}

/// REQ-MM-04 AC1/2: the proof reads the RESULT — a prepared ladder with a gap
/// is refused, never signed as continuous.
#[test]
fn a_broken_prepared_ladder_is_refused_by_the_proof() {
    let preview = tempfile::tempdir().unwrap();
    let base = "{\"rungs\":[]}";
    let ours = "{\"rungs\":[{\"id\":\"001_a\",\"from\":1,\"to\":2,\"script\":\"migrations/001_a.sql\"},{\"id\":\"003_c\",\"from\":3,\"to\":4,\"script\":\"migrations/003_c.sql\"}]}";
    let theirs =
        "{\"rungs\":[{\"id\":\"002_b\",\"from\":3,\"to\":4,\"script\":\"migrations/002_b.sql\"}]}";
    let fake = FakeGit::with(&[
        ("base:migrations/manifest.json", base),
        ("into:migrations/manifest.json", ours),
        ("tip:migrations/manifest.json", theirs),
        ("tip:migrations/002_b.sql", "-- b\n"),
    ]);
    std::fs::create_dir_all(preview.path().join("migrations")).unwrap();
    std::fs::write(preview.path().join("migrations/001_a.sql"), "-- a\n").unwrap();
    std::fs::write(preview.path().join("migrations/002_b.sql"), "-- b\n").unwrap();
    let mut def = template("renumber", "colliding_rank", "renumber_manifest_step");
    def.parameters
        .insert("manifest".into(), "migrations/manifest.json".into());
    def.parameters
        .insert("script_dir".into(), "migrations".into());
    let probe = Probe {
        into: "into".into(),
        base: "base".into(),
        tip: "tip".into(),
        clean: false,
        fast_forward: false,
        conflicted: vec!["migrations/manifest.json".into()],
    };
    let err = super::renumber::resolve(&fake, preview.path(), &probe, &def).unwrap_err();
    assert!(
        err.to_string().contains("непрерывны"),
        "the proof refuses a gapped ladder: {err}"
    );
}
