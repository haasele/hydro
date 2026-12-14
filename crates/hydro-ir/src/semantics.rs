//! The Hydro semantics mode (`docs/HYDRO_SEMANTICS.md`).
//!
//! The default [`SemanticsMode::PythonCompatible`] keeps today's compiler and
//! runtime behaviour byte for byte. [`SemanticsMode::HydroNative`] opts a
//! project into the layer rules; it is selected by the explicit
//! `--use-hydro-semantics` flag or by `semantics = "hydro"` in `hydro.toml`.
//!
//! The mode is part of every compile/AOT cache key and is embedded in AOT
//! objects (see `hydro_codegen`), so an artifact built for one mode can never
//! be reused by the other.

/// How a compilation treats the project layout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SemanticsMode {
    /// CPython-compatible compilation. No project-layout checks run.
    #[default]
    PythonCompatible,
    /// Hydro's project semantics: layer checker, composable addresses and the
    /// static dependency graph.
    HydroNative,
}

impl SemanticsMode {
    /// Parses the spelling accepted by the CLI and `hydro.toml`.
    ///
    /// `hydro`/`hydro-native`/`native` select [`SemanticsMode::HydroNative`];
    /// `python`/`python-compatible`/`compatible` select the default. Any other
    /// value is rejected so a typo never silently selects the wrong mode.
    pub fn parse(value: &str) -> Option<SemanticsMode> {
        match value.trim().to_ascii_lowercase().as_str() {
            "python" | "python-compatible" | "compatible" => Some(SemanticsMode::PythonCompatible),
            "hydro" | "hydro-native" | "native" => Some(SemanticsMode::HydroNative),
            _ => None,
        }
    }

    /// Stable spelling used in cache keys, artifacts and diagnostics.
    pub fn name(self) -> &'static str {
        match self {
            SemanticsMode::PythonCompatible => "python",
            SemanticsMode::HydroNative => "hydro",
        }
    }

    /// Whether the project-layer rules are active.
    pub fn is_hydro(self) -> bool {
        matches!(self, SemanticsMode::HydroNative)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_mode_is_python_compatible() {
        assert_eq!(SemanticsMode::default(), SemanticsMode::PythonCompatible);
        assert!(!SemanticsMode::default().is_hydro());
        assert_eq!(SemanticsMode::default().name(), "python");
    }

    #[test]
    fn parses_the_documented_spellings() {
        assert_eq!(
            SemanticsMode::parse("hydro"),
            Some(SemanticsMode::HydroNative)
        );
        assert_eq!(
            SemanticsMode::parse(" Hydro-Native "),
            Some(SemanticsMode::HydroNative)
        );
        assert_eq!(
            SemanticsMode::parse("python"),
            Some(SemanticsMode::PythonCompatible)
        );
        assert_eq!(
            SemanticsMode::parse("compatible"),
            Some(SemanticsMode::PythonCompatible)
        );
        assert_eq!(
            SemanticsMode::parse("native"),
            Some(SemanticsMode::HydroNative)
        );
        assert_eq!(SemanticsMode::parse("hyrdo"), None);
        assert_eq!(SemanticsMode::parse(""), None);
    }

    #[test]
    fn names_round_trip() {
        for mode in [SemanticsMode::PythonCompatible, SemanticsMode::HydroNative] {
            assert_eq!(SemanticsMode::parse(mode.name()), Some(mode));
        }
    }
}
