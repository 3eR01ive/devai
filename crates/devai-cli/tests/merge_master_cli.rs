//! The MERGE MASTER through the real binary (task 01a1a40a): one queue of
//! accepted branches, one prepared set in its own worktree, three DECLARED
//! mechanical resolutions plus a semantic stop, one human signature and one
//! application act.
//!
//! The fixture is a small repository shaped like the platform's own: a
//! migration manifest with one rung, a dictionary, a generated snapshot and a
//! document. Five accepted tasks carry the five branches of the milestone —
//! one clean, two parallel branches adding the SAME migration step (so the
//! second one must be renumbered at placement), one additive dictionary, one
//! drifted snapshot, one edit that only a human may decide — plus a sixth task
//! whose dependency is not merged yet and therefore waits.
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
    for (k, v) in envs {
        cmd.env(k, v);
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

const VERIFY: &str = r#"#!/bin/sh
set -eu
test -f docs/clean.txt
test -f migrations/003_a.sql
test -f migrations/004_b.sql
test ! -f migrations/003_b.sql
grep -q '^alpha:' config/deps.yaml
grep -q '^beta:' config/deps.yaml
python3 tools/snapshot.py
python3 - <<'PY'
import json
r = json.load(open("migrations/manifest.json"))["rungs"]
froms = [x["from"] for x in r]
assert len(r) == 3, r
assert froms == sorted(set(froms)), froms
assert all(b == a + 1 for a, b in zip(froms, froms[1:])), froms
s = json.load(open("snapshots/registry.json"))
assert s["keys"] == ["alpha", "base", "beta"], s
PY
"#;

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

struct TaskSeed {
    id: devai_core::types::Id,
    branch: String,
}

fn seed_task(store: &devai_store::Store, name: &'static str, accepted_secs: u32) -> TaskSeed {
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
            state: devai_core::types::TaskState::Accepted,
            return_state: None,
            requirements_seq: 1,
            lock_version: 1,
            created_at: at,
            updated_at: at,
        })
        .unwrap();
    TaskSeed {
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
        .find(|i| i["name"] == name)
        .unwrap_or_else(|| panic!("no case named {name} in {view}"))
}

#[test]
fn merge_master_prepares_the_queue_resolves_the_three_templates_and_signs_off() {
    let home = TempDir::new().unwrap();
    let repo = TempDir::new().unwrap();
    let h = home.path();
    let r = repo.path();

    // --- the baseline repository --------------------------------------------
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

    // --- devai home + the DECLARED templates --------------------------------
    devai(h, &["init"]);
    let templates = |check: &str| {
        format!(
            "merge_templates:\n  checks:\n    - name: \"проверки подготовленного дерева\"\n      command: \"{check}\"\n  templates:\n    - name: renumber-step\n      marker: colliding_rank\n      scope:\n        - \"migrations/*.sql\"\n        - \"migrations/manifest.json\"\n      transform: renumber_manifest_step\n      proof: \"номера ступеней непрерывны и не повторяются\"\n      parameters:\n        manifest: \"migrations/manifest.json\"\n        script_dir: \"migrations\"\n    - name: union-additive-entries\n      marker: additive_entries\n      scope:\n        - \"config/*.yaml\"\n      transform: union_added_entries\n      proof: \"обе стороны в итоге\"\n      parameters: {{}}\n    - name: regenerate-snapshot\n      marker: snapshot_drift\n      scope:\n        - \"snapshots/*.json\"\n      transform: regenerate_declared\n      proof: \"пересобран генератором и повторный прогон не меняет файл\"\n      parameters:\n        command: \"python3 tools/snapshot.py\"\n"
        )
    };
    write(
        h,
        "config/workflow/merge-templates.yaml",
        &templates("test -f tools/never.txt"),
    );

    // --- five branches + one waiting task -----------------------------------
    let store = devai_store::Store::open(h).unwrap();
    let rank = seed_task(&store, "Ранг", 1);
    let base_task = seed_task(&store, "Основа", 2);
    let dict = seed_task(&store, "Словарь", 3);
    let snap = seed_task(&store, "Снимок", 4);
    let meaning = seed_task(&store, "Смысл", 5);
    let waiting = seed_task(&store, "Ждёт", 6);
    // The dependency is the OPPOSITE of the acceptance order on purpose: the
    // rank branch was accepted first but must be placed after «Основа».
    store
        .link_task_dependency(
            rank.id,
            base_task.id,
            devai_core::types::DependencyKind::Blocks,
            "fixture",
            Utc::now(),
        )
        .unwrap();
    // A blocker that never got accepted: their work is not in the baseline.
    let blocker = seed_task(&store, "Ещё не принята", 7);
    store
        .link_task_dependency(
            waiting.id,
            blocker.id,
            devai_core::types::DependencyKind::Blocks,
            "fixture",
            Utc::now(),
        )
        .unwrap();
    let blocker_id = blocker.id;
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

    let mut kept: Vec<TempDir> = Vec::new();
    // 1. clean: its own file, the FIRST migration step, one additive entry, a
    //    snapshot update and a meaning edit — all applied without conflict.
    kept.push(branch_with(
        r,
        &base,
        &base_task.branch,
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
    kept.push(branch_with(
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
    kept.push(branch_with(
        r,
        &base,
        &dict.branch,
        &[("config/deps.yaml", "# словарь\nbase: \"b\"\nbeta: \"b\"\n")],
    ));
    // 4. drifted snapshot (its own ungenerated content).
    kept.push(branch_with(
        r,
        &base,
        &snap.branch,
        &[(
            "snapshots/registry.json",
            "{\n  \"keys\": [\n    \"base\",\n    \"beta\"\n  ]\n}\n",
        )],
    ));
    // 5. the same line, a different meaning.
    kept.push(branch_with(
        r,
        &base,
        &meaning.branch,
        &[("docs/message.txt", "limit: 30\n")],
    ));
    // 6. waits: its dependency is not accepted.
    kept.push(branch_with(
        r,
        &base,
        &waiting.branch,
        &[("docs/waiting.txt", "waiting\n")],
    ));

    // Nobody's branch is written by a probe or a preparation (REQ-MM-02 AC1).
    let branches: Vec<String> = [&base_task, &rank, &dict, &snap, &meaning, &waiting]
        .iter()
        .map(|t| t.branch.clone())
        .collect();
    let tips_before: Vec<String> = branches.iter().map(|b| git(r, &["rev-parse", b])).collect();

    // --- the queue ----------------------------------------------------------
    let q1 = devai_json(h, &["merge", "queue", "--workspace", r.to_str().unwrap()]);
    let q2 = devai_json(h, &["merge", "queue", "--workspace", r.to_str().unwrap()]);
    assert_eq!(q1["rows"], q2["rows"], "two reads give the same order");
    let order: Vec<&str> = q1["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        order,
        vec!["Основа", "Ранг", "Словарь", "Снимок", "Смысл", "Ждёт"],
        "the graph orders the queue, acceptance time only breaks ties"
    );
    let waiting_row = q1["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "Ждёт")
        .unwrap();
    assert_eq!(waiting_row["status"], "WAITING");
    assert_eq!(
        waiting_row["wait_on"][0],
        blocker_id.to_string(),
        "the unmet dependency is NAMED"
    );

    // --- a red gate blocks the signature ------------------------------------
    let red = devai_json(h, &["merge", "prepare", "--workspace", r.to_str().unwrap()]);
    assert_eq!(red["totals"]["prepared"], 4, "{red}");
    assert_eq!(red["totals"]["stopped"], 1, "{red}");
    assert_eq!(red["totals"]["waiting"], 1, "{red}");
    assert_eq!(red["button"]["available"], false);
    assert!(
        red["button"]["reason"]
            .as_str()
            .unwrap()
            .contains("не зелёные проверки"),
        "{}",
        red["button"]["reason"]
    );
    let refused = devai_fail(
        h,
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
        git(r, &["rev-parse", "HEAD"]),
        base,
        "preparing never moves the baseline"
    );

    // --- the gate is DATA: declared green, the next preparation is green ----
    write(
        h,
        "config/workflow/merge-templates.yaml",
        &templates("sh tools/verify.sh"),
    );
    let prepared = devai_json(h, &["merge", "prepare", "--workspace", r.to_str().unwrap()]);
    let run_id = prepared["run"]["id"].as_str().unwrap().to_string();
    assert_ne!(
        run_id,
        red["run"]["id"].as_str().unwrap(),
        "a changed gate is a new set"
    );
    assert_eq!(prepared["reused"], false);
    assert_eq!(prepared["totals"]["prepared"], 4, "{prepared}");
    assert_eq!(prepared["totals"]["stopped"], 1, "{prepared}");
    assert_eq!(prepared["totals"]["waiting"], 1, "{prepared}");
    assert!(
        prepared["run"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["ok"] == true),
        "checks: {}",
        prepared["run"]["checks"]
    );

    // --- the same set twice is the SAME run ---------------------------------
    let again = devai_json(h, &["merge", "prepare", "--workspace", r.to_str().unwrap()]);
    assert_eq!(again["reused"], true);
    assert_eq!(again["run"]["id"].as_str().unwrap(), run_id);

    let show = devai_json(h, &["merge", "show", &run_id]);
    assert_eq!(show["run"]["status"], "PREPARED");
    assert_eq!(show["button"]["available"], false);
    assert!(
        show["button"]["reason"]
            .as_str()
            .unwrap()
            .contains("сначала подпишите"),
        "{}",
        show["button"]["reason"]
    );

    // Classes are exactly the three, one per declared template on the two
    // parallel branches, plus clean and semantic.
    let clean = item(&show, "Основа");
    assert_eq!(clean["class"], "clean");
    assert_eq!(clean["template"], serde_json::Value::Null);
    let renamed = item(&show, "Ранг");
    assert_eq!(renamed["class"], "mechanical");
    assert_eq!(renamed["template"], "renumber-step");
    let union = item(&show, "Словарь");
    assert_eq!(union["template"], "union-additive-entries");
    let snapshot = item(&show, "Снимок");
    assert_eq!(snapshot["template"], "regenerate-snapshot");
    let semantic = item(&show, "Смысл");
    assert_eq!(semantic["class"], "semantic");
    assert_eq!(semantic["status"], "STOPPED");
    assert!(
        semantic["question"]["text"]
            .as_str()
            .unwrap()
            .contains("прочтение"),
        "the stop carries a human question with a proposal"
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

    let tips_after: Vec<String> = branches.iter().map(|b| git(r, &["rev-parse", b])).collect();
    assert_eq!(
        tips_after, tips_before,
        "preparation writes no task branch — only its own preview"
    );

    // The prepared tree carries the mechanical results; the baseline does not.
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
        !r.join("docs/clean.txt").exists(),
        "the baseline working tree was never written"
    );
    assert_eq!(git(r, &["rev-parse", "HEAD"]), base);

    // --- the human signature, then a baseline that moves --------------------
    let signed = devai_json(
        h,
        &[
            "merge",
            "sign",
            &run_id,
            "--rationale",
            "разбор всех случаев прочитан",
        ],
    );
    assert_eq!(signed["run"]["status"], "SIGNED");
    assert_eq!(
        git(r, &["rev-parse", "HEAD"]),
        base,
        "signing merges nothing"
    );
    write(r, "docs/after.txt", "another change\n");
    git_ok(r, &["add", "-A"]);
    commit(r, "operator moved the baseline");
    let moved = git(r, &["rev-parse", "HEAD"]);
    let drift = devai_fail(
        h,
        &[
            "merge",
            "apply",
            &run_id,
            "--rationale",
            "пробую влить подписанный набор",
        ],
    );
    assert!(
        drift.contains("сдвинулась после подписи"),
        "the drift refusal names the cause: {drift}"
    );
    assert_eq!(
        git(r, &["rev-parse", "HEAD"]),
        moved,
        "a refused apply changes nothing"
    );

    // --- a fresh preview on the moved baseline, signed and applied ----------
    let rebuilt = devai_json(h, &["merge", "prepare", "--workspace", r.to_str().unwrap()]);
    let new_run = rebuilt["run"]["id"].as_str().unwrap().to_string();
    assert_ne!(new_run, run_id);
    assert_eq!(rebuilt["run"]["base_head"], moved);
    assert_eq!(rebuilt["totals"]["prepared"], 4, "{rebuilt}");
    devai_json(
        h,
        &[
            "merge",
            "sign",
            &new_run,
            "--rationale",
            "пересобранный набор прочитан",
        ],
    );
    let applied = devai_json(
        h,
        &[
            "merge",
            "apply",
            &new_run,
            "--rationale",
            "вливаю подписанный набор",
        ],
    );
    let merged_cases = applied["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["status"] == "MERGED")
        .count();
    assert_eq!(
        merged_cases, 4,
        "the applied set shows what was merged: {applied}"
    );
    let preview_head = applied["preview_head"].as_str().unwrap().to_string();
    assert_eq!(
        git(r, &["rev-parse", "HEAD"]),
        preview_head,
        "the baseline advanced exactly to the prepared tree"
    );
    assert!(r.join("docs/clean.txt").exists());
    assert!(r.join("migrations/004_b.sql").exists());
    assert!(
        r.join("docs/after.txt").exists(),
        "the moved baseline change survived"
    );

    // A second apply refuses; the decisions were written ONCE per case.
    let twice = devai_fail(
        h,
        &[
            "merge",
            "apply",
            &new_run,
            "--rationale",
            "повторное вливание",
        ],
    );
    assert!(twice.contains("уже влит"), "{twice}");
    let store = devai_store::Store::open(h).unwrap();
    let merged_decisions: Vec<_> = [base_task.id, rank.id, dict.id, snap.id, meaning.id]
        .iter()
        .map(|id| {
            store
                .list_decisions(*id)
                .unwrap()
                .into_iter()
                .filter(|d| d.kind == devai_core::types::decision_kind::REWORK_MERGE)
                .count()
        })
        .collect();
    assert_eq!(
        merged_decisions,
        vec![1, 1, 1, 1, 0],
        "one decision per merged case, none for the stopped one"
    );
    // The stopped task was NOT returned, cancelled or otherwise moved.
    assert_eq!(
        store.get_task(&meaning.id.to_string()).unwrap().state,
        devai_core::types::TaskState::Accepted,
        "a semantic stop is a property of the merge, not a defect of the task"
    );

    // The queue now holds only the row that waits.
    let after = devai_json(h, &["merge", "queue", "--workspace", r.to_str().unwrap()]);
    let names: Vec<&str> = after["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["Смысл", "Ждёт"],
        "the stopped branch stays in the queue; the merged five are gone: {after}"
    );
    assert_eq!(after["rows"][0]["status"], "STOPPED");

    // --- a question addressed to the RUN ------------------------------------
    let answer = devai_json(
        h,
        &[
            "merge",
            "answer",
            &run_id,
            "--task",
            &meaning.id.to_string(),
            "--answer",
            "оставить прочтение подготовленного набора",
        ],
    );
    // The answered run keeps its own state (this one already needed a rebuild);
    // what changed is the QUESTION: it is answered with the operator's words.
    // A role run may READ the prepared set, never sign or apply it: the session
    // provenance is the refusal, not a claim in the text (REQ-MM-09 constraint).
    let as_role = devai_fail_with_env(
        h,
        &[
            "merge",
            "apply",
            &run_id,
            "--rationale",
            "роль пытается влить сама",
        ],
        &[("DEVAI_EVIDENCE_DIR", "/tmp/devai-role-evidence")],
    );
    assert!(
        as_role.contains("акт человека"),
        "the role session is refused as human-only: {as_role}"
    );

    let questions = answer["questions"].as_array().unwrap();
    let answered = questions
        .iter()
        .find(|q| q["status"] == "ANSWERED")
        .expect("the semantic stop's question is answered");
    assert_eq!(
        answered["answer"],
        "оставить прочтение подготовленного набора"
    );
    assert_eq!(answered["answered_by"], "merge-human");
    assert!(
        store.get_task(&meaning.id.to_string()).unwrap().state
            == devai_core::types::TaskState::Accepted
    );
}

mod common;
