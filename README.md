# level-15
Digital representation of 3x5" notecards with dual-pane modal editing and searching.

## Project Status
* Incomplete
* On-hold for the time being while I evaluate a commercial product ([Workflowy](https://workflowy.com)) that may give me what I was looking for from this project.

### Visual depiction:
* Split screen.  
* Right hand side is a text editor similar to ipython with "cards".  Used for stream-of-consciousness writing.
* Left hand side is a multi-document viewer.  Automatically surfaces documents as it finds connections to the writing on the right hand side.

### Ideas
* Can be entirely keyboard or mouse driven.
* Cards on the right hand side represent nodes in the graph
* Cards are separated by (either) `-----------` or > 1 carriage return
* Left hand side documents can be edited on the right hand side by selecting them (clicking or selecting via keyboard)
* <esc> switches between right and left panes(?)
* Vim keybindings?

### Initial Tech Decisions
* neo4j graph database
* python 3.6

### MVP
* create a node w/ an id and textual data
* associate a node with other nodes manually
* edit associations on an existing node
  
 
## Development

### Virtualenv

```bash
virtualenv -p /usr/local/bin/python3 .
source bin/activate.fish
pip3 install -r requirements.txt
```

### SurrealDB credentials (Rust API)

The API never has a built-in database credential and never connects as the SurrealDB root
user. With `L15_STORE=surreal` (the default) it requires a database-level user (role `EDITOR`,
scoped to namespace/database `l15`), supplied through the environment:

| Variable | Meaning |
| --- | --- |
| `L15_SURREAL` | server address, default `127.0.0.1:8000` |
| `L15_SURREAL_USER` | database user name (required) |
| `L15_SURREAL_PASS` or `L15_SURREAL_PASS_FILE` | password, or path to a file holding it (required; set exactly one) |

A missing variable stops startup with an error naming it. Passwords are never printed.
For deployments, create the user yourself with root credentials of your own, e.g.
`DEFINE USER l15_app ON DATABASE PASSWORD '...' ROLES EDITOR;` in ns `l15` / db `l15`,
and deliver the password via `L15_SURREAL_PASS_FILE` (a mounted secret).

**Local development only:**

```bash
scripts/dev-db.sh                        # starts docker-compose SurrealDB, creates .env.dev
set -a; . ./.env.dev; set +a             # exports L15_SURREAL, L15_SURREAL_USER, L15_SURREAL_PASS
cargo run -p l15-api
cargo test -p l15-store                  # runs the SurrealDB contract suite too
```

`.env.dev` holds random secrets (mode 600, gitignored), generated on first run. The compose
file refuses to start without `SURREAL_ROOT_PASS`; the root secret stays in the container
and the script, never in the app. Changing the root password after the data volume exists
has no effect, so delete the volume (or the DB) to reset. Set `L15_DEV_PORT` /
`COMPOSE_PROJECT_NAME` to run a second instance.

### TUI keys (`l15-tui`)
`/` search · `Enter` open · `Esc` back (flushes pending edits) · `Ctrl-N` new card (starts in title entry) · `Ctrl-T` edit the open card's title (`Enter` returns to the body, `Esc` returns to the list; an empty title becomes `Untitled`) · `Ctrl-Q` quit.
