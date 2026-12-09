//! Command line and environment: which API to talk to. Loopback only, like the other clients.
use anyhow::{Result, bail};
use l15_client::validate_api_url;

pub const DEFAULT_API: &str = "http://127.0.0.1:7415";
pub const USAGE: &str =
    "usage: l15-desktop [--api URL]   (or L15_API_URL; default http://127.0.0.1:7415)";

/// The GDK backend to force before GTK starts, if any.
///
/// Measured on KDE Plasma (KWin, 125% scaling): from the input event until the preview's text has
/// changed (before painting) WebKitGTK's native Wayland path takes 45-73 ms p50 while the
/// field's cards slide, against 18-19 ms under XWayland with the same build, because GTK 3's
/// Wayland backend spends about 14 ms of its one thread per frame filling a fresh window-sized
/// shared-memory buffer (README, "Where the keystroke time goes"). So the app asks for X11 when
/// an X server is reachable, unless the user chose a backend (`GDK_BACKEND`) or opted into
/// Wayland with `L15_WAYLAND=1`.
pub fn gdk_backend_to_force(
    gdk_backend: Option<&str>,
    l15_wayland: Option<&str>,
    display: Option<&str>,
) -> Option<&'static str> {
    let set = |v: Option<&str>| v.is_some_and(|v| !v.is_empty());
    if set(gdk_backend) || l15_wayland.is_some_and(|v| v == "1") || !set(display) {
        None
    } else {
        Some("x11")
    }
}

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
    Ok(Args::Run(validate_api_url(&api)?))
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
    fn x11_is_forced_only_when_nobody_chose_and_an_x_server_is_there() {
        assert_eq!(gdk_backend_to_force(None, None, Some(":0")), Some("x11"));
        assert_eq!(
            gdk_backend_to_force(Some(""), Some(""), Some(":0")),
            Some("x11")
        );
        assert_eq!(
            gdk_backend_to_force(None, Some("0"), Some(":0")),
            Some("x11")
        );
        // The user's own choice wins, either way.
        assert_eq!(
            gdk_backend_to_force(Some("wayland"), None, Some(":0")),
            None
        );
        assert_eq!(gdk_backend_to_force(Some("x11"), None, Some(":0")), None);
        assert_eq!(gdk_backend_to_force(None, Some("1"), Some(":0")), None);
        // No X server to talk to (no XWayland): leave GTK alone.
        assert_eq!(gdk_backend_to_force(None, None, None), None);
        assert_eq!(gdk_backend_to_force(None, None, Some("")), None);
    }
}
