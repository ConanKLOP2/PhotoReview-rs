# ADR-D-2026-12-27: Checks tied to the file itself

Status: Accepted (2026-12-27, owner chose Option B of P-473 to P-476). Four intentional differences from C#, which trusts a path or a size read earlier.

## Decision

- **Copy cleanup (P-473).** A failed Copy (a group, or a single photo's partial file) removes only a file proven to be its own copy. The volume serial and file index come from the destination handle `CopyFileExW` gives its progress routine and count only while the file carries the source's write time (2 s tolerance). Identity, size and time are checked and the file is deleted on one handle. An unproven file stays and the Failed journal line remains for Recovery.
- **Language files (P-474).** At most `MAX_FILE_BYTES + 1` bytes are read; a larger file is skipped with the same warning.
- **`PropVariant` (P-475).** The owning type has no safe constructor from bytes and no `Clone`, so `PropVariantClear` only sees what WIC wrote. No visible change.
- **Thumbnails (P-476).** A load compares size and write time with its cache key before and after reading. A difference is an error and nothing is kept; the next request loads again.

## Limits

- FAT and exFAT can reuse a file index. On a volume without file indexes a failed copy is kept instead of removed.
- A program that overwrites the copy in place and sets the source's time again is not told apart.
- A photo swapped and put back wholly between the two checks, or replaced by a file of the same size and time, is not noticed.
- A created thumbnail costs two more metadata reads, a photo without an embedded one costs one per request; a cache hit costs none.
- Not tried on SMB, ReFS or a Dev Drive.
