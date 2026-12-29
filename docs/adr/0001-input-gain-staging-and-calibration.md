# Input Gain Staging and Bus Auto-Calibration

RoughCut defaults to **session-linked Auto-Trim** anchored to the loudest non-silent stem's gated RMS (`-18.0 dBFS`, clamped `[-24, +24] dB`) with opt-in `independent` and `off` modes, and measures bus **Auto-Calibrate** (`[-24, +15] dB`, K-weighted LUFS + crest-factor offset) on the pre-conditioned stereo sum **before** per-stem Flavor stages in both Live Preview and Offline Export. This keeps live-jam and rehearsal mixes in the Flavor Sweet Spot (`2–4 dB` bus GR at `GLUE = 0.5`) without flattening recorded instrument balance or introducing audition-to-render drift.

## Considered Options

- **Independent per-stem Auto-Trim by default**: Normalizes every stem to `-18.0 dBFS` RMS, which boosts sparse leads, soft pads, or room mics by `+10` to `+18 dB` and destroys the jam's natural balance. Retained as opt-in `independent` mode for genuinely mismatched raw tracks.
- **Raw-sum Auto-Trim anchor**: Shifts stems so the stereo sum hits `-18.0 dBFS` RMS, but on 12–16 stem sessions each individual stem sits `~12 dB` quieter and under-drives `TAME` and per-stem Flavor stages.
- **Post-channel Auto-Calibrate measurement in Live Preview**: Would require running 5 separate per-flavor analysis passes on every mix edit, breaking instant flavor switching. Measuring pre-channel in both Live Preview and Offline Export guarantees 100% parity while treating per-stem Flavor EQ/saturation as part of each Flavor's character.
- **Adding sidechain HPFs to all bus compressors**: Would tighten K-weighted LUFS sweet-spot accuracy on sub-heavy mixes, but would alter the authentic full-band analog response of `swiss-71`, `tube-60`, `brit-70`, and `vca-bus` (`us-2520` remains the dedicated sub-tight option).

## Consequences

- `User Trim` controls relative stem balance and pre-bus (`TAME` / per-stem Flavor) drive; `Auto-Calibrate` always re-centers the summed bus into the Flavor Sweet Spot, leaving `DRIVE` and `GLUE` as the sole bus intensity controls.
- `TAME` auto-recommendation requires both `crest_factor_db > tame_crest_threshold_db` and `(peak_dbfs + auto_trim_db) > -9.0 dBFS` so quiet stems under linked Auto-Trim do not light up `TAME` when peaks never reach the knee.
- Live Preview freezes `Auto-Calibrate` while `Solo` is active (`ignore_solo = true`) for safe auditioning at in-mix level, whereas Offline Export recalibrates on soloed stems (`ignore_solo = false`) so a soloed render still masters at the Flavor Sweet Spot.
