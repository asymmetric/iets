//! EXPERIMENT. How much would be live if closures or selections kept less. Set `EXPLORE` to `measure` for the numbers, which go to
//! stderr at each collection. It needs one thread and `--check off`.

use std::collections::HashSet;
use std::io::Write;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use super::*;
use crate::code::op;
use crate::heap::{SLOTS, kind_at, read_pair};
use crate::set::{COUNT, FLAT, LAYERS};
use crate::shape::Shapes;

pub(super) static IS_COPY: AtomicBool = AtomicBool::new(false);
static PENDING: OnceLock<Vec<Word>> = OnceLock::new();
const FILE: &str = "explore-void";

pub(super) fn measures() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("EXPLORE").is_some_and(|mode| mode == "measure"))
}

/// Whether collections resolve selections (`EXPLORE_SELECT=1`).
pub(super) fn selects() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("EXPLORE_SELECT").is_some_and(|mode| mode == "1"))
}

/// The cell of a name, if nothing has to be made for it. `Err` if nobody knows, `Ok(None)` if it is absent.
pub(super) unsafe fn cell_of(shapes: &Shapes, set: Word, name: Sym) -> Result<Option<Word>, ()> {
    unsafe {
        if set == EMPTY_SET {
            return Ok(None);
        }
        if !is_obj(set) {
            return Err(());
        }
        let object = at(set);
        let kind = kind_at(object);
        if kind == Kind::Overlay as u32 {
            let flat = *object.add(FLAT);
            if flat != 0 {
                return cell_of(shapes, flat, name);
            }
            for i in (0..*object.add(COUNT) as usize).rev() {
                if let Some(cell) = cell_of(shapes, *object.add(LAYERS + i), name)? {
                    return Ok(Some(cell));
                }
            }
            return Ok(None);
        }
        if kind != Kind::Set as u32 && kind != Kind::Mapped as u32 {
            return Err(());
        }
        let Some(slot) = shapes.find(*object.add(1), name) else { return Ok(None) };
        match *object.add(SLOTS + slot as usize) {
            HOLE => Err(()),
            cell => Ok(Some(cell)),
        }
    }
}

const DEPTH: usize = 6;

/// The value of a cell, also through selections that nobody did yet.
unsafe fn value_of(shapes: &Shapes, code: &Code, mut cell: Word, depth: usize) -> Option<Word> {
    for _ in 0..DEPTH {
        if !is_thunk(cell) {
            return Some(cell);
        }
        let (head, second) = unsafe { read_pair(at(cell)) };
        cell = match head & 3 {
            state::DONE => second,
            state::CODE if depth > 0 => unsafe { selected(shapes, code, head >> 2, second, depth - 1)? },
            _ => return None,
        };
    }
    None
}

/// What a body gives that only selects from sets that are there: the cell, which can be a thunk.
pub(super) unsafe fn selected(shapes: &Shapes, code: &Code, b: BodyId, frame: Word, depth: usize) -> Option<Word> {
    unsafe {
        let slot = |mut frame: Word, slot: u32, depth: u32| {
            for _ in 0..depth {
                frame = *at(frame).add(1);
            }
            *at(frame).add(SLOTS + slot as usize)
        };
        // A slot that has no cell yet, see `trial::clear`.
        let some = |cell: Word| (cell != 0).then_some(cell);
        let mut pc = code.body(b).pc;
        let word = code.word(pc);
        let a = word >> 8;
        let mut cell = match word & 0xFF {
            op::LOC => some(slot(frame, a, 0))?,
            op::LOCD | op::LSEL => some(slot(frame, a & 0xFFFF, a >> 16))?,
            op::WIDE => some(slot(frame, code.word(pc + 4), code.word(pc + 8)))?,
            op::WVAR => {
                let name = code.word(pc + 4);
                let mut found = None;
                for i in 0..a {
                    let set = match crate::code::desc::read(code.word(pc + 8 + 4 * i)) {
                        crate::code::desc::Desc::Local { slot: s, depth } => slot(frame, s, depth),
                        crate::code::desc::Desc::WideLocal(i) => slot(frame, code.descs.get(i), code.descs.get(i + 1)),
                        _ => return None,
                    };
                    let set = value_of(shapes, code, some(set)?, depth)?;
                    found = cell_of(shapes, set, name).ok()?;
                    if found.is_some() {
                        break;
                    }
                }
                found?
            }
            _ => return None,
        };
        pc += 4 * crate::code::length_of(word);
        loop {
            let word = code.word(pc);
            match word & 0xFF {
                op::RET => return Some(cell),
                op::SEL => {
                    let set = value_of(shapes, code, cell, depth)?;
                    cell = cell_of(shapes, set, code.word(pc + 4)).ok()??;
                }
                _ => return None,
            }
            pc += 4 * crate::code::length_of(word);
        }
    }
}


/// Collections, and the time of all of them and of reading their old parts, in ns.
pub(super) static COLLECTIONS: AtomicUsize = AtomicUsize::new(0);
pub(super) static TIME: AtomicUsize = AtomicUsize::new(0);
pub(super) static OLD_TIME: AtomicUsize = AtomicUsize::new(0);

pub(super) extern "C" fn end_times() {
    let n = |a: &AtomicUsize| a.load(Ordering::Relaxed);
    eprintln!("TIMES {} {:.3} {:.3}", n(&COLLECTIONS), n(&TIME) as f64 / 1e9, n(&OLD_TIME) as f64 / 1e9);
}

/// `EXPLORE_ZYGOTE=<fifo>`: after the first result, the process waits. For each byte in the pipe, a copy of it makes the rest.
pub(super) fn zygote() -> Option<&'static String> {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    PATH.get_or_init(|| std::env::var("EXPLORE_ZYGOTE").ok()).as_ref()
}

pub(super) fn is_zygote_point() -> bool {
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    // The first call comes before the first result.
    CALLS.fetch_add(1, Ordering::Relaxed) == 1
}

fn rollup() -> String {
    let text = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    let field = |name: &str| {
        text.lines().find(|line| line.starts_with(name)).and_then(|line| line.split_whitespace().nth(1)).unwrap_or("?").to_string()
    };
    format!("rss_kb {} anonymous_kb {} private_dirty_kb {}", field("Rss:"), field("Anonymous:"), field("Private_Dirty:"))
}

/// The pages of this process that are in memory, as (page number, only this process has it).
fn pages() -> Vec<(u64, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut found = Vec::new();
    let Ok(mut map) = std::fs::File::open("/proc/self/pagemap") else { return found };
    for line in std::fs::read_to_string("/proc/self/maps").unwrap_or_default().lines() {
        let Some((from, to)) = line.split(' ').next().and_then(|range| range.split_once('-')) else { continue };
        let (Ok(from), Ok(to)) = (u64::from_str_radix(from, 16), u64::from_str_radix(to, 16)) else { continue };
        if line.contains("[vsyscall]") || to - from > 64 << 30 {
            continue;
        }
        let mut page = from >> 12;
        let mut buffer = vec![0u8; 8 << 12];
        while page < to >> 12 {
            let count = ((to >> 12) - page).min(buffer.len() as u64 / 8) as usize;
            if map.seek(SeekFrom::Start(page * 8)).is_err() || map.read_exact(&mut buffer[..count * 8]).is_err() {
                break;
            }
            for i in 0..count {
                let entry = u64::from_ne_bytes(buffer[i * 8..i * 8 + 8].try_into().unwrap());
                if entry >> 63 & 1 == 1 {
                    found.push((page + i as u64, entry >> 56 & 1 == 1));
                }
            }
            page += count as u64;
        }
    }
    found
}

fn place_of(page: u64) -> usize {
    const BASE: u64 = 0x5C00_0000;
    let address = page << 12;
    if address < BASE {
        0
    } else if address < BASE + (64 << 20) + (1 << 30) + (64 << 20) {
        1
    } else if address < BASE + (24 << 30) {
        2
    } else {
        3
    }
}
const PLACES: [&str; 4] = ["program and low tables", "stacks and code", "heap", "other tables and allocator"];

static SAVED: OnceLock<HashSet<u64>> = OnceLock::new();

extern "C" fn end_of_copy() {
    let mut copied = [0usize; 4];
    if let Some(saved) = SAVED.get() {
        for (page, is_own) in pages() {
            if is_own && saved.contains(&page) {
                copied[place_of(page)] += 1;
            }
        }
    }
    eprintln!("ZYGOTE copy at its end: pages of the saved ones that it wrote, by place {copied:?}; {}", rollup());
}

pub(super) fn wait_as_zygote(before: usize, after: usize) {
    use std::io::Read;
    unsafe extern "C" {
        fn atexit(f: extern "C" fn()) -> i32;
        fn wait4(pid: i32, status: *mut i32, options: i32, usage: *mut i64) -> i32;
    }
    let _ = std::io::stdout().flush();
    let mut sizes = [0usize; 4];
    if std::env::var_os("EXPLORE_ZYGOTE_PAGES").is_some() {
        let saved: HashSet<u64> = pages().into_iter().map(|(page, _)| page).collect();
        saved.iter().for_each(|&page| sizes[place_of(page)] += 1);
        let _ = SAVED.set(saved);
    }
    eprintln!("ZYGOTE ready: heap {before} -> {after} bytes after a collection; pages in memory by place {PLACES:?} {sizes:?}; {}", rollup());
    loop {
        let mut byte = [0u8];
        let got = std::fs::File::open(zygote().unwrap()).and_then(|mut pipe| pipe.read(&mut byte)).unwrap_or(0);
        if got == 0 || byte[0] == b'q' {
            std::process::exit(0);
        }
        unsafe {
            let child = fork();
            if child == 0 {
                atexit(end_of_copy);
                return;
            }
            let (mut status, mut usage) = (0, [0i64; 18]);
            wait4(child, &mut status, 0, usage.as_mut_ptr());
            let time = |i: usize| usage[i] as f64 + usage[i + 1] as f64 / 1e6;
            eprintln!("ZYGOTE done: status {status} user {:.3} system {:.3} minor_faults {}", time(0), time(2), usage[8]);
        }
    }
}

pub(super) static FORCE: AtomicBool = AtomicBool::new(false);

/// `EXPLORE_FREEZE=1`: what later results write into the memory that the first one left.
pub(super) fn freezes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("EXPLORE_FREEZE").is_some())
}

pub(super) fn after_result(now: EndWords) {
    static FIRST: OnceLock<(EndWords, Vec<[u32; 2]>, Vec<[u32; 2]>)> = OnceLock::new();
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    // The first call comes before the first system.
    if CALLS.fetch_add(1, Ordering::Relaxed) == 0 {
        return;
    }
    static LAST: std::sync::Mutex<usize> = std::sync::Mutex::new(0);
    let read = |from: Word, to: Word| (from..to).map(|w| unsafe { [*at(w), *at(w).add(1)] }).collect::<Vec<_>>();
    let made = bytes_before(now) - std::mem::replace(&mut *LAST.lock().unwrap(), bytes_before(now));
    let mut is_first = false;
    let (end, objects, thunks) = FIRST.get_or_init(|| {
        is_first = true;
        (now, read(FIRST_OBJECT, now.objects), read(FIRST_THUNK, now.thunks))
    });
    if is_first {
        return eprintln!("FREEZE first result: made {:.1} MiB", made as f64 / MIB as f64);
    }
    let changed = |first: Word, old: &[[u32; 2]]| {
        let mut pages = HashSet::new();
        let mut count = 0;
        for (i, &was) in old.iter().enumerate() {
            let w = first + i as Word;
            if unsafe { [*at(w), *at(w).add(1)] } != was {
                count += 1;
                pages.insert(w >> 9);
            }
        }
        (count, pages.len())
    };
    let (o, op) = changed(FIRST_OBJECT, objects);
    let (t, tp) = changed(FIRST_THUNK, thunks);
    eprintln!("FREEZE later: made {:.1} MiB; in the first {:.1} MiB so far: {t} thunk units of {} changed ({tp} pages of 4 KiB), {o} object units of {} ({op} pages)",
        made as f64 / MIB as f64, bytes_before(*end) as f64 / MIB as f64, thunks.len(), objects.len());
}

pub(super) static ENDS: std::sync::Mutex<Vec<EndWords>> = std::sync::Mutex::new(Vec::new());

/// Live bytes among the newest memory, for windows that end now.
pub(super) fn show_windows(ground: &Ground, sizes: impl Fn(Word) -> usize) {
    let ends = ENDS.lock().unwrap();
    let now = *ends.last().unwrap();
    let mut line = String::new();
    for window in [1usize, 2, 4, 8, 16, 32, 64, 128, 256, 100000] {
        let from = ends.iter().rev().find(|&&end| bytes_before(now) - bytes_before(end) >= window * MIB);
        let from = match from {
            Some(&from) => from,
            None if window == 100000 => EndWords { objects: ground.objects.first, thunks: ground.thunks.first },
            None => continue,
        };
        let mut live = 0;
        for w in from.objects..now.objects {
            if ground.objects.has(w) {
                live += sizes(w).div_ceil(2) * 8;
            }
        }
        for w in from.thunks..now.thunks {
            if ground.thunks.has(w) {
                let (head, _) = unsafe { read_pair(at(w)) };
                live += if head & 3 == state::APPLY { (SLOTS + (head >> 2) as usize).div_ceil(2) } else { 1 } * 8;
            }
        }
        line += &format!(" {window}:{live}/{}", bytes_before(now) - bytes_before(from));
    }
    let (stack, moved) = (trial::ON_STACK.load(Ordering::Relaxed), trial::MOVED.load(Ordering::Relaxed));
    eprintln!("WINDOWS heap {} stackframes {} {line}", bytes_before(now), stack.saturating_sub(moved));
}

extern "C" fn end_copy() {
    let mut out = Vec::new();
    for &w in PENDING.get().into_iter().flatten() {
        let (head, _) = unsafe { read_pair(at(w)) };
        // A thunk that never ran is as before.
        if matches!(head & 3, state::CODE | state::APPLY) {
            out.extend_from_slice(&w.to_ne_bytes());
        }
    }
    let _ = std::fs::File::create(FILE).and_then(|mut file| file.write_all(&out));
}

/// The bytes of all that is live, by the kinds of objects. The first entry is for thunks.
pub(super) fn census(ground: &Ground, sizes: impl Fn(Word) -> usize) -> [usize; 16] {
    let mut bytes = [0; 16];
    for w in ground.objects.first..ground.objects.end {
        if ground.objects.has(w) {
            let kind = unsafe { kind_at(at(w)) } as usize;
            bytes[kind.min(15)] += sizes(w).div_ceil(2) * 8;
        }
    }
    for w in ground.thunks.first..ground.thunks.end {
        if ground.thunks.has(w) {
            let (head, _) = unsafe { read_pair(at(w)) };
            let units = if head & 3 == state::APPLY { (SLOTS + (head >> 2) as usize).div_ceil(2) } else { 1 };
            bytes[0] += units * 8;
        }
    }
    bytes
}

pub(super) fn show(name: &str, bytes: [usize; 16]) {
    let mib = |n: usize| n as f64 / MIB as f64;
    let kinds = ["thunk", "set", "list", "lambda", "str", "path", "float", "big", "pap", "frame", "mapped", "overlay", "buffer"];
    let parts: Vec<String> = (0..13).filter(|&i| bytes[i] >= MIB / 10).map(|i| format!("{} {:.1}", kinds[i], mib(bytes[i]))).collect();
    eprintln!("  {name:<14} {:7.1} MiB  {}", mib(bytes.iter().sum()), parts.join(", "));
}

/// Whether the heap has passed the next of the sizes in `EXPLORE_AT`, in MiB.
pub(super) fn is_time(bytes: usize) -> bool {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    static AT: OnceLock<Vec<usize>> = OnceLock::new();
    let sizes = AT.get_or_init(|| {
        let text = std::env::var("EXPLORE_AT").unwrap_or("100 200 300 400 500".into());
        text.split(' ').map(|n| n.parse::<usize>().unwrap() * MIB).collect()
    });
    let next = NEXT.load(Ordering::Relaxed);
    if FORCE.swap(false, Ordering::Relaxed) {
        return true;
    }
    let is_time = sizes.get(next).is_some_and(|&size| bytes >= size);
    NEXT.store(next + is_time as usize, Ordering::Relaxed);
    is_time
}

unsafe extern "C" {
    fn fork() -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

/// Makes a copy of the process and waits for its end. True in the copy.
pub(super) fn in_copy() -> bool {
    unsafe {
        let child = fork();
        if child != 0 {
            waitpid(child, &mut 0, 0);
        }
        child == 0
    }
}

/// Two processes from here on. True in the copy, which must not collect again. The other one gets what the copy never used.
pub(super) fn future(pending: Vec<Word>) -> Option<HashSet<Word>> {
    unsafe extern "C" {
        fn atexit(f: extern "C" fn()) -> i32;
        fn open(path: *const i8, flags: i32, ...) -> i32;
        fn dup2(a: i32, b: i32) -> i32;
    }
    let _ = std::fs::remove_file(FILE);
    unsafe {
        let child = fork();
        if child == 0 {
            let null = open(c"/dev/null".as_ptr().cast(), 1);
            dup2(null, 1);
            dup2(null, 2);
            let _ = PENDING.set(pending);
            IS_COPY.store(true, Ordering::Relaxed);
            atexit(end_copy);
            return None;
        }
        let mut status = 0;
        waitpid(child, &mut status, 0);
        let words = std::fs::read(FILE).unwrap_or_default();
        eprintln!("  copy ended with {status}, {} of {} pending thunks never ran", words.len() / 4, pending.len());
        Some(words.chunks_exact(4).map(|b| u32::from_ne_bytes(b.try_into().unwrap())).collect())
    }
}

pub(super) fn pending(ground: &Ground) -> Vec<Word> {
    let is_pending = |&w: &Word| {
        ground.thunks.has(w) && matches!(unsafe { read_pair(at(w)) }.0 & 3, state::CODE | state::APPLY)
    };
    (ground.thunks.first..ground.thunks.end).filter(is_pending).collect()
}


/// The largest groups of these thunks, by the file or by the late value that their code comes from.
pub(super) fn groups(
    void: &HashSet<Word>,
    code: &Code,
    files: &crate::files::Files,
    by_unit: bool,
) -> Vec<(String, HashSet<Word>)> {
    let mut found: std::collections::HashMap<String, HashSet<Word>> = Default::default();
    for &w in void {
        let (head, second) = unsafe { read_pair(at(w)) };
        let (body, kind) = if head & 3 == state::CODE {
            (Some(head >> 2), "")
        } else {
            let mut f = second;
            if is_thunk(f) {
                let (head, value) = unsafe { read_pair(at(f)) };
                f = if head & 3 == state::DONE { value } else { NULL };
            }
            let is_lambda = is_obj(f) && unsafe { kind_at(at(f)) } == Kind::Lambda as u32;
            (is_lambda.then(|| unsafe { *at(f) } >> 8), "call of ")
        };
        let place = body.and_then(|b| code.unit_of_body(b)).map_or("unknown".into(), |unit| {
            let of = code.units.get(unit).of;
            let file = files.file(of.file);
            let path = String::from_utf8_lossy(file.path).into_owned();
            let path = path.split_once("/nixos-").map_or(path.clone(), |p| p.1.split_once('/').map_or("", |p| p.1).into());
            let line = |byte: u32| 1 + files.text(of.file)[..byte as usize].iter().filter(|&&c| c == b'\n').count();
            let own = body.and_then(|b| code.late_of(b));
            if let Some(own) = own.filter(|_| by_unit) { format!("{path}:{} (not compiled yet)", line(code.lates.get(own).start)) } else if by_unit && of.late != NONE { format!("{path}:{}", line(code.lates.get(of.late).start)) } else { path }
        });
        found.entry(format!("{kind}{place}")).or_default().insert(w);
    }
    let mut all: Vec<_> = found.into_iter().collect();
    all.sort_by_key(|group| std::cmp::Reverse(group.1.len()));
    all.truncate(16);
    all
}

/// EXPERIMENTS for `//`, cheap results and early selections. They need one thread.
pub(crate) mod trial {
    use super::*;
    use std::sync::Mutex;

    static MODE: OnceLock<[bool; 3]> = OnceLock::new();
    pub static PROBE: Mutex<Option<Probe>> = Mutex::new(None);
    pub static MADE: Mutex<Vec<(Word, u32, Word)>> = Mutex::new(Vec::new());
    /// Updates, their bytes, those with the shape of the left side and their bytes, bytes since the last probe, then: tried and
    /// resolved thunks, and frames that stayed on the stack until then.
    static SUMS: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];

    #[derive(Clone, Copy)]
    pub struct Probe {
        pub left: Word,
        pub right: Word,
        pub bytes: usize,
        pub same: bool,
    }

    extern "C" fn end() {
        if !IS_COPY.load(Ordering::Relaxed) {
            eprintln!("SUMS {:?}", SUMS.each_ref().map(|n| n.load(Ordering::Relaxed)));
        }
    }

    #[inline(always)]
    fn mode() -> &'static [bool; 3] {
        MODE.get_or_init(|| {
            unsafe extern "C" {
                fn atexit(f: extern "C" fn()) -> i32;
            }
            let is = |name| std::env::var_os(name).is_some();
            let modes = [is("EXPLORE_OWN"), is("EXPLORE_REDO"), is("EXPLORE_EARLY")];
            if modes[0] || is("EXPLORE_SUMS") {
                unsafe { atexit(end) };
            }
            modes
        })
    }

    pub fn owns() -> bool {
        mode()[0]
    }

    pub fn redoes() -> bool {
        mode()[1]
    }

    #[inline(always)]
    pub fn is_early() -> bool {
        mode()[2]
    }

    /// Clears the slots of a new frame, so that `early` sees which ones have no cell yet.
    #[inline(always)]
    pub unsafe fn clear(frame: *mut u32, header: u32, first: usize) {
        if windows() && frame.addr() < crate::sys::CODE_START {
            ON_STACK.fetch_add((SLOTS + (header >> 8) as usize).div_ceil(2) * 8, Ordering::Relaxed);
        }
        if is_early() || windows() {
            for i in first..(header >> 8) as usize {
                unsafe { *frame.add(SLOTS + i) = 0 };
            }
        }
    }

    pub static ON_STACK: AtomicUsize = AtomicUsize::new(0);
    pub static MOVED: AtomicUsize = AtomicUsize::new(0);

    /// `EXPLORE=windows`: how much of the newest memory is live.
    #[inline(always)]
    pub fn windows() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("EXPLORE").is_some_and(|mode| mode == "windows"))
    }

    /// `EXPLORE_WHOLE=1`: closures keep all slots of all frames around them.
    #[inline(always)]
    pub fn whole() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("EXPLORE_WHOLE").is_some())
    }

    fn add(i: usize, n: usize) {
        SUMS[i].fetch_add(n, Ordering::Relaxed);
    }

    pub unsafe fn early(shapes: &Shapes, code: &Code, body: BodyId, frame: Word) -> Option<Word> {
        let found = unsafe { selected(shapes, code, body, frame, 0) };
        add(5, 1);
        add(6, found.is_some() as usize);
        found.map(|cell| {
            if !is_thunk(cell) {
                return cell;
            }
            let (head, value) = unsafe { read_pair(at(cell)) };
            if head == state::DONE { value } else { cell }
        })
    }

    pub fn made(thunk: Word, state: u32, frame: Word) {
        MADE.lock().unwrap().push((thunk, state, frame));
    }

    /// True if this one should be looked at.
    pub fn updated(shapes: &Shapes, left: Word, right: Word, result: Word) -> bool {
        static STEP: OnceLock<usize> = OnceLock::new();
        let step = *STEP.get_or_init(|| std::env::var("EXPLORE_OWN").ok().and_then(|n| n.parse().ok()).unwrap_or(1 << 20));
        if result == left || result == right || !is_obj(result) || !is_obj(left) {
            return false;
        }
        let bytes = unsafe { mark::size_of_object(shapes, at(result)) }.div_ceil(2) * 8;
        let is_set = |w| unsafe { kind_at(at(w)) } == Kind::Set as u32;
        let same = is_set(left) && is_set(result) && unsafe { *at(left).add(1) == *at(result).add(1) };
        add(0, 1);
        add(1, bytes);
        if same {
            add(2, 1);
            add(3, bytes);
        }
        add(4, bytes);
        if SUMS[4].load(Ordering::Relaxed) < step {
            return false;
        }
        SUMS[4].store(0, Ordering::Relaxed);
        *PROBE.lock().unwrap() = Some(Probe { left, right, bytes, same });
        true
    }

    /// Whether a body has no calls, no branches and no new cells, so that doing it again costs little.
    fn is_cheap(code: &Code, body: BodyId) -> bool {
        const CHEAP: [u32; 14] = [op::K, op::LOC, op::LOCD, op::WIDE, op::LSEL, op::SEL, op::PUSH, op::PUSHK, op::PUSHS, op::CATS,
            op::CATP, op::ADD, op::WVAR, op::ALIAS];
        let mut pc = code.body(body).pc;
        loop {
            let word = code.word(pc);
            if word & 0xFF == op::RET {
                return true;
            }
            if !CHEAP.contains(&(word & 0xFF)) {
                return false;
            }
            pc += 4 * crate::code::length_of(word);
        }
    }

    /// The strings that a cheap body made, by their thunks.
    pub fn cheap(code: &Code) -> std::collections::HashMap<Word, (u32, Word)> {
        let mut known = std::collections::HashMap::new();
        let mut found = std::collections::HashMap::new();
        for &(thunk, state, frame) in MADE.lock().unwrap().iter() {
            let (head, value) = unsafe { read_pair(at(thunk)) };
            let is_string = head == state::DONE && is_obj(value) && !is_thunk(value)
                && unsafe { kind_at(at(value)) } == Kind::Str as u32;
            if is_string && *known.entry(state >> 2).or_insert_with(|| is_cheap(code, state >> 2)) {
                found.insert(thunk, (state, frame));
            }
        }
        found
    }
}
