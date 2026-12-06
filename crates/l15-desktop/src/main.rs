//! `l15-desktop [--api URL]`: Dioxus desktop client for a running level-15 API.
mod app;
#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "uitest")]
mod uitest;

use l15_desktop::config::{Args, USAGE, parse_args};

fn main() {
    match parse_args(std::env::args().skip(1), std::env::var("L15_API_URL").ok()) {
        Ok(Args::Run(api)) => app::launch(api),
        Ok(Args::Help) => println!("{USAGE}"),
        Err(e) => {
            eprintln!("l15-desktop: {e}\n{USAGE}");
            std::process::exit(2);
        }
    }
}
