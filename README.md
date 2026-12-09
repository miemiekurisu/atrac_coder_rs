# atrac3 (Rust)

**English** | [中文](README.zh-CN.md)

A self-contained Rust command-line tool: one executable that **decodes** ATRAC1
and both **encodes and decodes** ATRAC3 / ATRAC3plus transform audio, plus OMA /
EA3 tag and cover-art writing. Every output is **bit-identical (bit-1:1)** to the
frozen official output.

| Profile | Family | Frame bytes | Notes |
|---------|--------|-------------|-------|
| `SP` | ATRAC1 | 212 / ch | 512 samples/ch, two-stage synthesis QMF (decode only) |
| `LP2` | ATRAC3 | 384 | 1024 samples/ch, ~132 kbps |
| `LP4` | ATRAC3 | 192 | 1024 samples/ch, ~66 kbps, joint stereo |
| `3plus` | ATRAC3plus | 192-2048 | 2048 samples/ch, 10 tiers from 32 to 352 kbps |

This is a **1:1 numeric port** of the frozen reference implementations. Every
floating-point operation reproduces the exact precision and operation order of
the reference: the LP2 / LP4 encoders reproduce x87 long-double semantics
(`src/f80.rs`, PC=53), while the ATRAC3plus encoder and decoder follow the frozen
reference's SSE single-precision (`f32`) path. The two numeric paths are strictly
isolated and never share float primitives. Coefficient tables are produced three
ways, each verified bit-identical to the reference: `const fn` compile-time
computation wherever a closed form exists (`build_band_edges` for the 33 band
boundaries, `build_gain_bits` for the 16 gain exponents, `build_nat_weights` for
the joint-encoding weights), exact IEEE-754 bit-pattern constants for the DSP
kernels, and compact in-source numeric arrays for the genuinely-extracted design
constants (`src/tables.rs`, `src/tables2.rs`, `src/atrac3plus/tables.rs`,
`src/atrac3plus/encoder/tables.rs`). The SP / LP2 / LP4 decoders were merged
verbatim from the frozen `atrac_decoder` crate, with only module paths rewritten.
**No binary assets, no third-party dependencies**: nothing reads a `.bin` /
`.asm` / `.py` parameter file at runtime, and Python is never invoked.

LP2 and LP4 share one encoding kernel (bitstream, syntax, quantization, bit
allocation, gain, mode decision, MDCT/window, WAV parsing, EA3 muxing, progress
bar, SHA-256) and differ only in the bitrate tier. The ATRAC3plus encoder and
decoder share one set of bitplane / gain / spectrum / tonality kernels and reuse
the same WAV parsing, EA3 muxing, progress bar and SHA-256.

## Build

```
cargo build --release
```

Produces `target/release/atrac3.exe` (the only executable, ~2.1 MB, zero
dependencies). `--release` is required: a debug build is an order of magnitude
slower.

## Usage

```
atrac3 [options] <input.wav> [output.oma]
atrac3 [options] --stdin -o <output.oma>   < input.wav
atrac3 --decode <input> [output.wav]
atrac3 --decode <input> -                     PCM WAV to stdout
atrac3 --decode - - < input.oma               pure stdin -> stdout pipe
atrac3 --decode <input> --stdout | mpv -
atrac3 --inspect <input.oma>
atrac3 --edit <input.oma> [-o <copy.oma>] --tag title=x --cover cover.jpg
atrac3 --strip <input.oma> -o <audio-only.oma>
atrac3 --extract-cover <input.oma> -o <cover image> [--index N]
atrac3 --compare <A.oma> <B.oma>
atrac3 --plus 256 --content-id <40 hex digits> <input.wav> [output.oma]
```

```
atrac3.exe song06.wav -o out_lp2.oma            REM LP2 132 kbps (default tier)
atrac3.exe --lp4 song06.wav -o out_lp4.oma      REM LP4 66 kbps
atrac3.exe --plus 256 --content-id 0123456789abcdef0123456789abcdef01234567 song06.wav out.oma
atrac3.exe --decode out.oma out.wav             REM container, codec and rate all auto-detected
atrac3.exe --lp4 -q --stdin -o out_lp4.oma      < song06.wav
```

Input requirement: **stereo / 44100 Hz / 16-bit PCM WAV**. Encoding streams the
source in 4096-byte blocks with constant memory, and the output is written
atomically (temporary file, then rename). By default the output contains **only
the 96-byte EA3 header plus audio frames** - no tags, no cover art, no
ReplayGain.

`--stdin` (equivalent to using `-` as the input path) spools standard input to an
auto-cleaned temporary WAV and then runs the exact same encoding pipeline as file
mode, so the result is **byte-identical** to passing a file name (verified on 4
full tracks).

### Encoding options

| Option | Notes |
| --- | --- |
| `--lp2` / `--lp4` | select the ATRAC3 tier, `--lp2` by default |
| `--plus <kbps>` | ATRAC3plus encoding, 10 tiers: 32 / 48 / 64 / 96 / 128 / 160 / 192 / 256 / 320 / 352 |
| `--content-id <40hex>` | 20-byte content ID for 3plus output (alternative to `--minimal-header`) |
| `--minimal-header` | 3plus with an all-zero content ID, diagnostics only; use this one for foobar2000 conversion |
| `--max-blocks <N>` | encode only the first N 1024-sample source blocks (debugging) |
| `-o, --output <path>` | output file, defaults to the input name with a `.oma` extension |
| `--stdin` | read the WAV from standard input (equivalent to input path `-`); the output file must be given explicitly |
| `--no-clobber` | refuse to overwrite an existing output file |

> `-b N` / `--max-blocks N` truncates *after* the whole track has been read, which
> is a different finalisation path from "hand it a short WAV as the complete
> input" (the latter pads trailing silent frames), so the two produce different
> frame counts. The Python reference behaves identically and both paths have
> goldens.

### Decoding options

| Option | Notes |
| --- | --- |
| `--decode, -d` | decode ATRAC3plus / LP2 / LP4 / SP -> PCM WAV, bitrate auto-detected |
| `--format <auto\|oma\|riff\|aea\|raw>` | force the container format, `auto` sniffs the magic by default |
| `--sp` | decode a raw bitstream as ATRAC1 / SP |
| `--sp-tail-zero` | with `--sp`: append an all-zero tail frame to flush the last-frame delay |
| `--input-channels <1\|2>` / `--output-channels <1\|2>` | channel count / output channel count for raw SP streams (2 / 2 by default) |
| `--stdout` | write the decoded stream to stdout (equivalent to output path or positional `-`): WAV header first, flushed per batch; input and output may both be `-` |
| `--raw-pcm` | emit bare PCM instead of WAV |

### OMA inspection and metadata tools

| Option | Notes |
| --- | --- |
| `--inspect` | inspect the container and metadata of an OMA, writing nothing |
| `--edit` | edit tags / cover in place without re-encoding (audio payload byte-for-byte unchanged). Atomic in-place replace by default; `-o` or a second positional argument writes a copy; `--in-place` states the intent explicitly |
| `--strip` | drop the entire tag block, output bare EA3 audio (96-byte audio header included) |
| `--extract-cover` | export an embedded cover as a standalone image, `--index N` picks which one (0 by default) |
| `--compare A B` | compare the audio payload of two `.oma` files; exit 0 when identical, 2 when not |

### Metadata writing (all off by default)

| Option | Notes |
| --- | --- |
| `--no-metadata` | force-ignore every metadata option below |
| `-t, --tag K=V` | set a text field (`title` / `artist` / `album` / `track` ... or a raw frame ID) |
| `--remove-tag K` | delete a text field (alias: `--delete-tag K`) |
| `--cover <path>` | embed a cover image (JPEG / PNG); if the container cannot hold it this warns instead of failing (see below) |
| `--remove-cover` | delete all cover images |
| `--metadata-from <F>` | import tags from a FLAC / tagged `.oma` / bare ID3v2.3 file (see the note below) |
| `--clear-metadata` | clear the existing tags first, then apply the operations above |
| `--keep-tags` | encode: carry the input WAV's tags into the `.oma`; decode: write the `.oma` tags into an `id3 ` chunk of the output WAV (both off by default - the reference output is untagged) |
| `--tag-policy <P>` | `auto` (default) / `reference` / `lenient` - see below |
| `--strict-tags` | exit non-zero when tags or a cover could not be written (works for encode and `--edit`; the default is warn-only, because the audio is already fully on disk) |

`--metadata-from` accepts a RIFF/WAVE as well as the three containers the reference
frontend knew about. A WAV is walked for an embedded `id3 ` chunk (ID3v2.2, 2.3 and 2.4
are normalised on the way in) and for `LIST/INFO` (`INAM`/`IART`/`IPRD` ...), and tags
may sit either side of `data`. The reference sniffing path is untouched, so the accepted
set there is unchanged: `fLaC` (Vorbis comments + pictures), a tagged `.oma`
(`ea3`/`ID3` prefix), and a bare ID3v2.3 block whose bytes 4-6 are `03 00 00`; an
untagged `.oma` is accepted and contributes nothing. Still not tag sources: ID3v1, APEv2
and MP4 `udta`, and a *standalone* tag file is still ID3v2.3-only - version normalisation
only happens inside a WAV. Extracting an `id3 ` chunk into `tags.id3` remains the
workaround for those containers.

`--tag-policy reference` reproduces the reference whitelist byte for byte and is the
default for `--metadata-from` on FLAC / OMA / ID3 sources. `lenient` carries whole frame
families (`T???` / `W???` / `APIC`) verbatim and names everything that still cannot be
imported instead of dropping it in silence. `auto` - the command-line default - picks
`reference` for the three legacy containers and `lenient` for anything newer.

Encoding and tagging are two separate phases - the `.oma` is written first, tags are
applied afterwards. Once the audio is on disk a bad `--metadata-from` or `--cover` path
warns and still exits 0, because the expensive part succeeded; `--strict-tags` restores a
non-zero exit. A failure to write the output file itself is always fatal. Check the exit
code and `输出 SHA256`, not the file's existence. See
`docs/metadata_m1_analysis.md` §10-§13 for the full mapping rules.

A cover is a best-effort extra and must never sink a conversion that already ran to
completion. If a picture in the source cannot live in the target container - most often a
GIF or BMP sitting inside a FLAC `PICTURE` block - only that one bad picture is dropped,
while the text tags and any remaining good pictures are written as usual; inside a RIFF/WAVE
`id3 ` chunk only the offending `APIC` is skipped. The check is still the reference's own
JPEG / PNG signature test, not a second, laxer layer. Decoding to WAV is deliberately the
other way round: an `id3 ` side chunk accepts any image format (GIF included) with no
format filter. `atrac1` / `.aea` have no picture area in their container layout, so a cover
is never written there, just noted. Pass `--strict-tags` to get "cannot write means error"
back on the two paths that write tags - encode and `--edit`.  `--strip` accepts the flag but
only ever emits bare audio, so there is nothing for it to change there.

### Progress and exit codes

| Option | Notes |
| --- | --- |
| `--progress <bar\|percent\|off>` | `bar` console progress bar (default, only when stdout is a terminal); `percent` one `Progress: NN%` line per whole percentage point; `off` fully silent. Switches to `percent` automatically when stdout is piped or redirected |
| `-q, --quiet` | disable progress output (equivalent to `--progress off`) |
| `-h, --help` / `-V, --version` | help / version |

Conversion shows a progress bar plus a completion percentage:

```
[LP4] 编码 [###########################] 100.0%  (12055/12055)  402.3 blk/s  ETA 00:00:00  frames=12054
--------------------------------------------------------
完成 LP4   状态 ENCODED_FULL_UNVERIFIED
Bitrate: 66 kbps
编码帧 12054   联合帧 192 字节
第二声道 正常 11874   直通 165   低预算早退 15
输出 2314464 字节   增益组 16551   音调组 5243
输出 SHA256  19417c0b6e94f1be20081385891964204f6300a6d5e5685d8a01959d681cdc5a
耗时 00:00:29   平均 402.2 blk/s   100.0%
```

When stdout is not a console (pipe, redirect, or driven by an outer program such
as foobar2000) the renderer switches to **percentage lines**: one line per whole
percentage point written to stdout, strictly increasing and ending at `100%`. This
is the convention used by lame / flac / oggenc, so an outer program only has to
read stdout line by line to get progress.

```
Progress: 1%
Progress: 2%
...
Progress: 100%
```

The progress bar goes to stderr only, the percentage lines to stdout only, and the
two are mutually exclusive, so an outer program just reads stdout; the summary
(including the `Bitrate:` line) is always on stdout. The single exception is
decoding to stdout - `--decode --stdout`, `-o -` or a positional `-`, including
stdin and stdout both being `-`: there stdout belongs to the PCM alone, so the
banner, progress, summary and `PCM SHA256` are all rerouted to stderr; with `-q`,
stderr stays completely silent. Progress rendering
belongs to the command-line presentation layer and has no counterpart module in the
Python references.

## Decoding and playback

The decode path is symmetric with the encoders and covers all four bitstreams:
**all 10 ATRAC3plus tiers, ATRAC3 LP2 / LP4, and SP**. Containers are detected
automatically - EA3/OMA, RIFF/WAVE (`wFormatTag` 0x0270 ATRAC3, `0xFFFE`
extensible ATRAC3plus), AEA and raw streams - and the extension is only
a routing hint (measured: decoding `x.oma3` and `x.oma` gives byte-identical
output). Output is a PCM16 WAV by default, or bare PCM with `--raw-pcm`.

```
atrac3.exe --decode out.oma out.wav
atrac3.exe --decode stream.bin --sp --sp-tail-zero --raw-pcm -o out.pcm
atrac3.exe --decode song.oma --stdout | mpv -
atrac3.exe --decode song.oma -        | mpv -
atrac3.exe --decode - - < song.oma   | mpv -
atrac3.exe --decode song.aea  --stdout | ffplay -nodisp -autoexit -
atrac3.exe --decode song.oma -o -     | vlc -
```

Decoding carries the same progress bar and completion percentage, then prints a
summary:

```
[LP4] 解码 [############################] 100.0%  (3/3)  4847.3 blk/s  ETA 00:00:00  66 kbps
--------------------------------------------------------
完成 LP4 66 kbps 解码
压缩帧 3 (192 字节/帧)   音频时长 00:00:00
PCM 8192 字节 · 2 声道
耗时 00:00:00   平均 4610.4 fps   100.0%
PCM SHA256   d7ec8a0d0264a4f316cd378a25087e5e2f852b35be45c74b134cc2d873a555be
```

PCM length is derived from the frame count: LP2 / LP4
`(frames-1) x 1024 x 2 channels x 2 bytes`, ATRAC3plus
`(frames-1) x 8192 - 368 x 4`, SP `(frames + tail_zero - 1) x 512 x output channels x 2 bytes`.

### Direct playback to an audio device

This crate declares **zero dependencies** (empty `[dependencies]`), so it ships no
player and never opens the sound card directly. Pipe the decoder into a player
instead: mpv / ffplay / vlc all read WAV from stdin. On that path the stdout byte
stream is **one 44-byte RIFF header plus PCM and nothing else** - banner, progress
bar, summary and `PCM SHA256` are automatically rerouted to stderr, so no player
mistakes the text for audio. Add `-q` if you want the sound without the logs
(stderr goes silent too). For pipes and redirects on Windows use **cmd**:
PowerShell's `>` / `Out-File` corrupt binary data.

## foobar2000 (conversion)

`Preferences -> Conversion -> Output Formats -> Add New`, Type `Custom`:

| Field | LP2 | LP4 |
| --- | --- | --- |
| Encoder | `Custom` | `Custom` |
| Encoder file | `atrac3.exe` (absolute path recommended) | same |
| Extension | `oma` | `oma` |
| Parameters | `--lp2 --stdin -o %d` | `--lp4 --stdin -o %d` |
| Format is | `lossy` | `lossy` |
| Highest BPS mode supported | `16-bit` | `16-bit` |
| Encoder name | `atrac3_lp2` (label shown in the list) | `atrac3_lp4` (label shown in the list) |
| Bitrate (kbps) | `132` | `66` |

For ATRAC3plus just change the tier, and you **must** add `--minimal-header` (or an
explicit `--content-id`), otherwise the encoder refuses to write the EA3 header and
exits with code 1:
`"D:\...\atrac3.exe" --plus 256 --minimal-header --stdin -o %d`, Extension stays
`oma`, Bitrate is the tier you actually used (for example `256`).

![foobar2000 conversion settings: the Custom preset for ATRAC3plus 352](docs/images/foobar2000-encode.jpg)

That is the ATRAC3plus 352 preset in actual use: `Encoder file` is `atrac3.exe`,
`--minimal-header` in `Parameters` is mandatory for the 3plus EA3 header,
`Bitrate (kbps)` is `352`, `Format is` is `lossy` and `Highest BPS mode supported`
is `16-bit`. The screenshot still carries `-q`, which the progress-bar notes below
recommend dropping.

The command **deliberately omits `%s`**: when foobar2000 sees no input placeholder it
feeds the decoded PCM to the encoder over a pipe, so any source format
(FLAC / APE / MP3 / WAV ...) automatically becomes "decode -> PCM -> encoder" and you
never have to create a temporary WAV yourself. The price is that **the pipe carries PCM
only, with no metadata channel**, so `--keep-tags` is a clean no-op in this mode - the
program probes the input for tag blocks first and turns the switch off when there are
none - which is missing information, not a bug.

`Transfer metadata (tags)` and `Transfer attached pictures` on the `Other` page are
foobar2000 writing ID3 / APE tags and cover art into the output file **itself, after the
encoder has exited**. foobar2000 does not know the EA3 container, so it raises
`An error occurred while transferring attached pictures (Unsupported file format) :
"...\xxx.oma"` and records the job as a major problem. Note that the object named in the
error is the output `.oma` and the wording is `while transferring`: the transcode itself
succeeded and the file was written completely - it is foobar2000's own closing step that
fails, and the encoder cannot intervene. Untick `Transfer metadata (tags)`,
`Transfer attached pictures` and `Transfer ReplayGain info` on the `Other` page and the
error goes away.

To get tags actually into the `.oma`, through this program's own EA3 tag area, there are
two dependable routes:

1. File mode: `"D:\...\atrac3.exe" --lp2 %s %d --keep-tags`. foobar2000 writes a temporary
   WAV and hands over its path, and `--keep-tags` reads `id3 ` / `LIST/INFO` from that WAV.
   Whether foobar2000 puts the source tags into that temporary file is not part of its
   published contract - measure it rather than assume it.
2. Tag afterwards (deterministic): `atrac3.exe --edit out.oma --metadata-from source.flac`.
   FLAC / a tagged `.oma` / ID3v2.3 / WAV all work as a tag source and covers come along;
   run it over the whole output directory as a batch step.

**Progress bar: do not add `-q` in pipe mode.** When standard input is redirected
this encoder switches to the percentage protocol automatically, writing one
`Progress: NN%` line to stdout per percentage point (the summary at the end also
gives `Bitrate: NN kbps`), and foobar2000 reads exactly that to draw progress. With
`-q` both stdout and stderr end up 0 bytes, foobar2000 gets no percentage at all and
the bar disappears or stalls - measured, the `.oma` written with and without `-q` is
byte-identical, so `-q` only costs progress visibility and buys no speed or quality.
Because `--stdin` spools the whole PCM to disk before encoding, foobar2000's own
"bytes pushed" ratio races to nearly 100% and then sits there, which is another
reason the percentage lines are the accurate signal. To see duration/bitrate for OMA
in the converted list you need `foo_input_ffmpeg`; the Bitrate (kbps) field in the
Conversion dialog is typed in statically and has nothing to do with what the encoder
outputs.

## foobar2000 (playback via `foo_input_exe`)

Install the `Command-Line Decoder Wrapper (foo_input_exe)` component (foobar2000 1.6+
required), search `command-line` in `Preferences`, Add New, and fill the five fields
as follows:

| Field | Value |
| --- | --- |
| Format name | `atrac1, 3, 3plus` (label shown in the list, anything you like) |
| Decode command | `atrac3.exe --decode "%s" --stdout` (absolute path recommended) |
| File type mask | `*.oma;*.aa3;*.at3;*.aea`, separate multiple patterns with `;` |
| Decoder output format | `WAV` (the default, leave it alone) |
| Write tag types | all empty |

![foobar2000 playback settings: the Command-Line Decoder Setup of foo_input_exe](docs/images/foobar2000-decode.jpg)

The command **deliberately omits `%d`**: with no output placeholder the wrapper reads
the program's stdout directly, which matches this decoder's header-first protocol.
Playback starts immediately; the trade-off is that seeking re-decodes from the start,
so seeks are slow. For fast seeking, write a temporary file and drop `--stdout`
instead: `"D:\...\atrac3.exe" --decode "%s" "%d"` - the whole track is decoded before
audio starts, and the `Progress: NN%` lines on stdout are read as the wait progress.

The mask in the screenshot takes over the native extensions directly with
`*.oma;*.aa3;*.at3;*.aea`. If `foo_input_ffmpeg` / FFmpeg Decoder Wrapper is
installed as well, `.oma` collides and two decoders fight over one extension; a
private extension is then the least friction - put `oma3` in the conversion preset's
Extension and `*.oma3` in the mask here. This decoder identifies the container from
the EA3/RIFF/AEA magic and never depends on the extension.

Two common pitfalls: the command in the screenshot is a bare `atrac3.exe`, which only
resolves when the containing directory is listed in `Additional decoder folders` at
the bottom of that page or present in `PATH`; otherwise foobar2000 reports
`Could not decode, program executable not found`. An absolute path avoids that.
And `%s` should be quoted, otherwise a name with spaces such as `Op.6 .oma` is split
into two arguments.
Tags live inside the EA3 header while this wrapper only reads ID3v1/v2 and APEv2, so
the title/duration shown in the list still requires `foo_input_ffmpeg`, or fall back
to displaying the file name.


## Verification against the references

The reference implementations live outside this repository, were read-only throughout
and were never modified: three frozen trees, for LP2, LP4 and ATRAC3plus. The goldens
below were generated offline from the frozen code; the whole-file SHA-256 of the Rust
output matches. The 3plus goldens use excerpts to keep the repository small, and the
full-track and long-run results are recorded separately in the tables below.

Several modules and identifiers in the reference tree carry a manufacturer name in
their spelling. This crate never reproduces those marks: every such name is cited as
`ref_<tail>`, with the tail kept verbatim, so the mapping is mechanical and
one-to-one and any symbol in this crate still traces back to the frozen source.

The golden corpus (`tests/data/`, about 139 MB of reference transcripts and input
excerpts) and the `tools/golden/` generators that produce it are kept in the
internal repository; the public tree ships the crate source, the constant-table
generators, the provenance audit tooling, the docs and the self-contained tests, so
a fresh clone of the public tree runs the 5 self-contained groups. Every table below
was produced by the full suite in the verification harness.

| Case | Output | Result (whole-file SHA-256) |
| --- | --- | --- |
| LP2 song06 full track | 12054 frames / 4628832 B | `c2fa8615...635f01cc` matches, and byte-identical to the reference's own `testwav\song06.oma` |
| LP2 song07 full track | 12367 frames / 4749024 B | `190dd576...66ee3c9a` matches |
| LP4 song06 full track | 12054 frames / 2314464 B | `19417c0b...681cdc5a` matches (15 low-budget early-exit frames) |
| LP4 song07 full track | 12367 frames / 2374560 B | `d1e69f8f...325410f` matches (58 low-budget early-exit frames) |
| LP2/LP4 full track over `--stdin` | the same 4 outputs | byte-identical to file mode (all 4 whole-track SHA-256 match) |
| LP2 song06 prefix | 4000 / 200 / 100 / 8 frames | matches |
| LP2 synthetic 80-block stereo | 80 frames | matches (whole file + payload) |
| LP4 song06 prefix | 1200 frames | `9fba984f...aa10676e` matches (low-budget early-exit frames 941/1008/1009 included) |
| LP4 song06 prefix | 200 frames | `109c32ef...2884f74a` matches |
| LP4 song06 prefix | 64 frames | matches (Finalize zero-block = 0 branch) |
| LP4 song07 prefix | 1000 frames | `a1659fee...eb318b52` matches |
| LP4 synthetic 80-block stereo | 80 frames | matches (whole file + payload) |

> The four rows marked "full track" come from a one-off whole-track re-verification:
> both the whole-track PCM and the reference's own `.oma` live outside the repository,
> and the check used the very same release executable built above. The automated
> goldens in the repository use a 20-second excerpt (864 frames) and a block-aligned
> excerpt (63 frames) to stay small; both run through the same encoding pipeline.

### ATRAC3plus

| Case | Coverage | Result |
| --- | --- | --- |
| Frame-level intermediate layer | bitplane / gain / spectrum / tonality / state machine / synthesis window / mux (34 `plus_*.rs`) | value-for-value identical to the frozen reference |
| End-to-end encode | all 10 tiers 32-352 kbps | byte-identical to `tests/data/plus_e2e/atrac3plus_*.bin` |
| 2 MiB real-recording long run | 352 and 128 kbps, 258 frames each | frame count and SHA-256 as in `tests/data/plus_e2e_long/digest.txt` |
| 1 MiB real-recording long run | 352 kbps, 132 frames | as above, additionally covering the final batch of a long input |
| Tail material and intermediate layer | long 64/192/352, medium 48/128, tail 32/128/352 | non-block-aligned finalisation byte-identical |
| Decode | all 10 tiers | `DecodeStream` reproduces every byte of `plus_decode/<rate>/dec.pcm`, including chunked feeding |
| Whole-track decode | 352 kbps real recording | 49371756 B, `4999248e...620604b9`, `--decode --stdout` byte-identical to writing a file |

### SP / LP2 / LP4 decode

| Case | Coverage | Result |
| --- | --- | --- |
| LP2 / LP4 control streams | `tests/data/decoder_ref/lp{2,4}_control.oma` | PCM byte-identical to `*.ref.pcm` |
| SP raw stream | `sp_sine.raw` + `--sp-tail-zero` | PCM byte-identical to `*.ref.pcm` |
| Merged command line | container detection, `--raw-pcm`, `--stdout` header-first, progress protocol | `tests/cli_decode_parity.rs`, `tests/decoder_parity.rs` |

### OMA metadata

| Case | Coverage | Result |
| --- | --- | --- |
| `atrac_metadata.py` contract | 205 golden cases | `tests/metadata_parity.rs` byte-identical |
| M1 supplementary interface | 216 golden cases, 12 profiles (10 3plus tiers + LP2 + LP4) | `tests/metadata_m1_parity.rs` byte-identical, covering edit / extract-cover / strip / compare / inspect |

Automated tests (49 test groups / 167 tests, all passing; the 5 self-contained
groups also run in the public tree, which does not ship the golden corpus):

```
cargo test --release
```

`tests/*_parity.rs` checks the intermediate layer (x87 float semantics, MDCT, mode
decision, quantization, bit-allocation stages) value-for-value against the
reference; `tests/e2e_profiles.rs` synthesises deterministic WAVs in a temporary
directory, runs a full end-to-end comparison for both tiers, and checks the EA3
container header, prefix mode and input validation; `tests/e2e_real_audio.rs` runs an
end-to-end comparison on a 20-second excerpt (864 frames) and a block-aligned excerpt
(63 frames) of a real recording. The 3plus `tests/plus_*.rs` check gain, tonality,
spectrum, state machine and synthesis window value-for-value, and cover 10-tier
end-to-end encoding, decoding and non-block-aligned finalisation.
`tests/cli_stdin_parity.rs` drives the exe as a child process and verifies that the
piped input of LP2 / LP4 / 3plus produces byte-identical output to file mode, with
percentage lines strictly increasing and ending at 100%.

Whole-track speed reference (4:39 stereo): LP2 about 1150 blk/s, LP4 about 850 blk/s,
12-14 seconds per track.

## Table provenance and reproduction

Every table must have a traceable origin in the frozen reference; no value may be
hardcoded just to make the output match. The generators under `tools/` read the
frozen reference only, export Rust constants and emit comparison goldens; each header
states which reference directory and files it reads.

```
python tools/verify_provenance.py --scope --goldens   # --goldens needs tools/golden/
```

- `tools/gen_*.py`: constant-table generators, writing out `src/tables.rs`,
  `src/tables2.rs`, `src/atrac3plus/tables.rs`,
  `src/atrac3plus/encoder/tables.rs`.
- `tools/golden/`: intermediate-layer and metadata golden generators, all of which
  only `import` the frozen code. They read private reference transcripts and the
  private input corpus, so they live in the internal repository only.
- `tools/plus_data_scope.json`: the manifest of reference data the ATRAC3plus encoder
  actually references; `--scope` uses it to confirm nothing outside the manifest was
  read.
- Details in `tools/README.md`.

## Layout

```
src/
  main.rs         argument parsing, progress protocol, atomic output, header-first
  cli_plus.rs     ATRAC3plus tier table and argument validation
  coordinator.rs  LP2/LP4 encode scheduling (mode decision -> quantize -> mux)
  worker.rs       streaming pipeline over 4096-byte source blocks
  lp2.rs lp4.rs   tier entry points and tier constants
  bits.rs syntax.rs quantizer.rs allocator.rs bandimp.rs
  stage03.rs stage09.rs mode.rs gain.rs dsp.rs writer.rs
                  bitstream / syntax / quantizer / bit allocation / mode decision /
                  gain / DSP / mux
  f80.rs x87asm.rs  x87 long-double semantics (PC=53)
  tables.rs tables2.rs  design constants exported from the frozen reference by tools/gen_*.py
  wav.rs bytes.rs sha256.rs progress.rs metadata.rs
                  WAV parsing / byte helpers / SHA-256 / progress rendering / OMA metadata
  decode.rs       unified decode entry: container and rate detection, batching,
                  progress, header-first
  decoder/        SP + LP2/LP4 decoders (merged verbatim from the frozen atrac_decoder crate)
    atrac1/       SP: spectrum dequant, inverse transform, synthesis QMF, PCM, data
    atrac3/       LP2/LP4: container, entropy decode, FFT, post-rotate, gain,
                  joint stereo, synthesis QMF, PCM, DSP constants, data
    gen.rs        closed-form table generators (verified bit-exact)
  atrac3plus/     ATRAC3plus decode kernel: bitplane, gain, spectrum, tonality,
                  inverse transform, synthesis window, EA3 stream
    encoder/      ATRAC3plus encoder: dsp / seed / alloc / post / writer / stream
tools/            constant-table and golden generators, provenance audit tooling
docs/             ATRAC3plus encoder design, implementation status, metadata interface analysis
tests/            49 test groups / 167 tests; the tests/data/ golden corpus ships
                  with the internal repository only
```

## License

Copyright (c) 2026 Kurisu Chan.

Licensed under the GNU General Public License v3.0 or later
([GPL-3.0-or-later](LICENSE)).

Special notice: this project's code is additionally licensed to the
https://github.com/losses/rune project under the Mozilla Public License 2.0
(MPL-2.0).  The base license above still applies to everyone else.
