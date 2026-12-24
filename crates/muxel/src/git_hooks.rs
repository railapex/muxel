//! Runs a git that has hooks, any of which can hang, and ends such a hook when somebody
//! asks for that. Git itself is never ended, as it would leave its locks behind. It sees a
//! hook that refused, takes back what it had begun, and exits with a result of its own.

use crate::i18n::{t, tf};
use crate::workflow_git::{Drain, PIPE_GRACE, POLL, drain};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// How long git may take to exit once its hook is gone, before its row says again what
/// git is doing.
pub(crate) const STOPPING: Duration = Duration::from_secs(5);

/// How long git's result is held up for what a stopped hook had started to end as well.
const LEFTOVERS: Duration = Duration::from_secs(3);

/// How often that is looked for.
const LOOK: Duration = Duration::from_millis(100);

/// Asks from the UI thread that a commit or a merge stops.
#[derive(Clone, Default)]
pub struct Stop(Arc<Asked>);

#[derive(Default)]
struct Asked {
    /// Whether a hook runs that can be ended.
    hook: AtomicBool,
    at: OnceLock<Instant>,
}

impl Stop {
    /// Whether there is something to stop.
    pub fn offered(&self) -> bool {
        self.0.hook.load(Ordering::Relaxed) && !self.asked()
    }

    /// End the hook that runs, and each one that git still starts.
    pub fn ask(&self) {
        let _ = self.0.at.set(Instant::now());
    }

    pub fn asked(&self) -> bool {
        self.0.at.get().is_some()
    }

    /// Whether git can be expected to be about to exit.
    pub fn stopping(&self) -> bool {
        self.0.at.get().is_some_and(|at| at.elapsed() < STOPPING)
    }

    /// An error once it is asked for, so that nothing else begins.
    pub fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.asked(), "{}", t("You stopped it."));
        Ok(())
    }
}

/// [`Command::output`] for `git`, a git on this machine. `stop` can end its hooks if they
/// are `watched`. What a hook leaves running isn't waited for.
pub(crate) fn output(git: &mut Command, watched: bool, stop: &Stop) -> io::Result<Output> {
    let trace = watched.then(|| Trace::of(git)).and_then(Result::ok);
    git.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    crate::workflow_git::new_session(git);
    let mut child = git.spawn()?;
    let mut hooks = trace.zip(Group::of(&child));
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);

    if let Some((trace, group)) = &mut hooks {
        let mut ended = None;
        let gone = loop {
            match exited(&mut child) {
                Ok(false) => {}
                // An error costs the Stop, never the commit: git goes on, and is waited for
                // below.
                done => break done.is_ok(),
            }
            let hook = trace.hook().filter(|hook| group.holds(hook.git));
            stop.0.hook.store(hook.is_some(), Ordering::Relaxed);
            match hook {
                Some(hook) if stop.asked() => {
                    group.end(&hook);
                    ended.get_or_insert(hook);
                    std::thread::sleep(LOOK);
                }
                _ => std::thread::sleep(POLL),
            }
        };
        stop.0.hook.store(false, Ordering::Relaxed);
        if let Some(hook) = ended.filter(|_| gone) {
            let until = Instant::now() + LEFTOVERS;
            while group.end(&hook) && Instant::now() < until {
                std::thread::sleep(LOOK);
            }
        }
    }
    let status = child.wait()?;

    let until = Instant::now() + PIPE_GRACE;
    let mut all = true;
    let mut collect = |pipe: Option<Drain>| {
        let (bytes, ended) = pipe.map_or((Vec::new(), true), |pipe| pipe.collect_until(until));
        all &= ended;
        bytes
    };
    let (stdout, mut stderr) = (collect(stdout), collect(stderr));
    if !all && !status.success() {
        let note = tf(
            "Git has ended ({status}), but something it started still runs, so its output can be cut off here.",
            &[("status", &status.to_string())],
        );
        stderr.extend(format!("\n{note}").into_bytes());
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// A hook that git is waiting for.
struct Hook {
    /// The process id of that git. On Windows it isn't the one that muxel started.
    git: u32,
    #[cfg_attr(unix, allow(dead_code))]
    since: SystemTime,
}

const TRACES: &str = "muxel-git-trace-";

/// What git writes about itself while it runs, into a file that only this call has. It
/// names what git starts, and which of that are hooks. It also holds paths and the commit
/// message, so it goes as soon as git is done.
struct Trace {
    /// Its own folder. Something that a hook left running can start git again, and that
    /// would only make a new file, not the folder.
    folder: PathBuf,
    file: Option<File>,
    /// Read, but not up to the end of a line.
    rest: Vec<u8>,
    /// The first git's. One that a hook runs writes here too, under its own.
    session: Option<String>,
    /// What git has started and still waits for, with the time if it is a hook.
    running: BTreeMap<i64, Option<String>>,
}

impl Trace {
    fn of(git: &mut Command) -> io::Result<Self> {
        let temp = std::env::temp_dir();
        remove_old_traces(&temp);
        let folder = temp.join(format!("{TRACES}{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&folder)?;
        let trace = Self {
            folder,
            file: None,
            rest: Vec::new(),
            session: None,
            running: BTreeMap::new(),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let only_mine = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(&trace.folder, only_mine)?;
        }
        git.env("GIT_TRACE2_EVENT", trace.path())
            .env_remove("GIT_TRACE2_EVENT_BRIEF")
            .env_remove("GIT_TRACE2_PARENT_SID");
        Ok(trace)
    }

    fn path(&self) -> PathBuf {
        self.folder.join("events")
    }

    /// The hook that git waits for now. `None` if something else runs beside it, such as
    /// the filter of Git LFS: git can need that afterwards, and a merge that then misses it
    /// ends halfway.
    fn hook(&mut self) -> Option<Hook> {
        self.read().ok()?;
        let hooks: Option<Vec<&String>> = self.running.values().map(Option::as_ref).collect();
        let since = chrono::DateTime::parse_from_rfc3339(hooks?.into_iter().min()?).ok()?;
        let (_, git) = self.session.as_ref()?.rsplit_once("-P")?;
        Some(Hook {
            git: u32::from_str_radix(git, 16).ok()?,
            since: since.into(),
        })
    }

    fn read(&mut self) -> io::Result<()> {
        if self.file.is_none() {
            self.file = Some(File::open(self.path())?);
        }
        if let Some(file) = &mut self.file {
            file.read_to_end(&mut self.rest)?;
        }
        let Some(end) = self.rest.iter().rposition(|byte| *byte == b'\n') else {
            return Ok(());
        };
        let rest = self.rest.split_off(end + 1);
        let lines = std::mem::replace(&mut self.rest, rest);
        for line in lines.split(|byte| *byte == b'\n') {
            let Ok(event) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            let text = |key: &str| event[key].as_str();
            let Some(session) = text("sid") else {
                continue;
            };
            if self.session.get_or_insert_with(|| session.into()) != session {
                continue;
            }
            let Some(child) = event["child_id"].as_i64() else {
                continue;
            };
            match text("event") {
                Some("child_start") => {
                    let hook = text("child_class") == Some("hook");
                    let since = hook.then(|| text("time").unwrap_or_default().to_string());
                    self.running.insert(child, since);
                }
                Some("child_exit") => {
                    self.running.remove(&child);
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        self.file = None;
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Remove the traces of a muxel that ended before its git did.
fn remove_old_traces(temp: &std::path::Path) {
    const OLD: Duration = Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        if !entry.file_name().to_string_lossy().starts_with(TRACES) {
            continue;
        }
        let made = entry.metadata().and_then(|folder| folder.modified());
        if made.is_ok_and(|made| made.elapsed().is_ok_and(|age| age > OLD)) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Whether `git` has exited. It isn't reaped by this: until then nothing else can get its
/// process id, which is also the id of its [`Group`].
#[cfg(unix)]
fn exited(git: &mut Child) -> io::Result<bool> {
    // SAFETY: `siginfo_t` is plain data, for which all zeroes is a valid value.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let how = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: `info` is a valid place to write to, and `waitid` keeps no pointer to it.
    if unsafe { libc::waitid(libc::P_PID, git.id() as libc::id_t, &mut info, how) } == 0 {
        // SAFETY: `waitid` has filled `info` in for a child, or left it zeroed.
        return Ok(unsafe { info.si_pid() } != 0);
    }
    match io::Error::last_os_error() {
        error if error.kind() == io::ErrorKind::Interrupted => Ok(false),
        error => Err(error),
    }
}

#[cfg(windows)]
fn exited(git: &mut Child) -> io::Result<bool> {
    Ok(git.try_wait()?.is_some())
}

/// The process group that git leads, with what its hooks start. Something that opens a
/// session of its own, as a server does, isn't in it.
#[cfg(unix)]
struct Group {
    id: libc::pid_t,
    /// Those that were asked to end, and when.
    asked: BTreeMap<libc::pid_t, Instant>,
}

#[cfg(unix)]
impl Group {
    /// How long something has to end by itself. A git takes its locks back in that time.
    const GRACE: Duration = Duration::from_secs(2);

    fn of(git: &Child) -> Option<Self> {
        Some(Self {
            id: git.id().try_into().ok()?,
            asked: BTreeMap::new(),
        })
    }

    fn holds(&self, pid: u32) -> bool {
        // SAFETY: `getpgid` only reads.
        libc::pid_t::try_from(pid).is_ok_and(|pid| unsafe { libc::getpgid(pid) } == self.id)
    }

    /// End all in the group but git. Returns whether there still was something.
    fn end(&mut self, hook: &Hook) -> bool {
        let mut list = crate::integrations::command("ps");
        // Each needs its own `-o`: on macOS all that follows a `=` is a column's title.
        for column in ["pid=", "ppid=", "pgid=", "stat="] {
            list.args(["-o", column]);
        }
        let Ok(list) = list.arg("-A").output() else {
            return false;
        };
        let list = String::from_utf8_lossy(&list.stdout);
        let parents: BTreeMap<libc::pid_t, libc::pid_t> = list
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                let mut id = || words.next()?.parse::<libc::pid_t>().ok();
                let (pid, parent, group) = (id()?, id()?, id()?);
                let ended = words.next()?.starts_with('Z');
                (group == self.id && !ended).then_some((pid, parent))
            })
            .collect();
        // Git, and what started that if it wasn't muxel, such as a wrapper.
        let git = hook.git as libc::pid_t;
        let mut keep = vec![git];
        while let Some(parent) = parents.get(&keep[keep.len() - 1]) {
            keep.push(*parent);
        }
        let mut others: Vec<_> = parents
            .into_iter()
            .filter(|(pid, _)| !keep.contains(pid))
            .collect();
        // The hook first. A script whose command ends would go on with its next one.
        others.sort_by_key(|(_, parent)| *parent != git);
        for (pid, _) in &others {
            let signal = match self.asked.get(pid) {
                None => libc::SIGTERM,
                Some(asked) if asked.elapsed() > Self::GRACE => libc::SIGKILL,
                Some(_) => continue,
            };
            self.asked.entry(*pid).or_insert_with(Instant::now);
            if self.holds(pid.unsigned_abs()) {
                // SAFETY: `kill` only sends a signal.
                unsafe { libc::kill(*pid, signal) };
            }
        }
        !others.is_empty()
    }
}

/// The job git runs in, with everything that it and its hooks start, whoever the parent is.
#[cfg(windows)]
struct Group(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl Group {
    fn of(git: &Child) -> Option<Self> {
        use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // A program that asks to start another one outside its job is refused otherwise.
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: `limits` is of the type and the size that go with its class, both handles
        // are open, and the new one has no other owner.
        unsafe {
            let job = CreateJobObjectW(None, windows::core::PCWSTR::null()).ok()?;
            let group = Self(OwnedHandle::from_raw_handle(job.0 as _));
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const core::ffi::c_void,
                std::mem::size_of_val(&limits) as u32,
            )
            .ok()?;
            AssignProcessToJobObject(job, HANDLE(git.as_raw_handle() as isize)).ok()?;
            Some(group)
        }
    }

    fn holds(&self, pid: u32) -> bool {
        self.process(pid).is_some()
    }

    /// End what has started in the job since `hook` did. Returns whether there still was
    /// something.
    fn end(&mut self, hook: &Hook) -> bool {
        let pids = self.pids().into_iter().filter(|pid| *pid != hook.git);
        let mut others: Vec<_> = pids
            .filter_map(|pid| self.process(pid))
            .filter(|process| process.started >= hook.since)
            .collect();
        // The hook first. A script whose command ends would go on with its next one.
        others.sort_by_key(|process| process.started);
        for process in &others {
            // A git that a hook runs ends by itself once its own programs are gone, and
            // takes its locks back.
            if !process.is_git() {
                process.end();
            }
        }
        !others.is_empty()
    }

    fn pids(&self) -> Vec<u32> {
        use std::os::windows::io::AsRawHandle as _;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::{
            JobObjectBasicProcessIdList, QueryInformationJobObject,
        };
        #[repr(C)]
        struct List {
            _assigned: u32,
            listed: u32,
            pids: [usize; 1024],
        }
        let mut list = List {
            _assigned: 0,
            listed: 0,
            pids: [0; 1024],
        };
        // With more of them than fit it fails, and still lists as many as do.
        // SAFETY: `list` is laid out as this class of information is, with its size.
        let _ = unsafe {
            QueryInformationJobObject(
                HANDLE(self.0.as_raw_handle() as isize),
                JobObjectBasicProcessIdList,
                &mut list as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<List>() as u32,
                None,
            )
        };
        let listed = list.pids.iter().take(list.listed as usize);
        listed.map(|pid| *pid as u32).collect()
    }

    /// The process `pid` if it is in the job. Another one can have that id by now.
    fn process(&self, pid: u32) -> Option<Process> {
        use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
        use windows::Win32::Foundation::{BOOL, FILETIME, HANDLE};
        use windows::Win32::System::JobObjects::IsProcessInJob;
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        };
        /// From the start of Windows' clock to that of Unix, in its steps of 100 ns.
        const UNIX_EPOCH: u64 = 116_444_736_000_000_000;
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
        let mut inside = BOOL(0);
        let [mut started, mut a, mut b, mut c] = [FILETIME::default(); 4];
        // SAFETY: the handles are open while they are used, the new one has no other
        // owner, and the rest are valid places to write to.
        let handle = unsafe {
            let process = OpenProcess(access, BOOL(0), pid).ok()?;
            let handle = OwnedHandle::from_raw_handle(process.0 as _);
            IsProcessInJob(
                process,
                HANDLE(self.0.as_raw_handle() as isize),
                &mut inside,
            )
            .ok()?;
            GetProcessTimes(process, &mut started, &mut a, &mut b, &mut c).ok()?;
            handle
        };
        let started = (u64::from(started.dwHighDateTime) << 32) | u64::from(started.dwLowDateTime);
        let started = Duration::from_nanos(started.checked_sub(UNIX_EPOCH)? * 100);
        inside.as_bool().then_some(Process {
            handle,
            started: SystemTime::UNIX_EPOCH + started,
        })
    }
}

#[cfg(windows)]
struct Process {
    handle: std::os::windows::io::OwnedHandle,
    started: SystemTime,
}

#[cfg(windows)]
impl Process {
    fn raw(&self) -> windows::Win32::Foundation::HANDLE {
        use std::os::windows::io::AsRawHandle as _;
        windows::Win32::Foundation::HANDLE(self.handle.as_raw_handle() as isize)
    }

    fn end(&self) {
        use windows::Win32::System::Threading::TerminateProcess;
        // SAFETY: the handle is open, and was opened for this. It fails for one that has
        // ended by itself.
        let _ = unsafe { TerminateProcess(self.raw(), 1) };
    }

    fn is_git(&self) -> bool {
        use windows::Win32::System::Threading::{PROCESS_NAME_WIN32, QueryFullProcessImageNameW};
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let name = windows::core::PWSTR(path.as_mut_ptr());
        // SAFETY: the handle is open, and `len` is the room there is at `name`.
        let named =
            unsafe { QueryFullProcessImageNameW(self.raw(), PROCESS_NAME_WIN32, name, &mut len) };
        let path = String::from_utf16_lossy(&path[..path.len().min(len as usize)]);
        named.is_ok() && path.to_ascii_lowercase().ends_with("\\git.exe")
    }
}

#[cfg(test)]
mod tests {
    use super::{Stop, Trace};
    use crate::integrations::{RepoLoc, git_commit};
    use crate::test_support::TestRepo;
    use std::io::Write as _;
    use std::process::Command;
    use std::time::{Duration, Instant};

    /// Waits until the test says so, but not for ever if that fails.
    const WAIT: &str = ": > .git/started; n=0; while [ ! -e .git/go ] && [ $n -lt 300 ]; do sleep 0.1; n=$((n+1)); done";

    /// Whether a commit in a repository that `set_up` has prepared offers a Stop while
    /// [`WAIT`] runs in it.
    fn offered(set_up: impl FnOnce(&TestRepo)) -> bool {
        let repo = TestRepo::init();
        repo.commit(&[("a.txt", "one\n")], "one");
        set_up(&repo);
        std::fs::write(repo.path().join("b.slow"), "two\n").unwrap();
        let stop = Stop::default();
        let (loc, its_stop) = (RepoLoc::Local(repo.path().to_path_buf()), stop.clone());
        let commit = std::thread::spawn(move || git_commit(&loc, "two", &its_stop));
        let begun = Instant::now();
        while !repo.path().join(".git/started").exists() {
            assert!(begun.elapsed() < Duration::from_secs(60), "it didn't begin");
            std::thread::sleep(Duration::from_millis(10));
        }
        // A hook is noticed long before that.
        let started = Instant::now();
        while !stop.offered() && started.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let offered = stop.offered();
        std::fs::write(repo.path().join(".git/go"), "").unwrap();
        commit.join().unwrap().unwrap();
        assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "two");
        offered
    }

    #[test]
    fn a_stop_is_offered_while_a_hook_runs_and_for_nothing_else() {
        assert!(offered(|repo| repo.hook("pre-commit", WAIT)));
        // Git needs what a filter gives it.
        assert!(!offered(|repo| {
            std::fs::write(repo.path().join(".gitattributes"), "*.slow filter=slow\n").unwrap();
            repo.git(&["config", "filter.slow.clean", &format!("{WAIT}; cat")]);
        }));
        // Somebody traces git, and that would miss this commit.
        assert!(!offered(|repo| {
            repo.hook("pre-commit", WAIT);
            repo.git(&["config", "trace2.eventTarget", "/nowhere"]);
        }));
    }

    /// The lines are git's own, from a merge with a filter that it keeps running, as it
    /// does with Git LFS. When that ended with the hook, the merge stopped halfway.
    #[test]
    fn no_stop_is_offered_beside_a_filter_that_git_still_needs() {
        let mut trace = Trace::of(&mut Command::new("git")).unwrap();
        let mut events = std::fs::File::create(trace.path()).unwrap();
        let mut git = |event: &str| {
            let sid = "20261224T203412.477559Z-He7df110f-P0001d5bc";
            let time = "2026-12-24T20:34:12.838617Z";
            let about = format!(r#""sid":"{sid}","thread":"main","time":"{time}""#);
            writeln!(events, "{{{about},{event}}}").unwrap();
            trace.hook().map(|hook| hook.git)
        };
        git(r#""event":"version","evt":"4","exe":"2.56.1.windows.2""#);
        git(r#""event":"child_start","child_id":1,"child_class":"subprocess","use_shell":true"#);
        let hook = r#""event":"child_start","child_id":2,"child_class":"hook","hook_name":"pre-merge-commit""#;
        assert_eq!(git(hook), None);
        let filter_ended = r#""event":"child_exit","child_id":1,"pid":117608,"code":0"#;
        assert_eq!(git(filter_ended), Some(0x1d5bc));
        let hook_ended = r#""event":"child_exit","child_id":2,"pid":85936,"code":0"#;
        assert_eq!(git(hook_ended), None);
    }

    /// A linter that goes on in the background, say.
    #[test]
    fn a_refused_commit_says_when_its_hook_had_more_to_say() {
        let repo = TestRepo::init();
        let later = "(cd /; sleep 5; echo late >&2) &";
        repo.hook("pre-commit", &format!("echo early >&2\n{later}\nexit 1"));
        std::fs::write(repo.path().join("a.txt"), "one\n").unwrap();
        let loc = RepoLoc::Local(repo.path().to_path_buf());
        let error = git_commit(&loc, "one", &Stop::default()).unwrap_err();
        let error = error.to_string();
        assert!(error.contains("early"), "{error}");
        assert!(error.contains("can be cut off here"), "{error}");
    }
}
