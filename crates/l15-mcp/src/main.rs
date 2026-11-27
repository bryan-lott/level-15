use l15_mcp::Level15Mcp;
use rmcp::ServiceExt;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let api_url =
        std::env::var("L15_API_URL").unwrap_or_else(|_| "http://127.0.0.1:7415".to_owned());
    let server = Level15Mcp::new(api_url)
        .serve(rmcp::transport::stdio())
        .await?;
    server.waiting().await?;
    Ok(())
}
