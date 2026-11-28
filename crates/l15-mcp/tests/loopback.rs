//! Base-URL validation: what is accepted at startup and before each request.
use l15_mcp::{Level15Mcp, SearchInput, validate_api_url};
use rmcp::handler::server::wrapper::Parameters;

async fn search(url: &str) -> Result<(), String> {
    Level15Mcp::new(url)
        .search_cards(Parameters(SearchInput {
            query: "q".into(),
            limit: None,
        }))
        .await
        .map(|_| ())
        .map_err(|e| e.message)
}

#[tokio::test]
async fn ipv6_loopback_is_accepted() {
    // Nothing listens on port 1, so a request that passes validation fails to connect, with
    // a connection error rather than the URL-policy error.
    let error = search("http://[::1]:1").await.unwrap_err();
    assert!(
        !error.contains("must be an HTTP localhost"),
        "[::1] was rejected by the URL check: {error}"
    );
    assert!(validate_api_url("http://[::1]:7415").await.is_ok());
    assert!(validate_api_url("http://[::1]:7415/").await.is_ok());
}

#[tokio::test]
async fn loopback_hosts_are_accepted_and_others_rejected() {
    for ok in [
        "http://127.0.0.1:7415",
        "http://127.1.2.3:7415",
        "http://localhost:7415",
        "http://LOCALHOST:7415",
    ] {
        assert!(validate_api_url(ok).await.is_ok(), "{ok}");
    }
    for bad in [
        "http://192.0.2.1:7415",
        "http://[2001:db8::1]:7415",
        "http://0.0.0.0:7415",
        "http://example.com:7415",
        "http://localhost.example.com:7415",
        "http://127.0.0.1.example.com:7415",
        "https://127.0.0.1:7415",
        "http://user@127.0.0.1:7415",
        "http://127.0.0.1:7415/prefix",
        "http://127.0.0.1:7415/?q=1",
        "http://127.0.0.1:7415/#f",
        "not a url",
        "",
    ] {
        assert!(validate_api_url(bad).await.is_err(), "{bad}");
    }
}

#[tokio::test]
async fn rejected_urls_are_never_requested() {
    for bad in ["http://192.0.2.1:7415", "http://example.com:7415"] {
        let error = search(bad).await.unwrap_err();
        assert!(error.contains("localhost"), "{bad}: {error}");
    }
}
