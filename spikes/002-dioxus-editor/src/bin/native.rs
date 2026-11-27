//! Pure-Rust renderer path: dioxus-native (Blitz + Vello/wgpu, no WebView, no JS).
//! Same API client and Card logic; no eval bridge exists, so the caret cannot be read or restored.
use dioxus::prelude::*;
use l15_core::Card;
use l15_dioxus_spike::{
    api::{Api, Summary},
    edit, md,
};
use std::time::Duration;

fn main() {
    dioxus::launch(App);
}

fn peer() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos() as u64
        & 0xffff_ffff_ffff
}

#[component]
fn App() -> Element {
    let base = std::env::var("L15_API").unwrap_or_else(|_| "http://127.0.0.1:7415".into());
    let api = use_signal(|| Api::new(&base, "dioxus-native"));
    let mut cards = use_signal(Vec::<Summary>::new);
    let mut cur = use_signal(|| None::<String>);
    let mut doc = use_signal(|| None::<Card>);
    let mut body = use_signal(String::new);
    let mut status = use_signal(String::new);

    use_future(move || async move {
        let a = api.read().clone();
        if let Ok(id) = std::env::var("L15_OPEN") {
            if let Ok(card) = a.open(&id, peer()).await {
                body.set(card.body());
                doc.set(Some(card));
                cur.set(Some(id));
            }
        }
        loop {
            match a.search("").await {
                Ok(l) => cards.set(l),
                Err(e) => status.set(format!("{e:#}")),
            }
            // No SSE here: poll the open card (keeps the spike small; see README).
            if let Some(id) = cur.read().clone() {
                if let Ok(bytes) = a.snapshot(&id).await {
                    let changed = {
                        let mut d = doc.write();
                        d.as_mut()
                            .is_some_and(|c| c.import(&bytes).is_ok() && c.body() != *body.read())
                    };
                    if changed {
                        body.set(doc.read().as_ref().unwrap().body());
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
    });

    let html = use_memo(move || md::render(&body.read()));

    rsx! {
        div { style: "display:flex; flex-direction:row; height:100vh; background:#14161a; color:#d8dbe0; font-family:sans-serif;",
            div { style: "width:200px; overflow:auto; border-right:1px solid #2c3038;",
                for c in cards.read().iter().cloned() {
                    div {
                        key: "{c.id}",
                        style: "padding:6px 10px; cursor:pointer;",
                        onclick: {
                            let id = c.id.clone();
                            move |_| {
                                let id = id.clone();
                                spawn(async move {
                                    let a = api.read().clone();
                                    if let Ok(card) = a.open(&id, peer()).await {
                                        body.set(card.body());
                                        doc.set(Some(card));
                                        cur.set(Some(id));
                                    }
                                });
                            }
                        },
                        "{c.title}"
                    }
                }
            }
            div { style: "flex:1; display:flex;",
                textarea {
                    style: "flex:1; background:#14161a; color:#d8dbe0; border:0; padding:10px; font-family:monospace;",
                    value: "{body}",
                    oninput: move |e| {
                        let Some(id) = cur.read().clone() else { return };
                        let v = e.value();
                        let a = api.read().clone();
                        let pushed = {
                            let mut d = doc.write();
                            let Some(c) = d.as_mut() else { return };
                            edit::diff(&c.body(), &v).map(|ed| {
                                let since = c.version();
                                edit::apply(c, &ed).unwrap();
                                c.export_since(&since).unwrap()
                            })
                        };
                        if let Some(bytes) = pushed {
                            body.set(v);
                            spawn(async move { let _ = a.push_bytes(&id, bytes).await; });
                        }
                    },
                }
                div { style: "flex:1; padding:10px 18px; overflow:auto;", dangerous_inner_html: "{html}" }
            }
            div { style: "position:absolute; bottom:0; left:0; font-size:12px;", "{status}" }
        }
    }
}
