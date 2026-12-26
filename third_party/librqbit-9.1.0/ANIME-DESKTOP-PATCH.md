# librqbit 9.1.0, patched for anime-desktop

Source: the crates.io release `librqbit 9.1.0` (Apache-2.0, https://github.com/ikatson/rqbit),
copied unchanged from the cargo registry except for the files listed here. `webui/` and
`resources/` are left out (only used by the `webui` feature and librqbit's own tests).

Used through `[patch.crates-io]` in the workspace `Cargo.toml`.

## Changes (phase 2A fix 2, reviews H03 and R2-H12)

The upload cap is applied where shared data is handed to a socket, for the whole session
(every peer of every torrent), and what peers can make the app queue is bounded.

1. `src/upload_pace.rs` (new): `UploadPace`, one token bucket for the session. Tokens are spent
   only on the bytes a socket write accepted; a write the socket cannot take now gives its tokens
   back before it waits, so a stalled peer holds nothing (fix 3 makes this one critical section,
   item 6). In any window of `t` seconds at most
   `burst + rate * t` bytes of shared data are written to sockets. `write_all_paced` writes a
   buffer under it. `UploadQueue` / `UploadTicket`: at most `MAX_QUEUED_PER_PEER` (8) upload
   requests per peer and `MAX_QUEUED_PER_SESSION` (32) for the session wait to be written; a
   request over either limit is dropped (not queued, not an error).
2. `src/session.rs`: the session holds `upload_pace` (rate = `SessionOptions::ratelimits.upload_bps`,
   burst = one 16 KiB chunk) and `upload_queue`.
3. `src/torrent_state/live/mod.rs`: the per-torrent upload scheduler (`task_upload_scheduler`,
   which gave out permits when a request was queued, into an unbounded channel) is removed. A
   peer's chunk request, and its ut_metadata request, takes a ticket and goes straight to that
   peer's writer, or is dropped when the queue is full. `PeerHandler::upload_pace` gives the
   writer the session's pace.
4. `src/peer_connection.rs`: `WriterRequest::ReadChunkRequest` and `WriterRequest::UtMetadata`
   carry their ticket; the writer writes piece and metadata messages with `write_all_paced`
   (other messages — our own requests, have, keep-alive — are written as before).
5. `src/lib.rs`: `pub mod upload_pace`.

## Changes (phase 2A fix 3, reviews R3-03 and R3-M01)

6. `src/upload_pace.rs`: `UploadPace::write_with(want, write)` makes one critical section of
   reading the bucket, the socket's non-blocking `poll_write` and taking exactly the bytes it
   accepted; the bucket's clock is then set to the time *after* the write, so the time a writer
   spends inside it (descheduled, say) earns no tokens. `take` / `give_back` are gone (tokens could
   be taken by one writer and spent later, next to another writer's newer tokens). The clock is a
   parameter (`PaceClock`, `UploadPace::with_clock`) so this is tested with a controlled clock.
   `PacedWriter<W>`: an `AsyncWrite` that writes everything through the pace.
7. `src/peer_connection.rs`: the peer's writer is a `PacedWriter` from the first byte: the
   handshake, extended handshake, bitfield, unchoke, PEX, have, our own requests and keep-alive
   go through the session's pace like pieces and metadata (writes that may wait for the pace get
   60 s more before they time out). An upload request's ticket is held until its write is over
   (R3-M01), not dropped when the request is taken off the channel.
8. `src/peer_info_reader/mod.rs`, `src/dht_utils.rs`, `src/session.rs`: the connections that
   fetch a magnet's metadata get the session's pace too (`read_metainfo_from_peer_receiver` takes
   it as a new last argument).

`src/limits.rs` is the upstream file again (fix 1 had changed its burst; the upload no longer
goes through it). The torrent-level `ratelimits.upload_bps` is not used for upload any more:
the session's pace covers every torrent.

Not covered: bytes the operating system already accepted into a socket's send buffer leave
when TCP lets them. Measured on Windows loopback (2026-11-28): with the peer not reading, a
socket takes 64–190 KB before it blocks, even with `SO_SNDBUF` = 4 KB. So after a peer stops
reading and resumes, it can receive up to that much at once; those bytes were handed to the
network earlier, inside the cap.

## Live streaming and piece verification

- `src/piece_tracker.rs` and `src/chunk_tracker.rs` keep a completed piece reserved
  while its checksum is checked. Stream priorities cannot reserve it again, and
  changing file selection preserves chunks owned by peers or the verifier. Pausing
  requeues unfinished verification so a resumed torrent can retry.
- `src/torrent_state/live/mod.rs` clears the failed piece and wakes requesters on
  a checksum read error as well as on a mismatch.
- `src/torrent_state/streaming.rs` registers streams before reconnecting peers.
  Readers acquire a blocking permit only once the piece is available, leaving
  capacity for writers. `src/torrent_state/mod.rs` wakes waiting readers after
  publishing a fatal error.

Regression tests are in `src/piece_tracker.rs` and `src/torrent_state/streaming.rs`.
The public streaming API and session upload limits are unchanged.

The upload queue uses bounded atomic increments. Rejected requests never
publish a count above either limit to concurrent observers.
