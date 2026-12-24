# ADR: RAW full decode reads the file through a Read|Write|Delete share handle (DV-24, INV-8)

Date: 2026-10-31

Status: accepted under the standing "run end to end" instruction (proposal row `P-63` in `docs/PROPOSED-DECISIONS.md`: PROPOSED, acted on, no user confirmation yet). The owner may reverse it with a follow-up PR (see "Undo"). The number DV-24 continues `docs/adr/ADR-D-2026-10-31-intentional-differences-from-fix-lanes.md` (DV-1..DV-21); if another lane took DV-24 first, renumber this file.

## Context

INV-8: a file under review must stay deletable and movable. `libraw_open_wfile` opens the file without `FILE_SHARE_DELETE` and keeps the handle until `libraw_close`, so renaming or deleting the file during a RAW full decode fails with `ERROR_SHARING_VIOLATION` (32). Measured through Python ctypes and the Rust `LibRawDecoder` (`native_path_open_blocks_rename_while_libraw_decodes`). C# `LibRawDecoder.DecodeCore` has the same hole.

## Decision (DV-24)

`pr_libraw::decoder::read_file_shared` reads the whole file once through `PhysicalFileSystem::open_read_shared` (`FILE_SHARE_READ | WRITE | DELETE`), closes the handle, and `LibRawDecoder::decode_core` calls `libraw_open_buffer` on the bytes. Enabled by `LibRawDecoder::with_shared_file_read()` at the three production composition sites in `pr-shell`; `LibRawDecoder::new` keeps the C# path so oracle and golden tests still describe C#. Failure mapping is unchanged (read failure becomes `LIBRAW_IO_ERROR` with the same text, allocation or headroom failure becomes `LIBRAW_UNSUFFICIENT_MEMORY`, cancel is checked before every 4 MiB chunk and wins). A request that already carries `bytes` is untouched.

## Consequences

- Memory: the file size (25-100 MB for RAW) is resident for the decode; the read is refused up front when `2 x length` does not fit the available memory (same `has_headroom` rule). Full decodes are serialised by the gate. A file larger than half the free memory gives "Not enough memory" instead of the old streaming decode.
- I/O: still one sequential shared read (INV-1 holds), now up front; no hashing or fingerprinting, cache key still from the earlier `stat`.
- Remaining risk: not run on real camera RAW (run the corpus tests `decoder_native`, `PHOTOREVIEW_RAW_CORPUS_DIR` with `with_shared_file_read` before treating it as proven); `read_info` and `read_jpeg_thumbnail` still use `libraw_open_wfile` (short header or thumbnail read only).
- Undo: remove the three `.with_shared_file_read()` calls or revert the PR. No data migration.
- Tests: `crates/pr-libraw/tests/it/raw_share_delete.rs` (11 always-run tests, 4 `#[ignore]` native tests); `native_shared_file_read_decodes_the_same_pixels_as_the_path_open` (14 of 14 identical on seven synthetic DNGs) and `native_shared_file_read_reports_the_same_errors_as_the_path_open`. Report: `FIX-RAW-SHARE-DELETE-2026-10-31`.
