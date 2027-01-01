# Codebase Algorithmic & Structural Efficiency Review (`refactor.md`)

**Scope:** `crates/herdr-core` and `crates/ghostty-vt` (read-only audit; no source, config, schema, or submodule files modified).
**Recovered from:** previous gaffer Stage 1 implementer plan (run `6b36f3111c370`) and verified against the current repository checkout.

---

## Executive Summary

`herdr-core` (`hc`) is a lean terminal runtime for coding agents with a minimal safe Rust wrapper (`crates/ghostty-vt`) around upstream Ghostty's `libghostty-vt`. This review audits both workspace crates across four domains:

1. **PTY, VT & Viewer Streaming Hot Path** (`holder.rs`, `holder/output.rs`, `relay.rs`, `relay/graphics.rs`, `viewers.rs`, `wire.rs`, `stream.rs`, `stream/bridge.rs`, `crates/ghostty-vt/src/lib.rs`)
2. **Runtime State, Locking, Polling & Screen Stitching** (`runtime.rs`, `runtime/holders.rs`, `events.rs`, `wait.rs`, `input.rs`, `stitch.rs`, `notes.rs`, `foreground.rs`, `sweep.rs`, `config.rs`, `terminals.rs`, `kept.rs`)
3. **RPC, Payload Encoding, Multi-Machine & Network Sync** (`server.rs`, `api.rs`, `api/*`, `rpc.rs`, `put.rs`, `files.rs`, `exec.rs`, `machines.rs`, `remote.rs`, `remote/*`, `network.rs`, `network/*`)
4. **Module Architecture & `AGENTS.md` Structural Compliance** (file-size cap `~32 KB` / `48 KB`, OS `#[cfg]` boundary in `crates/herdr-core/src/platform/`, deciding-code vs. IO separation, and redundant internal implementations)

### Constraints Preserved Across All Recommendations

- **Global lock order (`INV-3`):** `network.view -> VtLock -> Core::state -> Core::vts -> Conn::outbox`. No recommendation introduces blocking disk, process, or socket IO under `Core::state` or `Holder::state`.
- **External contract stability (`INV-4`):** Wire framing (`wire.rs`, `holder_proto.rs`), JSON-RPC methods and OpenRPC schemas (`rpc::methods!`, `schema/*.openrpc.json`), CLI flags and exit codes (`RpcError::exit_code`), and persisted file formats (`terminals.json`, `core.json`, `machines.json`, `peers.json`, `docs.json`, `network.json`) stay unchanged.
- **Runtime scope purity (`INV-5`):** Zero multiplexer/layout concepts and zero non-OSC-7501 status heuristics.
- **Lean / KISS & zero new dependencies:** Reuses existing workspace crates (`base64 = "0.22"`, `memchr = "2"`, `aws-lc-rs = "=1.19.0"`). No speculative traits or unrequested config knobs.

---

## Prioritized Summary Index

| ID | Title | Category | Priority | Domain |
|---|---|---|---|---|
| `H-1` | Replace hand-rolled Base64 in `put.rs` / `status.rs` with `base64` crate; offload `terminal_put` disk IO | Algorithmic | High | 3 |
| `H-2` | Eliminate triple JSON parsing, unconditional `params.clone()`, and double reply serialization on RPC hot path | Algorithmic | High | 3 |
| `H-3` | Eliminate per-frame `Vec<u32>` + double 16 KiB copy in `Outbox::next_frame` and reduce `write_frames` lock/syscall churn | Algorithmic | High | 1 |
| `H-4` | Move `first_paint` / `recovery_paints` (`paint_with_reflow`) out of `Core::state`, index viewer lookup, cut `Core::output` to one lock | Algorithmic | High | 1 |
| `H-5` | Fix `Relay::feed_pty` per-escape heap churn, disabled `memchr` on Kitty APC uploads, and FFI fragmentation | Algorithmic | High | 1 |
| `H-6` | Fix active 2 Hz `oneshot::Sender` leak in `Core::foreground` and clean up per-terminal `State` maps | Algorithmic | High | 2 |
| `H-7` | Eliminate `Public::serialize` double `Value` round-trip, eager event serialization, `kept.rs` backoff storm, and `Job::Orphaned` redundant `save` | Algorithmic | High | 2 |
| `H-8` | Remove blocking disk/fsync/VT IO under `Core::state` and blocking sleeps on Tokio workers | Algorithmic | High | 2 & 3 |
| `H-9` | Eliminate `O(L^2/k)` `history.clone()` + front-`Vec::splice`, `O(R^2 * W)` `alignment`, and 200 Hz polling in `stitch.rs` | Algorithmic | High | 2 |
| `H-10` | Eliminate `O(N^2)` chain cloning in `NetworkState::replay` / `apply_entries_pure` and `O(P^2)` blocking `network.json` persistence | Algorithmic | High | 3 |
| `H-11` | Fix `O(chunks * SEEN_MAX)` output rescanning, per-chunk timer churn, and `self.changed` thundering herd in `wait.rs` | Algorithmic | High | 2 |
| `H-12` | Split the 16 non-test source files exceeding the `~32 KB` target (led by 47.4 KB `api.rs` near the 48 KB cap) | Structural | High | 4 |
| `H-13` | Consolidate all production OS `#[cfg(...)]` / `cfg!(...)` gates into `crates/herdr-core/src/platform/` | Structural | High | 4 |
| `M-1` | Fix `Holder::on_output` 2 MiB tail doubling, `Holder::serve` triple-copy, and `OutputQueue` lane/frame churn | Algorithmic | Medium | 1 |
| `M-2` | Eliminate per-32 KiB double-copy and allocation in `stream/bridge.rs` and `stream.rs` | Algorithmic | Medium | 1 |
| `M-3` | Eliminate repeated synchronous `config.toml` disk reads & TOML parsing across hot RPC/runtime paths | Algorithmic | Medium | 2 & 3 |
| `M-4` | Replace 25 ms / 50 ms polling loops in `input.rs` (`type_in`, `settle`, `interrupt`) with deadline sleep + `Notify` | Algorithmic | Medium | 2 |
| `M-5` | Eliminate `foreground.rs` redundant cloning / blocking syscalls and optimize `sweep.rs` polling & descendant closure | Algorithmic | Medium | 2 |
| `M-6` | Eliminate `O(M^3)` `member_views` / `display_name_for`, `O(M * P * T)` `apply_outgoing_machines`, and duplicate startup chain replay | Algorithmic | Medium | 3 |
| `M-7` | Cache `WebPkiServerVerifier` / `HttpClient`, support HTTP/1.1 keep-alive, and avoid double-serialization in catch-up/push | Algorithmic | Medium | 3 |
| `M-8` | Bound `Line::frames` memory, cut `mirror_event` triple-cloning, and reduce `relay_in` / `wait_children` churn | Algorithmic | Medium | 3 |
| `M-9` | Eliminate per-RPC 1 s expiry polling in `closed_future` and duplicate `netwatch::Monitor` instances | Algorithmic | Medium | 3 |
| `M-10` | Hoist `retain_ms()`, skip sorting when `<= MAX_FINISHED` in `Registry::expired`, and avoid re-parsing `Terminal::id()` | Algorithmic | Medium | 2 |
| `M-11` | Replace `O(M^2 + M * D)` stringification in `rpc::share_definitions` / `rpc::openrpc` and cache `api::openrpc()` | Algorithmic | Medium | 3 |
| `M-12` | Extract pure decision state machines / planners from IO-heavy modules (`stitch.rs`, `network/rpc.rs`, `supervisor.rs`, `remote.rs`, etc.) | Structural | Medium | 4 |
| `M-13` | Consolidate duplicate SHA-256, CSPRNG, hex, constant-time compare, atomic file writes, and `SelfHosted` mirror sync logic | Structural | Medium | 4 |
| `M-14` | Split `crates/ghostty-vt/src/lib.rs` (36,466 B) along clean `ffi.rs` / `format.rs` / `input.rs` seams | Structural | Medium | 1 |
| `L-1` | Use zero-copy `String::from_utf8` in `ghostty-vt` `plain_text` / `screen_rows` (and optionally cache key/mouse encoders) | Algorithmic | Low | 1 |
| `L-2` | Pre-size `files.rs` `text_of` read buffer, avoid 3rd pass in `lines()`, and use `memmem::Finder` in `found()` | Algorithmic | Low | 3 |
| `L-3` | Eliminate small hot-path heap allocations (`size` array in `viewers.rs`, `ahead` drain in `server.rs`) | Algorithmic | Low | 1 |
| `L-4` | Filter blank lines before `String` allocation in `notes.rs` `last_lines` and avoid cloning `key` in `unseen` | Algorithmic | Low | 2 |
| `L-5` | Consolidate small duplicated helpers (`cap_utf8`, poison-recovering `lock`, duplicate `now_ms`) | Structural | Low | 4 |
| `L-6` | Split large test files approaching the 48 KB cap (`tests/remote.rs`, `remote/tests.rs`, `tests/windows.rs`, etc.) | Structural | Low | 4 |

---

## High Priority Recommendations

### H-1: Replace hand-rolled `O(64 * N)` Base64 in `put.rs` / `status.rs` with existing `base64` crate; offload `terminal_put` disk IO

- **Category & Priority:** `Algorithmic` (Domain 3 — RPC & Payload Encoding) — **High**
- **Location:** `crates/herdr-core/src/put.rs` (`B64`, `MAX_BYTES`, `encode`, `decode`), `crates/herdr-core/src/status.rs` (`base64`, `Status::encode`), `crates/herdr-core/src/api/put.rs` (`terminal_put`, `terminal_put_chunk`), `crates/herdr-core/src/files.rs` (`write`), `crates/herdr-core/src/exec.rs` (`run`), `crates/herdr-core/src/remote/put.rs` (`forward`), `crates/herdr-core/src/resume/protocol.rs` (`decode`); `crates/herdr-core/Cargo.toml` (`base64 = "0.22"`).
- **Current Cost / Issue:** `put::decode` scans `B64.iter().position(|b| b == c)` linearly per input character (~350M–715M comparisons on an 8 MiB `MAX_BYTES` payload) directly on the 2–4 Tokio worker threads (`server.rs` clamps `worker_threads` to `2..=4`). `api/put.rs::terminal_put` also runs synchronous `put::stage` (up to 8 MiB file write) on the async worker, unlike `terminal_put_begin`/`terminal_put_chunk`/`terminal_put_finish` which use `blocking(...)`. `files::write` and `exec::run` lack pre-decode size checks (`data.len() / 4 * 3 > max + 3`), letting oversized payloads allocate and decode before failing. `status::base64` duplicates `put::encode` without `with_capacity`, and `Status::encode` performs ~12 heap allocations per record (up to `MAX_RECORDS = 256` inside `paint_state`).
- **Recommendation:**
  - Use `base64::engine::general_purpose::STANDARD` for encoding and a `const GeneralPurpose` configured with `DecodePaddingMode::Indifferent` in `put::decode` (required because `resume/protocol.rs` accepts unpadded base64 — do not use strict padded-only `STANDARD` for decoding).
  - Add pre-decode upper-bound length checks in `files::write` and `exec::run` before calling `put::decode`.
  - Wrap `put::decode` + `put::stage` in `blocking(...)` inside `api/put.rs::terminal_put` (and offload `>= 64 KiB` base64 encode/decode in `exec::run` and `remote/put.rs`).
  - Rewrite `Status::encode` to write directly into one pre-sized `String` using `STANDARD.encode_string`.
- **Trade-offs & Verification:** `DecodePaddingMode::Indifferent` strictly rejects non-canonical trailing bits and `len % 4 == 1` while keeping valid padded and unpadded base64 unchanged; zero new dependencies (`base64 = "0.22"` is already in `Cargo.toml`). Verify with `put.rs` (`base64_round_trips_and_names_are_safe`), `status.rs` (`reports_encode_back_to_what_the_parser_reads`), `resume/protocol.rs` tests, `tests/put.rs`, `tests/files.rs`, and `tests/exec.rs`.

### H-2: Eliminate triple JSON parsing, unconditional `params.clone()`, and double reply serialization on RPC hot path

- **Category & Priority:** `Algorithmic` (Domain 3 — RPC & Dispatch) — **High**
- **Location:** `crates/herdr-core/src/server.rs` (`read_frames`, `connection`, `network_hello`, `finish_handled`, `handle`), `crates/herdr-core/src/remote/route.rs` (`route`), `crates/herdr-core/src/rpc.rs` (`parse_params`, `response`, `methods!`), `crates/herdr-core/src/remote.rs` (`Line::message`, `Line::call_into`), `crates/herdr-core/src/wire.rs` (`encode`).
- **Current Cost / Issue:** Every framed channel-0 request parses JSON **3 times** (`read_frames` reply probe, `read_frames` request parse, and `handle` parse); plain `connection` parses 2–3 times; `network_hello` serializes `Value` back to `Vec<u8>` just to re-parse inside `handle`. `handle` clones `request["params"]` and `remote::route` unconditionally clones `params` (`let mut params = params.clone()`) even for local calls. Large replies (`machine.exec` up to ~9 MiB base64, `file.read` up to 8 MiB) construct a full `serde_json::Value` DOM via `serde_json::to_value`, stringify it to `String`, then copy it into `wire::encode`. Peak memory per 8 MiB call reaches ~5–6 copies (~55–70 MiB).
- **Recommendation:**
  - Parse JSON once in `read_frames` / `connection` and pass `Result<Value, serde_json::Error>` directly into `handle` (and pass `Value` directly from `network_hello`).
  - Move `params` and `id` out of `Value::Object` instead of cloning.
  - Change `remote::route` to take owned `params: Value` and return an enum `Route { Local(Value), Forward(To, Value) }`.
  - Add `wire::encode_json` that writes the 9-byte header placeholder + `serde_json::to_writer` directly into one `Vec<u8>` and patches the frame length in place.
- **Trade-offs & Verification:** Slight signature churn internal to `server.rs` / `remote/route.rs`; zero wire framing or OpenRPC schema change. Verify with `tests/m0.rs`, `tests/put.rs`, `tests/files.rs`, `tests/exec.rs`, `tests/remote.rs`, and `tests/network/main.rs`.

### H-3: Eliminate per-frame `Vec<u32>` + double 16 KiB copy in `Outbox::next_frame` and reduce `write_frames` lock/syscall churn

- **Category & Priority:** `Algorithmic` (Domain 1 — PTY, VT & Viewer Streaming Hot Path) — **High**
- **Location:** `crates/herdr-core/src/wire.rs` (`Outbox`, `Outbox::next_frame`, `CHUNK`, `HEADER`, `Outbox::data_lines`), `crates/herdr-core/src/server.rs` (`write_frames`, `connection`), `crates/herdr-core/src/holder_proto.rs` (`read`, `json_frame`), `crates/herdr-core/src/runtime.rs` (`Link::send`, `Link::input`).
- **Current Cost / Issue:** On every 16 KiB (`CHUNK`) viewer frame, `Outbox::next_frame` scans `streams` for `ending`, allocates `ready: Vec<u32>`, drains `s.pending.drain(..n).collect()` into a temporary 16 KiB `Vec<u8>`, then allocates and copies a second 16 KiB + 9 B `Vec<u8>` in `wire::encode`. `write_frames` locks `conn.outbox()` and issues `write_all` once per 16 KiB frame. On the holder->core path, `holder_proto::read` allocates a fresh 16 KiB `Vec<u8>` per `OUTPUT` frame, `holder_proto::json_frame` double-allocates, and `Link::send(&[u8])` copies every outgoing core->holder frame (`frame.to_vec()`). `Outbox::data_lines` scans up to 4 MiB byte-by-byte for `\n`.
- **Recommendation:**
  - Maintain an `ending_count` counter on `Outbox` and select the round-robin channel using zero-alloc `BTreeMap::range((Excluded(self.turn), Unbounded)).chain(self.streams.range(..=self.turn))`.
  - Add `Outbox::next_frame_into(&mut self, buf: &mut Vec<u8>)` writing the 9-byte header + `s.pending.as_slices()` directly into a reused scratch buffer in `write_frames` (optionally batching up to ~64 KiB via `write_vectored` while preserving control-frame priority).
  - Use `memchr` across `as_slices()` in `Outbox::data_lines`.
  - Add `holder_proto::read_into` (reused in `Core::holder_frames`), take owned `Vec<u8>` in `Link::send`, and write header + JSON in one `Vec<u8>` inside `holder_proto::json_frame`.
- **Trade-offs & Verification:** Retains one ~16 KiB scratch buffer per active connection / holder reader; capping `write_frames` batches at `<= 64 KiB` keeps control frames responsive. Verify with all `wire.rs` unit tests, `tests/m1.rs`, `tests/m2.rs`, and `tests/holder_output.rs`.

### H-4: Move `first_paint` / `recovery_paints` (`paint_with_reflow`) out of global `Core::state`, index viewer lookup, and cut `Core::output` to one lock

- **Category & Priority:** `Algorithmic` (Domain 1 — PTY, VT & Viewer Streaming Hot Path) — **High**
- **Location:** `crates/herdr-core/src/viewers.rs` (`Core::attach`, `Core::output`, `Core::viewer`, `Core::viewer_id`, `Core::viewer_input`, `Core::viewer_resize`, `Core::viewer_facts`, `Core::viewer_focus`, `Core::detach`, `Core::prepare_repaints`, `Core::queue_resize_paints`, `first_paint`, `recovery_paints`, `paint_state`), `crates/herdr-core/src/stitch.rs` (`StitchGuard::cleanup`), `crates/ghostty-vt/src/lib.rs` (`Terminal::paint_with_reflow`, `strip`, `alloc_call`).
- **Current Cost / Issue:**
  1. `first_paint` and `recovery_paints` call `screen.paint_with_reflow` + `screen.continuation()` **while holding global `Core::state`**. On alt-screen TUIs, `paint_with_reflow` performs a full `snapshot()` + `restore(usize::MAX)` + 2 formatter calls + 4 full-screen buffer copies (including `paint_state`'s `vec![0x18]; paint.extend(screen)`), stalling all other terminals in the daemon.
  2. `Core::viewer` / `Core::viewer_id` linearly scan ALL terminals and ALL viewers (`O(T * V)`) **twice** per keystroke/resize/focus/facts event, acquiring `Core::state` twice; `detach(Some(ch))` and `prepare_repaints` also scan all `st.viewers`.
  3. `Core::output` acquires `Core::state` twice per 16 KiB PTY chunk and runs `memchr_iter(b'\n', bytes).count()` inside `Core::state`.
- **Recommendation:**
  1. All callers already hold `VtLock` before `Core::state`. Drop `Core::state` while running `vt.screen.paint_with_reflow` + `continuation()` under `VtLock`, then briefly re-lock `Core::state` to append `paint_state` and push to `Conn::outbox` (strictly preserving `VtLock -> Core::state -> Conn::outbox`).
  2. Add a reverse index `viewer_index: HashMap<(usize, u32), u32>` on `State` (or a leaf `viewer_terms: Mutex<HashMap<u32, u32>>` on `Conn` at the `Conn::outbox` lock level to eliminate the first `Core::state` lock in `viewer_id` too).
  3. Move `memchr_iter(b'\n', bytes)` outside `Core::state`, and mirror `recovery_formats: [bool; 2]` + `win32_input` on `TerminalVt` so `Core::output` acquires `Core::state` once per chunk.
  4. In `crates/ghostty-vt`: add RAII `GhosttyBuf`, `strip_into` (with `0x1b` fast-skip), and `paint_into` (so `paint_state` writes `0x18` first without a 4th full-screen copy); cache `alt_screen()` / `rows` once and skip `Box<Hooks>` + `set_display` on the throwaway alt-screen restore.
- **Trade-offs & Verification:** Reverse index must be kept consistent in `attach`, `detach`, and `record_finish`. Verify with `viewers/tests.rs` (`holding_a_terminal_vt_lock_does_not_block_core_state`), `crates/ghostty-vt/src/tests.rs`, `tests/m2.rs`, `tests/viewer_activity.rs`, `tests/resize_negotiation.rs`, and `tests/stitch.rs`.

### H-5: Fix `Relay::feed_pty` per-escape heap churn, disabled `memchr` on Kitty APC uploads, and FFI fragmentation

- **Category & Priority:** `Algorithmic` (Domain 1 — PTY, VT & Viewer Streaming Hot Path) — **High**
- **Location:** `crates/herdr-core/src/relay.rs` (`Relay::feed_pty`, `Relay::judge`, `Relay::take_replies`, `without_resize_reports`), `crates/herdr-core/src/relay/graphics.rs` (`Parser::push`, `Answers::input`, `Answers::matches`, `expects_answer`, `Key`), `crates/herdr-core/src/runtime/holders.rs` (`Core::adopt`).
- **Current Cost / Issue:** `std::mem::take(&mut self.held)` frees and reallocates `self.held` on every single escape sequence. Once inside an APC (`\x1b_`), `self.graphics.is_ground()` is false, disabling `memchr(ESC)` for the entire multi-MB Kitty graphics upload (falling back to a byte-by-byte loop). `graphics::Parser` duplicates CSI buffering into its own `Vec<u8>`. `pass()` fragments `ghostty_terminal_vt_write` FFI calls on every SGR/CSI. `Answers::input` scans up to 4,096 `self.pending` entries *before* checking `O(1)` `partial_kitty_len() > 0`, and copies all viewer input even when unmodified. `Core::adopt` discards `relay.feed`'s 1 MiB returned `out: Vec<u8>`.
- **Recommendation:**
  - Reuse `self.held` (`.clear()`, shrinking only when capacity exceeds 4,096) and `graphics::Parser::bytes` (return `&[u8]`).
  - Re-enable `memchr(ESC)` inside APC once `overflow == true`.
  - Coalesce non-query, non-APC runs into a single `screen.write` + `out.extend_from_slice`.
  - Accept `Option<&mut Vec<u8>>` as output sink so `Core::adopt` skips copying and `Core::output` reuses a scratch buffer.
  - Check `partial_kitty_len() > 0` before scanning `pending`, and return `Cow<[u8]>` from `Answers::input` and `without_resize_reports`.
- **Trade-offs & Verification:** Coalesced fast path must stay byte-for-byte identical across split escape sequences. Verify with all 12 unit tests in `relay.rs` (including `fast_path_matches_bytewise_across_plain_queries_images_and_paste`), `relay/graphics.rs` tests, `tests/viewer_activity.rs`, and `tests/m2.rs`.

### H-6: Fix active 2 Hz `oneshot::Sender` leak in `Core::foreground` and clean up per-terminal `State` maps on exit/removal

- **Category & Priority:** `Algorithmic` (Domain 2 — Runtime State & Memory) — **High**
- **Location:** `crates/herdr-core/src/input.rs` (`Core::foreground`), `crates/herdr-core/src/foreground.rs` (`Core::watch_foreground`), `crates/herdr-core/src/runtime.rs` (`State`, `Core::record_finish`, `Core::remove`), `crates/herdr-core/src/viewers.rs` (`Core::output`).
- **Current Cost / Issue:** `Core::foreground` pushes `tx` into `st.foreground[&id]` *before* checking `let Some(link) = st.link(id) else { return -1 }`. Lost kept terminals (`is_live() && holder.is_none()`) are polled every 500 ms by `watch_foreground`, leaking 7,200 dead `oneshot::Sender`s per hour per lost kept terminal. Separately, `record_finish` and `remove` never clean up `st.stitched` (~220 KB per stitched terminal), `st.gates`, `st.queues`, `st.sends`, `st.last_output`, `st.output_seq`, `st.messages`, `st.foreground`, `st.afar_notes`, `st.image_deadlines`, or `st.last_send`, and `Core::output` leaves invalidated `st.stitched` entries resident in RAM indefinitely.
- **Recommendation:**
  - Check `st.link(id)` *before* inserting `tx` in `Core::foreground`, and skip `t.holder.is_none()` in `watch_foreground`.
  - Evict `st.stitched.remove(&id)` in `Core::output` whenever `output_seq` increments.
  - Clear all per-terminal transient maps in `record_finish` (when `!pending`) and prune `st.last_send` in `remove`.
- **Trade-offs & Verification:** Only drop `st.gates` when `!pending` so kept-terminal draft state is preserved if needed. Verify with `runtime/tests.rs::expiring_an_ended_terminals_image_wait_does_not_recreate_its_gate`, `stitch.rs::tests::cache_capture_skips_stale_sequence`, `tests/foreground.rs`, `tests/keep.rs`, and `tests/m6.rs`.

### H-7: Eliminate `Public::serialize` double `Value` round-trip, eager event serialization, `kept.rs` backoff storm, and `Job::Orphaned` redundant `save`

- **Category & Priority:** `Algorithmic` (Domain 2 — Runtime State, Events & Serialization) — **High**
- **Location:** `crates/herdr-core/src/terminals.rs` (`PRIVATE`, `Public`, `impl Serialize for Public`), `crates/herdr-core/src/events.rs` (`record`, `Core::matching`, `Core::emit_from`, `Core::deliver_event`, `Core::documents_missed`), `crates/herdr-core/src/runtime/holders.rs` (`Core::spawn_result`), `crates/herdr-core/src/kept.rs` (`Core::recover_kept`, `Core::next_kept_delay`), `crates/herdr-core/src/server.rs` (`serve` kept-recovery loop), `crates/herdr-core/src/notes.rs` (`Core::run_jobs` `Job::Orphaned`), `crates/herdr-core/src/runtime.rs` (`Core::kill`).
- **Current Cost / Issue:**
  1. `Public::serialize` builds a full `serde_json::Value` (including 19 `PRIVATE` fields), removes 19 keys, and re-serializes it; `events::record` clones `Terminal` first and serializes into a *second* `Value`. `Core::emit_from` does this unconditionally even with zero subscribers (and twice on `removed`). `Core::matching` converts all 500+ terminals before filtering. `deliver_event` eagerly serializes `plain` even for `Sink::Waiter` and computes `snapshot()` under `Conn::outbox` on framed overflow.
  2. `kept.rs::recover_kept` checks `t.is_live() && t.keep && t.holder.is_none()` without checking `restart_after_ms <= now_ms()`, so while any kept terminal is in backoff, *every* global `core.changed` notification runs `ensure_holder()` + `config::load` + `program_env().await` before discovering `ids` is empty.
  3. Every terminal exit dispatches `Job::Orphaned` -> `tokio::spawn(core.kill(&[]))`, and `Core::kill(&[])` executes a full-registry `self.save(&st)`.
- **Recommendation:**
  - Add borrowed `PublicRef<'a>(&'a Terminal)` with direct `Serialize` (~35 lines), guarded by a schema parity unit test verifying keys match `Terminal::json_schema` minus `PRIVATE`.
  - Add `Filter::matches_terminal(&Terminal)` so `matching` and `emit_from` filter before serializing; skip serialization when `subs.is_empty()` or only `Sink::Waiter`s match; move framed overflow `snapshot()` outside `conn.with`.
  - Guard `recover_kept` with `restart_after_ms <= now_ms()` and wake the recovery loop with a dedicated `kept_due: Notify` instead of global `core.changed`.
  - Guard `if !kids.is_empty()` in `notes.rs` and `if ids.is_empty() { return; }` in `Core::kill`.
- **Trade-offs & Verification:** Direct `PublicRef` adds one small struct with compile-time field checking; parity test prevents drift from `PRIVATE`. Verify with `tests/m0.rs`, `tests/m3.rs`, `tests/settings.rs`, `tests/keep.rs`, and `tests/m6.rs`.

### H-8: Remove blocking disk/fsync/VT IO under global `Core::state` and blocking sleeps on Tokio workers

- **Category & Priority:** `Algorithmic` (Domains 2 & 3 — Locking & Synchronous Disk IO) — **High**
- **Location:** `crates/herdr-core/src/runtime.rs` (`Core::record_finish`, `Core::prune`, `Core::remove`, `Core::wait_for_sweeps`, `Core::goodbye`, `Core::saved_screen_text`), `crates/herdr-core/src/runtime/holders.rs` (`Core::take_over`, `Core::adopt`), `crates/herdr-core/src/notes.rs` (`Core::note_for`, `Core::type_note`, `last_lines`), `crates/herdr-core/src/kept.rs` (`Core::recover_kept`), `crates/herdr-core/src/api/doc.rs` (`doc_set`), `crates/herdr-core/src/api.rs` (`machine_add`, `machine_rename`, `machine_rm`), `crates/herdr-core/src/remote/peers.rs` (`save_peers`), `crates/herdr-core/src/paths.rs` (`write_atomic`).
- **Current Cost / Issue:**
  1. `api/doc.rs::doc_set`, `api.rs::machine_*`, and `remote/peers.rs::save_peers` hold global `Core::state` across `write_atomic` -> `file.sync_all()` (`fsync`: 1–20+ ms daemon-wide freeze).
  2. `record_finish` holds `VtLock` + `Core::state` across `write_atomic` (even for `--rm` terminals immediately deleted lines later), `fs::remove_dir_all`, and `prune()` calling `self.save(st)` (`serde_json::to_vec(&st.reg)`) `K` times in a loop (`O(K * T)`).
  3. `Core::adopt` holds `Core::state` across `N` snapshot reads, `N` `config.toml` parses, `Screen::restore`, and full PTY tail VT replays.
  4. `notes::note_for` calls `saved_screen_text` (disk read + `config.toml` parse + `Screen::restore`) under `Core::state` (and parent `VtLock` inside `type_note`).
  5. `wait_for_sweeps` calls `std::thread::sleep(25ms)` (up to 6 s) and `goodbye` calls blocking socket/channel IO directly on Tokio worker threads.
- **Recommendation:**
  - Separate in-memory mutations from disk IO: return `(snapshot, cleanup_paths)` from `record_finish` / `remove` (skip snapshot write when `rm == true`); deduplicate `prune` + `save` to one save per batch.
  - Offload `write_atomic` in `doc_set` (using a dedicated `docs_io: tokio::sync::Mutex<()>` to preserve CAS atomicity), `machines::save`, and `save_peers` to `spawn_blocking` outside `Core::state`.
  - Split `adopt` into locked metadata read -> off-lock restore/replay -> locked commit.
  - Pre-read finished child snapshots outside locks in `notes.rs`.
  - Make `wait_for_sweeps` await `self.changed` and run `goodbye` via `spawn_blocking`.
- **Trade-offs & Verification:** Preserves `INV-3` and `INV-4`; dedicated `docs_io` mutex avoids serializing unrelated state operations during document `fsync`. Verify with `runtime/tests.rs::a_blocked_registry_write_does_not_hold_the_core_lock`, `tests/docs.rs`, `tests/machines.rs`, `tests/persistence.rs`, `tests/reconnect.rs`, `tests/ghosts.rs`, and `tests/m6.rs`.

### H-9: Eliminate `O(L^2/k)` `history.clone()` + front-`Vec::splice`, `O(R^2 * W)` `alignment`, and 200 Hz polling in `stitch.rs`

- **Category & Priority:** `Algorithmic` (Domain 2 — Screen Stitching) — **High**
- **Location:** `crates/herdr-core/src/stitch.rs` (`identities`, `has_scrollbar`, `similar`, `alignment`, `merge_up`, `bridge`, `Core::scroll_and_read`, `Core::settled`, `Core::next_page`, `Core::quiet_page`).
- **Current Cost / Issue:** `scroll_and_read` clones the entire `history: Vec<String>` on every scroll step and intermediate frame (~200,000+ `String` allocations / ~40 MB copied for 1,000 lines), and `merge_up` / `bridge` call `history.splice(0..at, ...)` shifting all `O(L)` elements at the front on every step. `alignment` is `O(R^2 * W)` with `HashMap<String, usize>` cloning; `identities` allocates 2 `String`s per row and is called up to 3x per frame. `settled` / `next_page` poll at 200 Hz (`sleep(5ms)`) acquiring `VtLock` + `Core::state`, then drop and re-acquire `VtLock` for `self.rows(id)`.
- **Recommendation:**
  - Split `merge_up` into read-only `plan_merge` + in-place `apply_edit` (zero `history.clone()` calls) backed by a `VecDeque<String>` (`O(R)` front splice).
  - Borrow `Vec<&str>` in `identities` and `HashMap<&str, usize>` in `alignment`, testing only candidate shifts derived from unique anchors (`O(R * W)` common case).
  - Read `screen_rows()` under the same `VtLock` check and replace 5 ms spin-sleep with exact remaining-time sleep + `Notify`.
- **Trade-offs & Verification:** Candidate-shift pruning is mathematically equivalent because every valid alignment requires at least one unique anchor. Verify with all 19 unit tests in `stitch.rs` and all 14 integration tests in `tests/stitch.rs`.

### H-10: Eliminate `O(N^2)` chain cloning in `NetworkState::replay` / `apply_entries_pure` and `O(P^2)` blocking `network.json` persistence

- **Category & Priority:** `Algorithmic` (Domain 3 — Network Sync & Chain Replay) — **High**
- **Location:** `crates/herdr-core/src/network/chain.rs` (`ChainEntry::entry_hash`, `NetworkState::apply_with_meta`, `NetworkState::replay`, `MAX_CHAIN_ENTRIES`, `MAX_MEMBERS`), `crates/herdr-core/src/network/sync.rs` (`apply_entries_pure`, `apply_committed_entries_from`, `pull_chain_pages`, `persist_view`, `process_peer_hello`), `crates/herdr-core/src/network/store.rs` (`acquire_lock_blocking`, `save_matching_network`, `record_removed_keys`), `crates/herdr-core/src/network/supervisor.rs`, `crates/herdr-core/src/network/rpc.rs`, `crates/herdr-core/src/network/join.rs`.
- **Current Cost / Issue:**
  1. `NetworkState::replay` clones the full `NetworkState` on every one of up to 10,000 entries (`O(N * (M + R)) = O(N^2)`); `entry_hash` allocates `signing_bytes` even though SHA-256 streams slices.
  2. `apply_entries_pure` runs **under the `network.view` mutex**, cloning the entire `existing` chain (`existing.to_vec()`, up to 4 MiB) on *every* incoming sync batch, scanning all payload lengths, cloning `NetworkState` per entry, running `O(M + R)` `record_removed_keys` per entry, and verifying up to 256 Ed25519 signatures synchronously under lock.
  3. `save_matching_network` uses blocking `std::thread::sleep(15ms)` (up to 5 s) directly on Tokio workers in multiple async callers, deserializes ALL 10,000 `ChainEntry`s in `network.json` just to compare `network_id`/`key`, and writes + `fsync`s the full file — called once per page inside `pull_chain_pages` (`O(P^2)` disk IO, ~40 `fsync`s).
- **Recommendation:**
  - Add `NetworkState::apply_in_place` (validate before mutating) and zero-alloc streaming `entry_hash`.
  - Avoid `existing.to_vec()` in `apply_entries_pure`, track `chain_bytes` incrementally, use `applied.revoked` in `O(1)`, and pre-verify Ed25519 signatures before acquiring `network.view`.
  - In `save_matching_network`, deserialize only a minimal `{ version, network_id, key }` header to check ownership, run persistence via `spawn_blocking`, and persist once at the end of `pull_chain_pages` (keeping immediate persist for `own_removed` / `Equivocated`).
- **Trade-offs & Verification:** Keeps `network.json` schema and crash-idempotency intact. Verify with `network/chain/tests.rs`, `network/sync.rs` tests, `network/store.rs` tests, `tests/network/main.rs`, and `tests/network/self_hosted.rs`.

### H-11: Fix `O(chunks * SEEN_MAX)` output rescanning, per-chunk timer churn, and `self.changed` thundering herd in `wait.rs`

- **Category & Priority:** `Algorithmic` (Domain 2 — Wait & Output Matching) — **High**
- **Location:** `crates/herdr-core/src/wait.rs` (`SEEN_MAX`, `text_of`, `strip`, `Core::wait`).
- **Current Cost / Issue:** `seen.contains(needle)` rescans up to 64 KiB from byte 0 on every PTY output chunk; `text_of` and `strip` allocate per chunk; `tokio::time::sleep_until(deadline)` re-registers a timer inside the `loop` on every event/chunk; every `waiter.is_some()` wait wakes on *every* global `core.changed` event (`O(W)` herd); early-return waits subscribe and unsubscribe needlessly.
- **Recommendation:**
  - Check immediate-return conditions under the first lock before registering any subscription.
  - Prebuild `memchr::memmem::Finder` and search only starting from `prev_len.saturating_sub(needle.len().saturating_sub(1))`, appending stripped text directly into `seen`.
  - Pin `sleep_until(deadline)` outside the `loop`.
  - Add a dedicated `messages_changed: Notify` on `Core`.
- **Trade-offs & Verification:** UTF-8 is self-synchronizing, so `memmem` byte search is exact without false matches. Verify with `wait.rs` unit tests, `runtime/tests.rs::a_wait_leaves_nothing_registered_however_it_ends`, `tests/m5.rs`, and `tests/m6.rs`.

### H-12: Split the 16 non-test source files exceeding `~32 KB` (led by 47.4 KB `api.rs` near the 48 KB cap)

- **Category & Priority:** `Structural` (Domain 4 — `AGENTS.md` File-Size Compliance) — **High**
- **Location:** Top 11 files above 36 KB (all 16 files >32 KB plus watchlist and test files are tabulated in Appendix A with exact `wc -c` counts):
  - `crates/herdr-core/src/api.rs` (**47,355 B**, 997 L — 98.7% of 48 KB cap)
  - `crates/herdr-core/src/network/supervisor.rs` (**45,915 B**, 1,125 L — 95.7%)
  - `crates/herdr-core/src/network/sync.rs` (**44,244 B**, 1,071 L — 92.2%)
  - `crates/herdr-core/src/remote.rs` (**43,875 B**, 1,045 L — 91.4%)
  - `crates/herdr-core/src/network/client.rs` (**42,553 B**, 1,071 L — 88.7%)
  - `crates/herdr-core/src/stitch.rs` (**41,205 B**, 980 L — 85.8%)
  - `crates/herdr-core/src/platform/windows.rs` (**40,502 B**, 1,016 L — 84.4%)
  - `crates/herdr-core/src/platform/unix.rs` (**39,796 B**, 1,086 L — 82.9%)
  - `crates/herdr-core/src/network/rpc.rs` (**39,037 B**, 906 L — 81.3%)
  - `crates/herdr-core/src/cli.rs` (**37,450 B**, 930 L — 78.0%)
  - `crates/ghostty-vt/src/lib.rs` (**36,466 B**, 917 L — 76.0%; detailed in `M-14`)
- **Current Cost / Issue:** `AGENTS.md` targets `~32 KB` with a hard cap of `48 KB` because read tools stop near 50 KB. Sixteen non-test files exceed 32 KB, and `api.rs` (47,355 B) and `network/supervisor.rs` (45,915 B) are within ~1–2 KB of truncating reads.
- **Recommendation:** Split along existing cohesive functional seams (preserving `rpc::methods!` single-table generation and re-exports):
  - `api.rs` -> keep `rpc::methods!` / `dispatch` / `openrpc` in `api.rs`; move `machine_*` handlers to `api/machines.rs`, `terminal_*` inspection/list handlers to `api/terminals.rs`, `server_*` / `rpc_discover` to `api/server.rs`.
  - `network/supervisor.rs` -> extract mirror polling/replay (`mirror.rs`), peer ticket refresh (`tickets.rs`), and `SelfHosted` sync helpers (`M-13`).
  - `network/sync.rs` -> extract `apply_entries_pure` / validation (`validate.rs`) and catch-up / push transport (`transfer.rs`).
  - `remote.rs` -> extract `mirror_events` / `mirror_event` / `rename_mirror` (`remote/mirror.rs`) and `Line` supervision (`remote/line.rs`).
  - `network/client.rs` -> split HTTP/1.1 framing/keep-alive (`http.rs`) from API client methods (`client.rs`).
  - `stitch.rs` -> pair with `M-12`: pure `ScrollSession` / alignment algorithm (`stitch/align.rs`) and async `Core` scroll/settle driver (`stitch.rs`).
  - `platform/windows.rs`, `platform/unix.rs`, `platform/systemd.rs` -> split along process-inspection, PTY/IPC, and service-lifecycle seams (keeping one uniform `platform::` API).
  - `network/rpc.rs` -> extract invite/access planners (`M-12`) to `network/rpc/plan.rs`.
  - `cli.rs` -> split subcommand argument definitions from dispatch.
- **Trade-offs & Verification:** Pure code motion with zero runtime/API change; do not fragment small cohesive modules under 32 KB. Verify with `just check`, `cargo test -p herdr-core --test m0` (without `HC_UPDATE_SCHEMA=1`), `cargo test -p ghostty-vt`, and `wc -c`.

### H-13: Consolidate all production OS `#[cfg(...)]` / `cfg!(...)` gates into `crates/herdr-core/src/platform/`

- **Category & Priority:** `Structural` (Domain 4 — `AGENTS.md` Platform Boundary) — **High**
- **Location:** 11 production source files outside `crates/herdr-core/src/platform/` containing 40 `#[cfg]` + 7 `cfg!` sites (full breakdown in Appendix B): `foreground.rs` (9), `sweep.rs` (14), `machines.rs` (8), `client.rs` (4), `locale.rs` (3), `releases.rs` (3), `exec.rs` (2), `files.rs` (1), `kept.rs` (1), `cli/output.rs` (1), and `remote/route.rs` (1).
- **Current Cost / Issue:** `AGENTS.md` requires OS-specific gating to live exclusively in `crates/herdr-core/src/platform/` (`unix.rs`, `windows.rs`) behind one interface so shared code has no `#[cfg]` of its own. Current OS-specific syscalls, `/proc` parsing, `proc_pidinfo`/`KERN_PROCARGS2`, `CoreFoundation` FFI, Win32 PEB reading, and `CREATE_NO_WINDOW` flags are scattered across 11 shared modules. (Test-only `#[cfg]` blocks inside `mod tests` are excluded — those are valid per `AGENTS.md`.)
- **Recommendation:** Expose uniform `platform::` helpers and delegate to them:
  - Process / sweep: `process_info`, `process_cwd`, `process_clock_now`, `live_processes`, `process_environ`, `kill_pid`
  - Child / SSH: `hide_child_window`, `configure_ssh_control`, `ssh_login_hint`
  - Runtime / FS / update: `binary_build_id`, `spawn_service_job`, `default_lang`, `tar_program`, `apply_exec_args`, `open_temp_file`
  - Reuse existing `platform::CONPTY` in `kept.rs` instead of `cfg!(windows)`.
  - Replace `releases.rs` `sha256` subprocess / Win32 branch with `aws_lc_rs::digest` (see `M-13`).
- **Trade-offs & Verification:** Keeps shared modules 100% OS-agnostic and makes Windows cross-clippy catch interface drift immediately. Verify with a `git grep` audit outside `platform/` (excluding `mod tests`), `just lint` (includes Windows cross-clippy), and native OS integration tests.

---
## Medium Priority Recommendations

### M-1: Fix `Holder::on_output` 2 MiB tail doubling, `Holder::serve` triple-copy of 1 MiB tails, and `OutputQueue` lane/frame churn

- **Category & Priority:** `Algorithmic` (Domain 1 — PTY, VT & Viewer Streaming Hot Path) — **Medium**
- **Location:** `crates/herdr-core/src/holder.rs` (`TAIL_BYTES`, `Holder::on_output`, `Holder::serve`, `Holder::write_to_core`), `crates/herdr-core/src/holder/output.rs` (`OutputQueue::push_output`, `OutputQueue::next`, `OutputQueue::complete`).
- **Current Cost / Issue:** Appending before draining in `Holder::on_output` doubles `t.tail` capacity from 1 MiB to 2 MiB per terminal. `Holder::serve` copies the 1 MiB tail three times while holding `Holder::state`. `Holder::write_to_core` allocates a fresh frame buffer on every write, and `OutputQueue` tears down and reallocates idle `Lane` entries during normal bursts.
- **Recommendation:** Drain `t.tail` *before* extending (capping per-terminal RSS at 1 MiB); stream `as_slices()` `(a, b)` directly into a pre-reserved `out` buffer in `Holder::serve` (one copy instead of three); reuse a single `frame: Vec<u8>` in `write_to_core`; retain idle `Lane`s in `OutputQueue` until explicit `retire(id)`.
- **Trade-offs & Verification:** Keeps empty `Lane` shell per active terminal until exit (negligible bytes). Verify with `holder/output.rs` unit tests, `tests/holder_output.rs`, and `tests/m1.rs`.

### M-2: Eliminate per-32 KiB double-copy and allocation in `stream/bridge.rs` and `stream.rs`

- **Category & Priority:** `Algorithmic` (Domain 1 — PTY, VT & Viewer Streaming Hot Path) — **Medium**
- **Location:** `crates/herdr-core/src/stream/bridge.rs` (`relay`, `command`, `local`), `crates/herdr-core/src/stream.rs` (`frame`, `output`, `MAX`).
- **Current Cost / Issue:** Each 32 KiB (`MAX`) binary stream chunk is read into one buffer and then copied into a freshly allocated `Vec<u8>` with a 9-byte wire header prepended.
- **Recommendation:** Allocate a single reusable `wire::HEADER + MAX` buffer per bridge loop, read directly into `&mut buf[wire::HEADER..]`, and write the 9-byte frame header in place via `wire::write_header`.
- **Trade-offs & Verification:** Retains one ~32 KiB buffer per active stream bridge. Verify with `stream/bridge.rs` tests, `stream/tests.rs`, `tests/tcp_fallback.rs`, and `tests/remote.rs`.

### M-3: Eliminate repeated synchronous `config.toml` disk reads & TOML parsing across hot RPC/runtime paths

- **Category & Priority:** `Algorithmic` (Domains 2 & 3 — Config Reloading) — **Medium**
- **Location:** `crates/herdr-core/src/config.rs` (`load`, `delivery`), `crates/herdr-core/src/runtime.rs` (`Core::settings`, `Core::history_bytes`), `crates/herdr-core/src/input.rs` (`Core::type_in`, `draft_timeout`), `crates/herdr-core/src/notes.rs` (`Core::tagged`, `Core::notes_on`, `Core::type_note`), `crates/herdr-core/src/api/waiting.rs` (`wait_timeout`), `crates/herdr-core/src/api/run.rs` (`terminal_run`, `start`), `crates/herdr-core/src/remote/route.rs` (`dialed`, `deadline_for`, `forward_to`), `crates/herdr-core/src/remote/put.rs` (`forward`).
- **Current Cost / Issue:** Every `send`, `keys`, `interrupt`, `wait`, `run`, `adopt`, `recover_kept`, and routed RPC synchronously opens, reads, and TOML-parses `config.toml` on the request path (and some call paths parse it multiple times).
- **Recommendation:** Skip `draft_timeout` lookup in `Core::type_in` when `!submits`; thread already-loaded `Config` / `history_bytes` through `adopt`, `recover_kept`, `type_note`, and `terminal_run`; cache `(Option<FileFingerprint>, Arc<Config>)` on `Core` keyed by metadata `(modified, len, ino/ctime)` so edits still reload immediately without reading or parsing unchanged files.
- **Trade-offs & Verification:** One `stat` call per lookup instead of open+read+TOML-parse; preserves instant config reload semantics without adding any config knobs. Verify with `config.rs` tests, `tests/settings.rs`, `tests/m4.rs`, and `tests/m6.rs`.

### M-4: Replace 25 ms / 50 ms polling loops in `input.rs` (`type_in`, `settle`, `interrupt`) with deadline sleep + `Notify`

- **Category & Priority:** `Algorithmic` (Domain 2 — Input Gating) — **Medium**
- **Location:** `crates/herdr-core/src/input.rs` (`Core::type_in`, `Core::settle`, `Core::interrupt`, `Gate::viewer_from`).
- **Current Cost / Issue:** Waiting up to 60 s for a draft gate causes up to 4,800 `Core::state` lock acquisitions. The inner `keys` loop acquires `VtLock` + `Core::state` at 40 Hz. `settle` calls `env_ms("HC_SETTLE_MS", 800)` *inside* `self.lock()` every 50 ms.
- **Recommendation:** Add `gate_changed: Notify` on `Core` (notified on human input and terminal exit); check remaining `left` duration under `Core::state` *before* acquiring `VtLock`; fetch `queues` and `sends` in a single lock (reading `sends` only when `submits`); hoist `env_ms` outside the loop in `settle`.
- **Trade-offs & Verification:** Eliminates idle wakeups and cuts worst-case lock traffic during human typing. Verify with `input/tests.rs`, `tests/m4.rs`, and `tests/m6.rs`.

### M-5: Eliminate `foreground.rs` redundant cloning / blocking syscalls and optimize `sweep.rs` polling & descendant closure

- **Category & Priority:** `Algorithmic` (Domain 2 — Foreground Inspection & Process Sweeping) — **Medium**
- **Location:** `crates/herdr-core/src/foreground.rs` (`Core::watch_foreground`, `procargs_raw`, `process_cwd`), `crates/herdr-core/src/sweep.rs` (`sweep`, `members`, `processes`, `environ`).
- **Current Cost / Issue:** `watch_foreground` clones `Foreground` (`argv`, `name`, `cwd`) every 500 ms even when unchanged, collects `live` just to test `.is_empty()`, and executes blocking `/proc`, `sysctl`, or `ReadProcessMemory` syscalls serially on Tokio worker threads. On macOS, `procargs_raw` parses `argc` `String`s and copies `env` even when `sweep::environ` only needs `env`. On Windows, `process_cwd` runs full `about()`. `sweep` performs up to 120 full process-table scans in 3 s, and `members` executes an `O(P * D)` closure loop even when `set.is_empty()`.
- **Recommendation:** Guard state updates on `foreground_changed`; reuse the `KERN_PROCARGS2` scratch buffer and add a targeted `process_environ` helper; offload each tick's OS inspection via `spawn_blocking`; check whether known `pids` are still alive before running a full `members()` rescan; replace the `O(P * D)` loop in `members` with an `O(P)` `ppid -> children` BFS (and return immediately when `set.is_empty()`).
- **Trade-offs & Verification:** Preserves 500 ms foreground freshness and sweep semantics while freeing Tokio workers. Verify with `foreground.rs` tests, `tests/foreground.rs`, `sweep.rs` tests, and `tests/ghosts.rs`.

### M-6: Eliminate `O(M^3)` `member_views` / `display_name_for`, `O(M * P * T)` `apply_outgoing_machines`, and duplicate startup chain replay

- **Category & Priority:** `Algorithmic` (Domain 3 — Network Views & Reconciliation) — **Medium**
- **Location:** `crates/herdr-core/src/network/store.rs` (`LocalNetwork::display_name_for`), `crates/herdr-core/src/network.rs` (`format_scope`, `member_views`, `apply_outgoing_machines`, `disambiguate_machine_name`), `crates/herdr-core/src/network/rpc.rs` (`merge_machine_views`), `crates/herdr-core/src/network/supervisor.rs` (`reload`, `run`), `crates/herdr-core/src/network/join.rs` (`verify_join_chain`).
- **Current Cost / Issue:** `member_views` calls `display_name_for` repeatedly over all members (`O(M^3)` total). `apply_outgoing_machines` scans peers and terminals inside the member loop under dual locks (`O(M * P * T)`). Startup replays the chain twice across `seed_machines` and `run`, and `verify_join_chain` does a second pass to check `added_by_admin`.
- **Recommendation:** Precompute `name -> count` and an `EndpointId -> String` display map once in `member_views` and `apply_outgoing_machines`; precompute `ssh_claimed_names` in one `O(P + T)` pass before the member loop; pass the replayed `NetworkState` from `seed_machines` into `run`; check `added_by_admin` during `verify_join_chain`'s single replay pass.
- **Trade-offs & Verification:** Identical disambiguated names and reconciliation results, drastically lower CPU/lock time on larger networks. Verify with `network/store.rs`, `network.rs`, `network/rpc.rs`, `network/join.rs`, `tests/network/main.rs`, and `tests/network/app_plumbing.rs`.

### M-7: Cache `WebPkiServerVerifier` / `HttpClient`, support HTTP/1.1 keep-alive, and avoid double-serialization in catch-up/push

- **Category & Priority:** `Algorithmic` (Domain 3 — Network HTTP & Sync Catch-Up) — **Medium**
- **Location:** `crates/herdr-core/src/network/client.rs` (`HttpClient::from_base`, `send`, `dispatch`), `crates/herdr-core/src/network/net.rs` (`HostTlsVerifier::new`), `crates/herdr-core/src/network/supervisor.rs` (`poll_mirror_once`), `crates/herdr-core/src/network/rpc.rs` (`replay_entries_to_mirror`), `crates/herdr-core/src/network/sync.rs` (`catchup_entries_for`, `push_entries_to_peers`).
- **Current Cost / Issue:** Constructing `HostTlsVerifier` / `HttpClient` per call rebuilds TLS verifier state and opens a fresh TCP+TLS connection on every mirror poll and chain page. `catchup_entries_for` serializes entries just to measure batch size, and `push_entries_to_peers` re-serializes the same payload once per peer.
- **Recommendation:** Cache `Arc<WebPkiServerVerifier>` per `CryptoProvider` in a `LazyLock` and cache `HttpClient` on `Network`; add optional HTTP/1.1 keep-alive reuse for multi-page `pull_chain_pages` and `replay_entries_to_mirror`; slice `entries.get(start_rev as usize..)` with a counting `io::Write` in `catchup_entries_for`, and pre-encode `Arc<[u8]>` once in `push_entries_to_peers`.
- **Trade-offs & Verification:** Keep-alive connections must still respect idle timeouts and reset cleanly on broken pipes. Verify with `network/client.rs`, `network/net.rs`, `network/sync.rs`, `tests/network/cloud.rs`, and `tests/network/self_hosted.rs`.

### M-8: Bound `Line::frames` memory, cut `mirror_event` triple-cloning, and reduce `relay_in` / `wait_children` lock & clone churn

- **Category & Priority:** `Algorithmic` (Domain 3 — Mirror & Remote Line Lifecycle) — **Medium**
- **Location:** `crates/herdr-core/src/remote.rs` (`Line::frames`, `hold`, `mirror_events`, `mirror_event`, `rename_mirror`), `crates/herdr-core/src/remote/viewers.rs` (`relay_in`), `crates/herdr-core/src/api/waiting.rs` (`wait_children`), `crates/herdr-core/src/api.rs` (`terminal_list`, `server_status`).
- **Current Cost / Issue:** `Line::frames` can grow without strict `MAX_CONTROL` byte accounting. `mirror_events` allocates per-line `to_vec()` slices, and `mirror_event` triple-clones + double-walks mirrored `Value` entries. `wait_children` deep-clones all child `Terminal` structs on every `core.changed` wakeup. `terminal_list` calls `serde_json::to_value(&p)` inside `machines.iter().map(...)`.
- **Recommendation:** Enforce `MAX_CONTROL` byte accounting on `Line::frames` (triggering `line.retired` when exceeded); iterate `done.split(|b| *b == b'\n')` without per-line `to_vec()`; store `(Value, usize)` cached byte sizes in `st.mirrors` to mutate in place (one clone + one walk instead of three clones + two walks); evaluate `wait_children` over borrowed `&Terminal` references inside `core.lock()`; hoist `serde_json::to_value(&p)` outside `machines.iter().map(...)` in `terminal_list`.
- **Trade-offs & Verification:** Cached byte size in `st.mirrors` must update whenever a mirror entry mutates. Verify with `remote/tests.rs`, `tests/remote.rs`, `tests/m3.rs`, `tests/m4.rs`, and `tests/exec.rs`.

### M-9: Eliminate per-RPC 1 s expiry polling in `closed_future` and duplicate `netwatch::Monitor` instances

- **Category & Priority:** `Algorithmic` (Domain 3 — Network Timers & Netwatch) — **Medium**
- **Location:** `crates/herdr-core/src/network/links.rs` (`closed_future`), `crates/herdr-core/src/network/supervisor.rs` (`run`), `crates/herdr-core/src/network/net.rs` (`wait_network_change`, `watch_network`), `crates/herdr-core/src/network/rpc.rs` (`leave`).
- **Current Cost / Issue:** `closed_future` polls every 1 s per in-flight RPC to detect link expiry. `supervisor.rs` runs duplicate OS network-change watchers (`watch_network` + `net_watch_trigger`).
- **Recommendation:** Sleep for `exp.saturating_sub(clock()).min(30)` (or share one per-`Peer` expiry task) inside `closed_future`; consolidate `watch_network` and `net_watch_trigger` into one `netwatch::netmon::Monitor` instance that notifies `network.poll_now` directly.
- **Trade-offs & Verification:** Keeps expiry latency accurate while cutting background wakeups and OS watcher handles. Verify with `network/links/tests.rs`, `network/net.rs`, `network/supervisor/tests.rs`, and `tests/network/main.rs`.

### M-10: Hoist `retain_ms()`, skip sorting when `<= MAX_FINISHED` in `Registry::expired`, and stop re-parsing `Terminal::id()`

- **Category & Priority:** `Algorithmic` (Domain 2 — Registry Retention & IDs) — **Medium**
- **Location:** `crates/herdr-core/src/terminals.rs` (`Terminal::id`, `address`, `id_shaped`, `parse_id`, `Registry::expired`, `MAX_FINISHED`), plus `.values().map(Terminal::id)` callers in `foreground.rs`, `kept.rs`, `notes.rs`, `runtime.rs`, and `runtime/holders.rs`.
- **Current Cost / Issue:** `Registry::expired` invokes `retain_ms()` inside its filter closure (up to 500 `std::env::var` calls per `terminal.list` / `record_finish`) and allocates + sorts finished entries even when `finished_count <= MAX_FINISHED`. Several callers iterate `terminals.values()` and re-parse `Terminal::id()` instead of reading the `BTreeMap<u32, Terminal>` key directly.
- **Recommendation:** Hoist `let retain = retain_ms();` outside the closure in `Registry::expired`; skip allocating and sorting when `finished_count <= MAX_FINISHED`; iterate `terminals.iter()` for `(&id, t)` directly; format `address(n)` using a stack buffer and parse IDs via a small LUT in `parse_id`.
- **Trade-offs & Verification:** None; trivial local simplification. Verify with all 7 unit tests in `terminals.rs`.

### M-11: Replace `O(M^2 + M * D)` stringification in `rpc::share_definitions` / `rpc::openrpc` and cache `api::openrpc()`

- **Category & Priority:** `Algorithmic` (Domain 3 — OpenRPC Schema Generation) — **Medium**
- **Location:** `crates/herdr-core/src/rpc.rs` (`openrpc`, `share_definitions`), `crates/herdr-core/src/api.rs` (`openrpc`, `rpc_discover`).
- **Current Cost / Issue:** `rpc::share_definitions` repeatedly stringifies and scans schema JSON trees (`O(M^2 + M * D)`), and `rpc_discover` rebuilds the entire OpenRPC document on every call even though it is static for the lifetime of the binary.
- **Recommendation:** Walk `Value` once to collect `$ref` targets into a `HashSet<String>` and rewrite `#/$defs/` -> `#/components/schemas/` in place; cache `api::openrpc()` in `std::sync::LazyLock<serde_json::Value>`.
- **Trade-offs & Verification:** One-time static memory cache (~tens of KiB) for the OpenRPC document. Verify with `tests/m0.rs` (bit-identical OpenRPC schema check).

### M-12: Extract pure decision state machines / planners from IO-heavy modules

- **Category & Priority:** `Structural` (Domain 4 — Deciding-Code vs. IO Separation) — **Medium**
- **Location:** `crates/herdr-core/src/stitch.rs` (`Core::scroll_and_read`), `crates/herdr-core/src/network/rpc.rs` (`create_invite_rpc`, `cancel_invite_rpc`, `set_access_rpc`, `set_relays_rpc`), `crates/herdr-core/src/network/supervisor.rs` (`run`, `mirror_poll_loop`, `ticket_refresh_cycle`), `crates/herdr-core/src/remote.rs` (`supervise`, `mirror_replace`, `mirror_event`, `from_machine`), `crates/herdr-core/src/machines.rs` (`dial_once`), `crates/herdr-core/src/network/login.rs` (`start_hosted`), `crates/herdr-core/src/server.rs` (`load_identity`).
- **Current Cost / Issue:** Per `AGENTS.md` ("Deciding code stays separate from IO, so it tests without processes"), authorization checks, retry/backoff state machines, scroll termination decisions, and dial-failure classification are currently interleaved with async sockets, disk writes, and subprocess calls, forcing slow integration tests to cover branch logic.
- **Recommendation:** Extract focused, zero-IO planners with no new traits: `ScrollSession` (`stitch.rs`), `plan_invite` / `plan_access_ops` (`network/rpc.rs`), `MirrorTable` / `authorize_callback` (`remote.rs`, `network/supervisor.rs`), `classify_dial_failure` (`machines.rs`), `decide_login_start` (`network/login.rs`), and `resolve_identity` (`server.rs`).
- **Trade-offs & Verification:** Pairs naturally with `H-12` file splits. Verify with new fast, process-free unit tests per extracted planner plus existing integration suites (`tests/stitch.rs`, `tests/network/*`, `tests/remote.rs`, `tests/machines.rs`).

### M-13: Consolidate duplicate SHA-256, CSPRNG, hex, constant-time compare, atomic file writes, and `SelfHosted` mirror sync logic

- **Category & Priority:** `Structural` (Domain 4 — Redundant Implementations) — **Medium**
- **Location:**
  - **SHA-256:** `crates/herdr-core/src/releases.rs` (`sha256` calling `sha256sum`/`shasum` on Unix and `platform::sha256` on Windows) + `crates/herdr-core/src/platform/windows.rs` (`sha256`, sole caller is `releases.rs`) vs. existing `aws_lc_rs::digest::{Context, SHA256}`.
  - **CSPRNG:** `crates/herdr-core/src/platform/unix.rs` (`/dev/urandom` open per call) + `crates/herdr-core/src/platform/windows.rs` (`BCryptGenRandom`) vs. `aws_lc_rs::rand::fill` (already used in `network.rs`, `remote.rs`, `unix_tcp.rs`, and `network/client.rs`).
  - **Constant-time compare:** hand-rolled XOR folds in `crates/herdr-core/src/network/sync.rs` (`ct_eq_32`) and `crates/herdr-core/src/resume/protocol.rs` vs. `aws_lc_rs::constant_time::verify_slices_are_equal`.
  - **Hex encode/decode:** `crates/herdr-core/src/network/chain.rs` (`hex_encode`, `hex_decode_32`) duplicated in `crates/herdr-core/src/platform/unix_tcp.rs` (`encode_hex`, `decode_hex_32`) plus inline loops.
  - **Atomic writes & `.tmp` cleanup:** `crates/herdr-core/src/restart.rs` duplicates `paths::write_secret` (and neither cleans up `.tmp` on write failure).
  - **Mirror URL sync:** 4x duplicated `NetworkMode::SelfHosted` block in `crates/herdr-core/src/network/supervisor.rs` (lines 228, 277, 470, 902).
- **Current Cost / Issue:** Duplicate crypto and file helpers increase audit surface, spawn avoidable subprocesses (`sha256sum`/`shasum`) or `/dev/urandom` opens, leak `.tmp` files on failure, and force parallel edits across `supervisor.rs`.
- **Recommendation:** Reuse `aws_lc_rs` for SHA-256, CSPRNG, and constant-time equality; keep one tiny shared hex helper; reuse `paths::write_secret` with `.tmp` cleanup on error; extract one helper for the 4 `NetworkMode::SelfHosted` mirror URL updates in `supervisor.rs`.
- **Trade-offs & Verification:** Dropping Win32 `BCryptHash`/`BCryptGenRandom` may also allow removing `Win32_Security_Cryptography` from `crates/herdr-core/Cargo.toml` (if done, run `just notices` and Windows cross-clippy via `just lint`). Verify with `releases.rs`, `tests/update.rs`, `network/sync.rs`, `resume/protocol.rs`, `platform/unix_tcp.rs`, and `restart.rs`.

### M-14: Split `crates/ghostty-vt/src/lib.rs` (36,466 B) along clean `ffi.rs` / `format.rs` / `input.rs` seams

- **Category & Priority:** `Structural` (Domain 1 — `ghostty-vt` Module Structure) — **Medium**
- **Location:** `crates/ghostty-vt/src/lib.rs` (**36,466 B**, 917 L).
- **Current Cost / Issue:** Exceeds the `~32 KB` target by ~4.5 KB by combining raw C FFI declarations, formatter/paint helpers, key/mouse encoding, and safe `Terminal` / `Hooks` lifecycle logic in one file.
- **Recommendation:** Extract raw C FFI declarations (`mod ffi`) to `crates/ghostty-vt/src/ffi.rs` (~12 KB), formatter/paint helpers (`screen_rows`, `plain_text`, `paint*`, `replay`, `strip`) to `crates/ghostty-vt/src/format.rs` (~10 KB), and optionally `encode_key`/`wheel` to `crates/ghostty-vt/src/input.rs` (~3 KB), leaving `lib.rs` (~12 KB) focused on `Terminal`, `Hooks`, lifecycle, and snapshot/restore.
- **Trade-offs & Verification:** Zero public API change. Verify with `cargo test -p ghostty-vt`.

---

## Low Priority Recommendations

### L-1: Zero-copy `String::from_utf8` in `ghostty-vt` `plain_text` / `screen_rows` (and optional cached encoders)

- **Category & Priority:** `Algorithmic` (Domain 1 — `ghostty-vt`) — **Low**
- **Location:** `crates/ghostty-vt/src/lib.rs` (`Terminal::plain_text`, `Terminal::screen_rows`, `Terminal::encode_key`, `Terminal::wheel`).
- **Current Cost / Issue:** `String::from_utf8_lossy(&bytes).into_owned()` copies multi-MB valid UTF-8 scrollback even when no replacement characters are needed. Key/mouse encoding recreates transient encoder handles per call.
- **Recommendation:** Replace `String::from_utf8_lossy(&bytes).into_owned()` with `String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())`. Only cache `(KeyEncoder, KeyEvent)` / `(MouseEncoder, MouseEvent)` on `Terminal` if profiling shows `stitch` wheel or `terminal.keys` overhead.
- **Trade-offs & Verification:** Zero extra memory for the `from_utf8` change; encoder caching deferred until profiled. Verify with `crates/ghostty-vt/src/tests.rs`, `tests/m1.rs`, and `tests/stitch.rs`.

### L-2: Pre-size `files.rs` `text_of` read buffer, eliminate 3rd pass in `lines()`, and use `memmem::Finder` in `found()`

- **Category & Priority:** `Algorithmic` (Domain 3 — `files.rs`) — **Low**
- **Location:** `crates/herdr-core/src/files.rs` (`text_of`, `lines`, `found`, `MAX_FILE`).
- **Current Cost / Issue:** `text_of` grows its read `Vec<u8>` dynamically up to `MAX_FILE` (8 MiB); `lines()` rescans `out.split_inclusive('\n').count()` in an extra pass; `found()` performs naive substring scanning across up to 8 MiB.
- **Recommendation:** Pre-allocate `Vec::with_capacity(meta.len().min(MAX_FILE + 1) as usize)` in `text_of`; increment `given += 1` inside `lines()`'s loop instead of rescanning; use `memchr::memmem::Finder::new(old.as_bytes())` in `found()` — **do NOT short-circuit at `n == 2`**, because the error message `"is in the file {n} times"` reports the exact occurrence count `n` (covered by unit tests).
- **Trade-offs & Verification:** Preserves exact error messages and bounds. Verify with `files.rs` unit tests and `tests/files.rs`.

### L-3: Eliminate small hot-path heap allocations (`size` array in `viewers.rs`, `ahead` drain in `server.rs`)

- **Category & Priority:** `Algorithmic` (Domain 1 — PTY/Viewer & Server Hot Path) — **Low**
- **Location:** `crates/herdr-core/src/viewers.rs` (`Core::attach`, `Core::apply_size`), `crates/herdr-core/src/server.rs` (`connection`, `Inflight`).
- **Current Cost / Issue:** `[cols.to_le_bytes(), rows.to_le_bytes()].concat()` allocates a 4-byte `Vec<u8>` on the heap; `ahead.drain(..=at).collect::<Vec<u8>>()` allocates an extra copy before UTF-8 decoding.
- **Recommendation:** Use a stack `[u8; 4]` array in `attach` / `apply_size`; decode `&ahead[..=at]` directly before calling `ahead.drain(..=at)`.
- **Trade-offs & Verification:** Tiny per-event win with simpler code. Verify with `viewers/tests.rs` and `tests/m2.rs`.

### L-4: Filter blank lines before `String` allocation in `notes.rs` `last_lines`

- **Category & Priority:** `Algorithmic` (Domain 2 — `notes.rs`) — **Low**
- **Location:** `crates/herdr-core/src/notes.rs` (`last_lines`, `Core::unseen`).
- **Current Cost / Issue:** `last_lines` allocates a `String` for every line in up to 5 MiB of scrollback before discarding blank/control-only lines; `unseen` clones `key` per candidate.
- **Recommendation:** Filter `!l.chars().all(|c| c.is_control() || c.is_whitespace())` before allocating a `String`, and borrow `key` instead of cloning per candidate in `unseen`.
- **Trade-offs & Verification:** Pure cleanup, no behavioral change. Verify with `notes.rs` unit tests and `tests/m6.rs`.

### L-5: Consolidate small duplicated helpers (`cap_utf8`, poison-recovering `lock`, duplicate `now_ms`)

- **Category & Priority:** `Structural` (Domain 4 — Small Shared Helpers) — **Low**
- **Location:** `crates/herdr-core/src/remote.rs` (`cap_utf8`, `lock`), `crates/herdr-core/src/notes.rs` (`fit_tail_lines`), `crates/herdr-core/src/wait.rs` (`Core::wait`), `crates/herdr-core/src/api/run.rs` (`tail`), `crates/herdr-core/src/api/put.rs` (`lock`), `crates/herdr-core/src/restart.rs` (`now_ms`) vs. `crates/herdr-core/src/runtime.rs` (`now_ms`).
- **Current Cost / Issue:** `cap_utf8` logic is duplicated across 4 sites, poison-recovering `lock` has 2 definitions plus ~25 inline calls, and `restart.rs` duplicates `runtime::now_ms`.
- **Recommendation:** Consolidate only where it strictly reduces total code (per KISS): use stdlib `str::floor_char_boundary` / `ceil_char_boundary` if MSRV permits or one tiny helper, and reuse `runtime::now_ms`.
- **Trade-offs & Verification:** Keep changes minimal to avoid churn unrelated to active work. Verify with existing unit tests in `notes.rs`, `wait.rs`, `api/run.rs`, and `restart.rs`.

### L-6: Split large test files approaching the 48 KB cap

- **Category & Priority:** `Structural` (Domain 4 — Large Test Files) — **Low**
- **Location:** Exact `wc -c` counts (also listed in Appendix A):
  - `crates/herdr-core/tests/remote.rs`: **47,068 B** (979 L — 98.1% of 48 KB cap)
  - `crates/herdr-core/src/remote/tests.rs`: **41,948 B** (998 L)
  - `crates/herdr-core/tests/windows.rs`: **40,418 B** (892 L)
  - `crates/herdr-core/src/runtime/tests.rs`: **39,737 B** (953 L)
  - `crates/herdr-core/tests/network/main.rs`: **38,874 B** (894 L)
  - `crates/herdr-core/tests/m2.rs`: **38,443 B** (874 L)
  - `crates/herdr-core/tests/distribution.rs`: **32,622 B** (710 L)
  - `crates/herdr-core/tests/m1.rs`: **32,554 B** (771 L)
- **Current Cost / Issue:** `tests/remote.rs` is within ~930 bytes of the 48 KB cap where read tools truncate.
- **Recommendation:** Convert into directory test modules (following the existing `tests/network/` and `src/remote/tests/peers.rs` conventions) when next modified.
- **Trade-offs & Verification:** No runtime impact; defer until each test file is next touched. Verify with `cargo test --no-run` and targeted test suites.

---

## Reference Appendix A: Source Files Exceeding `~32 KB` Target (Exact `wc -c` Inventory & Split Plan)

### Non-Test Source Files > 32 KB (16 files)

| # | Path | Bytes (`wc -c`) | Lines | % of 48 KB Cap | Primary Split Seam |
|---|---|---|---|---|---|
| 1 | `crates/herdr-core/src/api.rs` | 47,355 | 997 | 98.7% | `api/machines.rs`, `api/terminals.rs`, `api/server.rs` (keep `rpc::methods!` in `api.rs`) |
| 2 | `crates/herdr-core/src/network/supervisor.rs` | 45,915 | 1,125 | 95.7% | `mirror.rs`, `tickets.rs`, `SelfHosted` sync helper |
| 3 | `crates/herdr-core/src/network/sync.rs` | 44,244 | 1,071 | 92.2% | `validate.rs` (pure entry validation), `transfer.rs` (catch-up/push) |
| 4 | `crates/herdr-core/src/remote.rs` | 43,875 | 1,045 | 91.4% | `remote/mirror.rs`, `remote/line.rs` |
| 5 | `crates/herdr-core/src/network/client.rs` | 42,553 | 1,071 | 88.7% | `http.rs` (framing/keep-alive), API methods in `client.rs` |
| 6 | `crates/herdr-core/src/stitch.rs` | 41,205 | 980 | 85.8% | `stitch/align.rs` (pure planner/alignment), async driver in `stitch.rs` |
| 7 | `crates/herdr-core/src/platform/windows.rs` | 40,502 | 1,016 | 84.4% | Process inspection, PTY/IPC, service helpers |
| 8 | `crates/herdr-core/src/platform/unix.rs` | 39,796 | 1,086 | 82.9% | Process inspection, PTY/IPC, signal/daemon helpers |
| 9 | `crates/herdr-core/src/network/rpc.rs` | 39,037 | 906 | 81.3% | `network/rpc/plan.rs` (pure invite/access planners) |
| 10 | `crates/herdr-core/src/cli.rs` | 37,450 | 930 | 78.0% | Subcommand arg definitions vs. dispatch |
| 11 | `crates/ghostty-vt/src/lib.rs` | 36,466 | 917 | 76.0% | `ffi.rs`, `format.rs`, optional `input.rs` (`M-14`) |
| 12 | `crates/herdr-core/src/api/types.rs` | 35,751 | 994 | 74.5% | Group RPC param/result structs by domain (`terminal`, `machine`, `network`) |
| 13 | `crates/herdr-core/src/platform/systemd.rs` | 35,739 | 874 | 74.5% | Unit rendering/generation vs. `systemctl` / D-Bus calls |
| 14 | `crates/herdr-core/src/network/chain.rs` | 35,649 | 912 | 74.3% | Entry encoding/hashing vs. `NetworkState` replay |
| 15 | `crates/herdr-core/src/server.rs` | 35,221 | 831 | 73.4% | Connection/framing loop vs. identity/bootstrap (`resolve_identity`) |
| 16 | `crates/herdr-core/src/network.rs` | 34,447 | 937 | 71.8% | Machine-view projection/reconciliation vs. lifecycle facade |

### Non-Test Watchlist (30 KB – 32 KB)

| Path | Bytes (`wc -c`) | Lines |
|---|---|---|
| `crates/herdr-core/src/platform/macos_launchd.rs` | 31,883 | 740 |
| `crates/herdr-core/src/machines.rs` | 31,264 | 709 |
| `crates/herdr-core/src/network/net.rs` | 30,483 | 713 |
| `crates/herdr-core/src/network/join.rs` | 30,427 | 732 |
| `crates/herdr-core/src/viewers.rs` | 30,395 | 747 |
| `crates/herdr-core/src/runtime.rs` | 30,163 | 721 |

### Large Test Files (> 32 KB)

| Path | Bytes (`wc -c`) | Lines |
|---|---|---|
| `crates/herdr-core/tests/remote.rs` | 47,068 | 979 |
| `crates/herdr-core/src/remote/tests.rs` | 41,948 | 998 |
| `crates/herdr-core/tests/windows.rs` | 40,418 | 892 |
| `crates/herdr-core/src/runtime/tests.rs` | 39,737 | 953 |
| `crates/herdr-core/tests/network/main.rs` | 38,874 | 894 |
| `crates/herdr-core/tests/m2.rs` | 38,443 | 874 |
| `crates/herdr-core/tests/distribution.rs` | 32,622 | 710 |
| `crates/herdr-core/tests/m1.rs` | 32,554 | 771 |

---

## Reference Appendix B: Non-Platform OS `#[cfg]` / `cfg!` Inventory

### Production Code Outside `crates/herdr-core/src/platform/` (11 files: 40 `#[cfg]` + 7 `cfg!` sites)

| File | `#[cfg]` | `cfg!` | Summary & Target `platform::` Interface |
|---|---|---|---|
| `crates/herdr-core/src/sweep.rs` | 14 | 0 | OS clocks, `/proc`, `proc_listallpids`, `libc::kill`, Windows stubs -> `process_clock_now`, `live_processes`, `process_environ`, `kill_pid` |
| `crates/herdr-core/src/foreground.rs` | 9 | 0 | Linux `/proc`, Windows PEB `ReadProcessMemory`, macOS `proc_name`/`proc_pidinfo`/`KERN_PROCARGS2` -> `process_info`, `process_cwd` |
| `crates/herdr-core/src/machines.rs` | 5 | 3 | `CREATE_NO_WINDOW`, SSH `ControlMaster`/`ControlPath`, Windows login hint -> `hide_child_window`, `configure_ssh_control`, `ssh_login_hint` |
| `crates/herdr-core/src/client.rs` | 4 | 0 | Linux ELF GNU build-id & `platform::systemd::spawn` -> `binary_build_id`, `spawn_service_job` |
| `crates/herdr-core/src/locale.rs` | 3 | 0 | macOS `CoreFoundation` FFI `mod mac` -> `default_lang` |
| `crates/herdr-core/src/releases.rs` | 2 | 1 | Windows `tar.exe` & `sha256sum`/Win32 `sha256` -> `tar_program` + `aws_lc_rs::digest` (`M-13`) |
| `crates/herdr-core/src/exec.rs` | 2 | 0 | Windows `raw_arg` vs. Unix arg passing -> `apply_exec_args` |
| `crates/herdr-core/src/files.rs` | 1 | 0 | Unix `0o600` temp file mode -> `open_temp_file` |
| `crates/herdr-core/src/kept.rs` | 0 | 1 | `cfg!(windows)` -> reuse existing `platform::CONPTY` |
| `crates/herdr-core/src/cli/output.rs` | 0 | 1 | Windows SSH key hint string -> `ssh_login_hint` |
| `crates/herdr-core/src/remote/route.rs` | 0 | 1 | `cfg!(windows)` routing branch -> `platform::CONPTY` / shared `platform::` helper |

### Test-Only OS `#[cfg]` / `cfg!` (Valid per `AGENTS.md` — Excluded from `H-13`)

These live inside `#[cfg(test)] mod tests` blocks and represent intentional per-OS quirk tests, not production boundary violations:

- `crates/herdr-core/src/put.rs` (7 `#[cfg]` inside `mod tests`)
- `crates/herdr-core/src/api/run.rs` (2 `cfg!` inside `mod tests`)
- `crates/herdr-core/src/holder/output.rs` (2 `#[cfg]` inside `mod tests`)
- `crates/herdr-core/src/resume/launch.rs` (2 `#[cfg]` inside `mod tests`)
- `crates/herdr-core/src/resume/protocol.rs` (1 `cfg!` inside `mod tests`)
- `crates/herdr-core/src/server.rs` (1 `#[cfg]` inside `mod tests`)
