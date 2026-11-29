//! Per-application identity and feature set.
//!
//! Both apps run the same code from this crate; an [`Edition`] decides the product
//! name, where settings live, which environment variables are read, and whether the
//! production features (audio-input recording, punch in/out, VST) are offered.

use std::sync::OnceLock;

#[derive(Debug)]
pub struct Edition {
    /// Human-readable product name for window titles, MIDI port names and messages.
    pub name: &'static str,
    /// Executable name shown in `--help`.
    pub binary: &'static str,
    /// Application version, normally `env!("CARGO_PKG_VERSION")` of the app crate.
    pub version: &'static str,
    /// Settings folder name on Windows (`%APPDATA%`) and macOS (Application Support).
    pub folder: &'static str,
    /// Lower-case settings folder name under `$XDG_CONFIG_HOME` on Linux.
    pub slug: &'static str,
    /// Environment variables checked in order for a startup SoundFont.
    pub sf2_env: &'static [&'static str],
    /// Environment variable naming the Python used to host VST plug-ins.
    pub vst_python_env: &'static str,
    /// Audio-input recording, punch in/out and VST rendering.
    pub production: bool,
}

impl Edition {
    pub const ORCH: Self = Self {
        name: "Nu Digi Orch",
        binary: "nu-digi-orch",
        version: "",
        folder: "Nu-Digi-Orch",
        slug: "nu-digi-orch",
        sf2_env: &["NU_DIGI_ORCH_SF2"],
        vst_python_env: "NU_DIGI_ORCH_VST_PYTHON",
        production: false,
    };

    pub const STUDIO: Self = Self {
        name: "Nu-Digi-Studio",
        binary: "nu-digi-studio",
        version: "",
        folder: "Nu-Digi-Studio",
        slug: "nu-digi-studio",
        // NU_DIGI_ORCH_SF2 is what earlier Studio releases read; keep honouring it.
        sf2_env: &["NU_DIGI_STUDIO_SF2", "NU_DIGI_ORCH_SF2"],
        vst_python_env: "NU_DIGI_STUDIO_VST_PYTHON",
        production: true,
    };
}

static EDITION: OnceLock<Edition> = OnceLock::new();

/// Fixes the edition for this process. Later calls are ignored.
pub fn set(edition: Edition) {
    let _ = EDITION.set(edition);
}

/// The running edition. Library tests that never call [`set`] get the full feature set.
pub fn current() -> &'static Edition {
    EDITION.get_or_init(|| Edition::STUDIO)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editions_keep_separate_settings_and_feature_sets() {
        assert_eq!(
            [Edition::ORCH.production, Edition::STUDIO.production],
            [false, true]
        );
        assert_ne!(Edition::ORCH.folder, Edition::STUDIO.folder);
        assert_ne!(Edition::ORCH.slug, Edition::STUDIO.slug);
        // Studio prefers its own variable but still honours the pre-split one.
        assert_eq!(
            Edition::STUDIO.sf2_env,
            ["NU_DIGI_STUDIO_SF2", "NU_DIGI_ORCH_SF2"]
        );
    }
}
