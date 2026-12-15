# design

## architecture

```
MCP client ── stdio ── acorn mcp ── Unix socket ── libacorn.so (in Phoenix) ── ReqwestTransport ── Discord
                           │
                           └── reads store/<user ID>/cache.sqlite (read-only)
```

- **`libacorn.so`** (`crates/acorn-loader`): preloaded into `discord-phoenix`. discovers active
  accounts and sends GETs to Discord's API through Phoenix's own HTTP transport, served over
  `<pid>.sock` beside `<pid>.json` in `$XDG_RUNTIME_DIR/acorn` (protocol documented in
  `crates/acorn-loader/src/server.rs`).
- **`acorn mcp`** (`crates/acorn-mcp`, invoked via `crates/acorn-cli`): stdio MCP server hosting all
  tools. discovers Phoenix processes in the runtime folder, reads each account's `cache.sqlite` via
  `rusqlite`, and uses `libacorn.so` for data that only lives on Discord's servers.

## why tools run outside Phoenix

servers, channels, roles, and members live in Phoenix's local `cache.sqlite`. `READY` bypasses the
gateway handler tables (see `phoenix.md`), and fetching all of that over REST is traffic Phoenix
never sends.

opening `cache.sqlite` from a second SQLite linked into `libacorn.so` inside Phoenix's process is
unsafe because POSIX `fcntl` locks are process-scoped:

- closing a second handle drops every lock the process holds on the file, including Phoenix's
- unlocking `-shm` byte ranges after a read drops Phoenix's locks on the same ranges
- locks within one process never block each other, so reads won't serialize with checkpoints and can
  corrupt the WAL index while Phoenix writes

`immutable=1` avoids locking but ignores the WAL and can read torn pages during checkpoints. Phoenix
statically links SQLite without exporting its symbols, so reusing its connection would require
another fragile hook.

running `acorn mcp` in a separate process lets SQLite WAL locking work normally, keeps MCP sessions
alive across Phoenix restarts, and isolates tool bugs and edits from Discord.

## instances

an instance is one signed-in account inside a running Phoenix process, identified by a short hash of
its process and user ID.

- `list_instances` enumerates all instances across running processes; `select_instance` pins an
  instance by ID (or clears the pin when empty).
- until selected, `acorn mcp` follows the newest process (surviving Discord restarts) and locks onto
  `desktop.main_account` from `device_prefs.json` when it connects. switching accounts in Discord's
  UI won't silently change which account tools read as.
- being listed in `accounts.json` isn't enough: an account only counts once Phoenix has actually
  signed into it in that process (observed via gateway `IDENTIFY` or a REST request). acorn never
  triggers logins.

## invariants

- **update-resilient hooks:** no build-specific addresses, struct offsets, or machine-code byte
  patterns. locate targets structurally (`acorn-locate`: relocations, vtables, unwind/function
  tables) and infer Rust struct layouts at runtime from known values. read Phoenix memory through
  `memory::read` (`process_vm_readv` on Linux) until validated, never crashing on bad pointers. if a
  hook can't be verified, disable it, log why, and let Phoenix run normally. verify one unchanged
  loader on both Stable and Canary.
- **faithful requests:** every API call goes through Phoenix's `ReqwestTransport`, reusing its
  connections, cookies, and headers. Phoenix-owned values (tokens, `launch_signature`, request
  fields) are read from Phoenix or waited for, never fabricated. tokens stay inside `rest/` and are
  never logged, persisted, or sent over the socket.
- **read-only and rate-limited:** `libacorn.so` only accepts GETs and enforces at least 1 second
  between requests per account, so a bug in `acorn mcp` can't bypass either limit.
- **local-only socket:** runtime folder must be owned by the current UID with mode `0700`, sockets
  are `0600`, and `libacorn.so` checks every peer with `SO_PEERCRED`.
- **safe media downloads:** `acorn mcp` fetches media directly from Discord's CDN rather than
  through Phoenix. because message content controls URLs, `crates/acorn-mcp/src/discord/media.rs`
  restricts downloads to HTTPS Discord CDN hosts with redirects disabled.

## coexistence with other mods

to run beside other preloaded mods that hook the same tables or vtables (see `client-mods.md`):

- defer pointer swaps until Phoenix's own code runs (first event-loop wait, e.g. `epoll_wait` on
  Linux) so mods scanning during library load see Phoenix's original pointers
- chain onto whatever executable code is already in a slot (`memory::follow_others`)
- call Phoenix's original `poll` from executable relocations (`runtime::original_of`) when polling
  acorn's own request futures
- remove only acorn's library from the preload env var (`LD_PRELOAD` on Linux) on init, and preserve
  existing preload entries in `acorn install` / `acorn uninstall`
