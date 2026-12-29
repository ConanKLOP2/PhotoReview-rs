# ADR-D-2026-12-30: tooltips are updated tool by tool

Status: proposed, acted on (choice not confirmed: P-657).

## Context

C# `NativeTooltipHost.Sync` deletes every tool and adds the new list whenever one differs. The sync runs inside paint.
With 150 tools one changed text cost about 3.2 ms (40 tools: about 1 ms), measured on the real control in a test build.

Measured on the comctl32 v6 control: where tool rectangles overlap, the tool registered last is picked, and
`TTM_DELTOOL` moves the last registered tool into the freed place. `TTM_UPDATETIPTEXT` keeps the order.

## Decision

`NativeTooltipHost::sync` keeps the leading tools whose id and place are the same as before. A changed text among them
is sent with `TTM_UPDATETIPTEXT`. Every tool from the first one that differs is deleted, the last one first, and the new
ones are added in list order, so the registration order stays that of a full rebuild. A change of the DPI rebuilds every
tool.

Not chosen: matching every tool by id. It re-adds less, but changes which of two overlapping tools is picked.

## Consequences

One changed text cost about 0.06 ms with 150 tools (40 tools: 0.02 ms). A change in the middle of the list costs about
half of a full rebuild; a scroll that moves the first tool costs what it did. A tooltip that is on screen now stays
when the tools up to its own place in the list keep their id and place, and shows its own new text if that changed. In C#
every change dismisses it.
