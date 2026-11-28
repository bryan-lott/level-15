//! Command line and environment: which API to talk to. Loopback only, like the other clients.
use anyhow::{Result, bail};
use std::net::{IpAddr, ToSocketAddrs};
use url::{Host, Url};

pub const DEFAULT_API: &str = "http://127.0.0.1:7415";
pub const USAGE: &str =
    "usage: l15-desktop [--api URL]   (or L15_API_URL; default http://127.0.0.1:7415)";

#[derive(Debug, PartialEq, Eq)]
pub enum Args {
    Help,
    /// The validated API base URL.
    Run(String),
}

/// `--api URL` wins over `env` (the value of `L15_API_URL`), which wins over the default.
pub fn parse_args(mut args: impl Iterator<Item = String>, env: Option<String>) -> Result<Args> {
    let mut api = env.filter(|e| !e.is_empty());
    while let Some(a) = args.next() {
        match a.as_str() {
            "--api" => match args.next() {
                Some(v) => api = Some(v),
                None => bail!("--api needs a URL"),
            },
            s if s.starts_with("--api=") => api = Some(s["--api=".len()..].to_string()),
            "-h" | "--help" => return Ok(Args::Help),
            other => bail!("unknown argument {other}"),
        }
    }
    let api = api.unwrap_or_else(|| DEFAULT_API.to_string());
    validate_api_url(&api).map(Args::Run)
}

/// True when there is at least one address and every address is loopback.
fn all_loopback(addresses: &[IpAddr]) -> bool {
    !addresses.is_empty() && addresses.iter().all(IpAddr::is_loopback)
}

/// Plain HTTP to a loopback address (or `localhost`, which must resolve only to loopback), no
/// credentials, path, query or fragment. Returns the URL without a trailing slash.
pub fn validate_api_url(raw: &str) -> Result<String> {
    const MESSAGE: &str =
        "API URL must be an HTTP localhost or loopback address with no credentials or path";
    let url =
        Url::parse(raw.trim_end_matches('/')).map_err(|e| anyhow::anyhow!("{MESSAGE}: {e}"))?;
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        bail!("{MESSAGE}");
    }
    let ok = match url.host() {
        Some(Host::Ipv4(a)) => a.is_loopback(),
        Some(Host::Ipv6(a)) => a.is_loopback(),
        Some(Host::Domain("localhost")) => {
            let port = url.port_or_known_default().unwrap_or(80);
            let addrs: Vec<IpAddr> = ("localhost", port)
                .to_socket_addrs()
                .map_err(|e| anyhow::anyhow!("cannot resolve localhost: {e}"))?
                .map(|a| a.ip())
                .collect();
            all_loopback(&addrs)
        }
        _ => false,
    };
    if !ok {
        bail!("{MESSAGE}");
    }
    Ok(url.as_str().trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> impl Iterator<Item = String> {
        a.iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }
    fn run(url: &str) -> Args {
        Args::Run(url.into())
    }

    #[test]
    fn default_api_when_nothing_is_given() {
        assert_eq!(parse_args(args(&[]), None).unwrap(), run(DEFAULT_API));
        assert_eq!(
            parse_args(args(&[]), Some(String::new())).unwrap(),
            run(DEFAULT_API)
        );
    }
    #[test]
    fn env_beats_default() {
        let got = parse_args(args(&[]), Some("http://127.0.0.1:9000".into())).unwrap();
        assert_eq!(got, run("http://127.0.0.1:9000"));
    }
    #[test]
    fn flag_beats_env_in_both_spellings() {
        let env = Some("http://127.0.0.1:9000".to_string());
        let got = parse_args(args(&["--api", "http://127.0.0.1:1"]), env.clone()).unwrap();
        assert_eq!(got, run("http://127.0.0.1:1"));
        let got = parse_args(args(&["--api=http://127.0.0.1:2"]), env).unwrap();
        assert_eq!(got, run("http://127.0.0.1:2"));
    }
    #[test]
    fn help_and_bad_arguments() {
        assert_eq!(parse_args(args(&["-h"]), None).unwrap(), Args::Help);
        assert_eq!(parse_args(args(&["--help"]), None).unwrap(), Args::Help);
        assert!(parse_args(args(&["--api"]), None).is_err());
        assert!(parse_args(args(&["--nope"]), None).is_err());
    }
    #[test]
    fn a_bad_url_from_env_or_flag_is_refused() {
        assert!(parse_args(args(&[]), Some("http://example.com".into())).is_err());
        assert!(parse_args(args(&["--api", "http://example.com"]), None).is_err());
    }
    #[test]
    fn loopback_addresses_are_accepted_and_slash_trimmed() {
        assert_eq!(
            validate_api_url("http://127.0.0.1:7415/").unwrap(),
            "http://127.0.0.1:7415"
        );
        assert_eq!(
            validate_api_url("http://127.1.2.3").unwrap(),
            "http://127.1.2.3"
        );
        assert_eq!(validate_api_url("http://[::1]:80").unwrap(), "http://[::1]");
        assert_eq!(
            validate_api_url("http://localhost:7415").unwrap(),
            "http://localhost:7415"
        );
    }
    #[test]
    fn everything_else_is_refused() {
        for bad in [
            "https://127.0.0.1:7415",
            "http://example.com",
            "http://192.168.1.2:7415",
            "http://0.0.0.0:7415",
            "http://[::]:7415",
            "http://user:pw@127.0.0.1:7415",
            "http://user@127.0.0.1:7415",
            "http://127.0.0.1:7415/api",
            "http://127.0.0.1:7415?x=1",
            "http://127.0.0.1:7415#f",
            "http://localhost.evil.com",
            "127.0.0.1:7415",
            "",
        ] {
            assert!(validate_api_url(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn loopback_check_needs_addresses_and_all_of_them() {
        let lo: IpAddr = "127.0.0.1".parse().unwrap();
        let other: IpAddr = "10.0.0.1".parse().unwrap();
        assert!(!all_loopback(&[]));
        assert!(all_loopback(&[lo]));
        assert!(!all_loopback(&[lo, other]));
        assert!(!all_loopback(&[other, lo]));
    }
}
