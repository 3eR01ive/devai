//! The MERGE MASTER through the real binary (task 01a1a40a): one queue of
//! accepted branches, one prepared set in its own worktree, three DECLARED
//! mechanical resolutions plus a semantic stop, the operator's answer executed,
//! one human signature and one application act.
//!
//! The fixture is a small repository shaped like the platform's own: a
//! migration manifest with one rung, a dictionary, a generated snapshot and a
//! document. Six accepted tasks carry the branches of the milestone — one
//! clean, two parallel branches adding the SAME migration step (so the second
//! one must be renumbered at placement), one additive dictionary, one drifted
//! snapshot, one edit that only a human may decide — plus a task that waits on
//! work not merged, a task that waits TRANSITIVELY, and an accepted task whose
//! branch does not exist at all.
//!
//! The tasks are written straight into the store: acceptance is a WORKFLOW
//! fact this suite does not exercise (the merge plane only consumes ACCEPTED
//! tasks with a branch), and the mock pipeline is covered elsewhere.

use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, TimeZone, Utc};
use tempfile::TempDir;

fn devai(home: &Path, args: &[&str]) -> String {
    common::ensure_server(home);
    let out = Command::new(env!("CARGO_BIN_EXE_devai"))
        .arg("--home")
        .arg(home)
        .arg("--actor")
        .arg("merge-human")
        .env_remove("DEVAI_HOME")
        .env_remove("DEVAI_CONFIG")
        .env_remove("DEVAI_EVIDENCE_DIR")
        .args(args)
        .output()
        .expect("the devai binary is runnable");
    assert!(
        out.status.success(),
        "devai {args:?} exited {:?}\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn devai_json(home: &Path, args: &[&str]) -> serde_json::Value {
    let mut full = vec!["--json"];
    full.extend(args.iter().copied());
    let s = devai(home, &full);
    serde_json::from_str(s.trim())
        .unwrap_or_else(|e| panic!("devai {args:?} --json must print JSON ({e}): {s}"))
}

fn devai_fail(home: &Path, args: &[&str]) -> String {
    common::ensure_server(home);
    let out = Command::new(env!("CARGO_BIN_EXE_devai"))
        .arg("--home")
        .arg(home)
        .arg("--actor")
        .arg("merge-human")
        .env_remove("DEVAI_HOME")
        .env_remove("DEVAI_CONFIG")
        .env_remove("DEVAI_EVIDENCE_DIR")
        .args(args)
        .output()
        .expect("the devai binary is runnable");
    assert!(
        !out.status.success(),
        "devai {args:?} was expected to fail; stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A command expected to FAIL, run with EXTRA environment — used to declare
/// the ROLE provenance (`DEVAI_EVIDENCE_DIR` is the platform's own marker).
fn devai_fail_with_env(home: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
    common::ensure_server(home);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_devai"));
    cmd.arg("--home")
        .arg(home)
        .arg("--actor")
        .arg("role-agent")
        .env_remove("DEVAI_HOME")
        .env_remove("DEVAI_CONFIG")
        .env_remove("DEVAI_EVIDENCE_DIR")
        .args(args);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let out = cmd.output().expect("the devai binary is runnable");
    assert!(
        !out.status.success(),
        "devai {args:?} must be refused for a role session; stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git is available");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git is available");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn commit(dir: &Path, message: &str) {
    git_ok(
        dir,
        &[
            "-c",
            "user.email=devai@test.local",
            "-c",
            "user.name=devai-test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            message,
        ],
    );
}

fn write(dir: &Path, rel: &str, content: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

const MANIFEST: &str = "{\n  \"rungs\": [\n    {\n      \"id\": \"002_init\",\n      \"from\": 1,\n      \"to\": 2,\n      \"script\": \"migrations/002_init.sql\",\n      \"apply\": \"script\"\n    }\n  ]\n}\n";

const VERIFY: &str = r##"
set -eu
python3 - <<'CHECK'
import json, os
rungs = json.load(open("migrations/manifest.json"))["rungs"]
froms = [x["from"] for x in rungs]
assert froms == sorted(set(froms)), froms
assert all(b == a + 1 for a, b in zip(froms, froms[1:])), froms
for rung in rungs:
    assert os.path.exists(rung["script"]), rung
keys = []
for line in open("config/deps.yaml"):
    line = line.strip()
    if not line or line.startswith("#"):
        continue
    key = line.split(":", 1)[0].strip()
    assert key not in keys, key
    keys.append(key)
snap = json.load(open("snapshots/registry.json"))
assert snap["keys"] == sorted(snap["keys"]), snap
assert set(snap["keys"]) <= set(keys), (snap, keys)
CHECK
"##;

const SNAPSHOT_PY: &str = r##"import json

keys = []
for line in open("config/deps.yaml"):
    line = line.strip()
    if not line or line.startswith("#"):
        continue
    keys.append(line.split(":", 1)[0].strip())
snap = {"keys": sorted(keys)}
with open("snapshots/registry.json", "w") as f:
    f.write(json.dumps(snap, indent=2, sort_keys=True) + "\n")
"##;

fn append_rung(manifest: &str, id: &str, script: &str) -> String {
    let rung = format!(
        ",\n    {{\n      \"id\": \"{id}\",\n      \"from\": 2,\n      \"to\": 3,\n      \"script\": \"{script}\",\n      \"apply\": \"script\"\n    }}"
    );
    let close = manifest.rfind(']').unwrap();
    format!("{}{}\n  ]\n}}\n", manifest[..close].trim_end(), rung)
}

struct Seed {
    id: devai_core::types::Id,
    branch: String,
}

fn seed_task(
    store: &devai_store::Store,
    name: &'static str,
    accepted_secs: u32,
    state: devai_core::types::TaskState,
) -> Seed {
    let id = devai_core::types::new_id();
    let at: DateTime<Utc> = Utc
        .with_ymd_and_hms(2026, 11, 17, 10, 0, accepted_secs)
        .unwrap();
    store
        .create_task(&devai_core::types::Task {
            id,
            project_id: None,
            title: name.to_string(),
            business_description: format!("{name}: подготовленный набор вливания"),
            human_name: Some(name.to_string()),
            state,
            return_state: None,
            requirements_seq: 1,
            lock_version: 1,
            created_at: at,
            updated_at: at,
        })
        .unwrap();
    Seed {
        id,
        branch: format!("rework/{id}"),
    }
}

fn branch_with(repo: &Path, base: &str, branch: &str, edits: &[(&str, &str)]) -> TempDir {
    let wt = TempDir::new().unwrap();
    git_ok(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            wt.path().to_str().unwrap(),
            base,
        ],
    );
    for (path, content) in edits {
        write(wt.path(), path, content);
    }
    git_ok(wt.path(), &["add", "-A"]);
    commit(wt.path(), &format!("deliver {branch}"));
    wt
}

fn item<'a>(view: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    view["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .unwrap_or_else(|| panic!("no case named {name} in {view}"))
}

fn names(view: &serde_json::Value) -> Vec<String> {
    view["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_string())
        .collect()
}

fn templates(check: &str) -> String {
    format!(
        "merge_templates:\n  checks:\n    - name: \"проверки подготовленного дерева\"\n      command: \"{check}\"\n  templates:\n    - name: renumber-step\n      marker: colliding_rank\n      scope:\n        - \"migrations/*.sql\"\n        - \"migrations/manifest.json\"\n      transform: renumber_manifest_step\n      proof: \"номера ступеней непрерывны и не повторяются\"\n      parameters:\n        manifest: \"migrations/manifest.json\"\n        script_dir: \"migrations\"\n    - name: union-additive-entries\n      marker: additive_entries\n      scope:\n        - \"config/*.yaml\"\n      transform: union_added_entries\n      proof: \"обе стороны в итоге\"\n      parameters: {{}}\n    - name: regenerate-snapshot\n      marker: snapshot_drift\n      scope:\n        - \"snapshots/*.json\"\n      transform: regenerate_declared\n      proof: \"пересобран генератором и повторный прогон не меняет файл\"\n      parameters:\n        command: \"python3 tools/snapshot.py\"\n"
    )
}

/// The whole milestone fixture: one home, one repository, the queue of six
/// branches plus a waiting row, a transitive waiter and a branchless task.
struct Fixture {
    home: TempDir,
    repo: TempDir,
    base: String,
    #[allow(dead_code)]
    branches: Vec<TempDir>,
    clean: Seed,
    rank: Seed,
    dict: Seed,
    snap: Seed,
    meaning: Seed,
    waiting: Seed,
    transitive: Seed,
    branchless: Seed,
    blocker: devai_core::types::Id,
}

impl Fixture {
    fn new() -> Fixture {
        let home = TempDir::new().unwrap();
        let repo = TempDir::new().unwrap();
        let h = home.path();
        let r = repo.path();

        git_ok(r, &["init", "-q"]);
        write(r, "migrations/manifest.json", MANIFEST);
        write(r, "migrations/002_init.sql", "-- init\n");
        write(r, "config/deps.yaml", "# словарь\nbase: \"b\"\n");
        write(r, "docs/base.txt", "base\n");
        write(r, "docs/message.txt", "limit: 10\n");
        write(
            r,
            "snapshots/registry.json",
            "{\n  \"keys\": [\n    \"base\"\n  ]\n}\n",
        );
        write(r, "tools/snapshot.py", SNAPSHOT_PY);
        write(r, "tools/verify.sh", VERIFY);
        git_ok(r, &["add", "-A"]);
        commit(r, "baseline");
        let base = git(r, &["rev-parse", "HEAD"]);

        devai(h, &["init"]);
        write(
            h,
            "config/workflow/merge-templates.yaml",
            &templates("test -f tools/never.txt"),
        );

        let store = devai_store::Store::open(h).unwrap();
        let accepted = devai_core::types::TaskState::Accepted;
        let rank = seed_task(&store, "Ранг", 1, accepted);
        let clean = seed_task(&store, "Основа", 2, accepted);
        let dict = seed_task(&store, "Словарь", 3, accepted);
        let snap = seed_task(&store, "Снимок", 4, accepted);
        let meaning = seed_task(&store, "Смысл", 5, accepted);
        let waiting = seed_task(&store, "Ждёт", 6, accepted);
        let transitive = seed_task(&store, "Ждёт по цепочке", 7, accepted);
        let branchless = seed_task(&store, "Без ветки", 8, accepted);
        let blocker = seed_task(
            &store,
            "Ещё не принята",
            9,
            devai_core::types::TaskState::Draft,
        );
        // The dependency is the OPPOSITE of the acceptance order on purpose:
        // the rank branch was accepted first but must be placed after «Основа».
        store
            .link_task_dependency(
                rank.id,
                clean.id,
                devai_core::types::DependencyKind::Blocks,
                "fixture",
                Utc::now(),
            )
            .unwrap();
        // A blocker that never got accepted: their work is not in the baseline.
        store
            .link_task_dependency(
                waiting.id,
                blocker.id,
                devai_core::types::DependencyKind::Blocks,
                "fixture",
                Utc::now(),
            )
            .unwrap();
        // Waiting is TRANSITIVE: this row depends on a row that itself waits.
        store
            .link_task_dependency(
                transitive.id,
                waiting.id,
                devai_core::types::DependencyKind::Blocks,
                "fixture",
                Utc::now(),
            )
            .unwrap();
        // The incoming side carries a RATIFIED decision: the diagnosis of a
        // semantic stop must name whose ratification the collision touches.
        store
            .record_decision(&devai_core::types::Decision {
                id: devai_core::types::new_id(),
                task_id: meaning.id,
                kind: devai_core::types::decision_kind::REQUIREMENTS_APPROVAL.into(),
                verdict: devai_core::types::Verdict::Approved,
                actor: "merge-human".into(),
                rationale: Some("предел 30 согласован человеком".into()),
                refs: vec![],
                created_at: Utc::now(),
                payload: serde_json::Value::Null,
            })
            .unwrap();

        let mut branches = Vec::new();
        // 1. clean: its own file, the FIRST migration step, one additive entry,
        //    a snapshot update and a meaning edit — all applied without conflict.
        branches.push(branch_with(
            r,
            &base,
            &clean.branch,
            &[
                ("docs/clean.txt", "clean\n"),
                ("migrations/003_a.sql", "-- a\n"),
                (
                    "migrations/manifest.json",
                    &append_rung(MANIFEST, "003_a", "migrations/003_a.sql"),
                ),
                ("config/deps.yaml", "# словарь\nbase: \"b\"\nalpha: \"a\"\n"),
                (
                    "snapshots/registry.json",
                    "{\n  \"keys\": [\n    \"alpha\",\n    \"base\"\n  ]\n}\n",
                ),
                ("docs/message.txt", "limit: 20\n"),
            ],
        ));
        // 2. the SAME step number, added in parallel.
        branches.push(branch_with(
            r,
            &base,
            &rank.branch,
            &[
                ("migrations/003_b.sql", "-- b\n"),
                (
                    "migrations/manifest.json",
                    &append_rung(MANIFEST, "003_b", "migrations/003_b.sql"),
                ),
            ],
        ));
        // 3. additive dictionary.
        branches.push(branch_with(
            r,
            &base,
            &dict.branch,
            &[("config/deps.yaml", "# словарь\nbase: \"b\"\nbeta: \"b\"\n")],
        ));
        // 4. drifted snapshot (its own ungenerated content).
        branches.push(branch_with(
            r,
            &base,
            &snap.branch,
            &[(
                "snapshots/registry.json",
                "{\n  \"keys\": [\n    \"base\",\n    \"beta\"\n  ]\n}\n",
            )],
        ));
        // 5. the same line, a different meaning.
        branches.push(branch_with(
            r,
            &base,
            &meaning.branch,
            &[("docs/message.txt", "limit: 30\n")],
        ));
        // 6/7. wait, directly and transitively; 8 has no branch at all.
        branches.push(branch_with(
            r,
            &base,
            &waiting.branch,
            &[("docs/waiting.txt", "waiting\n")],
        ));
        branches.push(branch_with(
            r,
            &base,
            &transitive.branch,
            &[("docs/transitive.txt", "transitive\n")],
        ));

        Fixture {
            home,
            repo,
            base,
            branches,
            clean,
            rank,
            dict,
            snap,
            meaning,
            waiting,
            transitive,
            branchless,
            blocker: blocker.id,
        }
    }

    fn h(&self) -> &Path {
        self.home.path()
    }

    fn r(&self) -> &Path {
        self.repo.path()
    }

    fn store(&self) -> devai_store::Store {
        devai_store::Store::open(self.h()).unwrap()
    }

    fn green_gate(&self) {
        write(
            self.h(),
            "config/workflow/merge-templates.yaml",
            &templates("sh tools/verify.sh"),
        );
    }

    /// Commit a NEW edit on the BASELINE — the point the set was prepared
    /// against moves, exactly like a parallel manual push would move it.
    fn move_baseline(&self, rel: &str) -> String {
        write(self.r(), rel, "moved\n");
        git_ok(self.r(), &["add", "-A"]);
        commit(self.r(), "baseline moved");
        git(self.r(), &["rev-parse", "HEAD"])
    }

    /// The worktree a seeded branch is checked out in.
    fn branch_dir(&self, branch: &str) -> PathBuf {
        self.branches
            .iter()
            .map(|wt| wt.path().to_path_buf())
            .find(|dir| git(dir, &["branch", "--show-current"]) == branch)
            .unwrap_or_else(|| panic!("no worktree for branch {branch}"))
    }

    /// Commit a NEW edit on a seeded BRANCH — its content and point move, and
    /// so does the collision it brings to the prepared state.
    fn edit_branch(&self, branch: &str, rel: &str, content: &str) {
        let dir = self.branch_dir(branch);
        write(&dir, rel, content);
        git_ok(&dir, &["add", "-A"]);
        commit(&dir, &format!("edit {branch}"));
    }

    fn queue(&self) -> serde_json::Value {
        devai_json(
            self.h(),
            &["merge", "queue", "--workspace", self.r().to_str().unwrap()],
        )
    }

    fn prepare(&self) -> serde_json::Value {
        devai_json(
            self.h(),
            &[
                "merge",
                "prepare",
                "--workspace",
                self.r().to_str().unwrap(),
            ],
        )
    }
}

/// REQ-MM-01: the queue follows the graph, the tie-break is acceptance time,
/// the wait is named and transitive, and an accepted task without a branch is
/// NAMED instead of silently missing (ratified Q5).
#[test]
fn the_queue_follows_the_graph_and_names_the_impossible() {
    let fixture = Fixture::new();
    let q1 = fixture.queue();
    let q2 = fixture.queue();
    assert_eq!(q1["rows"], q2["rows"], "two reads give the same order");
    assert_eq!(
        names(&q1),
        vec![
            "Основа",
            "Ранг",
            "Словарь",
            "Снимок",
            "Смысл",
            "Ждёт",
            "Ждёт по цепочке",
        ],
        "the graph orders the queue, acceptance time only breaks ties: {q1}"
    );
    let waiting = q1["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Ждёт")
        .unwrap();
    assert_eq!(waiting["status"], "WAITING");
    assert_eq!(waiting["wait_on"][0], fixture.blocker.to_string());
    let transitive = q1["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Ждёт по цепочке")
        .unwrap();
    assert_eq!(transitive["status"], "WAITING");
    assert_eq!(
        transitive["wait_on"][0],
        fixture.waiting.id.to_string(),
        "a row whose dependency waits, waits itself: {transitive}"
    );
    let unavailable = q1["unavailable"].as_array().unwrap();
    assert_eq!(unavailable.len(), 1, "{q1}");
    assert_eq!(unavailable[0]["name"], "Без ветки");
    assert_eq!(unavailable[0]["status"], "STOPPED");
    assert!(unavailable[0]["reason"].as_str().unwrap().contains("ветка"));
    let _ = (&fixture.transitive, &fixture.branchless);
}

/// REQ-MM-02/03/04: a red declared gate STOPS the queue; a green one prepares
/// every independent row, resolves the three declared templates with a commit
/// trace and stops only the semantic case.
#[test]
fn the_queue_prepares_three_templates_and_stops_a_red_gate() {
    let fixture = Fixture::new();
    let tips_before: Vec<String> = [
        &fixture.clean,
        &fixture.rank,
        &fixture.dict,
        &fixture.snap,
        &fixture.meaning,
        &fixture.waiting,
        &fixture.transitive,
    ]
    .iter()
    .map(|seed| git(fixture.r(), &["rev-parse", &seed.branch]))
    .collect();

    // --- a red gate halts the queue after the first placement ---------------
    let red = fixture.prepare();
    assert_eq!(red["totals"]["prepared"], 1, "{red}");
    assert_eq!(red["totals"]["stopped"], 4, "{red}");
    assert_eq!(red["totals"]["waiting"], 2, "{red}");
    assert_eq!(red["button"]["available"], false);
    assert!(
        red["button"]["reason"]
            .as_str()
            .unwrap()
            .contains("не зелёные проверки"),
        "{}",
        red["button"]["reason"]
    );
    let halted = item(&red, "Ранг");
    assert_eq!(halted["status"], "STOPPED");
    assert_eq!(halted["class"], serde_json::Value::Null);
    assert!(
        halted["explanation"]
            .as_str()
            .unwrap()
            .contains("Очередь остановлена")
    );
    let refused = devai_fail(
        fixture.h(),
        &[
            "merge",
            "sign",
            red["run"]["id"].as_str().unwrap(),
            "--rationale",
            "пробую подписать при красных проверках",
        ],
    );
    assert!(refused.contains("не зелёные"), "{refused}");
    assert_eq!(
        git(fixture.r(), &["rev-parse", "HEAD"]),
        fixture.base,
        "preparing never moves the baseline"
    );

    // --- the gate is DATA: declared green, the whole queue is prepared ------
    fixture.green_gate();
    let prepared = fixture.prepare();
    let run_id = prepared["run"]["id"].as_str().unwrap().to_string();
    assert_ne!(run_id, red["run"]["id"].as_str().unwrap());
    assert_eq!(prepared["reused"], false);
    assert_eq!(prepared["totals"]["prepared"], 4, "{prepared}");
    assert_eq!(prepared["totals"]["stopped"], 1, "{prepared}");
    assert_eq!(prepared["totals"]["waiting"], 2, "{prepared}");
    assert!(
        prepared["run"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|check| check["ok"] == true),
        "checks: {}",
        prepared["run"]["checks"]
    );

    // --- the same set twice is the SAME run ---------------------------------
    let again = fixture.prepare();
    assert_eq!(again["reused"], true);
    assert_eq!(again["run"]["id"].as_str().unwrap(), run_id);

    let show = devai_json(fixture.h(), &["merge", "show", &run_id]);
    assert_eq!(show["run"]["status"], "PREPARED");
    assert_eq!(show["button"]["available"], false);
    assert!(
        show["button"]["reason"]
            .as_str()
            .unwrap()
            .contains("сначала подпишите")
    );
    let clean = item(&show, "Основа");
    assert_eq!(clean["class"], "clean");
    assert_eq!(clean["template"], serde_json::Value::Null);
    assert_eq!(clean["probed_against"], fixture.base);
    let renamed = item(&show, "Ранг");
    assert_eq!(renamed["class"], "mechanical");
    assert_eq!(renamed["template"], "renumber-step");
    assert_eq!(item(&show, "Словарь")["template"], "union-additive-entries");
    assert_eq!(item(&show, "Снимок")["template"], "regenerate-snapshot");
    let semantic = item(&show, "Смысл");
    assert_eq!(semantic["class"], "semantic");
    assert_eq!(semantic["status"], "STOPPED");
    assert!(
        semantic["question"]["text"]
            .as_str()
            .unwrap()
            .contains("Что оставляем"),
        "the stop carries a human question"
    );
    assert!(
        semantic["diagnosis"]["ratifications"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["rationale"] == "предел 30 согласован человеком"),
        "the diagnosis names whose ratification is touched: {semantic}"
    );
    for case in show["items"].as_array().unwrap() {
        let explanation = case["explanation"].as_str().unwrap();
        assert!(
            explanation.chars().count() > 40,
            "plain-words explanation: {case}"
        );
        assert!(
            !explanation.contains("REQ-"),
            "no protocol tokens: {explanation}"
        );
    }

    // REQ-MM-11: a semantic stop is a fact about the MERGE — the task that
    // brought the work is not sent back, not re-queued and not touched. The
    // question belongs to the run (it names the run's id), never to the task.
    let store = fixture.store();
    let stopped_task = store.get_task(&fixture.meaning.id.to_string()).unwrap();
    assert_eq!(
        stopped_task.state,
        devai_core::types::TaskState::Accepted,
        "a stopped merge leaves the accepted task exactly where it was"
    );
    assert_eq!(
        semantic["question"]["run_id"], run_id,
        "the question is addressed to the run, not to the task"
    );

    let tips_after: Vec<String> = [
        &fixture.clean,
        &fixture.rank,
        &fixture.dict,
        &fixture.snap,
        &fixture.meaning,
        &fixture.waiting,
        &fixture.transitive,
    ]
    .iter()
    .map(|seed| git(fixture.r(), &["rev-parse", &seed.branch]))
    .collect();
    assert_eq!(
        tips_after, tips_before,
        "preparation writes no task branch — only its own preview"
    );

    let preview = PathBuf::from(show["preview_dir"].as_str().unwrap());
    assert!(preview.join("docs/clean.txt").exists());
    assert!(preview.join("migrations/003_a.sql").exists());
    assert!(
        preview.join("migrations/004_b.sql").exists(),
        "the second parallel step was renumbered"
    );
    assert!(
        !preview.join("migrations/003_b.sql").exists(),
        "the old-numbered file is not left behind"
    );
    let deps = std::fs::read_to_string(preview.join("config/deps.yaml")).unwrap();
    assert!(deps.contains("alpha") && deps.contains("beta"), "{deps}");
    assert!(
        !fixture.r().join("docs/clean.txt").exists(),
        "the baseline working tree was never written"
    );
    assert_eq!(git(fixture.r(), &["rev-parse", "HEAD"]), fixture.base);
    let preview_branch = show["run"]["preview_branch"].as_str().unwrap();
    assert_eq!(
        git(fixture.r(), &["log", "--format=%s", "-1", preview_branch]),
        format!(
            "devai: merge-master: regenerate-snapshot ({})",
            fixture.snap.branch
        ),
        "the mechanical commits carry the template's name"
    );
}

/// REQ-MM-06/09: the answer to a semantic stop is EXECUTED on the next run —
/// the loop ends, the human's choice is a decision row, and the signature then
/// merges what the human chose.
#[test]
fn the_answer_to_a_semantic_stop_is_executed_not_asked_again() {
    let fixture = Fixture::new();
    fixture.green_gate();
    let prepared = fixture.prepare();
    let run_id = prepared["run"]["id"].as_str().unwrap().to_string();
    let semantic = item(&prepared, "Смысл");
    assert_eq!(semantic["status"], "STOPPED");

    // A free-phrased answer is refused with the declared options.
    let free = devai_fail(
        fixture.h(),
        &[
            "merge",
            "answer",
            &run_id,
            "--task",
            &fixture.meaning.id.to_string(),
            "--answer",
            "сделай как лучше",
        ],
    );
    assert!(
        free.contains("оставить прочтение"),
        "the refusal names the options: {free}"
    );

    // The operator's choice asks the BRANCH's reading to stay.
    let answered = devai_json(
        fixture.h(),
        &[
            "merge",
            "answer",
            &run_id,
            "--task",
            &fixture.meaning.id.to_string(),
            "--answer",
            "оставить прочтение ветки",
        ],
    );
    assert_eq!(
        answered["run"]["status"], "ANSWERED",
        "an answered set needs a fresh preview: {answered}"
    );
    assert_eq!(answered["button"]["available"], false);
    assert!(
        answered["button"]["reason"]
            .as_str()
            .unwrap()
            .contains("пересоберите предпросмотр")
    );
    let second = devai_fail(
        fixture.h(),
        &[
            "merge",
            "answer",
            &run_id,
            "--task",
            &fixture.meaning.id.to_string(),
            "--answer",
            "оставить прочтение подготовленного набора",
        ],
    );
    assert!(second.contains("уже отвечен"), "{second}");

    // The answer is a HUMAN act: a role session cannot make it.
    let as_role = devai_fail_with_env(
        fixture.h(),
        &[
            "merge",
            "apply",
            &run_id,
            "--rationale",
            "роль пытается влить сама",
        ],
        &[("DEVAI_EVIDENCE_DIR", "/tmp/devai-role-evidence")],
    );
    assert!(as_role.contains("акт человека"), "{as_role}");

    // --- the next preparation executes the choice -------------------------
    let rebuilt = fixture.prepare();
    let new_run = rebuilt["run"]["id"].as_str().unwrap().to_string();
    assert_ne!(new_run, run_id, "an answered set is not reused");
    assert_eq!(rebuilt["totals"]["prepared"], 5, "{rebuilt}");
    let resolved = item(&rebuilt, "Смысл");
    assert_eq!(resolved["status"], "PREPARED");
    assert_eq!(resolved["class"], "semantic");
    assert!(
        resolved["explanation"]
            .as_str()
            .unwrap()
            .contains("выбор был за человеком")
    );
    assert_eq!(
        resolved["diagnosis"]["answer"], "оставить прочтение ветки",
        "the trace names the operator's answer: {resolved}"
    );
    let preview = PathBuf::from(rebuilt["run"]["preview_dir"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(preview.join("docs/message.txt")).unwrap(),
        "limit: 30\n",
        "the BRANCH reading is the one that landed"
    );
    let store = fixture.store();
    let resolutions: Vec<_> = store
        .list_decisions(fixture.meaning.id)
        .unwrap()
        .into_iter()
        .filter(|decision| decision.kind == devai_core::types::decision_kind::MERGE_CASE_RESOLVED)
        .collect();
    assert_eq!(resolutions.len(), 1, "one decision row for the choice");
    assert_eq!(resolutions[0].actor, "merge-human");
    assert!(
        resolutions[0]
            .rationale
            .as_deref()
            .unwrap()
            .contains("выбор человека")
    );
    assert_eq!(
        store
            .get_task(&fixture.meaning.id.to_string())
            .unwrap()
            .state,
        devai_core::types::TaskState::Accepted,
        "the merge never moves the task"
    );

    // --- sign and apply the set the human chose -----------------------------
    let signed = devai_json(
        fixture.h(),
        &[
            "merge",
            "sign",
            &new_run,
            "--rationale",
            "разбор и выбор прочитаны",
        ],
    );
    assert_eq!(signed["run"]["status"], "SIGNED");
    let applied = devai_json(
        fixture.h(),
        &[
            "merge",
            "apply",
            &new_run,
            "--rationale",
            "вливаю подписанный набор",
        ],
    );
    let merged = applied["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|case| case["status"] == "MERGED")
        .count();
    assert_eq!(
        merged, 5,
        "the applied set shows what was merged: {applied}"
    );
    let head = git(fixture.r(), &["rev-parse", "HEAD"]);
    assert_eq!(
        Some(head.as_str()),
        applied["preview_head"].as_str(),
        "the baseline advanced exactly to the prepared tree"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.r().join("docs/message.txt")).unwrap(),
        "limit: 30\n"
    );
    assert!(fixture.r().join("migrations/004_b.sql").exists());
    let twice = devai_fail(
        fixture.h(),
        &[
            "merge",
            "apply",
            &new_run,
            "--rationale",
            "повторное вливание",
        ],
    );
    assert!(twice.contains("уже влит"), "{twice}");

    // The queue now holds only the two waiting rows.
    let after = fixture.queue();
    assert_eq!(names(&after), vec!["Ждёт", "Ждёт по цепочке"], "{after}");
    assert_eq!(after["rows"][0]["status"], "WAITING");
    let _ = (&fixture.waiting, &fixture.transitive);
}

/// REQ-MM-09: the application moves the baseline ONLY when the checked-out
/// branch IS the signed one; another checkout is refused with the branch named.
#[test]
fn applying_refuses_a_repository_on_another_branch() {
    let fixture = Fixture::new();
    fixture.green_gate();
    let prepared = fixture.prepare();
    let run_id = prepared["run"]["id"].as_str().unwrap().to_string();
    devai_json(
        fixture.h(),
        &["merge", "sign", &run_id, "--rationale", "разбор прочитан"],
    );
    git_ok(fixture.r(), &["checkout", "-q", "-b", "someone-else"]);
    let refused = devai_fail(
        fixture.h(),
        &[
            "merge",
            "apply",
            &run_id,
            "--rationale",
            "вливаю в чужую ветку",
        ],
    );
    assert!(
        refused.contains("someone-else") && refused.contains("master"),
        "the refusal names both branches: {refused}"
    );
    git_ok(fixture.r(), &["checkout", "-q", "master"]);
    assert_eq!(
        git(fixture.r(), &["rev-parse", "HEAD"]),
        fixture.base,
        "a refused apply changed nothing"
    );
}

/// ux/contract-stability: the human surface of `merge` is pinned by the help
/// snapshot, and the human rendering carries the explanation and the button —
/// not only the machine JSON.
#[test]
fn the_merge_help_and_the_human_rendering_are_pinned() {
    let home = TempDir::new().unwrap();
    let real = devai(home.path(), &["merge", "--help"]);
    let stored = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/cli-snapshot/help_merge.txt"),
    )
    .expect("docs/cli-snapshot/help_merge.txt is part of the tree");
    assert_eq!(
        stored.trim_end(),
        real.trim_end(),
        "help_merge snapshot drifted from `devai merge --help`"
    );

    let fixture = Fixture::new();
    fixture.green_gate();
    let prepared = fixture.prepare();
    let run_id = prepared["run"]["id"].as_str().unwrap();
    let text = devai(fixture.h(), &["merge", "show", run_id]);
    for needle in [
        "Ветка «Основа»",
        "Ветка «Ранг»",
        // Статус и класс печатаются ГОТОВЫМ словом сервера (mt/dry): консоль
        // больше не держит своей таблицы, и эти слова — её единственный
        // источник на обеих плоскостях.
        "подготовлено",
        "механическое",
        "кнопка «",
        "проверки:",
        "недоступна —",
    ] {
        assert!(
            text.contains(needle),
            "the human text names {needle}: {text}"
        );
    }
}

/// REQ-MM-06 AC4 / corr: an answer is about ONE collision. A word given for
/// one set of conflicted paths is not a licence to place the branch when it
/// later collides elsewhere — the operator is asked about the state they see.
/// The SAME collision, answered, is still executed on the next preparation.
#[test]
fn an_answer_does_not_licence_a_different_collision() {
    let fixture = Fixture::new();
    fixture.green_gate();
    let first = fixture.prepare();
    let first_run = first["run"]["id"].as_str().unwrap().to_string();
    let first_show = devai_json(fixture.h(), &["merge", "show", &first_run]);
    let stopped = item(&first_show, "Смысл");
    assert_eq!(stopped["status"], "STOPPED", "{stopped}");
    let first_question = stopped["question"]["id"].as_str().unwrap().to_string();
    devai_json(
        fixture.h(),
        &[
            "merge",
            "answer",
            &first_run,
            "--task",
            &fixture.meaning.id.to_string(),
            "--answer",
            "оставить прочтение ветки",
        ],
    );

    // The branch moves and now collides on TWO paths: a different collision
    // than the one the operator answered.
    fixture.edit_branch(&fixture.meaning.branch, "docs/clean.txt", "meaning\n");
    let second = fixture.prepare();
    let second_run = second["run"]["id"].as_str().unwrap().to_string();
    assert_ne!(second_run, first_run, "an answered set is not reused");
    let second_show = devai_json(fixture.h(), &["merge", "show", &second_run]);
    let again = item(&second_show, "Смысл");
    assert_eq!(
        again["status"], "STOPPED",
        "a DIFFERENT collision is stopped, not silently resolved: {again}"
    );
    let second_question = again["question"]["id"].as_str().unwrap().to_string();
    assert_ne!(
        second_question, first_question,
        "the operator is asked anew about the collision they actually see"
    );
    assert_ne!(
        again["diagnosis"]["answer"], "оставить прочтение ветки",
        "the old answer is not attributed to this collision: {again}"
    );
    let resolutions = fixture
        .store()
        .list_decisions(fixture.meaning.id)
        .unwrap()
        .into_iter()
        .filter(|decision| decision.kind == devai_core::types::decision_kind::MERGE_CASE_RESOLVED)
        .count();
    assert_eq!(
        resolutions, 0,
        "nothing was decided behind the operator's back"
    );

    // Now the operator answers THIS collision: the next preparation executes it.
    devai_json(
        fixture.h(),
        &[
            "merge",
            "answer",
            &second_run,
            "--task",
            &fixture.meaning.id.to_string(),
            "--answer",
            "оставить прочтение ветки",
        ],
    );
    let third = fixture.prepare();
    let resolved = item(&third, "Смысл");
    assert_eq!(resolved["status"], "PREPARED", "{resolved}");
    assert_eq!(
        resolved["diagnosis"]["answer"], "оставить прочтение ветки",
        "the answer given for THIS collision is the one executed: {resolved}"
    );
    assert_eq!(
        resolved["diagnosis"]["question"], second_question,
        "the trace names the question the operator answered: {resolved}"
    );
}

/// REQ-MM-09 AC1/AC2/AC4 and REQ-MM-07 AC1: the signature binds POINTS. Every
/// way a point can move after it was measured is refused with its reason, and
/// a fast-forward that lands away from the signed point is rolled back —
/// no half-merged baseline is ever left behind.
#[test]
fn a_moved_point_refuses_the_signature_and_the_application_rolls_back() {
    // (1) the BASELINE moved after preparation: no signature, run needs rebuild.
    let baseline = Fixture::new();
    baseline.green_gate();
    let prepared = baseline.prepare();
    let run = prepared["run"]["id"].as_str().unwrap().to_string();
    baseline.move_baseline("docs/later.txt");
    let refused = devai_fail(
        baseline.h(),
        &[
            "merge",
            "sign",
            &run,
            "--rationale",
            "подписываю сдвинувшуюся базу",
        ],
    );
    assert!(
        refused.contains("сдвинулась после подготовки"),
        "the refusal names the moved baseline: {refused}"
    );
    let after = devai_json(baseline.h(), &["merge", "show", &run]);
    assert_eq!(after["run"]["status"], "NEEDS_REBUILD", "{after}");

    // (2) the PREPARED TREE moved after preparation: no signature either.
    let tree = Fixture::new();
    tree.green_gate();
    let prepared = tree.prepare();
    let run = prepared["run"]["id"].as_str().unwrap().to_string();
    let show = devai_json(tree.h(), &["merge", "show", &run]);
    let preview = PathBuf::from(show["preview_dir"].as_str().unwrap());
    write(&preview, "docs/drift.txt", "drift\n");
    git_ok(&preview, &["add", "-A"]);
    commit(&preview, "preview moved");
    let refused = devai_fail(
        tree.h(),
        &[
            "merge",
            "sign",
            &run,
            "--rationale",
            "подписываю сдвинутый предпросмотр",
        ],
    );
    assert!(
        refused.contains("подготовленное дерево сдвинулось"),
        "the refusal names the moved prepared tree: {refused}"
    );

    // (3) the BASELINE moved after the signature: the application refuses.
    let signed = Fixture::new();
    signed.green_gate();
    let prepared = signed.prepare();
    let run = prepared["run"]["id"].as_str().unwrap().to_string();
    devai_json(
        signed.h(),
        &["merge", "sign", &run, "--rationale", "разбор прочитан"],
    );
    let moved = signed.move_baseline("docs/later.txt");
    let refused = devai_fail(
        signed.h(),
        &[
            "merge",
            "apply",
            &run,
            "--rationale",
            "вливаю в сдвинувшуюся базу",
        ],
    );
    assert!(
        refused.contains("сдвинулась после подписи"),
        "the refusal names the moved baseline: {refused}"
    );
    assert_eq!(
        git(signed.r(), &["rev-parse", "HEAD"]),
        moved,
        "a refused application merged nothing"
    );

    // (4) the PREPARED TREE moved after the signature: the application refuses.
    let dragged = Fixture::new();
    dragged.green_gate();
    let prepared = dragged.prepare();
    let run = prepared["run"]["id"].as_str().unwrap().to_string();
    devai_json(
        dragged.h(),
        &["merge", "sign", &run, "--rationale", "разбор прочитан"],
    );
    let show = devai_json(dragged.h(), &["merge", "show", &run]);
    let preview = PathBuf::from(show["preview_dir"].as_str().unwrap());
    write(&preview, "docs/drift.txt", "drift\n");
    git_ok(&preview, &["add", "-A"]);
    commit(&preview, "preview moved after the signature");
    let refused = devai_fail(
        dragged.h(),
        &[
            "merge",
            "apply",
            &run,
            "--rationale",
            "вливаю сдвинутый предпросмотр",
        ],
    );
    assert!(
        refused.contains("подготовленное дерево сдвинулось после подписи"),
        "the refusal names the moved prepared tree: {refused}"
    );

    // (5) the prepared tree STANDS STILL but its branch moved: the
    //     fast-forward lands away from the signed point and is rolled back.
    let raced = Fixture::new();
    raced.green_gate();
    let prepared = raced.prepare();
    let run = prepared["run"]["id"].as_str().unwrap().to_string();
    let show = devai_json(raced.h(), &["merge", "show", &run]);
    let preview = PathBuf::from(show["preview_dir"].as_str().unwrap());
    let preview_branch = show["run"]["preview_branch"].as_str().unwrap().to_string();
    let signed_point = git(&preview, &["rev-parse", "HEAD"]);
    devai_json(
        raced.h(),
        &["merge", "sign", &run, "--rationale", "разбор прочитан"],
    );
    // The worktree keeps standing on the signed point; only the BRANCH moves.
    git_ok(&preview, &["checkout", "-q", "--detach"]);
    write(&preview, "docs/raced.txt", "raced\n");
    git_ok(&preview, &["add", "-A"]);
    commit(&preview, "branch moved on its own");
    let raced_head = git(&preview, &["rev-parse", "HEAD"]);
    git_ok(&preview, &["reset", "--hard", &signed_point]);
    assert_eq!(
        git(&preview, &["rev-parse", "HEAD"]),
        signed_point,
        "the prepared tree itself still stands on the signed point"
    );
    git_ok(raced.r(), &["branch", "-f", &preview_branch, &raced_head]);
    let refused = devai_fail(
        raced.h(),
        &[
            "merge",
            "apply",
            &run,
            "--rationale",
            "вливаю, пока ветка уехала",
        ],
    );
    assert!(
        refused.contains("откатано") && refused.contains("ничего не изменено"),
        "the mismatch is rolled back and said in words: {refused}"
    );
    assert_eq!(
        git(raced.r(), &["rev-parse", "HEAD"]),
        raced.base,
        "the baseline is exactly where it was before the refused application"
    );

    // (6) the SIGNED SET changed after the signature: a case's trace moved, so
    //     the signature no longer describes this set — the application refuses.
    let changed = Fixture::new();
    changed.green_gate();
    let prepared = changed.prepare();
    let run = prepared["run"]["id"].as_str().unwrap().to_string();
    devai_json(
        changed.h(),
        &["merge", "sign", &run, "--rationale", "разбор прочитан"],
    );
    let store = changed.store();
    let run_id = devai_core::types::Id::parse_str(&run).unwrap();
    let mut case = store
        .merge_run_items(run_id)
        .unwrap()
        .into_iter()
        .find(|item| item.status == "PREPARED")
        .expect("the signed set has a prepared case");
    case.commit = Some("0000000000000000000000000000000000000000".into());
    store.put_merge_run_item(&case).unwrap();
    let refused = devai_fail(
        changed.h(),
        &[
            "merge",
            "apply",
            &run,
            "--rationale",
            "вливаю изменившийся набор",
        ],
    );
    assert!(
        refused.contains("состав подготовленного набора изменился после подписи"),
        "the refusal names the changed set: {refused}"
    );
    assert_eq!(
        git(changed.r(), &["rev-parse", "HEAD"]),
        changed.base,
        "a refused application merged nothing"
    );
}

/// rl/edge-cases: the rollback after a surprise is a `reset --hard` +
/// `clean -fd` in the OPERATOR'S directory. A tree with uncommitted work is
/// refused BEFORE the baseline moves, naming what it found — the operator's
/// unsaved file survives and nothing is merged.
#[test]
fn an_uncommitted_baseline_tree_refuses_the_application_and_keeps_the_files() {
    let fixture = Fixture::new();
    fixture.green_gate();
    let prepared = fixture.prepare();
    let run = prepared["run"]["id"].as_str().unwrap().to_string();
    devai_json(
        fixture.h(),
        &["merge", "sign", &run, "--rationale", "разбор прочитан"],
    );
    // One tracked edit and one untracked file: exactly what the rollback would
    // destroy, and what the guard must name.
    write(fixture.r(), "docs/base.txt", "edited but not committed\n");
    write(fixture.r(), "docs/unsaved.txt", "unsaved\n");
    let refused = devai_fail(
        fixture.h(),
        &[
            "merge",
            "apply",
            &run,
            "--rationale",
            "вливаю в грязное дерево",
        ],
    );
    assert!(
        refused.contains("незакоммиченные правки") && refused.contains("docs/unsaved.txt"),
        "the refusal names the uncommitted work: {refused}"
    );
    assert_eq!(
        git(fixture.r(), &["rev-parse", "HEAD"]),
        fixture.base,
        "a refused application merged nothing"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.r().join("docs/unsaved.txt")).unwrap(),
        "unsaved\n",
        "the operator's untracked file is still there"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.r().join("docs/base.txt")).unwrap(),
        "edited but not committed\n",
        "the operator's uncommitted edit is still there"
    );
}

mod common;
