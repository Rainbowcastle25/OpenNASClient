use axum::http::uri::Authority;
use url::{Host, Url};

#[derive(Debug, Clone)]
pub(crate) struct Identity {
    pub(crate) name: String,
    public_url: Option<Url>,
}

impl Identity {
    pub(crate) fn new(name: String, public_url: Option<&str>) -> Option<Self> {
        if !valid_name(&name) {
            return None;
        }
        let public_url = match public_url {
            Some(url) => {
                let authority = url.strip_prefix("https://")?;
                Some(https_origin(
                    authority.strip_suffix('/').unwrap_or(authority),
                )?)
            }
            None => None,
        };
        Some(Self { name, public_url })
    }

    pub(crate) fn origin(&self, host: Option<&str>) -> Option<Url> {
        self.public_url.clone().or_else(|| https_origin(host?))
    }

    #[cfg(unix)]
    pub(crate) fn public_host(&self) -> Option<Host<&str>> {
        self.public_url.as_ref()?.host()
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.chars().count()) && !name.chars().any(char::is_control)
}

fn https_origin(input: &str) -> Option<Url> {
    if input.len() > 260
        || !input.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':' | b'[' | b']')
        })
    {
        return None;
    }
    let authority: Authority = input.parse().ok()?;
    if authority.as_str().len() != authority.host().len() && authority.port_u16().is_none() {
        return None;
    }
    let url = Url::parse(&format!("https://{authority}/")).ok()?;
    if let Host::Domain(domain) = url.host()? {
        let domain = domain.strip_suffix('.').unwrap_or(domain);
        if domain.len() > 253
            || !domain.split('.').all(|label| {
                (1..=63).contains(&label.len()) && !label.starts_with('-') && !label.ends_with('-')
            })
        {
            return None;
        }
    }
    Some(url)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn origin_accepts_host_port_and_ipv6_only() {
        let identity = Identity::new("OpenNAS".into(), None).unwrap();
        for host in [
            "localhost",
            "nas.local:8443",
            "192.168.0.2:8443",
            "[fd7a::1]:8443",
        ] {
            assert!(identity.origin(Some(host)).is_some(), "{host}");
        }
        for host in [
            "",
            "/",
            "nas.local/",
            "nas.local:0:1",
            "nas.local:",
            "nas.local:65536",
            "admin@nas.local",
            "nas.local?a",
            "nas.local#b",
            "nas.local\\file",
            "nas.local/path/..",
            " nas.local",
            "nas%2elocal",
            "nas..local",
            "-nas.local",
        ] {
            assert!(identity.origin(Some(host)).is_none(), "{host}");
        }
        assert!(identity.origin(None).is_none());
    }

    #[test]
    fn explicit_origin_overrides_even_an_invalid_host() {
        let identity = Identity::new("OpenNAS".into(), Some("https://nas.local:8443/")).unwrap();
        assert_eq!(
            identity.origin(Some("admin@ignored")).unwrap().as_str(),
            "https://nas.local:8443/"
        );
        for url in [
            "https://nas.local/path/..",
            "https://nas.local//",
            "https://nas.local#",
            "https://admin@nas.local",
        ] {
            assert!(Identity::new("OpenNAS".into(), Some(url)).is_none());
        }
    }
}
