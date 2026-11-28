use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use btls::ssl::{SslConnector, SslMethod, SslVersion};
use btls::x509::X509;
use btls::x509::store::X509StoreBuilder;
use crabby_config::{tls, usenet};
use tokio::net::{TcpStream, lookup_host};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tokio_btls::SslStream;

pub type NewsStream = SslStream<TcpStream>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const ATTEMPT_DELAY: Duration = Duration::from_millis(250);

static CONNECTOR: LazyLock<Result<SslConnector, String>> = LazyLock::new(connector);

fn connector() -> Result<SslConnector, String> {
    let mut roots = X509StoreBuilder::new().map_err(|error| error.to_string())?;
    for der in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        let certificate = X509::from_der(der.as_ref()).map_err(|error| error.to_string())?;
        roots
            .add_cert(certificate)
            .map_err(|error| error.to_string())?;
    }
    for root in tls::EXTRA_ROOTS {
        let certificate = X509::from_pem(root.as_bytes()).map_err(|error| error.to_string())?;
        roots
            .add_cert(certificate)
            .map_err(|error| error.to_string())?;
    }
    let mut builder = SslConnector::builder(SslMethod::tls()).map_err(|error| error.to_string())?;
    builder
        .set_min_proto_version(Some(SslVersion::TLS1_2))
        .map_err(|error| error.to_string())?;
    builder
        .set_verify_cert_store(roots.build())
        .map_err(|error| error.to_string())?;
    Ok(builder.build())
}

pub fn check_roots() -> Result<(), crate::Error> {
    CONNECTOR.as_ref().map(|_| ()).map_err(|error| {
        crate::Error::Build(format!("an extra TLS root cannot be used: {error}"))
    })?;
    crate::client::roots()
}

pub fn interleave(addresses: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let Some(first) = addresses.first().copied() else {
        return addresses;
    };
    let (mut preferred, mut other): (Vec<_>, Vec<_>) = addresses
        .into_iter()
        .partition(|address| address.is_ipv6() == first.is_ipv6());
    preferred.reverse();
    other.reverse();
    let mut ordered = Vec::with_capacity(preferred.len() + other.len());
    loop {
        match (preferred.pop(), other.pop()) {
            (None, None) => return ordered,
            (first, second) => ordered.extend(first.into_iter().chain(second)),
        }
    }
}

async fn tcp(host: &str, port: u16) -> io::Result<TcpStream> {
    let addresses = interleave(lookup_host((host, port)).await?.collect());
    let mut pending = addresses.into_iter();
    let mut attempts = JoinSet::new();
    let mut last_error = io::Error::from(io::ErrorKind::NotFound);
    loop {
        if let Some(address) = pending.next() {
            attempts.spawn(TcpStream::connect(address));
        }
        if attempts.is_empty() {
            return Err(last_error);
        }
        tokio::select! {
            Some(finished) = attempts.join_next() => match finished {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(error)) => last_error = error,
                Err(_) => {}
            },
            () = sleep(ATTEMPT_DELAY), if pending.len() > 0 => {}
        }
    }
}

pub async fn news_server() -> io::Result<NewsStream> {
    let connector = CONNECTOR
        .as_ref()
        .map_err(|problem| io::Error::other(problem.clone()))?;
    let tcp = timeout(CONNECT_TIMEOUT, tcp(usenet::NNTP_HOST, usenet::NNTP_PORT))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    tcp.set_nodelay(true)?;
    let ssl = connector
        .configure()
        .and_then(|configuration| configuration.into_ssl(usenet::NNTP_HOST))
        .map_err(io::Error::other)?;
    let mut stream = SslStream::new(ssl, tcp).map_err(io::Error::other)?;
    timeout(CONNECT_TIMEOUT, Pin::new(&mut stream).connect())
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
        .map_err(io::Error::other)?;
    Ok(stream)
}
