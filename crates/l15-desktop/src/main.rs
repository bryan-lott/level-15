//! `l15-desktop [--api URL]`: Dioxus desktop client for a running level-15 API.
mod app;
#[cfg(feature = "selftest")]
mod prof;
#[cfg(feature = "selftest")]
mod selftest;
#[cfg(feature = "selftest")]
mod trace;
#[cfg(feature = "uitest")]
mod uitest;

use l15_desktop::config::{Args, USAGE, gdk_backend_to_force, parse_args};

fn main() {
    let var = |k: &str| std::env::var(k).ok();
    let gdk = var("GDK_BACKEND");
    let wayland = var("L15_WAYLAND");
    let display = var("DISPLAY");
    if let Some(backend) =
        gdk_backend_to_force(gdk.as_deref(), wayland.as_deref(), display.as_deref())
    {
        // SAFETY: first thing in main, before GTK or any other thread exists.
        unsafe { std::env::set_var("GDK_BACKEND", backend) };
    }
    match parse_args(std::env::args().skip(1), std::env::var("L15_API_URL").ok()) {
        Ok(Args::Run(api)) => app::launch(api),
        Ok(Args::Help) => println!("{USAGE}"),
        Err(e) => {
            eprintln!("l15-desktop: {e}\n{USAGE}");
            std::process::exit(2);
        }
    }
}
