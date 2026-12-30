//! Evaluations with several threads, where Shuttle chooses which thread goes on at each shared operation.
//!
//!     cargo test -p nixeval --features interleave --lib interleave
//!
//! `NIXEVAL_INTERLEAVE=5000` is the number of schedules of each test, `NIXEVAL_INTERLEAVE_SEED=7` gives other schedules,
//! `NIXEVAL_INTERLEAVE_PCT=3` takes the scheduler that changes the priorities of the threads so often, and
//! `NIXEVAL_INTERLEAVE_EXPR='<nix>'` with `--ignored an_expression` tries one expression.
//!
//! Each schedule evaluates the text with one thread first, and the result with several threads has to be the same.

use shuttle::scheduler::{PctScheduler, RandomScheduler};
use shuttle::{Config, FailurePersistence, MaxSteps, Runner};

use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::Failed;
use crate::par::{self, Settings};
use crate::testing::{eval_as, many, printed, vm_with};
use crate::vm::Options;
use crate::word::ERR;

/// What all schedules of this process did, so that a test that gives the helpers nothing is not good.
static TASKS: AtomicU64 = AtomicU64::new(0);
static COLLECTIONS: AtomicU64 = AtomicU64::new(0);
static SECOND_PASSES: AtomicU64 = AtomicU64::new(0);
static STARTS: AtomicU64 = AtomicU64::new(0);
static QUESTIONS_ASKED: AtomicU64 = AtomicU64::new(0);

/// As `testing::eval_as_program`, with counts.
fn eval_as_program(options: Options, text: &str) -> String {
    let (out, needs_order) = {
        let (_lock, mut vm) = vm_with(options.clone());
        let value = vm.eval_text(text.as_bytes(), b"/");
        let mut out = printed(&mut vm, value, true);
        if out.is_err() && value != ERR && vm.has_second_pass() && vm.go_alone() {
            SECOND_PASSES.fetch_add(1, Ordering::Relaxed);
            out = printed(&mut vm, value, true);
        }
        par::wait_idle(&mut vm);
        assert!(vm.par.team.is_idle(), "a helper works after the end");
        TASKS.fetch_add(vm.par.team.taken(), Ordering::Relaxed);
        COLLECTIONS.fetch_add(vm.collections(), Ordering::Relaxed);
        QUESTIONS_ASKED.fetch_add(vm.par.asked as u64, Ordering::Relaxed);
        let out = out.unwrap_or_else(|Failed| [b"error: ", vm.error.current.msg.as_bytes()].concat());
        (String::from_utf8_lossy(&out).into_owned(), vm.needs_order())
    };
    give_back();
    if needs_order {
        STARTS.fetch_add(1, Ordering::Relaxed);
        return one_thread(&options, text);
    }
    out
}

/// `testing::vm_with` keeps the areas for the texts of each evaluator, 8 GiB of addresses for each thread. After some
/// thousand evaluators in one process there are no addresses left.
fn give_back() {
    crate::sys::give_all_back();
}

fn one_thread(options: &Options, text: &str) -> String {
    let out = eval_as(alone(options), text, true);
    give_back();
    out
}

/// Work that is small, so that a schedule has few steps.
const WORK: &str =
    "work = i: builtins.foldl' (a: b: a + b) i [ 1 2 3 ]; started = builtins.deepSeq (map work [ 1 2 3 ]) 1;
     set = names: value: builtins.listToAttrs (map (name: { name = \"n${name}\"; value = value name; }) names);";

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|text| text.parse().ok()).unwrap_or(default)
}

fn schedules(run: impl Fn() + Send + Sync + 'static) {
    let count = number("NIXEVAL_INTERLEAVE", 300) as usize;
    let seed = number("NIXEVAL_INTERLEAVE_SEED", 1);
    let mut config = Config::new();
    config.stack_size = 64 << 20;
    // A thread that waits for a signal that never comes goes round for ever.
    config.max_steps = MaxSteps::FailAfter(number("NIXEVAL_INTERLEAVE_STEPS", 3_000_000) as usize);
    config.silence_warnings = true;
    config.failure_persistence = FailurePersistence::File(std::env::var_os("NIXEVAL_INTERLEAVE_FAILED").map(Into::into));
    let counts = || [&TASKS, &COLLECTIONS, &SECOND_PASSES, &STARTS, &QUESTIONS_ASKED].map(|count| count.load(Ordering::Relaxed));
    let before = counts();
    match number("NIXEVAL_INTERLEAVE_PCT", 0) as usize {
        0 => Runner::new(RandomScheduler::new_from_seed(seed, count), config).run(run),
        depth => Runner::new(PctScheduler::new_from_seed(seed, depth, count), config).run(run),
    };
    let [tasks, collections, seconds, starts, asked] = std::array::from_fn(|i| counts()[i] - before[i]);
    println!("{count} schedules: {tasks} tasks of helpers, {collections} collections, {seconds} second passes, {starts} new starts, {asked} questions");
}

fn alone(options: &Options) -> Options {
    Options { threads: Settings::with_threads(1), collect_stress: 0, ..options.clone() }
}

/// The text of each expression with `threads` threads is that of one thread.
fn same_as_one_thread(threads: u32, stress: u32, bodies: &'static [&'static str]) {
    schedules(move || {
        for body in bodies {
            crate::par::sync::watch::start();
            if number("NIXEVAL_INTERLEAVE_SHOW", 0) > 0 {
                eprintln!("{body}");
            }
            let text = format!("let {WORK} in {body}");
            let options = Options { threads: many(threads), collect_stress: stress, ..Options::default() };
            let expected = one_thread(&options, &text);
            assert_eq!(eval_as_program(options, &text), expected, "{body}");
        }
    });
}

const VALUES: &[&str] = &[
    "map work [ 1 2 3 4 5 6 ]",
    "builtins.mapAttrs (n: work) { a = 1; b = 2; c = 3; d = 4; }",
    "builtins.toJSON (map (i: { x = work i; y = [ (work i) ]; }) [ 1 2 3 ])",
    "builtins.concatStringsSep \"-\" (map (i: toString (work i)) [ 1 2 3 4 5 ])",
    "rec { a = { x = work 1; }; b = a // { y = work 2; }; c = builtins.attrValues b; d = b == a; e = b == b; }",
    "(derivation { name = \"x\"; system = \"s\"; builder = \"/b\"; a = work 1; b = [ (work 2) (work 3) ]; }).drvPath",
];

/// Each item needs the one before it, or one that all need. So threads meet at thunks that another one runs.
const SHARED: &[&str] = &[
    "let xs = builtins.genList (i: if i == 0 then work 0 else builtins.elemAt xs (i - 1) + work i) 8; in xs",
    "let xs = builtins.genList (i: if i == 7 then work 0 else builtins.elemAt xs (i + 1) + work i) 8; in xs",
    "let one = work (work (work 1)); in map (i: one + work i) [ 1 2 3 4 5 6 ]",
    "let s = { a = work 1 + s.c; b = s.a + s.c; c = work 3; d = s.b + s.a; }; in builtins.attrValues s",
    "let l = map work [ 1 2 3 4 ]; in builtins.deepSeq l { inherit l; a = [ l l ]; b = builtins.length l; }",
];

const ERRORS: &[&str] = &[
    "[ (work 1) (throw \"first\") (throw \"second\") (work 2) ]",
    "map (i: if i == 3 || i == 5 then throw \"at ${toString i}\" else work i) [ 1 2 3 4 5 6 ]",
    "let x = throw \"shared\"; in [ (builtins.tryEval x) (work 1) x ]",
    "builtins.deepSeq { a = throw \"a\"; b = work 1; c = throw \"c\"; } 1",
    "map (i: (builtins.tryEval (if i == 3 then throw \"x\" else work i)).success) [ 1 2 3 4 5 ]",
    "let xs = builtins.genList (i: if i == 0 then throw \"start\" else builtins.elemAt xs (i - 1) + work i) 6; in xs",
];

/// Thunks that need each other. Nix says "infinite recursion", also if each thread has only a part of the circle.
const CYCLES: &[&str] = &[
    "let a = b + work 1; b = a + work 2; in [ (work 3) a b ]",
    "let s = { a = s.b + work 1; b = s.c + work 2; c = s.d + work 3; d = s.e + work 4; e = s.a + work 5; f = work 6; }; in builtins.attrValues s",
    "let s = { a = s.b + work 1; b = s.c + work 2; c = s.d + work 3; d = s.a + work 4; }; in map (n: (builtins.tryEval s.${n}).success) [ \"a\" \"b\" \"c\" \"d\" ]",
    "let s = { a = s.b + work 1; b = s.c + work 2; c = s.a + work 3; d = work 4; }; in [ s.d (builtins.tryEval s.a).success s.d ]",
];

/// Calls that need each other. Nix has no "infinite recursion" for them, but too many calls.
const DEEP: &[&str] = &[
    "let xs = builtins.genList (i: builtins.elemAt xs (if i == 5 then 0 else i + 1) + work i) 6; in xs",
    "let f = n: if n == 0 then 0 else 1 + f (n - 1); in map f [ 300 200 100 250 ]",
];

/// The main thread sleeps until helpers have the cells of a set whose names it did not see in the order of Nix.
const QUESTIONS: &[&str] = &[
    "builtins.seq started (set [ \"a\" \"b\" \"c\" ] (n: work 1) == set [ \"a\" \"b\" \"c\" ] (n: work 1))",
    "builtins.seq started (set [ \"a\" \"b\" \"c\" ] (n: work 1) == set [ \"a\" \"b\" \"c\" ] (n: if n == \"b\" then work 2 else work 1))",
    "builtins.seq started (builtins.tryEval (builtins.deepSeq (set [ \"a\" \"b\" \"c\" ] (n: if n == \"b\" then throw \"x\" else work 1)) 1))",
    "builtins.seq started (set [ \"a\" \"b\" \"c\" ] (n: if n == \"b\" then throw \"x\" else work 1))",
    "builtins.seq started (set [ \"a\" \"b\" \"c\" \"d\" ] (n: [ (work 1) ]) == set [ \"a\" \"b\" \"c\" \"d\" ] (n: if n == \"c\" then throw \"late\" else if n == \"a\" then [ 0 ] else [ (work 1) ]))",
    "let s = set [ \"a\" \"b\" \"c\" ] (n: if n == \"a\" then s.nb + work 1 else if n == \"b\" then s.nc + work 2 else work 3); in builtins.seq started (s == set [ \"a\" \"b\" \"c\" ] (n: work 1))",
];

/// What makes garbage between the cells of the helpers.
const GARBAGE: &[&str] = &[
    "map (i: builtins.length (builtins.genList (j: [ i j ]) 20) + work i) [ 1 2 3 4 5 6 ]",
    "let xs = builtins.genList (i: if i == 0 then [ (work 0) ] else [ (builtins.head (builtins.elemAt xs (i - 1)) + work i) ]) 8; in xs",
    "builtins.toJSON (builtins.mapAttrs (n: v: { inherit n; l = builtins.genList (j: v + j) 10; w = work v; }) { a = 1; b = 2; c = 3; })",
    "map (i: (builtins.tryEval (if i == 2 then throw \"x\" else builtins.toString (builtins.genList (j: i + j) 10))).success) [ 1 2 3 4 ]",
];

/// Errors and circles after garbage, so that a collection comes before them.
const GARBAGE_THEN_ERRORS: &[&str] = &[
    "map (i: if i == 4 then throw \"late\" else builtins.length (builtins.genList (j: [ i j ]) 20) + work i) [ 1 2 3 4 5 6 ]",
    "let s = { a = builtins.length (builtins.genList (j: [ j ]) 20) + s.b; b = work 1 + s.c; c = builtins.length (builtins.genList (j: [ j ]) 20) + s.a; }; in [ (builtins.genList (j: [ j (work j) ]) 10) s.a ]",
    "builtins.seq started (set [ \"a\" \"b\" \"c\" ] (n: builtins.genList (j: [ j ]) 20) == set [ \"a\" \"b\" \"c\" ] (n: if n == \"b\" then throw \"x\" else builtins.genList (j: [ j ]) 20))",
    "let l = builtins.genList (i: builtins.genList (j: work (i + j)) 6) 6; in [ l (builtins.tryEval (builtins.deepSeq [ l (throw \"x\") ] 1)).success (builtins.elemAt l 9) ]",
];

#[test]
fn interleave_values_with_two_threads() {
    same_as_one_thread(2, 0, VALUES);
}

#[test]
fn interleave_values_with_three_threads() {
    same_as_one_thread(3, 0, VALUES);
}

#[test]
fn interleave_shared_thunks() {
    same_as_one_thread(3, 0, SHARED);
}

#[test]
fn interleave_shared_thunks_with_four_threads() {
    same_as_one_thread(4, 0, SHARED);
}

#[test]
fn interleave_errors_have_a_second_pass() {
    same_as_one_thread(3, 0, ERRORS);
}

#[test]
fn interleave_cycles() {
    same_as_one_thread(3, 0, CYCLES);
}

#[test]
fn interleave_deep_calls() {
    same_as_one_thread(3, 0, DEEP);
}

#[test]
fn interleave_questions_of_the_main_thread() {
    same_as_one_thread(3, 0, QUESTIONS);
}

#[test]
fn interleave_collections_at_each_safe_point() {
    same_as_one_thread(3, 1, GARBAGE);
}

#[test]
fn interleave_collections_with_two_threads() {
    same_as_one_thread(2, 1, GARBAGE);
}

#[test]
fn interleave_collections_with_shared_thunks() {
    same_as_one_thread(3, 1, SHARED);
}

#[test]
fn interleave_collections_with_errors() {
    same_as_one_thread(3, 1, GARBAGE_THEN_ERRORS);
}

#[test]
fn interleave_collections_with_questions() {
    same_as_one_thread(3, 1, QUESTIONS);
}

#[test]
#[ignore]
fn an_expression() {
    let text: &'static str = std::env::var("NIXEVAL_INTERLEAVE_EXPR").expect("NIXEVAL_INTERLEAVE_EXPR").leak();
    let threads = number("NIXEVAL_INTERLEAVE_THREADS", 3) as u32;
    let stress = number("NIXEVAL_INTERLEAVE_STRESS", 0) as u32;
    schedules(move || {
        let options = Options { threads: many(threads), collect_stress: stress, ..Options::default() };
        let expected = one_thread(&options, text);
        assert_eq!(eval_as_program(options, text), expected);
    });
}

/// The main thread has its value while helpers are in the middle of thunks that the rest of the value needs.
const EARLY: &[&str] = &[
    "let xs = map (i: work (work i)) [ 1 2 3 4 5 6 ]; in builtins.seq (builtins.tryEval (builtins.deepSeq ([ (throw \"x\") ] ++ xs) 1)).success xs",
    "let xs = builtins.genList (i: if i == 0 then work 0 else builtins.elemAt xs (i - 1) + work i) 8;
     in builtins.seq (builtins.tryEval (builtins.deepSeq [ xs (throw \"x\") ] 1)).success { inherit xs; }",
    "let one = work (work (work 1)); xs = map (i: one + work i) [ 1 2 3 4 5 6 ];
     in builtins.seq (builtins.tryEval (builtins.deepSeq [ (throw \"x\") xs one ] 1)).success [ xs one ]",
];

/// The helpers end after a value without an error, and the same evaluator goes on with one thread.
#[test]
fn interleave_one_thread_after_a_value() {
    schedules(|| {
        for (i, body) in EARLY.iter().enumerate() {
            crate::par::sync::watch::start();
            let text = format!("let {WORK} in {body}");
            let options = Options { threads: many(4), ..Options::default() };
            let expected = one_thread(&options, &text);
            let out = {
                let (_lock, mut vm) = vm_with(options);
                let value = vm.eval_text(text.as_bytes(), b"/");
                assert!(vm.forced(value).is_ok());
                if i % 2 == 0 {
                    par::wait_idle(&mut vm);
                }
                let out = if vm.go_alone() {
                    let out = printed(&mut vm, value, true);
                    let out = out.unwrap_or_else(|Failed| [b"error: ", vm.error.current.msg.as_bytes()].concat());
                    Some(String::from_utf8_lossy(&out).into_owned())
                } else {
                    STARTS.fetch_add(1, Ordering::Relaxed);
                    None
                };
                TASKS.fetch_add(vm.par.team.taken(), Ordering::Relaxed);
                out
            };
            give_back();
            if let Some(out) = out {
                assert_eq!(out, expected, "{body}");
            }
        }
    });
}
