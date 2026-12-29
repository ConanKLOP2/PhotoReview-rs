# ADR-D-2026-12-30: a journal whose start looks like a UTF-16 byte-order mark

Status: proposed, acted on (choice not confirmed: P-649).

## Context

The journal is read as C# `StreamReader` reads it: a UTF-16 or UTF-32 byte-order mark selects that encoding. The app
only writes UTF-8 without a mark. When the first two bytes of such a journal are damaged into `FF FE` or `FE FF`, the
whole file decodes as UTF-16, no line parses, pending and failed operations vanish, and lines appended later are
hidden too. C# behaves the same way.

## Decision

When the file starts with a UTF-16 or UTF-32 mark and the decoded text holds no accepted line at all,
`OperationJournal::read_entries` reads the same bytes again as UTF-8. A journal that really is UTF-16 or UTF-32 yields
accepted lines and is read as before. The file is not rewritten, and `decode_stream_reader_lines` is unchanged.

## Consequences

Only the damaged first line is lost. The second read can only add entries to an empty result. It costs a second pass
over a file that otherwise showed nothing.
