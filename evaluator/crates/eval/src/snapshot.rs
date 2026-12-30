//! EXPERIMENT. Saves the whole evaluator after a run into a file, and starts the next run from it.
//!
//! `EXPLORE_IMAGE=<file>` turns it on. A run that finds no good file evaluates as always and writes one at its end. A run that
//! finds one puts the memory of the earlier process back at the same addresses and goes on in it: only the inputs are new.
//! This needs the same program at the same addresses, so the program starts itself again without random addresses.
//!
//! The file has a header, the list of mappings, the runs of pages that were in memory, and their bytes. A reader checks the
//! sums of the header and of the rest, the program, the arguments, the environment and each file that the earlier run read,
//! before it changes anything. A file that fails one check is ignored, and the run writes a new one.

use std::collections::HashMap;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const MAGIC: u64 = 0x3147_4d49_4c41_5645;
const VERSION: u64 = 6;
const PAGE: usize = 4096;

/// Nothing of the evaluator is here, and what is here is in no file.
const SCRATCH: usize = 0x2000_0000_0000;
const SCRATCH_END: usize = SCRATCH + (64 << 30);
const CONTROL_AT: usize = SCRATCH;
const CONTROL_BYTES: usize = 1 << 20;
const STACK_AT: usize = SCRATCH + (1 << 20);
const STACK_BYTES: usize = 1 << 20;
const WORK_AT: usize = SCRATCH + (16 << 20);
const WORK_BYTES: usize = 1 << 30;
const IMAGE_AT: usize = SCRATCH + (4 << 30);

const PROT_NONE: i32 = 0;
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const MAP_PRIVATE: i32 = 2;
const MAP_FIXED: i32 = 0x10;
const MAP_ANONYMOUS: i32 = 0x20;
const MAP_NORESERVE: i32 = 0x4000;
const MAP_POPULATE: i32 = 0x8000;
const MADV_DONTNEED: i32 = 4;
const SYS_BRK: i64 = 12;

unsafe extern "C" {
    fn getcontext(context: *mut u8) -> i32;
    fn setcontext(context: *const u8) -> i32;
    fn mmap(at: *mut u8, bytes: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
    fn munmap(at: *mut u8, bytes: usize) -> i32;
    fn open(path: *const i8, flags: i32, ...) -> i32;
    fn close(fd: i32) -> i32;
    fn read(fd: i32, to: *mut u8, bytes: usize) -> isize;
    fn pread(fd: i32, to: *mut u8, bytes: usize, offset: i64) -> isize;
    fn write(fd: i32, from: *const u8, bytes: usize) -> isize;
    fn pwrite(fd: i32, from: *const u8, bytes: usize, offset: i64) -> isize;
    fn rename(from: *const i8, to: *const i8) -> i32;
    fn unlink(path: *const i8) -> i32;
    fn personality(persona: u64) -> i32;
    fn execv(path: *const i8, arguments: *const *const i8) -> i32;
}

#[repr(C, align(64))]
struct Context([u8; 4096]);
static mut CONTEXT: Context = Context([0; 4096]);
static mut RESUMED: u64 = 0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Header {
    magic: u64,
    version: u64,
    total: u64,
    header_sum: u64,
    body_sum: u64,
    build: u64,
    key: u64,
    fs_base: u64,
    layout: u64,
    heap_start: u64,
    heap_end: u64,
    map_count: u64,
    maps_at: u64,
    run_count: u64,
    runs_at: u64,
    strings_at: u64,
    strings_bytes: u64,
    files_at: u64,
    files_bytes: u64,
    data_at: u64,
}

const ANON: u32 = 0;
const HEAP: u32 = 1;
const STACK: u32 = 2;
/// A writable part of the program or of a library. The next process has it, too.
const DATA: u32 = 3;
/// Another file, which the next process maps again.
const FILE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Map {
    start: u64,
    end: u64,
    prot: u32,
    kind: u32,
    offset: u64,
    /// Where the path is in the strings. It ends with a zero.
    path: u64,
    has_pages: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Run {
    at: u64,
    pages: u64,
    offset: u64,
}

/// What the code on the other stack needs.
#[repr(C)]
struct Control {
    image: u64,
    image_bytes: u64,
    stack_start: u64,
    stack_end: u64,
    request_bytes: u64,
}

const REQUEST_AT: usize = CONTROL_AT + 4096;

/// CRC-32C of some bytes, after another sum.
fn sum(mut state: u64, bytes: &[u8]) -> u64 {
    use std::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};
    let mut chunks = bytes.chunks_exact(8);
    // SAFETY: the build needs x86-64-v3.
    unsafe {
        for chunk in &mut chunks {
            state = _mm_crc32_u64(state, u64::from_ne_bytes(chunk.try_into().unwrap()));
        }
        for &byte in chunks.remainder() {
            state = _mm_crc32_u8(state as u32, byte) as u64;
        }
    }
    state
}

fn fs_base() -> u64 {
    let base: u64;
    // SAFETY: the first word of the thread's block is its own address.
    unsafe { std::arch::asm!("mov {}, fs:0", out(reg) base, options(nostack, readonly)) };
    base
}

pub fn path() -> Option<String> {
    std::env::var("EXPLORE_IMAGE").ok().filter(|path| !path.is_empty())
}

fn logs() -> bool {
    std::env::var_os("EXPLORE_IMAGE_LOG").is_some()
}

pub fn log(text: &str) {
    if logs() {
        eprintln!("image: {text}");
    }
}

/// The folders whose files change between two runs. Nothing of them stays in the file's import results.
pub fn user_prefixes() -> Vec<Vec<u8>> {
    let all = std::env::var_os("EXPLORE_IMAGE_USER").unwrap_or_default();
    all.as_bytes().split(|&c| c == b':').filter(|part| !part.is_empty()).map(<[u8]>::to_vec).collect()
}

/// Starts the program again without random addresses, if it has them.
pub fn fix_layout() {
    const NO_RANDOM: u64 = 0x0040000;
    if path().is_none() {
        return;
    }
    // SAFETY: plain calls of the system.
    unsafe {
        let now = personality(0xffff_ffff);
        if now < 0 || now as u64 & NO_RANDOM != 0 {
            return;
        }
        if personality(now as u64 | NO_RANDOM) < 0 {
            return;
        }
        let arguments: Vec<CString> = std::env::args_os().map(|arg| CString::new(arg.as_bytes()).unwrap()).collect();
        let mut pointers: Vec<*const i8> = arguments.iter().map(|arg| arg.as_ptr()).collect();
        pointers.push(std::ptr::null());
        execv(c"/proc/self/exe".as_ptr(), pointers.as_ptr());
    }
}

// The files that the evaluation asked for.

#[derive(Clone, Copy, PartialEq, Eq)]
struct Seen {
    kind: u8,
    size: u64,
    time: i64,
    /// The time of the last change of the status, which a program cannot set back.
    status_time: i64,
    inode: u64,
}

static RECORDS: AtomicBool = AtomicBool::new(false);
static ACCESSED: Mutex<Option<HashMap<Vec<u8>, Seen>>> = Mutex::new(None);

/// `is_listed` says whether the names in a folder count. If not, only that it is a folder counts: its times change with each
/// file that comes or goes.
fn look(path: &[u8], is_listed: bool) -> Seen {
    match std::fs::symlink_metadata(std::ffi::OsStr::from_bytes(path)) {
        Ok(data) if data.is_dir() && !is_listed => Seen { kind: b'd', size: 0, time: 0, status_time: 0, inode: data.ino() },
        Ok(data) => Seen {
            kind: if data.is_dir() { b'l' } else { b'f' },
            size: if data.is_dir() { 0 } else { data.len() },
            time: data.mtime() * 1_000_000_000 + data.mtime_nsec(),
            status_time: data.ctime() * 1_000_000_000 + data.ctime_nsec(),
            inode: data.ino(),
        },
        Err(_) => Seen { kind: b'-', size: 0, time: 0, status_time: 0, inode: 0 },
    }
}

pub fn record_accesses() {
    ACCESSED.lock().unwrap().get_or_insert_with(HashMap::new);
    RECORDS.store(true, Ordering::Relaxed);
}

/// The evaluation looks at this path.
#[inline]
pub fn note_access(path: &[u8]) {
    if RECORDS.load(Ordering::Relaxed) {
        note_access_now(path, false);
    }
}

/// The evaluation reads the names in this folder.
#[inline]
pub fn note_listing(path: &[u8]) {
    if RECORDS.load(Ordering::Relaxed) {
        note_access_now(path, true);
    }
}

#[cold]
fn note_access_now(path: &[u8], is_listed: bool) {
    if !path.starts_with(b"/") || path.starts_with(b"/nix/store/") {
        return;
    }
    let mut accessed = ACCESSED.lock().unwrap();
    let accessed = accessed.get_or_insert_with(HashMap::new);
    match accessed.get(path) {
        Some(seen) if seen.kind != b'd' || !is_listed => {}
        _ => _ = accessed.insert(path.to_vec(), look(path, is_listed)),
    }
}

fn is_user(path: &[u8], user: &[Vec<u8>]) -> bool {
    user.iter().any(|prefix| path.starts_with(prefix))
}

/// One line for each file outside of the user's folders: kind, size, two times, inode, path.
fn files_text(user: &[Vec<u8>]) -> Vec<u8> {
    let accessed = ACCESSED.lock().unwrap();
    let mut lines: Vec<(&Vec<u8>, &Seen)> = accessed.iter().flatten().filter(|(path, _)| !is_user(path, user)).collect();
    lines.sort_by_key(|line| line.0);
    let mut text = Vec::new();
    for (path, seen) in lines {
        text.extend_from_slice(format!("{} {} {} {} {} ", seen.kind as char, seen.size, seen.time, seen.status_time, seen.inode).as_bytes());
        text.extend_from_slice(path);
        text.push(b'\n');
    }
    text
}

/// The path in a line of the text.
fn path_in(line: &[u8]) -> &[u8] {
    line.splitn(6, |&c| c == b' ').nth(5).unwrap_or(b"")
}

/// The first file that is not as the text says.
fn changed_file(text: &[u8]) -> Option<String> {
    for line in text.split(|&c| c == b'\n').filter(|line| !line.is_empty()) {
        let numbers: Vec<i64> =
            line.splitn(6, |&c| c == b' ').skip(1).take(4).filter_map(|part| std::str::from_utf8(part).ok()?.parse().ok()).collect();
        let &[size, time, status_time, inode] = &numbers[..] else { return Some("a bad line".into()) };
        let path = path_in(line);
        if look(path, line[0] == b'l') != (Seen { kind: line[0], size: size as u64, time, status_time, inode: inode as u64 }) {
            return Some(String::from_utf8_lossy(path).into_owned());
        }
    }
    None
}

// What both sides compute alike.

/// A sum of the program file.
fn build() -> u64 {
    let bytes = std::fs::read("/proc/self/exe").unwrap_or_default();
    sum(bytes.len() as u64, &bytes)
}

/// A sum of the arguments without the inputs, and of the environment.
pub fn key(arguments: &[Vec<u8>], inputs: &[Vec<u8>]) -> u64 {
    let mut state = 7;
    for argument in arguments.iter().filter(|argument| !inputs.contains(argument)) {
        state = sum(sum(state, argument), &[0]);
    }
    let mut variables: Vec<Vec<u8>> = std::env::vars_os()
        .map(|(name, value)| [name.as_bytes(), b"=", value.as_bytes()].concat())
        .filter(|variable| !variable.starts_with(b"EXPLORE_IMAGE_LOG=") && !variable.starts_with(b"EXPLORE_IMAGE_AGAIN="))
        .collect();
    variables.sort();
    for variable in variables {
        state = sum(sum(state, &variable), &[1]);
    }
    state
}

struct Line<'t> {
    start: u64,
    end: u64,
    prot: u32,
    is_shared: bool,
    offset: u64,
    path: &'t [u8],
}

fn hex(text: &[u8]) -> u64 {
    text.iter().fold(0, |n, &c| n << 4 | (c as char).to_digit(16).unwrap_or(0) as u64)
}

fn parse_line(line: &[u8]) -> Option<Line<'_>> {
    let mut parts = line.splitn(6, |&c| c == b' ');
    let range = parts.next()?;
    let dash = range.iter().position(|&c| c == b'-')?;
    let perms = parts.next()?;
    let offset = hex(parts.next()?);
    let (_device, _inode) = (parts.next()?, parts.next()?);
    let mut path = parts.next().unwrap_or(b"");
    while let Some(rest) = path.strip_prefix(b" ") {
        path = rest;
    }
    let prot = (perms[0] == b'r') as u32 | ((perms[1] == b'w') as u32) << 1 | ((perms[2] == b'x') as u32) << 2;
    Some(Line { start: hex(&range[..dash]), end: hex(&range[dash + 1..]), prot, is_shared: perms[3] == b's', offset, path })
}

fn is_library(path: &[u8], program: &[u8]) -> bool {
    path == program || path.windows(3).any(|part| part == b".so")
}

/// A sum of where the program, its libraries and the first stack are, and the range of `[heap]` and of `[stack]`.
fn layout(maps: &[u8], program: &[u8]) -> (u64, (u64, u64), (u64, u64)) {
    let (mut state, mut heap, mut stack) = (3, (0, 0), (0, 0));
    for line in maps.split(|&c| c == b'\n') {
        let Some(parsed) = parse_line(line) else { continue };
        if is_library(parsed.path, program) || parsed.path == b"[vdso]" {
            state = sum(state, line);
        } else if parsed.path == b"[heap]" {
            heap = (parsed.start, parsed.end);
        } else if parsed.path == b"[stack]" {
            stack = (parsed.start, parsed.end);
            state = sum(state, &parsed.end.to_ne_bytes());
        }
    }
    (state, heap, stack)
}

fn program_path() -> Vec<u8> {
    std::fs::read_link("/proc/self/exe").map(|path| path.as_os_str().as_bytes().to_vec()).unwrap_or_default()
}

fn thread_count() -> usize {
    std::fs::read_dir("/proc/self/task").map_or(0, Iterator::count)
}

// Writing.

struct SaveArgs {
    temp: CString,
    target: CString,
    files: Vec<u8>,
    program: Vec<u8>,
    header: Header,
}

static mut SAVE: Option<SaveArgs> = None;
static SAVED_BYTES: AtomicU64 = AtomicU64::new(0);

/// A place in the work area for `count` values. The area is new, so they are zero.
unsafe fn room<T>(next: &mut usize, count: usize) -> *mut T {
    let at = next.next_multiple_of(64);
    *next = at + count * size_of::<T>();
    assert!(*next <= WORK_AT + WORK_BYTES, "the work area is full");
    at as *mut T
}

const BUFFER: usize = 1 << 20;

struct Out {
    fd: i32,
    buffer: *mut u8,
    sum: u64,
    written: u64,
    failed: bool,
}

impl Out {
    /// The bytes go through a buffer, because the stack of this thread is a part of them and changes meanwhile.
    unsafe fn put(&mut self, mut from: *const u8, mut bytes: usize) {
        while bytes > 0 && !self.failed {
            let part = bytes.min(BUFFER);
            unsafe {
                std::ptr::copy_nonoverlapping(from, self.buffer, part);
                self.sum = sum(self.sum, std::slice::from_raw_parts(self.buffer, part));
                let mut done = 0;
                while done < part {
                    let now = write(self.fd, self.buffer.add(done), part - done);
                    if now <= 0 {
                        self.failed = true;
                        return;
                    }
                    done += now as usize;
                }
                from = from.add(part);
            }
            self.written += part as u64;
            bytes -= part;
        }
    }

    unsafe fn pad(&mut self, to: u64) {
        static ZEROS: [u8; PAGE] = [0; PAGE];
        while self.written < to {
            let bytes = ((to - self.written) as usize).min(PAGE);
            unsafe { self.put(ZEROS.as_ptr(), bytes) };
        }
    }
}

/// The sum of the first page of the file: the header with no sum in it, and zeros.
fn first_page_sum(header: &Header) -> u64 {
    let mut header = *header;
    header.header_sum = 0;
    // SAFETY: a plain struct of numbers.
    let bytes = unsafe { std::slice::from_raw_parts((&raw const header).cast::<u8>(), size_of::<Header>()) };
    sum(13, bytes)
}

/// Writes the file. From the first look at the pages to the last byte, nothing allocates or frees: a page that only comes into
/// memory in between would be missing in the file.
#[inline(never)]
unsafe fn dump() -> bool {
    unsafe {
        let args = (*(&raw const SAVE)).as_ref().expect("arguments");
        let work = mmap(WORK_AT as *mut u8, WORK_BYTES, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_FIXED | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
        if work as usize != WORK_AT {
            return false;
        }
        let mut next = WORK_AT;
        const TEXT: usize = 8 << 20;
        let text: *mut u8 = room(&mut next, TEXT);
        let fd = open(c"/proc/self/maps".as_ptr(), 0);
        let mut text_bytes = 0;
        loop {
            let got = read(fd, text.add(text_bytes), TEXT - text_bytes);
            if got <= 0 {
                break;
            }
            text_bytes += got as usize;
        }
        close(fd);
        const MOST_MAPS: usize = 1 << 16;
        let maps: *mut Map = room(&mut next, MOST_MAPS);
        const STRINGS: usize = 8 << 20;
        let strings: *mut u8 = room(&mut next, STRINGS);
        let (mut map_count, mut strings_bytes) = (0, 1);
        let mut is_bad = false;
        for line in std::slice::from_raw_parts(text, text_bytes).split(|&c| c == b'\n') {
            let Some(line) = parse_line(line) else { continue };
            let in_scratch = (SCRATCH as u64..SCRATCH_END as u64).contains(&line.start);
            if in_scratch || matches!(line.path, b"[vvar]" | b"[vdso]" | b"[vsyscall]" | b"[vvar_vclock]") {
                continue;
            }
            let is_named = line.path.starts_with(b"/");
            let is_data = is_named && is_library(line.path, &args.program);
            if is_data && line.prot & 2 == 0 {
                continue;
            }
            is_bad |= line.is_shared || line.path.ends_with(b" (deleted)") || map_count == MOST_MAPS;
            let kind = match line.path {
                b"[heap]" => HEAP,
                b"[stack]" => STACK,
                _ if is_data => DATA,
                _ if is_named => FILE,
                _ => ANON,
            };
            let mut path = 0;
            if kind == FILE {
                path = strings_bytes as u64;
                std::ptr::copy_nonoverlapping(line.path.as_ptr(), strings.add(strings_bytes), line.path.len());
                strings_bytes += line.path.len() + 1;
            }
            *maps.add(map_count) =
                Map { start: line.start, end: line.end, prot: line.prot, kind, offset: line.offset, path, has_pages: 0 };
            map_count += 1;
        }
        if is_bad {
            munmap(work, WORK_BYTES);
            return false;
        }
        // The pages in memory that are not zero.
        const CHUNK: usize = 1 << 16;
        let entries: *mut u64 = room(&mut next, CHUNK);
        let buffer: *mut u8 = room(&mut next, BUFFER);
        let runs: *mut Run = next.next_multiple_of(64) as *mut Run;
        let most_runs = (WORK_AT + WORK_BYTES - runs as usize) / size_of::<Run>();
        let mut run_count = 0;
        let mut pages = 0u64;
        let pagemap = open(c"/proc/self/pagemap".as_ptr(), 0);
        for i in 0..map_count {
            let map = &mut *maps.add(i);
            if map.kind == FILE || map.prot & 1 == 0 {
                continue;
            }
            let mut page = map.start / PAGE as u64;
            let end = map.end / PAGE as u64;
            while page < end {
                let count = ((end - page) as usize).min(CHUNK);
                let got = pread(pagemap, entries.cast(), count * 8, page as i64 * 8);
                if got != count as isize * 8 {
                    is_bad = true;
                    break;
                }
                for j in 0..count {
                    let at = (page + j as u64) * PAGE as u64;
                    if *entries.add(j) >> 62 == 0 || matches!(map.kind, ANON | HEAP) && is_zero(at as *const u64) {
                        continue;
                    }
                    let last = runs.add(run_count.max(1) - 1);
                    if run_count > 0 && (*last).at + (*last).pages * PAGE as u64 == at {
                        (*last).pages += 1;
                    } else if run_count == most_runs {
                        is_bad = true;
                    } else {
                        *runs.add(run_count) = Run { at, pages: 1, offset: 0 };
                        run_count += 1;
                    }
                    map.has_pages = 1;
                    pages += 1;
                }
                page += count as u64;
            }
        }
        close(pagemap);
        if is_bad {
            munmap(work, WORK_BYTES);
            return false;
        }
        let mut header = args.header;
        let after = |at: u64, bytes: usize| at + bytes as u64;
        header.map_count = map_count as u64;
        header.maps_at = PAGE as u64;
        header.run_count = run_count as u64;
        header.runs_at = after(header.maps_at, map_count * size_of::<Map>());
        header.strings_at = after(header.runs_at, run_count * size_of::<Run>());
        header.strings_bytes = strings_bytes as u64;
        header.files_at = after(header.strings_at, strings_bytes);
        header.files_bytes = args.files.len() as u64;
        header.data_at = after(header.files_at, args.files.len()).next_multiple_of(PAGE as u64);
        header.total = header.data_at + pages * PAGE as u64;
        let mut offset = header.data_at;
        for i in 0..run_count {
            (*runs.add(i)).offset = offset;
            offset += (*runs.add(i)).pages * PAGE as u64;
        }
        let fd = open(args.temp.as_ptr(), 0o1101, 0o600);
        if fd < 0 {
            munmap(work, WORK_BYTES);
            return false;
        }
        let mut out = Out { fd, buffer, sum: 11, written: 0, failed: false };
        out.pad(PAGE as u64);
        out.sum = 11;
        out.put(maps.cast(), map_count * size_of::<Map>());
        out.put(runs.cast(), run_count * size_of::<Run>());
        out.put(strings, strings_bytes);
        out.put(args.files.as_ptr(), args.files.len());
        out.pad(header.data_at);
        for i in 0..run_count {
            let run = *runs.add(i);
            out.put(run.at as *const u8, run.pages as usize * PAGE);
        }
        header.body_sum = out.sum;
        header.header_sum = 0;
        header.header_sum = first_page_sum(&header);
        let is_good = !out.failed
            && out.written == header.total
            && pwrite(fd, (&raw const header).cast(), size_of::<Header>(), 0) == size_of::<Header>() as isize;
        close(fd);
        if is_good && rename(args.temp.as_ptr(), args.target.as_ptr()) == 0 {
            SAVED_BYTES.store(header.total, Ordering::Relaxed);
        } else {
            unlink(args.temp.as_ptr());
        }
        munmap(work, WORK_BYTES);
        is_good
    }
}

unsafe fn is_zero(page: *const u64) -> bool {
    (0..PAGE / 8).all(|i| unsafe { *page.add(i) } == 0)
}

/// False after the file is written, or could not be. True in a later process that goes on from the file.
#[inline(never)]
unsafe fn save_or_resume() -> bool {
    unsafe {
        getcontext((&raw mut CONTEXT).cast());
        if std::ptr::read_volatile(&raw const RESUMED) != 0 {
            return true;
        }
        dump();
        false
    }
}

/// Writes the file, as the state for all later runs with this key. True in a later process.
pub fn save(target: &str, key: u64) -> bool {
    use std::io::Write;
    let user = user_prefixes();
    let program = program_path();
    let maps = std::fs::read("/proc/self/maps").unwrap_or_default();
    let (layout, heap, _) = layout(&maps, &program);
    let threads = thread_count();
    if threads != 2 {
        log(&format!("not written: {threads} threads"));
        return false;
    }
    let header = Header {
        magic: MAGIC,
        version: VERSION,
        build: build(),
        key,
        fs_base: fs_base(),
        layout,
        heap_start: heap.0,
        heap_end: heap.1,
        ..Header::default()
    };
    let temp = CString::new(format!("{target}.tmp.{}", std::process::id())).unwrap();
    let args = SaveArgs { temp, target: CString::new(target).unwrap(), files: files_text(&user), program, header };
    let _ = std::io::stdout().flush();
    let start = std::time::Instant::now();
    // SAFETY: one thread works, and the other one waits for it.
    unsafe {
        *(&raw mut SAVE) = Some(args);
        std::ptr::write_volatile(&raw mut RESUMED, 0);
        SAVED_BYTES.store(0, Ordering::Relaxed);
        if save_or_resume() {
            return true;
        }
        *(&raw mut SAVE) = None;
    }
    match SAVED_BYTES.load(Ordering::Relaxed) {
        0 => log("not written"),
        bytes => log(&format!("written: {bytes} bytes in {:.1} ms", start.elapsed().as_secs_f64() * 1e3)),
    }
    false
}

// Reading.

/// What the new process wants from the old one: its folder, a flag, and its inputs.
pub struct Request {
    pub here: Vec<u8>,
    pub writes_again: bool,
    pub inputs: Vec<Vec<u8>>,
}

impl Request {
    fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        for part in [&self.here[..], if self.writes_again { b"1" } else { b"0" }].into_iter().chain(self.inputs.iter().map(|i| &i[..])) {
            bytes.extend_from_slice(&(part.len() as u64).to_ne_bytes());
            bytes.extend_from_slice(part);
        }
        bytes
    }
}

/// The request of the process that put this memory back.
pub fn request() -> Request {
    // SAFETY: `load` filled the area, and it is in no file.
    let bytes = unsafe {
        let control = &*(CONTROL_AT as *const Control);
        std::slice::from_raw_parts(REQUEST_AT as *const u8, control.request_bytes as usize)
    };
    let (mut parts, mut at) = (Vec::new(), 0);
    while at < bytes.len() {
        let length = u64::from_ne_bytes(bytes[at..at + 8].try_into().unwrap()) as usize;
        parts.push(bytes[at + 8..at + 8 + length].to_vec());
        at += 8 + length;
    }
    let inputs = parts.split_off(2);
    Request { here: parts[0].clone(), writes_again: parts[1] == b"1", inputs }
}

/// Goes on in the process that wrote the file, and does not come back. If the file is not good, the result says why.
pub fn load(target: &str, key: u64, request: &Request) -> String {
    use std::io::Write;
    let start = std::time::Instant::now();
    let Ok(file) = std::fs::File::open(target) else { return "no file".into() };
    let size = file.metadata().map_or(0, |data| data.len()) as usize;
    if size < 2 * PAGE {
        return "too short".into();
    }
    use std::os::fd::AsRawFd;
    // SAFETY: nothing else is at these addresses.
    let image = unsafe { mmap(IMAGE_AT as *mut u8, size, PROT_READ, MAP_PRIVATE | MAP_FIXED | MAP_POPULATE, file.as_raw_fd(), 0) };
    drop(file);
    if image as usize != IMAGE_AT {
        return "cannot map".into();
    }
    let miss = |why: String| {
        // SAFETY: the mapping of this function.
        unsafe { munmap(image, size) };
        why
    };
    // SAFETY: the mapping has `size` bytes. A file that becomes shorter now ends the process, and the next run writes a new one.
    let bytes = unsafe { std::slice::from_raw_parts(image, size) };
    let mut header: Header = unsafe { std::ptr::read_unaligned(image.cast()) };
    let header_sum = std::mem::take(&mut header.header_sum);
    if header.magic != MAGIC || header.version != VERSION {
        return miss("another format".into());
    }
    if first_page_sum(&header) != header_sum || bytes[size_of::<Header>()..PAGE].iter().any(|&byte| byte != 0) {
        return miss("damaged header".into());
    }
    if header.total != size as u64 {
        return miss("wrong length".into());
    }
    if sum(11, &bytes[PAGE..]) != header.body_sum {
        return miss("damaged".into());
    }
    if header.build != build() {
        return miss("another build".into());
    }
    if header.key != key {
        return miss("other arguments or environment".into());
    }
    if header.fs_base != fs_base() {
        return miss("another thread block".into());
    }
    let program = program_path();
    let maps_now = std::fs::read("/proc/self/maps").unwrap_or_default();
    let (layout_now, heap, stack) = layout(&maps_now, &program);
    if layout_now != header.layout || heap.0 != header.heap_start {
        return miss("another layout".into());
    }
    if thread_count() != 2 {
        return miss("other threads".into());
    }
    let section = |at: u64, length: u64| &bytes[at as usize..(at + length) as usize];
    let user = user_prefixes();
    let files = section(header.files_at, header.files_bytes);
    let files: Vec<u8> = files.split_inclusive(|&c| c == b'\n').filter(|line| !is_user(path_in(line), &user)).flatten().copied().collect();
    if let Some(path) = changed_file(&files) {
        return miss(format!("changed: {path}"));
    }
    // SAFETY: the sums were right, so the tables are those of the writer.
    let maps = unsafe { std::slice::from_raw_parts(image.add(header.maps_at as usize).cast::<Map>(), header.map_count as usize) };
    let strings = section(header.strings_at, header.strings_bytes);
    for map in maps.iter().filter(|map| map.kind == FILE) {
        let path = &strings[map.path as usize..];
        let path = &path[..path.iter().position(|&c| c == 0).unwrap_or(0)];
        if std::fs::metadata(std::ffi::OsStr::from_bytes(path)).is_err() {
            return miss(format!("gone: {}", String::from_utf8_lossy(path)));
        }
    }
    let request = request.bytes();
    log(&format!("checked in {:.1} ms, {} bytes", start.elapsed().as_secs_f64() * 1e3, size));
    let _ = std::io::stdout().flush();
    // SAFETY: from here on, this process becomes the one that wrote the file.
    unsafe {
        let flags = MAP_PRIVATE | MAP_FIXED | MAP_ANONYMOUS;
        let control = mmap(CONTROL_AT as *mut u8, CONTROL_BYTES + STACK_BYTES, PROT_READ | PROT_WRITE, flags, -1, 0);
        if control as usize != CONTROL_AT || request.len() > CONTROL_BYTES - PAGE {
            return miss("no room".into());
        }
        *(CONTROL_AT as *mut Control) = Control {
            image: IMAGE_AT as u64,
            image_bytes: size as u64,
            stack_start: stack.0,
            stack_end: stack.1,
            request_bytes: request.len() as u64,
        };
        std::ptr::copy_nonoverlapping(request.as_ptr(), REQUEST_AT as *mut u8, request.len());
        let top = STACK_AT + STACK_BYTES - 64;
        std::arch::asm!("mov rsp, {top}", "xor ebp, ebp", "call {apply}", "ud2", top = in(reg) top, apply = sym apply, options(noreturn));
    }
}

/// A call of the system without the C library, whose memory is not whole while `apply` runs.
#[inline(always)]
unsafe fn sys(number: i64, a: usize, b: usize, c: usize, d: usize, e: usize, f: usize) -> isize {
    let result: isize;
    unsafe {
        std::arch::asm!(
            "syscall",
            inlateout("rax") number as isize => result,
            in("rdi") a, in("rsi") b, in("rdx") c, in("r10") d, in("r8") e, in("r9") f,
            lateout("rcx") _, lateout("r11") _,
            options(nostack),
        );
    }
    result
}

const SYS_WRITE: i64 = 1;
const SYS_OPEN: i64 = 2;
const SYS_CLOSE: i64 = 3;
const SYS_MMAP: i64 = 9;
const SYS_MPROTECT: i64 = 10;
const SYS_MUNMAP: i64 = 11;
const SYS_MADVISE: i64 = 28;
const SYS_EXIT_GROUP: i64 = 231;

unsafe fn fail(text: &[u8]) -> ! {
    unsafe {
        sys(SYS_WRITE, 2, text.as_ptr() as usize, text.len(), 0, 0, 0);
        sys(SYS_EXIT_GROUP, 70, 0, 0, 0, 0, 0);
        std::hint::unreachable_unchecked()
    }
}

#[inline(always)]
unsafe fn copy(from: usize, to: usize, bytes: usize) {
    unsafe {
        std::arch::asm!("rep movsb", inout("rsi") from => _, inout("rdi") to => _, inout("rcx") bytes => _, options(nostack));
    }
}

#[inline(always)]
unsafe fn at<T: Copy>(table: usize, i: usize) -> T {
    unsafe { std::ptr::read_volatile((table + i * size_of::<T>()) as *const T) }
}

/// Runs on a stack of its own, and uses no memory of this process but the control area and the file. It calls nothing of the
/// C library, because the memory of that library is among what changes.
unsafe extern "C" fn apply() -> ! {
    unsafe {
        let control = &*(CONTROL_AT as *const Control);
        let image = control.image as usize;
        let header: Header = at(image, 0);
        let (maps, runs, strings) = (image + header.maps_at as usize, image + header.runs_at as usize, image + header.strings_at as usize);
        let anon = (MAP_PRIVATE | MAP_FIXED | MAP_ANONYMOUS | MAP_NORESERVE) as usize;
        for i in 0..header.map_count as usize {
            let map: Map = at(maps, i);
            let (start, bytes) = (map.start as usize, (map.end - map.start) as usize);
            match map.kind {
                ANON => {
                    let prot = if map.has_pages != 0 { PROT_READ | PROT_WRITE } else { map.prot as i32 };
                    if sys(SYS_MMAP, start, bytes, prot as usize, anon, usize::MAX, 0) as usize != start {
                        fail(b"image: cannot map an area again\n");
                    }
                }
                HEAP => {
                    if sys(SYS_BRK, map.end as usize, 0, 0, 0, 0, 0) as u64 != map.end {
                        fail(b"image: cannot set the end of the heap\n");
                    }
                    sys(SYS_MADVISE, start, bytes, MADV_DONTNEED as usize, 0, 0, 0);
                }
                STACK => {
                    let start = map.start.max(control.stack_start) as usize;
                    sys(SYS_MADVISE, start, control.stack_end as usize - start, MADV_DONTNEED as usize, 0, 0, 0);
                }
                FILE => {
                    let fd = sys(SYS_OPEN, strings + map.path as usize, 0, 0, 0, 0, 0);
                    let flags = (MAP_PRIVATE | MAP_FIXED) as usize;
                    if fd < 0 || sys(SYS_MMAP, start, bytes, map.prot as usize, flags, fd as usize, map.offset as usize) as usize != start {
                        fail(b"image: cannot map a file again\n");
                    }
                    sys(SYS_CLOSE, fd as usize, 0, 0, 0, 0, 0);
                }
                _ => {}
            }
        }
        for i in 0..header.run_count as usize {
            let run: Run = at(runs, i);
            copy(image + run.offset as usize, run.at as usize, run.pages as usize * PAGE);
        }
        for i in 0..header.map_count as usize {
            let map: Map = at(maps, i);
            if map.kind == ANON && map.has_pages != 0 && map.prot as i32 != PROT_READ | PROT_WRITE {
                sys(SYS_MPROTECT, map.start as usize, (map.end - map.start) as usize, map.prot as usize, 0, 0, 0);
            }
        }
        sys(SYS_MUNMAP, control.image as usize, control.image_bytes as usize, 0, 0, 0, 0);
        std::ptr::write_volatile(&raw mut RESUMED, 1);
        setcontext((&raw const CONTEXT).cast());
        fail(b"image: cannot go on\n")
    }
}

const _: () = assert!(PROT_NONE == 0);
