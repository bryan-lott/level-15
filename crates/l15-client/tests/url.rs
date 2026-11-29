use l15_client::{Client, validate_api_url};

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
    assert!(Client::try_new("http://127.0.0.1:7415").is_ok());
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
        assert!(Client::try_new(bad).is_err(), "{bad}");
    }
}
