//! Which addresses may be reached without encryption.

use std::net::IpAddr;

use reqwest::Url;

/// Whether nobody on the way can read what is sent there: it is encrypted, or
/// it does not leave the local network.
pub fn is_private(url: &Url) -> bool {
    match url.scheme() {
        "https" => url.has_host(),
        "http" => url.host_str().is_some_and(is_local),
        _ => false,
    }
}

fn is_local(host: &str) -> bool {
    match host.trim_matches(['[', ']']).parse() {
        Ok(IpAddr::V4(ip)) => {
            let [first, second, ..] = ip.octets();
            // The last ones belong to networks like the one of Tailscale.
            ip.is_loopback() || ip.is_private() || first == 100 && second & 0xc0 == 64
        }
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unique_local(),
        Err(_) => {
            const ENDINGS: [&str; 5] = ["localhost", "local", "lan", "internal", "home.arpa"];
            let host = host.trim_end_matches('.').to_lowercase();
            !host.contains('.')
                || ENDINGS
                    .iter()
                    .any(|ending| host.ends_with(&format!(".{ending}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_addresses_go_without_encryption() {
        for (allowed, url) in [
            (true, "https://s3.eu-west-1.amazonaws.com"),
            (true, "http://127.0.0.1:9000"),
            (true, "http://192.168.1.5:9000/x"),
            (true, "http://10.0.0.2"),
            (true, "http://100.100.1.1"),
            (true, "http://[::1]:9000"),
            (true, "http://[fd00::1]"),
            (true, "http://localhost:9000"),
            (true, "http://nas:9000"),
            (true, "http://minio.home.arpa"),
            (true, "http://NAS.LOCAL."),
            (false, "http://s3.example.com"),
            (false, "http://8.8.8.8"),
            (false, "http://172.32.0.1"),
            (false, "http://100.128.0.1"),
            (false, "http://169.254.169.254"),
            (false, "http://[2001:db8::1]"),
            (false, "http://local.example.com"),
            (false, "http://notlocal.example"),
            (false, "ftp://127.0.0.1"),
        ] {
            assert_eq!(is_private(&Url::parse(url).unwrap()), allowed, "{url}");
        }
    }
}
