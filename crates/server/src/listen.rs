use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::{Bytes, HttpBody};
use crabby_config::timeouts;
use hyper::body::{Frame, Incoming, SizeHint};
use hyper::server::conn::http1;
use hyper::service::Service as _;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, Sleep};

use crate::listeners::{Accepted, Listeners};

const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

type BoxError = Box<dyn std::error::Error + Send + Sync>;

pub struct Limits {
    pub connections: usize,
    pub header: Duration,
    pub body: Duration,
    pub write_stall: Duration,
}

pub const LIMITS: Limits = Limits {
    connections: crabby_config::MAX_CONNECTIONS,
    header: timeouts::HEADER,
    body: timeouts::BODY,
    write_stall: timeouts::WRITE_STALL,
};

struct Timed {
    body: Incoming,
    limit: Duration,
    deadline: Option<Pin<Box<Sleep>>>,
}

impl HttpBody for Timed {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        if let Poll::Ready(frame) = Pin::new(&mut this.body).poll_frame(context) {
            return Poll::Ready(frame.map(|frame| frame.map_err(BoxError::from)));
        }
        let limit = this.limit;
        let deadline = this
            .deadline
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        match deadline.as_mut().poll(context) {
            Poll::Ready(()) => Poll::Ready(Some(Err(BoxError::from(io::Error::new(
                io::ErrorKind::TimedOut,
                "the request body is too slow",
            ))))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

pub fn body_status(error: &axum::Error) -> axum::http::StatusCode {
    let chain = || {
        std::iter::successors(
            Some(error as &(dyn std::error::Error + 'static)),
            |current| current.source(),
        )
    };
    if chain().any(|current| {
        current
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut)
    }) {
        axum::http::StatusCode::REQUEST_TIMEOUT
    } else if chain().any(|current| current.downcast_ref::<hyper::Error>().is_some()) {
        axum::http::StatusCode::BAD_REQUEST
    } else {
        axum::http::StatusCode::PAYLOAD_TOO_LARGE
    }
}

pub struct LimitedBody<const LIMIT: usize>(pub Bytes);

impl<S: Send + Sync, const LIMIT: usize> axum::extract::FromRequest<S> for LimitedBody<LIMIT> {
    type Rejection = axum::http::StatusCode;

    async fn from_request(request: axum::extract::Request, _: &S) -> Result<Self, Self::Rejection> {
        axum::body::to_bytes(request.into_body(), LIMIT)
            .await
            .map(Self)
            .map_err(|error| body_status(&error))
    }
}

fn dropped(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
    )
}

struct Watched<S> {
    stream: S,
    stall: Duration,
    timer: Pin<Box<Sleep>>,
    waiting: bool,
}

impl<S> Watched<S> {
    fn new(stream: S, stall: Duration) -> Self {
        Self {
            stream,
            stall,
            timer: Box::pin(tokio::time::sleep(stall)),
            waiting: false,
        }
    }

    fn written<T>(
        &mut self,
        result: Poll<io::Result<T>>,
        context: &mut Context<'_>,
    ) -> Poll<io::Result<T>> {
        match result {
            Poll::Ready(result) => {
                self.waiting = false;
                Poll::Ready(result)
            }
            Poll::Pending => {
                if !self.waiting {
                    self.waiting = true;
                    self.timer.as_mut().reset(Instant::now() + self.stall);
                }
                match self.timer.as_mut().poll(context) {
                    Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the client reads nothing",
                    ))),
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Watched<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_read(context, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Watched<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.stream).poll_write(context, data);
        this.written(result, context)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.stream).poll_write_vectored(context, data);
        this.written(result, context)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let result = Pin::new(&mut this.stream).poll_flush(context);
        this.written(result, context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(context)
    }
}

async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopping| *stopping).await;
}

async fn connect<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    stream: S,
    router: Router,
    limits: &Limits,
    stop: watch::Receiver<bool>,
) {
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header);
    let service = TowerToHyperService::new(router);
    let body_limit = limits.body;
    let bounded = hyper::service::service_fn(move |request: hyper::Request<Incoming>| {
        service.call(request.map(|body| Timed {
            body,
            limit: body_limit,
            deadline: None,
        }))
    });
    let connection = builder
        .serve_connection(
            TokioIo::new(Watched::new(stream, limits.write_stall)),
            bounded,
        )
        .with_upgrades();
    tokio::pin!(connection);
    tokio::select! {
        _ = connection.as_mut() => {}
        () = stopped(stop) => {
            connection.as_mut().graceful_shutdown();
            let _ = connection.await;
        }
    }
}

pub async fn serve(
    mut listeners: Listeners,
    router: Router,
    limits: &'static Limits,
    stop: watch::Receiver<bool>,
) {
    let permits = Arc::new(Semaphore::new(limits.connections));
    let mut connections = JoinSet::new();
    loop {
        let permit = tokio::select! {
            permit = Arc::clone(&permits).acquire_owned() => permit,
            () = stopped(stop.clone()) => break,
        };
        let Ok(permit) = permit else {
            break;
        };
        let accepted = tokio::select! {
            accepted = listeners.accept() => accepted,
            () = stopped(stop.clone()) => break,
        };
        let accepted = match accepted {
            Ok(accepted) => accepted,
            Err(error) if dropped(&error) => continue,
            Err(error) => {
                eprintln!("{}: a connection cannot be accepted: {error}", crate::NAME);
                tokio::time::sleep(ACCEPT_PAUSE).await;
                continue;
            }
        };
        let router = router.clone();
        let stop = stop.clone();
        match accepted {
            Accepted::Tcp(stream) => {
                let _ = stream.set_nodelay(true);
                connections.spawn(async move {
                    connect(stream, router, limits, stop).await;
                    drop(permit);
                });
            }
            Accepted::Unix(stream) => {
                connections.spawn(async move {
                    connect(stream, router, limits, stop).await;
                    drop(permit);
                });
            }
        }
        while connections.try_join_next().is_some() {}
    }
    drop(listeners);
    while connections.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::listeners::{Listener, bind_unix};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream, UnixStream};

    const TEST_LIMITS: Limits = Limits {
        connections: 1,
        header: Duration::from_millis(500),
        body: Duration::from_millis(200),
        write_stall: Duration::from_millis(200),
    };
    const SMALL_RECEIVE_BUFFER: u32 = 4096;
    const LARGE_BODY_BYTES: usize = 64 * 1024 * 1024;
    const WAIT: Duration = Duration::from_secs(5);

    async fn started(router: Router) -> (std::net::SocketAddr, watch::Sender<bool>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let address = listener.local_addr().expect("an address");
        let (stop, receiver) = watch::channel(false);
        tokio::spawn(serve(
            Listeners::new(vec![Listener::Tcp(listener)]),
            router,
            &TEST_LIMITS,
            receiver,
        ));
        (address, stop)
    }

    fn small() -> Router {
        Router::new().route("/", axum::routing::get(|| async { "ok" }))
    }

    async fn closed(stream: &mut TcpStream) -> bool {
        let mut buffer = [0; 1024];
        loop {
            match tokio::time::timeout(WAIT, stream.read(&mut buffer)).await {
                Ok(Ok(0) | Err(_)) => return true,
                Ok(Ok(_)) => {}
                Err(_) => return false,
            }
        }
    }

    #[tokio::test]
    async fn a_client_that_sends_no_header_is_closed() {
        let (address, _stop) = started(small()).await;
        let mut stream = TcpStream::connect(address).await.expect("a connection");
        stream
            .write_all(b"GET / HTTP/1.1\r\n")
            .await
            .expect("a partial head");
        assert!(closed(&mut stream).await);
    }

    #[tokio::test]
    async fn a_client_that_sends_no_body_is_answered_and_closed() {
        let router = Router::new().route(
            "/",
            axum::routing::post(|body: Bytes| async move { body.len().to_string() }),
        );
        let (address, _stop) = started(router).await;
        let mut stream = TcpStream::connect(address).await.expect("a connection");
        stream
            .write_all(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 1000\r\n\r\n")
            .await
            .expect("a head without the body");
        let mut buffer = [0; 256];
        let read = tokio::time::timeout(WAIT, stream.read(&mut buffer))
            .await
            .expect("an answer in time")
            .expect("an answer");
        assert!(!buffer[..read].starts_with(b"HTTP/1.1 200"));
        assert!(closed(&mut stream).await);
    }

    #[tokio::test]
    async fn a_slow_body_read_by_a_handler_gives_a_request_timeout() {
        const BODY_LIMIT: usize = 4096;
        let router = Router::new().route(
            "/",
            axum::routing::post(|body: axum::body::Body| async move {
                match axum::body::to_bytes(body, BODY_LIMIT).await {
                    Ok(_) => axum::http::StatusCode::OK,
                    Err(error) => body_status(&error),
                }
            }),
        );
        let (address, _stop) = started(router).await;
        let mut stream = TcpStream::connect(address).await.expect("a connection");
        stream
            .write_all(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 1000\r\n\r\nab")
            .await
            .expect("a head and a part of the body");
        let mut buffer = [0; 256];
        let read = tokio::time::timeout(WAIT, stream.read(&mut buffer))
            .await
            .expect("an answer in time")
            .expect("an answer");
        assert!(
            buffer[..read].starts_with(b"HTTP/1.1 408"),
            "{:?}",
            &buffer[..read]
        );
    }

    #[tokio::test]
    async fn a_second_connection_waits_for_a_free_place() {
        let (address, _stop) = started(small()).await;
        let mut first = TcpStream::connect(address).await.expect("a connection");
        first
            .write_all(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n")
            .await
            .expect("a request");
        let mut buffer = [0; 256];
        let read = first.read(&mut buffer).await.expect("an answer");
        assert!(buffer[..read].starts_with(b"HTTP/1.1 200"));
        let mut second = TcpStream::connect(address).await.expect("a connection");
        second
            .write_all(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n")
            .await
            .expect("a request");
        let waited = tokio::time::timeout(TEST_LIMITS.header / 2, second.read(&mut buffer)).await;
        assert!(waited.is_err());
        drop(first);
        let read = tokio::time::timeout(WAIT, second.read(&mut buffer))
            .await
            .expect("an answer in time")
            .expect("an answer");
        assert!(buffer[..read].starts_with(b"HTTP/1.1 200"));
    }

    #[tokio::test]
    async fn a_client_that_reads_nothing_is_closed() {
        let body = Bytes::from(vec![0; LARGE_BODY_BYTES]);
        let router = Router::new().route(
            "/",
            axum::routing::get(move || {
                let body = body.clone();
                async move { body }
            }),
        );
        let (address, _stop) = started(router).await;
        let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
        socket
            .set_recv_buffer_size(SMALL_RECEIVE_BUFFER)
            .expect("a small receive buffer");
        let mut stream = socket.connect(address).await.expect("a connection");
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n")
            .await
            .expect("a request");
        tokio::time::sleep(TEST_LIMITS.write_stall * 3).await;
        let mut received = 0;
        let mut buffer = vec![0; 1024 * 1024];
        loop {
            match tokio::time::timeout(WAIT, stream.read(&mut buffer)).await {
                Ok(Ok(0) | Err(_)) => break,
                Ok(Ok(read)) => received += read,
                Err(_) => panic!("the connection stays open"),
            }
        }
        assert!(received < LARGE_BODY_BYTES);
    }

    async fn answered<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S) -> String {
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
            .await
            .expect("a request");
        let mut answer = String::new();
        tokio::time::timeout(WAIT, stream.read_to_string(&mut answer))
            .await
            .expect("an answer in time")
            .expect("an answer");
        answer
    }

    #[tokio::test]
    async fn tcp_and_unix_listeners_answer_and_a_stale_socket_is_replaced() {
        let path = std::env::temp_dir().join(format!("crabby-listen-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        drop(std::os::unix::net::UnixListener::bind(&path).expect("a stale socket"));
        let unix = bind_unix(&path).await.expect("a Unix listener");
        let mode = std::fs::metadata(&path).expect("the socket").permissions();
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
            0o660
        );
        let busy = bind_unix(&path).await.err().map(|error| error.kind());
        assert_eq!(busy, Some(io::ErrorKind::AddrInUse));
        let tcp = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a TCP listener");
        let address = tcp.local_addr().expect("an address");
        let listeners = Listeners::new(vec![Listener::Tcp(tcp), Listener::Unix(unix)]);
        assert!(listeners.to_string().ends_with(&path.display().to_string()));
        let (stop, receiver) = watch::channel(false);
        let limits = Box::leak(Box::new(Limits {
            connections: 2,
            ..TEST_LIMITS
        }));
        tokio::spawn(serve(listeners, small(), limits, receiver));
        let over_unix = answered(UnixStream::connect(&path).await.expect("a connection")).await;
        assert!(over_unix.ends_with("ok"), "{over_unix}");
        let over_tcp = answered(TcpStream::connect(address).await.expect("a connection")).await;
        assert!(over_tcp.ends_with("ok"), "{over_tcp}");
        stop.send(true).expect("the stop");
        std::fs::remove_file(&path).expect("the removed socket");
    }

    #[tokio::test]
    async fn a_stop_ends_the_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let (stop, receiver) = watch::channel(false);
        let server = tokio::spawn(serve(
            Listeners::new(vec![Listener::Tcp(listener)]),
            small(),
            &TEST_LIMITS,
            receiver,
        ));
        stop.send(true).expect("the stop");
        tokio::time::timeout(WAIT, server)
            .await
            .expect("a stop in time")
            .expect("the server task");
    }

    async fn answer_to(router: Router, request: &[u8]) -> Vec<u8> {
        let (address, _stop) = started(router).await;
        let mut stream = TcpStream::connect(address).await.expect("a connection");
        stream.write_all(request).await.expect("the request");
        let mut buffer = [0; 256];
        let read = tokio::time::timeout(WAIT, stream.read(&mut buffer))
            .await
            .expect("an answer in time")
            .expect("an answer");
        buffer[..read].to_vec()
    }

    fn reading_router(pause: Duration) -> Router {
        const BODY_LIMIT: usize = 4;
        Router::new().route(
            "/",
            axum::routing::post(move |body: axum::body::Body| async move {
                tokio::time::sleep(pause).await;
                match axum::body::to_bytes(body, BODY_LIMIT).await {
                    Ok(_) => axum::http::StatusCode::OK,
                    Err(error) => body_status(&error),
                }
            }),
        )
    }

    #[tokio::test]
    async fn the_body_timer_starts_when_a_handler_first_waits_for_the_body() {
        let late = TEST_LIMITS.body * 2;
        let (address, _stop) = started(reading_router(late)).await;
        let mut stream = TcpStream::connect(address).await.expect("a connection");
        stream
            .write_all(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 2\r\n\r\na")
            .await
            .expect("a head and a part of the body");
        tokio::time::sleep(late + TEST_LIMITS.body / 4).await;
        stream.write_all(b"b").await.expect("the rest of the body");
        let mut buffer = [0; 256];
        let read = tokio::time::timeout(WAIT, stream.read(&mut buffer))
            .await
            .expect("an answer in time")
            .expect("an answer");
        assert!(
            buffer[..read].starts_with(b"HTTP/1.1 200"),
            "{:?}",
            &buffer[..read]
        );
    }

    #[tokio::test]
    async fn a_broken_body_gives_a_bad_request_and_a_large_body_a_payload_error() {
        let broken = answer_to(
            reading_router(Duration::ZERO),
            b"POST / HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
        )
        .await;
        assert!(broken.starts_with(b"HTTP/1.1 400"), "{broken:?}");
        let large = answer_to(
            reading_router(Duration::ZERO),
            b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 8\r\n\r\nabcdefgh",
        )
        .await;
        assert!(large.starts_with(b"HTTP/1.1 413"), "{large:?}");
    }

    struct FailingRead {
        head: &'static [u8],
        sent: bool,
        answer: Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl AsyncRead for FailingRead {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buffer: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.sent {
                return Poll::Ready(Err(io::Error::from(io::ErrorKind::TimedOut)));
            }
            self.sent = true;
            buffer.put_slice(self.head);
            Poll::Ready(Ok(()))
        }
    }

    impl AsyncWrite for FailingRead {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            data: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.answer
                .lock()
                .expect("the answer")
                .extend_from_slice(data);
            Poll::Ready(Ok(data.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn a_transport_timeout_inside_the_body_gives_a_request_timeout() {
        let answer = Arc::default();
        let connection = FailingRead {
            head: b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\n\r\nab",
            sent: false,
            answer: Arc::clone(&answer),
        };
        let _ = tokio::time::timeout(
            WAIT,
            http1::Builder::new().serve_connection(
                TokioIo::new(connection),
                TowerToHyperService::new(reading_router(Duration::ZERO)),
            ),
        )
        .await
        .expect("the connection ends in time");
        let answer = answer.lock().expect("the answer").clone();
        assert!(answer.starts_with(b"HTTP/1.1 408"), "{answer:?}");
    }

    #[tokio::test]
    async fn a_slow_body_for_a_limited_body_extractor_gives_a_request_timeout() {
        const LIMIT: usize = 4096;
        let router = Router::new().route(
            "/",
            axum::routing::post(|LimitedBody(body): LimitedBody<LIMIT>| async move {
                body.len().to_string()
            }),
        );
        let (address, _stop) = started(router).await;
        let mut stream = TcpStream::connect(address).await.expect("a connection");
        stream
            .write_all(b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 1000\r\n\r\nab")
            .await
            .expect("a head and a part of the body");
        let mut buffer = [0; 256];
        let read = tokio::time::timeout(WAIT, stream.read(&mut buffer))
            .await
            .expect("an answer in time")
            .expect("an answer");
        assert!(
            buffer[..read].starts_with(b"HTTP/1.1 408"),
            "{:?}",
            &buffer[..read]
        );
        let large = answer_to(
            Router::new().route(
                "/",
                axum::routing::post(|LimitedBody(body): LimitedBody<4>| async move {
                    body.len().to_string()
                }),
            ),
            b"POST / HTTP/1.1\r\nHost: a\r\nContent-Length: 8\r\n\r\nabcdefgh",
        )
        .await;
        assert!(large.starts_with(b"HTTP/1.1 413"), "{large:?}");
    }
}
