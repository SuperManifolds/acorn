# client mods

running acorn beside other Phoenix client mods is best effort. on Linux, `acorn install` and
`acorn uninstall` preserve existing `LD_PRELOAD` entries in `.desktop` overrides; `test/sandbox.sh`
supports `ALSO=<library>` on both Linux and macOS (after `libacorn`, or before it with
`ALSO_FIRST=1`).

## Sunbird

<https://github.com/sunbird-tools/sunbird> (EUPL-1.2). preloads a native library that locates hooks
via disassembly/signature scanning during library init, patches `ReqwestTransport::send` inline, and
swaps `SendFuture::poll` and `SocketSink::start_send` vtable slots.

- **tested:** `e2e` passes in both preload orders on Linux x86-64 (Stable and Canary) and macOS
  AArch64 (Stable, and Canary for acorn's hooks) with no request-hooking Sunbird plugins enabled,
  with Sunbird's patch health unchanged.
- **how coexistence works:**
  - Sunbird scans and swaps vtables during load, so acorn defers its pointer swaps until Phoenix's
    first event-loop wait (`epoll_wait` on Linux, `kevent` on macOS) and chains onto Sunbird's
    `SocketSink::start_send` via `memory::follow_others`.
  - Sunbird's `poll` wrapper copies the entire result buffer, hiding which words Phoenix wrote.
    acorn bypasses it for its own requests by reading Phoenix's original `poll` pointer from
    executable relocations (`runtime::original_of`).
- **caveats with HTTP plugins:** acorn's requests still pass through Sunbird's inline-hooked `send`.
  a plugin's `onRequest` can modify or hold them (a Sunbird-owned future is rejected by acorn's
  vtable check and fails the request). a plugin watching responses leaves an entry in Sunbird's
  in-flight map because acorn skips Sunbird's `poll`; Sunbird prunes entries older than 60 s once
  more than 64 accumulate.

## Phoecord

<https://github.com/Nanda070/phoecord> (GPL-3.0). ships Linux x86-64 builds (`libphoecord_loader.so`
and `phoecord launch --channel phoenix`, which preserves existing `LD_PRELOAD` and accepts
`--also`).

- **default (proxy mode):** routes Phoenix traffic through a local HTTP proxy (`HTTPS_PROXY`,
  `ALL_PROXY`, `--proxy-server`). acorn's requests share Phoenix's transport, so they pass through
  the proxy like Phoenix's own.
- **in-process mode:** hooks `send` (entry detour), `poll` (vtable swap), and gateway dispatch — the
  same surfaces as Sunbird.
- **status:** untested beside acorn.
