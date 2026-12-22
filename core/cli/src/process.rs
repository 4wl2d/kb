//! Bounded, shell-free subprocess adapter. No output or duration enters deterministic data
//! unless the caller explicitly chooses it. Each child owns a separate Unix process group,
//! except that [`capture_in_group`] keeps a nested child in its caller's group.
//!
//! [`capture`] is for lookups: it wants the complete output and refuses more than its
//! limits. [`record`] is for the commands of a project (`kb run`, `kb check`), whose output
//! is evidence: whatever happens to the command, what it printed so far is returned.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};

use crate::error::{ErrorCode, KbError, Result};
use crate::runlog::RunLog;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub timeout: Duration,
    pub stdout: usize,
    pub stderr: usize,
}

pub struct Captured {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

enum Event {
    Out(std::io::Result<Vec<u8>>),
    Err(std::io::Result<Vec<u8>>),
    Input(std::io::Result<()>),
}

fn stop(child: &mut Child, own_group: bool) {
    #[cfg(unix)]
    {
        // The child has not been reaped and was spawned with process_group(0), so its PID
        // cannot be reused and this negative PID names only our owned process group.
        if own_group && let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: kill receives a valid signal and a verified, owned process-group id.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = own_group;
    let _ = child.kill();
    let _ = child.wait();
}

pub fn capture(command: &mut Command, input: &[u8], limits: Limits) -> Result<Captured> {
    run(command, input, limits, true)
}

/// [`capture`] for a program started by a process that itself runs under a caller's
/// deadline, such as a code provider's native tool or Git. The child stays in the caller's
/// process group, so the caller's group kill also ends it. This deadline or a byte limit
/// (error kind `timeout`, `stdout-limit` or `stderr-limit`) kills only the child itself;
/// anything it started stays in the caller's group for the caller to end.
pub fn capture_in_group(command: &mut Command, input: &[u8], limits: Limits) -> Result<Captured> {
    run(command, input, limits, false)
}

fn run(command: &mut Command, input: &[u8], limits: Limits, own_group: bool) -> Result<Captured> {
    if limits.timeout.is_zero() || limits.stdout == 0 || limits.stderr == 0 {
        return Err(KbError::invalid_input("process limits must be positive"));
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    if own_group {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = spawn_retrying(command)?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let (tx, rx) = mpsc::channel();
    let write_tx = tx.clone();
    let input = input.to_vec();
    let writer = std::thread::spawn(move || {
        let result = stdin.write_all(&input);
        drop(stdin);
        let _ = write_tx.send(Event::Input(result));
    });
    let out_tx = tx.clone();
    let out_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(limits.stdout as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = out_tx.send(Event::Out(result));
    });
    let err_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stderr
            .take(limits.stderr as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(Event::Err(result));
    });
    let started = Instant::now();
    let mut out = None;
    let mut err = None;
    let mut input_done = false;
    let gathered = (|| -> Result<Captured> {
        while out.is_none() || err.is_none() || !input_done {
            let remaining = limits
                .timeout
                .checked_sub(started.elapsed())
                .ok_or_else(|| timeout(limits))?;
            let event = rx.recv_timeout(remaining).map_err(|_| timeout(limits))?;
            match event {
                Event::Out(result) => {
                    let bytes = result.map_err(|e| KbError::io("subprocess stdout", e))?;
                    if bytes.len() > limits.stdout {
                        return Err(KbError::invalid_input(
                            "subprocess stdout exceeds the byte limit",
                        )
                        .with_details(serde_json::json!({
                            "kind": "stdout-limit",
                            "limit_bytes": limits.stdout,
                        })));
                    }
                    out = Some(bytes);
                }
                Event::Err(result) => {
                    let bytes = result.map_err(|e| KbError::io("subprocess stderr", e))?;
                    if bytes.len() > limits.stderr {
                        return Err(KbError::invalid_input(
                            "subprocess stderr exceeds the byte limit",
                        )
                        .with_details(serde_json::json!({
                            "kind": "stderr-limit",
                            "limit_bytes": limits.stderr,
                        })));
                    }
                    err = Some(bytes);
                }
                Event::Input(result) => {
                    // A failing program may close stdin without consuming the request.
                    if let Err(e) = result
                        && e.kind() != std::io::ErrorKind::BrokenPipe
                    {
                        return Err(KbError::io("subprocess stdin", e));
                    }
                    input_done = true;
                }
            }
        }
        loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| KbError::io("subprocess wait", e))?
            {
                return Ok(Captured {
                    exit_code: status.code().unwrap_or(-1),
                    stdout: out.take().unwrap_or_default(),
                    stderr: err.take().unwrap_or_default(),
                });
            }
            let remaining = limits
                .timeout
                .checked_sub(started.elapsed())
                .ok_or_else(|| timeout(limits))?;
            // Only programs that close both output pipes before exiting reach this branch.
            std::thread::park_timeout(remaining.min(Duration::from_millis(10)));
        }
    })();
    if gathered.is_err() {
        stop(&mut child, own_group);
    }
    // Never let a nonconforming daemon that escaped its process group hold up a timeout.
    for thread in [writer, out_reader, err_reader] {
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
    gathered
}

fn timeout(limits: Limits) -> KbError {
    KbError::new(
        ErrorCode::InvalidInput,
        "subprocess exceeded its configured deadline",
    )
    .with_details(serde_json::json!({"kind":"timeout", "timeout_ms":limits.timeout.as_millis()}))
}

/// How long a command that is told to stop may take to clean up before it is killed.
#[cfg(unix)]
const GRACE: Duration = Duration::from_secs(3);
/// Longest pause between two looks at a running command, the parent and pending signals.
const POLL: Duration = Duration::from_millis(50);
/// After the command itself has ended, its output is read to the end, which is there at
/// once unless a process it left behind holds the pipes: then until nothing arrived for
/// [`QUIET`], and at most for [`DRAIN`].
const QUIET: Duration = Duration::from_millis(500);
const DRAIN: Duration = Duration::from_secs(2);

/// Limits of one [`record`] call.
#[derive(Debug, Clone, Copy)]
pub struct RecordLimits {
    pub timeout: Duration,
    /// Bytes of each stream kept in memory: the first and the last half.
    pub kept: usize,
}

/// How a recorded command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Exited(i32),
    /// Killed by this signal (Unix).
    Signaled(i32),
    /// Stopped at the deadline.
    Deadline,
    /// Stopped because kb received this signal, or `SIGHUP` because the process that
    /// started kb is gone.
    Interrupted(i32),
}

impl End {
    /// What happened, after the name of the command.
    pub fn describe(self, timeout_seconds: u64) -> String {
        match self {
            End::Exited(code) => format!("exited {code}"),
            End::Signaled(signal) => format!("was killed by signal {signal}"),
            End::Deadline => {
                format!("exceeded its deadline of {timeout_seconds} s and was stopped")
            }
            End::Interrupted(signal) => format!("was stopped by signal {signal}"),
        }
    }
}

/// What [`record`] observed. Output is never a reason to fail.
#[derive(Debug)]
pub struct Recorded {
    pub end: End,
    pub stdout: Stream,
    pub stderr: Stream,
    /// The output in arrival order.
    pub log: RunLog,
    /// A process that outlived the command still holds its output; reading stopped.
    pub held: bool,
}

/// The output of one stream: complete, or its beginning and end when it exceeded the limit.
#[derive(Debug, Default)]
pub struct Stream {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    half: usize,
    dropped: bool,
    lines: usize,
    in_line: bool,
}

impl Stream {
    pub fn new(kept: usize) -> Stream {
        Stream {
            half: (kept / 2).max(1),
            ..Stream::default()
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        for byte in bytes {
            if *byte == b'\n' {
                self.in_line = false;
            } else if !self.in_line && !byte.is_ascii_whitespace() {
                self.in_line = true;
                self.lines += 1;
            }
        }
        let (first, rest) = bytes.split_at(bytes.len().min(self.half - self.head.len()));
        self.head.extend_from_slice(first);
        self.tail.extend(rest);
        if self.tail.len() > self.half {
            self.tail.drain(..self.tail.len() - self.half);
            self.dropped = true;
        }
    }

    /// Lines that are not blank, those that were not kept included.
    pub fn lines(&self) -> usize {
        self.lines
    }

    /// Whether all of the output was kept.
    pub fn is_whole(&self) -> bool {
        !self.dropped
    }

    /// The output: all of it, or its beginning and its end when a part was not kept.
    pub fn kept(&self) -> (Vec<u8>, Option<Vec<u8>>) {
        let tail = self.tail.iter().copied();
        if self.dropped {
            (self.head.clone(), Some(tail.collect()))
        } else {
            (self.head.iter().copied().chain(tail).collect(), None)
        }
    }
}

struct Recording {
    streams: [Stream; 2],
    /// `None` once the recording is over; a reader that is still blocked then stops.
    log: Option<RunLog>,
    open: usize,
    bytes: u64,
}

fn lock(recording: &Mutex<Recording>) -> MutexGuard<'_, Recording> {
    recording
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Run a command of the project and keep its evidence: the output of both streams within
/// `limits`, all of it in `log`, and how the command ended. Unlike [`capture`], output never
/// ends the command, the call waits for the command rather than for the end of its pipes,
/// and a deadline returns what was printed until then.
///
/// The command owns its process group, so on Unix kb passes `SIGTERM`, `SIGINT` and
/// `SIGHUP` on to it, and ends it when the process that started kb disappears (a harness
/// may kill the shell above kb, which no signal reports; see [`remember_caller`]). Under
/// `nohup`, which ignores `SIGHUP`, or as a background job (`&`) of a script, for which
/// shells ignore `SIGINT`, the command outlives that process.
pub fn record(command: &mut Command, limits: RecordLimits, log: RunLog) -> Result<Recorded> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let interrupts = interrupts::Watch::start();
    if let Some(signal) = interrupts.signal().or_else(|| interrupts.orphaned()) {
        // Nobody waits for the command any more: it does not start.
        return Ok(Recorded {
            end: End::Interrupted(signal),
            stdout: Stream::default(),
            stderr: Stream::default(),
            log,
            held: false,
        });
    }
    let mut child = spawn_retrying(command)?;
    let started = Instant::now();
    let recording = Arc::new(Mutex::new(Recording {
        streams: [Stream::new(limits.kept), Stream::new(limits.kept)],
        log: Some(log),
        open: 2,
        bytes: 0,
    }));
    // `wake` stays alive here, so that waiting on `closed` pauses after both pipes closed.
    let (wake, closed) = mpsc::channel();
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    read_stream(0, stdout, &recording, wake.clone());
    read_stream(1, stderr, &recording, wake.clone());

    let mut pause = Duration::from_millis(1);
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => break ended(status),
            Ok(None) => {}
            Err(e) => {
                stop(&mut child, true);
                return Err(KbError::io("subprocess wait", e));
            }
        }
        if let Some(signal) = interrupts.signal().or_else(|| interrupts.orphaned()) {
            end_group(&mut child, signal, &recording, &interrupts);
            break End::Interrupted(signal);
        }
        let Some(left) = limits.timeout.checked_sub(started.elapsed()) else {
            break end_group(&mut child, interrupts::TERMINATE, &recording, &interrupts)
                .map_or(End::Deadline, End::Interrupted);
        };
        pause = match closed.recv_timeout(pause.min(left)) {
            // A command that closed its output is about to exit.
            Ok(()) => Duration::from_millis(1),
            Err(_) => (pause * 2).min(POLL),
        };
    };
    let held = !drain(&recording, &closed);
    let mut recording = lock(&recording);
    let mut log = recording.log.take().expect("taken once");
    log.finish();
    let [stdout, stderr] = std::mem::take(&mut recording.streams);
    Ok(Recorded {
        // A signal that arrived while the command was ending is kb's own to honor.
        end: interrupts.signal().map_or(end, End::Interrupted),
        stdout,
        stderr,
        log,
        held,
    })
}

/// Remember the process that started kb. Called first thing, so that [`record`] also
/// notices a caller that disappeared while kb was still preparing the command.
pub fn remember_caller() {
    interrupts::caller();
}

/// Whether a process with this id exists.
pub fn is_running(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only asks whether the process exists; ids below 1 name groups.
        let found = |pid| unsafe { libc::kill(pid, 0) } == 0;
        // The process of another user exists as well.
        let foreign = || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        i32::try_from(pid).is_ok_and(|pid| pid > 0 && (found(pid) || foreign()))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        // SAFETY: a null handle reports failure; any other one is ours to close.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            !process.is_null() && {
                CloseHandle(process);
                true
            }
        }
    }
}

fn read_stream(
    index: usize,
    mut pipe: impl Read + Send + 'static,
    recording: &Arc<Mutex<Recording>>,
    wake: mpsc::Sender<()>,
) {
    let recording = Arc::clone(recording);
    // Not joined: a process that outlived the command may hold the pipe open.
    std::thread::spawn(move || {
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = match pipe.read(&mut buffer) {
                Ok(read) => read,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => 0,
            };
            let mut guard = lock(&recording);
            let recording = &mut *guard;
            let Some(log) = recording.log.as_mut().filter(|_| read > 0) else {
                recording.open -= 1;
                break;
            };
            log.write(index, &buffer[..read]);
            recording.streams[index].push(&buffer[..read]);
            recording.bytes += read as u64;
        }
        let _ = wake.send(());
    });
}

/// Read what is left in the pipes of a command that has ended. False when some process
/// still holds them.
fn drain(recording: &Mutex<Recording>, closed: &mpsc::Receiver<()>) -> bool {
    let started = Instant::now();
    let mut last = (started, 0);
    loop {
        let (open, bytes) = {
            let recording = lock(recording);
            (recording.open, recording.bytes)
        };
        if open == 0 {
            return true;
        }
        if bytes != last.1 {
            last = (Instant::now(), bytes);
        }
        if last.0.elapsed() >= QUIET || started.elapsed() >= DRAIN {
            return false;
        }
        let _ = closed.recv_timeout(Duration::from_millis(10));
    }
}

fn ended(status: ExitStatus) -> End {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return End::Signaled(signal);
        }
    }
    End::Exited(status.code().unwrap_or(-1))
}

/// Tell the command's process group to stop, give it [`GRACE`] to clean up, then kill what
/// is left of it. A further signal to kb ends the wait at once and is returned.
#[cfg(unix)]
fn end_group(
    child: &mut Child,
    signal: i32,
    recording: &Mutex<Recording>,
    interrupts: &interrupts::Watch,
) -> Option<i32> {
    let mut further = None;
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: as in `stop`: the child is not reaped before its group was killed.
        unsafe {
            libc::kill(-pid, signal);
        }
        let started = Instant::now();
        while started.elapsed() < GRACE {
            // Whoever is left in the group normally still holds the output.
            if has_exited(pid) && lock(recording).open == 0 {
                break;
            }
            further = interrupts.signal();
            if further.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    stop(child, true);
    further
}

#[cfg(not(unix))]
fn end_group(
    child: &mut Child,
    _signal: i32,
    _recording: &Mutex<Recording>,
    _interrupts: &interrupts::Watch,
) -> Option<i32> {
    stop(child, true);
    None
}

/// Whether the child `pid` has ended, without reaping it: its PID stays reserved.
#[cfg(unix)]
fn has_exited(pid: i32) -> bool {
    // SAFETY: a zeroed siginfo_t is valid, waitid fills it for our own child, and si_pid is
    // the field it sets (0 while the child runs).
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        libc::waitid(libc::P_PID, pid as libc::id_t, &raw mut info, options) != 0
            || info.si_pid() != 0
    }
}

/// Requests to stop that reach kb while a recorded command runs.
#[cfg(unix)]
mod interrupts {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicI32, Ordering};

    pub const TERMINATE: i32 = libc::SIGTERM;

    static PENDING: AtomicI32 = AtomicI32::new(0);

    /// Async-signal-safe: one atomic store.
    extern "C" fn note(signal: libc::c_int) {
        PENDING.store(signal, Ordering::SeqCst);
    }

    /// The process that started kb, as of the first call.
    pub fn caller() -> libc::pid_t {
        static CALLER: OnceLock<libc::pid_t> = OnceLock::new();
        *CALLER.get_or_init(parent)
    }

    fn parent() -> libc::pid_t {
        // SAFETY: getppid has no preconditions.
        unsafe { libc::getppid() }
    }

    /// Handlers for the time of one command; the previous ones return when it is dropped.
    pub struct Watch {
        previous: Vec<(libc::c_int, libc::sigaction)>,
        /// Set when the command must not outlive this process.
        caller: Option<libc::pid_t>,
    }

    impl Watch {
        pub fn start() -> Watch {
            let mut previous = Vec::new();
            let mut detached = false;
            for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                // SAFETY: zeroed sigaction structs are valid, and `note` has the signature
                // of a handler and only stores an atomic.
                unsafe {
                    let mut old: libc::sigaction = std::mem::zeroed();
                    libc::sigaction(signal, std::ptr::null(), &raw mut old);
                    // Ignored for kb, by nohup or a background shell: ignored for the command.
                    if old.sa_sigaction == libc::SIG_IGN {
                        detached |= signal != libc::SIGTERM;
                        continue;
                    }
                    let mut new: libc::sigaction = std::mem::zeroed();
                    new.sa_sigaction = note as extern "C" fn(libc::c_int) as usize;
                    new.sa_flags = libc::SA_RESTART;
                    libc::sigemptyset(&raw mut new.sa_mask);
                    if libc::sigaction(signal, &raw const new, std::ptr::null_mut()) == 0 {
                        previous.push((signal, old));
                    }
                }
            }
            let caller = (!detached).then(caller);
            Watch { previous, caller }
        }

        /// A signal that arrived since the last call.
        pub fn signal(&self) -> Option<i32> {
            Some(PENDING.swap(0, Ordering::SeqCst)).filter(|signal| *signal != 0)
        }

        /// `SIGHUP` once the process that started kb is gone.
        pub fn orphaned(&self) -> Option<i32> {
            self.caller
                .is_some_and(|caller| caller != parent())
                .then_some(libc::SIGHUP)
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            for (signal, old) in &self.previous {
                // SAFETY: restores the action `start` read for this signal.
                unsafe {
                    libc::sigaction(*signal, old, std::ptr::null_mut());
                }
            }
            // Arrived too late for the command: it is for kb itself.
            if let Some(signal) = self.signal() {
                // SAFETY: raise has no preconditions.
                unsafe {
                    libc::raise(signal);
                }
            }
        }
    }
}

/// Windows: a console event reaches the command itself, which shares kb's console.
#[cfg(not(unix))]
mod interrupts {
    pub const TERMINATE: i32 = 15;

    pub fn caller() {}

    pub struct Watch;

    impl Watch {
        pub fn start() -> Watch {
            Watch
        }

        pub fn signal(&self) -> Option<i32> {
            None
        }

        pub fn orphaned(&self) -> Option<i32> {
            None
        }
    }
}

/// Start `command`, retrying briefly while the executable is busy (`ETXTBSY`): on Linux a
/// program just written, or being replaced by a build, stays busy while any process that
/// forked with its write descriptor open has not yet executed. That window is short; other
/// spawn errors are returned at once.
pub fn spawn_retrying(command: &mut Command) -> Result<Child> {
    let mut attempt = 0u32;
    loop {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 50 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(KbError::io("cannot start subprocess", e)),
        }
    }
}
