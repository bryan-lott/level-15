use l15_mcp::Level15Mcp;
use l15_store::{Store, mem::Mem};
use rmcp::handler::server::wrapper::Parameters;
use std::{net::SocketAddr, sync::Arc};
use tokio::sync::oneshot;

async fn api_server() -> (String, oneshot::Sender<()>, Mem) {
    let memory = Mem::new();
    let store: Arc<dyn Store> = Arc::new(memory.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let (stop_tx, stop_rx) = oneshot::channel();
    tokio::spawn(async move {
        axum::serve(listener, l15_api::app(store).await)
            .with_graceful_shutdown(async {
                let _ = stop_rx.await;
            })
            .await
            .unwrap();
    });
    (format!("http://{addr}"), stop_tx, memory)
}

#[tokio::test]
async fn tools_create_read_search_and_find_backlinks_without_raw_crdt() {
    let (base_url, stop, _) = api_server().await;
    let server = Level15Mcp::new(base_url);

    let created = server
        .create_card(Parameters(l15_mcp::CreateCardInput {
            title: "MCP guide".into(),
            body: "Use [[target-card]] for the details".into(),
        }))
        .await
        .unwrap();
    let card = server
        .get_card(Parameters(l15_mcp::CardIdInput {
            id: created.0.id.clone(),
        }))
        .await
        .unwrap();
    assert_eq!(card.0.title, "MCP guide");
    assert_eq!(card.0.body, "Use [[target-card]] for the details");

    let results = server
        .search_cards(Parameters(l15_mcp::SearchInput {
            query: "MCP guide".into(),
            limit: None,
        }))
        .await
        .unwrap();
    assert_eq!(
        results
            .0
            .cards
            .iter()
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>(),
        [created.0.id.as_str()]
    );

    let backlinks = server
        .get_backlinks(Parameters(l15_mcp::CardIdInput {
            id: "target-card".into(),
        }))
        .await
        .unwrap();
    assert_eq!(backlinks.0.ids, [created.0.id]);

    let names = server.tools();
    let names = names
        .iter()
        .map(|tool| tool.name.to_string())
        .collect::<Vec<_>>();
    assert_eq!(names.len(), 5);
    assert!(names.iter().any(|name| name == "related_cards"));
    assert!(
        !names
            .iter()
            .any(|name| name.contains("update") || name.contains("snapshot"))
    );
    let _ = stop.send(());
}

#[tokio::test]
async fn missing_card_is_reported_as_an_api_error() {
    let (base_url, stop, _) = api_server().await;
    let server = Level15Mcp::new(base_url);

    let error = server
        .get_card(Parameters(l15_mcp::CardIdInput {
            id: "missing-card".into(),
        }))
        .await
        .err()
        .expect("missing card should be an API error");
    assert!(error.message.contains("not found"), "{}", error.message);
    let _ = stop.send(());
}

#[tokio::test]
async fn unreachable_api_is_reported_to_the_mcp_caller() {
    let server = Level15Mcp::new("http://127.0.0.1:1");
    let error = server
        .search_cards(Parameters(l15_mcp::SearchInput {
            query: "anything".into(),
            limit: None,
        }))
        .await
        .err()
        .expect("unreachable API should be reported");
    assert!(error.message.contains("level-15 API request failed"));
}

#[tokio::test]
async fn related_cards_finds_cards_sharing_words_through_the_real_api() {
    let (base_url, stop, _) = api_server().await;
    let server = Level15Mcp::new(base_url);
    let create = |title: &str, body: &str| {
        server.create_card(Parameters(l15_mcp::CreateCardInput {
            title: title.into(),
            body: body.into(),
        }))
    };
    let me = create("Draft", "quasar nebula").await.unwrap().0.id;
    let near = create("Stars", "a bright quasar and a nebula")
        .await
        .unwrap()
        .0
        .id;
    create("Cooking", "bread and butter").await.unwrap();
    let got = server
        .related_cards(Parameters(l15_mcp::RelatedInput {
            text: "a long passage about a quasar and a nebula".into(),
            exclude: Some(me.clone()),
            limit: None,
        }))
        .await
        .unwrap();
    assert_eq!(got.0.cards.len(), 1);
    let hit = &got.0.cards[0];
    assert_eq!(
        (hit.id.as_str(), hit.title.as_str(), hit.snippet.as_str()),
        (near.as_str(), "Stars", "a bright quasar and a nebula")
    );
    let _ = stop.send(());
}

#[tokio::test]
async fn mcp_does_not_claim_a_client_supplied_author_identity() {
    let (base_url, stop, memory) = api_server().await;
    let server = Level15Mcp::new(base_url);
    let created = server
        .create_card(Parameters(l15_mcp::CreateCardInput {
            title: "No client identity".into(),
            body: String::new(),
        }))
        .await
        .unwrap();

    let blobs = memory.load(&created.0.id).await.unwrap();
    assert_eq!(blobs[0].author, l15_api::DEFAULT_AUTHOR);
    let _ = stop.send(());
}

#[tokio::test]
async fn unsafe_api_urls_are_rejected_before_a_request_is_sent() {
    let invalid_urls = [
        "http://192.0.2.1:7415",
        "https://127.0.0.1:7415",
        "http://user@127.0.0.1:7415",
        "http://user:password@127.0.0.1:7415",
        "http://127.0.0.1:7415/?query=value",
        "http://127.0.0.1:7415/#fragment",
        "http://127.0.0.1:7415/prefix",
    ];

    for url in invalid_urls {
        let server = Level15Mcp::new(url);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            server.search_cards(Parameters(l15_mcp::SearchInput {
                query: "anything".into(),
                limit: None,
            })),
        )
        .await
        .expect("invalid API URL must be rejected without waiting on a network request");
        let error = result.err().expect("unsafe API URL should be rejected");
        assert!(
            error.message.contains("localhost"),
            "{}: {}",
            url,
            error.message
        );
    }
}

#[test]
fn server_instructions_explain_safe_scope() {
    let server = Level15Mcp::new("http://127.0.0.1:7415");
    let info = rmcp::ServerHandler::get_info(&server);
    let instructions = info.instructions.unwrap();
    assert!(instructions.contains("opaque Loro CRDT update bytes"));
}

#[tokio::test]
async fn redirects_are_not_followed_off_the_configured_api() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target.local_addr().unwrap();
    let counter = hits.clone();
    tokio::spawn(async move {
        let app = axum::Router::new().fallback(move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                axum::Json(serde_json::json!({"id": "x", "title": "t", "body": "b"}))
            }
        });
        axum::serve(target, app).await.unwrap();
    });
    let redirector = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect_addr = redirector.local_addr().unwrap();
    tokio::spawn(async move {
        let app = axum::Router::new().fallback(move || async move {
            (
                axum::http::StatusCode::TEMPORARY_REDIRECT,
                [(
                    axum::http::header::LOCATION,
                    format!("http://{target_addr}/cards"),
                )],
            )
        });
        axum::serve(redirector, app).await.unwrap();
    });

    let server = Level15Mcp::new(format!("http://{redirect_addr}"));
    let result = server
        .create_card(Parameters(l15_mcp::CreateCardInput {
            title: "secret".into(),
            body: "private body".into(),
        }))
        .await;
    assert!(result.is_err());
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "redirect target was contacted"
    );
}
