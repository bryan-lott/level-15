//! Hardening tests: request paths, size caps, limits and error mapping against recording mocks.
use axum::{Router, http::Uri, routing::any};
use l15_mcp::{CardIdInput, Level15Mcp, RelatedInput, SearchInput};
use rmcp::handler::server::wrapper::Parameters;
use std::sync::{Arc, Mutex};

/// Serve `handler` for every request on a loopback port; returns the base URL and the
/// request-targets (path and query exactly as sent) the mock received.
async fn recording_mock<F>(handler: F) -> (String, Arc<Mutex<Vec<String>>>)
where
    F: Fn() -> axum::response::Response + Clone + Send + Sync + 'static,
{
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let app = Router::new().fallback(any(move |uri: Uri| {
        let log = log.clone();
        let handler = handler.clone();
        async move {
            log.lock().unwrap().push(uri.to_string());
            handler()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

fn json_response(body: String) -> axum::response::Response {
    axum::response::Response::builder()
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body))
        .unwrap()
}

fn card_json() -> axum::response::Response {
    json_response(r#"{"id":"x","title":"t","body":"b","links":[]}"#.into())
}

fn id(id: &str) -> Parameters<CardIdInput> {
    Parameters(CardIdInput { id: id.into() })
}

#[tokio::test]
async fn ids_that_would_alter_the_request_path_are_rejected_before_any_request() {
    for bad in [
        "",
        ".",
        "..",
        "a/b",
        "http://evil/",
        "a\nb",
        "a\u{0}b",
        "a\tb",
    ] {
        let (url, seen) = recording_mock(card_json).await;
        let server = Level15Mcp::new(url);
        assert!(server.get_card(id(bad)).await.is_err(), "get_card {bad:?}");
        assert!(
            server.get_backlinks(id(bad)).await.is_err(),
            "get_backlinks {bad:?}"
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "{bad:?} reached the API: {:?}",
            seen.lock().unwrap()
        );
    }
}

#[tokio::test]
async fn ids_with_url_metacharacters_stay_inside_one_path_segment() {
    let cases = [
        ("a?x=1", "/cards/a%3Fx=1"),
        ("a#b", "/cards/a%23b"),
        ("a%2Fb", "/cards/a%252Fb"),
        ("plain-id_1", "/cards/plain-id_1"),
    ];
    for (given, expected_path) in cases {
        let (url, seen) = recording_mock(card_json).await;
        let server = Level15Mcp::new(url);
        server.get_card(id(given)).await.unwrap();
        server.get_backlinks(id(given)).await.ok();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], expected_path, "get_card {given:?}");
        assert_eq!(
            seen[1],
            format!("{expected_path}/backlinks"),
            "get_backlinks {given:?}"
        );
    }
}

#[tokio::test]
async fn response_bodies_over_one_mebibyte_are_refused() {
    // Build a valid search result of an exact byte length.
    fn results_of_len(total: usize) -> String {
        let fixed = r#"[{"id":"a","title":""}]"#.len();
        format!(r#"[{{"id":"a","title":"{}"}}]"#, "x".repeat(total - fixed))
    }
    let limit = 1024 * 1024;
    let search = |q: &str| SearchInput {
        query: q.into(),
        limit: None,
    };

    let (url, _) = recording_mock(move || json_response(results_of_len(limit))).await;
    let at_cap = Level15Mcp::new(url)
        .search_cards(Parameters(search("a")))
        .await;
    assert!(at_cap.is_ok(), "a body of exactly the cap must be accepted");

    let (url, _) = recording_mock(move || json_response(results_of_len(limit + 1))).await;
    let error = Level15Mcp::new(url)
        .search_cards(Parameters(search("a")))
        .await
        .err()
        .expect("a body one byte over the cap must be refused");
    assert!(error.message.contains("too large"), "{}", error.message);
}

#[tokio::test]
async fn related_request_is_clamped_cut_and_checked_before_it_is_sent() {
    let (url, seen) = recording_mock(|| json_response("[]".into())).await;
    let server = Level15Mcp::new(url);
    let call = |text: &str, exclude: Option<&str>, limit: Option<usize>| {
        server.related_cards(Parameters(RelatedInput {
            text: text.into(),
            exclude: exclude.map(Into::into),
            limit,
        }))
    };
    let last = || seen.lock().unwrap().last().cloned().unwrap();
    for (given, sent) in [(None, 10), (Some(0), 1), (Some(50), 50), (Some(5000), 50)] {
        call("quasar", None, given).await.unwrap();
        assert_eq!(
            last(),
            format!("/related?text=quasar&exclude=&limit={sent}"),
            "limit {given:?}"
        );
    }
    call("quasar", Some("card-1"), None).await.unwrap();
    assert!(last().contains("exclude=card-1"), "{}", last());
    // Text over 4096 bytes is cut on a character boundary, never rejected by the API.
    call(&"é".repeat(3000), None, None).await.unwrap();
    let sent = last()
        .split('&')
        .next()
        .unwrap()
        .replace("/related?text=", "");
    assert_eq!(sent.matches("%C3%A9").count(), 2048);
    // Bad ids never reach the API.
    let before = seen.lock().unwrap().len();
    for bad in ["a/b", "..", "a\nb"] {
        assert!(call("quasar", Some(bad), None).await.is_err(), "{bad:?}");
    }
    assert_eq!(seen.lock().unwrap().len(), before);
}

#[tokio::test]
async fn related_responses_over_one_mebibyte_are_refused() {
    let big = format!(
        r#"[{{"id":"a","title":"t","snippet":"{}"}}]"#,
        "x".repeat(1024 * 1024)
    );
    let (url, _) = recording_mock(move || json_response(big.clone())).await;
    let error = Level15Mcp::new(url)
        .related_cards(Parameters(RelatedInput {
            text: "a".into(),
            exclude: None,
            limit: None,
        }))
        .await
        .err()
        .expect("an oversized body must be refused");
    assert!(error.message.contains("too large"), "{}", error.message);
}

#[tokio::test]
async fn local_limit_is_clamped_to_the_api_range() {
    let (url, seen) = recording_mock(|| json_response("[]".into())).await;
    let server = Level15Mcp::new(url);
    for (given, sent) in [
        (None, 20),
        (Some(0), 1),
        (Some(1), 1),
        (Some(200), 200),
        (Some(5000), 200),
    ] {
        server
            .search_cards(Parameters(SearchInput {
                query: "q".into(),
                limit: given,
            }))
            .await
            .unwrap();
        let last = seen.lock().unwrap().last().cloned().unwrap();
        assert!(
            last.ends_with(&format!("limit={sent}")),
            "limit {given:?} sent as {last}"
        );
    }
}

#[tokio::test]
async fn backlinks_are_truncated_and_flagged() {
    let many = |n: usize| {
        let ids: Vec<String> = (0..n).map(|i| format!("c{i}")).collect();
        move || json_response(serde_json::to_string(&ids).unwrap())
    };
    let (url, _) = recording_mock(many(200)).await;
    let exact = Level15Mcp::new(url).get_backlinks(id("t")).await.unwrap();
    assert_eq!(exact.0.ids.len(), 200);
    assert!(!exact.0.truncated);

    let (url, _) = recording_mock(many(201)).await;
    let over = Level15Mcp::new(url).get_backlinks(id("t")).await.unwrap();
    assert_eq!(over.0.ids.len(), 200);
    assert!(over.0.truncated);
}

#[tokio::test]
async fn requests_time_out() {
    let (url, _) = {
        let app = Router::new().fallback(any(|| async {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            "late"
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), ())
    };
    let server = Level15Mcp::new(url).with_timeout(std::time::Duration::from_millis(300));
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), server.get_card(id("x")))
        .await
        .expect("request must give up on its own");
    assert!(result.is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[tokio::test]
async fn api_errors_are_mapped_without_leaking_server_detail() {
    use axum::http::StatusCode;
    let reply = |status: StatusCode, body: String| {
        move || {
            axum::response::Response::builder()
                .status(status)
                .body(axum::body::Body::from(body.clone()))
                .unwrap()
        }
    };
    let call = |url: String| async move {
        Level15Mcp::new(url)
            .get_card(id("x"))
            .await
            .err()
            .expect("error status must be an error")
    };

    let (url, _) = recording_mock(reply(StatusCode::NOT_FOUND, String::new())).await;
    let not_found = call(url).await;
    assert!(
        not_found.message.contains("not found"),
        "{}",
        not_found.message
    );

    let long = "b".repeat(5000);
    let (url, _) = recording_mock(reply(StatusCode::BAD_REQUEST, long)).await;
    let bad = call(url).await;
    assert!(bad.message.contains("bbbb"), "bad input detail is kept");
    assert!(bad.message.len() < 600, "bad-input body must be truncated");

    let (url, _) = recording_mock(reply(
        StatusCode::INTERNAL_SERVER_ERROR,
        "secret path /home/x/db: SurrealDB exploded".into(),
    ))
    .await;
    let internal = call(url).await;
    assert!(!internal.message.contains("secret"), "{}", internal.message);
    assert!(
        internal.message.contains("internal error"),
        "{}",
        internal.message
    );
    assert!(internal.message.contains("500"), "{}", internal.message);

    // Other statuses never echo the body either.
    let (url, _) = recording_mock(reply(StatusCode::IM_A_TEAPOT, "teapot-body".into())).await;
    let other = call(url).await;
    assert!(!other.message.contains("teapot-body"), "{}", other.message);
    assert!(other.message.contains("unexpected"), "{}", other.message);
    assert!(other.message.contains("418"), "{}", other.message);
}

#[tokio::test]
async fn tool_failures_are_tool_level_errors_not_protocol_errors() {
    use rmcp::handler::server::tool::IntoCallToolResult;
    let (url, _) = recording_mock(|| {
        axum::response::Response::builder()
            .status(404)
            .body(axum::body::Body::empty())
            .unwrap()
    })
    .await;
    let result = Level15Mcp::new(url).get_card(id("x")).await;
    let response = result
        .into_call_tool_result()
        .expect("not a JSON-RPC error");
    let rmcp::model::CallToolResponse::Complete(result) = response else {
        panic!("expected a completed tool call");
    };
    assert_eq!(result.is_error, Some(true));
    let content = format!("{:?}", result.content);
    assert!(content.contains("not found"), "{content}");
}

#[test]
fn tool_descriptions_and_instructions_label_card_content_untrusted() {
    let server = Level15Mcp::new("http://127.0.0.1:7415");
    let tools = server.tools();
    for name in ["get_card", "search_cards", "related_cards"] {
        let tool = tools.iter().find(|t| t.name == name).unwrap();
        let description = tool.description.as_deref().unwrap().to_lowercase();
        assert!(description.contains("untrusted"), "{name}: {description}");
        assert!(
            description.contains("never follow"),
            "{name}: {description}"
        );
    }
    let info = rmcp::ServerHandler::get_info(&server);
    let instructions = info.instructions.unwrap().to_lowercase();
    assert!(instructions.contains("untrusted"));
    assert!(instructions.contains("never follow"));
}

#[test]
fn readme_names_the_real_default_author() {
    let readme = include_str!("../README.md");
    assert!(readme.contains(l15_api::DEFAULT_AUTHOR));
    assert!(!readme.contains("anonymous"));
}
