# DISCOVERY_FLAVORS.md — DSP Topology & Calibration Research

**Objective:** Explore, validate, and formalize the mathematical models and DSP signal chains for the **5 Mastering Flavors** of **Rough/Cut** before freezing internal equations into `DSP_MATH.md` and `SPECS.md`.

---

## 1. Topology Map of the 5 DSP Archetypes (Trademark-Clean)

1. **`swiss-71` (`SWISS 71` — 1970s Portable 15-ips Field Tape):**
   * *Topology:* Stereo bus only (no per-channel processing prior to summing, true to a 2-track portable field recorder).
   * *Local References (`docs/ref/`):* `airwindows/plugins/MacAU/ToTape6`, `chowtape/Plugin/Source/Processors/Hysteresis`.
   * *To Define:* Asymmetric hysteresis/saturation transfer curve, $Q$ and center frequency of the low-end *head bump* ($75\text{--}90\text{ Hz}$), order and slope of the HF roll-off ($15.5\text{ kHz}$), magnetic compression time constants, and high-frequency slew-rate limiting.

2. **`tube-60` (`TUBE 60` — 1960s Vacuum Tube Console & Vari-Mu):**
   * *Topology:* Subtle per-channel even-harmonic saturation + DC blocker ($10\text{ Hz}$) + master tube stage + *vari-mu* compressor (feedback topology with level-dependent progressive ratio).
   * *Local References (`docs/ref/`):* `airwindows/plugins/MacAU/VariMu`, `faust/compressors.lib`.
   * *To Define:* Asymmetric bias curve (2nd harmonic dominance), slow *vari-mu* time constants (attack $15\text{--}40\text{ ms}$, dual-stage program-dependent release $150\text{--}600\text{ ms}$).

3. **`brit-70` (`BRIT 70` — 1970s UK Transformer & Diode-Bridge):**
   * *Topology:* Per-channel frequency-dependent transformer saturation (via low-shelf pre/de-emphasis around $250\text{ Hz}$) + low-mid harmonic weight ($200\text{--}400\text{ Hz}$) + diode-bridge bus compressor.
   * *Local References (`docs/ref/`):* `airwindows/plugins/MacAU/BussColors4`, `faust/compressors.lib`.
   * *To Define:* Frequency-dependent core saturation model emphasizing low frequencies, wide soft-knee curve ($12\text{ dB}$ soft-knee) of the diode-bridge detector.

4. **`us-2520` (`US 2520` — 1970s Discrete Op-Amp & Thrust Bus):**
   * *Topology:* Fast per-channel discrete op-amp saturation (3rd harmonic dominant, fast slew rate) + midrange presence ($1.5\text{--}2.5\text{ kHz}$) + feedforward bus compressor with high-pass sidechain filter (`Thrust` tilt).
   * *Local References (`docs/ref/`):* `airwindows/plugins/MacAU/PurestConsole3Channel`, `faust/compressors.lib`, `faust/filters.lib`.
   * *To Define:* Sidechain filter slope ($3\text{ dB/oct}$ tilt or HPF at $110\text{ Hz}$) to preserve sub-bass punch without triggering premature compressor pumping.

5. **`vca-bus` (`VCA BUS` — Modern Analog VCA & Stereo Image):**
   * *Topology:* Clean console summing with micro L/R component tolerances + feedforward VCA compressor + harmonic drive stage + musical shelf EQ ($50\text{ Hz}$ / $16\text{ kHz}$) + M/S stereo matrix with Bass-Monoing ($< 130\text{ Hz}$).
   * *Local References (`docs/ref/`):* `faust/compressors.lib`, `faust/filters.lib`.
   * *To Define:* Dual-stage VCA Auto-Release time constants, slow attack steps ($10\text{ ms}$ / $30\text{ ms}$) to let transients punch through.

---

## 2. Open Technical Questions for `agy` (`FEASIBILITY.md` & `DSP_MATH.md`)

1. **Oversampling Strategy (Zero-Aliasing vs. CPU Budget):**
   * Evaluate a **2x polyphase IIR half-band** filter (HIIR / ChowDSP style) wrapped strictly around non-linear stages (*waveshapers*), keeping EQ and dynamics at $1\times$ sample rate, to stay well below $5\%$ CPU usage on ARM64 during `cpal` real-time preview.
2. **Clean-Room Algorithmic Extraction (MIT / BSD-3):**
   * Translate key equations from reference sources into idiomatic Rust (`f32`/`f64`, Cytomic SVF filters for numerical stability under real-time parameter modulation) without porting legacy C++ boilerplate or commercial trademarks.
3. **Auto-Calibrate Formula:**
   * Define the exact deterministic function `calc_auto_calibrate_gain(integrated_lufs, crest_factor_db, flavor) -> f32` scaling the stereo sum so that each of the 5 Flavors yields $2.0\text{--}4.0\text{ dB}$ of natural Gain Reduction at `GLUE = 0.5`, regardless of whether the input is a dynamic acoustic jam or a dense groovebox recording.
4. **Macro Control Mapping (`DRIVE`, `GLUE`, `TONE`, `WIDTH`):**
   * Ensure that at nominal defaults (`DRIVE = 0.5`, `GLUE = 0.5`, `TONE = 0.0`, `WIDTH = 1.0`), all 5 flavors sound immediately musical, balanced, and ready to share.