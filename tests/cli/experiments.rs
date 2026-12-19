use super::support::*;
use std::time::{Duration, Instant};

#[test]
fn jobs_distinguishes_queries_from_actions_and_accepts_build_flags_before_submit() {
    let p = Project::new("jobs-help");
    assert!(p.ok(&["jobs", "--help"]).contains("jobs submit"));
    for args in [
        &["--release", "jobs", "submit", "--help"][..],
        &["jobs", "--release", "submit", "--help"],
        &["help", "jobs", "submit"],
    ] {
        assert!(p.ok(args).contains("--array"));
    }
    for args in [
        &["jobs", "--json", "submit"][..],
        &["jobs", "123", "cancel", "321"],
        &["jobs", "--builds", "logs"],
    ] {
        assert!(p.fails(args).contains("after the subcommand"));
    }
    assert!(!p.exists(".easypp-experiments"));
}

fn submit(p: &Project, args: &[&str]) -> String {
    let output = Command::new(easypp())
        .current_dir(&p.dir)
        .env_remove("SLURM_JOB_ID")
        .env_remove("SLURM_CLUSTER_NAME")
        .env_remove("SLURM_CONF")
        .args(["jobs", "submit"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn wait(p: &Project, id: &str, state: &str) -> String {
    let start = Instant::now();
    loop {
        let out = p.ok(&["jobs", id]);
        if out.contains(state) {
            return out;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30) && !out.contains("FAILED"),
            "{out}\n{:?}",
            text(&p.run(&["jobs", "logs", id]))
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn local_jobs_preserve_arguments_logs_and_exit_codes() {
    let p = Project::temporary("local-job");
    p.write(
        "src/bin/check.c",
        r#"#include <stdio.h>
int main(int argc, char **argv){printf("%s/%d\n",argv[1],argc);return 7;}"#,
    );
    let id = submit(
        &p,
        &["--release", "--backend", "local", "--", "two words", ""],
    );
    assert!(id.starts_with("local-"));
    assert!(wait(&p, &id, "FAILED").contains("exit=7"));
    assert!(p.ok(&["jobs", "logs", &id]).contains("two words/3"));
    assert!(p.ok(&["jobs", "logs"]).contains("two words/3"));
    assert!(p.ok(&["jobs"]).contains(&id));
    p.fails(&["jobs", "cancel", &id]);
    p.fails(&["jobs", "cancel", "local-../../bad"]);
}

#[test]
fn local_array_cancellation_and_backend_override() {
    let p = Project::temporary("local-array");
    p.write("easypp.conf", "[environment.hpc.slurm]\nnodes = 2\n");
    p.write(
        "src/bin/check.c",
        r#"#include <unistd.h>
#include <stdio.h>
#include <stdlib.h>
int main(void){
   int i = atoi(getenv("SLURM_ARRAY_TASK_ID"));
   printf("task %d\n",i);
   fflush(stdout);
   if (!i) sleep(60);
}"#,
    );
    let id = submit(
        &p,
        &[
            "--release",
            "--backend",
            "local",
            "--environment",
            "hpc",
            "--array",
            "0-4:2%1",
        ],
    );
    let first = format!("{id}_0");
    let last = format!("{id}_4");
    wait(&p, &first, "RUNNING");
    p.fails(&["jobs", "archive", &id, "--remove"]);
    assert!(p.ok(&["jobs", &last]).contains("PENDING"));
    p.fails(&["jobs", "cancel", &format!("{id}_1")]);
    p.ok(&["jobs", "cancel", &last]);
    p.ok(&["jobs", "cancel", &first]);
    wait(&p, &last, "CANCELLED");
    assert!(p.ok(&["jobs", &first]).contains("CANCELLED"));
    assert!(
        p.ok(&["jobs", "logs", &format!("{id}_2")])
            .contains("task 2")
    );
    p.fails(&[
        "jobs",
        "submit",
        "--backend",
        "local",
        "--array",
        "1-100000000",
    ]);
}

#[test]
fn slurm_errors_never_fall_back_to_local_execution() {
    let p = Project::temporary("backend");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    let missing = |args: &[&str]| {
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("empty"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            !out.status.success() && text(&out).contains("sbatch"),
            "{}",
            text(&out)
        );
    };
    missing(&["jobs", "submit", "--backend", "slurm"]);
    p.write("easypp.conf", "[environment.hpc.slurm]\nnodes=1\n");
    missing(&["jobs", "submit", "--environment", "hpc"]);
    assert!(!p.exists("build"));
    p.ok(&["run", "--backend", "local", "--release"]);
}

#[test]
fn queued_tasks_use_frozen_inputs_and_detect_tampering() {
    let p = Project::temporary("freeze");
    p.write(
        "src/bin/check.c",
        r#"#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
int main(void){
    if (!atoi(getenv("SLURM_ARRAY_TASK_ID"))) sleep(60);
    FILE *f = fopen("data/input", "r");
    printf("input=%c env=%s\n", fgetc(f), getenv("FROM_FILE"));
    fclose(f);
}"#,
    );
    p.write("data/input", "A");
    p.write("build/stale", "ignore");
    p.write(".easypp-runtime/bin/app", "local run");
    p.write("settings", "FROM_FILE=before\n");
    let id = submit(
        &p,
        &[
            "--release",
            "--backend",
            "local",
            "--array",
            "0-1%1",
            "--env",
            "settings",
        ],
    );
    let dir = p.dir.join(".easypp-experiments").join(&id);
    assert!(!dir.join("source/build").exists());
    assert!(!dir.join("source/.easypp-runtime").exists());
    assert!(
        dir.join("source/data/input")
            .metadata()
            .unwrap()
            .permissions()
            .readonly()
    );
    wait(&p, &format!("{id}_0"), "RUNNING");
    p.write("src/bin/check.c", "#error changed after submit");
    p.write("settings", "FROM_FILE=after\n");
    p.write("data/input", "B");
    p.ok(&["jobs", "cancel", &format!("{id}_0")]);
    let second = format!("{id}_1");
    wait(&p, &second, "COMPLETED");
    assert!(
        p.ok(&["jobs", "logs", &second])
            .contains("input=A env=before")
    );

    p.write(
        "src/bin/check.c",
        "#include <unistd.h>\nint main(void){ sleep(60); }",
    );
    let id = submit(&p, &["--release", "--backend", "local", "--array", "0-1%1"]);
    let first = format!("{id}_0");
    wait(&p, &first, "RUNNING");
    fs::write(
        p.dir
            .join(".easypp-experiments")
            .join(&id)
            .join("source/extra"),
        "tampering",
    )
    .unwrap();
    let second = format!("{id}_1");
    p.ok(&["jobs", "cancel", &first]);
    wait(&p, &second, "FAILED");
    assert!(
        p.ok(&["jobs", "logs", &second])
            .contains("SHA-256 verification")
    );
}

#[test]
fn queued_tasks_reject_replaced_launch_files() {
    let p = Project::temporary("launch-integrity");
    p.write(
        "src/bin/check.c",
        "#include <unistd.h>\nint main(void){ sleep(60); }",
    );
    let id = submit(&p, &["--release", "--backend", "local", "--array", "0-1%1"]);
    let first = format!("{id}_0");
    let start = Instant::now();
    while !text(&p.run(&["jobs", "logs", &first])).contains("Running") {
        assert!(start.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(50));
    }
    let launches = p.dir.join(".easypp-experiments").join(&id).join("launches");
    let bundle = fs::read_dir(launches)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    // Replace the directory entry without changing a running executable.
    fs::copy("/bin/true", bundle.join("replacement")).unwrap();
    fs::rename(bundle.join("replacement"), bundle.join("bin/check")).unwrap();
    p.ok(&["jobs", "cancel", &first]);
    let second = format!("{id}_1");
    wait_for_idle(&p);
    assert!(p.ok(&["jobs", &second]).contains("FAILED"));
    let log = p.ok(&["jobs", "logs", &second]);
    assert!(
        log.contains("SHA-256 verification") && log.contains("bin/check"),
        "{log}"
    );
}

#[test]
fn broken_source_links_fail_before_queueing() {
    let p = Project::temporary("linked-input");
    p.write("src/bin/test.c", "int main(void){}");
    std::os::unix::fs::symlink("/missing", p.dir.join("src/external")).unwrap();
    assert!(
        p.fails(&["jobs", "submit", "--backend", "local"])
            .contains("symlink")
    );
}

#[test]
fn worker_snapshot_failure_never_publishes_a_job() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("snapshot-worker");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    let id = submit(&p, &["--backend", "local", "--release", "--jobs", "1"]);
    wait(&p, &id, "COMPLETED");
    wait_for_idle(&p);
    let history = p.dir.join(".easypp-experiments");
    let worker = history.join(&id).join("easypp");
    fs::set_permissions(worker, fs::Permissions::from_mode(0o400)).unwrap();
    for jobs in ["2", "1"] {
        let error = p.fails(&[
            "jobs",
            "submit",
            "--backend",
            "local",
            "--release",
            "--jobs",
            jobs,
        ]);
        assert!(error.contains("invalid experiment object"), "{error}");
    }
    let jobs = fs::read_dir(history)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().as_encoded_bytes().starts_with(b"local-"))
        .count();
    assert_eq!(jobs, 1);
}

#[test]
fn provenance_tracks_actual_build_and_source_changes() {
    let p = Project::temporary("provenance");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    let inspect = || {
        let id = submit(
            &p,
            &[
                "--backend",
                "local",
                "--release",
                "check",
                "--",
                "two words",
            ],
        );
        wait(&p, &id, "COMPLETED");
        let out = p.run(&["jobs", &id, "--json"]);
        assert!(out.status.success(), "{}", text(&out));
        let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let job = &data[0]["submission"];
        let task = &data[0]["tasks"][0];
        assert_eq!(job["backend"], "local");
        assert_eq!(job["target"], "check");
        assert_eq!(
            job["run_args"].as_array().unwrap().last().unwrap(),
            "two words"
        );
        assert_eq!(task["execution"]["exit"], 0);
        assert!(task["execution"]["usage"]["max_rss_kib"].as_u64().unwrap() > 0);
        assert!(
            task["build"]["compilers"]["c"]["version"].is_string(),
            "{task}"
        );
        let key = task["execution"]["build_key"].as_str().unwrap();
        let staged = Path::new(data[0]["directory"].as_str().unwrap())
            .join("launches")
            .join(key)
            .join("bin/check");
        assert_eq!(
            task["build"]["executable_sha256"],
            easypp_core::generated::digest(&staged).unwrap()
        );
        job["sha256"].clone()
    };
    let original = inspect();
    assert_eq!(original, inspect());
    p.write("src/bin/check.c", "int main(void){return 0;} // update");
    assert_ne!(original, inspect());
    p.ok(&["clean"]);
    let history: serde_json::Value =
        serde_json::from_slice(&p.run(&["jobs", "--json"]).stdout).unwrap();
    assert_eq!(history.as_array().unwrap().len(), 3);
}

#[test]
fn slurm_accounting_separates_repeated_job_ids_by_cluster() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("cluster-history");
    p.write(
        "easypp.conf",
        "[environment.hpc.slurm]\nnodes = 3\ncpus_per_task = 6\n",
    );
    p.write("src/bin/check.c", "int main(void){return 0;}");
    p.write(
        "tools/sbatch",
        r#"#!/bin/sh
case "$*" in *--cpus-per-task=6*) ;; *) exit 5 ;; esac
case "$*" in *--array=*) id=51 ;; *) id=50 ;; esac
if [ "$SITE" = iris ]; then echo "$id;iris"; else echo "$id"; fi
"#,
    );
    p.write("tools/scontrol", "#!/bin/sh\necho 'ClusterName = aion'\n");
    p.write(
        "tools/sacct",
        r#"#!/bin/sh
echo '50|COMPLETED|0:0|1|0||1|easypp|iris'
echo '50|COMPLETED|0:0|2|0||1|easypp|aion'
echo '51_0|COMPLETED|0:0|10|0||1|easypp|iris'
echo '51_0|FAILED|1:0|20|0||1|easypp|aion'
echo '51_0.0|FAILED|1:0|20|0|21K|1|easypp|aion'
echo '51_0.0|COMPLETED|0:0|10|0|11K|1|easypp|iris'
"#,
    );
    for tool in ["sbatch", "sacct", "scontrol"] {
        fs::set_permissions(
            p.dir.join("tools").join(tool),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let run = |site: &str, args: &[&str]| {
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("SITE", site)
            .env("PATH", p.dir.join("tools"))
            .env_remove("SLURM_CLUSTERS")
            .env_remove("SLURM_CLUSTER_NAME")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        out.stdout
    };
    for site in ["iris", "aion"] {
        assert_eq!(run(site, &["jobs", "submit", "--array", "0"]), b"51\n");
    }
    let fetch = || -> serde_json::Value {
        serde_json::from_slice(&run("", &["jobs", "51_0", "--json"])).unwrap()
    };
    let live = fetch();
    let jobs = live.as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    for (cluster, state, rss) in [("iris", "COMPLETED", "11K"), ("aion", "FAILED", "21K")] {
        let job = jobs
            .iter()
            .find(|j| j["submission"]["cluster"] == cluster)
            .unwrap();
        let task = &job["tasks"][0]["execution"];
        assert_eq!(task["state"], state);
        assert_eq!(task["usage"]["steps"]["0"]["max_rss"], rss);
        assert_eq!(job["preparation"]["execution"]["usage"]["cluster"], cluster);
        assert_eq!(job["submission"]["build_cluster"], cluster);
        assert_eq!(job["submission"]["project_environment"], "hpc");
    }
    // A login node may only return accounting for its own cluster.
    p.write("tools/sacct", "#!/bin/sh\necho '51_0|FAILED|1:0|20|0||1|easypp|aion'\necho '51_0.0|FAILED|1:0|20|0|21K|1|easypp|aion'\n");
    assert_eq!(fetch(), live);
    p.remove("tools/sacct");
    assert_eq!(fetch(), live);

    // Reusing a number on the same cluster leaves no unique match, even
    // if sacct only returns one result. Preserve the earlier terminal state.
    assert_eq!(run("iris", &["jobs", "submit", "--array", "0"]), b"51\n");
    p.write("tools/sacct", "#!/bin/sh\necho '50|FAILED|1:0|3|0||1|easypp|iris'\necho '51_0|CANCELLED|1:0|2|0||1|easypp|iris'\n");
    fs::set_permissions(p.dir.join("tools/sacct"), fs::Permissions::from_mode(0o755)).unwrap();
    let history = fetch();
    let rows = history.as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for saved in jobs {
        assert!(rows.contains(saved));
    }
    let pending = rows.iter().find(|job| !jobs.contains(job)).unwrap();
    assert_eq!(pending["tasks"][0]["execution"]["state"], "PENDING");
    assert_eq!(pending["preparation"]["execution"]["state"], "PENDING");
}

#[test]
fn slurm_cancel_checks_the_project_cluster_before_invoking_scancel() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("cancel-cluster");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    p.write(
        "tools/sbatch",
        "#!/bin/sh\ncase $* in *--array=*) echo '89;iris';; *) echo '88;iris';; esac\n",
    );
    p.write("tools/scancel", "#!/bin/sh\necho \"$*\" >> cancelled\n");
    for tool in ["sbatch", "scancel"] {
        fs::set_permissions(
            p.dir.join("tools").join(tool),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let run = |cluster: &str, args: &[&str]| {
        Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("tools"))
            .env("SLURM_CLUSTERS", cluster)
            .env_remove("SLURM_CLUSTER_NAME")
            .args(args)
            .output()
            .unwrap()
    };
    let submit = || {
        assert!(
            run("iris", &["jobs", "submit", "--array", "0-2"])
                .status
                .success()
        )
    };
    submit();
    for job in ["88", "89", "89_0"] {
        let out = run("aion", &["jobs", "cancel", job]);
        assert!(!out.status.success());
        assert!(text(&out).contains("iris") && text(&out).contains("aion"));
    }
    for target in ["", "iris,aion", "all"] {
        assert!(!run(target, &["jobs", "cancel", "89"]).status.success());
    }
    // Unknown and older jobs have no recorded cluster to compare against.
    for target in ["iris,aion", "ALL"] {
        assert!(!run(target, &["jobs", "cancel", "123"]).status.success());
    }
    assert!(!run("iris", &["jobs", "cancel", "89_3"]).status.success());
    assert!(!p.exists("cancelled"));
    assert!(run("iris", &["jobs", "cancel", "89_0"]).status.success());
    submit();
    let out = run("iris", &["jobs", "cancel", "89_0"]);
    assert!(!out.status.success() && text(&out).contains("ambiguous"));
    assert_eq!(
        fs::read_to_string(p.dir.join("cancelled")).unwrap(),
        "--name=easypp 89_0\n"
    );
}

#[test]
fn slurm_provenance_keeps_scheduler_accounting_after_the_queue_disappears() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("batch-accounting");
    p.write("src/bin/check.c", "#error no login-node build");
    p.write(
        "tools/sbatch",
        "#!/bin/sh\ncase $* in *--array=*) echo 321;; *) echo 320;; esac\n",
    );
    p.write(
        "tools/sacct",
        r#"#!/bin/sh
case "$*" in *--jobs=321_0,320) ;; *) exit 4 ;; esac
echo '320|COMPLETED|0:0|3|00:02.321||2|easypp|iris'
echo '321_0|COMPLETED|0:0|10|00:09.034||4|easypp|iris'
echo '321_0.0|COMPLETED|0:0|3|00:01.919|92172K|2|easypp|iris'
"#,
    );
    for tool in ["sbatch", "sacct"] {
        fs::set_permissions(
            p.dir.join("tools").join(tool),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let run = |args: &[&str]| {
        let result = Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("tools"))
            .env_remove("SLURM_CLUSTERS")
            .env_remove("SLURM_CLUSTER_NAME")
            .args(args)
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", text(&result));
        String::from_utf8(result.stdout).unwrap()
    };
    assert_eq!(run(&["jobs", "submit", "--array", "0-2,300"]), "321\n");
    let first: serde_json::Value =
        serde_json::from_str(&run(&["jobs", "321_0", "--json"])).unwrap();
    let dir = Path::new(first[0]["directory"].as_str().unwrap());
    assert_eq!(
        first[0]["preparation"].get("build"),
        Some(&serde_json::Value::Null)
    );
    assert!(!dir.join("0.slurm.json").exists());
    // Older versions saved accounting in individual task files.
    fs::write(
        dir.join("2.json"),
        r#"{"state":"RUNNING","allocation":{"SLURM_CLUSTER_NAME":"iris"}}"#,
    )
    .unwrap();
    fs::write(
        dir.join("2.slurm.json"),
        r#"{"state":"TIMEOUT","elapsed_seconds":12}"#,
    )
    .unwrap();
    // A later poll can see a different subset of the array.
    p.write(
        "tools/sacct",
        r#"#!/bin/sh
echo '321_1|CANCELLED by 42|0:0|0|00:00:00||0|easypp|iris'
echo '321_2|COMPLETED|0:0|3|00:00:01||2|easypp|aion'
echo '321_300|COMPLETED|0:0|23|00:00:10||2|easypp|iris'
"#,
    );
    for _ in 0..2 {
        let data: serde_json::Value =
            serde_json::from_str(&run(&["jobs", "321", "--json"])).unwrap();
        assert_eq!(
            data[0]["preparation"]["execution"]["usage"]["total_cpu"],
            "00:02.321"
        );
        let tasks = &data[0]["tasks"];
        assert_eq!(
            tasks[0]["execution"]["usage"]["steps"]["0"]["max_rss"],
            "92172K"
        );
        assert_eq!(tasks[1]["execution"]["state"], "CANCELLED");
        assert_eq!(tasks[2]["execution"]["state"], "TIMEOUT");
        assert_eq!(tasks[3]["elapsed_seconds"], 23);
        assert!(!dir.join("1.slurm.json").exists());
        assert_eq!(data[0]["submission"]["target"], "check");
        if p.exists("tools/sacct") {
            p.remove("tools/sacct");
        }
    }
}

#[test]
fn automatic_local_selection_and_interrupted_worker_history() {
    let p = Project::temporary("local-auto");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    // No scheduler or compiler is available on this simulated laptop.
    let output = Command::new(easypp())
        .current_dir(&p.dir)
        .env_clear()
        .env("PATH", p.dir.join("empty"))
        .env("HOME", &p.dir)
        .args(["jobs", "submit"])
        .arg("--no-provision")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let id = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    assert!(id.starts_with("local-"));
    wait(&p, &id, "FAILED");
    // Simulate the last record left on disk after a system crash.
    p.write(
        &format!(".easypp-experiments/{id}/main.json"),
        r#"{"state":"RUNNING"}"#,
    );
    wait(&p, &id, "INTERRUPTED");
    p.fails(&["jobs", "cancel", &id]);

    // Older submitters could be killed after publishing job.json but before
    // creating worker.log. Other submissions must still be readable.
    let history = p.dir.join(".easypp-experiments");
    let mut job = read_json(history.join(&id).join("job.json"));
    job["id"] = "local-unstarted".into();
    p.write(
        ".easypp-experiments/local-unstarted/job.json",
        &job.to_string(),
    );
    let report = p.run(&["jobs", "--json"]);
    assert!(report.status.success(), "{}", text(&report));
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(
        jobs.iter()
            .all(|job| job["tasks"][0]["execution"]["state"] == "INTERRUPTED")
    );
    p.fails(&["jobs", "cancel", "local-unstarted"]);
    p.fails(&["jobs", "archive", "local-unstarted", "--remove"]);
}

#[test]
fn ambiguous_sbatch_success_retains_the_queued_snapshot() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("batch-wrapper");
    p.write("src/bin/check.c", "int main(void){}");
    p.write(
        "tools/sbatch",
        "#!/bin/sh\necho called >> ../calls\nprintf '%s\\n' \"$RESPONSE\"\n",
    );
    fs::set_permissions(
        p.dir.join("tools/sbatch"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let history = p.dir.join(".easypp-experiments");
    for (n, response) in [
        "site banner\n123",
        "123;iris\n124;iris",
        "123;iris;extra",
        "0123",
        "4294967295",
    ]
    .iter()
    .enumerate()
    {
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("tools"))
            .env("RESPONSE", response)
            .args(["jobs", "submit", "--array", "0-1"])
            .output()
            .unwrap();
        assert!(
            !out.status.success() && text(&out).contains("Check squeue"),
            "{response:?} {}",
            text(&out)
        );
        // Never submit an array against an ambiguous preparation ID.
        assert_eq!(
            fs::read_to_string(p.dir.join("../calls"))
                .unwrap()
                .lines()
                .count(),
            n + 1
        );
        assert_eq!(
            fs::read_dir(&history)
                .unwrap()
                .flatten()
                .filter(|e| e.path().join("source/src/bin/check.c").is_file())
                .count(),
            n + 1
        );
    }
}

#[test]
fn completed_local_arrays_group_task_records_and_keep_individual_logs() {
    let p = Project::temporary("grouped-tasks");
    p.write(
        "src/bin/check.c",
        r#"#include <stdio.h>
#include <stdlib.h>
int main(void) {
    int i = atoi(getenv("SLURM_ARRAY_TASK_ID"));
    printf("index %d\n", i);
    return i == 256 ? 7 : 0;
}"#,
    );
    let id = submit(
        &p,
        &[
            "--backend",
            "local",
            "--array",
            "0-2,256-257%2",
            "--release",
        ],
    );
    wait(&p, &format!("{id}_257"), "COMPLETED");
    wait_for_idle(&p);
    let dir = p.dir.join(".easypp-experiments").join(&id);
    assert!(!dir.join("0.json").exists() && !dir.join("256.json").exists());
    let report = |key: &str| -> serde_json::Value {
        serde_json::from_slice(&p.run(&["jobs", key, "--json"]).stdout).unwrap()
    };
    let all = report(&id);
    let tasks = all[0]["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 5);
    assert_eq!(tasks[3]["execution"]["exit"], 7);
    assert_eq!(tasks[3]["execution"]["state"], "FAILED");
    assert!(tasks[3]["build"]["executable_sha256"].is_string());
    let key = format!("{id}_256");
    assert_eq!(report(&key)[0]["tasks"][0], tasks[3]);
    assert!(p.ok(&["jobs", "logs", &key]).contains("index 256"));
    let builds: serde_json::Value =
        serde_json::from_slice(&p.run(&["jobs", "--builds", &key, "--json"]).stdout).unwrap();
    assert_eq!(builds[0]["build"], tasks[3]["build"]);
    assert_eq!(p.ok(&["jobs", "--builds", &id]).lines().count(), 1);
    // Older reports have no counters. Never interpret missing data as a cache hit.
    let path = dir
        .join("launches")
        .join(builds[0]["build_key"].as_str().unwrap())
        .join("build.json");
    let mut legacy = builds[0]["build"].clone();
    legacy.as_object_mut().unwrap().remove("work");
    fs::write(path, legacy.to_string()).unwrap();
    assert!(p.ok(&["jobs", "--builds", &id]).contains("work unknown"));
}

#[test]
fn concurrent_local_tasks_plan_generators_only_once() {
    if !have("python3") {
        return;
    }
    let p = Project::temporary("batch-generator");
    p.write("src/bin/check.c", "int main(void) { return 0; }");
    // An untracked plan runs on every discovery. Only the worker building
    // the shared launch plan should discover this project.
    p.write(
        "easypp/generate.py",
        r#"from pathlib import Path
Path("build/planned").touch(exist_ok=False)
print("[]")
"#,
    );
    let id = submit(&p, &["--backend", "local", "--array", "0-3%4", "--release"]);
    for i in 0..4 {
        wait(&p, &format!("{id}_{i}"), "COMPLETED");
    }
    let builds = cache_dirs(&p.dir.join(".easypp-experiments"));
    assert_eq!(builds.len(), 1);
    assert!(builds[0].join("build/planned").is_file());
}

#[test]
fn arrays_share_inputs_and_builds_but_keep_private_output() {
    use std::os::unix::fs::MetadataExt;
    let p = Project::temporary("batch-sharing");
    p.write(
        "src/bin/check.c",
        r#"#include <stdio.h>
#include <stdlib.h>
int main(void) {
    FILE *f = fopen("data/input", "r");
    FILE *out = fopen("result","wx");
    if (!f || !out) return 2;
    fprintf(out, "%c-%s",fgetc(f),getenv("SLURM_ARRAY_TASK_ID"));
    return fclose(out);
}"#,
    );
    p.write("data/input", "A");
    for i in 0..64 {
        p.write(&format!("data/part-{i}"), &i.to_string());
    }
    let id = submit(&p, &["--backend", "local", "--array", "0-2%2", "--release"]);
    let dir = p.dir.join(".easypp-experiments").join(&id);
    let input = fs::metadata(dir.join("source/data/input")).unwrap();
    for index in 0..3 {
        wait(&p, &format!("{id}_{index}"), "COMPLETED");
        let work = dir.join(format!("{index}.work"));
        assert_eq!(
            fs::read_to_string(work.join("result")).unwrap(),
            format!("A-{index}")
        );
        assert_eq!(
            input.ino(),
            fs::metadata(work.join("data/input")).unwrap().ino()
        );
        assert!(
            fs::metadata(work.join("data"))
                .unwrap()
                .permissions()
                .readonly()
        );
        assert!(!work.join("build").exists());
    }
    assert_eq!(fs::metadata(dir.join("tree.sha256")).unwrap().len(), 64);
    let launch = fs::read_dir(dir.join("launches"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(launch.len(), 1);
    let executable = launch[0].path().join("bin/check");
    assert!(executable.metadata().unwrap().permissions().readonly());
    for i in 0..3 {
        let log = p.ok(&["jobs", "logs", &format!("{id}_{i}")]);
        assert!(log.contains(&executable.display().to_string()), "{log}");
    }
    let builds = p.dir.join(".easypp-experiments/builds");
    assert_eq!(fs::read_dir(&builds).unwrap().count(), 1);
    let next = submit(
        &p,
        &[
            "--backend",
            "local",
            "--array",
            "0",
            "--release",
            "--",
            "different parameter",
        ],
    );
    wait(&p, &next, "COMPLETED");
    assert_eq!(fs::read_dir(&builds).unwrap().count(), 1);
    assert!(
        !p.ok(&["jobs", "logs", &format!("{next}_0")])
            .contains("Compiling src/")
    );
    p.write("data/input", "B");
    let changed = submit(&p, &["--backend", "local", "--array", "0", "--release"]);
    wait(&p, &changed, "COMPLETED");
    assert_eq!(fs::read_dir(builds).unwrap().count(), 2);
}

#[test]
fn history_and_log_readers_reject_symlinks() {
    use std::os::unix::fs::symlink;
    let p = Project::temporary("batch-read");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    p.write("private", "unrelated output");
    symlink("private", p.dir.join("slurm-42.out")).unwrap();
    assert!(
        !p.fails(&["jobs", "logs", "42"])
            .contains("unrelated output")
    );
    let id = submit(&p, &["--backend", "local", "--release"]);
    wait(&p, &id, "COMPLETED");
    let dir = p.dir.join(".easypp-experiments").join(&id);
    fs::rename(dir.join("job.json"), dir.join("saved.json")).unwrap();
    symlink("saved.json", dir.join("job.json")).unwrap();
    p.fails(&["jobs", &id, "--json"]);
    fs::rename(dir.join("saved.json"), dir.join("job.json")).unwrap();
    fs::rename(&dir, p.dir.join("moved")).unwrap();
    symlink("../moved", &dir).unwrap();
    p.fails(&["jobs", "logs", &id]);
}

#[test]
fn slurm_logs_are_private_to_each_submission_even_when_ids_repeat() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("batch-logs");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    p.write("slurm-123.out", "old log");
    p.write(
        "tools/sbatch",
        r#"#!/bin/bash
set -eu
for arg in "$@"; do
    case "$arg" in --output=*) output=${arg#--output=} ;; esac
done
if [[ $RUN != pending ]]; then echo "$RUN" > "${output//%j/123}"; fi
echo "123;$SITE"
"#,
    );
    fs::set_permissions(
        p.dir.join("tools/sbatch"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let submit = |site, run| {
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("SITE", site)
            .env("RUN", run)
            .env("PATH", p.dir.join("tools"))
            .args(["jobs", "submit"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    };
    submit("iris", "first");
    assert_eq!(
        fs::read_to_string(p.dir.join("slurm-123.out")).unwrap(),
        "old log"
    );
    assert_eq!(p.ok(&["jobs", "logs", "123"]), "first\n");
    submit("aion", "second");
    submit("iris", "pending");
    let err = p.fails(&["jobs", "logs", "123"]);
    assert!(
        err.contains("ambiguous") && err.contains("iris") && err.contains("aion"),
        "{err}"
    );
    let history: serde_json::Value =
        serde_json::from_slice(&p.run(&["jobs", "123", "--json"]).stdout).unwrap();
    let mut contents = Vec::new();
    for row in history.as_array().unwrap() {
        let dir = Path::new(row["directory"].as_str().unwrap());
        let key = dir.file_name().unwrap().to_str().unwrap();
        assert!(err.contains(key));
        let log = dir.join("slurm-123.out");
        assert_eq!(row["tasks"][0]["log"], log.to_str().unwrap());
        let args = ["jobs", "logs", "123", "--submission", key];
        if log.exists() {
            let content = p.ok(&args);
            assert_eq!(content, fs::read_to_string(log).unwrap());
            contents.push(content);
        } else {
            let missing = p.fails(&args);
            assert!(missing.contains("easypp jobs 123"), "{missing}");
            assert!(!missing.contains("old log"));
            // A job queued by an older binary still writes to the checkout.
            let mut legacy = row["submission"].clone();
            legacy.as_object_mut().unwrap().remove("submission_logs");
            fs::write(dir.join("job.json"), legacy.to_string()).unwrap();
            assert_eq!(p.ok(&args), "old log");
            let history: serde_json::Value =
                serde_json::from_slice(&p.run(&["jobs", "123", "--json"]).stdout).unwrap();
            let old = history
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["directory"] == row["directory"])
                .unwrap();
            assert_eq!(
                old["tasks"][0]["log"],
                p.dir.join("slurm-123.out").to_str().unwrap()
            );
        }
    }
    contents.sort();
    assert_eq!(contents, ["first\n", "second\n"]);
    p.fails(&["jobs", "logs", "123", "--submission", ".."]);
    p.fails(&["jobs", "logs", "../../other"]);
}

#[test]
fn slurm_groups_finished_ranges_without_touching_live_tasks_or_older_jobs() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("batch-records");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    p.write(
        "tools/sbatch",
        "#!/bin/sh\ncase $* in *--array=*) echo '89;iris';; *) echo '88;iris';; esac\n",
    );
    fs::set_permissions(
        p.dir.join("tools/sbatch"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(easypp())
            .current_dir(&p.dir)
            .env("PATH", p.dir.join("tools"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        out.stdout
    };
    run(&["jobs", "submit", "--array", "1,5,256-257,600"]);
    let history = || -> serde_json::Value {
        serde_json::from_slice(&run(&["jobs", "89", "--json"])).unwrap()
    };
    let submitted = history();
    let dir = Path::new(submitted[0]["directory"].as_str().unwrap());
    let finished = r#"{"state":"COMPLETED","started":1,"finished":2,"exit":0}"#;
    for i in [1, 5, 256, 600] {
        fs::write(dir.join(format!("{i}.json")), finished).unwrap();
    }
    fs::write(dir.join("257.json"), r#"{"state":"RUNNING","started":1}"#).unwrap();
    run(&["jobs", "89_1", "--json"]);
    assert!(dir.join("1.json").exists());
    let first = history();
    assert!(dir.join("tasks-0.json").is_file());
    assert!(!dir.join("1.json").exists() && !dir.join("5.json").exists());
    // Compaction removed the loose file, but the original attempt is still taken.
    let duplicate = Command::new(dir.join("easypp"))
        .current_dir(dir)
        .env("SLURM_ARRAY_TASK_ID", "1")
        .env_remove("SLURM_RESTART_COUNT")
        .arg("--easypp-worker")
        .output()
        .unwrap();
    assert!(text(&duplicate).contains("duplicate or stale Slurm attempt"));
    assert!(!dir.join("1.json").exists());
    assert!(dir.join("256.json").is_file() && dir.join("257.json").is_file());
    assert!(dir.join("600.json").is_file());
    // The live task can cross a second boundary between status calls.
    let mut again = history();
    let live = &first[0]["tasks"][3];
    assert_eq!(live["id"], "89_257");
    let elapsed = &mut again[0]["tasks"][3]["elapsed_seconds"];
    assert!(elapsed.as_u64().unwrap() >= live["elapsed_seconds"].as_u64().unwrap());
    *elapsed = live["elapsed_seconds"].clone();
    assert_eq!(first, again);
    let single: serde_json::Value =
        serde_json::from_slice(&run(&["jobs", "89_5", "--json"])).unwrap();
    assert_eq!(single[0]["tasks"][0], first[0]["tasks"][1]);
    fs::write(dir.join("257.json"), finished).unwrap();
    // Frozen workers predating grouped storage must still find their files.
    let mut legacy = submitted[0]["submission"].clone();
    legacy.as_object_mut().unwrap().remove("grouped_tasks");
    fs::write(dir.join("job.json"), legacy.to_string()).unwrap();
    history();
    assert!(dir.join("257.json").is_file());
    fs::write(dir.join("job.json"), submitted[0]["submission"].to_string()).unwrap();
    let last = history();
    assert_eq!(last[0]["tasks"][3]["execution"]["state"], "COMPLETED");
    assert!(dir.join("tasks-1.json").is_file());
    assert!(!dir.join("257.json").exists());
}

#[test]
fn slurm_build_precedes_array_and_reuses_only_compatible_outputs() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::temporary("batch-dependency");
    p.write(
        "src/bin/check.c",
        r#"#include <stdio.h>
#include <stdlib.h>
int main(void) {
    const char *task=getenv("SLURM_ARRAY_TASK_ID");
    if (!task) return 7;
    printf("simulation %s\n",task);
    FILE *result=fopen("result", "wx");
    if (!result) return 8;
    const char *restart=getenv("SLURM_RESTART_COUNT");
    fprintf(result,"%s",restart ? restart : "0");
    fclose(result);
}"#,
    );
    p.write(
        "tools/sbatch",
        r#"#!/bin/bash
set -eu
array=no
while [[ $1 == --* ]]; do
    case "$1" in
        --array=*) array=yes ;;
        --output=*) output=${1#--output=} ;;
        --open-mode=append) append=yes ;;
        --dependency=afterok:101) afterok=yes ;;
        --chdir) shift ;;
    esac
    shift
done
[[ $append == yes ]]
cp "$1" "$2/script-$array"
printf '%s\0' "${@:2}" > "$2/args-$array"
export SLURM_CLUSTER_NAME=one SLURM_CPUS_PER_TASK=1 LMOD_CMD=/bin/true
# A site's login shell can replace the exported EasyBuild prefix.
export EASYBUILD_PREFIX="$PWD/site-default"
if [[ $array == no ]]; then
    SLURM_JOB_ID=101 bash "$@" >"${output//%j/101}" 2>&1
    echo 101
else
    [[ $afterok == yes ]]
    # A user can reclaim build caches before the queued array starts.
    cache=(.easypp-experiments/builds/*)
    [[ -d ${cache[0]} ]]
    "$TEST_EASYPP" jobs clean
    [[ ! -e ${cache[0]} ]]
    for i in 0 1 2; do
        if [[ $i == 2 ]]; then export SLURM_CLUSTER_NAME=two; fi
        log=${output//%A/102}
        SLURM_JOB_ID=$((102+i)) SLURM_ARRAY_TASK_ID=$i bash "$@" >"${log//%a/$i}" 2>&1 || {
            cat "${log//%a/$i}" >&2
            exit 1
        }
    done
    echo 102
fi
"#,
    );
    p.write(
        "tools/srun",
        r#"#!/bin/bash
if [[ $1 == --mpi=list ]]; then
    echo "$EASYBUILD_PREFIX" >> "${0%/*}/prefixes"
    echo "$SLURM_JOB_ID" >> "${0%/*}/mpi-queries"
    echo pmix
    exit
fi
while [[ $1 == --* ]]; do shift; done
exec "$@"
"#,
    );
    for f in ["sbatch", "srun"] {
        fs::set_permissions(
            p.dir.join("tools").join(f),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let path = std::env::join_paths(
        std::iter::once(p.dir.join("tools"))
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let installed = p.dir.parent().unwrap().join("installed-easypp");
    // Keep the writable descriptor out of the parallel test runner. A child
    // forked by another test can otherwise hold it until exec, causing ETXTBSY.
    let copy = Command::new("cp")
        .arg(easypp())
        .arg(&installed)
        .output()
        .unwrap();
    assert!(copy.status.success(), "{}", text(&copy));
    let result = Command::new(&installed)
        .current_dir(&p.dir)
        .env("PATH", &path)
        .env_remove("SLURM_RESTART_COUNT")
        .env("TEST_EASYPP", easypp())
        .env("EASYBUILD_PREFIX", p.dir.join("tools/my stack"))
        .args(["jobs", "submit", "--release", "--array", "0-2"])
        .output()
        .unwrap();
    let log = |id: &str| text(&p.run(&["jobs", "logs", id]));
    assert!(
        result.status.success(),
        "{} {} {}",
        text(&result),
        log("101"),
        log("102_0")
    );
    assert_eq!(result.stdout, b"102\n");
    let array = p.fails(&["jobs", "logs", "102"]);
    assert!(array.contains("easypp jobs logs 102_0"), "{array}");
    for id in ["101_0", "102_3"] {
        assert!(p.fails(&["jobs", "logs", id]).contains("unknown task"));
    }
    // Only the two builds need to choose a plugin for dependency discovery.
    // Tasks 102 and 103 reuse the serial launch plan.
    assert_eq!(
        fs::read_to_string(p.dir.join("tools/mpi-queries")).unwrap(),
        "101\n104\n"
    );
    let prefix = p.dir.join("tools/my stack");
    assert_eq!(
        fs::read_to_string(p.dir.join("tools/prefixes")).unwrap(),
        format!("{0}\n{0}\n", prefix.display())
    );
    assert!(p.ok(&["jobs", "logs"]).contains("simulation 2"));
    assert!(log("101").contains("Compiling src/"));
    assert!(!log("101").contains("simulation"));
    for i in 0..3 {
        let log = log(&format!("102_{i}"));
        assert!(log.contains(&format!("simulation {i}")), "{log}");
        assert_eq!(log.contains("Compiling src/"), i == 2, "{log}");
    }
    let out = p.run(&["jobs", "102", "--json"]);
    let data: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data[0]["submission"]["build_job_id"], 101);
    for (id, record) in [
        ("101", &data[0]["preparation"]),
        ("102_2", &data[0]["tasks"][2]),
    ] {
        assert!(!p.exists(&format!("slurm-{id}.out")));
        assert_eq!(
            fs::read_to_string(record["log"].as_str().unwrap()).unwrap(),
            p.ok(&["jobs", "logs", id])
        );
    }
    let prepared = &data[0]["preparation"]["build"];
    assert_eq!(prepared["allocation"]["SLURM_JOB_ID"], "101");
    assert_eq!(prepared["work"]["compiler_jobs"], 1);
    assert_eq!(prepared, &data[0]["tasks"][0]["build"]);
    assert_eq!(
        data[0]["tasks"][2]["build"]["allocation"]["SLURM_JOB_ID"],
        "104"
    );
    let task = p.run(&["jobs", "102_2", "--json"]);
    let task: serde_json::Value = serde_json::from_slice(&task.stdout).unwrap();
    assert_eq!(&task[0]["preparation"]["build"], prepared);
    assert_eq!(task[0]["tasks"][0], data[0]["tasks"][2]);
    let builds = |id| -> serde_json::Value {
        serde_json::from_slice(&p.run(&["jobs", id, "--builds", "--json"]).stdout).unwrap()
    };
    let all = builds("102");
    let rows = all.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter().find(|r| r["preparation"] == true).unwrap()["build"],
        *prepared
    );
    let selected = builds("102_2");
    assert_eq!(selected.as_array().unwrap().len(), 1);
    assert_eq!(selected[0]["build"], data[0]["tasks"][2]["build"]);
    assert_eq!(selected[0]["preparation"], false);
    assert_eq!(
        selected[0]["build_key"],
        data[0]["tasks"][2]["execution"]["build_key"]
    );
    assert_eq!(
        data[0]["tasks"][0]["build"]["allocation"]["SLURM_JOB_ID"],
        "101"
    );
    assert_eq!(
        data[0]["tasks"][1]["execution"]["allocation"]["SLURM_JOB_ID"],
        "103"
    );
    // Queued workers must survive replacement or removal of the installation.
    fs::remove_file(installed).unwrap();
    let dir = Path::new(data[0]["directory"].as_str().unwrap());
    let worker = dir.join("easypp");
    assert_eq!(
        data[0]["submission"]["easypp_sha256"],
        easypp_core::generated::digest(&worker).unwrap()
    );
    let restart = |array: bool, n: u32| {
        let mut cmd = Command::new("bash");
        cmd.current_dir(dir)
            .env("PATH", &path)
            .env("SLURM_CLUSTER_NAME", "one")
            .env("SLURM_CPUS_PER_TASK", "1")
            .env("LMOD_CMD", "/bin/true")
            .env("SLURM_RESTART_COUNT", n.to_string());
        if array {
            cmd.env("SLURM_JOB_ID", "103")
                .env("SLURM_ARRAY_JOB_ID", "102")
                .env("SLURM_ARRAY_TASK_ID", "1");
        } else {
            cmd.env("SLURM_JOB_ID", "101");
        }
        cmd.args([
            "-c",
            r#"mapfile -d '' -t args < "args-$0"; exec bash "script-$0" "${args[@]}""#,
            if array { "yes" } else { "no" },
        ])
        .output()
        .unwrap()
    };
    let mut interrupted = data[0]["tasks"][1]["execution"].clone();
    interrupted["state"] = "RUNNING".into();
    interrupted["finished"] = serde_json::Value::Null;
    interrupted["exit"] = serde_json::Value::Null;
    let path_group = dir.join("tasks-0.json");
    let mut group = read_json(&path_group);
    group["1"] = interrupted;
    fs::write(&path_group, group.to_string()).unwrap();
    assert!(
        p.fails(&["jobs", "archive", "102", "--remove"])
            .contains("102_1 has no finish record")
    );
    // Simulate cleanup interrupted after publication. A leftover individual
    // record must never take precedence over a later attempt in the group.
    fs::write(
        dir.join("1.json"),
        data[0]["tasks"][1]["execution"].to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("prepare.slurm.json"),
        r#"{"state":"FAILED","elapsed_seconds":14}"#,
    )
    .unwrap();
    for array in [false, true] {
        let out = restart(array, 1);
        assert!(
            out.status.success(),
            "{} {}",
            text(&out),
            log(if array { "102_1" } else { "101" })
        );
    }
    assert!(!restart(true, 1).status.success());
    let rerun: serde_json::Value =
        serde_json::from_slice(&p.run(&["jobs", "102_1", "--json"]).stdout).unwrap();
    let prep = &rerun[0]["preparation"]["execution"];
    assert_eq!(prep["state"], "COMPLETED");
    assert_eq!(
        prep["previous_attempts"][0]["execution"]["usage"]["elapsed_seconds"],
        14
    );
    let current = &rerun[0]["tasks"][0];
    let prior = &current["execution"]["previous_attempts"][0];
    assert_eq!(prior["execution"]["state"], "INTERRUPTED");
    assert_eq!(current["execution"]["state"], "COMPLETED");
    assert_eq!(current["execution"]["restart_count"], 1);
    let after = read_json(&path_group);
    assert_eq!(after["0"], group["0"]);
    assert_eq!(after["2"], group["2"]);
    assert_eq!(after["1"], current["execution"]);
    assert_eq!(prior["log"], data[0]["tasks"][1]["log"]);
    assert_ne!(prior["log"], current["log"]);
    for (record, n) in [(prior, "0"), (current, "1")] {
        let work = Path::new(record["work"].as_str().unwrap());
        assert_eq!(fs::read_to_string(work.join("result")).unwrap(), n);
        assert!(
            fs::read_to_string(record["log"].as_str().unwrap())
                .unwrap()
                .contains("simulation 1")
        );
    }
    assert_eq!(
        p.ok(&["jobs", "logs", "102_1"]),
        fs::read_to_string(current["log"].as_str().unwrap()).unwrap()
    );
    let archive = p.ok(&["jobs", "archive", "102"]);
    let restored = Project::temporary("archive-slurm");
    restored.write("src/bin/check.c", "int main(void){}");
    let imported = restored.ok(&["jobs", "restore", archive.trim()]);
    assert_eq!(restored.ok(&["jobs", "logs", "102_1"]), log("102_1"));
    assert!(
        restored
            .fails(&["jobs", "cancel", "102"])
            .contains("restored")
    );
    for name in ["squeue", "sacct"] {
        let path = format!("tools/{name}");
        restored.write(&path, "#!/bin/sh\necho called > contacted\nexit 1\n");
        fs::set_permissions(restored.dir.join(path), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let offline = |args: &[&str]| {
        let out = Command::new(easypp())
            .current_dir(&restored.dir)
            .env("PATH", restored.dir.join("tools"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
        text(&out)
    };
    assert!(offline(&["jobs", "101"]).contains("101 slurm build COMPLETED for 102"));
    let build: serde_json::Value =
        serde_json::from_str(&offline(&["jobs", "101", "--json"])).unwrap();
    assert_eq!(build[0]["preparation"]["id"], 101);
    assert_eq!(build[0]["tasks"], serde_json::json!([]));
    restored.fails(&["jobs", "archive", "101", "--remove"]);
    let report: serde_json::Value =
        serde_json::from_str(&offline(&["jobs", "102_1", "--json"])).unwrap();
    assert!(!restored.exists("contacted"));
    let previous = &report[0]["tasks"][0]["execution"]["previous_attempts"][0];
    for key in ["work", "log"] {
        let path = Path::new(previous[key].as_str().unwrap());
        assert!(path.starts_with(imported.trim()) && path.exists());
    }
    fs::remove_file(&worker).unwrap();
    fs::write(&worker, "#!/bin/sh\ntouch hijacked\n").unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!restart(true, 2).status.success());
    assert!(!dir.join("hijacked").exists());
    assert!(
        p.ok(&["jobs", "logs", "102_1"])
            .contains("SHA-256 verification")
    );
    let failed: serde_json::Value =
        serde_json::from_slice(&p.run(&["jobs", "102_1", "--json"]).stdout).unwrap();
    let failed = &failed[0]["tasks"][0]["execution"];
    assert_eq!(failed["state"], "FAILED");
    assert_eq!(failed["restart_count"], 2);
    assert_eq!(
        failed["previous_attempts"][1]["execution"]["state"],
        "COMPLETED"
    );
    assert!(
        fs::read_to_string(dir.join("slurm-102_1-r2.out"))
            .unwrap()
            .contains("SHA-256 verification")
    );
}

#[test]
fn cached_build_inputs_must_match_the_frozen_submission() {
    let p = Project::temporary("batch-inputs");
    p.write(
        "src/bin/check.c",
        "#if __has_include(\"extra.h\")\n#include \"extra.h\"\n#endif\nint main(void){return 0;}\n",
    );
    let run = |state| {
        let id = submit(&p, &["--backend", "local", "--release"]);
        wait(&p, &id, state);
        wait_for_idle(&p);
        p.ok(&["jobs", "logs", &id])
    };
    run("COMPLETED");
    let history = p.dir.join(".easypp-experiments");
    let cache = cache_dirs(&history).pop().unwrap().join("src/bin");
    let extra = cache.join("extra.h");
    fs::write(&extra, "#error unexpected cached header").unwrap();
    assert!(run("FAILED").contains("jobs clean"));
    fs::remove_file(extra).unwrap();
    let main = cache.join("check.c");
    fs::remove_file(&main).unwrap();
    assert!(run("FAILED").contains("jobs clean"));
    fs::write(main, "#error stale cached source").unwrap();
    assert!(run("FAILED").contains("jobs clean"));
    p.ok(&["jobs", "clean"]);
    run("COMPLETED");
}

#[test]
fn experiment_build_work_distinguishes_compiling_reusing_and_relinking() {
    let p = Project::temporary("batch-work");
    p.write("src/libs/answer/answer.h", "int answer(void);");
    p.write("src/libs/answer/answer.c", "int answer(void){return 42;}");
    p.write(
        "src/bin/check.c",
        "#include <answer/answer.h>\nint main(void){return answer()!=42;}",
    );
    let start = || submit(&p, &["--backend", "local", "--release"]);
    let work = |id: String| {
        wait(&p, &id, "COMPLETED");
        let report: serde_json::Value =
            serde_json::from_slice(&p.run(&["jobs", &id, "--json"]).stdout).unwrap();
        report[0]["tasks"][0]["build"]["work"].clone()
    };
    let first = work(start());
    wait_for_idle(&p);
    assert_eq!(first["compiler_jobs"], 2);
    assert_eq!(first["archives"], 1);
    assert_eq!(first["executable_links"], 1);

    // Queue two independent submissions behind a writer. Only the first
    // worker to acquire the lock should need to restore the executable.
    let history = p.dir.join(".easypp-experiments");
    let cache = cache_dirs(&history).pop().unwrap();
    let writer = fs::File::open(&cache).unwrap();
    writer.lock().unwrap();
    fs::remove_file(cache.join("build/release/bin/check")).unwrap();
    let jobs = [start(), start()];
    let since = Instant::now();
    for id in &jobs {
        let log = history.join(id).join("main.out");
        while !fs::read_to_string(&log).is_ok_and(|s| s.contains("Waiting")) {
            assert!(
                since.elapsed() < Duration::from_secs(30),
                "{}",
                p.ok(&["jobs", "logs", id])
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    assert!(p.ok(&["jobs", "clean"]).contains("busy"));
    drop(writer);
    let mut results = jobs.map(work);
    results.sort_by_key(|r| r["executable_links"].as_u64().unwrap());
    let [cached, relink] = results;
    assert!(cached.as_object().unwrap().values().all(|n| n == 0));
    assert_eq!(cache_dirs(&history), [cache]);
    assert_eq!(relink["compiler_jobs"], 0);
    assert_eq!(relink["archives"], 0);
    assert_eq!(relink["executable_links"], 1);
    let summary = p.ok(&["jobs", "--builds"]);
    assert_eq!(summary.lines().count(), 3);
    assert_eq!(summary.matches("reused").count(), 1);
    assert_eq!(summary.matches("compiler_jobs=2").count(), 1);
    assert_eq!(summary.matches("executable_links=1").count(), 2);
    p.fails(&["jobs", "--storage", "--builds"]);
}

#[test]
fn submissions_share_frozen_executables_and_libraries_but_never_build_outputs() {
    use std::os::unix::fs::MetadataExt;
    let p = Project::temporary("launch-sharing");
    p.write("src/libs/answer/answer.h", "int answer(void);");
    p.write("src/libs/answer/answer.c", "int answer(void){return 42;}");
    p.write(
        "src/bin/check.c",
        "#include <answer/answer.h>\nint main(void){return answer()!=42;}",
    );
    let history = p.dir.join(".easypp-experiments");
    let run = |arg: &str| {
        let id = submit(
            &p,
            &[
                "--backend",
                "local",
                "--release",
                "--linkage",
                "shared",
                "--",
                arg,
            ],
        );
        wait(&p, &id, "COMPLETED");
        fs::read_dir(history.join(id).join("launches"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
    };
    let first = run("one");
    let second = run("two");
    for (bundle, links) in [(&first, 1), (&second, 0)] {
        let report = read_json(bundle.join("build.json"));
        assert_eq!(report["work"]["shared_library_links"], links);
    }
    let build = cache_dirs(&history)
        .pop()
        .unwrap()
        .join("build/shared/release");
    for file in ["bin/check", "lib/libanswer.so"] {
        let frozen = first.join(file).metadata().unwrap();
        assert!(frozen.permissions().readonly());
        assert_eq!(
            frozen.ino(),
            second.join(file).metadata().unwrap().ino(),
            "{file}"
        );
        assert_ne!(
            frozen.ino(),
            build.join(file).metadata().unwrap().ino(),
            "{file}"
        );
    }
    wait_for_idle(&p);
    p.ok(&["jobs", "clean"]);
    assert!(!build.exists());
    assert!(
        Command::new(first.join("bin/check"))
            .env("LD_LIBRARY_PATH", first.join("lib"))
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn first_workspace_link_is_included_in_large_input_verification() {
    use std::os::unix::fs::MetadataExt;
    let p = Project::temporary("batch-initial-link");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    p.write("data/input", &"x".repeat(1024 * 1024));
    fs::copy(p.dir.join("data/input"), p.dir.join("data/duplicate")).unwrap();
    let id = submit(&p, &["--backend", "local", "--release"]);
    wait(&p, &id, "COMPLETED");
    let dir = p.dir.join(".easypp-experiments").join(id);
    let stamps = read_json(dir.join("verified.json"));
    let meta = dir.join("source/data/input").metadata().unwrap();
    let stamp = &stamps["data/input"][0];
    assert_eq!(stamps["data/duplicate"][0], *stamp);
    assert_eq!(stamp[1], meta.ino());
    assert_eq!(stamp[3], meta.ctime());
    assert_eq!(stamp[4], meta.ctime_nsec());
}

#[test]
fn submissions_share_unchanged_files_without_linking_the_checkout() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let p = Project::temporary("batch-content");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    p.write("data/observations", "unchanged");
    p.write("tool", "unchanged");
    fs::set_permissions(p.dir.join("tool"), fs::Permissions::from_mode(0o755)).unwrap();
    let run = || {
        let id = submit(&p, &["--backend", "local", "--release"]);
        wait(&p, &id, "COMPLETED");
        p.dir.join(".easypp-experiments").join(id).join("source")
    };
    let inode = |path: PathBuf| fs::metadata(path).unwrap().ino();
    let first = run();
    p.write("src/bin/check.c", "int main(void){return 0;} // update");
    let second = run();
    let data = "data/observations";
    let worker = first.parent().unwrap().join("easypp");
    assert_eq!(
        inode(worker.clone()),
        inode(second.parent().unwrap().join("easypp"))
    );
    assert!(worker.metadata().unwrap().permissions().readonly());
    assert_ne!(inode(worker), inode(easypp().into()));
    assert_eq!(inode(first.join(data)), inode(second.join(data)));
    assert_ne!(inode(first.join(data)), inode(p.dir.join(data)));
    assert_ne!(inode(first.join(data)), inode(first.join("tool")));
    assert_eq!(inode(first.join("tool")), inode(second.join("tool")));
    assert_ne!(
        inode(first.join("src/bin/check.c")),
        inode(second.join("src/bin/check.c"))
    );
    p.write(data, "changed");
    let third = run();
    assert_ne!(inode(first.join(data)), inode(third.join(data)));
    assert_eq!(fs::read_to_string(first.join(data)).unwrap(), "unchanged");
}

#[test]
fn storage_counts_unique_files_and_ignores_symlinks() {
    use std::os::unix::fs::{MetadataExt, symlink};
    let p = Project::temporary("storage");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    let history = p.dir.join(".easypp-experiments");
    let usage = || -> serde_json::Value {
        serde_json::from_slice(&p.run(&["jobs", "--storage", "--json"]).stdout).unwrap()
    };
    assert_eq!(usage()["files"], 0);
    assert!(!history.exists());
    p.write(".easypp-experiments/sub/input", &"x".repeat(4096));
    let file = history.join("sub/input");
    fs::hard_link(&file, history.join("copy")).unwrap();
    symlink(&p.dir, history.join("loop")).unwrap();
    let data = usage();
    assert_eq!(data["schema_version"], 1);
    assert_eq!(data["files"], 2);
    assert_eq!(data["unique_files"], 1);
    assert_eq!(data["logical_bytes"], 8192);
    assert_eq!(data["unique_bytes"], 4096);
    assert_eq!(
        data["allocated_bytes"],
        file.metadata().unwrap().blocks() * 512
    );
    assert!(p.ok(&["jobs", "--storage"]).contains("4.0 KiB"));
    p.fails(&["jobs", "--storage", "123"]);
}

fn cache_dirs(history: &Path) -> Vec<PathBuf> {
    fs::read_dir(history.join("builds"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect()
}

fn wait_for_idle(p: &Project) {
    let dir = fs::File::open(p.dir.join(".easypp-experiments")).unwrap();
    let start = Instant::now();
    while dir.try_lock().is_err() {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn unused_cleanup_preserves_active_workers_results_and_unrelated_paths() {
    let p = Project::temporary("cleanup");
    p.write(
        "src/bin/check.c",
        r#"#include <stdio.h>
#include <unistd.h>
int main(void) {
    fclose(fopen("result","w"));
    sleep(60);
}"#,
    );
    let id = submit(&p, &["--release", "--backend", "local"]);
    let history = p.dir.join(".easypp-experiments");
    let dir = history.join(&id);
    let result = dir.join("main.work/result");
    let start = Instant::now();
    while !result.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "{}",
            p.ok(&["jobs", "logs", &id])
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(p.ok(&["jobs", "clean"]).contains("busy"));
    let cache = cache_dirs(&history).pop().unwrap();
    assert!(cache.is_dir());
    p.ok(&["jobs", "cancel", &id]);
    wait(&p, &id, "CANCELLED");
    wait_for_idle(&p);

    let other = history.join("builds").join("e".repeat(64));
    fs::create_dir(&other).unwrap();
    let link = history.join("builds").join("d".repeat(64));
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let objects = history.join(format!("objects-{}", rustix::process::geteuid().as_raw()));
    let orphan = objects.join(format!("{}.400", "a".repeat(64)));
    fs::write(&orphan, "unused").unwrap();
    fs::hard_link(&orphan, cache.join("last-copy")).unwrap();
    p.write("build/preserve", "do not clean ordinary builds");
    p.fails(&["clean", "--dry-run"]);
    for args in [
        &["jobs", "clean", "--environment", "local"][..],
        &["--environment", "hpc", "jobs", "clean", "--dry-run"],
    ] {
        assert!(p.fails(args).contains("--environment"));
        assert!(cache.exists() && orphan.exists());
    }
    assert!(
        p.ok(&["jobs", "clean", "--dry-run"])
            .contains("Would remove 1 build cache and 1 unreferenced file")
    );
    assert!(cache.exists() && orphan.exists());
    p.ok(&["jobs", "clean"]);
    assert!(!cache.exists() && !orphan.exists());
    assert!(other.is_dir() && link.is_symlink() && p.exists("build/preserve"));
    assert!(result.exists() && dir.join("source/src/bin/check.c").is_file());
    assert!(p.ok(&["jobs", &id, "--json"]).contains("executable_sha256"));
    assert!(p.ok(&["jobs", "logs", &id]).contains("Running"));
}

#[test]
fn automatic_collection_expires_only_old_disposable_builds() {
    let p = Project::temporary("auto-collection");
    p.write("src/bin/check.c", "int main(void){return 0;}");
    let run = || {
        let id = submit(&p, &["--release", "--backend", "local"]);
        wait(&p, &id, "COMPLETED");
        wait_for_idle(&p);
        id
    };
    let history = p.dir.join(".easypp-experiments");
    let first = run();
    let old = cache_dirs(&history).pop().unwrap();
    p.write("src/bin/check.c", "int main(void){return 0;} // second");
    let recent = run();
    let age = |path: &Path| {
        fs::File::open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap()
    };
    age(&old.join("build/.easypp-experiment-cache"));
    age(&history.join(format!(
        "objects-{}/.collected",
        rustix::process::geteuid().as_raw()
    )));
    run();
    assert!(!old.exists());
    assert_eq!(cache_dirs(&history).len(), 1);
    for id in [first, recent] {
        assert!(history.join(&id).join("source/src/bin/check.c").exists());
        assert!(p.ok(&["jobs", &id, "--json"]).contains("executable_sha256"));
    }
}

#[test]
fn archive_round_trip_preserves_array_results_in_another_checkout() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let p = Project::temporary("archive");
    p.write("inputs/data", "frozen");
    p.write(
        "src/bin/check.c",
        r#"#include <stdio.h>
#include <stdlib.h>
int main(void) {
    char *i = getenv("SLURM_ARRAY_TASK_ID");
    puts(i);
    fprintf(fopen("result", "w"), "task %s", i);
}"#,
    );
    let id = submit(&p, &["--backend", "local", "--array", "0-1%1", "--release"]);
    let last = format!("{id}_1");
    wait(&p, &last, "COMPLETED");
    wait_for_idle(&p);
    let dir = p.dir.join(".easypp-experiments").join(&id);
    let posted = p.ok(&["jobs", &id, "--json"]);
    let log = p.ok(&["jobs", "logs", &last]);
    // Both tasks finish in the same second. The first index wrote last.
    let second = std::time::UNIX_EPOCH + Duration::from_secs(1_750_000_000);
    for (name, millis) in [("0.out", 700), ("1.out", 100)] {
        fs::File::open(dir.join(name))
            .unwrap()
            .set_modified(second + Duration::from_millis(millis))
            .unwrap();
    }
    let newest = p.ok(&["jobs", "logs", &id]);
    assert_eq!(newest, p.ok(&["jobs", "logs", &format!("{id}_0")]));
    p.fails(&["jobs", "archive", &last, "--remove"]);
    // A readable tar can still contain the wrong binary. An unsuccessful
    // export must not remove the only copy of a submission's results.
    let bundle = fs::read_dir(dir.join("launches"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let executable = bundle.join("bin/check");
    fs::rename(&executable, dir.join("original")).unwrap();
    fs::write(&executable, "changed").unwrap();
    assert!(
        p.fails(&["jobs", "archive", &id, "--remove"])
            .contains("launch file failed SHA-256")
    );
    assert!(dir.join("1.work/result").exists());
    fs::rename(dir.join("original"), &executable).unwrap();
    let plan = bundle.join("plan.json");
    fs::rename(&plan, dir.join("saved-plan")).unwrap();
    p.fails(&["jobs", "archive", &id, "--remove"]);
    fs::rename(dir.join("saved-plan"), &plan).unwrap();
    let link = dir.join("1.work/outside");
    symlink(&p.dir, &link).unwrap();
    assert!(
        p.fails(&["jobs", "archive", &id, "--remove"])
            .contains("unsafe experiment link")
    );
    fs::remove_file(link).unwrap();
    p.fails(&[
        "jobs",
        "archive",
        &id,
        "--remove",
        "-o",
        dir.join("self").to_str().unwrap(),
    ]);
    let saved = p.ok(&["jobs", "archive", &id]);
    let archive = saved.trim();
    assert_eq!(
        fs::metadata(archive).unwrap().permissions().mode() & 0o077,
        0
    );
    assert!(dir.is_dir());
    p.fails(&["jobs", "archive", &id, "--remove"]);
    p.fails(&["jobs", "restore", archive]);
    assert_eq!(posted, p.ok(&["jobs", &id, "--json"]));
    p.ok(&[
        "jobs",
        "archive",
        &id,
        "-o",
        "../export.tar.zst",
        "--remove",
    ]);
    assert!(!dir.exists());
    p.ok(&["jobs", "clean"]);
    let other = Project::temporary("restored");
    other.write("src/bin/other.c", "int main(void){}");
    let mut broken = fs::read(archive).unwrap();
    broken.pop();
    fs::write(other.dir.join("broken"), broken).unwrap();
    other.fails(&["jobs", "restore", "broken"]);
    assert!(!other.dir.join(".easypp-experiments").join(&id).exists());
    let restored = other.ok(&["jobs", "restore", archive]);
    let base = Path::new(restored.trim());
    // Re-archival must verify the imported files even though the absolute
    // path recorded by the compute node no longer exists.
    other.ok(&["jobs", "archive", &id]);
    assert_eq!(
        fs::read_to_string(base.join("1.work/result")).unwrap(),
        "task 1"
    );
    assert_eq!(
        fs::read_to_string(base.join("0.work/inputs/data")).unwrap(),
        "frozen"
    );
    assert_eq!(other.ok(&["jobs", "logs", &last]), log);
    assert_eq!(other.ok(&["jobs", "logs"]), newest);
    assert_eq!(
        base.join("0.out").metadata().unwrap().modified().unwrap(),
        second + Duration::from_millis(700)
    );
    let original: serde_json::Value = serde_json::from_str(&posted).unwrap();
    let data: serde_json::Value =
        serde_json::from_str(&other.ok(&["jobs", &id, "--json"])).unwrap();
    assert_eq!(data[0]["submission"]["restored"], true);
    assert_eq!(
        data[0]["submission"]["sha256"],
        original[0]["submission"]["sha256"]
    );
    assert_eq!(
        data[0]["tasks"][1]["build"],
        original[0]["tasks"][1]["build"]
    );
}

#[test]
fn local_source_dependencies_are_frozen_before_submission() {
    let p = Project::temporary("frozen-source");
    p.write(
        "src/bin/check.c",
        "#include <result.h>\nint main(void) { return RESULT != 42; }\n",
    )
    .write("../library/include/result.h", "#include <nested.h>\n")
    .write(
        "../library/easypp.conf",
        "[dependencies]\nnested = {path='../nested'}\n",
    )
    .write("../nested/include/nested.h", "#define RESULT 42\n")
    .write("easypp.conf", "[dependencies]\nlib = {path='../library'}\n");
    assert!(
        p.fails(&["jobs", "submit", "--backend", "local", "--no-provision"])
            .contains("deps install")
    );
    let id = submit(&p, &["--backend", "local", "--release"]);
    p.remove("../library");
    p.remove("../nested");
    wait(&p, &id, "COMPLETED");
    assert!(p.exists(&format!(
        ".easypp-experiments/{id}/source/src/thirdparty/.easypp/lib/include/result.h"
    )));
}

#[test]
fn submissions_skip_retired_source_dependencies_and_their_changes() {
    let p = Project::temporary("retired-source");
    p.write(
        "src/bin/check.c",
        "#include <current.h>\nint main(void){return VALUE != 42;}\n",
    )
    .write("../retired/include/old.h", "/* private */\n")
    .write("../current/include/current.h", "#define VALUE 42\n")
    .write(
        "../current/src/thirdparty/.easypp/old/include/old.h",
        "/* private */\n",
    )
    .write("easypp.conf", "[dependencies]\nold={path='../retired'}\n");
    p.ok(&["deps", "install"]);
    let retired = "src/thirdparty/.easypp/old/include/old.h";
    assert!(p.exists(retired));
    p.write(
        "easypp.conf",
        "[dependencies]\ncurrent={path='../current'}\n",
    );
    let run = || {
        let id = submit(&p, &["--backend", "local", "--release"]);
        wait(&p, &id, "COMPLETED");
        let dir = format!(".easypp-experiments/{id}");
        assert!(!p.exists(&format!("{dir}/source/{retired}")));
        assert!(!p.exists(&format!(
            "{dir}/source/src/thirdparty/.easypp/current/{retired}"
        )));
        fs::read(p.dir.join(dir).join("files.json")).unwrap()
    };
    let before = run();
    p.write(retired, "/* modified while unused */\n");
    assert_eq!(before, run());
    p.write("easypp.conf", "")
        .write("src/bin/check.c", "int main(void){return 0;}\n");
    let id = submit(&p, &["--backend", "local", "--release"]);
    wait(&p, &id, "COMPLETED");
    assert!(!p.exists(&format!(
        ".easypp-experiments/{id}/source/src/thirdparty/.easypp"
    )));
    assert!(p.exists(retired));
}
