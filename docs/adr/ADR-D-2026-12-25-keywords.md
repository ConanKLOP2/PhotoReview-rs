# ADR-D-2026-12-25: writing keywords

Status: Proposed, acted on (2026-12-25; the owner approved keywords, the choices below are not confirmed).

Rust-only: C# has no keywords. This record covers reading rules that matter for writing, the writes and their Undo. No control adds or removes a keyword yet. Nothing was checked against a real Lightroom Classic.

## Changes, not lists

A keyword change says which words to add or to remove (`KeywordEdit`); it never replaces a list. Several photos with different words, and a RAW sidecar and its JPEG, each keep their own other words.

- The queue keeps every keyword change of a photo and writes them in order (ratings keep only the last one).
- The writer records what was really done (words already present are not "added"), and Undo does exactly the reverse. Undo is refused when that state is no longer there, for example because an added word was removed by another program; words added by others stay.
- One Ctrl+Z takes back a whole batch, and both places of a pair, also after the JPEG failed once and the same words were added again.

## What is written

- Only the flat list `dc:subject` is extended. The app never creates hierarchical keywords.
- Removing a word also removes every entry of `lr:hierarchicalSubject` whose last level is that word. Undo puts back exactly what was removed and never deletes a path that was there before.
- Only the changed `rdf:li` items are spliced; everything else stays byte for byte (plus `xmp:MetadataDate`). A missing list is added to the Description; an emptied one is removed.
- A structure the app does not understand (an attribute form, a repeated property, an item with `rdf:resource`) is refused for keyword writes and left as it is. Ratings of that photo still work.
- Words that differ only in case are one word. Composed and decomposed Vietnamese text counts as two words; normalising is a later decision.
- Sidecar, JPEG switch, backup, read back, swap and refusals are those of a rating ([Lightroom features](ADR-D-2026-12-22-lightroom-features.md)). Removing never creates a sidecar or a JPEG segment.

## Sidecar before embedded words

The sidecar is shown before the words inside a JPEG, also right after the first keyword creates one. So that no word disappears, a sidecar created for a RAW+JPEG pair by adding a keyword starts with the words the JPEG shows, followed by the added ones. Those copied words count as added: Undo takes them out of the sidecar again (the JPEG keeps its own). The JPEG itself gets only the words that were asked for. This happens only with the JPEG switch on; with it off, the words inside a JPEG are not shown in the first place.

If the words of the JPEG cannot be taken over, no sidecar is created: when the JPEG cannot be read just then (the sidecar part fails and is reported; the JPEG write is still tried), and when its keyword lists are refused (only the JPEG write is tried, and it refuses them).

Consequence of "copied words count as added": after that Undo the new sidecar stays without words, so the app shows none for the pair although the JPEG still has its own, and a later keyword starts from the empty sidecar (the JPEG's words stay hidden, no byte of them is lost). Recording only the asked words would instead leave the copied ones in the sidecar; that was not chosen.

A rating that creates the sidecar copies no keywords.

## What Undo does not restore

- The attributes and the position of a removed item (it comes back at the end of the list). The backup has the old bytes.
- A sidecar created by the change stays, without the words; it then hides the words inside the JPEG.

## Not done

IPTC keywords are neither read nor changed. Exported JPEGs carry no keywords.
