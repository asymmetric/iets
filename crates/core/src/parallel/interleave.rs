//! The scheduler, the claim protocol and the evaluator on Shuttle, which
//! runs all workers on one thread and picks at every shared operation which
//! one goes next. Shuttle treats every ordering as `SeqCst`, so these tests
//! say nothing about too weak orderings.
//!
//! `cargo test -p iets-core --features interleave --lib parallel::interleave`
//!
//! `IETS_INTERLEAVE` is the number of schedules per test. A failure prints
//! its schedule; `IETS_INTERLEAVE_REPLAY=<schedule>` runs that one again.

use std::sync::Arc;
use std::sync::atomic::Ordering::{Relaxed, SeqCst};
use std::{array, env, panic, ptr};

use rstest::rstest;
use shuttle::scheduler::{PctScheduler, RandomScheduler, ReplayScheduler};
use shuttle::sync::atomic::{AtomicBool, AtomicUsize};
use shuttle::{Config, MaxSteps, Runner, hint, thread};

use super::deque::Deque;
use super::sched::{Driver, Runtime, Slot, Task, Worker};
use super::sync::{AtomicU32, futex_wait, futex_wake};
use super::thunk::{Claim, publish, try_claim, wait};
use crate::api::concurrent_eval;
use crate::runtime::{Cell, Word};

fn check(f: impl Fn() + Send + Sync + 'static) {
    let mut config = Config::new();
    config.stack_size = 1 << 20;
    config.silence_warnings = true;
    config.max_steps = MaxSteps::FailAfter(200_000);
    if let Ok(schedule) = env::var("IETS_INTERLEAVE_REPLAY") {
        let mut s = ReplayScheduler::new_from_encoded(&schedule);
        s.set_allow_incomplete();
        Runner::new(s, config).run(f);
        return;
    }
    let n = env::var("IETS_INTERLEAVE").map_or(2000, |n| n.parse().unwrap());
    let f = Arc::new(f);
    let g = f.clone();
    Runner::new(RandomScheduler::new(n / 2), config.clone()).run(move || g());
    // few switches, at points spread over the run
    Runner::new(PctScheduler::new(3, n / 2), config).run(move || f());
}

#[test]
fn a_deque_entry_is_taken_once() {
    check(|| {
        const N: usize = 5;
        let d = Arc::new(Deque::new(2));
        let taken: Arc<[AtomicUsize; N]> = Arc::new(array::from_fn(|_| AtomicUsize::new(0)));
        let take = |taken: &[AtomicUsize; N], e: Option<(u64, u64)>| {
            if let Some((a, b)) = e {
                assert_eq!(b, a + 100, "torn entry");
                assert_eq!(taken[a as usize].fetch_add(1, SeqCst), 0, "taken twice");
            }
        };
        let thieves: Vec<_> = (0..2)
            .map(|_| {
                let (d, taken) = (d.clone(), taken.clone());
                thread::spawn(move || {
                    for _ in 0..3 {
                        take(&taken, d.steal());
                    }
                })
            })
            .collect();
        for i in 0..N as u64 {
            while !d.push(i, i + 100) {
                take(&taken, d.pop());
            }
            if i % 2 == 1 {
                take(&taken, d.pop());
            }
        }
        for t in thieves {
            t.join().unwrap();
        }
        while let Some(e) = d.pop() {
            take(&taken, Some(e));
        }
        assert!(taken.iter().all(|t| t.load(SeqCst) == 1), "entry lost");
    });
}

/// Synthetic thunks: `i` is 1 plus the sum of its dependencies. As in
/// `force::claim_and_run`, a cancelled helper resets what it claimed, and
/// main meeting its own claim is infinite recursion.
struct Graph {
    cells: Vec<Cell>,
    deps: &'static [&'static [usize]],
    /// The first evaluation of this node by a helper fails.
    fails: Option<usize>,
    failed: AtomicBool,
}

enum Stop {
    Cancelled,
    Recursion,
}

fn force(g: &Graph, slot: &mut Slot, i: usize) -> Result<i64, Stop> {
    let cell = &g.cells[i];
    let unforced = |w| w == Word::EMPTY;
    loop {
        match try_claim(cell, slot.id, unforced) {
            Claim::Won(payload) => {
                let r = eval(g, slot, i);
                let v = r.as_ref().map_or(payload, |v| Word::imm_int(*v));
                publish(slot, cell, v);
                return r;
            }
            Claim::Value(w) => return Ok(w.imm_int_value()),
            Claim::Mine => return Err(Stop::Recursion),
            Claim::Busy(cur) => {
                if wait(slot, cell, cur).is_err() {
                    assert!(!slot.is_main, "main was cancelled");
                    return Err(Stop::Cancelled);
                }
            }
        }
    }
}

fn eval(g: &Graph, slot: &mut Slot, i: usize) -> Result<i64, Stop> {
    if !slot.is_main && g.fails == Some(i) && !g.failed.swap(true, SeqCst) {
        return Err(Stop::Cancelled);
    }
    let mut v = 1;
    for &d in g.deps[i] {
        v += force(g, slot, d)?;
    }
    Ok(v)
}

struct GraphDriver(Arc<Graph>);

impl Driver for GraphDriver {
    fn new_user(&self, _rt: &Runtime) -> *mut () {
        ptr::null_mut()
    }
    fn run_task(&self, _rt: &Runtime, slot: &mut Slot) {
        let _ = force(&self.0, slot, slot.task.start as usize);
    }
    fn on_switch(&self, _slot: &mut Slot, _w: &mut Worker) {}
}

/// Queues a task for each of `tasks`, then forces node 0 on the main fiber.
/// `None` is infinite recursion. Returns the number of deadlocks resolved.
fn run_graph(
    workers: usize,
    eager: bool,
    deps: &'static [&'static [usize]],
    fails: Option<usize>,
    tasks: &'static [usize],
    want: Option<i64>,
) -> usize {
    let g = Arc::new(Graph {
        cells: deps.iter().map(|_| Cell::new(Word::EMPTY)).collect(),
        deps,
        fails,
        failed: AtomicBool::new(false),
    });
    let rt = Runtime::start(workers, Box::new(GraphDriver(g.clone())), 2 << 20).unwrap();
    if eager {
        rt.set_eager_wakes();
    }
    let deadlocks = Arc::new(AtomicUsize::new(0));
    let (out, g2) = (deadlocks.clone(), g.clone());
    rt.run_main(
        ptr::null_mut(),
        Box::new(move |slot: &mut Slot| {
            for &t in tasks {
                let t = Task {
                    kind: 1,
                    obj: Word::EMPTY,
                    start: t as u32,
                    len: 1,
                };
                slot.runtime().submit_urgent(slot.worker(), t);
            }
            match force(&g2, slot, 0) {
                Ok(v) => assert_eq!(Some(v), want),
                Err(Stop::Recursion) => assert_eq!(None, want),
                Err(Stop::Cancelled) => unreachable!(),
            }
            out.store(slot.runtime().deadlocks.load(Relaxed), SeqCst);
        }),
    )
    .unwrap();
    deadlocks.load(SeqCst)
}

const DAG: &[&[usize]] = &[&[1, 2, 3], &[4, 5], &[5, 4], &[2, 5], &[5], &[]];

#[test]
fn main_gets_every_shared_thunk() {
    check(|| {
        let n = run_graph(3, true, DAG, None, &[1, 2, 3, 4, 5], Some(15));
        assert_eq!(n, 0, "a graph without a cycle deadlocked");
    });
}

#[test]
fn main_gets_every_shared_thunk_without_eager_wakes() {
    check(|| {
        let n = run_graph(2, false, DAG, None, &[1, 2, 3, 4, 5], Some(15));
        assert_eq!(n, 0, "a graph without a cycle deadlocked");
    });
}

#[test]
fn a_helper_that_fails_leaves_the_thunk_to_its_waiters() {
    check(|| {
        let n = run_graph(3, true, DAG, Some(5), &[1, 2, 3, 4, 5], Some(15));
        assert_eq!(n, 0, "a graph without a cycle deadlocked");
    });
}

#[test]
fn a_cycle_split_over_helpers_is_infinite_recursion() {
    check(|| {
        const CYCLE: &[&[usize]] = &[&[1], &[2], &[3], &[1]];
        run_graph(3, true, CYCLE, None, &[2, 3], None);
    });
}

#[test]
fn a_cycle_can_deadlock_again_after_the_first_was_broken() {
    check(|| {
        const CYCLE: &[&[usize]] = &[&[1], &[2], &[3], &[1]];
        run_graph(3, true, CYCLE, None, &[2, 3, 1, 3, 2, 1, 3, 2], None);
    });
}

#[test]
fn many_parked_fibers_overflow_the_ready_lane() {
    check(|| {
        const HUB: &[&[usize]] = &[&[1, 2, 3, 4, 5, 6], &[6], &[6], &[6], &[6], &[6], &[7], &[]];
        run_graph(3, true, HUB, None, &[6, 1, 2, 3, 4, 5], Some(18));
    });
}

/// The evaluator prints and returns what it does at one worker.
#[rstest]
#[case::cycle("cycle")]
#[case::cycle_two_ranges("cycle-two-ranges")]
#[case::cycle_deep("cycle-deep")]
#[case::error_elem("error-elem")]
#[case::try_eval("try-eval")]
#[case::trace_once("trace-once")]
#[case::warn_once("warn-once")]
#[case::drv("drv")]
#[case::fn_identity("fn-identity")]
#[case::print_code("print-code")]
#[case::print_code_single("print-code-single")]
#[case::lint_speculated("lint-speculated")]
#[case::lint_demanded("lint-demanded")]
#[case::lint_ahead("lint-ahead")]
#[case::trace_ahead("trace-ahead")]
#[case::warn_ahead("warn-ahead")]
#[case::lint_shared_ahead("lint-shared-ahead")]
#[case::trace_shared_ahead("trace-shared-ahead")]
#[case::lint_shared_helper("lint-shared-helper")]
#[case::lint_map_twice("lint-map-twice")]
#[case::lint_try_helper("lint-try-helper")]
#[case::lint_shared_map("lint-shared-map")]
#[case::route_map_attrs("route-map-attrs")]
#[case::route_stress("route-stress")]
fn eval_matches_one_worker(#[case] name: &str) {
    check(concurrent_eval::interleaved(name));
}

#[test]
#[ignore = "helpers show here, see numtide/iets#567"]
fn a_map_entry_only_a_helper_forced_prints_as_code() {
    let expr = "let m = builtins.mapAttrs (n: v: v + 1) { a = 1; b = 2; c = 3; d = 4; }; \
                in builtins.seq (builtins.any (x: x > 0) (builtins.attrValues m)) m";
    check(concurrent_eval::interleaved_expr(expr, false));
}

#[test]
#[ignore = "helpers show here, see numtide/iets#607"]
fn names_a_helper_made_do_not_reorder_the_errors() {
    let expr = r#"let
        mk = n: builtins.listToAttrs [ { name = n + "1"; value = 1; } ];
        s = builtins.listToAttrs (map (n: { name = n + "1"; value = throw n; }) [ "q" "p" ]);
      in builtins.deepSeq (map mk [ "p" "q" "r" "s" "t" "u" "v" "w" "x" ]) (builtins.deepSeq s 1)"#;
    check(concurrent_eval::interleaved_expr(expr, true));
}

#[test]
#[ignore = "needs IETS_INTERLEAVE_EXPR"]
fn eval_of_an_expression_from_the_environment() {
    let expr = env::var("IETS_INTERLEAVE_EXPR").expect("IETS_INTERLEAVE_EXPR is set");
    check(concurrent_eval::interleaved_expr(&expr, true));
}

#[test]
fn shuttle_sees_a_lost_wakeup() {
    let r = panic::catch_unwind(|| {
        check(|| {
            let ready = Arc::new(AtomicBool::new(false));
            let r2 = ready.clone();
            let word = Arc::new(AtomicU32::new(0));
            let w2 = word.clone();
            let t = thread::spawn(move || {
                if !r2.load(SeqCst) {
                    futex_wait(&w2, 0);
                }
            });
            ready.store(true, SeqCst);
            futex_wake(&word, 1);
            hint::spin_loop();
            t.join().unwrap();
        });
    });
    assert!(r.is_err());
}
