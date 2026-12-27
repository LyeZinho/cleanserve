use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};

/// Returns true if `port` is free on both loopback addresses of `localhost`.
///
/// Browsers may try `::1` before `127.0.0.1`, so a process listening only on `[::1]:port`
/// would receive the requests meant for a server bound to `127.0.0.1:port`.
pub fn is_port_available(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() && !is_taken_on_ipv6(port)
}

/// Other bind errors mean there is no IPv6 loopback, so nothing can be reached through it.
fn is_taken_on_ipv6(port: u16) -> bool {
    matches!(
        TcpListener::bind((Ipv6Addr::LOCALHOST, port)),
        // Windows reports exclusively held ports as "permission denied".
        Err(e) if matches!(e.kind(), ErrorKind::AddrInUse | ErrorKind::PermissionDenied)
    )
}

/// First free port in `[preferred, preferred + max_attempts)`.
pub fn find_available_port(preferred: u16, max_attempts: u16) -> Option<u16> {
    for offset in 0..max_attempts {
        let port = preferred.saturating_add(offset);
        if port == 0 || port > 65534 {
            break;
        }
        if is_port_available(port) {
            return Some(port);
        }
    }
    None
}

/// Pick HTTP + HMR ports. When `needs_hmr`, `hmr` is `main + 1` and both must be free.
pub fn find_server_ports(preferred: u16, needs_hmr: bool) -> Option<(u16, u16)> {
    const SCAN: u16 = 128;
    for offset in 0..SCAN {
        let main = preferred.saturating_add(offset);
        if main == 0 || main > 65533 {
            break;
        }
        if !is_port_available(main) {
            continue;
        }
        let hmr = main + 1;
        if needs_hmr && !is_port_available(hmr) {
            continue;
        }
        return Some((main, hmr));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn find_server_ports_skips_blocked_main() {
        let blocker = TcpListener::bind(("127.0.0.1", 18080)).unwrap();
        let (main, hmr) = find_server_ports(18080, true).expect("should find alternate ports");
        assert_ne!(main, 18080);
        assert_eq!(hmr, main + 1);
        drop(blocker);
    }

    /// A port taken on `[::1]` only; `None` when the machine has no IPv6 loopback.
    fn occupy_ipv6_only() -> Option<(TcpListener, u16)> {
        TcpListener::bind("[::1]:0").ok()?;
        (0..50).find_map(|_| {
            let blocker = TcpListener::bind("[::1]:0").ok()?;
            let port = blocker.local_addr().ok()?.port();
            TcpListener::bind(("127.0.0.1", port)).ok()?;
            Some((blocker, port))
        })
    }

    #[test]
    fn port_taken_only_on_ipv6_localhost_is_not_available() {
        let Some((_blocker, busy)) = occupy_ipv6_only() else {
            return;
        };
        assert!(!is_port_available(busy));
        assert_ne!(find_available_port(busy, 16), Some(busy));
    }

    #[test]
    fn find_server_ports_skips_hmr_port_taken_on_ipv6_localhost() {
        let Some((_blocker, busy)) = occupy_ipv6_only() else {
            return;
        };
        let (main, hmr) = find_server_ports(busy - 1, true).expect("should find alternate ports");
        assert_ne!(main, busy);
        assert_ne!(hmr, busy);
    }
}
