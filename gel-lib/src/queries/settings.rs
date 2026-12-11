//! `Settings` - the grid and import tolerance, carried by the program.
//!
//! Both were command-line flags on `gel-cli` only, which meant the two knobs
//! that decide whether a cut file comes out faceted were the two things a
//! saved program could not say. `tools\layouts\cut_file\small_applied\lib.py`
//! runs `gel-cli run <program> <stack>` with no flags, so a program needing a
//! finer grid had no way to ask for one, and re-running a saved program gave
//! a different answer from the run that produced it.
//!
//! A program is meant to be self-contained and re-runnable - the same reason
//! gel has no `Include` and no `meta_data()`. These belong in it.
//!
//! ```json
//! [{"Settings": {"grid": 20000, "import_tolerance": 0.000005}},
//!  {"Emit": {"get_group": "main", "out": "out.svg", "curves": 0.0001}}]
//! ```
//!
//! # Why it is checked rather than applied
//!
//! Both are process-wide `OnceLock`s, fixed before the SVG is read, because
//! the importer flattens curves against them. By the time instructions run
//! the artwork is already tessellated, so applying them here would be too
//! late to mean anything - and silently too late is exactly the failure this
//! is meant to prevent.
//!
//! So the host applies them (`gel-cli` reads the program, applies, then
//! imports) and this instruction *verifies*. A host that does not know to do
//! that - something embedding `Data::query` directly - gets an error naming
//! the mismatch instead of a quietly faceted layout.

use serde::{Deserialize, Serialize};

use crate::*;

/// The grid and import tolerance this program needs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    /// Integer grid units to the inch for every boolean and offset. 10000 by
    /// default. `Emit`'s `curves` wants to be at least two of these units.
    #[serde(default)]
    pub grid: Option<f64>,
    /// Inches. How finely the importer flattens curves. Defaults to one grid
    /// unit; a tight `curves` tolerance needs this finer than that, or the
    /// fit is chasing points that sit on chords rather than on the shape.
    #[serde(default)]
    pub import_tolerance: Option<f64>,
}

impl Query for Settings {
    fn query(&mut self, _data: &mut Data) -> Result<(), String> {
        if let Some(grid) = self.grid {
            let live = clipper_factor();
            if (live - grid).abs() > f64::EPSILON * grid.abs().max(1.0) {
                return Err(format!(
                    "Settings: this program needs a 1/{grid} grid but is running on 1/{live}. \
                     The host must apply Settings before reading the SVG - gel-cli does; \
                     anything calling Data::query directly has to call set_clipper_factor first."
                ));
            }
        }
        if let Some(tolerance) = self.import_tolerance {
            let live = import_tolerance();
            if (live - tolerance).abs() > f64::EPSILON * tolerance.abs().max(1.0) {
                return Err(format!(
                    "Settings: this program needs an import tolerance of {tolerance}in but is \
                     running at {live}in. The host must apply Settings before reading the SVG."
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing asked for, nothing to disagree with.
    #[test]
    fn an_empty_settings_always_passes() {
        let mut data = Data::default();
        assert!(Settings {
            grid: None,
            import_tolerance: None
        }
        .query(&mut data)
        .is_ok());
    }

    /// The defaults are what an unflagged run has, so a program asking for
    /// them is satisfied.
    #[test]
    fn asking_for_what_is_already_live_passes() {
        let mut data = Data::default();
        assert!(Settings {
            grid: Some(clipper_factor()),
            import_tolerance: Some(import_tolerance()),
        }
        .query(&mut data)
        .is_ok());
    }

    /// The case that matters: a program that needs a finer grid, run by a
    /// host that ignored it, must say so rather than cut faceted.
    #[test]
    fn a_grid_that_was_never_applied_is_an_error() {
        let mut data = Data::default();
        let err = Settings {
            grid: Some(clipper_factor() * 2.0),
            import_tolerance: None,
        }
        .query(&mut data)
        .unwrap_err();
        assert!(err.contains("grid"), "{err}");
        assert!(err.contains("before reading the SVG"), "{err}");
    }

    #[test]
    fn a_mismatched_import_tolerance_is_an_error() {
        let mut data = Data::default();
        let err = Settings {
            grid: None,
            import_tolerance: Some(import_tolerance() / 10.0),
        }
        .query(&mut data)
        .unwrap_err();
        assert!(err.contains("import tolerance"), "{err}");
    }

    #[test]
    fn it_parses_from_a_program() {
        let program: Vec<Instruction> = serde_json::from_str(
            r#"[{"Settings": {"grid": 20000, "import_tolerance": 0.000005}}]"#,
        )
        .unwrap();
        assert_eq!(program[0].name(), "Settings");
    }
}
