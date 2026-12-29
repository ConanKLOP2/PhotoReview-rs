# ADR-D-2026-12-29: keyboard steps for grading, grain and perspective; curve double click

Status: proposed, acted on (choices not confirmed: P-637, P-638, P-639). Gaps plan step W7.

## Context

Colour grading, grain and perspective had mouse sliders only (`LookField`); the tone curve graph had no double click.
The develop keys (Up/Down choose, `[`/`]` change, Backspace reset) are fixed keys that yield to user bindings. The
`Shortcuts` object of `config.json` is the C# format and must not change.

## Decision

- `KeyValue` is what the keys change: an `EditParam` or a `LookField`. The workspace walk inserts grading after the
  colour mix, grain after the vignette and perspective after straighten; Classic is unchanged. No new key, command or
  setting, so no binding can be taken.
- A step is 5 (Shift: 20), a perspective angle 0.10 degrees (Shift: 1.00); a disabled slider stays. A step or reset is
  one history step.
- The grading tab follows the chosen value, and a tab chosen with the mouse takes the value along.
- A double click on the curve graph is "Reset channel".

## Consequences

The values cannot be bound to keys of their own. Nobody has looked at the panels with the keys or tried the double
click with a real mouse.
