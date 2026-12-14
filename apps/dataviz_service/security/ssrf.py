
from __future__ import annotations

import ipaddress
import logging
import socket
from urllib.parse import urlparse

from apps.dataviz_service.contracts import SanitizedServiceError

logger = logging.getLogger("dataviz_service.security.ssrf")


class SSRFError(SanitizedServiceError):

    def __init__(self, message: str = "URL violates SSRF security boundary.") -> None:
        super().__init__(message, status_code=400, error_code="SSRF_VIOLATION")

BLOCKED_NETWORKS: tuple[ipaddress.IPv4Network | ipaddress.IPv6Network, ...] = (
    ipaddress.ip_network("0.0.0.0/8"),
    ipaddress.ip_network("127.0.0.0/8"),
    ipaddress.ip_network("10.0.0.0/8"),
    ipaddress.ip_network("100.64.0.0/10"),
    ipaddress.ip_network("172.16.0.0/12"),
    ipaddress.ip_network("192.0.0.0/24"),
    ipaddress.ip_network("192.168.0.0/16"),
    ipaddress.ip_network("198.18.0.0/15"),
    ipaddress.ip_network("169.254.0.0/16"),
    ipaddress.ip_network("224.0.0.0/4"),
    ipaddress.ip_network("240.0.0.0/4"),
    ipaddress.ip_network("255.255.255.255/32"),
    ipaddress.ip_network("::/96"),
    ipaddress.ip_network("fc00::/7"),
    ipaddress.ip_network("fe80::/10"),
    ipaddress.ip_network("::ffff:0:0/96"),
    ipaddress.ip_network("64:ff9b::/96"),
    ipaddress.ip_network("64:ff9b:1::/48"),
    ipaddress.ip_network("2001::/32"),
    ipaddress.ip_network("2002::/16"),
    ipaddress.ip_network("ff00::/8"),
)

BLOCKED_HOSTNAMES: set[str] = {
    "localhost",
    "loopback",
    "0",
    "0.0.0.0",
    "metadata.google.internal",
    "169.254.169.254",
    "metadata",
    "instance-data",
}


class SSRFBoundary:

    def __init__(
        self,
        *,
        allowed_schemes: tuple[str, ...] = ("http", "https"),
        allowed_domains: set[str] | None = None,
        allow_dns_resolution: bool = False,
    ) -> None:
        self._allowed_schemes = set(s.lower() for s in allowed_schemes)
        self._allowed_domains = set(d.lower() for d in allowed_domains) if allowed_domains else None
        self._allow_dns = allow_dns_resolution

    def validate_url(self, url: str) -> str:
        from apps.dataviz_service.security.rust_ssrf import configured_mode, dispatch_validate_url

        native_only = configured_mode() == "rust"
        cleaned = dispatch_validate_url(
            url,
            allowed_schemes=self._allowed_schemes,
            allowed_domains=self._allowed_domains,
            allow_dns=self._allow_dns and not native_only,
            oracle=self._validate_url_python,
        )
        if native_only:
            hostname = urlparse(url.strip()).hostname
            if hostname:
                self._check_destination(hostname.rstrip(".").lower())
        return cleaned

    def _validate_url_python(self, url: str) -> str:
        if not isinstance(url, str) or not url.strip():
            raise SSRFError("URL must not be empty.")

        cleaned_url = url.strip()
        parsed = urlparse(cleaned_url)

        if parsed.scheme.lower() not in self._allowed_schemes:
            logger.warning("SSRF boundary: forbidden URL scheme '%s'", parsed.scheme)
            raise SSRFError(f"Forbidden URL scheme '{parsed.scheme}'.")

        hostname = parsed.hostname
        if not hostname:
            raise SSRFError("URL hostname could not be parsed.")

        hostname_lower = hostname.strip().rstrip(".").lower()

        if (
            hostname_lower in BLOCKED_HOSTNAMES
            or hostname_lower.endswith(".local")
            or hostname_lower.endswith(".internal")
        ):
            logger.warning("SSRF boundary: blocked hostname '%s'", hostname_lower)
            raise SSRFError("Forbidden destination host.")

        if self._allowed_domains is not None:
            if not any(
                hostname_lower == domain or hostname_lower.endswith(f".{domain}")
                for domain in self._allowed_domains
            ):
                logger.warning("SSRF boundary: hostname '%s' not in allowlist", hostname_lower)
                raise SSRFError("Host not permitted by destination allowlist.")

        self._check_destination(hostname_lower)
        return cleaned_url

    def _check_destination(self, hostname: str) -> None:
        try:
            ip = ipaddress.ip_address(hostname)
        except ValueError:
            if self._allow_dns:
                self._resolve_and_check_dns(hostname)
        else:
            self.check_ip(ip)

    @staticmethod
    def check_ip(ip: ipaddress.IPv4Address | ipaddress.IPv6Address) -> None:
        effective_ip: ipaddress.IPv4Address | ipaddress.IPv6Address = ip
        if isinstance(ip, ipaddress.IPv6Address) and ip.ipv4_mapped is not None:
            effective_ip = ip.ipv4_mapped

        for network in BLOCKED_NETWORKS:
            if effective_ip.version == network.version:
                if effective_ip in network:
                    logger.warning(
                        "SSRF boundary: IP address '%s' in blocked network '%s'",
                        effective_ip,
                        network,
                    )
                    raise SSRFError(f"Destination IP '{effective_ip}' is in a restricted range.")
            elif isinstance(ip, ipaddress.IPv6Address) and network.version == 6:
                if ip in network:
                    logger.warning(
                        "SSRF boundary: IPv6 address '%s' in blocked network '%s'", ip, network
                    )
                    raise SSRFError(f"Destination IP '{ip}' is in a restricted range.")

    def _resolve_and_check_dns(self, hostname: str) -> None:
        try:
            addr_info = socket.getaddrinfo(hostname, None)
            for item in addr_info:
                sockaddr = item[4]
                ip_str = sockaddr[0]
                ip_obj = ipaddress.ip_address(ip_str)
                self.check_ip(ip_obj)
        except socket.gaierror as exc:
            logger.warning("SSRF boundary: DNS resolution failed for '%s'", hostname)
            raise SSRFError("DNS resolution failed for target host.") from exc
