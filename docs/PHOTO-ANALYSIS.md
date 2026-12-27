# Photo analysis through the Claude API

PhotoReview can ask a Claude model to describe photos (title, caption, keywords, a technical and an aesthetic note,
suggested stars) or to rank 2 to 8 selected photos by composition and expression. It is off until you turn it on, asks
before every run and costs money on your own account. It only suggests: keywords, stars, titles and captions are written
when you click, and it never rejects, moves or deletes.

Not yet tried for real: no photo has been analysed with a valid key, and costs below are estimates. One request with an
invalid key and a drawn test picture was sent on 2026-12-27: it was asked for, refused by the API and told as such.
The panel was looked at in Vietnamese at 1400x860 and 100 % scaling (off, on, without a key and with a placeholder key).
Design: [ADR](adr/ADR-D-2026-12-27-photo-analysis-api.md).

## Set it up

1. In the workspace layout (the last toolbar button), open **AI analysis (Claude API)** on the right and click
   **Turn on**. Nothing is sent by this.
2. Make an API key in the Claude Console (platform.claude.com). Use is billed to that account, not to a claude.ai plan.
   Set a spending limit there. Preferably make a key that belongs to one workspace; then leave
   `ANTHROPIC_WORKSPACE_ID` unset (see below).
3. Store the key in the Windows Credential Manager, in one of these two ways. The name must be exactly
   `PhotoReviewRs/AnthropicApiKey`.
   - Terminal (the panel's **Copy command** copies it); paste the key when `cmdkey` asks for the password:

     ```powershell
     cmdkey /generic:PhotoReviewRs/AnthropicApiKey /user:api /pass
     ```

   - Window: Control Panel > User Accounts > Credential Manager > **Windows Credentials** > **Add a generic
     credential**. Internet or network address: `PhotoReviewRs/AnthropicApiKey`. User name: any, for example `api`.
     Password: the key. **OK**.
4. Click **Check again** in the panel.

Instead of the credential you can set the environment variable `ANTHROPIC_API_KEY` and start PhotoReview again. The
credential wins. If the Credential Manager cannot be read, the variable is not used in its place.

A key for the whole organization has to name a workspace: set the environment variable `ANTHROPIC_WORKSPACE_ID` to the
workspace id (`wrkspc_...`) and start PhotoReview again. For a key of one workspace, leave it unset or set exactly that
workspace; a value set for another tool can make the request fail. A value that does not look like a workspace id (for
example one in quotes) is ignored without a message.

PhotoReview only reads the key; it never stores, shows or logs it. Other programs run by the same Windows user can read
such a credential.

To remove it: `cmdkey /delete:PhotoReviewRs/AnthropicApiKey`, or delete the entry in Credential Manager. Remove the
environment variable too if you set it, and revoke the key in the Console if it may have leaked.

## What is sent

| Sent | Not sent |
|---|---|
| A reduced JPEG of each photo (long edge up to 1092 px), with your edits | The original file |
| Fixed instructions, and the language to answer in (English or Vietnamese) | File names and paths |
| | EXIF, date, location, existing keywords and ratings |

Everything visible in a picture is sent, faces and documents included. It goes only to `api.anthropic.com`, only after
you say yes to the question for that run. A photo whose edits cannot be drawn is not sent. When a RAW and a JPEG of the
same name are both in one run, they count as one photo and the JPEG is sent; a RAW taken alone is sent as a reduced JPEG
of the RAW.

The question in the app says that Anthropic may keep what is sent for up to 30 days, and up to 2 years if its safety
systems flag it, and that your organisation's agreement may differ. Claude Opus 5.6 needs an account with data
retention. Check the current text:
<https://platform.claude.com/docs/en/manage-claude/api-and-data-retention>.

## Cost

Estimates from prices held in the app (read 2026-12), per million tokens: Claude Opus 5.6 (default) 4 USD in and 20 USD
out; Claude Sonnet 5.6 2 and 10; Claude Haiku 5.5 0.10 and 0.50.

For a description, the estimate per photo is `2421 input tokens x input price + 1000 output tokens x output price`
(1521 tokens for a 1092 x 1092 picture plus 900 for the text). The 1000 output tokens are assumed, not measured.

| Photos | Opus 5.6 | Sonnet 5.6 | Haiku 5.5 |
|---|---|---|---|
| 1 | $0.03 | $0.02 | less than $0.01 |
| 12 | $0.36 | $0.18 | less than $0.01 |
| 33 | $0.98 | $0.49 | $0.03 |

A comparison of 8 photos is estimated at about $0.10 with Opus 5.6.

The **limit per run** is 0.50, 1 (default), 2 or 5 USD; a click on it takes the next value. A job whose estimate is
above it is not asked about. During a run, a request goes out only if the money spent plus the most that request could
cost still fits, so a run near the limit can stop a few photos early. That "most" (about $0.10 per photo with Opus 5.6)
includes a tenth extra in case the workspace runs inference inside the US; the estimates above do not, and the actual
cost does when the answer says so.

The **limit per month** is 5, 10, 20 (default), 50 USD or none; a click on it takes the next value. Another amount can be
written by hand as `monthLimitCents` in `analysis-settings.json` (0 is no limit); it is used as written. The month is the
calendar month in UTC. Before each request, and before it is sent again after an attempt that may have been billed, the
most it could cost is written into `analysis-spending.json`; it is not sent when that would pass the limit (spent, not
confirmed and reserved amounts together) or cannot be written. This holds with no limit too: nothing is paid for that
cannot be recorded. The panel shows what this month holds, and the question before a run repeats it and, for a
description, gives the estimate with each cheaper model.

The record is this PC's own count from the prices above, not the bill:

- Other PCs, and other tools that use the same key, are not counted. The spending limit in the Console is the real guard.
- Deleting `analysis-spending.json` starts the count again.
- A window closed, or a program ended, while a request is on its way can leave its amount as "not confirmed" until the
  month ends. Raise the limit to go on.

A request that was sent can be billed even if you press **Stop** or the connection is lost. A request that got no answer
is not sent again, and neither is one that ended in a gateway or server timeout. A busy answer or another server error
is tried up to twice more; a wait of more than 60 seconds stops the run instead. A server error other than "overloaded"
or "unavailable" (503, 529) is assumed to have been billed, which is an assumption on the safe side: the most that
attempt could cost is added to the spent amount, no new attempt goes out if it no longer fits the limit, and the
closing line says "at most". While a retry waits, "Spent so far" also holds the reserve for the next attempt, so it can
go down again.

## Use it

**Describe** takes the selected photos, or the photo on screen; **Compare** takes 2 to 8 selected photos. The run goes
on while you browse; closing the window stops it. Under a result, **Add keywords** (untick the ones you do not want) and
**Set N stars** write to that photo; the two "all" buttons do it for the last run with one question and one Undo. The
question for all keywords names up to 20 words with the number of photos that get each. Before a description, the
question says how many of the photos have a result already and will be paid for again.

**Set title and caption**, under the caption, writes the suggested title and caption to that photo; it is grey when the
photo holds both already. When the photo has another title or caption, it is named in a question first. A text the app
has not read is not replaced: it is kept, except as listed below. An empty suggestion never removes anything. **All
titles and captions** does it for the last run with one question and one Undo, and only fills empty fields, also leaving
out a text the Info panel shows from inside the JPEG, for the RAW beside it too; the closing line says how many photos kept their text. A suggestion
that was cut at its limit (120 characters for a title, 600 for a caption) ends with an ellipsis: the "all" button leaves
it out, the single button writes it.

Limits, when a title or caption is only inside a JPEG that has a RAW beside it (the sidecar has none). In the first two
the JPEG file keeps its text, but the app and exported copies take the sidecar's, which is now the suggestion:

- Writing into JPEG files is off and the Info panel does not hold the read of that JPEG (it reads only the one photo on
  screen, and none while photos are selected): neither button knows of the text, so it is not named and the suggestion
  goes into the sidecar.
- Writing into JPEG files is on and the sidecar exists without that field: the sidecar is filled, and nothing says that
  the JPEG kept its own.

And while writing into JPEG files is on, a JPEG whose text differs from the one a question named (an empty one included,
when only the sidecar held the old text) is left as it is, without a message, although the question said the photo file
is written too.

Titles and captions go along into exported photos, and they can be wrong: read them before you pass the photos on.

Answers and notes are shown whole. In a ranking, each photo has the number it was sent under, for example `[Photo 3]`:
numbers in the text mean those, not the place in the ranking. A ranked photo that is no longer in the list cannot be
clicked, and a ranking with none left is hidden.

- At most 50 photos per run. Sharpness is not judged. Answers can be wrong.
- Ratings must be on in the app to write anything. A JPEG without a RAW takes stars, keywords and texts only while writing
  into JPEG files is on (you are asked first). Formats without a sidecar cannot be written.
- A photo the list has no size and time for is left out, and the panel says how many.

## Stored on this PC

In `%LOCALAPPDATA%\PhotoReviewRs`: `analysis-settings.json` (on or off, model, limits), `analysis-spending.json`
(amounts and request counts of the last 24 months, and reservations; no paths, texts or key) and `analysis-results.json`
(descriptions by photo path, at most 2000, plain text, no pictures). A result is shown while the file keeps its size and
time, and follows a rename or Move made in PhotoReview, and its Undo. Comparisons are not stored. Delete with
**Delete this result** or **Delete all stored results**; keywords, stars, titles and captions already written stay.

If `analysis-results.json` cannot be used:

- Before a description run the file is rewritten (an empty one is made if there is none). If it is busy, damaged, from a
  newer version, read-only or otherwise not usable, the run ends and nothing is sent. A comparison is not affected.
- If a later result cannot be saved during the run, it is still shown and nothing more is sent. When the file was only
  busy, the run goes on and the closing line says how many were not saved. Unsaved results are lost when the window
  closes.
- If the file cannot be read when the panel first opens, the panel says why, and the stored results stay hidden until
  PhotoReview is started again, even if the file is free by then. A description can then be paid for twice.

## Known limits

- A photo renamed before it is sent ends as unreadable in that run.
- A stored key that is empty or not usable can show as ready until a run or **Check again** finds it.
- After a rejected key the panel offers **Copy command** but does not repeat where to run it: in a terminal.

## Messages

| Message | Meaning and what to do |
|---|---|
| You need an API key of the Claude Console... | No key was found. Store it, then **Check again**. |
| The saved API key is empty. / cannot be used. | Store it again: 8 to 1024 characters without spaces. |
| The API key cannot be read. | Windows did not let the credential be read. |
| The settings file of the analysis is damaged or from a newer version... | Analysis stays off; the file is not overwritten. |
| The analysis settings were not saved. | Writing the file failed. |
| Select 2 to 8 photos to compare. / Select at most 50 photos. | Change the selection. |
| At most N photos fit the limit of X. | Select fewer, raise the limit or take a cheaper model. |
| The photos changed. Nothing was sent. / The photo changed, so it was not sent. | Run it again. |
| Its edits cannot be drawn... / The photo cannot be read. | That photo was not sent. |
| The photo is too large to send. / The photo was not sent. | The service refused its size, or the run ended first. |
| The model declined this photo. / The answer could not be used. | No result; it may have been billed. |
| No answer arrived. / Stopped. The request may have been billed. | Run it again if you want it; it may be paid twice. |
| No connection to the service. | Check the network. |
| The API key was not accepted. | Check or replace the key. |
| There is a billing problem... / The spending limit of the account is reached. | Look in the Console. |
| This key may not use the model. / The model is not available for this account. | Take another model or key; check `ANTHROPIC_WORKSPACE_ID`. |
| The request was refused. Possible reasons: ... / (status N) | Credit, a spending limit or retention; try another model; check `ANTHROPIC_WORKSPACE_ID`. |
| The service is busy... | Try again later. |
| Stopped at the limit of X. | Run the rest again, or raise the limit. |
| The month limit of X has no room for the next request: Y spent, up to Z not confirmed. Nothing was sent. / The run stopped. | The next request does not fit this month. Raise the limit per month, or wait for the next month (UTC). |
| This month (UTC): X of Y / Up to Z more is not confirmed. | What this PC recorded this month. |
| The spending record (analysis-spending.json) is kept busy by another window / is damaged / is from a newer version / cannot be read or written. | Nothing more is sent. Try again; rename or remove a damaged file (the count starts again), or fix its access. |
| Stopped after three failures in a row. / The analysis failed. | Try again later. |
| The analysis was switched off or its model was changed... | The run stopped for that reason. |
| N descriptions could not be saved... | They are kept until the window is closed. |
| The file analysis-results.json is damaged / is from a newer version / cannot be read or written... / Another window keeps analysis-results.json busy... | Nothing was sent. Free, rename or remove the file, or fix its access. |
| A description could not be saved to analysis-results.json... | The run stopped; check the file and the disk. |
| The stored results could not be read (analysis-results.json)... | See above; close and open the section after fixing it. |
| The stored results were not deleted... | Try again. |
| Checked again. ... / No API key was found. / Copied. | The answer of **Check again** or **Copy command**. |
| There is nothing new to add. / There are no suggested stars to set. / There are no new titles or captions to set. | An "all" button had nothing to write. |
| The photo already has a title or caption; it was kept. | The photo held a text that was not asked about, so it was not replaced. |
| Kept N that already have text. | **All titles and captions** left those photos as they were. |

A finished run also says how many photos were analysed, failed and not sent, and the cost ("at most" when some request
may have been billed without an answer).
