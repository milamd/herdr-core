//! The holder: owns every PTY, is every program's parent, always reads output.
//! Spawn, pump, resize, signal, reap. No parsing, no policy. It keeps a ~1 MB
//! tail per terminal so a core that crashed can rebuild screens, and restarts
//! a crashed core itself.

mod output;

use self::output::{Abort, OutputQueue, TURN, Ticket};
use crate::holder_proto::{self as proto, Exit, Goodbye, HeldTerminal};
use crate::paths::Paths;
use crate::platform::{self, Process, Pty, PumpFlow, PumpResume, Stream};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

const TAIL_BYTES: usize = 1 << 20;
const EXIT_DRAIN: Duration = Duration::from_millis(200);
const BYE_DEADLINE: Duration = Duration::from_secs(5);
const RESTART_WINDOW: Duration = Duration::from_secs(300);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq)]
enum Supervise {
    Stop,
    Park,
    Wait(Duration),
    Act,
}

fn supervise_next(
    stopping: bool,
    connected: bool,
    core_left: Instant,
    grace: Duration,
    restarts: &[Instant],
    now: Instant,
) -> Supervise {
    if stopping {
        return Supervise::Stop;
    }
    if connected {
        return Supervise::Park;
    }
    let elapsed = now.saturating_duration_since(core_left);
    if let Some(wait) = grace.checked_sub(elapsed).filter(|d| !d.is_zero()) {
        return Supervise::Wait(wait);
    }
    let recent = restarts.iter().filter(|t| now.saturating_duration_since(**t) < RESTART_WINDOW).count();
    let backoff = (grace * 2u32.pow(recent.min(6) as u32)).min(MAX_BACKOFF);
    if let Some(last) = restarts.last()
        && let Some(wait) = backoff.checked_sub(now.saturating_duration_since(*last)).filter(|d| !d.is_zero())
    {
        return Supervise::Wait(wait);
    }
    Supervise::Act
}

struct Term {
    serial: u64,
    pid: u32,
    pty: Arc<Pty>,
    /// Input goes through its own thread: a program that stops reading blocks only itself.
    input: std::sync::mpsc::Sender<Vec<u8>>,
    cols: u16,
    rows: u16,
    tail: VecDeque<u8>,
    raw_offset: u64,
    saved_offset: u64,
    exit: Option<Exit>,
    reader_done: bool,
    /// Since when its output could drain; None while its reader waits for a
    /// core that fell behind. An exit waits for its output from then on.
    drains_since: Option<Instant>,
}

/// The connected core. Frames go out through its own writer thread: a core
/// that stops reading must never block anyone holding the state lock.
struct Core {
    generation: u64,
    output: Arc<OutputQueue>,
    stream: Stream,
}

impl Core {
    /// Closing clones alone does not interrupt a blocked socket or pipe write.
    fn abort(&self, defer_finishing: bool) -> Abort {
        let result = self.output.abort(defer_finishing);
        if result == Abort::Aborted {
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
        result
    }
}

struct State {
    terms: HashMap<u32, Term>,
    core: Option<Core>,
    handover: Option<Core>,
    stopping: bool,
    generation: u64,
    next_term: u64,
    previous: &'static str,
    core_left: Instant,
    restarts: Vec<Instant>,
}

struct Holder {
    login_session: Option<platform::LoginSession>,
    state: Mutex<State>,
    changed: Condvar,
    instance: String,
    grace: Duration,
    paths: Paths,
    socket: std::path::PathBuf,
    /// A newer build took over: exit once the last terminal is gone.
    draining: std::sync::atomic::AtomicBool,
    pump: OnceLock<platform::PtyPump>,
}

struct OutputResume {
    output: Arc<OutputQueue>,
    ticket: Ticket,
}

impl PumpResume for OutputResume {
    fn is_paused(&self) -> bool {
        self.output.is_backpressured(self.ticket)
    }

    fn wait(&self) {
        self.output.wait_to_resume(self.ticket);
    }
}

/// Runs a holder on `socket` (each holder has its own; the core picks the path).
pub fn run(socket: std::path::PathBuf) -> io::Result<()> {
    let login_session = platform::login_session();
    platform::prepare_holder();
    platform::raise_nofile_limit();
    let paths = Paths::from_env().map_err(|e| io::Error::other(e.message))?;
    paths.create_dirs()?;
    // A taken path means another holder lives there; a stale file is removed by the core.
    let listener = platform::listen(&socket)?;
    let grace = std::env::var("HC_HOLDER_GRACE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or(Duration::from_secs(3), Duration::from_millis);
    let holder = Arc::new(Holder {
        login_session,
        state: Mutex::new(State {
            terms: HashMap::new(),
            core: None,
            handover: None,
            stopping: false,
            generation: 0,
            next_term: 0,
            previous: "none",
            core_left: Instant::now(),
            restarts: Vec::new(),
        }),
        changed: Condvar::new(),
        instance: crate::platform::random_hex(),
        grace,
        paths,
        socket,
        draining: Default::default(),
        pump: OnceLock::new(),
    });
    let (data_h, resumed_h, done_h) = (holder.clone(), holder.clone(), holder.clone());
    let pump = platform::PtyPump::new(
        TURN,
        Arc::new(move |id, serial, bytes| data_h.on_output(id, serial, bytes)),
        Arc::new(move |id, serial| resumed_h.on_resumed(id, serial)),
        Arc::new(move |id, serial| done_h.on_done(id, serial)),
    )?;
    let _ = holder.pump.set(pump);
    let supervisor = holder.clone();
    std::thread::spawn(move || supervisor.supervise());
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(err) => {
                let _ = writeln!(io::stderr(), "holder: accept failed: {err}");
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
        };
        let holder = holder.clone();
        std::thread::spawn(move || {
            if let Err(e) = holder.serve(stream) {
                let _ = writeln!(io::stderr(), "holder: core connection: {e}");
            }
        });
    }
    Ok(())
}

impl Holder {
    fn exit(&self) -> ! {
        platform::remove_endpoint(&self.socket);
        std::process::exit(0);
    }

    fn exit_if_drained(&self, st: &State) {
        if self.draining.load(std::sync::atomic::Ordering::Acquire) && st.terms.is_empty() {
            self.exit();
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn respond(&self, st: &mut State, id: u32, frame: Vec<u8>) {
        if st.core.as_ref().is_some_and(|core| !core.output.respond(id, frame)) {
            self.core_gone(st);
        }
    }

    fn core_gone(&self, st: &mut State) {
        if let Some(core) = st.core.take() {
            core.abort(false);
            st.previous = "crash";
            st.core_left = Instant::now();
            self.changed.notify_all();
        }
    }

    fn finish_handover<'a>(&'a self, mut st: MutexGuard<'a, State>, deadline_expired: bool) -> MutexGuard<'a, State> {
        let Some(core) = &st.handover else { return st };
        let generation = core.generation;
        // At expiry, mark the handover aborted before shutting down the
        // transport. Disconnecting a Windows pipe can discard an unread BYE.
        let delivered = match core.abort(!deadline_expired) {
            Abort::Finished => true,
            Abort::Aborted => false,
            Abort::Deferred => {
                let output = core.output.clone();
                drop(st);
                let delivered = output.wait_for_bye_result();
                st = self.lock();
                if st.handover.as_ref().is_none_or(|core| core.generation != generation) {
                    return st;
                }
                delivered
            }
        };
        st.previous = if delivered { "handover" } else { "crash" };
        st.handover = None;
        st.core_left = Instant::now();
        self.changed.notify_all();
        st
    }

    fn write_to_core(&self, generation: u64, mut stream: Stream, output: Arc<OutputQueue>) {
        while let Some(write) = output.next() {
            if stream.write_all(write.frame()).is_err() {
                output.abort(false);
                let _ = stream.shutdown(std::net::Shutdown::Both);
                let mut st = self.lock();
                if st.core.as_ref().is_some_and(|c| c.generation == generation) {
                    self.core_gone(&mut st);
                }
                break;
            }
            output.complete(write);
        }
    }

    fn serve(self: &Arc<Self>, mut stream: Stream) -> io::Result<()> {
        let hello = match proto::read(&mut stream)? {
            Some((proto::HELLO, _, payload)) => proto::parse::<proto::Hello>(&payload)?,
            _ => return Ok(()),
        };
        let (writer, kept) = (stream.try_clone()?, stream.try_clone()?);
        let (generation, output) = {
            let mut st = self.lock();
            if st.stopping {
                return Ok(());
            }
            self.core_gone(&mut st);
            let previous_generation = st.generation;
            st = self.finish_handover(st, false);
            if st.stopping || st.generation != previous_generation {
                return Ok(());
            }
            st.generation += 1;
            let mut ids: Vec<u32> = st.terms.keys().copied().collect();
            ids.sort();
            let legacy_handover = !hello.tail_offsets && st.previous == "handover";
            let tail_start = |t: &Term| {
                if legacy_handover {
                    t.saved_offset.saturating_sub(t.raw_offset).min(t.tail.len() as u64) as usize
                } else {
                    0
                }
            };
            let welcome = proto::Welcome {
                version: proto::VERSION,
                instance: self.instance.clone(),
                pid: std::process::id(),
                build: crate::client::build_id(),
                login_session: self.login_session,
                draining: self.draining.load(std::sync::atomic::Ordering::Acquire),
                previous: st.previous.into(),
                terminals: ids
                    .iter()
                    .map(|id| {
                        let t = &st.terms[id];
                        HeldTerminal {
                            id: *id,
                            pid: t.pid,
                            cols: t.cols,
                            rows: t.rows,
                            exit: t.exit,
                            raw_offset: t.raw_offset + tail_start(t) as u64,
                            saved_offset: t.saved_offset,
                        }
                    })
                    .collect(),
            };
            let mut out = proto::json_frame(proto::WELCOME, 0, &welcome);
            for id in &ids {
                let t = &st.terms[id];
                let (a, b) = t.tail.as_slices();
                out.extend(proto::frame(proto::TAIL, *id, &[a, b].concat()[tail_start(t)..]));
            }
            let output = Arc::new(OutputQueue::with_wake(out, self.pump.get().expect("pump ready").waker()));
            let generation = st.generation;
            st.core = Some(Core { generation, output: output.clone(), stream: kept });
            self.changed.notify_all();
            (generation, output)
        };
        let holder = self.clone();
        std::thread::spawn(move || holder.write_to_core(generation, writer, output));

        let result = self.commands(&mut stream, generation);
        let mut st = self.lock();
        if st.core.as_ref().is_some_and(|c| c.generation == generation) {
            self.core_gone(&mut st);
        }
        result
    }

    fn commands(self: &Arc<Self>, stream: &mut Stream, generation: u64) -> io::Result<()> {
        while let Some((kind, id, payload)) = proto::read(stream)? {
            let mut st = self.lock();
            if st.core.as_ref().is_none_or(|core| core.generation != generation) {
                return Ok(());
            }
            match kind {
                proto::SPAWN => self.spawn(&mut st, id, proto::parse(&payload)?),
                proto::INPUT => {
                    if let Some(t) = st.terms.get(&id) {
                        let _ = t.input.send(payload);
                    }
                }
                proto::RESIZE => {
                    let size: proto::Size = proto::parse(&payload)?;
                    if let Some(t) = st.terms.get_mut(&id) {
                        t.cols = size.cols;
                        t.rows = size.rows;
                        let pty = t.pty.clone();
                        drop(st);
                        pty.resize(size.cols, size.rows);
                    }
                }
                proto::SIGNAL => {
                    let sig: proto::Signal = proto::parse(&payload)?;
                    if let Some(t) = st.terms.get(&id).filter(|t| t.exit.is_none()) {
                        // A Windows interrupt can block on the PTY input pipe.
                        let (pty, pid) = (t.pty.clone(), t.pid);
                        drop(st);
                        pty.signal(pid, sig.signal);
                    }
                }
                proto::FOREGROUND => {
                    let pgid = st.terms.get(&id).filter(|t| t.exit.is_none()).map_or(-1, |t| t.pty.foreground());
                    self.respond(&mut st, id, proto::json_frame(proto::FOREGROUND_IS, id, &proto::Foreground { pgid }));
                }
                proto::RELEASE => {
                    st.core.as_ref().expect("current core").output.retire(id);
                    if let Some(t) = st.terms.remove(&id) {
                        if let Some(pump) = self.pump.get() {
                            pump.remove(id, t.serial);
                        }
                        // Leftover jobs may still hold the PTY (or, on macOS,
                        // survive after XNU revokes the PTY on leader exit).
                        t.pty.hang_up(t.pid, !t.reader_done);
                        self.changed.notify_all();
                    }
                    self.exit_if_drained(&st);
                }
                proto::DRAIN => {
                    self.draining.store(true, std::sync::atomic::Ordering::Release);
                    self.exit_if_drained(&st);
                }
                proto::GOODBYE => {
                    let mode: Goodbye = proto::parse(&payload)?;
                    let output = st.core.as_ref().expect("current core").output.clone();
                    if mode == Goodbye::Shutdown {
                        st.stopping = true;
                        self.changed.notify_all();
                        // A spawn may have completed after the core gave up waiting.
                        // End its program and foreground job, not detached descendants.
                        for t in st.terms.values().filter(|t| t.exit.is_none()) {
                            t.pty.signal(t.pid, platform::signal::KILL);
                        }
                    } else {
                        // The old core saves screens up to here. Keep the covered bytes
                        // too, in case the next core needs the full tail after a crash.
                        st.terms.values_mut().for_each(|t| t.saved_offset = t.raw_offset + t.tail.len() as u64);
                        st.handover = st.core.take();
                    }
                    output.seal();
                    drop(st);
                    let delivered = output.wait_for_bye(BYE_DEADLINE);
                    let mut st = self.lock();
                    if mode == Goodbye::Shutdown {
                        if !delivered {
                            self.core_gone(&mut st);
                        }
                        self.exit();
                    }
                    if st.handover.as_ref().is_some_and(|core| core.generation == generation) {
                        drop(self.finish_handover(st, !delivered));
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn spawn(self: &Arc<Self>, st: &mut State, id: u32, spec: proto::Spawn) {
        if let Some(t) = st.terms.get(&id) {
            return self.respond(st, id, proto::json_frame(proto::SPAWNED, id, &proto::Spawned { pid: t.pid }));
        }
        if self.draining.load(std::sync::atomic::Ordering::Acquire) {
            return self.respond(
                st,
                id,
                proto::json_frame(
                    proto::SPAWN_FAILED,
                    id,
                    &proto::SpawnFailed {
                        error: "holder is draining; start a terminal through the current core".into(),
                    },
                ),
            );
        }
        let started = platform::spawn_pty(&spec.argv, &spec.env, &spec.cwd, spec.cols, spec.rows)
            .and_then(|(pty, child)| Ok((pty.writer()?, pty, child)));
        let frame = match started {
            Err(e) => {
                let error = format!("cannot start {:?}: {e}", spec.argv.first().map_or("", |s| s.as_str()));
                let _ = writeln!(io::stderr(), "holder: {}: {error}", crate::terminals::address(id));
                proto::json_frame(proto::SPAWN_FAILED, id, &proto::SpawnFailed { error })
            }
            Ok((mut writer, pty, child)) => {
                let pid = child.id();
                let (input, queued) = std::sync::mpsc::channel::<Vec<u8>>();
                std::thread::spawn(move || {
                    for bytes in queued {
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                    }
                });
                st.next_term += 1;
                let serial = st.next_term;
                let pty = Arc::new(pty);
                st.terms.insert(
                    id,
                    Term {
                        serial,
                        pid,
                        input,
                        pty: pty.clone(),
                        cols: spec.cols,
                        rows: spec.rows,
                        tail: VecDeque::new(),
                        raw_offset: 0,
                        saved_offset: 0,
                        exit: None,
                        reader_done: false,
                        drains_since: Some(Instant::now()),
                    },
                );
                let waiter = self.clone();
                if let Err(e) = self.pump.get().expect("pump ready").add(id, serial, &pty) {
                    let _ = writeln!(io::stderr(), "holder: pump {}: {e}", crate::terminals::address(id));
                    self.on_done(id, serial);
                }
                std::thread::spawn(move || waiter.reap(id, serial, child));
                proto::json_frame(proto::SPAWNED, id, &proto::Spawned { pid })
            }
        };
        self.respond(st, id, frame);
    }

    /// Reads into the recovery tail even while between cores.
    fn on_output(&self, id: u32, serial: u64, bytes: &[u8]) -> PumpFlow {
        let mut st = self.lock();
        let Some(t) = st.terms.get_mut(&id).filter(|t| t.serial == serial) else { return PumpFlow::Stop };
        t.tail.extend(bytes);
        let excess = t.tail.len().saturating_sub(TAIL_BYTES);
        t.tail.drain(..excess);
        t.raw_offset += excess as u64;
        if t.exit.is_some() {
            return PumpFlow::Continue;
        }
        let Some(core) = &st.core else { return PumpFlow::Continue };
        let Some(ticket) = core.output.push_output(id, bytes) else { return PumpFlow::Continue };
        let output = core.output.clone();
        st.terms.get_mut(&id).expect("just found").drains_since = None;
        PumpFlow::Pause(Box::new(OutputResume { output, ticket }))
    }

    fn on_resumed(&self, id: u32, serial: u64) {
        let mut st = self.lock();
        let Some(t) = st.terms.get_mut(&id).filter(|t| t.serial == serial) else { return };
        // The next read uses the then-current connection, even if this wait
        // ended because the previous one was sealed or replaced.
        t.drains_since = Some(Instant::now());
        self.changed.notify_all();
    }

    fn on_done(&self, id: u32, serial: u64) {
        if let Some(t) = self.lock().terms.get_mut(&id).filter(|t| t.serial == serial) {
            t.reader_done = true;
        }
        self.changed.notify_all();
    }

    /// The exit code comes from here, after the last output has been forwarded.
    fn reap(&self, id: u32, serial: u64, mut child: Process) {
        let (code, signal) = match platform::wait(&mut child) {
            Ok(ended) => ended,
            Err(e) => {
                let _ = writeln!(io::stderr(), "holder: wait {}: {e}", crate::terminals::address(id));
                return;
            }
        };
        let exit = Exit { code, signal };
        let exited = Instant::now();
        let mut st = self.lock();
        while let Some(t) = st.terms.get(&id).filter(|t| t.serial == serial && !t.reader_done) {
            // Its output goes first: time a slow core holds the reader back doesn't count.
            let Some(since) = t.drains_since else {
                st = self.changed.wait(st).unwrap_or_else(|p| p.into_inner());
                continue;
            };
            let deadline = since.max(exited) + EXIT_DRAIN;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            st = self.changed.wait_timeout(st, left).unwrap_or_else(|p| p.into_inner()).0;
        }
        if let Some(t) = st.terms.get_mut(&id).filter(|t| t.serial == serial) {
            // A descendant can still hold the PTY after the drain deadline.
            // Setting exit seals this terminal against any further output.
            t.exit = Some(exit);
            if let Some(core) = &st.core {
                core.output.exited(id, proto::json_frame(proto::EXITED, id, &exit));
            }
        }
    }

    /// Starts a core when the last one crashed and none came back in time.
    fn supervise(&self) {
        platform::set_background_qos();
        let mut st = self.lock();
        loop {
            let now = Instant::now();
            let connected = st.core.is_some() || st.handover.is_some();
            match supervise_next(st.stopping, connected, st.core_left, self.grace, &st.restarts, now) {
                Supervise::Stop => return,
                Supervise::Park => {
                    st = self.changed.wait(st).unwrap_or_else(|p| p.into_inner());
                }
                Supervise::Wait(delay) => {
                    st = self.changed.wait_timeout(st, delay).unwrap_or_else(|p| p.into_inner()).0;
                }
                Supervise::Act => {
                    if st.terms.is_empty() {
                        self.exit();
                    }
                    st.restarts.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
                    st.restarts.push(now);
                    st.core_left = now;
                    drop(st);
                    if !platform::holder_can_start_core(self.login_session) {
                        let _ = writeln!(
                            io::stderr(),
                            "holder: original GUI login unavailable; waiting for a fresh launcher"
                        );
                    } else if let Err(e) = crate::client::spawn_core(&self.paths, false) {
                        let _ = writeln!(io::stderr(), "holder: cannot start core: {e:?}");
                    }
                    st = self.lock();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervise_next_parks_waits_stops_and_acts() {
        let base = Instant::now();
        let grace = Duration::from_secs(3);
        assert_eq!(supervise_next(true, false, base, grace, &[], base), Supervise::Stop);
        assert_eq!(supervise_next(false, true, base, grace, &[], base), Supervise::Park);
        assert_eq!(
            supervise_next(false, false, base, grace, &[], base + Duration::from_secs(1)),
            Supervise::Wait(Duration::from_secs(2))
        );
        assert_eq!(supervise_next(false, false, base, grace, &[], base + grace), Supervise::Act);
        let restarts = [base + grace];
        assert_eq!(
            supervise_next(false, false, base, grace, &restarts, base + grace + Duration::from_secs(1)),
            Supervise::Wait(Duration::from_secs(5))
        );
        assert_eq!(
            supervise_next(false, false, base, grace, &restarts, base + grace + Duration::from_secs(6)),
            Supervise::Act
        );
    }
}
