use super::*;

/// The direct guard against the exact drift this whole catalog exists
/// to prevent: every non-directory `FORMAT_CATALOG` entry's `name`
/// must round-trip through `detect_format`'s own `--format` override
/// branch (the real, authoritative parser - never touched by this
/// change) back to an `InputFormat` whose own `as_str()` is identical.
/// A dummy path is safe here - the override branch returns before
/// either path argument is ever touched.
#[test]
fn format_catalog_names_match_the_format_override_parser() {
    for f in FORMAT_CATALOG.iter().filter(|f| !f.directory) {
        let got = detect_format(Path::new("x"), Path::new("x"), &Some(f.name.to_string()))
            .unwrap_or_else(|e| panic!("--format {} should be recognized: {e}", f.name));
        assert_eq!(
            got.as_str(),
            f.name,
            "FORMAT_CATALOG entry {:?} round-trips to a different InputFormat::as_str()",
            f.name
        );
    }
}

/// Guards the exact bug this catalog was built to fix: `HELP_TEXT` is
/// a hand-maintained literal (see its own doc comment on why it isn't
/// generated from `FORMAT_CATALOG` directly), so nothing stops it
/// drifting again the moment a new format is added - except this
/// test, which fails loudly the instant `FORMAT_CATALOG` gains a name
/// `HELP_TEXT` doesn't mention anywhere.
#[test]
fn help_text_mentions_every_catalog_format() {
    for f in FORMAT_CATALOG {
        assert!(
            HELP_TEXT.contains(f.name),
            "HELP_TEXT doesn't mention format {:?} - update it (its --format \
                 option line is the obvious place) when adding a new format",
            f.name
        );
    }
}

/// The README, read at compile time, so the two tests below check the
/// file that ships with the crate.
const README: &str = include_str!("../README.md");

/// The first cell of every table row under the README heading line
/// `heading` (for example `## Supported formats`), up to the next heading
/// of any level. Lines inside a code fence are not rows.
fn readme_table_first_cells(heading: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut in_section = false;
    let mut in_fence = false;
    for line in README.lines() {
        if line.starts_with("```") {
            in_fence = !in_fence;
        } else if in_fence {
            continue;
        } else if line.starts_with('#') {
            in_section = line.trim_end() == heading;
        } else if in_section {
            if let Some(row) = line.trim().strip_prefix('|') {
                let first = row.split('|').next().unwrap_or("");
                cells.push(first.trim().to_string());
            }
        }
    }
    cells
}

/// Checks both directions between a README table and a list of names:
/// every name has a row whose first cell is exactly `` `name` ``, and
/// every row names something in the list. A row that is not in backticks
/// (the header and the `---` rule) is not a name.
fn check_readme_table(heading: &str, what: &str, names: &[&str]) {
    let cells = readme_table_first_cells(heading);
    for name in names {
        assert!(
            cells.iter().any(|c| *c == format!("`{name}`")),
            "README.md has no row for the {what} `{name}` under {heading:?} - add a row \
             | `{name}` | <extensions> | <feature> | there (`sniff-rs --list-formats` \
             prints the extensions and the feature)"
        );
    }
    for cell in &cells {
        if let Some(name) = cell.strip_prefix('`').and_then(|c| c.strip_suffix('`')) {
            assert!(
                names.contains(&name),
                "README.md has a row for `{name}` under {heading:?}, but the {what} \
                 catalog has no such entry - remove or rename the row"
            );
        }
    }
}

/// Guards the README the way `help_text_mentions_every_catalog_format`
/// guards `--help`: the "Supported formats" table must have one row for
/// every `FORMAT_CATALOG` entry, and no row for anything else.
#[test]
fn readme_lists_every_catalog_format() {
    let names: Vec<&str> = FORMAT_CATALOG.iter().map(|f| f.name).collect();
    check_readme_table("## Supported formats", "format", &names);
}

/// The same guard for the container (wrapper) table, against
/// `CONTAINER_CATALOG`, the list that `--list-formats` prints.
#[test]
fn readme_lists_every_catalog_container() {
    let names: Vec<&str> = CONTAINER_CATALOG.iter().map(|c| c.name).collect();
    check_readme_table("### Containers", "container", &names);
}

#[test]
fn join_with_oxford_or_handles_every_list_length() {
    assert_eq!(join_with_oxford_or(&[]), "");
    assert_eq!(join_with_oxford_or(&["a"]), "a");
    assert_eq!(join_with_oxford_or(&["a", "b"]), "a or b");
    assert_eq!(join_with_oxford_or(&["a", "b", "c"]), "a, b, or c");
}

#[test]
fn format_names_joined_and_piped_exclude_directory_only_formats() {
    let joined = format_names_joined();
    let piped = format_names_piped();
    assert!(joined.contains("csv"));
    assert!(joined.contains(", or pdf"));
    assert!(!joined.contains("delta"));
    assert!(!joined.contains("iceberg"));
    assert!(piped.contains("csv|tsv"));
    assert!(!piped.contains("delta"));
}

#[test]
fn format_catalog_entry_json_reports_compiled_in_honestly() {
    // csv is always compiled in; a real optional format's own
    // `compiled_in` must track its actual Cargo feature for *this*
    // build, not just claim `true` unconditionally.
    let csv = FORMAT_CATALOG.iter().find(|f| f.name == "csv").unwrap();
    assert_eq!(format_catalog_entry_json(csv)["compiled_in"], true);
    let parquet = FORMAT_CATALOG.iter().find(|f| f.name == "parquet").unwrap();
    assert_eq!(
        format_catalog_entry_json(parquet)["compiled_in"],
        cfg!(feature = "parquet")
    );
}

#[test]
fn error_to_json_line_carries_the_full_context_chain() {
    let inner = Error::msg("root cause");
    let outer = Error::wrap("top-level message", inner);
    let line = outer.to_json_line();
    let parsed = json_support::from_str(&line).expect("must be valid JSON");
    assert_eq!(parsed["error"], "top-level message");
    assert_eq!(parsed["caused_by"][0], "root cause");
}

#[test]
fn error_to_json_line_has_an_empty_caused_by_with_no_source() {
    let e = Error::msg("just this");
    let parsed = json_support::from_str(&e.to_json_line()).unwrap();
    assert_eq!(parsed["error"], "just this");
    assert!(parsed["caused_by"].as_array().unwrap().is_empty());
}

#[test]
fn list_formats_flag_bypasses_the_required_input_path() {
    let args = Args::parse_from(&["--list-formats".to_string()]).unwrap();
    assert!(args.list_formats);
}

#[test]
fn list_formats_flag_combines_with_output_format() {
    let args = Args::parse_from(&[
        "--list-formats".to_string(),
        "--output-format".to_string(),
        "json".to_string(),
    ])
    .unwrap();
    assert!(args.list_formats);
    assert_eq!(args.output_format, "json");
}

#[test]
fn wants_json_error_output_recognizes_both_flag_forms() {
    assert!(wants_json_error_output(&[
        "--output-format".to_string(),
        "json".to_string()
    ]));
    assert!(wants_json_error_output(&[
        "--output-format=json".to_string()
    ]));
    assert!(wants_json_error_output(&[
        "--output-format".to_string(),
        "json-schema".to_string()
    ]));
    assert!(!wants_json_error_output(&[
        "--output-format".to_string(),
        "md".to_string()
    ]));
    assert!(!wants_json_error_output(&["input.csv".to_string()]));
}
