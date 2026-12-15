# S3 preload factory lifetime

- **Status:** Accepted and implemented (separate S3 repair PR, merged as #225, 25d88a1, 2026-10-24). Not a row of `docs/PROPOSED-DECISIONS.md`.

Date: 2026-10-24

## Context
The W8-17e shutdown regression exposed an Arc cycle: SharedServices owns a cached factory and that factory owns SharedServices, so the graph is never released (the C# GC tolerates the same cycle). Oracle: `src/PhotoReview.App.Shared/Composition/SharedServiceRegistration.cs` at 7eaee2a2.

## Decision
Keep the singleton factory identity, capture Weak<Inner>, and upgrade only while a scheduler is constructed. An externally retained factory returns RegistryError naming preload_scheduler_factory after the last graph handle is dropped; it cannot extend the graph lifetime. Settings-at-invocation and scheduler construction are unchanged while a handle exists.

## Consequences
Tests cover graph release with and without an external factory handle, singleton identity and invocation after graph drop. Continue W8-17e only after this merges; never weaken or ignore its shutdown regression.
