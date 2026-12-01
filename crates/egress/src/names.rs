use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

const LOOPBACK_NAME: &[u8] = b"localhost";
const LOOPBACK_SUFFIX: &[u8] = b".localhost";
const ROOT_DOT: u8 = b'.';

pub(crate) fn is_loopback_name(host: &str) -> bool {
    let host = host.as_bytes();
    let host = host.strip_suffix(&[ROOT_DOT]).unwrap_or(host);
    host.eq_ignore_ascii_case(LOOPBACK_NAME)
        || host
            .len()
            .checked_sub(LOOPBACK_SUFFIX.len())
            .filter(|start| *start > 0)
            .is_some_and(|start| host[start..].eq_ignore_ascii_case(LOOPBACK_SUFFIX))
}

pub(crate) async fn lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    if is_loopback_name(host) {
        return Ok(vec![
            SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
        ]);
    }
    Ok(tokio::net::lookup_host((host, port)).await?.collect())
}
