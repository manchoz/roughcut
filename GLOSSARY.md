# RoughCut

Offline and real-time audio mastering workspace for turning raw live-jam and rehearsal recordings into shareable masters.

## Language

**Session**:
A recorded multitrack or stereo audio source loaded into RoughCut for auditioning and mastering.
_Avoid_: Project, recording, input file

**Stem**:
An individual mono or stereo audio track belonging to a **Session**.
_Avoid_: Channel, track, input

**Flavor**:
An analog-modeled mastering chain applied across **Stems** and the summed stereo bus to impart a distinct tonal and dynamic character.
_Avoid_: Preset, profile, effect

**Flavor Sweet Spot**:
The target operating region of a **Flavor**'s bus stage where its saturation and compression engage naturally without under-driving or overloading.
_Avoid_: Sweet point, operating point, target level

**Auto-Trim**:
Automatic Pass 1 level alignment applied to non-silent **Stems** before pre-bus processing, defaulting to a single shared offset across the **Session** to preserve relative balance (with an opt-in independent per-**Stem** mode).
_Avoid_: Stem normalization, auto-gain, input leveling

**User Trim**:
A manual per-**Stem** level adjustment used to balance **Stems** against each other and control how hard pre-bus dynamics and per-**Stem** **Flavor** stages are driven.
_Avoid_: Input gain, channel gain, fader

**Auto-Calibrate**:
Automatic bus-level gain compensation measured on the pre-conditioned stereo sum before per-**Stem** **Flavor** stages so the summed **Session** always enters the **Flavor Sweet Spot**.
_Avoid_: Bus normalization, auto-gain, bus trim

**Polarity Invert**:
A per-**Stem** polarity reversal (`Ø`) applied equally to all channels of a **Stem** before summing and **Auto-Calibrate**.
_Avoid_: Phase invert, phase flip

**Rumble Cut**:
A per-**Stem** `100 Hz` high-pass filter (`HPF`) that replaces the default subsonic filter before peak taming and **Auto-Calibrate** to remove low-frequency rumble and bleed.
_Avoid_: Low cut, bass cut

**Mono Check**:
An ephemeral, monitor-only post-limiter stereo-to-mono sum (`MONO`) for auditioning mono compatibility without affecting exported audio.
_Avoid_: Master mono, mono bus, mono export

**Master RTA**:
A monitor-only, 31-band real-time spectrum analyzer in `MASTER` mode reflecting the post-limiter, post-**Mono Check** master output (including active `Solo` and `Mute` state) without affecting exported audio.
_Avoid_: Spectrum view, EQ analyzer, stem spectrum

**Match Reference**:
An optional loudness-matched dry spectral overlay (`MATCH REF`) drawn over the **Master RTA** when a **Flavor** is active, isolating tonal balance changes from level differences.
_Avoid_: Ghost curve, dry curve, raw spectrum

**Cut**:
A named time range within a **Session** marked for mastering and export as an individual song or take.
_Avoid_: Region, slice, segment, take

**Cue Marker**:
A read-only point timestamp embedded in a **Session**'s source metadata, distinct from an exportable **Cut**.
_Avoid_: Split marker, bookmark, chapter
