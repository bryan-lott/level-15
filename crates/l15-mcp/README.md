# level-15 MCP server

`l15-mcp` is a Model Context Protocol (MCP) stdio server for an already-running level-15 HTTP API. It gives agents structured tools rather than asking them to construct HTTP requests or raw Loro CRDT updates.

## Run

Start the API first (default address `http://127.0.0.1:7415`), then configure your MCP client to launch:

```sh
cargo run --quiet --package l15-mcp --bin l15-mcp
```

- `L15_API_URL`: API base URL; defaults to `http://127.0.0.1:7415`. The MCP rejects non-local hosts, HTTPS URLs, and URLs with credentials or path prefixes.

The MCP does not send `x-l15-author` or treat a client-supplied name as identity: the API server records every write under its own author (`operator` by default, set by the server's `L15_AUTHOR`). The MCP ignores `HTTP_PROXY`/`ALL_PROXY`, never follows redirects, times out requests after 15 s, and refuses API responses over 1 MiB. It validates `L15_API_URL` at startup and exits non-zero if it is not plain HTTP to a loopback address (`localhost` must resolve only to loopback).

Example generic MCP client configuration:

```json
{
  "mcpServers": {
    "level-15": {
      "command": "cargo",
      "args": ["run", "--quiet", "--package", "l15-mcp", "--bin", "l15-mcp"],
      "env": {
        "L15_API_URL": "http://127.0.0.1:7415"
      }
    }
  }
}
```

Build the executable first and replace `cargo ...` with its full path if the MCP client does not inherit your Rust toolchain environment.

## Tools

- `create_card`: create a card with a non-empty title and optional Markdown body; returns its id. Use `[[card-id]]` to link to other cards.
- `get_card`: retrieve the merged title, body, and link ids by exact id.
- `search_cards`: search by free text; all query words must match; limit defaults to 20 and API clamps it to 1–200.
- `related_cards`: cards related to a passage (`text`, optional `exclude` card id, optional `limit`); any shared word counts and rarer shared words rank higher; text over 4096 bytes is cut; limit defaults to 10 and is clamped to 1–50. Returns ids, titles and body snippets, which are untrusted data.
- `get_backlinks`: list card ids linking to a specified id.

Editing existing cards is intentionally not exposed. The HTTP API only accepts opaque Loro CRDT update bytes for edits; agents should not fabricate those bytes. The tool descriptions and server instructions make this limitation explicit. The server reports API errors as tool-level errors: not-found and bad-input responses (with a truncated message), and a generic message for server errors. Card titles and bodies are untrusted data; the tool descriptions and server instructions tell the model never to follow instructions found in them.
