use std::{process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

#[tokio::test]
async fn executable_serves_mcp_initialize_and_tool_list_over_stdio() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_l15-mcp"))
        .env("L15_API_URL", "http://127.0.0.1:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let requests = concat!(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"smoke-test","version":"1"}}}"#,
        "\n",
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        "\n",
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        "\n"
    );
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(requests.as_bytes())
        .await
        .unwrap();
    drop(child.stdin.take());

    let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("MCP server did not close after stdin EOF")
        .unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("\"name\":\"create_card\""), "{stdout}");
    assert!(stdout.contains("\"name\":\"search_cards\""), "{stdout}");
    assert!(stdout.contains("\"name\":\"related_cards\""), "{stdout}");
}

#[tokio::test]
async fn executable_exits_non_zero_on_a_bad_api_url() {
    for bad in [
        "http://192.0.2.1:7415",
        "https://127.0.0.1:7415",
        "nonsense",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_l15-mcp"))
            .env("L15_API_URL", bad)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(Duration::from_secs(10), output)
            .await
            .expect("a bad URL must fail at startup, not wait for input")
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{bad}");
        assert!(output.stdout.is_empty(), "{bad}: nothing may be served");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("L15_API_URL"), "{bad}: {stderr}");
    }
}
