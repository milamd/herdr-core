//! Single-thread kqueue PTY output pump for macOS.

use super::{Pty, PumpFlow, PumpOnData, PumpOnEvent, PumpResume};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

const WAKE_IDENT: usize = 1;

enum Cmd {
    Add { id: u32, serial: u64, file: File },
    Remove { id: u32, serial: u64 },
    Shutdown,
}

struct Entry {
    id: u32,
    serial: u64,
    file: File,
    paused: Option<Box<dyn PumpResume>>,
}

struct Shared {
    kq: OwnedFd,
    cmds: Mutex<Vec<Cmd>>,
}

impl Shared {
    fn trigger(&self) {
        let change = libc::kevent {
            ident: WAKE_IDENT,
            filter: libc::EVFILT_USER,
            flags: 0,
            fflags: libc::NOTE_TRIGGER,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        unsafe {
            libc::kevent(self.kq.as_raw_fd(), &change, 1, std::ptr::null_mut(), 0, std::ptr::null());
        }
    }
}

pub struct PtyPump {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl PtyPump {
    pub fn new(turn: usize, on_data: PumpOnData, on_resumed: PumpOnEvent, on_done: PumpOnEvent) -> io::Result<Self> {
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let kq = unsafe { OwnedFd::from_raw_fd(raw) };
        if unsafe { libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let add_wake = libc::kevent {
            ident: WAKE_IDENT,
            filter: libc::EVFILT_USER,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        if unsafe { libc::kevent(kq.as_raw_fd(), &add_wake, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let shared = Arc::new(Shared { kq, cmds: Mutex::new(Vec::new()) });
        let worker_shared = shared.clone();
        let worker = std::thread::Builder::new().name("pty-pump".into()).spawn(move || {
            run(worker_shared, turn, &*on_data, &*on_resumed, &*on_done);
        })?;
        Ok(Self { shared, worker: Some(worker) })
    }

    pub fn waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let shared = self.shared.clone();
        Arc::new(move || shared.trigger())
    }

    pub fn add(&self, id: u32, serial: u64, pty: &Pty) -> io::Result<()> {
        let file = pty.raw_master_clone()?;
        self.shared.cmds.lock().unwrap_or_else(|p| p.into_inner()).push(Cmd::Add { id, serial, file });
        self.shared.trigger();
        Ok(())
    }

    pub fn remove(&self, id: u32, serial: u64) {
        self.shared.cmds.lock().unwrap_or_else(|p| p.into_inner()).push(Cmd::Remove { id, serial });
        self.shared.trigger();
    }
}

impl Drop for PtyPump {
    fn drop(&mut self) {
        self.shared.cmds.lock().unwrap_or_else(|p| p.into_inner()).push(Cmd::Shutdown);
        self.shared.trigger();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn kevent_ctl(kq: RawFd, fd: RawFd, flags: u16) -> io::Result<()> {
    let change = libc::kevent {
        ident: fd as usize,
        filter: libc::EVFILT_READ,
        flags,
        fflags: 0,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    if unsafe { libc::kevent(kq, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn remove_entry(kq: RawFd, entries: &mut HashMap<RawFd, Entry>, fd: RawFd, on_done: &(dyn Fn(u32, u64) + Send + Sync)) {
    let _ = kevent_ctl(kq, fd, libc::EV_DELETE);
    if let Some(entry) = entries.remove(&fd) {
        drop(entry.file);
        on_done(entry.id, entry.serial);
    }
}

fn run(
    shared: Arc<Shared>,
    turn: usize,
    on_data: &(dyn Fn(u32, u64, &[u8]) -> PumpFlow + Send + Sync),
    on_resumed: &(dyn Fn(u32, u64) + Send + Sync),
    on_done: &(dyn Fn(u32, u64) + Send + Sync),
) {
    let kq = shared.kq.as_raw_fd();
    let mut entries: HashMap<RawFd, Entry> = HashMap::new();
    let mut events = vec![unsafe { std::mem::zeroed::<libc::kevent>() }; 64];
    let mut buf = vec![0u8; turn];
    loop {
        let cmds = std::mem::take(&mut *shared.cmds.lock().unwrap_or_else(|p| p.into_inner()));
        for cmd in cmds {
            match cmd {
                Cmd::Add { id, serial, file } => {
                    let fd = file.as_raw_fd();
                    if kevent_ctl(kq, fd, libc::EV_ADD).is_err() {
                        on_done(id, serial);
                        continue;
                    }
                    entries.insert(fd, Entry { id, serial, file, paused: None });
                }
                Cmd::Remove { id, serial } => {
                    let target = entries.iter().find(|(_, e)| e.id == id && e.serial == serial).map(|(&fd, _)| fd);
                    if let Some(fd) = target {
                        remove_entry(kq, &mut entries, fd, on_done);
                    }
                }
                Cmd::Shutdown => return,
            }
        }
        let resumed: Vec<RawFd> = entries
            .iter()
            .filter(|(_, e)| e.paused.as_ref().is_some_and(|r| !r.is_paused()))
            .map(|(&fd, _)| fd)
            .collect();
        for fd in resumed {
            if let Some(entry) = entries.get_mut(&fd) {
                entry.paused = None;
                on_resumed(entry.id, entry.serial);
                let _ = kevent_ctl(kq, fd, libc::EV_ENABLE);
            }
        }
        let n =
            unsafe { libc::kevent(kq, std::ptr::null(), 0, events.as_mut_ptr(), events.len() as _, std::ptr::null()) };
        if n < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        for ev in &events[..n as usize] {
            if ev.filter == libc::EVFILT_USER && ev.ident == WAKE_IDENT {
                continue;
            }
            if ev.filter != libc::EVFILT_READ {
                continue;
            }
            let fd = ev.ident as RawFd;
            let Some(entry) = entries.get_mut(&fd) else { continue };
            if entry.paused.is_some() {
                continue;
            }
            let (id, serial) = (entry.id, entry.serial);
            // Always try reading before honoring EV_EOF so buffered bytes drain first.
            match entry.file.read(&mut buf) {
                Ok(0) => {
                    remove_entry(kq, &mut entries, fd, on_done);
                }
                Ok(read) => match on_data(id, serial, &buf[..read]) {
                    PumpFlow::Continue => {}
                    PumpFlow::Pause(resume) => {
                        if let Some(entry) = entries.get_mut(&fd) {
                            let _ = kevent_ctl(kq, fd, libc::EV_DISABLE);
                            if !resume.is_paused() {
                                on_resumed(id, serial);
                                let _ = kevent_ctl(kq, fd, libc::EV_ENABLE);
                            } else {
                                entry.paused = Some(resume);
                            }
                        }
                    }
                    PumpFlow::Stop => {
                        let _ = kevent_ctl(kq, fd, libc::EV_DELETE);
                        entries.remove(&fd);
                    }
                },
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => {
                    if (ev.flags & libc::EV_EOF) != 0 {
                        remove_entry(kq, &mut entries, fd, on_done);
                    }
                }
                Err(_) => {
                    remove_entry(kq, &mut entries, fd, on_done);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    struct FlagResume(Arc<AtomicBool>);
    impl PumpResume for FlagResume {
        fn is_paused(&self) -> bool {
            self.0.load(Ordering::Acquire)
        }
        fn wait(&self) {}
    }

    #[test]
    fn drains_output_before_eof() {
        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let pump = PtyPump::new(
            16 * 1024,
            Arc::new(move |id, _serial, bytes| {
                tx.send((id, bytes.to_vec())).unwrap();
                PumpFlow::Continue
            }),
            Arc::new(|_, _| {}),
            Arc::new(move |id, _| {
                let _ = done_tx.send(id);
            }),
        )
        .unwrap();
        let env = BTreeMap::new();
        let (pty, mut child) =
            super::super::spawn_pty(&["sh".into(), "-c".into(), "printf drained-ok".into()], &env, "/tmp", 80, 24)
                .unwrap();
        pump.add(1, 1, &pty).unwrap();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        let mut got = Vec::new();
        while let Ok((id, bytes)) = rx.try_recv() {
            assert_eq!(id, 1);
            got.extend(bytes);
        }
        assert_eq!(got, b"drained-ok");
        let _ = child.wait();
    }

    #[test]
    fn pause_holds_only_one_pty_until_woken() {
        let paused = Arc::new(AtomicBool::new(true));
        let paused_cb = paused.clone();
        let (tx, rx) = mpsc::channel();
        let (resumed_tx, resumed_rx) = mpsc::channel();
        let pump = PtyPump::new(
            16 * 1024,
            Arc::new(move |id, _serial, bytes| {
                tx.send((id, bytes.to_vec())).unwrap();
                if id == 1 && paused_cb.load(Ordering::Acquire) {
                    PumpFlow::Pause(Box::new(FlagResume(paused_cb.clone())))
                } else {
                    PumpFlow::Continue
                }
            }),
            Arc::new(move |id, _| {
                let _ = resumed_tx.send(id);
            }),
            Arc::new(|_, _| {}),
        )
        .unwrap();
        let env = BTreeMap::new();
        let (pty1, mut c1) = super::super::spawn_pty(
            &["sh".into(), "-c".into(), "printf A; sleep 0.1; printf B".into()],
            &env,
            "/tmp",
            80,
            24,
        )
        .unwrap();
        let (pty2, mut c2) = super::super::spawn_pty(
            &["sh".into(), "-c".into(), "sleep 0.05; printf SIBLING".into()],
            &env,
            "/tmp",
            80,
            24,
        )
        .unwrap();
        pump.add(1, 1, &pty1).unwrap();
        pump.add(2, 2, &pty2).unwrap();
        let mut sib = Vec::new();
        let mut saw_a = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while sib != b"SIBLING" || !saw_a {
            let (id, bytes) = rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).unwrap();
            if id == 1 {
                assert!(!saw_a, "pty 1 must stay paused until woken");
                assert_eq!(bytes, b"A");
                saw_a = true;
            } else {
                sib.extend(bytes);
            }
        }
        paused.store(false, Ordering::Release);
        (pump.waker())();
        assert_eq!(resumed_rx.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        let mut tail = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while tail != b"B" {
            let (id, bytes) = rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).unwrap();
            assert_eq!(id, 1);
            tail.extend(bytes);
        }
        let _ = c1.wait();
        let _ = c2.wait();
    }

    #[test]
    fn explicit_remove_triggers_on_done() {
        let (done_tx, done_rx) = mpsc::channel();
        let pump = PtyPump::new(
            16 * 1024,
            Arc::new(|_, _, _| PumpFlow::Continue),
            Arc::new(|_, _| {}),
            Arc::new(move |id, serial| {
                let _ = done_tx.send((id, serial));
            }),
        )
        .unwrap();
        let env = BTreeMap::new();
        let (pty, mut child) = super::super::spawn_pty(&["sleep".into(), "30".into()], &env, "/tmp", 80, 24).unwrap();
        pump.add(7, 42, &pty).unwrap();
        pump.remove(7, 42);
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap(), (7, 42));
        let _ = child.kill();
        let _ = child.wait();
    }
}
