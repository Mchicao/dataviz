use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use dataviz_service_connectors::{
    DnsResolver, TransportError, build_pinned_client, check_ip_ssrf, is_globally_routable,
    validate_and_resolve_pinned, validate_https_origin,
};

struct MockDns {
    calls: AtomicUsize,
    result: Result<Vec<SocketAddr>, std::io::ErrorKind>,
}

impl MockDns {
    fn ok(ips: &[&str]) -> Self {
        let addrs = ips
            .iter()
            .map(|ip| SocketAddr::new(ip.parse::<IpAddr>().unwrap(), 0))
            .collect();
        Self {
            calls: AtomicUsize::new(0),
            result: Ok(addrs),
        }
    }

    fn err(kind: std::io::ErrorKind) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            result: Err(kind),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl DnsResolver for MockDns {
    async fn resolve(&self, _host: &str, _port: u16) -> Result<Vec<SocketAddr>, std::io::Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result.clone().map_err(std::io::Error::from)
    }
}

#[test]
fn origin_validation_requires_https_without_creds_or_fragment() {
    let (_, host) = validate_https_origin("https://api.example.com/v1/query").unwrap();
    assert_eq!(host, "api.example.com");

    let (_, host_443) = validate_https_origin("https://api.example.com:443/v1").unwrap();
    assert_eq!(host_443, "api.example.com");

    let (_, host_v6) =
        validate_https_origin("https://[2606:2800:220:1:248:1893:25c8:1946]/path").unwrap();
    assert_eq!(host_v6, "2606:2800:220:1:248:1893:25c8:1946");

    for bad in [
        "http://api.example.com/",
        "ftp://api.example.com/",
        "file:///etc/passwd",
        "https://api.example.com:8443/",
        "https://user:pass@api.example.com/",
        "https://api.example.com/#frag",
        "https:///no-host",
        "https://[::1",
        "not-a-url",
    ] {
        assert!(
            matches!(
                validate_https_origin(bad),
                Err(TransportError::InvalidOrigin(_))
            ),
            "{bad}"
        );
    }
}

#[test]
fn ip_ssrf_and_global_routability_match_python() {
    for allowed in ["93.184.216.34", "2606:4700:4700::1111", "fec0::1"] {
        let ip: IpAddr = allowed.parse().unwrap();
        assert!(is_globally_routable(ip), "{allowed}");
        assert!(check_ip_ssrf(ip).is_ok(), "{allowed}");
    }

    for blocked in [
        "0.0.0.0",
        "10.0.0.1",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.0.0.9",
        "192.0.2.1",
        "192.168.0.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::192.0.2.1",
        "::ffff:8.8.8.8",
        "::ffff:127.0.0.1",
        "64:ff9b::1",
        "64:ff9b:1::1",
        "2001::1",
        "2001:db8::1",
        "2002::1",
        "3fff::1",
        "fc00::1",
        "fe80::1",
        "ff02::1",
    ] {
        let ip: IpAddr = blocked.parse().unwrap();
        assert!(
            matches!(check_ip_ssrf(ip), Err(TransportError::SsrfBlocked(_))),
            "{blocked}"
        );
    }

    for non_global in [
        "192.0.2.1",
        "198.51.100.1",
        "203.0.113.1",
        "2001:db8::1",
        "3fff::1",
    ] {
        let ip: IpAddr = non_global.parse().unwrap();
        assert!(!is_globally_routable(ip), "{non_global}");
    }
}

#[tokio::test]
async fn resolve_and_pin_validates_every_address_and_skips_dns_when_blocked() {
    let public_dns = Arc::new(MockDns::ok(&["93.184.216.34"]));
    let (_, host, addrs, remaining) =
        validate_and_resolve_pinned("https://public.example.com/data", public_dns.as_ref(), 5.0)
            .await
            .unwrap();
    assert_eq!(host, "public.example.com");
    assert_eq!(
        addrs,
        vec![SocketAddr::new("93.184.216.34".parse().unwrap(), 443)]
    );
    assert!(remaining > Duration::ZERO);
    assert_eq!(public_dns.call_count(), 1);

    let mixed_dns = MockDns::ok(&["93.184.216.34", "10.0.0.5"]);
    assert!(matches!(
        validate_and_resolve_pinned("https://rebind.example.com/", &mixed_dns, 5.0).await,
        Err(TransportError::SsrfBlocked(_))
    ));

    let doc_dns = MockDns::ok(&["93.184.216.34", "192.0.2.1"]);
    assert!(matches!(
        validate_and_resolve_pinned("https://doc.example.com/", &doc_dns, 5.0).await,
        Err(TransportError::SsrfBlocked(_))
    ));

    let mapped_dns = MockDns::ok(&["::ffff:127.0.0.1"]);
    assert!(matches!(
        validate_and_resolve_pinned("https://v6.example.com/", &mapped_dns, 5.0).await,
        Err(TransportError::SsrfBlocked(_))
    ));

    let nat64_dns = MockDns::ok(&["64:ff9b::192.168.1.1"]);
    assert!(matches!(
        validate_and_resolve_pinned("https://nat64.example.com/", &nat64_dns, 5.0).await,
        Err(TransportError::SsrfBlocked(_))
    ));

    let empty_dns = MockDns::ok(&[]);
    assert!(matches!(
        validate_and_resolve_pinned("https://empty.example.com/", &empty_dns, 5.0).await,
        Err(TransportError::Unavailable(_))
    ));

    let fail_dns = MockDns::err(std::io::ErrorKind::NotFound);
    assert!(matches!(
        validate_and_resolve_pinned("https://missing.example.com/", &fail_dns, 5.0).await,
        Err(TransportError::Unavailable(_))
    ));

    let skipped_dns = MockDns::ok(&["93.184.216.34"]);
    assert!(matches!(
        validate_and_resolve_pinned("https://metadata.google.internal/", &skipped_dns, 5.0).await,
        Err(TransportError::SsrfBlocked(_))
    ));
    assert!(matches!(
        validate_and_resolve_pinned("https://127.0.0.1/", &skipped_dns, 5.0).await,
        Err(TransportError::SsrfBlocked(_))
    ));
    assert!(
        validate_and_resolve_pinned("https://93.184.216.34/", &skipped_dns, 5.0)
            .await
            .is_ok()
    );
    assert_eq!(skipped_dns.call_count(), 0);

    assert!(matches!(
        validate_and_resolve_pinned("https://public.example.com/", public_dns.as_ref(), 0.0).await,
        Err(TransportError::Timeout(_))
    ));
}

#[test]
fn build_pinned_client_enforces_safety_guards() {
    let public = [SocketAddr::new("93.184.216.34".parse().unwrap(), 443)];
    assert!(build_pinned_client("public.example.com", &public, Duration::from_secs(5)).is_ok());

    assert!(matches!(
        build_pinned_client("public.example.com", &[], Duration::from_secs(5)),
        Err(TransportError::Unavailable(_))
    ));
    assert!(matches!(
        build_pinned_client("public.example.com", &public, Duration::ZERO),
        Err(TransportError::Timeout(_))
    ));
    let private = [SocketAddr::new("10.0.0.1".parse().unwrap(), 443)];
    assert!(matches!(
        build_pinned_client("private.example.com", &private, Duration::from_secs(5)),
        Err(TransportError::SsrfBlocked(_))
    ));
    let doc = [SocketAddr::new("192.0.2.1".parse().unwrap(), 443)];
    assert!(matches!(
        build_pinned_client("doc.example.com", &doc, Duration::from_secs(5)),
        Err(TransportError::SsrfBlocked(_))
    ));
}
