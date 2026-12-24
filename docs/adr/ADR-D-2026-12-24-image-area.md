# Image area inside the main window (workspace layout, step W3)

Status: Proposed, acted on (2026-12-24, no user confirmation yet). Sources: `docs/LIGHTROOM-PLAN.md`, [ADR-D-2026-12-22](ADR-D-2026-12-22-lightroom-features.md). Rust only; C# has no twin.

## Decision

- The workspace layout gives the photo a part of the client, the image area. One adapter (`ImageAreaWindow`) makes the viewport, scroll bars, input, menus and overlay see that part as their client; drawing is moved and clipped by `OffsetDrawContext`. A feature says whether it draws in the area (default) or in the window.
- With no area set (Classic, and today's production state) nothing is wrapped, clipped or moved.
- The surface, the swap chain, the startup prediction, `open_initial` and the decode box keep the real client. The decode box is part of the preview cache key, so opening or closing a panel must not change it. A small area therefore still decodes at window size.
- Message handlers are passed through as they are, because the window removes them by identity. Coordinates are converted by `ShellWindowApi::client_pixel_to_dip` and `screen_to_client_dip`.

Alternative rejected: a child window for the photo. It would need a second swap chain and a second message chain, and the overlay could not draw over both.

## Known limits (for the steps that set an area)

- A press on a zoomed image that extends under a panel is not rejected by the area: the workspace's own handler must swallow input outside the area.
- A change of the area during a drag moves the origin under the drag; end drags before switching.

Undo: revert the PR.
