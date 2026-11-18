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

/// REQ-MM-05: the vocabulary is ONE table — a name that is not declared is not
/// a marker, and the two tables never accept each other's words.
#[test]
fn the_declaration_vocabulary_parses_only_known_names() {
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
}

/// REQ-MM-05: every incomplete declaration fails LOUDLY, naming the key.
#[test]
fn an_incomplete_declaration_fails_loudly() {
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

/// A seam that separates the TWO reasons a `git show` can fail: the path is
/// genuinely absent at that revision, or the object could not be read.
struct SideGit;

impl GitRunner for SideGit {
    fn run(&self, _dir: &Path, args: &[&str]) -> io::Result<Output> {
        let out = |code: i32, stdout: &str, stderr: &str| Output {
            status: exit(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        };
        let object = args.get(1).copied().unwrap_or_default();
        Ok(match args.first().copied() {
            Some("show") => match object {
                "tip:known.txt" => out(0, "known\n", ""),
                "base:absent.txt" | "into:absent.txt" | "tip:absent.txt" => {
                    out(1, "", "fatal: path 'absent.txt' does not exist")
                }
                _ => out(1, "", "fatal: could not read object"),
            },
            Some("cat-file") => {
                let object = args.get(2).copied().unwrap_or_default();
                if object.ends_with("^{commit}") {
                    out(0, "", "")
                } else if object.ends_with("absent.txt") {
                    out(1, "", "")
                } else {
                    out(0, "", "")
                }
            }
            _ => out(1, "", "unexpected command"),
        })
    }
}

/// A seam whose `merge-base` answers with a chosen exit code and streams.
struct MergeBaseGit {
    code: i32,
    stdout: &'static str,
    stderr: &'static str,
}

impl GitRunner for MergeBaseGit {
    fn run(&self, _dir: &Path, _args: &[&str]) -> io::Result<Output> {
        Ok(Output {
            status: exit(self.code),
            stdout: self.stdout.as_bytes().to_vec(),
            stderr: self.stderr.as_bytes().to_vec(),
        })
    }
}

/// rl/error-handling: «общей истории нет» (git's OWN answer) and «git не
/// ответил» are two facts. The first leaves the point unnamed so the row can
/// stop as unavailable; the second must travel as an error with its cause.
#[test]
fn an_unrelated_history_is_an_answer_and_a_failed_merge_base_is_an_error() {
    let unrelated = MergeBaseGit {
        code: 1,
        stdout: "",
        stderr: "",
    };
    assert_eq!(
        super::git::start_point(&unrelated, Path::new("."), "b", "main").unwrap(),
        None,
        "no common ancestor is git's answer, not a failed read"
    );
    let broken = MergeBaseGit {
        code: 128,
        stdout: "",
        stderr: "fatal: not a git repository\n",
    };
    let err = super::git::start_point(&broken, Path::new("."), "b", "main").unwrap_err();
    assert!(
        err.to_string().contains("not a git repository"),
        "a failed merge-base keeps its cause: {err}"
    );
    let found = MergeBaseGit {
        code: 0,
        stdout: "abc123\n",
        stderr: "",
    };
    assert_eq!(
        super::git::start_point(&found, Path::new("."), "b", "main").unwrap(),
        Some("abc123".into())
    );
}

/// rel/error-handling: «файла нет на этой стороне» and «чтение упало» are two
/// different facts. The first is a legitimate empty side, the second is an
/// error that must travel instead of becoming an empty side.
#[test]
fn an_absent_side_is_empty_and_a_failed_read_is_an_error() {
    let fake = SideGit;
    let repo = Path::new(".");
    assert_eq!(
        super::git::read_side(&fake, repo, "base", "absent.txt").unwrap(),
        "",
        "a path that is not in the revision is an empty side"
    );
    assert_eq!(
        super::git::read_side(&fake, repo, "tip", "known.txt").unwrap(),
        "known\n"
    );
    let err = super::git::read_side(&fake, repo, "tip", "broken.txt").unwrap_err();
    assert!(
        err.to_string().contains("could not read object"),
        "a failed read names its cause: {err}"
    );
    // The three-side reader is ONE implementation of that rule (mt/dry).
    let probe = Probe {
        into: "into".into(),
        base: "base".into(),
        tip: "tip".into(),
        clean: false,
        fast_forward: false,
        conflicted: vec!["absent.txt".into()],
    };
    let (base, into, tip) = super::git::sides(&fake, repo, &probe, "absent.txt").unwrap();
    assert_eq!((base.as_str(), into.as_str(), tip.as_str()), ("", "", ""));
    let err = super::git::sides(&fake, repo, &probe, "broken.txt").unwrap_err();
    assert!(
        err.to_string().contains("could not read object"),
        "the shared reader keeps the failure: {err}"
    );
}

/// The renumbering scenario: two branches added the SAME rung on one shared
/// base. The seam replays the three sides; the prepared tree already holds the
/// first branch's file and its manifest.
fn colliding_step() -> (FakeGit, tempfile::TempDir, Probe, MergeTemplateDef) {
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
    (fake, preview, probe, def)
}

/// REQ-MM-04 AC1/2: the colliding step is renumbered against the PREPARED
/// numbering, the branch's old file is gone, and the prepared rung is byte for
/// byte untouched.
#[test]
fn the_colliding_step_is_renumbered_and_proven() {
    let (fake, preview, probe, def) = colliding_step();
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

/// log/completeness: a marker the executor cannot word is a REFUSAL, not a
/// sentence claiming the template did something — the declaration is
/// validated before a probe runs, so this can only be a contradiction.
#[test]
fn an_unwordable_marker_is_refused_not_narrated() {
    let def = template("чужой", "mystery-marker", "union");
    let probe = Probe {
        into: "into".into(),
        base: "base".into(),
        tip: "tip".into(),
        clean: false,
        fast_forward: false,
        conflicted: vec!["config/deps.yaml".into()],
    };
    let err = super::explain_mechanical("Ветка", &def, &probe)
        .expect_err("an unrecognised marker must not produce a sentence");
    assert!(err.to_string().contains("не разобран"), "{err}");
    assert!(err.to_string().contains("mystery-marker"), "{err}");
}

/// rl/edge-cases + rel/error-context: the uncommitted-work read the rollback
/// guard stands on — it names the paths, and a FAILED read is an error rather
/// than «clean».
#[test]
fn uncommitted_work_is_named_and_a_failed_read_is_an_error() {
    let dirty = StatusGit {
        stdout: " M docs/base.txt\n?? docs/unsaved.txt\n".into(),
        ok: true,
    };
    assert_eq!(
        super::uncommitted_paths(&dirty, Path::new(".")).unwrap(),
        vec!["docs/base.txt".to_string(), "docs/unsaved.txt".to_string()]
    );
    let broken = StatusGit {
        stdout: String::new(),
        ok: false,
    };
    let err = super::uncommitted_paths(&broken, Path::new("."))
        .expect_err("a failed status read must not read as a clean tree");
    assert!(err.to_string().contains("git status"), "{err}");
}

/// A seam answering `git status --porcelain`; everything else is not this
/// test's business.
struct StatusGit {
    stdout: String,
    ok: bool,
}

impl GitRunner for StatusGit {
    fn run(&self, _dir: &Path, args: &[&str]) -> io::Result<Output> {
        match args.first() {
            Some(&"status") => Ok(Output {
                status: exit(if self.ok { 0 } else { 128 }),
                stdout: self.stdout.clone().into_bytes(),
                stderr: b"not a repository".to_vec(),
            }),
            other => panic!("StatusGit answers `status` only, got {other:?}"),
        }
    }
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
