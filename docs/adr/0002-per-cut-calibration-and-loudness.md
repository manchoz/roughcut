# Per-Cut Auto-Calibrate and Loudness in Offline Export

Offline export of a **Cut** or `[A]`/`[B]` range keeps **Auto-Trim** Session-wide (preserving physical **Stem** balance per [ADR-0001](./0001-input-gain-staging-and-calibration.md)), but computes **Auto-Calibrate** and output LUFS normalization **per-Cut** during Pass 2 before running the **Flavor** bus stage. Live Preview keeps **Auto-Calibrate** Session-wide so marathon streaming **Sessions** (`> 15 min`) never incur extra disk scans when auditioning individual **Cuts**.

## Considered Options

- **Session-wide Auto-Calibrate for Cuts**: Preserves 100% Live Preview parity, but a quiet acoustic **Cut** inside a loud rehearsal **Session** (or a song surrounded by loud mic-bumps/banter) under-drives the **Flavor** bus stage and misses the **Flavor Sweet Spot**.
- **Per-Cut Auto-Calibrate in Live Preview too**: Requires re-scanning the pre-conditioned stereo sum for `[start, end]` on every **Cut** selection, which stalls playback on sequential streaming formats (`.wv`, `.tp7/` `.wav.xz`).
- **Per-Cut Auto-Trim**: Re-computes stem alignment per **Cut**, causing relative instrument balance to shift between songs from the same rehearsal and diverging from Live Preview.

## Consequences

- Each exported **Cut** hits the **Flavor Sweet Spot** and target integrated LUFS independently with zero extra disk passes (Pass 2 already accumulates each **Cut**'s pre-conditioned stereo sum before bus processing).
- Auditioning a **Cut** whose average level differs sharply from the **Session** average may exhibit slightly different bus saturation/glue in Live Preview than in the final offline export.
