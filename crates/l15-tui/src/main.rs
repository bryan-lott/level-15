//! `l15-tui [--api URL]`: terminal client for a running level-15 API.
use anyhow::{Result, bail};
use crossterm::{
    event::{Event, EventStream, KeyEventKind},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use futures::StreamExt;
use l15_client::Client;
use l15_tui::{session::Session, ui};
use ratatui::prelude::*;
use std::io::stdout;
use tokio::time::sleep_until;

const DEFAULT_API: &str = "http://127.0.0.1:7415";

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<String> {
    let mut api = DEFAULT_API.to_string();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--api" => match args.next() {
                Some(v) => api = v,
                None => bail!("--api needs a URL"),
            },
            s if s.starts_with("--api=") => api = s["--api=".len()..].to_string(),
            "-h" | "--help" => {
                println!("usage: l15-tui [--api URL]   (default {DEFAULT_API})");
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}"),
        }
    }
    Ok(l15_client::validate_api_url(&api)?)
}

#[tokio::main]
async fn main() -> Result<()> {
    let api = parse_args(std::env::args().skip(1))?;
    let client = Client::try_new(&api)?;
    let mut session = Session::new(client.clone());
    session.refresh_list().await;

    enable_raw_mode()?;
    execute!(stdout(), EnterAlternateScreen)?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        let _ = restore();
        hook(p);
    }));
    let res = run(&mut session, &client).await;
    restore()?;
    res
}

fn restore() -> Result<()> {
    disable_raw_mode()?;
    execute!(stdout(), LeaveAlternateScreen)?;
    Ok(())
}

async fn run(session: &mut Session, client: &Client) -> Result<()> {
    let mut term = Terminal::new(CrosstermBackend::new(stdout()))?;
    let mut events = EventStream::new();
    let changes = client.changes();
    futures::pin_mut!(changes);
    loop {
        term.draw(|f| ui::draw(f, &session.app))?;
        let due = async {
            match session.push_deadline() {
                Some(t) => sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        let resync_due = async {
            match session.resync_deadline() {
                Some(t) => sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            ev = events.next() => match ev {
                Some(Ok(Event::Key(k))) if k.kind != KeyEventKind::Release => {
                    for cmd in session.app.handle_key(k) {
                        if !session.run(cmd).await {
                            return Ok(());
                        }
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    session.flush().await;
                    return Err(e.into());
                }
                None => {
                    session.flush().await;
                    return Ok(());
                }
            },
            Some(change) = changes.next() => session.on_change(&change).await,
            _ = due => { session.flush().await; }
            _ = resync_due => session.retry_resync().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(a: &[&str]) -> Result<String> {
        parse_args(
            a.iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
                .into_iter(),
        )
    }

    #[test]
    fn default_and_loopback_apis_are_accepted() {
        assert_eq!(parse(&[]).unwrap(), DEFAULT_API);
        assert_eq!(
            parse(&["--api", "http://127.0.0.1:9/"]).unwrap(),
            "http://127.0.0.1:9"
        );
        assert_eq!(parse(&["--api=http://[::1]:9"]).unwrap(), "http://[::1]:9");
    }

    #[test]
    fn non_loopback_or_malformed_apis_are_refused() {
        for bad in [
            "http://example.com",
            "http://192.168.1.2:7415",
            "https://127.0.0.1",
            "http://u:p@127.0.0.1",
        ] {
            assert!(parse(&["--api", bad]).is_err(), "{bad}");
            assert!(parse(&[&format!("--api={bad}")]).is_err(), "{bad}");
        }
        assert!(parse(&["--api"]).is_err());
        assert!(parse(&["--nope"]).is_err());
    }
}
