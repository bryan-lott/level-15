use reqwest::{Client, Response, StatusCode, Url};
use rmcp::{
    ErrorData, Json, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{ServerCapabilities, ServerConfig},
    schemars::JsonSchema,
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Debug, Clone)]
pub struct Level15Mcp {
    base_url: String,
    client: Client,
    tool_router: ToolRouter<Self>,
}

impl Level15Mcp {
    /// Connect this MCP server to a localhost level-15 HTTP API.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            // Never follow redirects: endpoint() validates only the configured URL, so a
            // redirect could send tool requests (and card content) off localhost.
            client: Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("static reqwest client config is valid"),
            tool_router: Self::tool_router(),
        }
    }

    fn endpoint(&self, segments: &[&str]) -> Result<Url, ErrorData> {
        let mut url = Url::parse(&self.base_url).map_err(internal_error)?;
        let local_host = url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        });
        if url.scheme() != "http"
            || !local_host
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !matches!(url.path(), "" | "/")
        {
            return Err(internal_error(
                "API URL must be an HTTP localhost or loopback address with no credentials or path",
            ));
        }
        url.path_segments_mut()
            .map_err(|_| internal_error("API URL cannot accept path segments"))?
            .pop_if_empty()
            .extend(segments.iter().copied());
        Ok(url)
    }

    /// Return the advertised tools for clients/tests that inspect capabilities.
    pub fn tools(&self) -> Vec<rmcp::model::Tool> {
        self.tool_router.list_all()
    }

    async fn json<T: DeserializeOwned>(&self, response: Response) -> Result<Json<T>, ErrorData> {
        let status = response.status();
        let body = response.text().await.map_err(internal_error)?;
        if !status.is_success() {
            return Err(api_error(status, body));
        }
        serde_json::from_str(&body)
            .map(Json)
            .map_err(|error| internal_error(format!("invalid API JSON response: {error}")))
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct CreateCardInput {
    /// Short, descriptive card title. Must not be blank.
    pub title: String,
    /// Markdown body. Link to another card with [[card-id]].
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CardIdInput {
    /// The exact card id returned by create_card or search_cards.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchInput {
    /// Free-text query. All query words must match.
    pub query: String,
    /// Maximum results (API accepts 1 through 200; defaults to 20).
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CreatedCard {
    /// Identifier for the newly created card.
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Card {
    pub id: String,
    pub title: String,
    pub body: String,
    /// Card identifiers linked in the Markdown body using `[[id]]` syntax.
    pub links: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CardSummary {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SearchResults {
    pub cards: Vec<CardSummary>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BacklinkResults {
    pub ids: Vec<String>,
}

fn api_error(status: StatusCode, body: String) -> ErrorData {
    ErrorData::internal_error(
        format!("level-15 API returned HTTP {status}: {}", body.trim()),
        None,
    )
}

fn internal_error(error: impl std::fmt::Display) -> ErrorData {
    ErrorData::internal_error(format!("level-15 API request failed: {error}"), None)
}

#[tool_router]
impl Level15Mcp {
    /// Create a card. The API determines its author identity; MCP does not supply one.
    #[tool(
        description = "Create a level-15 card with a non-empty title and optional Markdown body. Returns the card id. Use [[card-id]] links in the body to create backlinks."
    )]
    pub async fn create_card(
        &self,
        Parameters(input): Parameters<CreateCardInput>,
    ) -> Result<Json<CreatedCard>, ErrorData> {
        let response = self
            .client
            .post(self.endpoint(&["cards"])?)
            .json(&input)
            .send()
            .await
            .map_err(internal_error)?;
        self.json(response).await
    }

    /// Read the merged title, Markdown body, and wiki-link ids for one card.
    #[tool(
        description = "Fetch a card by its exact id. Returns merged title, Markdown body, and linked card ids; use search_cards first if you do not know the id."
    )]
    pub async fn get_card(
        &self,
        Parameters(input): Parameters<CardIdInput>,
    ) -> Result<Json<Card>, ErrorData> {
        let response = self
            .client
            .get(self.endpoint(&["cards", &input.id])?)
            .send()
            .await
            .map_err(internal_error)?;
        self.json(response).await
    }

    /// Search card titles and bodies; all query words must match.
    #[tool(
        description = "Search level-15 cards by free text. All query words must match. Limit defaults to 20 and is clamped by the API to 1–200. Returns ids and titles; call get_card to read full content."
    )]
    pub async fn search_cards(
        &self,
        Parameters(input): Parameters<SearchInput>,
    ) -> Result<Json<SearchResults>, ErrorData> {
        let response = self
            .client
            .get(self.endpoint(&["search"])?)
            .query(&[
                ("q", input.query),
                ("limit", input.limit.unwrap_or(20).to_string()),
            ])
            .send()
            .await
            .map_err(internal_error)?;
        let Json(cards) = self.json::<Vec<CardSummary>>(response).await?;
        Ok(Json(SearchResults { cards }))
    }

    /// Find cards linking to the given card id.
    #[tool(
        description = "Return ids of cards whose Markdown body contains a [[card-id]] link to the supplied id. Use get_card to read those cards."
    )]
    pub async fn get_backlinks(
        &self,
        Parameters(input): Parameters<CardIdInput>,
    ) -> Result<Json<BacklinkResults>, ErrorData> {
        let response = self
            .client
            .get(self.endpoint(&["cards", &input.id, "backlinks"])?)
            .send()
            .await
            .map_err(internal_error)?;
        let Json(ids) = self.json::<Vec<String>>(response).await?;
        Ok(Json(BacklinkResults { ids }))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Level15Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Use these tools to create, search, and read level-15 cards and follow wiki links. This MCP only connects to a localhost API and does not send a client-supplied author identity. Existing-card writes are intentionally not exposed: the HTTP API accepts opaque Loro CRDT update bytes, which are not safe to synthesize. The tool set therefore does not pretend to offer text editing.",
        )
    }
}
