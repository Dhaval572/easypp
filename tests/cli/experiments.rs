use super::support::*;
use std::time::{Duration, Instant};

fn submit(p: &Project, args: &[&str]) -> String {
    let output = Command::new(easypp())
        .current_dir(&p.dir)
        .env_remove("SLURM_JOB_ID")
        .env_remove("SLURM_CLUSTER_NAME")
        .env_remove("SLURM_CONF")
        .arg("submit")
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output));
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn wait(p: &Project, id: &str, state: &str) -> String {
    let start = Instant::now();
    loop {
        let out = p.ok(&["status", id]);
        if out.contains(state) {
            return out;
        }
        assert!(
            start.elapsed() < Duration::from_secs(30) && !out.contains("FAILED"),
            "{out}\n{:?}",
            text(&p.run(&["logs", id]))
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
    assert!(p.ok(&["logs", &id]).contains("two words/3"));
    assert!(p.ok(&["logs"]).contains("two words/3"));
    assert!(p.ok(&["status"]).contains(&id));
    p.fails(&["cancel", &id]);
    p.fails(&["cancel", "local-../../bad"]);
}

#[test]
fn local_array_cancellation_and_backend_override() {
    let p = Project::temporary("local-array");
    p.write("hpc.conf", "[slurm]\nnodes = 2\n");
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
        &["--release", "--backend", "local", "--array", "0-4:2%1"],
    );
    let first = format!("{id}_0");
    let last = format!("{id}_4");
    wait(&p, &first, "RUNNING");
    assert!(p.ok(&["status", &last]).contains("PENDING"));
    p.fails(&["cancel", &format!("{id}_1")]);
    p.ok(&["cancel", &last]);
    p.ok(&["cancel", &first]);
    wait(&p, &last, "CANCELLED");
    assert!(p.ok(&["status", &first]).contains("CANCELLED"));
    assert!(p.ok(&["logs", &format!("{id}_2")]).contains("task 2"));
    p.fails(&["submit", "--backend", "local", "--array", "1-100000000"]);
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
    missing(&["submit", "--backend", "slurm"]);
    p.write("hpc.conf", "[slurm]\nnodes=1\n");
    missing(&["submit"]);
    assert!(!p.exists("build"));
    p.ok(&["run", "--backend", "local", "--release"]);
}
