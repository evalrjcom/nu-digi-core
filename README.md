# nu-digi-core 0.1.0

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

## Developing

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

To work on the core and an app together, point the app at a local checkout without editing its `Cargo.toml`:

```sh
cd nu-digi-orch
cargo run --config 'patch."https://github.com/evalrjcom/nu-digi-core".nu-digi-core.path="../nu-digi-core"'
```

Release: bump `version` here, tag `vX.Y.Z`, then bump the `tag` in each app's `Cargo.toml`.

The ignored SoundFont render test reads `NU_DIGI_SF2`:

```sh
NU_DIGI_SF2=/path/to/font.sf2 cargo test -- --ignored
```
