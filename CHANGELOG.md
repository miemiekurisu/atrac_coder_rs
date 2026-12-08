# Changelog

## Unreleased

A picture that cannot be stored is now a warning, never a failed run.  Codec paths are
still untouched and every mode's default output remains byte-identical (bit-1:1) to the
frozen reference.

- Fixed: importing a FLAC whose last `PICTURE` block holds a format EA3/ID3v2.3 cannot
  carry (a GIF, typically - the layout `STREAMINFO` + `VORBIS_COMMENT` + `PICTURE` is the
  common one) returned no tags at all.  The block walker `continue`d past the
  `if last { break; }` test on the block it dropped, read past end-of-stream and gave up
  instead of returning the trimmed stream.
- Fixed: an unusable cover aborted the whole tag import, because the reference importer
  validates every picture when converting it to a frame and propagates the first error.
  Discovery now retries once with only the offending picture removed, so the text tags and
  any other cover still get written.  In a RIFF/WAVE `id3 ` chunk the scope is narrower
  still: just the bad `APIC` is skipped.  The accept test is the reference's own
  `check_picture` JPEG/PNG signature test, reused rather than relaxed.
- `--cover` on a container with no picture area (ATRAC1 / `.aea`) or a file that is not a
  JPEG/PNG warns and continues; `--edit` retries without the picture frames when a failure
  is picture-related.  `--strict-tags` opts out of all of this and restores a non-zero exit
  on the paths that write tags (encode, `--edit`); `--strip` accepts the flag but only ever
  emits bare audio, so there is nothing there for it to change.
- Decoding is deliberately the other way round: an `id3 ` side chunk on a WAV accepts any
  image format, so a GIF cover survives a `.oma` -> WAV round trip.
- Documented the foobar2000 tag/picture situation: with `--stdin` the pipe carries PCM
  only, so `--keep-tags` has no source to read, and
  `An error occurred while transferring attached pictures (Unsupported file format)` comes
  from foobar2000 tagging the finished `.oma` itself after the encoder exits.
- Fixed: ID3v2.4 unsynchronisation was reversed as if it were a whole-block transform.
  v2.4 applies it per frame and records the *post*-unsync frame size, so de-synchronising
  the block first shifted every following frame and dropped it as `帧长度越界`; the header
  flag only says that every frame carries the transformation.  v2.2/v2.3 keep the
  whole-block behaviour, matching mutagen.  Frame data is now restored before the grouping
  byte and DLI are stripped, the order the spec lays those fields out in.
- Fixed: a v2.4 frame size that is not syncsafe now reports `帧长度不是 syncsafe` and stops
  the frame walk instead of being silently read as zero.
- Fixed: WAV/RIFF output (`--keep-tags` decode) now refuses PCM or tag data whose 32-bit
  `RIFF`/`data` length would wrap.  It fails before any byte is written and points at
  `--raw-pcm`.

## 2.1.0

Tag *sources*: `--metadata-from` / `--keep-tags` now understand RIFF/WAVE.  Codec
paths are untouched and the default output of every mode stays byte-identical
(bit-1:1) to the frozen reference; everything below is additive or opt-in.

- Fixed: `--metadata-from input.wav` used to fail *after* the encode, with
  `source tags supported for FLAC, OMA/EA3 and plain ID3v2.3 only`, because tag
  discovery sniffed three magic numbers at offset 0 and never walked a container.
  The frame model and the EA3 wrapper were never the problem.
- New `src/tag_source.rs`: RIFF/WAVE discovery.  An embedded `id3 ` chunk and
  `LIST/INFO` are both read, either side of `data`; the walk is bounded by the
  real file length so a top-level RIFF length written short by a tagger no longer
  hides the tags.  ID3v2.2 / 2.3 / 2.4 are normalised onto unflagged ID3v2.3 on
  the way in (v2.4 syncsafe frame sizes, extended headers, whole-block
  unsynchronisation); only genuinely irreversible frame flags drop a frame.
  `LIST/INFO` text is decoded UTF-8 first and only falls back to Latin-1:
  RIFF INFO is specified as 8-bit, but the programs that write it today write
  UTF-8, so the single-byte reading turned CJK fields into mojibake.  Values
  still map onto standard frames and unknown keys degrade to `TXXX`.
- Added `ImportPolicy` and `--tag-policy auto|reference|lenient`.  `reference` is
  the default and reproduces the reference whitelist byte for byte; `lenient`
  carries whole `T???`/`W???`/`APIC` families verbatim and reports what it still
  cannot import.  Every source field is accounted for in a `SourceReport`
  (`containers` / `mapped` / `carried` / `skipped` / `notes`).
- Added `--keep-tags`: carry the input WAV's tags into the `.oma`, and write the
  `.oma` tags back into an `id3 ` chunk of a decoded WAV.  Off by default - the
  reference emits untagged output - so an encode whose input does have tags prints
  a one-line hint naming the containers found instead of silently deciding.
- Added `--strict-tags`.  Once the audio is fully on disk, a tag failure now warns
  and exits 0 rather than discarding a complete encode with a non-zero status;
  `--strict-tags` restores the old exit code, and a failure to write the output
  file itself remains fatal.
- Fixed: `TXXX` / `COMM` / `USLT` were deduplicated by frame ID alone, so
  `IENG`, `ISFT` and `IKEY` - three different `TXXX` frames - evicted one another
  with a misleading "already provided" note.  Frames are now keyed by
  (ID, description), matching how LAME models a frame and how rune addresses
  freeform values.
- Fixed: the ID3v2.3/v2.4 frame-flag mask conflated safe and unsafe bits.  v2.4
  grouping (0x08) is reversible and is now preserved, while v2.4 frame-level
  unsynchronisation (0x40) is not and is now refused.
- Frozen on purpose: `load_source_tag_bytes` and its error strings, the `src/wav.rs`
  chunk loop, and the 44-byte canonical decode header.  A *standalone* tag file is
  still ID3v2.3-only, and ID3v1 / APEv2 / MP4 `udta` are still not tag sources.
- Tests: `tests/tag_source.rs`, 14 cases covering the three ID3v2 versions,
  `LIST/INFO`, a source that mixes UTF-8 and Latin-1 fields, description-keyed
  coexistence, a lying RIFF length, zero behaviour change for the reference
  containers, and a decoded WAV whose tag chunk a strict parser can still read.
- Docs: `docs/metadata_m1_analysis.md` gains §13 and has §10-§12 corrected where
  they stated the pre-change behaviour as fact; drift in the in-document source line
  references is repaired.

## 2.0.2

Licensing notice only.  No codec and no command-line behaviour changed; every
output stays byte-identical (bit-1:1) to the frozen reference.

- Docs: the license section records a special grant - the code is additionally
  available to the https://github.com/losses/rune project under the Mozilla
  Public License 2.0 (MPL-2.0), next to the GPL-3.0-or-later base license.
  Mirrored in both README languages.
- Release: version number and asset only.

## 2.0.1

Public-tree hygiene and lint cleanup; no codec behaviour changed, every output
stays byte-identical (bit-1:1) to the frozen reference.

- Docs: the Simplified Chinese README no longer names a manufacturer.  This
  project describes the ATRAC format, not its licensors.
- Tools: the public-tree privacy audit keeps its brand-word list base16, so the
  auditing script is itself publishable; the list now also covers the CJK
  spellings, findings are reported as hex so no name reaches a build log, and
  top-level files are copied out of staging under their own name.
- WAV reader: the empty-input guard compares an unsigned frame count for
  equality, which is equivalent and clears the deny-level
  `absurd_extreme_comparisons` lint.

## 2.0

Encoders for all three profiles, plus an ATRAC3plus decoder; every output is
byte-identical (bit-1:1) to the frozen reference implementation.

- ATRAC3 encoders: LP2 (132 kbps) and LP4 (66 kbps), whole-track, prefix and
  synthetic inputs, EA3 header and payload byte-identical.
- ATRAC3plus encoder: all 10 tiers (32/48/64/96/128/160/192/256/320/352 kbps),
  including the non-block-aligned finalisation path.
- ATRAC3plus decoder: all 10 tiers, PCM byte-identical, also under chunked
  stream feeding.
- One command line for everything: ATRAC1 (SP), ATRAC3 LP2/LP4 and ATRAC3plus
  encode and decode behind `atrac3`, with unified `-q`, `--stdin`, `--stdout`
  and `-` handling, a progress bar with percentage for both directions, and
  header-first WAV on stdout.
- OMA/EA3 metadata: inspection plus opt-in writing (tag edit, cover extract or
  embed, strip, compare); every writer is off by default.
- Docs: bilingual README with the tested foobar2000 conversion preset and the
  `foo_input_exe` command-line decoder setup.

## 0.1.1

- CLI: when streaming WAV to stdout (`output -`), emit the WAV header before
  decoding by predicting the exact PCM length from the input framing, so a
  piped consumer (e.g. the foobar2000 command-line decoder) can read the track
  duration without waiting for a full decode. Falls back to decode-first when
  the length can't be derived; stdout output stays byte-identical to file
  output for every supported container.

## 0.1.0

Initial release.

- Independent, dependency-free decoder for the SP (ATRAC1) and LP2/LP4
  (ATRAC3) transform-audio profiles, a 1:1 numeric port of a frozen reference
  with bit-identical PCM output on valid streams.
- Decodes raw frames, EA3/OMA, AEA, and RIFF/WAVE ATRAC3 containers.
- CLI (`atrac`) with `auto` container detection and WAV/PCM output to a file or
  stdout (foobar2000 command-line decoder friendly).
- Coefficient tables generated by verified closed-form functions where a formula
  exists, with the rest kept as compact in-source numeric data (no binary
  assets).
- `cargo test` verifies SP/LP2/LP4 against bundled ground-truth vectors.
