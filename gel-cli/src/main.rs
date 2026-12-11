//! Minimal CLI over `gel`. Two subcommands:
//!
//! * `filter-svg` - the artifact-stripping step `gel-mcp`'s `filter_svg` tool
//!   wraps; see gel-lib/src/svg_filter.rs for why it exists.
//! * `run` - executes a layout program (a JSON array of instructions) against
//!   an SVG. This is the headless entry point the layout service uses: no MCP
//!   server, no JSON-RPC round trip per shape.
//!
//! Plain arg parsing (no clap) while the command set stays this small.

use std::process::ExitCode;

fn usage() -> String {
    "Usage:\n  \
    gel-cli filter-svg <in.svg> <out.svg> [attr=value ...]\n  \
    gel-cli run [--debug] [--grid N] [--import-tolerance IN] <program.json> <in.svg>\n\n\
    filter-svg strips any element (and its subtree) matching one of the given\n\
    attr=value rules, or LibreOffice's class=\"BoundingBox\" helper\n\
    rectangles by default if no rules are given.\n\n\
    run executes a layout program against an SVG and reports the groups it\n\
    produced. --debug makes a failed Assert stop the run; without it, asserts\n\
    are collected and printed as warnings, which is how it behaves in\n\
    production.\n\n\
    --grid sets the integer grid every boolean and offset computes on: N\n\
    units to the inch, 10000 (0.0001in) by default, and the importer\n\
    flattens curves to 1/N unless --import-tolerance says otherwise. Raise\n\
    it to carry more fidelity through the run than the output needs, then\n\
    give Emit a \"curves\" tolerance so the extra points come back out as\n\
    arcs rather than as coordinates. The ceiling is how far the grid can\n\
    reach before Clipper leaves native 64-bit arithmetic: 2^30/N inches.\n\n\
    Both can be carried by the program instead, which is preferred - a saved\n\
    program then re-runs the way it was produced:\n\
      [{\"Settings\": {\"grid\": 20000, \"import_tolerance\": 0.000005}}, ...]\n\
    A flag given here overrides the program.\n\n\
    Job metadata is not supplied here. Prepend it as a RunCode, the way the\n\
    quote generator will:\n      \
    jq -s 'add' vars.json library.json layout.json > composed.json"
        .into()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("filter-svg") => filter_svg(&args[1..]),
        Some("run") => run(&args[1..]),
        _ => {
            eprintln!("{}", usage());
            ExitCode::FAILURE
        }
    }
}

/// What `run` was asked for, once the options are separated from the paths.
#[derive(Debug, Default, PartialEq)]
struct RunArgs {
    debug: bool,
    grid: Option<f64>,
    import_tolerance: Option<f64>,
    positional: Vec<String>,
}

/// Splits `run`'s arguments.
///
/// Options that take a value accept both `--grid 30000` and `--grid=30000`,
/// which matters more than it looks: the old filter here was
/// `!a.starts_with("--")`, so with the space form the *value* would have
/// been read as the program path and the run would have failed on a file
/// called `30000`. An unknown `--option` is an error rather than a silently
/// ignored argument, for the same reason.
fn parse_run_args(args: &[String]) -> Result<RunArgs, String> {
    let mut parsed = RunArgs::default();
    let mut index = 0;
    while index < args.len() {
        let argument = &args[index];
        if !argument.starts_with("--") {
            parsed.positional.push(argument.clone());
            index += 1;
            continue;
        }
        let (flag, inline) = match argument.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_string())),
            None => (argument.as_str(), None),
        };
        match flag {
            "--debug" => {
                if inline.is_some() {
                    return Err("--debug takes no value".into());
                }
                parsed.debug = true;
            }
            "--grid" | "--import-tolerance" => {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index)
                            .cloned()
                            .ok_or_else(|| format!("{flag} needs a value"))?
                    }
                };
                let number: f64 = value
                    .parse()
                    .map_err(|_| format!("{flag}: '{value}' is not a number"))?;
                if flag == "--grid" {
                    gel::check_clipper_factor(number)?;
                    parsed.grid = Some(number);
                } else {
                    parsed.import_tolerance = Some(number);
                }
            }
            other => return Err(format!("unknown option {other}")),
        }
        index += 1;
    }
    Ok(parsed)
}

fn run(args: &[String]) -> ExitCode {
    let parsed = match parse_run_args(args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("{e}\n\n{}", usage());
            return ExitCode::FAILURE;
        }
    };
    let debug = parsed.debug;
    let (Some(program_path), Some(svg_path)) =
        (parsed.positional.first(), parsed.positional.get(1))
    else {
        eprintln!("{}", usage());
        return ExitCode::FAILURE;
    };

    let program_json = match std::fs::read_to_string(program_path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("could not read {program_path}: {e}");
            return ExitCode::FAILURE;
        }
    };

    let program: Vec<gel::Instruction> = match serde_json::from_str(&program_json) {
        Ok(program) => program,
        Err(e) => {
            eprintln!("could not parse {program_path}: {e}");
            return ExitCode::FAILURE;
        }
    };

    // Both settings have to be in place before the SVG is read: the importer
    // flattens curves against them and `OnceLock` means first read wins. The
    // program is parsed by now, so it can carry its own - a saved program
    // re-runs the way it was produced instead of depending on how someone
    // typed the command. An explicit flag still wins, for experimenting.
    let from_program = program.iter().find_map(|i| match i {
        gel::Instruction::Settings(s) => Some(s.clone()),
        _ => None,
    });
    let grid = parsed.grid.or(from_program.as_ref().and_then(|s| s.grid));
    let tolerance = parsed
        .import_tolerance
        .or(from_program.as_ref().and_then(|s| s.import_tolerance));
    if let Some(grid) = grid {
        if let Err(e) = gel::set_clipper_factor(grid) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }
    if let Some(tolerance) = tolerance {
        if let Err(e) = gel::set_import_tolerance(tolerance) {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    }

    let mut data = gel::Data::from_svg_path_with_style(std::path::Path::new(svg_path));
    data.debug = debug;

    println!(
        "running {} instruction(s) over {svg_path}{} on a 1/{} grid ({}in, reaching {:.0}in)",
        program.len(),
        if debug { " [debug]" } else { "" },
        gel::clipper_factor(),
        gel::import_tolerance(),
        gel::max_coordinate(),
    );
    let outcome = data.query(program);

    // Warnings are printed even when the run failed - an assert that fired
    // before the failure is usually the thing that explains it.
    let warnings = data.warnings.lock().unwrap().clone();
    if !warnings.is_empty() {
        eprintln!("\n{} warning(s):", warnings.len());
        for warning in &warnings {
            match &warning.group {
                Some(group) => {
                    eprintln!("  [{}] {} (in group '{group}')", warning.id, warning.message)
                }
                None => eprintln!("  [{}] {}", warning.id, warning.message),
            }
        }
        eprintln!();
    }

    for (name, count, elapsed) in gel::profile_report() {
        eprintln!(
            "  {name:<16} {count:>6} calls  {:>8.2}s  {:>7.2}ms each",
            elapsed.as_secs_f64(),
            elapsed.as_secs_f64() * 1000.0 / count as f64,
        );
    }

    if let Err(e) = outcome {
        eprintln!("program failed: {e}");
        return ExitCode::FAILURE;
    }

    // Until `Emit` exists, listing the groups is how a run gets inspected.
    let groups = data.groups.lock().unwrap();
    let mut names: Vec<&String> = groups.keys().collect();
    names.sort();
    for name in names {
        let entries = &groups[name];
        let shapes: usize = entries.iter().map(|entry| entry.len()).sum();
        println!("  {name}: {} entr(ies), {shapes} shape(s)", entries.len());
    }

    ExitCode::SUCCESS
}

fn filter_svg(args: &[String]) -> ExitCode {
    let Some(in_path) = args.first() else {
        eprintln!("{}", usage());
        return ExitCode::FAILURE;
    };
    let Some(out_path) = args.get(1) else {
        eprintln!("{}", usage());
        return ExitCode::FAILURE;
    };

    let rules: Vec<gel::StripRule> = if args.len() > 2 {
        args[2..]
            .iter()
            .filter_map(|pair| {
                let (attr, value) = pair.split_once('=')?;
                Some(gel::StripRule::new(attr, value))
            })
            .collect()
    } else {
        gel::known_artifact_rules()
    };

    let svg = match std::fs::read_to_string(in_path) {
        Ok(svg) => svg,
        Err(e) => {
            eprintln!("could not read {in_path}: {e}");
            return ExitCode::FAILURE;
        }
    };

    let result = match gel::strip_elements(&svg, &rules) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("filter failed: {e}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(e) = std::fs::write(out_path, &result.svg) {
        eprintln!("could not write {out_path}: {e}");
        return ExitCode::FAILURE;
    }

    println!("wrote {out_path} ({} elements stripped)", result.elements_stripped);
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn paths_come_through_as_positionals() {
        let parsed = parse_run_args(&args(&["program.json", "in.svg"])).unwrap();
        assert_eq!(parsed.positional, vec!["program.json", "in.svg"]);
        assert!(!parsed.debug);
        assert_eq!(parsed.grid, None);
    }

    /// The case the old `!a.starts_with("--")` filter got wrong: with a
    /// space-separated value, `30000` was read as the program path.
    #[test]
    fn a_spaced_option_value_is_not_mistaken_for_a_path() {
        let parsed =
            parse_run_args(&args(&["--grid", "30000", "program.json", "in.svg"])).unwrap();
        assert_eq!(parsed.grid, Some(30_000.0));
        assert_eq!(parsed.positional, vec!["program.json", "in.svg"]);
    }

    #[test]
    fn an_inline_option_value_works_too() {
        let parsed = parse_run_args(&args(&["--grid=30000", "p.json", "a.svg"])).unwrap();
        assert_eq!(parsed.grid, Some(30_000.0));
        assert_eq!(parsed.positional, vec!["p.json", "a.svg"]);
    }

    #[test]
    fn debug_still_works_alongside_the_new_options() {
        let parsed = parse_run_args(&args(&[
            "--debug",
            "--import-tolerance",
            "0.00005",
            "p.json",
            "a.svg",
        ]))
        .unwrap();
        assert!(parsed.debug);
        assert_eq!(parsed.import_tolerance, Some(0.00005));
    }

    #[test]
    fn a_bad_grid_is_refused_before_anything_is_loaded() {
        assert!(parse_run_args(&args(&["--grid", "0", "p.json", "a.svg"])).is_err());
        assert!(parse_run_args(&args(&["--grid", "ten", "p.json", "a.svg"])).is_err());
        assert!(parse_run_args(&args(&["--grid"])).is_err());
    }

    #[test]
    fn an_unknown_option_is_an_error_rather_than_a_path() {
        assert!(parse_run_args(&args(&["--grd=30000", "p.json", "a.svg"])).is_err());
    }
}
