# StlipSeven `.mka` Backup Format: Specification (v1)

Audience: an implementer building read (and optionally write) support in another tool, with no access to the StlipSeven source. The reference implementation is `stlipseven/backup.py` (`_mux_mka`, `_unpack_mka_stems`, `_read_mka_attachment`, `restore_backup`). Where this spec and the reference disagree, treat it as a spec bug and tell the maintainer.

## 1. Purpose
A `.mka` file is a lossless, single-file archive of one Teenage Engineering TP-7 multitrack WAV recording (12 channels at 48 kHz = 6 stereo pairs, or 6 channels at 96 kHz = 3 stereo pairs). It keeps only the stereo pairs that contain audio (optionally all of them) and enough metadata to rebuild the original WAV bit-for-bit.

It is a plain, standard Matroska Audio file. Any Matroska tool can open it. No custom EBML elements are used.

## 2. Terminology
| Term | Meaning |
|---|---|
| Pair | A stereo pair of adjacent channels in the original WAV. Pair `k` (1-based) covers channels `2k-1` and `2k` (1-based). |
| Stem | The 2-channel audio of one pair, stored as one Matroska audio track. |
| Manifest | A JSON document attached to the file as `manifest.json` (section 4). |
| Present pair | A manifest pair entry whose `flac_filename` is a non-empty string. Only present pairs have a track. |

## 3. Container layout
- **Doctype:** `matroska`, as written by `mkvmerge` (v104 tested). Extension `.mka`.
- **Audio tracks:** one per present pair, no other track types.
  - Codec `A_FLAC` (default). The FLAC stream is 2 channels with the original sample rate and bit depth (16, 24 or 32 bit).
  - Codec `A_PCM/INT/LIT` or `A_PCM/FLOAT/IEEE` when FLAC cannot be used (32-bit float, or 32-bit PCM when the encoder lacks FLAC 32-bit support). The track holds raw little-endian samples.
- **Track order:** ascending `pair_index`. This is the only normative link between tracks and pairs (section 5).
- **Track name (`Name` element):** the pair's display name (manifest `name`). It is informational and can be a user-defined label such as "Drums". Never use it to identify a pair.
- **Attachment:** exactly one attachment named `manifest.json`, media type `application/json`.
- **Not used:** chapters, tags, cue markers as chapters (cue markers live only in the manifest), video, subtitles. Readers must ignore anything they do not understand.

```mermaid
flowchart LR
  subgraph MKA[".mka (Matroska)"]
    A[Attachment: manifest.json]
    T0["Track 0 A_FLAC (pair 1)"]
    T1["Track 1 A_FLAC (pair 3)"]
    T2["Track 2 A_FLAC (pair 5)"]
  end
  A -. "stereo_pairs[].flac_filename != null, ascending pair_index" .-> T0
  A -.-> T1
  A -.-> T2
```

## 4. Manifest (`manifest.json`)
UTF-8 JSON object. Unknown keys must be preserved or ignored, never rejected. `format_version` is currently `1`.

### 4.1 Top-level fields
| Key | Type | Meaning |
|---|---|---|
| `format_version` | int | `1`. Refuse (or warn loudly) on a higher major version. |
| `backup_format` | string | `"mka"` for this container. The same manifest schema is used by the legacy `.tp7/` folder format (`"flac"`). |
| `source_filename` | string | Original WAV file name, e.g. `Jam_Alpha.wav`. Sanitize before using as a path (section 8). |
| `tp7_file` | object or null | TP-7 device metadata when backed up over USB (`file_id`, `filename`, `display_path`, `size_bytes`, `parent_id`, `folder_path`, `modified_timestamp`), else null. Informational. |
| `original_size_bytes` | int | Byte size of the original WAV, including header and trailer. |
| `sample_rate` | int | Hz. |
| `bit_depth` | int | 16, 24 or 32. |
| `sample_format` | string | `"pcm"` or `"float"`. |
| `num_channels` | int | Channel count of the original WAV (12 or 6 for the TP-7). |
| `num_frames` | int | Frames (samples per channel) in the original `data` chunk. |
| `duration_seconds` | float | `num_frames / sample_rate`. |
| `threshold_db` | float | Silence threshold in dBFS used when the pairs were classified. |
| `include_silent` | bool | True when silent pairs also have tracks. |
| `metadata_bpm`, `detected_bpm` | float or null | Tempo from the file's `acid` chunk, and the detected tempo. |
| `tempo_pair_index` | int or null | Pair used for tempo detection. |
| `beat_offset_seconds` | float | Detected beat-phase offset. |
| `metadata_root`, `detected_root` | string or null | Musical key root (e.g. `"C"`). |
| `detected_scale` | string or null | `"major"` or `"minor"`. |
| `key_confidence` | float or null | 0..1. |
| `bwf` | object or null | BWF `bext` fields: `description`, `originator`, `originator_reference`, `origination_date`, `origination_time`, `time_reference_samples`. |
| `cue_markers` | array | Objects `{cue_id, sample_offset, time_seconds, label}`. |
| `stereo_pairs` | array | One entry for every pair in the original WAV (section 4.2). |
| `riff_header_b64` | string | Base64 of every byte of the original WAV before the first `data` payload byte (RIFF/WAVE header, `fmt `, `bext`, `acid`, `cue `, `LIST` and so on). May be empty. |
| `riff_trailer_b64` | string | Base64 of every byte after the `data` payload (padding, trailing chunks). May be empty. |

Each of `riff_header_b64` and `riff_trailer_b64` is capped at 16 MiB when written. If either is empty, the restorer synthesizes a plain header (section 7.3).

### 4.2 `stereo_pairs[]`
Always one entry per pair of the original file, in ascending `pair_index`, whether or not it has a track.

| Key | Type | Meaning |
|---|---|---|
| `pair_index` | int | 1-based pair number. |
| `left_channel`, `right_channel` | int | 1-based channel numbers in the original WAV. |
| `name` | string | Display name (default `Track N (Ch L-R)`, or a user/profile label). |
| `peak_dbfs`, `rms_dbfs`, `left_peak_dbfs`, `right_peak_dbfs` | float or null | Null means digital silence (negative infinity). |
| `has_audio` | bool | Above the silence threshold. |
| `is_digital_zero` | bool | All samples zero. |
| `flac_filename` | string or null | Virtual stem filename (for example `pair3_ch5-6.flac`, or `.wav` for PCM tracks). Null means no track. In an `.mka` it is not a real file name inside the container; it is the name the stem should have when extracted. |

Example (shortened): `{"pair_index":3,"left_channel":5,"right_channel":6,"name":"Track 3 (Ch 5-6)","has_audio":true,"is_digital_zero":false,"flac_filename":"pair3_ch5-6.flac", ...}`

## 5. Track to pair mapping (normative)
1. Take `stereo_pairs`, keep entries with a non-empty `flac_filename`, and sort ascending by `pair_index`. Call this list `P` (length `n`).
2. List the file's audio tracks in container order. Call this `T` (length `m`).
3. Require `n == m`. If not, the file is corrupt or not a StlipSeven backup. Reject it.
4. Track `T[i]` holds the stem of pair `P[i]`.

Do not match by track name, track UID or `flac_filename`. Also require every track to be 2-channel, with a sample rate and bit depth that match the manifest.

## 6. Reading

### 6.1 Manifest only (no Matroska library needed)
Useful for listing, inspection and metadata. The reference does this with about 100 lines of standard-library EBML parsing:
1. Read the EBML header element (`0x1A45DFA3`) and skip its body.
2. Read the Segment element (`0x18538067`). Its size may be "unknown" (all-ones); treat that as "until end of file".
3. Walk the Segment's direct children (ID then size). For every child that is not Attachments (`0x1941A469`), skip its body. `mkvmerge` writes the Attachments element before the Clusters, so the walk stops early.
4. In Attachments, find an `AttachedFile` (`0x61A7`) whose `FileName` (`0x466E`) is `manifest.json`, and return its `FileData` (`0x465C`).
5. Reject an Attachments element larger than 16 MiB.

If you use a Matroska library or `mkvextract <file> attachments 1:manifest.json`, the result is the same. The manifest has attachment ID 1.

### 6.2 Getting stems
Demux each audio track in `T` and write it under the name `P[i].flac_filename` (or any safe name).
- With MKVToolNix: `mkvmerge -J file.mka` lists tracks (`id`, `type`, `codec`); then `mkvextract file.mka tracks ID:out.flac ID:out2.flac ...`.
- With ffmpeg or a library: copy packets of each audio stream without re-encoding.

Extraction gotchas seen in practice:
- **FLAC:** `mkvextract` rewrites the FLAC metadata (padding and seek table are dropped). The bytes differ from the original `.flac`, but the decoded samples are identical. Never compare file bytes; compare decoded samples.
- **PCM:** `mkvextract` writes a WAV that begins with a `JUNK` chunk ahead of `fmt `. Parse RIFF chunks properly; do not assume a 44-byte header. Use the `data` chunk payload only.

### 6.3 Decoding a stem to PCM
Decode FLAC (or read the PCM payload) to interleaved little-endian samples at the manifest's `bit_depth`. For `bit_depth` 24, samples are 3 bytes. The decode must be lossless. Do not dither, resample or convert to float.

## 7. Restoring the original WAV (bit-exact)
Inputs: manifest plus decoded stems. Output: a file byte-identical to the original.

1. `stride = num_channels * (bit_depth / 8)`; `sampwidth = bit_depth / 8`.
2. Header = `base64decode(riff_header_b64)` if non-empty, else a synthesized header (7.3).
3. Write the header.
4. For `num_frames` frames, build each output frame as zeros, then for each present pair copy that pair's left sample into channel `left_channel - 1` and its right sample into channel `right_channel - 1`. Channels of pairs with no track stay digital zero.
5. Write the trailer = `base64decode(riff_trailer_b64)` if non-empty.
6. Write to a temp file in the destination folder, then rename, so a crash never leaves a partial WAV.

Notes:
- Process in chunks (the reference uses 64k frames), never the whole file in memory. Files are hundreds of MB.
- If a stem is shorter than `num_frames`, the missing frames are zero.
- Bit-exactness holds only when all pairs that were non-silent have tracks. A backup made without `include_silent` restores noise-floor pairs as zeros by design; the restored file then differs from the original in those channels.
- `original_size_bytes` should equal the restored file size when the header and trailer are present. Use it as a sanity check.

### 7.3 Synthesized header (only when `riff_header_b64` is empty)
Write a standard 44-byte RIFF/WAVE header: PCM format tag 1 (3 for float), `num_channels`, `sample_rate`, `byte_rate`, `block_align = stride`, `bit_depth`, `data` size `num_frames * stride`. The reference switches to RF64 above 4 GiB.

## 8. Safety requirements
- Parse only the `manifest.json` attachment as JSON. Cap its size (16 MiB).
- Never use `flac_filename` or `source_filename` as a path unchecked. Reject empty names, `/`, `\`, `.`, `..`, and any resolved path that leaves the destination folder. For `source_filename`, use only the base name.
- Cap `riff_header_b64` / `riff_trailer_b64` decoded size (16 MiB).
- Validate numeric fields (`num_channels`, `sample_rate`, `bit_depth`, `num_frames`, channel indices within `1..num_channels`) before allocating anything.
- Use a temp directory for extracted stems and delete it afterwards, including on error.

## 9. Writing (optional)
If your tool also writes `.mka` backups:
1. Analyze the WAV: sample rate, bit depth, format, channels, frames, header and trailer slices, per-pair peak/RMS, silence classification.
2. For each stored pair, extract a 2-channel stem and encode it losslessly (FLAC; for 32-bit float or unsupported 32-bit PCM keep raw PCM).
3. Build the manifest with an entry for **every** pair; set `flac_filename` only for stored pairs, and `include_silent` accordingly.
4. Mux the stems in ascending `pair_index` order, one track each, with the pair name as track name and `manifest.json` as an attachment (`application/json`). Reference command:
   `mkvmerge -o out.tmp --attachment-name manifest.json --attachment-mime-type application/json --attach-file manifest.json --track-name 0:"Track 1 (Ch 1-2)" pair1_ch1-2.flac --track-name 0:"Track 3 (Ch 5-6)" pair3_ch5-6.flac`
   Treat `mkvmerge` exit code 1 (warnings) as success and 2 as failure.
5. Write to a temp name beside the target, then rename.
6. If no pair would be stored (all silent), do not write an `.mka`. Matroska needs at least one audio track. The reference falls back to the legacy `.tp7/` folder.
7. To skip an existing backup, compare `original_size_bytes` and `include_silent` of its manifest against the source.

## 10. Compatibility
- The manifest schema equals the legacy `.tp7/` folder format (`manifest.json` + stems named by `flac_filename`). A tool that already reads `.tp7/` folders can support `.mka` by unpacking tracks to a temp folder and reusing that code. This is what StlipSeven does.
- The legacy format may also contain `.wav.xz` stems. `.mka` never does.
- `.wv` (WavPack) backups are a different format with no manifest.

## 11. Edge cases
| Case | Behavior |
|---|---|
| No attachment, or invalid JSON | Reject with a clear error. |
| Track count differs from present pairs | Reject. |
| `include_silent` true | Every pair has a track (up to 6). |
| 6-channel / 96 kHz file | 3 pairs; same rules. |
| Non-TP-7 WAV in a manifest | Handle any `num_channels` with even pairing; channel indices come from the manifest. |
| User renames a track in a player | Ignore; mapping is by order. |
| File re-muxed by another tool that reorders or drops tracks | Out of scope; reject if the count differs. |

## 12. Conformance tests
Provide these checks in the new tool. Fixtures can be generated with StlipSeven (`stlipseven demo-wav` then `stlipseven backup demo.wav --format mka --include-silent`).
1. **Manifest read:** the manifest read without any Matroska tool equals the one from `mkvextract ... attachments 1:`.
2. **Bit-exact restore:** with `--include-silent`, restoring gives a SHA-256 identical to the source for 12ch/48k/24-bit, 12ch/48k/32-bit and 6ch/96k/24-bit.
3. **Mapping:** a fixture where pairs 1, 3 and 5 are present gives 3 tracks and maps them to pairs 1, 3, 5 regardless of track names. Rename the tracks and confirm the result is unchanged.
4. **Rejects:** no attachment, corrupt JSON, track-count mismatch, `flac_filename` with `../`.
5. **Zero-filled silent pairs:** without `include_silent`, restored channels of absent pairs are all zero and present pairs match the source.
6. **PCM stem:** a PCM-track fixture (32-bit float) extracted with `mkvextract` (with its `JUNK` chunk) restores bit-exact.

## 13. Open items for the spec owner
> [!NOTE]
> - Sections 1–12 document the legacy `manifest.json` `.mka` backup format.
> - Large files over 4 GiB (RF64 WAV) are handled by the reference restore path for the synthesized header only. They have not been tested with `.mka`.

---

## 14. Session Archives (`session.json`, Schema v1..v3)

StlipSeven also creates **session archives**: single-file `.mka` containers packaging independent field-recorder WAVs (e.g., mono per track, stereo per stereo-linked pair) into one multitrack session. Reference implementation: `stlipseven/session_archive.py` in `manchoz/stlipseven`.

### Attachment dispatch (normative)
- Dispatch strictly on the Matroska `Attachments` filename — **never** on the file suffix:
  - `manifest.json` (and no `session.json`) → legacy stereo-pair backup path (§1–§12).
  - `session.json` (media type `application/json`, and no `manifest.json`) → session archive path.
  - Both present, duplicate `manifest.json`/`session.json`, or neither present → fail closed.
- Cap `session.json` at `8 MiB` (within the `16 MiB` `Attachments` ceiling).

### Schema & versioning (`v1..v3`)
- `"schema"`: must equal `"stlipseven.session-archive"`.
- `"schema_version"`: strict integer in `1..=3` (reject booleans, floats such as `1.0`, strings, or unsupported integers).
- Project-level fields: non-empty `project_id`, positive `sample_rate`, `bit_depth` in `{16, 24}`, `sample_format == "pcm"`, non-negative `frame_count`, optional positive `metadata_limit_bytes`.
- `alignment` object:
  - **v1:** `bwf_time_reference_samples` must be a strict integer; `strategy` (if present) must be `"common-timeline-zero"`.
  - **v2 / v3:** `strategy` must be `"common-timeline-zero"` (integer `bwf_time_reference_samples` and non-null per-track `bwf_time_reference`) or `"common-start-override"` (both may be `null`; container tracks still start at timeline zero with equal frame counts).
- **v3 `analysis` object** (session-level cached analysis):
  - `threshold_db` (finite number), `tempo_track` (null or matching `track_id`), `tempo_track_selection` (`null` when `tempo_track` is null, else `"auto"` / `"explicit"`), `bpm` (`null` or positive finite), `bpm_confidence` / `key_confidence` (`null` or finite in `[0.0, 1.0]`), `key_root` & `key_scale` (both `null` or both non-empty strings).

### Tracks & TrackUID mapping (normative)
- Audio tracks use `A_PCM/INT/LIT` (16/24-bit integer PCM) with real channel counts: `1` (`layout: "mono"`) or `2` (`layout: "stereo"`). Mono tracks MUST stay `StemChannels::Mono` (never duplicated to stereo).
- Every container audio track MUST carry a unique, non-zero Matroska `TrackUID` (`0x73C5`). Join manifest tracks to container tracks strictly by `container_track_uid == TrackUID` — never by track position or `Name`.
- Cross-check container `Channels`, `SamplingFrequency`, `BitDepth`, and `CodecID` against the manifest.
- Per-track fields: unique non-empty `track_id`, `logical_name`, `track_numbers` (array of non-negative ints), `layout`, `channels`, `sample_rate`, `bit_depth`, `frame_count`, optional `sample_format` (`"pcm"` if present), 64-char lowercase hex `payload_sha256`, non-empty `source_filename`, positive `container_track_uid` & `container_track_number`, `bwf_time_reference` (int or `null`), `bwf_originator` (string or `null`), `metadata` object, and (on v3) `role` (`"track"` | `"mix"`) + `analysis` (`is_digital_zero: bool`, `peak_db: f32 | null` with `peak_db == null` iff `is_digital_zero`, `rms_db: f32 | null`).
- **Integrity verification:** verify decoded frame count `== track.frame_count` (no silent zero-padding) and stream-hash the raw interleaved PCM block bytes with SHA-256 against `payload_sha256`, failing closed on mismatch.

### Metadata preservation
- `metadata.raw`: object mapping chunk keys (`"bext"`, `"cue"`, `"list"`, `"acid"`) to arrays of base64-encoded full RIFF chunks (including 8-byte chunk headers), capped at `256 KiB` total decoded bytes per track.
- Parsed fallbacks: `metadata.bext` (including `version`, `umid_hex`, `coding_history`), `metadata.acid.bpm`, and `metadata.cue_markers` (merged across tracks when raw chunks are absent).
- v3 `analysis.bpm` maps to `SessionMetadata::bpm_detected`; v3 per-track `analysis` populates `TrackProbe::{peak_dbfs, rms_dbfs, is_silent}`.

