//! Unix local IPC: `AF_UNIX` sockets by default, with automatic loopback TCP
//! fallback when the environment blocks `AF_UNIX` (`EPERM`/`EACCES`/`EAFNOSUPPORT`).

use super::tcp;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;

/// A connection to a core or a holder (blocking).
pub enum Stream {
    Unix(std::os::unix::net::UnixStream),
    Tcp(std::net::TcpStream),
}

impl Stream {
    pub fn try_clone(&self) -> io::Result<Self> {
        match self {
            Self::Unix(s) => s.try_clone().map(Self::Unix),
            Self::Tcp(s) => s.try_clone().map(Self::Tcp),
        }
    }

    pub fn shutdown(&self, how: std::net::Shutdown) -> io::Result<()> {
        match self {
            Self::Unix(s) => s.shutdown(how),
            Self::Tcp(s) => s.shutdown(how),
        }
    }

    pub fn set_read_timeout(&self, dur: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Self::Unix(s) => s.set_read_timeout(dur),
            Self::Tcp(s) => s.set_read_timeout(dur),
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn set_write_timeout(&self, dur: Option<std::time::Duration>) -> io::Result<()> {
        match self {
            Self::Unix(s) => s.set_write_timeout(dur),
            Self::Tcp(s) => s.set_write_timeout(dur),
        }
    }

    /// Unix sockets can probe peer read-close after `SHUT_WR`; TCP cannot.
    pub fn supports_half_close(&self) -> bool {
        matches!(self, Self::Unix(_))
    }

    #[cfg(test)]
    pub fn pair() -> io::Result<(Self, Self)> {
        let (a, b) = std::os::unix::net::UnixStream::pair()?;
        Ok((Self::Unix(a), Self::Unix(b)))
    }
}

impl Read for &Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => (&*s).read(buf),
            Stream::Tcp(s) => (&*s).read(buf),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buf)
    }
}

impl Write for &Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => (&*s).write(buf),
            Stream::Tcp(s) => (&*s).write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Unix(s) => (&*s).flush(),
            Stream::Tcp(s) => (&*s).flush(),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        (&*self).write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self).flush()
    }
}

enum ListenerInner {
    Unix(std::os::unix::net::UnixListener),
    Tcp(tcp::SyncTcpListener),
}

pub struct Listener(ListenerInner);

impl Listener {
    pub fn incoming(&self) -> impl Iterator<Item = io::Result<Stream>> + '_ {
        std::iter::from_fn(move || {
            Some(match &self.0 {
                ListenerInner::Unix(l) => l.accept().map(|(s, _)| Stream::Unix(s)),
                ListenerInner::Tcp(l) => l.accept().map(Stream::Tcp),
            })
        })
    }
}

pub fn connect(path: &Path) -> io::Result<Stream> {
    if tcp::is_tcp_endpoint(path)? {
        return tcp::connect(path).map(Stream::Tcp);
    }
    std::os::unix::net::UnixStream::connect(path).map(Stream::Unix)
}

fn fallback_error(unix_err: io::Error, tcp_err: io::Error) -> io::Error {
    io::Error::new(unix_err.kind(), format!("{unix_err}; loopback TCP fallback failed: {tcp_err}"))
}

pub fn listen(path: &Path) -> io::Result<Listener> {
    if tcp::force_tcp() {
        return tcp::SyncTcpListener::bind(path).map(|l| Listener(ListenerInner::Tcp(l)));
    }
    match std::os::unix::net::UnixListener::bind(path) {
        Ok(l) => Ok(Listener(ListenerInner::Unix(l))),
        Err(err) if tcp::should_fallback(&err) => tcp::SyncTcpListener::bind(path)
            .map(|l| Listener(ListenerInner::Tcp(l)))
            .map_err(|tcp_err| fallback_error(err, tcp_err)),
        Err(err) => Err(err),
    }
}

pub enum AsyncRead {
    Unix(tokio::net::unix::OwnedReadHalf),
    Tcp(tokio::net::tcp::OwnedReadHalf),
}

impl tokio::io::AsyncRead for AsyncRead {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            Self::Tcp(s) => std::pin::Pin::new(s).poll_read(cx, buf),
        }
    }
}

pub enum AsyncWrite {
    Unix(tokio::net::unix::OwnedWriteHalf),
    Tcp(tokio::net::tcp::OwnedWriteHalf),
}

impl tokio::io::AsyncWrite for AsyncWrite {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Unix(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            Self::Tcp(s) => std::pin::Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(s) => std::pin::Pin::new(s).poll_flush(cx),
            Self::Tcp(s) => std::pin::Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Unix(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            Self::Tcp(s) => std::pin::Pin::new(s).poll_shutdown(cx),
        }
    }
}

fn peer_write_closed(fd: std::os::fd::RawFd) -> bool {
    let result = unsafe { libc::send(fd, std::ptr::null(), 0, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
    result < 0
        && matches!(io::Error::last_os_error().raw_os_error(), Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN))
}

#[cfg(target_os = "macos")]
async fn wait_reply_closed_kqueue(fd: std::os::fd::RawFd) -> io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use tokio::io::unix::AsyncFd;

    let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    let kq = {
        let raw = unsafe { libc::kqueue() };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let kq = unsafe { OwnedFd::from_raw_fd(raw) };
        if unsafe { libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0
            || unsafe { libc::fcntl(kq.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        let change = libc::kevent {
            ident: fd as usize,
            filter: libc::EVFILT_WRITE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
        let n = unsafe { libc::kevent(kq.as_raw_fd(), &change, 1, &mut ev, 1, &zero) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if n > 0 && (ev.flags & (libc::EV_EOF | libc::EV_ERROR)) != 0 {
            return Ok(());
        }
        kq
    };
    // SAFETY: `kq` is a freshly created `OwnedFd` exclusively owned by this `AsyncFd`.
    let async_kq = unsafe { AsyncFd::register_with_interest(kq, tokio::io::Interest::READABLE) }?;
    loop {
        if peer_write_closed(fd) {
            return Ok(());
        }
        let mut guard = async_kq.readable().await?;
        let eof = {
            let mut eof = false;
            loop {
                let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
                let n = unsafe { libc::kevent(async_kq.get_ref().as_raw_fd(), std::ptr::null(), 0, &mut ev, 1, &zero) };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(err);
                }
                if n == 0 {
                    break;
                }
                if (ev.flags & (libc::EV_EOF | libc::EV_ERROR)) != 0 {
                    eof = true;
                    break;
                }
            }
            eof
        };
        if eof {
            return Ok(());
        }
        guard.clear_ready();
    }
}

/// Read EOF can be a caller's SHUT_WR on Unix sockets: probe the reply side without sending bytes.
/// On loopback TCP, a 0-byte send cannot detect peer close, so read EOF means disconnect.
pub async fn reply_closed(read: &AsyncRead) {
    let AsyncRead::Unix(read) = read else {
        return;
    };
    let fd = read.as_ref().as_raw_fd();
    if peer_write_closed(fd) {
        return;
    }
    #[cfg(target_os = "macos")]
    if wait_reply_closed_kqueue(fd).await.is_ok() {
        return;
    }
    loop {
        if peer_write_closed(fd) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

enum BoundListenerInner {
    Unix(std::os::unix::net::UnixListener),
    Tcp(tcp::BoundTcp),
}

pub struct BoundListener(BoundListenerInner);

enum AsyncListenerInner {
    Unix(tokio::net::UnixListener),
    Tcp(tcp::AsyncTcpListener),
}

/// The core's socket for clients.
pub struct AsyncListener(AsyncListenerInner);

impl AsyncListener {
    /// Bind before the runtime runs (the core binds, then adopts, then serves).
    pub fn bind(path: &Path) -> io::Result<BoundListener> {
        if tcp::force_tcp() {
            return tcp::bind(path, true).map(|l| BoundListener(BoundListenerInner::Tcp(l)));
        }
        let _ = std::fs::remove_file(path);
        match std::os::unix::net::UnixListener::bind(path) {
            Ok(listener) => {
                listener.set_nonblocking(true)?;
                Ok(BoundListener(BoundListenerInner::Unix(listener)))
            }
            Err(err) if tcp::should_fallback(&err) => tcp::bind(path, true)
                .map(|l| BoundListener(BoundListenerInner::Tcp(l)))
                .map_err(|tcp_err| fallback_error(err, tcp_err)),
            Err(err) => Err(err),
        }
    }

    pub fn serve(bound: BoundListener) -> io::Result<AsyncListener> {
        match bound.0 {
            BoundListenerInner::Unix(l) => {
                Ok(AsyncListener(AsyncListenerInner::Unix(tokio::net::UnixListener::from_std(l)?)))
            }
            BoundListenerInner::Tcp(l) => Ok(AsyncListener(AsyncListenerInner::Tcp(tcp::AsyncTcpListener::serve(l)?))),
        }
    }

    pub async fn accept(&mut self) -> io::Result<(AsyncRead, AsyncWrite)> {
        match &mut self.0 {
            AsyncListenerInner::Unix(l) => {
                let (stream, _) = l.accept().await?;
                let (r, w) = stream.into_split();
                Ok((AsyncRead::Unix(r), AsyncWrite::Unix(w)))
            }
            AsyncListenerInner::Tcp(l) => {
                let (r, w) = l.accept().await?;
                Ok((AsyncRead::Tcp(r), AsyncWrite::Tcp(w)))
            }
        }
    }
}

pub fn remove_endpoint(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reply_closed_waits_for_peer_close_after_half_close() {
        let (a, b) = tokio::net::UnixStream::pair().unwrap();
        let (read_a, _write_a) = a.into_split();
        let (_read_b, mut write_b) = b.into_split();
        tokio::io::AsyncWriteExt::shutdown(&mut write_b).await.unwrap();
        let read = AsyncRead::Unix(read_a);
        let closed = reply_closed(&read);
        tokio::pin!(closed);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(40), &mut closed).await.is_err());
        let start = std::time::Instant::now();
        drop((_read_b, write_b));
        tokio::time::timeout(std::time::Duration::from_secs(1), &mut closed).await.unwrap();
        assert!(start.elapsed() < std::time::Duration::from_millis(100), "closed in {:?}", start.elapsed());
    }
}
