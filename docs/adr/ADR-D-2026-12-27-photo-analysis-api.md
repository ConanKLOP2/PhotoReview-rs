# ADR-D-2026-12-27: photo analysis through the Claude API

Status: Proposed, acted on (2026-12-27, standing instruction; the choices below are not confirmed, rows P-578..P-583, P-592, P-593,
P-585, P-588 and P-589).

Rust-only: C# has no twin. User guide: [photo analysis](../PHOTO-ANALYSIS.md).

## Decision

- Raw HTTPS (WinHTTP) to the Messages API, without an SDK crate: no new external crate and one small JSON body. The
  address is fixed to `https://api.anthropic.com/v1/messages`.
- Off by default. Consent is a type: a request can only be built from the user's yes to one job (its photos, once each,
  within the cost limit), and the transport accepts nothing else.
- Default model Claude Opus 5.6, with Claude Sonnet 5.6 and Claude Haiku 5.5 to choose; effort `low`; no fallback to
  another model. A request whose answer may have been lost is not sent again, nor one answered 504, 520, 522 or 524.
  408, 409, 429 and other server errors are tried up to twice more.
- Cost is bounded on the safe side: a server error other than 503 and 529 is assumed billed, so the most the attempt may
  cost is counted before a retry, and the total is told as "at most". The limit check prices every request with the
  tenth extra of US-only inference; the request does not ask for a region.
- An optional `ANTHROPIC_WORKSPACE_ID` is sent as the `anthropic-workspace-id` header; a value that is not a plain
  `wrkspc_` id is dropped.
- No paid description that cannot be kept: a description run first rewrites `analysis-results.json` and sends nothing if
  that fails; a later save failure other than a busy file ends the run.
- Limits: long edge 1092 px, at most 50 photos per description run, 2 to 8 per comparison, output limits 4000 and 8000
  tokens, and a run limit of 0.50, 1 (default), 2 or 5 USD. The output assumed by the estimate (1000 tokens per
  described photo, 2000 per comparison) is not measured.
- The API key is only read, from the generic credential `PhotoReviewRs/AnthropicApiKey`, else from
  `ANTHROPIC_API_KEY`. The app has no key field and never writes it.
- Only reduced pictures (with the user's edits) and fixed instructions are sent: no name, path or metadata. A comparison
  does not judge sharpness.
- Results are suggestions; a click writes them through the app's own metadata writes (with its Undo), and a question
  comes first when JPEG files would be rewritten. Nothing is rejected, moved or deleted.
- Stored locally: `analysis-settings.json`, `analysis-spending.json` and `analysis-results.json` (plain text, no key, picture or request). A
  result follows a rename or Move made in the app, and its Undo.
- A suggested title or caption replaces a text only after a question that names it, and every write is conditional on
  the values asked about. The button for the last run only fills empty fields and leaves out a suggestion that ends with
  an ellipsis.
- A month limit besides the run limit: per UTC month, what was spent, what may have been billed, the request count and
  the open reservations (no path, text or key; 24 months). A request is reserved at its worst case before it is sent;
  one that cannot be recorded is not sent. Other PCs and tools that use the same key are not counted.

## Known limits

- No valid key was used. One request with an invalid key reached the API and was refused as a sign-in problem, so the
  body of the request has not been judged by the real API; the request, answer and error handling are tested against fakes and
  a local test server.
- Costs are estimates from published prices held in the code (read 2026-12). A lost or stopped request can be billed.
- That server errors are billed, and that a wrong workspace id is answered 400 or 404, are assumptions not checked
  against the API.
- The running "Spent so far" holds the reserve of a waiting retry and can go down.
- A read of the results that failed is tried again when the panel opens and after a run; until then the panel says so.
- A photo renamed before it is sent ends as unreadable. An empty or unusable saved key can show as ready until a run or
  "Check again".
- Renaming a photo onto the name of a ranked photo that is gone can leave two ranking rows with one path.
- The panel was looked at in Vietnamese at 1400x860 and 100 % (off, on, without a key, with a placeholder key). Answers
  and rankings have not been seen with real data.
