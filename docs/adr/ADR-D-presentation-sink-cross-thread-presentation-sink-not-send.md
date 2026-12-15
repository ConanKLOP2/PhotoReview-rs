# ADR-D-presentation-sink-cross-thread: The presentation sink and hub are !Send; cross-thread marshalling and its counter are not ported

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `D-presentation-sink-cross-thread` in `docs/PARITY.md` ("Different")

## Context
C# ADR 0005 has `Win32PresentationSink.InvokeUi` marshal off-thread updates with a FIFO guard and `CrossThreadPresentCount`. The Rust sink and hub hold `Rc`s, so they are `!Send` and an off-thread call does not compile (D-W8B4V-10; contract `contracts/W8-16i.md`).

## Decision
Do not port the guard. `CrossThreadPresentCount` stays 0, as ADR 0005 expects. The compile-time assertion `hub_and_sink_are_not_send` replaces the 4 untranslated `Win32PresentationSinkTests`.

## Consequences
Making the hub `Send` later would silently drop the guarantee unless the assertion test is kept. The dispatcher and metrics constructor arguments are dropped.
