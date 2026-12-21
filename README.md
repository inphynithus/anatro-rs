# anatro-rs

Audio fingerprint scanner for detecting intro and outro boundaries in media files.
Designed for batch processing of episodic content using acoustic fingerprinting via Chromaprint
and cross-correlation refinement via FFT-based convolution.

## Requirements

- [chromaprint](https://acoustid.org/chromaprint) — must be installed and discoverable via the
  linker (e.g. `libchromaprint-dev` on Debian/Ubuntu, `chromaprint` on Arch).
- Rust toolchain (see `rust-toolchain.toml`).

## Build

```
cargo build --release
```

The binary will be at `target/release/anatro-rs`.

## Usage

```
anatro-rs [--log [LEVEL]] <COMMAND>
```

Use `-h` for a summary, `--help` for full help (e.g. `anatro-rs scan --help`),
and `-V` or `--version` for the installed version.

### scan

Choose a directory or a single file. Supply a reference episode and at least one
of `--sample-intro` and `--sample-outro`. Both accept `MM:SS`, `HH:MM:SS` or seconds.

```sh
anatro-rs scan --target episodes --sample-reference 01.mkv --sample-intro 00:10 --track 0
anatro-rs scan --file episodes/02.mkv --sample-reference episodes/01.mkv --sample-outro 02:30 --json
```

A bare reference filename must match a file in the scan. Use a relative path
with a directory component or an absolute path for an external reference.
If you omit `--track` and the reference has multiple audio tracks, the scanner
prompts once and reuses the selected index for every episode.

| Flag                        | Default | Description                                          |
|-----------------------------|---------|------------------------------------------------------|
| `--target <DIR>`            | —       | Directory containing `.mkv`/`.mp4` files             |
| `-f, --file <FILE>`         | —       | Single media file to process                         |
| `--sample-reference <FILE>` | required | Reference episode (filename or path)               |
| `--track <INDEX>`           | auto    | Audio track index, starting at `0`                  |
| `--sample-intro <MM:SS>`    | —       | Timestamp of the intro in the reference episode      |
| `--sample-outro <MM:SS>`    | —       | Timestamp of the outro in the reference episode      |
| `--sample-size <SECONDS>`   | `10.0`  | Duration of the extracted reference sample           |
| `--preset <NAME>`           | first   | Named heuristic preset from `presets.json`           |
| `--offset <SECONDS>`        | `0.0`   | Shift match times, e.g. `--offset=-0.5`             |
| `-t, --threads <N>`         | `4`     | Worker threads for parallel scanning                 |
| `-p, --progress`            | off     | Show per-thread progress spinners                    |
| `--progressive`             | off     | Search likely blocks first within the preset bounds  |
| `--force`                   | off     | Skip cache reads and re-scan every file              |
| `--json`                    | off     | Print JSON to stdout and skip cache reads and writes |

#### Progressive search

```sh
anatro-rs scan --target episodes --sample-reference 01.mkv --sample-intro 00:53 --sample-outro 22:02 --progressive --json
```

Use this mode for a batch from one season. It divides each search range into
thirds. The scanner reads an extra 5 seconds before each block and the sample
length plus 5 seconds after it, clipped to the preset bounds. A miss advances
to the next unvisited block. Short ranges and the reference use the full
window. A block extraction error triggers a full-range retry.

Intro and outro start positions have independent Dirichlet priors with one
count per third. The reference contributes one observation. After each batch
of eight files, strong new matches update the counts using episode-relative
times before offsets. Counts reset on each scan. Cached results do not train
the model. Use `--json` for comparisons or `--force` to replace cached results.

The first fingerprint match with at most 10% differing bits triggers early
refinement. Otherwise the best candidate within the usual 20% threshold
is refined after all blocks have been checked. The default full scan is
preferable for repeated cues, since a later block may have a better match.
Additional seeks and overlapping audio can make misses slower.

### check

Look up an existing file with `-f, --file <FILE>`. A cache hit exits with status
`0`. A miss exits with status `1`, even with `--json`. JSON output includes
`hash`, `cached` and `entry` (`null` on a miss).

```sh
anatro-rs check --file episodes/02.mkv --json
```

### Development commands

Enable `debug` and `sample-extract` with `cargo build --features dev`.

**debug** compares a match in `-f, --file` against `-e, --expected` in seconds.
Pass a reference path and either `--sample-intro` or `--sample-outro`.
Optional `--sample-size` (default 10 seconds) and `--track` work as in `scan`.
The command writes diagnostic WAV files in the current directory.

```sh
target/debug/anatro-rs --log info debug -f episodes/02.mkv -e 10 --sample-reference episodes/01.mkv --sample-intro 00:10 --track 0
```

**sample-extract** exports a PCM WAV clip. Specify the source with `-t, --target`,
the time interval with `-r, --range` and the destination with `-o, --output`.
Use `--track` to select a zero-based audio track.

```sh
target/debug/anatro-rs sample-extract -t episodes/01.mkv -r 00:00:10-00:00:20 -o intro.wav --track 0
```

## Supported Formats

Decoding is handled by [Symphonia](https://github.com/pdeljanov/Symphonia). Any container and
codec combination supported by Symphonia is accepted. Common tested configurations:

| Container | Codecs                        |
|-----------|-------------------------------|
| MKV       | AAC, FLAC, MP3, Opus, Vorbis  |
| MP4       | AAC, FLAC                     |

## Presets

On first run, a default preset file is created at:

```
$XDG_CONFIG_HOME/anatro-rs/presets.json   (Linux)
~/Library/Application Support/anatro-rs/presets.json   (macOS)
```

A preset defines search bounds as fractions of the episode duration, segment
durations and offsets in seconds. With multiple presets, use `--preset <NAME>`
to select one explicitly. The current JSON parser sorts keys, so the default
is the first name in lexicographic order.

```json
{
  "anime_default": {
    "intro": {
      "search_bounds": [0.0, 0.25],
      "intro_duration": 90.0,
      "offset": 0.0
    },
    "outro": {
      "search_bounds": [0.75, 1.0],
      "outro_duration": 90.0,
      "offset": 0.0
    }
  }
}
```

## Caching

Scan results are persisted in a key-value file store:

```
$XDG_CONFIG_HOME/anatro-rs/cache/
```

The cache key is the 64-bit FNV-1a hash of the filename including its extension.
Files with the same name in different directories share an entry. Scans reuse
cached timings and retry missing segments. Use `scan --force` to refresh entries
after changing tracks, samples or presets. With `scan --json`, the cache is
neither read nor updated, even with `--force`.

## External Reference Samples

`--sample-reference` accepts an absolute path to a file that is not part of the scanned set.
This is useful when the canonical reference episode is not in the batch directory. An offset
may be required to compensate for encoding differences between the external file and the
targets. Use `--offset` or the `offset` field in `presets.json` for this.

## Logging

Logging is off by default. Use `--log debug`, `--log info` or `--log warn`
before the command. A trailing `--log` without a level enables `info`.

The `RUST_LOG` environment variable takes precedence and accepts the standard `env_logger`
filter syntax for fine-grained control (e.g. `RUST_LOG=anatro_rs=debug,symphonia=warn`).

## Comparing fingerprint implementations

`cargo test --test synthetic` checks the active fingerprint adapter against
108 raw words captured from libchromaprint 1.6.2 on 16 seconds of deterministic
mono PCM at 11,025 Hz. A mismatch reports length, changed words and flipped
bits at corresponding positions. Keep the [native reference](tests/fixtures/chromaprint-1.6.2.json)
fixed when switching implementations. If the adapter type changes, update the
constructor in [the test](tests/synthetic.rs) along with the scanner.

For an end-to-end comparison, install FFmpeg with FLAC and AAC encoders and run
the following command on each revision using the same FFmpeg build.

```sh
cargo test --release --test synthetic -- --include-ignored --nocapture
```

The test generates temporary 96-second episodes at 22.05, 24, 32, 44.1, 48 and 96 kHz,
runs `scan --json` with an external reference and measures timing error against the original sample
positions. It checks missing segments separately. This catches false positives
and measures the final result after cross-correlation, which can mask changes
in the raw fingerprints.

| Scenario | Expected result | Native error in ms (intro / outro) |
| --- | --- | --- |
| MKV/FLAC, fractional shifts | Both segments | 0 / 0 |
| MP4/AAC at 22.05 kHz, same shifts | Both segments | +46.440 / +46.803 |
| MP4/AAC at 24 kHz, same shifts | Both segments | +42.630 / +42.340 |
| MP4/AAC at 32 kHz, same shifts | Both segments | +32.018 / +32.345 |
| MP4/AAC at 44.1 kHz, same shifts | Both segments | +23.220 / +23.492 |
| MP4/AAC at 48 kHz, same shifts | Both segments | +21.315 / +21.624 |
| MP4/AAC at 96 kHz, same shifts | Both segments | +10.703 / +10.993 |
| Lower volume and added noise | Intro at 0 s only | 0 / — |
| Outro at the start of its search window | Outro at 72 s only | — / 0 |
| Unrelated music or silence | No matches in either file | — / — |

These measurements used libchromaprint 1.6.2 and FFmpeg n9.1. Positive errors
mean late detections. The test allows one PCM sample for FLAC and 50 ms for
AAC to accommodate encoding and seeking differences.

## Audio resampling

For a decoded rate of `R` Hz, the minimum number of sinc phases is
`p = 11025 / gcd(11025, R)`. Rubato can select a filtered sample directly
when the table size is a multiple of `p`. Integer downsampling keeps the
128-phase table. For `2 ≤ p ≤ 147`, the scanner uses the largest multiple
of `p` up to 147. Larger grids fall back to cubic interpolation with 128
phases, as tested at 32 kHz. Audio at 11,025 Hz bypasses resampling.

For HE-AAC, check the decoded rate
in the `sample-extract` log with `--log info`. It can differ from the rate
reported by `ffprobe`.

## License

See repository root for licensing information.
