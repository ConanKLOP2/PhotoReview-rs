# ADR-R-12: blank rename sources return a rejection

Status: accepted (standing instruction to apply contract recommendations). Date: 2026-10-26. Contract: W9-R1, D-W9R-12.

## Context
C# at 7eaee2a2 throws ArgumentException for a null or whitespace current path in RenameNamePolicy.Check and ExceedsPathBudget. The Rust UI boundary accepts a non-null &str and must not panic on user data.

## Decision
Check and CheckUtf16 return RenameNameProblem::Empty (empty new name, no invalid character, false unchanged/case-only flags) for a blank source. ExceedsPathBudget returns true for it, even with long-path awareness. Nonblank paths keep the C# budget rule. Panicking and changing the binding to Result were rejected.

## Consequences
Explicit difference from C#; no disk access or format change. C# Build_NullGroup_Throws is represented by &CaptureGroup (no runtime null test). The blank-source test covers both path modes; the 44 oracle cases cover nonblank sources.
