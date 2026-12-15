# Phoenix internals

notes on Discord Phoenix (`discord-phoenix`) on x86-64 Linux, verified against Stable (2.0.101321)
and Canary (2.0.101605) binaries unless noted.

## binary and runtime

- `bin/discord-phoenix` is a stripped ~400–430 MB x86-64 PIE ELF
  (`RUNPATH=$ORIGIN/../lib/discord-phoenix`), dynamically linked only to glibc, `libstdc++`,
  `libgcc_s`, `libm`, and `libxkbcommon`.
- Rust dependencies are statically linked (`tokio` 1.54, `reqwest` 0.12, `http` 1.5, `rusqlite` 0.40
  / SQLite 3.53.2). memory comes from glibc `malloc`/`free`, so allocations can cross between
  `libacorn.so` and Phoenix (verified at runtime by `rest/types.rs`).
- stripping leaves `.eh_frame_hdr` (~730k–800k sorted function starts) and `R_X86_64_RELATIVE`
  relocations (~1M pointers) intact, which `acorn-locate` uses for structural discovery.
- compiler inlining settings and `#[repr(Rust)]` field layouts change across builds even on the same
  `rustc`, breaking machine-code signatures, hardcoded field offsets, and adjacent `.rodata` string
  anchors.

## gateway

- every signed-in account (including silent background accounts) sends an uncompressed JSON
  `OP 2 IDENTIFY` frame on connect through `libdiscord_gateway`'s `SocketSink::start_send`, the
  second method (slot 4, offset 32) of a 4-method `dyn Sink` vtable (`size=120`, `align=8`).
- `start_send` references `"assertion failed: this.state.is_none()"`; the gateway connect function
  boxing `SocketSink` references `"gateway connect adopted the early socket"`.
- `start_send` receives `item: *mut WsMessage`, whose `Text(String)` payload holds
  `{"op": 2, "d": { "token", "properties", ... }}`. `properties` matches HTTP `x-super-properties`
  byte-for-byte apart from trailing gateway-only keys (`is_fast_connect`,
  `gateway_connect_reasons`).
- Phoenix also stores incoming gateway event handlers in two `.data.rel.ro` tables of 24-byte
  `{ name: &str, handler: fn }` entries (91 and 90 entries, 181 distinct events), though `READY` and
  `READY_SUPPLEMENTAL` bypass those tables. acorn no longer hooks them now that `IDENTIFY` gives
  both active accounts and their credentials directly.

## HTTP transport

- every API request goes through `ReqwestTransport::send(&self, request) -> Pin<Box<dyn Future>>`,
  the first method (slot 3, offset 24) of a single 5-method trait-object vtable (`size=192`,
  `align=8`).
- `send` (and a couple of functions it inlines into) references the error string
  `"a host file body needs the host's transport"`; `send` is the only vtable first method that does.
- `Request` is ~45 words, compiler-ordered. `rest/shape.rs` infers field positions from Phoenix's
  first requests:
  - `http::HeaderMap` entries `Vec` and Robin Hood index table (`http` 1.5 and 1.6 lay out
    `HeaderMap` differently, but keep the same entry and table formats, so both are located
    independently)
  - URL `String`, `http::Method` (lowest byte is `http`'s discriminant: GET=1, POST=2, PUT=3,
    DELETE=4, PATCH=8), body enum, `Arc<str>` route template (`/channels/:id/messages`)
  - stateless redirect policy `Arc<dyn Fn>` (vtable `[0, 0, 1, fn]`), monotonic request sequence,
    and per-account ID word
- every authenticated request shares the same base headers (including `authorization`,
  `x-super-properties`, and fixed `referer: https://discord.com/channels/@me`). intersecting two
  plain GETs filters out per-request headers (`x-context-properties`, `x-science-test`, etc.).
- per-account request differences:
  - `authorization` token (prefix is base64-encoded user ID)
  - `launch_signature` in `x-super-properties` (`client_launch_id` is shared across accounts;
    background accounts not yet focused omit `client_heartbeat_session_id` and have
    `client_app_state: "unfocused"`)
  - the per-account number word in `Request`
- on startup Phoenix sends ~30 GETs for the front account, but background accounts may stay silent
  for minutes (only sending `/science`). intersecting a background account's `IDENTIFY` `properties`
  keys against an observed HTTP `x-super-properties` yields its exact HTTP `x-super-properties`
  without scanning its store or hardcoding field names.
- `send`'s boxed future must be polled on `libdiscord` tokio threads, which park in libc
  `epoll_wait` (one thread at a time). `libacorn.so` interposes `epoll_wait` and registers its own
  `eventfd` on that epoll instance to poll acorn's tasks inside Phoenix's runtime.
- Rust writes minimally into the `poll` output buffer: `Pending` and stream-end write one word
  (distinguished via `0xa5` sentinel fill, waker retention, and observing a subsequent non-tag
  result); a response writes headers, status/HTTP version, and a boxed body `Stream` yielding
  `bytes::Bytes` chunks. error variants can contain heap boxes that look like streams, so a response
  is only touched once headers, table, status, and stream are all validated.

## storage and accounts

- data folder is `<channel>/phoenix/` beside `phoenix-<version>/`, or `$LIBDISCORD_DATA_DIR`.
- `accounts.json` lists signed-in accounts; `device_prefs.json` stores `desktop.main_account` (the
  last-switched main-window account; opening another account via New Window doesn't change it).
- tokens live in the keyring under service `com.discord.libdiscord.storage.integrated` and username
  `multi:<user ID>:token` (`application=rust-keyring`, `target=default`). a bare `<user ID>:token`
  only signs in the main account and, alongside `multi:`, can spawn a second client for it.
- `store/<user ID>/cache.sqlite` is SQLite 3.53.2 (`user_version = 10`), opened with
  `journal_mode = WAL`, `synchronous = NORMAL`, `auto_vacuum = INCREMENTAL`, `foreign_keys = OFF`.
  - all 21 tables except `messages` are `WITHOUT ROWID`
    `(k TEXT PRIMARY KEY NOT NULL, v BLOB NOT NULL)` with UTF-8 JSON values in `v`.
  - snowflake keys are zero-padded to 20 digits; scoped tables (`channels`, `members`,
    `channel_topics`) use `<guild_id>:<id>`, with `00000000000000000000:<channel_id>` for DMs.
- undocumented channel type `20` appears on real servers (no topic, parent, or last message);
  Phoenix strings name it an app channel (`AppChannelPage`, `APP_CHANNEL_SELECT_APPLICATION`).

## launching and updating

- the desktop entry runs `/usr/bin/discord-canary --url -- %u` (a Rust launcher binary). it reads
  `launcher.conf`, `launcher_settings.toml` (`distribution = "phoenix"`), and
  `install-state/phoenix.toml` (`next = "<version>"`), then runs
  `<channel>/phoenix-<version>/DiscordCanary`, a shell script that `exec`s `bin/discord-phoenix`.
- `LD_PRELOAD=/path/to/libacorn.so` passes through the launcher and shell wrapper untouched because
  `libacorn.so`'s `init` returns early before `leave_preload()` for any executable other than
  `discord-phoenix`. `acorn install` adds this to user `.desktop` overrides in
  `$XDG_DATA_HOME/applications/`.
- on self-restart/update, Phoenix spawns a `--phoenix-linux-relaunch` helper (or invokes
  `DISCORD_LAUNCHER_PATH`) that waits for the exiting PID and starts the new build. because
  `libacorn.so` removes itself from `LD_PRELOAD` at init, self-restarts drop acorn; surviving
  updates would require wrapping `posix_spawnp` / `pidfd_spawnp` / `execvp`.

## sandbox and protocol quirks

facts needed by `mock/` and `test/`:

- release builds (built without `libdiscord-dev`'s `dev` feature) refuse to start if endpoint
  overrides (`LIBDISCORD_API_BASE`, `LIBDISCORD_GATEWAY_URL`, `LIBDISCORD_WEB_ORIGIN`, etc.) are
  set. intercepting traffic requires DNS overrides (`/etc/hosts`) and a trusted CA
  (`SSL_CERT_FILE`).
- Phoenix connects to the gateway using JSON over `zstd-stream`, identifying with capabilities
  `1767421` and `has_client_mods: false`.
- Phoenix renders a "No Access" screen unless `READY`'s `apex_experiments` includes
  `2026-12-phoenix-app-access-desktop` (hooks still load on that screen).
- guilds in `READY` with `owner_configured_content_level: null` are dropped; that field (not
  `nsfw_level`) triggers age-restriction prompts.
- UI automation: Phoenix exposes an AccessKit tree over AT-SPI once `org.a11y.Status.IsEnabled` is
  `true` on D-Bus, with stable IDs (`chat-composer`, `rail-guild`, etc.). AT-SPI clicks work, but
  setting composer text is a no-op despite reporting success — typing requires real key events
  (`libei`).
