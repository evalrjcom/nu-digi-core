# nu-digi-core 0.3.0

The shared engine and FLTK interface behind two apps:

| App | Edition | What it adds |
|---|---|---|
| [Nu Digi Orch](https://github.com/evalrjcom/nu-digi-orch) | `Edition::ORCH` | Composer: MIDI editing, harmony, patterns, progression wizard, SoundFont playback, MIDI recording, WAV import/export and stems |
| [Nu-Digi-Studio](https://github.com/evalrjcom/nu-digi-studio) | `Edition::STUDIO` | Everything in Orch, plus audio-input recording, punch in/out, latency calibration and VST effect/instrument rendering |

Both apps are thin binaries:

```rust
fn main() {
    nu_digi_core::run(nu_digi_core::edition::Edition {
        version: env!("CARGO_PKG_VERSION"),
        ..nu_digi_core::edition::Edition::ORCH
    });
}
```

## What an edition controls

- Product name in the window title, `--help`, MIDI port names and error messages.
- Settings folder: `%APPDATA%\<folder>`, `~/Library/Application Support/<folder>`, `$XDG_CONFIG_HOME/<slug>`. Each app keeps its own settings.
- SoundFont environment variables checked at startup (`sf2_env`, in order).
- VST host Python variable (`vst_python_env`).
- `production`: when false, the production menu entries are not built, `apply()` rejects their actions, the audio-input selector is hidden, capture devices are never enumerated, and `--vst-effect` / `--vst-instrument` fail with a message.

Project files (`.nds` v3, `.mid`, `.orc`) are identical in both apps.

## Chord-aware tools (both editions)

- **Live arpeggiator** (*Playback → Live Arpeggiator*): Up, Down, Up-Down or **Chord Follow** for the hardware controller; rate in eighths, sixteenths, sixteenth triplets or thirty-seconds at the song tempo; 1–3 octaves. Chord Follow plays the detected chord at the playhead, voiced upward from the lowest held key. Generated notes are recorded during a take.
- **Strum** (piano-roll tool): drag across a chord to lay one guitar-style stroke per grid step, alternating down/up, with staggered voices and a velocity taper; stops at the next chord change.
- **Suggest next chord** (*File → New Song from Progression*): the **Suggest** button offers functional-harmony continuations of the last chord (secondary dominants resolve down a fifth; minor keys follow the opening chord) in the notation you typed, and appends your pick.

## Developing

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

To work on the core and an app together, point the app at a local checkout without editing its `Cargo.toml`:

```sh
cd nu-digi-orch
cargo run --config 'patch."https://github.com/evalrjcom/nu-digi-core".nu-digi-core.path="../nu-digi-core"'
```

### Releases

Bump `version` in `Cargo.toml` (and this title) and merge to `main`. When CI passes on `main`, the **Release** workflow tags `vX.Y.Z` and publishes a GitHub release with generated notes; it does nothing if the tag already exists, and can be run by hand from the Actions tab. Then pin each app with `tag = "vX.Y.Z"` in its `Cargo.toml`.

CI also builds and lints **both apps against the core under test** (`apps` job), so a core change that breaks either app fails before it merges.

The ignored SoundFont render test reads `NU_DIGI_SF2`:

```sh
NU_DIGI_SF2=/path/to/font.sf2 cargo test -- --ignored
```

## Changes in 0.3.0

- Fixed: Esc no longer closes the app; a MIDI panic stops the live arpeggiator, and
  changing its mode mid-take no longer leaves a note sustaining.
- Fixed: painting automation replaces all points under the stroke; "Suggest next chord"
  recognises minor keys that open on ii or V.
- Fixed: "Save project with media" gathers audio from subfolders; saved files keep normal
  permissions; the last MIDI events are no longer dropped at the end of hybrid playback.
- Interface: flat theme, piano-key gutter, more tooltips, Help menu (F1 for shortcuts).
- Note: this release was not checked on macOS (no CI runner was available).
