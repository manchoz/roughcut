# TODO

- Output device selection
  - OS-level background hot-plug device listeners and automatic mid-playback device switching/reconnect

- Saving stems analysis
- Palette
- Light theme

- Tempo and root note detection

# DONE

- [x] Input Level / Gain
- [x] Add 3-way A/B switch
- [x] Progress bar or throbber (`roughcut-core::progress` + TTY braille spinner/bar in `roughcut-cli`)
- [x] Exclude tracks or stereo from the processing (`--exclude`/`--mute` and `--only`/`--solo` in `roughcut-cli`)

# DISCARDED

- Review VCA Bus, analyze SSL Big SiX, Fusion and THE BUS+.
  - Fusion is available as AU plugin on this machine.
  - Eventually replace VCA Bus with the new pipeline.
- Flavor quantity knob (FEASIBILITY)
- Manage separate stems. Adding tracks stem by stem.
