//! One worker against four, many times over. A bug that depends on thread
//! order shows in some runs only, so one comparison can miss it. The cases are
//! tests/workers/*.nix and the tests/lang cases that start helper tasks.
//! rewind/README.md says how to replay a failure step by step.

use iets_e2e::hermetic;

use hermetic::{Iets, bin};
use rstest::rstest;
use std::fs;
use std::path::{Path, PathBuf};

const RUNS: usize = 64;

#[derive(PartialEq, Debug)]
struct Outcome {
    code: Option<i32>,
    out: String,
    /// What the program printed on purpose. The text of an error may differ.
    traces: Vec<String>,
}

/// The outcome, and whether any task was handed to a helper.
fn eval(bin: &Iets, file: &Path, workers: &str) -> (Outcome, bool) {
    let tests = iets_e2e::root().join("tests");
    let flags = fs::read_to_string(file.with_extension("flags")).unwrap_or_default();
    let o = bin
        .cmd()
        .current_dir(&tests)
        .env("HOME", "/fake-home")
        .env("TEST_VAR", "foo")
        .env("NIX_PATH", "lang/dir3:lang/dir4")
        .env("IETS_PAR_STATS", "1")
        .args(["eval", "--impure", "--strict", "--no-cache"])
        .args(["--workers", workers])
        .args(flags.lines().next().unwrap_or("").split_whitespace())
        .arg(file)
        .output()
        .expect("run iets");
    let err = hermetic::stderr(&o);
    let helped = err
        .lines()
        .any(|l| l.starts_with("parallel: ") && !l.contains(" tasks=0 "));
    let traces = err
        .lines()
        .filter(|l| l.starts_with("trace: ") || l.starts_with("evaluation warning: "))
        .map(String::from)
        .collect();
    let out = String::from_utf8_lossy(&o.stdout).into_owned();
    let code = o.status.code();
    (Outcome { code, out, traces }, helped)
}

fn check(bin: &Iets, file: &Path) {
    let (want, _) = eval(bin, file, "1");
    let mut wrong = Vec::new();
    for _ in 0..RUNS {
        let (got, helped) = eval(bin, file, "4");
        if got != want {
            wrong.push(got);
        } else if !helped {
            break;
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {RUNS} runs at 4 workers differ from 1 worker\n1 worker:  {want:?}\n4 workers: {:?}",
        wrong.len(),
        wrong[0]
    );
}

#[rstest]
fn four_workers_always_match_one(
    bin: Iets,
    #[files("../../tests/workers/*.nix")]
    #[files("../../tests/lang/eval-okay-*.nix")]
    #[files("../../tests/lang/eval-fail-*.nix")]
    file: PathBuf,
) {
    check(&bin, &file);
}

/// Move a case up to tests/workers when its bug is fixed.
#[rstest]
#[ignore = "known bugs, named in each file"]
fn known_difference(bin: Iets, #[files("../../tests/workers/known/*.nix")] file: PathBuf) {
    check(&bin, &file);
}
