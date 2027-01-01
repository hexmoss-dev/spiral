use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use crate::error::{VfsError, VfsResult};

pub fn order_fallback_addrs(ips: &[IpAddr], port: u16) -> Vec<SocketAddr> {
    let mut ordered = Vec::with_capacity(ips.len());
    for ip in ips
        .iter()
        .copied()
        .filter(IpAddr::is_ipv4)
        .chain(ips.iter().copied().filter(IpAddr::is_ipv6))
    {
        let addr = SocketAddr::new(ip, port);
        if !ordered.contains(&addr) {
            ordered.push(addr);
        }
    }
    ordered
}

pub async fn resolve_host_addrs(
    host: &str,
    port: u16,
    fallback_ips: &[IpAddr],
    timeout: Duration,
) -> VfsResult<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    let lookup = tokio::time::timeout(timeout, tokio::net::lookup_host((host, port))).await;
    match lookup {
        Ok(Ok(iter)) => {
            let resolved: Vec<SocketAddr> = iter.collect();
            if !resolved.is_empty() {
                return Ok(resolved);
            }
            if !fallback_ips.is_empty() {
                return Ok(order_fallback_addrs(fallback_ips, port));
            }
            Err(VfsError::Io(format!(
                "host {host} resolved to no addresses"
            )))
        }
        Ok(Err(err)) => {
            if !fallback_ips.is_empty() {
                return Ok(order_fallback_addrs(fallback_ips, port));
            }
            Err(VfsError::from_io(&err))
        }
        Err(_) => {
            if !fallback_ips.is_empty() {
                return Ok(order_fallback_addrs(fallback_ips, port));
            }
            Err(VfsError::TimedOut)
        }
    }
}

pub fn resolve_host_addrs_blocking(
    host: &str,
    port: u16,
    fallback_ips: &[IpAddr],
) -> io::Result<Vec<SocketAddr>> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, port)]);
    }
    match (host, port).to_socket_addrs() {
        Ok(iter) => {
            let resolved: Vec<SocketAddr> = iter.collect();
            if !resolved.is_empty() {
                return Ok(resolved);
            }
            if !fallback_ips.is_empty() {
                return Ok(order_fallback_addrs(fallback_ips, port));
            }
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("host {host} resolved to no addresses"),
            ))
        }
        Err(err) => {
            if !fallback_ips.is_empty() {
                return Ok(order_fallback_addrs(fallback_ips, port));
            }
            Err(err)
        }
    }
}
