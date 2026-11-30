use std::fmt;
use std::fs::{self, Permissions};
use std::future::poll_fn;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;
use std::task::{Context, Poll};

use crabby_config::Listen;
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};

const SOCKET_MODE: u32 = 0o660;

pub enum Passed {
    Tcp(std::net::TcpListener),
    Unix(std::os::unix::net::UnixListener),
}

pub fn passed() -> io::Result<Vec<Passed>> {
    let mut sockets = listenfd::ListenFd::from_env();
    (0..sockets.len())
        .map(|index| {
            if let Ok(Some(listener)) = sockets.take_tcp_listener(index) {
                return Ok(Passed::Tcp(listener));
            }
            let unix = sockets.take_unix_listener(index).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("the socket from systemd is not a TCP or Unix stream socket: {error}"),
                )
            })?;
            unix.map(Passed::Unix)
                .ok_or_else(|| io::Error::other("the socket from systemd was used before"))
        })
        .collect()
}

pub enum Listener {
    Tcp(TcpListener),
    Unix(UnixListener),
}

pub enum Accepted {
    Tcp(TcpStream),
    Unix(UnixStream),
}

fn at_path(error: io::Error, path: &Path) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

pub async fn bind_unix(path: &Path) -> io::Result<UnixListener> {
    bind_unix_at(path)
        .await
        .map_err(|error| at_path(error, path))
}

async fn bind_unix_at(path: &Path) -> io::Result<UnixListener> {
    let found = fs::symlink_metadata(path).is_ok_and(|file| file.file_type().is_socket());
    if found {
        match UnixStream::connect(path).await {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "a server listens on the socket already",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {
                fs::remove_file(path)?;
            }
            Err(error) => return Err(error),
        }
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, Permissions::from_mode(SOCKET_MODE))?;
    Ok(listener)
}

impl Listener {
    fn adopted(passed: Passed) -> io::Result<Self> {
        match passed {
            Passed::Tcp(listener) => {
                listener.set_nonblocking(true)?;
                Ok(Self::Tcp(TcpListener::from_std(listener)?))
            }
            Passed::Unix(listener) => {
                listener.set_nonblocking(true)?;
                Ok(Self::Unix(UnixListener::from_std(listener)?))
            }
        }
    }

    pub async fn bind(listen: Listen) -> io::Result<Self> {
        match listen {
            Listen::Tcp(address) => Ok(Self::Tcp(TcpListener::bind(address).await?)),
            Listen::Unix(path) => Ok(Self::Unix(bind_unix(Path::new(path)).await?)),
        }
    }

    fn poll_accept(&self, context: &mut Context<'_>) -> Poll<io::Result<Accepted>> {
        match self {
            Self::Tcp(listener) => listener
                .poll_accept(context)
                .map_ok(|(stream, _)| Accepted::Tcp(stream)),
            Self::Unix(listener) => listener
                .poll_accept(context)
                .map_ok(|(stream, _)| Accepted::Unix(stream)),
        }
    }
}

impl fmt::Display for Listener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp(listener) => match listener.local_addr() {
                Ok(address) => write!(formatter, "{address}"),
                Err(_) => write!(formatter, "a TCP socket"),
            },
            Self::Unix(listener) => {
                let address = listener.local_addr().ok();
                match address.as_ref().and_then(|address| address.as_pathname()) {
                    Some(path) => write!(formatter, "{}", path.display()),
                    None => write!(formatter, "a Unix socket"),
                }
            }
        }
    }
}

pub struct Listeners {
    listeners: Vec<Listener>,
    next: usize,
}

impl Listeners {
    pub fn new(listeners: Vec<Listener>) -> Self {
        Self { listeners, next: 0 }
    }

    pub async fn open(passed: Vec<Passed>, listen: Listen) -> io::Result<Self> {
        if passed.is_empty() {
            return Ok(Self::new(vec![Listener::bind(listen).await?]));
        }
        let adopted = passed
            .into_iter()
            .map(Listener::adopted)
            .collect::<io::Result<_>>()?;
        Ok(Self::new(adopted))
    }

    pub async fn accept(&mut self) -> io::Result<Accepted> {
        poll_fn(|context| {
            let count = self.listeners.len();
            for offset in 0..count {
                let index = (self.next + offset) % count;
                if let Poll::Ready(accepted) = self.listeners[index].poll_accept(context) {
                    self.next = (index + 1) % count;
                    return Poll::Ready(accepted);
                }
            }
            Poll::Pending
        })
        .await
    }
}

impl fmt::Display for Listeners {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, listener) in self.listeners.iter().enumerate() {
            if index > 0 {
                write!(formatter, ", ")?;
            }
            write!(formatter, "{listener}")?;
        }
        Ok(())
    }
}
