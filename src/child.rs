use std::collections::HashSet;
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, ErrorKind, PipeReader, PipeWriter, Read, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group, setsid};
use serde::Serialize;
use serde::de::DeserializeOwned;
use signal_hook::consts::{SIGHUP, SIGINT, SIGKILL, SIGTERM};
use signal_hook::iterator::Signals;

use crate::directories::temporary_among;
use crate::errors::{Error, Result};
use crate::leftovers;
use crate::text::{from_json, pattern};

pub struct Output {
    /// None when a signal ended it.
    pub status: Option<i32>,
    pub output: String,
    pub timed_out: bool,
}

/// Variables that a command gets besides those of this process.
pub type Env = [(String, String)];

/// pnpm installs before it runs a script when it finds node_modules changed, as it is in the copy.
const NO_INSTALL: [(&str, &str); 2] = [("npm_config_verify_deps_before_run", "false"), ("pnpm_config_verify_deps_before_run", "false")];

/// Held while a process starts: on macOS, one that starts meanwhile would get the open ends of its pipes too.
static STARTING: Mutex<()> = Mutex::new(());

pub fn spawn(command: &mut Command) -> io::Result<Child> {
    let _held = STARTING.lock().unwrap();
    command.spawn()
}

#[derive(Default)]
struct State {
    /// The process groups that run.
    groups: Mutex<HashSet<u32>>,
    /// The first signal that told this process to stop, or 0.
    signal: AtomicI32,
}

impl State {
    fn check(&self) -> Result<()> {
        match self.signal.load(Ordering::SeqCst) {
            0 => Ok(()),
            signal => Err(Error::Interrupted(signal)),
        }
    }

    fn add(&self, group: u32) {
        self.groups.lock().unwrap().insert(group);
        // The signal can have come before the group was there to pass it on to.
        if let Err(Error::Interrupted(signal)) = self.check() {
            kill(group, signal);
        }
    }
}

/// Runs commands, and stops the running ones when this process is told to stop.
pub struct Runner(Arc<State>);

impl Runner {
    pub fn new() -> Result<Self> {
        let state = Arc::new(State::default());
        let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
        let own = Arc::clone(&state);
        thread::spawn(move || {
            for signal in &mut signals {
                let is_first = own.signal.compare_exchange(0, signal, Ordering::SeqCst, Ordering::SeqCst).is_ok();
                for group in own.groups.lock().unwrap().iter() {
                    kill(*group, if is_first { signal } else { SIGKILL });
                }
            }
        });
        Ok(Self(state))
    }

    /// An error once this process was told to stop.
    pub fn check(&self) -> Result<()> {
        self.0.check()
    }

    /// The result, unless this process was told to stop, since that can be why something failed.
    pub fn unless_stopped<T>(&self, result: Result<T>) -> Result<T> {
        result.or_else(|error| self.check().and(Err(error)))
    }

    /// Start a program that stays, to exchange messages with, one JSON value a line, over its file 3.
    pub fn start(&self, program: &OsStr, args: &[String], cwd: &Path, env: &Env) -> Result<Started> {
        self.0.check()?;
        let mut command = grouped(program, args, cwd, env);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let (child, own) = {
            let _held = STARTING.lock().unwrap();
            let (own, theirs) = UnixStream::pair()?;
            // SAFETY: `dup2` is safe to call between `fork` and `exec`, and file 3 is not closed here.
            unsafe {
                command.pre_exec(move || {
                    let mut third = ManuallyDrop::new(OwnedFd::from_raw_fd(3));
                    if theirs.as_raw_fd() == 3 {
                        return Ok(rustix::io::fcntl_setfd(theirs.as_fd(), rustix::io::FdFlags::empty())?);
                    }
                    Ok(rustix::io::dup2(theirs.as_fd(), &mut third)?)
                });
            }
            let child = command.spawn().map_err(|error| not_run(program, &error))?;
            // It holds the other end of the messages.
            drop(command);
            (child, own)
        };
        Started::new(child, own, Arc::clone(&self.0))
    }

    pub fn run(&self, program: &OsStr, args: &[String], cwd: &Path, env: &Env, limits: Limits) -> Result<Output> {
        self.0.check()?;
        let mut command = grouped(program, args, cwd, env);
        let (mut child, reader, (stopped, stop)) = {
            let _held = STARTING.lock().unwrap();
            let ((reader, writer), stopping) = (io::pipe()?, io::pipe()?);
            command.stdin(Stdio::null()).stdout(writer.try_clone()?).stderr(writer);
            (command.spawn().map_err(|error| not_run(program, &error))?, reader, stopping)
        };
        // It holds the end of the pipe that is written to.
        drop(command);
        let group = child.id();
        self.0.add(group);
        let (sender, ended) = channel();
        thread::spawn(move || {
            let status = child.wait();
            // What it leaves running can keep its output open.
            kill(group, SIGKILL);
            let _ = sender.send(status);
        });
        let (sender, written) = channel();
        thread::spawn(move || sender.send(read_until(reader, &stopped)));
        let status = receive(&ended, group, limits);
        let timed_out = matches!(status, Err(RecvTimeoutError::Timeout));
        let status = status.or_else(|_| {
            kill(group, SIGKILL);
            ended.recv().map_err(|_| Error::exit("lost a process"))
        })?;
        self.0.groups.lock().unwrap().remove(&group);
        let output = self.rest(&written, stop, env);
        self.0.check()?;
        Ok(Output { status: status?.code(), output: String::from_utf8_lossy(&output).into_owned(), timed_out })
    }

    /// What a command that has ended wrote. A process that it left running in a session of its own can
    /// keep the output open for good: that one is ended where `env` tells how to find it, and the output
    /// is not waited for when it is still open after that.
    fn rest(&self, written: &Receiver<Vec<u8>>, stop: PipeWriter, env: &Env) -> Vec<u8> {
        let without_those_left = |_| {
            let temporary = temporary_among(env).ok_or(RecvTimeoutError::Timeout)?;
            let running = self.0.groups.lock().unwrap().clone();
            leftovers::end_others_with(temporary, &running);
            written.recv_timeout(REST)
        };
        let all = written.recv_timeout(REST).or_else(without_those_left);
        let so_far = |_| {
            drop(stop);
            written.recv()
        };
        all.or_else(so_far).unwrap_or_default()
    }
}

/// How long to wait for the rest of what a command wrote, once it has ended.
const REST: Duration = Duration::from_millis(250);

/// What comes out of a pipe until no process has its other end open, or until that of `stop` is closed.
fn read_until(mut pipe: PipeReader, stop: &PipeReader) -> Vec<u8> {
    let (mut output, mut chunk) = (Vec::new(), [0; 1 << 16]);
    loop {
        let mut ready = [PollFd::new(&pipe, PollFlags::IN), PollFd::new(stop, PollFlags::IN)];
        match poll(&mut ready, None) {
            Err(Errno::INTR) => continue,
            Err(_) => return output,
            Ok(_) => {}
        }
        let [has_more, is_over] = ready.map(|one| !one.revents().is_empty());
        if has_more {
            match pipe.read(&mut chunk) {
                Ok(0) => return output,
                Ok(count) => output.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return output,
            }
        }
        if is_over {
            return output;
        }
    }
}

fn not_run(program: &OsStr, error: &io::Error) -> Error {
    Error::exit(format!("could not run {}: {error}", program.to_string_lossy()))
}

/// A command that gets a session, and with it a process group, of its own.
fn grouped(program: &OsStr, args: &[String], cwd: &Path, env: &Env) -> Command {
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd).envs(NO_INSTALL).envs(env.iter().map(|(name, value)| (name, value))).env("PWD", cwd);
    // SAFETY: `setsid` is safe to call between `fork` and `exec`.
    unsafe {
        command.pre_exec(|| {
            setsid()?;
            Ok(())
        });
    }
    command
}

/// How long an answer or a command may take, and how long all processes of the program may compute for it.
#[derive(Clone, Copy, Default)]
pub struct Limits<'a> {
    pub time: Option<Duration>,
    pub cpu: Option<Duration>,
    /// What tells how long they may compute once that is known, after the program started.
    pub later: Option<&'a OnceLock<Duration>>,
}

/// How often to look at how long a program that does not answer has computed.
const LOOK: Duration = Duration::from_millis(500);

pattern! {
    COMPUTED = r"(?m)^\s*(\d+)\s+(?:(\d+)-)?([\d:.]+)\s*$";
}

/// How long the processes of a group have computed, or None when ps does not tell.
fn computed(group: u32) -> Option<Duration> {
    let mut command = Command::new("ps");
    command.args(["-A", "-o", "pgid=,time="]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let output = spawn(&mut command).ok()?.wait_with_output().ok()?;
    let output = String::from_utf8_lossy(&output.stdout);
    let seconds: Vec<f64> = COMPUTED
        .captures_iter(&output)
        .filter(|found| found[1].parse() == Ok(group))
        .map(|found| {
            let days: f64 = found.get(2).map_or(0.0, |days| days.as_str().parse().unwrap_or(0.0));
            days * 86_400.0 + found[3].split(':').fold(0.0, |sum, part| sum * 60.0 + part.parse().unwrap_or(0.0))
        })
        .collect();
    (!seconds.is_empty()).then(|| Duration::from_secs_f64(seconds.iter().sum()))
}

/// What a program of the group sends, or `Timeout` once it is over the limits.
fn receive<T>(events: &Receiver<T>, group: u32, limits: Limits) -> std::result::Result<T, RecvTimeoutError> {
    let started = Instant::now();
    let mut before = None;
    loop {
        let left = limits.time.map(|time| time.saturating_sub(started.elapsed()));
        let wait = match (left, limits.cpu.is_some() || limits.later.is_some()) {
            (Some(left), true) => Some(left.min(LOOK)),
            (left, false) => left,
            (None, true) => Some(LOOK),
        };
        let event = match wait {
            Some(wait) => events.recv_timeout(wait),
            None => events.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        if !matches!(event, Err(RecvTimeoutError::Timeout)) {
            return event;
        }
        let is_late = limits.time.is_some_and(|time| started.elapsed() >= time);
        let is_far_over = |cpu: Duration| {
            let now = computed(group);
            before = before.or(now);
            now.zip(before).is_some_and(|(now, before)| now.saturating_sub(before) > cpu)
        };
        if is_late || limits.cpu.or_else(|| limits.later?.get().copied()).is_some_and(is_far_over) {
            return event;
        }
    }
}

enum Event {
    Reply(String),
    Ended,
}

/// What a program that stays says, or what happens instead.
#[derive(Debug, PartialEq)]
pub enum Answer<T> {
    Reply(T),
    /// There was no answer within the limits, which ended the program.
    Timeout,
    Ended,
}

/// A program that stays, and answers one message at a time.
pub struct Started {
    group: u32,
    state: Arc<State>,
    writer: Mutex<UnixStream>,
    events: Mutex<Receiver<Event>>,
    ended: Arc<(Mutex<bool>, Condvar)>,
}

impl Started {
    fn new(mut child: Child, own: UnixStream, state: Arc<State>) -> Result<Self> {
        let group = child.id();
        state.add(group);
        let (sender, events) = channel();
        let ended = Arc::new((Mutex::new(false), Condvar::new()));
        let reader = BufReader::new(own.try_clone()?);
        let replies = Sender::clone(&sender);
        thread::spawn(move || {
            for line in reader.lines().map_while(io::Result::ok) {
                let _ = replies.send(Event::Reply(line));
            }
        });
        let (tells, groups) = (Arc::clone(&ended), Arc::clone(&state));
        thread::spawn(move || {
            let _ = child.wait();
            kill(group, SIGKILL);
            groups.groups.lock().unwrap().remove(&group);
            *tells.0.lock().unwrap() = true;
            tells.1.notify_all();
            let _ = sender.send(Event::Ended);
        });
        Ok(Self { group, state, writer: Mutex::new(own), events: Mutex::new(events), ended })
    }

    /// The answer, or what happens instead. It ends the program when there is no answer within the limits.
    pub fn ask<T: DeserializeOwned>(&self, message: &impl Serialize, limits: Limits) -> Result<Answer<T>> {
        self.state.check()?;
        let answer = self.exchange(message, limits);
        self.state.check()?;
        answer
    }

    fn exchange<T: DeserializeOwned>(&self, message: &impl Serialize, limits: Limits) -> Result<Answer<T>> {
        let events = self.events.lock().unwrap();
        if *self.ended.0.lock().unwrap() {
            return Ok(Answer::Ended);
        }
        self.send(message);
        match receive(&events, self.group, limits) {
            Ok(Event::Reply(line)) => {
                from_json(line.as_bytes()).map(Answer::Reply).map_err(|error| Error::exit(format!("a wrong answer: {error}")))
            }
            Ok(Event::Ended) | Err(RecvTimeoutError::Disconnected) => Ok(Answer::Ended),
            Err(RecvTimeoutError::Timeout) => {
                self.stop();
                Ok(Answer::Timeout)
            }
        }
    }

    /// Say something that it does not answer. What it does then comes before the next answer.
    pub fn send(&self, message: &impl Serialize) {
        let mut line = serde_json::to_string(message).expect("a message is JSON");
        line.push('\n');
        let _ = self.writer.lock().unwrap().write_all(line.as_bytes());
    }

    pub fn stop(&self) {
        kill(self.group, SIGKILL);
        let _ended = self.ended.1.wait_while(self.ended.0.lock().unwrap(), |ended| !*ended).unwrap();
    }

    /// Have it end itself after a last message, also when this process is told to stop.
    pub fn end(&self, message: &impl Serialize, time: Duration) {
        self.send(message);
        let ended = self.ended.0.lock().unwrap();
        let (ended, _) = self.ended.1.wait_timeout_while(ended, time, |ended| !*ended).unwrap();
        if !*ended {
            drop(ended);
            self.stop();
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        if !*self.ended.0.lock().unwrap() {
            kill(self.group, SIGKILL);
        }
    }
}

/// Signals a command and what it started, which share a process group. One that has ended is no failure.
fn kill(group: u32, signal: i32) {
    if let (Some(group), Some(signal)) = (i32::try_from(group).ok().and_then(Pid::from_raw), Signal::from_named_raw(signal)) {
        let _ = kill_process_group(group, signal);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rustix::process::{kill_process, test_kill_process};
    use serde_json::{Value, json};

    use super::*;
    use crate::paths::{node, text};

    fn start(runner: &Runner, dir: &Path, body: &str, env: &Env) -> Started {
        let program = format!(
            "import net from 'node:net';\nconst channel = new net.Socket({{ fd: 3, readable: true, writable: true }});\n\
             channel.on('data', (data) => {{ const message = JSON.parse(data); const send = (reply) => channel.write(JSON.stringify(reply) + '\\n'); {body} }});\n"
        );
        fs::write(dir.join("a.mjs"), program).unwrap();
        runner.start(node().unwrap().as_os_str(), &["a.mjs".into()], dir, env).unwrap()
    }

    fn ask(body: &str, time: u64, cpu: u64) -> (Answer<Value>, Duration) {
        let dir = tempfile::tempdir().unwrap();
        let started = start(&Runner::new().unwrap(), dir.path(), body, &[]);
        let since = Instant::now();
        let limits = Limits { time: Some(Duration::from_millis(time)), cpu: Some(Duration::from_millis(cpu)), ..Limits::default() };
        let answer = started.ask(&json!({ "a": 1 }), limits).unwrap();
        let took = since.elapsed();
        started.stop();
        (answer, took)
    }

    #[test]
    fn a_program_that_stays_answers() {
        assert_eq!(ask("send({ b: message.a });", 60_000, 60_000).0, Answer::Reply(json!({ "b": 1 })));
    }

    #[test]
    fn ends_when_it_computes_for_longer_than_it_may_before_the_time_is_over() {
        let (answer, took) = ask("while (true) {}", 50_000, 300);
        assert_eq!(answer, Answer::Timeout);
        assert!(took < Duration::from_secs(40));
    }

    #[test]
    fn counts_what_the_processes_it_starts_compute() {
        let (_, took) = ask("process.getBuiltinModule('child_process').spawn(process.execPath, ['-e', 'while (true) {}']);", 50_000, 300);
        assert!(took < Duration::from_secs(40));
    }

    #[test]
    fn may_wait_for_as_long_as_the_time_allows() {
        let (answer, took) = ask("setTimeout(() => {}, 60_000);", 4000, 300);
        assert_eq!(answer, Answer::Timeout);
        assert!(took > Duration::from_millis(3900));
    }

    #[test]
    fn says_so_when_the_program_ends() {
        assert_eq!(ask("process.exit();", 60_000, 60_000).0, Answer::Ended);
    }

    #[test]
    fn stops_a_command_that_runs_for_too_long_and_what_it_started() {
        let args = ["-c", "echo started; sleep 30 & sleep 30"].map(str::to_owned);
        let limits = Limits { time: Some(Duration::from_millis(500)), cpu: None, ..Limits::default() };
        let run = Runner::new().unwrap().run(OsStr::new("sh"), &args, Path::new("/"), &[], limits).unwrap();
        assert_eq!((run.status, run.output.as_str(), run.timed_out), (None, "started\n", true));
    }

    #[test]
    fn stops_a_command_that_computes_for_too_long_and_not_one_that_waits() {
        let run = |script: &str| {
            let limits = Limits { time: None, cpu: Some(Duration::from_millis(300)), ..Limits::default() };
            Runner::new().unwrap().run(OsStr::new("sh"), &["-c".into(), script.into()], Path::new("/"), &[], limits).unwrap()
        };
        assert!(run("while :; do :; done").timed_out);
        assert_eq!((run("sleep 2").status, run("sleep 2").timed_out), (Some(0), false));
    }

    /// Run a command that leaves a process running in a session of its own, with its output open, and
    /// prints the number of that process. Returns that, and how long the command took.
    fn leave(runner: &Runner, env: &Env) -> (Pid, Duration) {
        let script = "const left = require('node:child_process').spawn(process.execPath, ['-e', 'setTimeout(() => {}, 20_000)'], \
                      { detached: true, stdio: 'inherit' });\nconsole.log(left.pid);\nleft.unref();";
        let since = Instant::now();
        let run = runner.run(node().unwrap().as_os_str(), &["-e".into(), script.into()], Path::new("/"), env, Limits::default()).unwrap();
        (Pid::from_raw(run.output.trim().parse().unwrap()).unwrap(), since.elapsed())
    }

    fn temporary(dir: &Path) -> [(String, String); 1] {
        [("TMPDIR".to_owned(), text(dir))]
    }

    #[test]
    fn does_not_wait_for_what_a_command_left_running_with_its_output_open() {
        let (left, took) = leave(&Runner::new().unwrap(), &[]);
        let still_runs = test_kill_process(left).is_ok();
        let _ = kill_process(left, Signal::KILL);
        assert!(still_runs && took < Duration::from_secs(10), "{still_runs} {took:?}");
    }

    #[test]
    fn ends_what_a_command_left_running_with_the_directory_for_temporary_files_it_got() {
        let dir = tempfile::tempdir().unwrap();
        let (left, took) = leave(&Runner::new().unwrap(), &temporary(dir.path()));
        let is_gone = (0..100).any(|_| {
            thread::sleep(Duration::from_millis(50));
            test_kill_process(left).is_err()
        });
        let _ = kill_process(left, Signal::KILL);
        assert!(is_gone && took < Duration::from_secs(10), "{is_gone} {took:?}");
    }

    #[test]
    fn leaves_a_program_that_stays_with_the_same_directory_for_temporary_files_running() {
        let dir = tempfile::tempdir().unwrap();
        let runner = Runner::new().unwrap();
        let started = start(&runner, dir.path(), "send({ b: message.a });", &temporary(dir.path()));
        let limits = Limits { time: Some(Duration::from_secs(60)), cpu: None, ..Limits::default() };
        let ask = || started.ask::<Value>(&json!({ "a": 1 }), limits).unwrap();
        assert_eq!(ask(), Answer::Reply(json!({ "b": 1 })));
        let (left, _) = leave(&runner, &temporary(dir.path()));
        let _ = kill_process(left, Signal::KILL);
        assert_eq!(ask(), Answer::Reply(json!({ "b": 1 })));
        started.stop();
    }
}
