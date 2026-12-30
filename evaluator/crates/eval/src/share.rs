//! One result for the calls of a file's function with equal arguments. A prototype, off unless `NIXEVAL_SHARE=1`.
//!
//! `import` of a file whose path ends with one of `Settings::files` gives the function inside of the builtin `aheadShared`.
//! A call of it looks for an earlier call with the same arguments and gives the cell of that result.
//!
//! "The same" means that no expression can tell the two apart, positions of names included. Data is compared by content,
//! and a function by its code and by the variables that this code can read (`collect/uses.rs`).
//!
//! A comparison has to force the arguments, and Nix perhaps never does that. So only a helper compares: its failures, its
//! texts and its values are invisible (`ahead.rs`). The main thread asks with `Vm::settle` and reads the answer. If there is
//! none, the call is a new one. With one thread nothing is shared.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::builtins::internal_builtin;
use crate::error::Failed;
use crate::heap::{FIRST_OBJECT, SLOTS, at, state};
use crate::par;
use crate::vm::Vm;
use crate::word::*;

pub(crate) struct Settings {
    pub on: bool,
    /// The ends of the paths of the files whose function is shared.
    files: Vec<Vec<u8>>,
    /// How many results stay. The one that was not used for the longest time goes first.
    keep: usize,
    /// How many of them, the newest ones, also keep their memory. The others go away when nothing else has them.
    held: usize,
    /// A comparison that looks at more pairs of values gives up.
    budget: usize,
    /// The main thread waits no longer for a comparison.
    wait: Duration,
    /// Two sets are the same only if their names have the same positions.
    positions: bool,
    log: bool,
}

pub(crate) fn settings() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        let number = |name: &str, default: usize| var(name).and_then(|text| text.parse().ok()).unwrap_or(default);
        let files = var("NIXEVAL_SHARE_FILES").unwrap_or_else(|| "/pkgs/top-level/default.nix".to_string());
        Settings {
            on: var("NIXEVAL_SHARE").is_some_and(|text| text != "0"),
            files: files.split(':').map(|end| end.as_bytes().to_vec()).collect(),
            keep: number("NIXEVAL_SHARE_KEEP", 4),
            held: number("NIXEVAL_SHARE_HELD", 1),
            budget: number("NIXEVAL_SHARE_BUDGET", 100_000),
            wait: Duration::from_millis(number("NIXEVAL_SHARE_WAIT_MS", 2000) as u64),
            positions: number("NIXEVAL_SHARE_POSITIONS", 1) != 0,
            log: number("NIXEVAL_SHARE_LOG", 0) != 0,
        }
    })
}

/// A call and its result.
#[derive(Clone, Copy)]
pub(crate) struct Share {
    pub f: Word,
    pub args: Word,
    pub result: Word,
    used: u64,
}

/// The entries that were used at this time or later keep their memory.
pub(crate) fn held_from(shares: &[Share]) -> u64 {
    let held = settings().held;
    let mut used: Vec<u64> = shares.iter().map(|share| share.used).collect();
    used.sort_unstable_by(|a, b| b.cmp(a));
    if held == 0 { u64::MAX } else { used.get(held - 1).copied().unwrap_or(0) }
}

/// Their places: the roots.
pub(crate) fn held_places(shares: &mut [Share]) -> impl Iterator<Item = &mut Word> {
    let least = held_from(shares);
    shares.iter_mut().filter(move |share| share.is_held(least)).flat_map(|share| share.places())
}

impl Share {
    pub fn is_held(&self, least: u64) -> bool {
        self.used >= least
    }

    pub fn places(&mut self) -> [&mut Word; 3] {
        [&mut self.f, &mut self.args, &mut self.result]
    }
}

pub static HITS: AtomicUsize = AtomicUsize::new(0);
pub static MISSES: AtomicUsize = AtomicUsize::new(0);
static CLOCK: AtomicU64 = AtomicU64::new(1);
/// Not 0 while the main thread waits for a comparison: the longest wait in ms.
static WAIT_MS: AtomicU64 = AtomicU64::new(0);

/// The longest time for which `Vm::settle` waits now, if a comparison runs.
pub(crate) fn wait_cap() -> Option<Duration> {
    match WAIT_MS.load(Ordering::Relaxed) {
        0 => None,
        ms => Some(Duration::from_millis(ms)),
    }
}

fn builtin(name: &'static str, place: &'static OnceLock<Word>) -> Word {
    *place.get_or_init(|| internal_builtin(name))
}

fn shared_builtin() -> Word {
    static WORD: OnceLock<Word> = OnceLock::new();
    builtin("aheadShared", &WORD)
}

/// Why two arguments are not the same, for the log.
type Reason = &'static str;

/// A pair of cells that waits.
#[derive(Clone, Copy)]
struct Pair {
    x: Word,
    y: Word,
    /// For the log: the entry of `Trail` that says where the pair is.
    at: u32,
}

/// For the log: how the comparison came to each pair.
#[derive(Default)]
struct Trail(Vec<(u32, String)>);

impl Trail {
    fn add(&mut self, from: u32, step: impl FnOnce() -> String) -> u32 {
        if !settings().log {
            return 0;
        }
        self.0.push((from, step()));
        self.0.len() as u32
    }

    fn show(&self, mut at: u32) -> String {
        let mut steps = Vec::new();
        while at != 0 {
            let (from, step) = &self.0[at as usize - 1];
            steps.push(step.clone());
            at = *from;
        }
        steps.reverse();
        steps.join(" ")
    }
}

impl Vm {
    /// The result of `import` for a file: the function itself, or the function that shares its results.
    pub(crate) fn share_import(&mut self, path: &[u8], cell: Word) -> Result<Word, Failed> {
        let settings = settings();
        // Only a helper compares, so one thread has nothing to share.
        if !settings.on || !par::is_on() {
            return Ok(cell);
        }
        let file = self.imported_path(path).unwrap_or_default();
        if !settings.files.iter().any(|end| file.ends_with(end)) {
            return Ok(cell);
        }
        let function = self.forced(cell)?;
        if self.heap.lambda(function).is_none() {
            return Ok(cell);
        }
        Ok(self.heap.partial(shared_builtin(), &[cell]))
    }

    /// The function inside of a function that shares its results.
    pub(crate) fn unshared(&self, function: Word) -> Word {
        match self.heap.as_partial(function) {
            Some((outer, &[inner])) if settings().on && outer == shared_builtin() => self.heap.done(inner).unwrap_or(function),
            _ => function,
        }
    }

    /// `f x`, as a cell. It is the cell of an earlier call if that had the same argument.
    pub(crate) fn share_call(&mut self, f: Word, x: Word) -> Result<Word, Failed> {
        let settings = settings();
        let mut i = usize::MAX;
        loop {
            // No word stays here over a comparison: it can end with other words in the table.
            let entry = {
                let _lock = self.files.lock();
                i = i.min(self.files.shares.len());
                loop {
                    if i == 0 {
                        break None;
                    }
                    i -= 1;
                    if self.files.shares[i].f == f {
                        break Some(self.files.shares[i]);
                    }
                }
            };
            let Some(entry) = entry else { break };
            if entry.args == x || self.same_args(x, entry.args)? {
                let is_helper = self.is_helper();
                let _lock = self.files.lock();
                let now = CLOCK.fetch_add(1, Ordering::Relaxed);
                let found = self.files.shares.iter_mut().find(|share| share.args == entry.args && share.f == f);
                if let Some(share) = found {
                    share.used = now;
                    // The entry lives as long as its argument, so it takes the one of its newest user.
                    if !is_helper {
                        share.args = x;
                    }
                    HITS.fetch_add(1, Ordering::Relaxed);
                    return Ok(share.result);
                }
            }
        }
        MISSES.fetch_add(1, Ordering::Relaxed);
        let result = self.heap.app(f, &[x]);
        let _lock = self.files.lock();
        let used = CLOCK.fetch_add(1, Ordering::Relaxed);
        let shares = &mut self.files.shares;
        shares.push(Share { f, args: x, result, used });
        if shares.len() > settings.keep {
            let oldest = (0..shares.len()).min_by_key(|&i| shares[i].used).expect("an entry");
            shares.remove(oldest);
        }
        Ok(result)
    }

    /// Whether the cells `x` and `y` are the same argument, as far as somebody could find out without a trace.
    fn same_args(&mut self, x: Word, y: Word) -> Result<bool, Failed> {
        if self.is_helper() {
            return self.guess(|vm| vm.same_deep(x, y));
        }
        if !par::is_on() {
            return Ok(false);
        }
        let start = std::time::Instant::now();
        let same = self.thunk_ahead("aheadSameArgs", &[x, y]);
        WAIT_MS.store(settings().wait.as_millis().max(1) as u64, Ordering::Relaxed);
        // Nix does not need it, as if there was a cell that is `false`.
        self.settle(&[same, FALSE]);
        WAIT_MS.store(0, Ordering::Relaxed);
        let answer = self.heap.done(same);
        if settings().log {
            let answer = if answer.is_none() { "no answer" } else { "an answer" };
            eprintln!("share: {answer} after {} ms", start.elapsed().as_millis());
        }
        Ok(answer == Some(TRUE))
    }

    /// The comparison, for a helper.
    pub(crate) fn same_deep(&mut self, x: Word, y: Word) -> Result<bool, Failed> {
        if !self.is_helper() {
            return Ok(false);
        }
        let before = std::mem::replace(&mut self.ops.sharing, true);
        let (mut steps, mut forced) = (0, 0);
        let result = self.same_pairs(x, y, &mut steps, &mut forced);
        self.ops.sharing = before;
        if settings().log {
            match &result {
                Ok(Ok(())) => eprintln!("share: same after {steps} pairs, {forced} forced"),
                Ok(Err(reason)) => eprintln!("share: not the same after {steps} pairs, {forced} forced: {reason}"),
                Err(_) => eprintln!("share: the helper gave up after {steps} pairs, {forced} forced"),
            }
        }
        result.map(|same| same.is_ok())
    }

    /// The inner `Err` says why they are not the same. Cells and values that are in each other count as the same if nothing
    /// else differs.
    fn same_pairs(
        &mut self,
        x: Word,
        y: Word,
        steps: &mut usize,
        forced: &mut usize,
    ) -> Result<Result<(), Reason>, Failed> {
        let settings = settings();
        let mut seen: HashSet<(Word, Word)> = HashSet::new();
        let mut work = vec![Pair { x, y, at: 0 }];
        let mut trail = Trail::default();
        let mut at;
        macro_rules! differ {
            ($reason:expr) => {{
                if settings.log {
                    eprintln!("share: differs at: {}", trail.show(at));
                }
                return Ok(Err($reason));
            }};
        }
        while let Some(Pair { x, y, at: place }) = work.pop() {
            at = place;
            *steps += 1;
            if *steps > settings.budget {
                differ!("too many values");
            }
            self.go_on_ahead()?;
            if x == y {
                continue;
            }
            // A value that one side has is evaluated on the other side, too. So a comparison costs no more than the
            // older call has cost already. Two thunks that nobody has forced are the same if their recipes are.
            let (a, b) = match (self.heap.done(x), self.heap.done(y)) {
                (Some(a), Some(b)) => (a, b),
                (None, None) => {
                    if self.is_busy(x) || self.is_busy(y) {
                        differ!("a value is being evaluated");
                    }
                    if !seen.insert((x, y)) {
                        continue;
                    }
                    match self.same_recipes(x, y, &mut work, (&mut trail, at)) {
                        Ok(()) => continue,
                        Err(reason) => differ!(reason),
                    }
                }
                (a, b) => {
                    if self.is_busy(x) || self.is_busy(y) {
                        differ!("a value is being evaluated");
                    }
                    *forced += 1;
                    match (a, b) {
                        (Some(a), _) => (a, self.forced(y)?),
                        (_, b) => (self.forced(x)?, b.expect("a value")),
                    }
                }
            };
            if a == b {
                continue;
            }
            if self.heap.is_string(a) || self.heap.is_string(b) {
                let same = self.heap.is_string(a)
                    && self.heap.is_string(b)
                    && self.text_of(a) == self.text_of(b)
                    && self.heap.is_from_set(a) == self.heap.is_from_set(b)
                    && {
                        let (c, d) = (self.heap.context(a), self.heap.context(b));
                        c == d || self.ctxs.settled(c) == self.ctxs.settled(d)
                    };
                if !same {
                    differ!("strings");
                }
                continue;
            }
            if !is_obj(a) || !is_obj(b) {
                differ!("plain values");
            }
            if !seen.insert((a, b)) {
                continue;
            }
            let pair = |x: Word, y: Word, at: u32| Pair { x, y, at };
            if self.heap.is_list(a) && self.heap.is_list(b) {
                let count = self.length(a);
                if count != self.length(b) {
                    differ!("lists of two lengths");
                }
                for i in 0..count {
                    let to = trail.add(at, || format!("[{i}]"));
                    work.push(pair(self.heap.item(a, i), self.heap.item(b, i), to));
                }
            } else if self.is_set(a) && self.is_set(b) {
                if settings.positions && self.origin_of(a) != self.origin_of(b) {
                    differ!("sets from two places");
                }
                let (left, right) = (self.shape_of(a), self.shape_of(b));
                if left == right {
                    let (xs, ys) = (self.cells(a), self.cells(b));
                    for i in 0..self.shapes.size(left) {
                        let to = trail.add(at, || self.name_text(left, i));
                        work.push(pair(xs.at(i), ys.at(i), to));
                    }
                } else {
                    if self.shapes.size(left) != self.shapes.size(right) {
                        differ!("sets with other names");
                    }
                    let names = self.shapes.names(left).to_vec();
                    for (i, name) in names.into_iter().enumerate() {
                        let x = self.get(a, name).expect("a name of the shape");
                        let Some(y) = self.get(b, name) else { differ!("sets with other names") };
                        let to = trail.add(at, || self.name_text(left, i as u32));
                        work.push(pair(x, y, to));
                    }
                }
            } else if let (Some((body, frame)), Some((other, other_frame))) = (self.heap.lambda(a), self.heap.lambda(b)) {
                if body != other {
                    differ!("functions with other code");
                }
                if let Err(reason) = self.same_frames(body, frame, other_frame, &mut work, (&mut trail, at)) {
                    differ!(reason);
                }
            } else if let (Some((f, xs)), Some((g, ys))) = (self.heap.as_partial(a), self.heap.as_partial(b)) {
                if xs.len() != ys.len() {
                    differ!("partial applications");
                }
                let (xs, ys) = (xs.to_vec(), ys.to_vec());
                let to = trail.add(at, || "(partial)".to_string());
                work.push(pair(f, g, to));
                work.extend(xs.iter().zip(&ys).map(|(&x, &y)| pair(x, y, to)));
            } else if let (Some(x), Some(y)) = (self.heap.as_float(a), self.heap.as_float(b)) {
                if x.to_bits() != y.to_bits() {
                    differ!("numbers");
                }
            } else if let (Some(x), Some(y)) = (self.heap.as_int(a), self.heap.as_int(b)) {
                if x != y {
                    differ!("numbers");
                }
            } else if !(self.heap.as_path(a).is_some() && self.heap.as_path(a) == self.heap.as_path(b)) {
                differ!("values of two kinds");
            }
        }
        Ok(Ok(()))
    }

    fn name_text(&self, shape: ShapeId, i: u32) -> String {
        format!(".{}", String::from_utf8_lossy(self.syms.text(self.shapes.names(shape)[i as usize])))
    }

    fn is_busy(&self, cell: Word) -> bool {
        // SAFETY: the address of a thunk.
        is_thunk(cell) && par::is_busy(unsafe { par::read(at(cell)) })
    }

    /// Adds the variables that the code of `body` can read in two frames.
    fn same_frames(
        &mut self,
        body: BodyId,
        mut frame: Word,
        mut other: Word,
        work: &mut Vec<Pair>,
        (trail, from): (&mut Trail, u32),
    ) -> Result<(), Reason> {
        let is_frame = |frame: Word| is_obj(frame) && frame >= FIRST_OBJECT;
        let mut depth = 0;
        for (group_depth, slots) in self.slots_read_by(body) {
            while depth < group_depth {
                if frame == other {
                    return Ok(());
                }
                if !is_frame(frame) || !is_frame(other) {
                    return Err("a frame outside of the heap");
                }
                // SAFETY: two frames, which have the frame around them here.
                (frame, other) = unsafe { (*at(frame).add(1), *at(other).add(1)) };
                depth += 1;
            }
            if frame == other {
                return Ok(());
            }
            if !is_frame(frame) || !is_frame(other) {
                return Err("a frame outside of the heap");
            }
            for slot in slots {
                // SAFETY: the code reads this slot, so the frame has it.
                let [x, y] = [frame, other].map(|frame| unsafe {
                    assert!(*at(frame) as u8 == Kind::Frame as u8 && slot < *at(frame) >> 8);
                    par::read(at(frame).add(SLOTS + slot as usize))
                });
                // A slot that nothing has filled yet.
                if [x, y].iter().any(|&cell| is_obj(cell) && cell < FIRST_OBJECT) {
                    return Err("a variable without a value");
                }
                let to = trail.add(from, || {
                    let pos = self.function_pos(body);
                    let place = String::from_utf8_lossy(&self.show_pos(pos)).into_owned();
                    format!("<code {body} {place} frame {group_depth} slot {slot}>")
                });
                work.push(Pair { x, y, at: to });
            }
        }
        Ok(())
    }

    /// For two thunks that nobody has forced: the same code, and then the variables decide.
    fn same_recipes(
        &mut self,
        x: Word,
        y: Word,
        work: &mut Vec<Pair>,
        (trail, from): (&mut Trail, u32),
    ) -> Result<(), Reason> {
        // SAFETY: the addresses of two thunks.
        let ((state, second), (other_state, other_second)) =
            unsafe { (crate::heap::read_shared::<true>(at(x)), crate::heap::read_shared::<true>(at(y))) };
        if state != other_state {
            return Err("variables of functions with other code");
        }
        match state & 3 {
            state::CODE => self.same_frames(state >> 2, second, other_second, work, (trail, from)),
            state::APPLY if state & state::BUSY_APPLY == 0 => {
                let to = trail.add(from, || "(call)".to_string());
                work.push(Pair { x: second, y: other_second, at: to });
                for i in 0..par::argument_count(state) as usize {
                    // SAFETY: the arguments of two applications.
                    let (x, y) = unsafe { (*at(x).add(SLOTS + i), *at(y).add(SLOTS + i)) };
                    work.push(Pair { x, y, at: to });
                }
                Ok(())
            }
            _ => Err("a variable of a function is being evaluated"),
        }
    }
}

pub fn report() {
    if settings().log {
        eprintln!("share: {} shared, {} new", HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed));
    }
}
