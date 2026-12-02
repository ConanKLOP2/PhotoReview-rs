# Codex review, fifth pass (the iOS theme feature, PR 771), 2026-12-02

Two read-only Codex lanes (gpt-6.1-sol, medium) reviewed the production diff of the iOS-style theme feature (core, and look). Every finding was re-read in the code by hand; the fixes were written by one agent and re-checked by the lead. Static review only: no build and no test run by Codex, and nothing was looked at on screen.

## Fixed (8 findings, 7 fixes)

- **ClassicDark after an iOS theme kept the iOS caption text colour and corner (medium, found by both lanes).** `chrome_plan` gave ClassicDark no text colour or corner, so after IosLight the title text stayed black on `#171717`. A fresh ClassicDark window keeps exactly the C# calls; once any iOS plan has been applied (a process-wide flag, never cleared), ClassicDark also resets the text colour, corner and backdrop to the system defaults. Tests: pure `chrome_plan_after` per build, and the IosDark to ClassicDark sequence through the DWM recorder.
- **`appearance::lparam_text` was a safe `pub fn` that dereferences an arbitrary address (soundness).** Now an `unsafe fn` with a documented contract and a SAFETY comment at its single call site.
- **The theme state was not a transaction (medium).** The choice, the active theme and the generation were separate atomics, so a stale `IosAuto` refresh could overwrite a fixed choice that arrived during the Windows read. Now committed under one private mutex; the refresh re-checks `IosAuto` under it and is dropped otherwise; handlers still run after every lock is released. Deterministic test with a blocking `SystemThemeSource`.
- **Unsubscribing could deadlock (medium).** `ChangeSubscription::drop` dropped the removed handler while holding the registry mutex (a closure owning another subscription re-locked it). Now dropped after the guard is released. Test with the nested subscription.
- **Settings key-box brush kept the old theme colour (low).** Rebuilt when its colour changes.
- **A theme change rebuilt the overlay and lost keyboard focus, hover and pressed state (medium).** `apply_theme` now carries the focused toolbar button and every button's hot, pressed and checked flags over to the new tree. Test through `ShellOverlay`.
- **The iOS default dialog button had no keyboard focus indication (low).** A focused default button now draws a `Dark.TextStrong` 1 px ring (not when focus cues are hidden); ClassicDark untouched.

## Not fixed

- **Open menu keeps the old background brush after a live theme change (low, P-482).** Only when Windows switches light and dark while an owner-draw menu is open (IosAuto); the rows turn dark but the padding drawn by Windows stays light until the menu is reopened. A fix needs an `unsafe` `SetMenuInfo` over the whole open menu tree and an attended check that Windows repaints it.
- **Visual verification:** nothing was seen on screen (DWM caption reset, key box after a live switch, overlay focus ring and hover after a theme change, the default button ring). The real DWM attribute reset on Windows 11 is not tested natively.

## Limits

"No finding" elsewhere is not a safety certificate. The agent's full-suite run happened before its last test-only edit and showed one failure, `instance_scope::tests::reopen_waits_for_our_pending_release_then_claims`, which is in a file the change did not touch and passed alone; the lead reran the full suite (see the PR). Earlier passes: [CODEX-REVIEW-2026-12-01.md](CODEX-REVIEW-2026-12-01.md) to [CODEX-REVIEW-4-2026-12-01.md](CODEX-REVIEW-4-2026-12-01.md); the feature: [IOS-THEME-2026-12-02.md](IOS-THEME-2026-12-02.md).
