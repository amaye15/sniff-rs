
use super::*;

fn col(name: &str, ideal_type: &str, missing_pct: f64, samples: &[&str]) -> DiffColumn {
    DiffColumn {
        name: name.to_string(),
        current_type: ideal_type.to_string(),
        ideal_type: ideal_type.to_string(),
        missing_pct,
        sample_values: samples.iter().map(|s| s.to_string()).collect(),
        labels: String::new(),
    }
}

#[test]
fn sample_value_overlap_is_none_when_either_side_has_no_samples() {
    assert_eq!(sample_value_overlap(&[], &["a".to_string()]), None);
    assert_eq!(sample_value_overlap(&["a".to_string()], &[]), None);
}

fn drift_tables(entries: &[(&str, Vec<DiffColumn>)]) -> BTreeMap<String, Vec<DiffColumn>> {
    entries
        .iter()
        .map(|(t, cols)| (t.to_string(), cols.clone()))
        .collect()
}

fn drift_col(name: &str, ideal: &str, samples: &[&str]) -> DiffColumn {
    col(name, ideal, 0.0, samples)
}

#[test]
fn drift_reports_a_removed_edge_on_a_type_break() {
    // users.id (i64) <-> orders.user_id (i64) links in old; the new
    // side stores user_id as text, which cannot join an integer.
    let old = drift_tables(&[
        ("users", vec![drift_col("id", "i64", &["1"])]),
        ("orders", vec![drift_col("user_id", "i64", &["1"])]),
    ]);
    let new = drift_tables(&[
        ("users", vec![drift_col("id", "i64", &["1"])]),
        ("orders", vec![drift_col("user_id", "String", &["C-1"])]),
    ]);
    let report = diff_dictionaries(&old, &new);
    assert_eq!(report.relationship_drift.len(), 1);
    let drift = &report.relationship_drift[0];
    assert_eq!(drift.kind, RelDriftKind::Removed);
    assert_eq!(drift.compatibility(), Compatibility::Breaking);
    assert_eq!(drift.old_confidence, Some(Confidence::Probable));
    assert_eq!(drift.new_confidence, None);
    assert!(report.has_breaking());
}

#[test]
fn drift_reports_an_added_edge_on_a_safe_widening() {
    // i64 -> String is a safe widening, and here it genuinely enables
    // a join that could not exist before (integer vs UUID).
    let old = drift_tables(&[
        ("a", vec![drift_col("ref", "UUID", &["abc"])]),
        ("b", vec![drift_col("ref", "i64", &["1"])]),
    ]);
    let new = drift_tables(&[
        ("a", vec![drift_col("ref", "UUID", &["abc"])]),
        ("b", vec![drift_col("ref", "String", &["abc"])]),
    ]);
    let report = diff_dictionaries(&old, &new);
    assert_eq!(report.relationship_drift.len(), 1);
    let drift = &report.relationship_drift[0];
    assert_eq!(drift.kind, RelDriftKind::Added);
    assert_eq!(drift.compatibility(), Compatibility::Safe);
    assert!(!report.has_breaking());
}

#[test]
fn drift_reports_weakened_confidence_from_sample_drift_alone() {
    // Names and types stand still; only the samples move (overlap lost),
    // so there are no column entries at all - yet the measured link
    // degrades to a guess. This is the one drift shape with an empty
    // `entries` list, and it still counts as breaking. `ref_code`
    // leading two tables that don't own it is a mid-strength name: the
    // lost overlap moves it by more than the drift bar (0.83 to 0.62)
    // without dropping it.
    let old = drift_tables(&[
        (
            "a",
            vec![
                drift_col("ref_code", "String", &["acme"]),
                drift_col("alpha", "String", &[]),
            ],
        ),
        (
            "b",
            vec![
                drift_col("ref_code", "String", &["acme"]),
                drift_col("beta", "String", &[]),
            ],
        ),
    ]);
    let new = drift_tables(&[
        (
            "a",
            vec![
                drift_col("ref_code", "String", &["acme"]),
                drift_col("alpha", "String", &[]),
            ],
        ),
        (
            "b",
            vec![
                drift_col("ref_code", "String", &["globex"]),
                drift_col("beta", "String", &[]),
            ],
        ),
    ]);
    let report = diff_dictionaries(&old, &new);
    assert!(report.entries.is_empty());
    assert_eq!(report.relationship_drift.len(), 1);
    assert_eq!(report.relationship_drift[0].kind, RelDriftKind::Weakened);
    assert!(report.has_breaking());
}

#[test]
fn drift_reports_strengthened_confidence_from_new_overlap() {
    let old = drift_tables(&[
        (
            "a",
            vec![
                drift_col("ref_code", "String", &["acme"]),
                drift_col("alpha", "String", &[]),
            ],
        ),
        (
            "b",
            vec![
                drift_col("ref_code", "String", &["globex"]),
                drift_col("beta", "String", &[]),
            ],
        ),
    ]);
    let new = drift_tables(&[
        (
            "a",
            vec![
                drift_col("ref_code", "String", &["acme"]),
                drift_col("alpha", "String", &[]),
            ],
        ),
        (
            "b",
            vec![
                drift_col("ref_code", "String", &["acme"]),
                drift_col("beta", "String", &[]),
            ],
        ),
    ]);
    let report = diff_dictionaries(&old, &new);
    assert_eq!(report.relationship_drift.len(), 1);
    assert_eq!(
        report.relationship_drift[0].kind,
        RelDriftKind::Strengthened
    );
    assert!(!report.has_breaking());
}

#[test]
fn drift_suppresses_edges_touching_renamed_columns() {
    // users.id -> users.identifier is a rename (same UUID samples);
    // the old and new edges around it are that entry's own story, not
    // separate drift.
    let old = drift_tables(&[
        ("users", vec![drift_col("id", "UUID", &["abc"])]),
        ("orders", vec![drift_col("user_id", "UUID", &["abc"])]),
    ]);
    let new = drift_tables(&[
        ("users", vec![drift_col("identifier", "UUID", &["abc"])]),
        ("orders", vec![drift_col("user_id", "UUID", &["abc"])]),
    ]);
    let report = diff_dictionaries(&old, &new);
    assert!(
        report
            .entries
            .iter()
            .any(|e| matches!(e.change, DiffChange::ColumnRenamed { .. }))
    );
    assert!(
        report.relationship_drift.is_empty(),
        "rename fallout must not double-report: {:?}",
        report.relationship_drift
    );
}

#[test]
fn drift_suppresses_edges_touching_added_tables() {
    let old = drift_tables(&[("users", vec![drift_col("id", "i64", &["1"])])]);
    let new = drift_tables(&[
        ("users", vec![drift_col("id", "i64", &["1"])]),
        ("orders", vec![drift_col("user_id", "i64", &["1"])]),
    ]);
    let report = diff_dictionaries(&old, &new);
    assert!(
        report
            .entries
            .iter()
            .any(|e| matches!(e.change, DiffChange::TableAdded))
    );
    assert!(report.relationship_drift.is_empty());
}

#[test]
fn sample_value_overlap_computes_jaccard_similarity() {
    let a = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let b = vec!["b".to_string(), "c".to_string(), "d".to_string()];
    // intersection {b, c} = 2, union {a, b, c, d} = 4
    assert_eq!(sample_value_overlap(&a, &b), Some(0.5));
}

#[test]
fn classify_type_change_treats_numeric_widening_and_stringification_as_safe() {
    assert_eq!(classify_type_change("i64", "f64").0, Compatibility::Safe);
    assert_eq!(classify_type_change("i64", "String").0, Compatibility::Safe);
    assert_eq!(
        classify_type_change("UUID", "String").0,
        Compatibility::Safe
    );
}

#[test]
fn classify_type_change_treats_narrowing_and_unrelated_swaps_as_breaking() {
    assert_eq!(
        classify_type_change("f64", "i64").0,
        Compatibility::Breaking
    );
    assert_eq!(
        classify_type_change("String", "i64").0,
        Compatibility::Breaking
    );
    assert_eq!(
        classify_type_change("UUID", "Email").0,
        Compatibility::Breaking
    );
}

#[test]
fn classify_missing_pct_change_flags_the_notnull_boundary_in_both_directions() {
    // Became nullable: safe (relaxing a constraint).
    assert_eq!(
        classify_missing_pct_change(0.0, 5.0).unwrap().0,
        Compatibility::Safe
    );
    // Became fully populated: breaking (a NOT NULL constraint could
    // now be added, which can reject an old pipeline's own nulls).
    assert_eq!(
        classify_missing_pct_change(5.0, 0.0).unwrap().0,
        Compatibility::Breaking
    );
    // A small shift with neither side at exactly 0 is not flagged.
    assert_eq!(classify_missing_pct_change(5.0, 6.0), None);
    // A large shift with neither side at exactly 0 is flagged, but safe.
    assert_eq!(
        classify_missing_pct_change(5.0, 50.0).unwrap().0,
        Compatibility::Safe
    );
}

#[test]
fn diff_table_columns_detects_a_rename_by_type_and_sample_overlap() {
    let old = vec![col("name", "String", 0.0, &["alice", "bob"])];
    let new = vec![col("full_name", "String", 0.0, &["alice", "bob"])];
    let entries = diff_table_columns("t", Some("t"), &old, &new);
    assert_eq!(entries.len(), 1);
    assert!(matches!(
        entries[0].change,
        DiffChange::ColumnRenamed { .. }
    ));
    assert_eq!(entries[0].compatibility, Compatibility::Safe);
}

#[test]
fn diff_table_columns_does_not_suggest_a_rename_across_different_types() {
    let old = vec![col("a", "i64", 0.0, &["1", "2"])];
    let new = vec![col("b", "String", 0.0, &["1", "2"])];
    let entries = diff_table_columns("t", Some("t"), &old, &new);
    // Different ideal_type -> genuinely a remove + an add, not a rename.
    assert!(
        entries
            .iter()
            .all(|e| !matches!(e.change, DiffChange::ColumnRenamed { .. }))
    );
    assert_eq!(entries.len(), 2);
}

#[test]
fn diff_table_columns_does_not_suggest_a_rename_with_no_sample_overlap() {
    let old = vec![col("a", "String", 0.0, &["x", "y"])];
    let new = vec![col("b", "String", 0.0, &["p", "q"])];
    let entries = diff_table_columns("t", Some("t"), &old, &new);
    assert!(
        entries
            .iter()
            .all(|e| !matches!(e.change, DiffChange::ColumnRenamed { .. }))
    );
}

#[test]
fn diff_table_columns_classifies_a_notnull_added_column_as_breaking() {
    let old = vec![col("id", "i64", 0.0, &["1"])];
    let new = vec![
        col("id", "i64", 0.0, &["1"]),
        col("required_col", "String", 0.0, &["x"]),
    ];
    let entries = diff_table_columns("t", Some("t"), &old, &new);
    let added = entries
        .iter()
        .find(|e| e.column.as_deref() == Some("required_col"))
        .unwrap();
    assert_eq!(added.compatibility, Compatibility::Breaking);
}

#[test]
fn diff_dictionaries_matches_single_table_dictionaries_regardless_of_name() {
    let mut old = BTreeMap::new();
    old.insert("old_stem".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    let mut new = BTreeMap::new();
    new.insert(
        "new_stem".to_string(),
        vec![
            col("id", "i64", 0.0, &["1"]),
            col("extra", "String", 10.0, &["x"]),
        ],
    );
    let report = diff_dictionaries(&old, &new);
    assert_eq!(report.entries.len(), 1);
    assert_eq!(report.entries[0].table, "old_stem -> new_stem");
    assert_eq!(report.entries[0].sql_table, None);
}

#[test]
fn diff_dictionaries_matches_multi_table_dictionaries_by_name() {
    // "orders"/"payments" deliberately share no column names at all
    // (unlike a genuine rename, which the dedicated test below covers)
    // so this test stays a clean check of plain by-name matching for
    // "users" plus genuine add/remove for two unrelated tables.
    let mut old = BTreeMap::new();
    old.insert("users".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    old.insert(
        "orders".to_string(),
        vec![col("order_ref", "String", 0.0, &["A1"])],
    );
    let mut new = BTreeMap::new();
    new.insert("users".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    new.insert(
        "payments".to_string(),
        vec![col("payment_ref", "String", 0.0, &["P1"])],
    );
    let report = diff_dictionaries(&old, &new);
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.table == "orders" && matches!(e.change, DiffChange::TableRemoved))
    );
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.table == "payments" && matches!(e.change, DiffChange::TableAdded))
    );
}

#[test]
fn diff_dictionaries_detects_a_table_rename_by_column_name_overlap() {
    let mut old = BTreeMap::new();
    old.insert("users".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    old.insert(
        "orders".to_string(),
        vec![
            col("id", "i64", 0.0, &["1"]),
            col("amount", "f64", 0.0, &["9.99"]),
        ],
    );
    let mut new = BTreeMap::new();
    new.insert("users".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    // "purchases" shares every column name with "orders" - a strong
    // rename signal even though the table itself was also renamed.
    new.insert(
        "purchases".to_string(),
        vec![
            col("id", "i64", 0.0, &["1"]),
            col("amount", "f64", 0.0, &["9.99"]),
        ],
    );
    let report = diff_dictionaries(&old, &new);
    let rename = report
        .entries
        .iter()
        .find(|e| matches!(e.change, DiffChange::TableRenamed { .. }))
        .expect("expected a table rename to be detected");
    let DiffChange::TableRenamed { from, to, .. } = &rename.change else {
        unreachable!()
    };
    assert_eq!(from, "orders");
    assert_eq!(to, "purchases");
    assert_eq!(rename.compatibility, Compatibility::Safe);
    assert_eq!(rename.sql_table, None);
    // The old/removed and new/added tables must not *also* show up
    // as a plain add/remove once they've been matched as a rename.
    assert!(
        !report
            .entries
            .iter()
            .any(|e| matches!(e.change, DiffChange::TableRemoved | DiffChange::TableAdded))
    );
}

#[test]
fn diff_dictionaries_does_not_suggest_a_table_rename_with_weak_column_overlap() {
    // A shared, unrelated "users" table on both sides keeps this
    // fixture genuinely multi-table (the single-table special case
    // above would otherwise trigger, since it always compares the
    // one table directly regardless of name - not what this test
    // means to exercise).
    let mut old = BTreeMap::new();
    old.insert("users".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    old.insert(
        "orders".to_string(),
        vec![
            col("id", "i64", 0.0, &["1"]),
            col("amount", "f64", 0.0, &["9.99"]),
            col("customer", "String", 0.0, &["alice"]),
            col("shipped_at", "String", 0.0, &["2024-01-01"]),
        ],
    );
    let mut new = BTreeMap::new();
    new.insert("users".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    // Only "id" overlaps out of four real columns on each side -
    // well below TABLE_RENAME_SIMILARITY_THRESHOLD.
    new.insert(
        "logs".to_string(),
        vec![
            col("id", "i64", 0.0, &["1"]),
            col("message", "String", 0.0, &["hello"]),
            col("level", "String", 0.0, &["info"]),
            col("host", "String", 0.0, &["server1"]),
        ],
    );
    let report = diff_dictionaries(&old, &new);
    assert!(
        !report
            .entries
            .iter()
            .any(|e| matches!(e.change, DiffChange::TableRenamed { .. }))
    );
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.table == "orders" && matches!(e.change, DiffChange::TableRemoved))
    );
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.table == "logs" && matches!(e.change, DiffChange::TableAdded))
    );
}

#[test]
fn render_diff_resolution_sql_only_emits_live_sql_for_safe_changes_with_a_known_table() {
    let report = DiffReport {
        entries: vec![
            DiffEntry {
                table: "t".to_string(),
                sql_table: Some("t".to_string()),
                column: Some("new_col".to_string()),
                change: DiffChange::ColumnAdded {
                    ideal_type: "String".to_string(),
                    missing_pct: 10.0,
                },
                compatibility: Compatibility::Safe,
                reason: "safe add".to_string(),
            },
            DiffEntry {
                table: "t".to_string(),
                sql_table: Some("t".to_string()),
                column: Some("gone".to_string()),
                change: DiffChange::ColumnRemoved {
                    ideal_type: "String".to_string(),
                },
                compatibility: Compatibility::Breaking,
                reason: "dropped".to_string(),
            },
        ],
        ..Default::default()
    };
    let sql = render_diff_resolution_sql(&report);
    assert!(sql.contains("ALTER TABLE \"t\" ADD COLUMN \"new_col\" TEXT;"));
    assert!(!sql.contains("DROP"));
    assert!(
        sql.contains("gone"),
        "breaking change should still be named in a comment"
    );
}

#[test]
fn diff_args_parse_from_requires_old_and_new() {
    assert!(DiffArgs::parse_from(&[]).is_err());
    assert!(DiffArgs::parse_from(&["only_old.json".to_string()]).is_err());
    let args = DiffArgs::parse_from(&["old.json".to_string(), "new.json".to_string()]).unwrap();
    assert_eq!(args.old_path, PathBuf::from("old.json"));
    assert_eq!(args.new_path, PathBuf::from("new.json"));
    assert_eq!(args.output_format, "md");
    assert!(!args.fail_on_breaking);
}

#[test]
fn diff_args_parse_from_accepts_the_inline_equals_form() {
    let args = DiffArgs::parse_from(&[
        "old.json".to_string(),
        "new.json".to_string(),
        "--output-format=json".to_string(),
    ])
    .unwrap();
    assert_eq!(args.output_format, "json");
}

#[test]
fn diff_args_parse_from_rejects_an_unrecognized_flag_and_an_extra_positional() {
    assert!(
        DiffArgs::parse_from(&[
            "old.json".to_string(),
            "new.json".to_string(),
            "--bogus".to_string(),
        ])
        .is_err()
    );
    assert!(
        DiffArgs::parse_from(&[
            "old.json".to_string(),
            "new.json".to_string(),
            "out.md".to_string(),
            "extra".to_string(),
        ])
        .is_err()
    );
}

#[test]
fn diff_args_parse_from_requires_a_value_for_resolution_sql() {
    assert!(
        DiffArgs::parse_from(&[
            "old.json".to_string(),
            "new.json".to_string(),
            "--resolution-sql".to_string(),
        ])
        .is_err()
    );
}

#[test]
fn diff_output_format_rejects_an_unrecognized_value() {
    assert!(DiffOutputFormat::parse("bogus").is_err());
    assert!(DiffOutputFormat::parse("md").is_ok());
    assert!(DiffOutputFormat::parse("JSON").is_ok());
}

#[test]
fn diff_column_from_json_owned_defaults_missing_optional_fields_and_filters_non_string_samples() {
    let v = json_support::from_str(
        r#"{"name": "label", "ideal_type": "String", "sample_values": [1, true, null, "x", "y"]}"#,
    )
    .unwrap();
    let col = DiffColumn::from_json_owned(v).unwrap();
    assert_eq!(col.name, "label");
    assert_eq!(col.ideal_type, "String");
    assert_eq!(col.current_type, "");
    assert_eq!(col.missing_pct, 0.0);
    assert_eq!(col.sample_values, vec!["x".to_string(), "y".to_string()]);
}

#[test]
fn diff_column_from_json_owned_rejects_a_non_object_entry_or_a_missing_name() {
    let not_object = json_support::from_str(r#""just a string""#).unwrap();
    assert!(DiffColumn::from_json_owned(not_object).is_err());

    let missing_name = json_support::from_str(r#"{"ideal_type": "i64"}"#).unwrap();
    assert!(DiffColumn::from_json_owned(missing_name).is_err());
}

#[test]
fn diff_table_columns_greedy_matching_picks_the_best_rename_and_leaves_the_rest_as_add_remove() {
    // Two removed names could each plausibly match "b_new" by type
    // alone, but only "b_old" shares its full sample-value set - the
    // greedy match must pick that pairing and leave "a_old"/"c_new"
    // as a genuine remove/add, not cross-wire them.
    let old = vec![
        col("a_old", "String", 0.0, &["zzz", "yyy"]),
        col("b_old", "String", 0.0, &["p", "q", "r"]),
    ];
    let new = vec![
        col("b_new", "String", 0.0, &["p", "q", "r"]),
        col("c_new", "String", 0.0, &["totally", "different"]),
    ];
    let entries = diff_table_columns("t", Some("t"), &old, &new);
    let renames: Vec<&DiffEntry> = entries
        .iter()
        .filter(|e| matches!(e.change, DiffChange::ColumnRenamed { .. }))
        .collect();
    assert_eq!(renames.len(), 1);
    let DiffChange::ColumnRenamed { from, to, .. } = &renames[0].change else {
        unreachable!()
    };
    assert_eq!(from, "b_old");
    assert_eq!(to, "b_new");
    assert!(entries.iter().any(|e| e.column.as_deref() == Some("a_old")
        && matches!(e.change, DiffChange::ColumnRemoved { .. })));
    assert!(entries.iter().any(|e| e.column.as_deref() == Some("c_new")
        && matches!(e.change, DiffChange::ColumnAdded { .. })));
}

#[test]
fn diff_table_columns_inverted_sample_index_does_not_miss_a_real_match_across_a_shared_value() {
    // Both "removed" columns share the literal sample value "x" with
    // "added" - but only "b_old" also matches its *type* (i64) and
    // has enough further overlap to clear the similarity threshold.
    // The inverted-value index used to prune candidates must still
    // let "b_old" reach its real match through "added"'s shared "x"
    // entry, not stop at the first (wrong-typed) column that also
    // happens to contain "x".
    let old = vec![
        col("a_old", "String", 0.0, &["x", "unrelated1", "unrelated2"]),
        col("b_old", "i64", 0.0, &["x", "1", "2"]),
    ];
    let new = vec![col("added", "i64", 0.0, &["x", "1", "2"])];
    let entries = diff_table_columns("t", Some("t"), &old, &new);
    let renames: Vec<&DiffEntry> = entries
        .iter()
        .filter(|e| matches!(e.change, DiffChange::ColumnRenamed { .. }))
        .collect();
    assert_eq!(renames.len(), 1);
    let DiffChange::ColumnRenamed { from, to, .. } = &renames[0].change else {
        unreachable!()
    };
    assert_eq!(from, "b_old");
    assert_eq!(to, "added");
    // "a_old" shares a sample value but not the type - must remain a
    // genuine remove, never mistaken for the rename.
    assert!(entries.iter().any(|e| e.column.as_deref() == Some("a_old")
        && matches!(e.change, DiffChange::ColumnRemoved { .. })));
}

#[test]
fn diff_table_columns_a_column_with_no_sample_values_is_never_a_rename_candidate() {
    let old = vec![col("gone", "String", 0.0, &[])];
    let new = vec![col("arrived", "String", 0.0, &[])];
    let entries = diff_table_columns("t", Some("t"), &old, &new);
    assert!(
        entries
            .iter()
            .all(|e| !matches!(e.change, DiffChange::ColumnRenamed { .. }))
    );
    assert_eq!(entries.len(), 2); // a genuine remove + a genuine add
}

#[test]
fn diff_table_columns_wide_disjoint_tables_finish_quickly_and_pair_every_rename_correctly() {
    // A real regression test for the inverted-sample-value-index
    // optimization: 400 columns per side, every name changed, cycled
    // across 4 types - the exact shape that used to be an O(n*m)
    // cartesian product. This must both complete fast (the test
    // itself has no explicit timeout, but a regression back to the
    // old O(n*m) behavior at this scale previously took whole
    // seconds - see this function's own real 5,000-column
    // measurement in docs/history) and get every single rename right.
    let types = ["i64", "f64", "String", "bool"];
    let n = 400;
    let make = |prefix: &str, i: usize| DiffColumn {
        name: format!("{prefix}_{i}"),
        current_type: types[i % types.len()].to_string(),
        ideal_type: types[i % types.len()].to_string(),
        missing_pct: 0.0,
        sample_values: vec![format!("v{i}_a"), format!("v{i}_b")],
        labels: String::new(),
    };
    let old: Vec<DiffColumn> = (0..n).map(|i| make("old", i)).collect();
    let new: Vec<DiffColumn> = (0..n).map(|i| make("new", i)).collect();
    let entries = diff_table_columns("t", Some("t"), &old, &new);
    let renames: Vec<&DiffEntry> = entries
        .iter()
        .filter(|e| matches!(e.change, DiffChange::ColumnRenamed { .. }))
        .collect();
    assert_eq!(renames.len(), n, "every column should pair off as a rename");
    for e in &renames {
        let DiffChange::ColumnRenamed { from, to, .. } = &e.change else {
            unreachable!()
        };
        let i: usize = from.strip_prefix("old_").unwrap().parse().unwrap();
        assert_eq!(to, &format!("new_{i}"));
    }
}

#[test]
fn classify_missing_pct_change_boundary_is_inclusive_at_the_threshold() {
    // Exactly at MISSING_PCT_NOTE_THRESHOLD (10.0): flagged.
    assert!(classify_missing_pct_change(5.0, 15.0).is_some());
    // Just under it: not flagged.
    assert_eq!(classify_missing_pct_change(5.0, 14.9), None);
}

#[test]
fn classify_missing_pct_change_is_none_when_nothing_meaningfully_changed() {
    assert_eq!(classify_missing_pct_change(0.0, 0.0), None);
    assert_eq!(classify_missing_pct_change(12.3, 12.3), None);
}

#[test]
fn render_diff_markdown_escapes_special_characters_in_table_and_column_names() {
    let report = DiffReport {
        entries: vec![DiffEntry {
            table: "we|ird".to_string(),
            sql_table: Some("we|ird".to_string()),
            column: Some("pi|pe".to_string()),
            change: DiffChange::ColumnRemoved {
                ideal_type: "String".to_string(),
            },
            compatibility: Compatibility::Breaking,
            reason: "col|umn removed".to_string(),
        }],
        ..Default::default()
    };
    let md = render_diff_markdown(Path::new("old.json"), Path::new("new.json"), &report);
    // escape_md must have turned every literal '|' into an escaped
    // form so the generated Markdown table isn't corrupted by a
    // real column/table/reason value that happens to contain one.
    assert!(!md.contains("| we|ird |") && !md.contains("we|ird\n"));
    assert!(md.contains("we\\|ird") || md.contains("we&#124;ird"));
}

#[test]
fn render_diff_json_carries_every_change_kinds_own_extra_fields() {
    let report = DiffReport {
        entries: vec![
            DiffEntry {
                table: "t".to_string(),
                sql_table: Some("t".to_string()),
                column: Some("a".to_string()),
                change: DiffChange::TypeChanged {
                    old_current: "i64".to_string(),
                    new_current: "f64".to_string(),
                    old_ideal: "i64".to_string(),
                    new_ideal: "f64".to_string(),
                },
                compatibility: Compatibility::Safe,
                reason: "widened".to_string(),
            },
            DiffEntry {
                table: "t".to_string(),
                sql_table: Some("t".to_string()),
                column: Some("b".to_string()),
                change: DiffChange::MissingPctChanged { old: 0.0, new: 5.0 },
                compatibility: Compatibility::Safe,
                reason: "became nullable".to_string(),
            },
        ],
        ..Default::default()
    };
    let json = render_diff_json(Path::new("old.json"), Path::new("new.json"), &report);
    let doc = json_support::from_str(&json).unwrap();
    let changes = doc.get("changes").unwrap().as_array().unwrap();
    let type_changed = changes
        .iter()
        .find(|c| c.get("column").and_then(JsonValue::as_str) == Some("a"))
        .unwrap();
    assert_eq!(
        type_changed
            .get("new_ideal_type")
            .and_then(JsonValue::as_str),
        Some("f64")
    );
    let missing_changed = changes
        .iter()
        .find(|c| c.get("column").and_then(JsonValue::as_str) == Some("b"))
        .unwrap();
    assert_eq!(
        missing_changed
            .get("new_missing_pct")
            .and_then(JsonValue::as_f64),
        Some(5.0)
    );
}

#[test]
fn render_diff_json_carries_unchanged_tables() {
    let report = DiffReport {
        entries: vec![DiffEntry {
            table: "orders".to_string(),
            sql_table: Some("orders".to_string()),
            column: Some("total".to_string()),
            change: DiffChange::ColumnAdded {
                ideal_type: "f64".to_string(),
                missing_pct: 0.0,
            },
            compatibility: Compatibility::Breaking,
            reason: "not nullable".to_string(),
        }],
        unchanged_tables: vec!["users".to_string(), "products".to_string()],
        relationship_drift: Vec::new(),
    };
    let json = render_diff_json(Path::new("old.json"), Path::new("new.json"), &report);
    let doc = json_support::from_str(&json).unwrap();
    let unchanged = doc
        .get("unchanged_tables")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(unchanged, vec!["users".to_string(), "products".to_string()]);
}

#[test]
fn render_diff_resolution_sql_discloses_when_no_safe_changes_exist() {
    let report = DiffReport {
        entries: vec![DiffEntry {
            table: "t".to_string(),
            sql_table: Some("t".to_string()),
            column: Some("gone".to_string()),
            change: DiffChange::ColumnRemoved {
                ideal_type: "String".to_string(),
            },
            compatibility: Compatibility::Breaking,
            reason: "dropped".to_string(),
        }],
        ..Default::default()
    };
    let sql = render_diff_resolution_sql(&report);
    assert!(sql.contains("No safe, auto-generatable changes found."));
    assert!(!sql.contains("ALTER TABLE \"t\" ADD"));
}

#[test]
fn diff_dictionaries_reports_nothing_for_two_identical_tables() {
    let mut old = BTreeMap::new();
    old.insert("t".to_string(), vec![col("id", "i64", 0.0, &["1", "2"])]);
    let new = old.clone();
    let report = diff_dictionaries(&old, &new);
    assert!(report.entries.is_empty());
    // Fingerprint short-circuit: two byte-identical tables should be
    // reported as unchanged, not just "produced zero diff entries" -
    // the two are distinguishable at the report level (see
    // `DiffReport::unchanged_tables`'s own doc comment).
    assert_eq!(report.unchanged_tables, vec!["t".to_string()]);
}

#[test]
fn table_fingerprint_is_identical_for_the_same_columns_and_differs_after_a_real_change() {
    let a = vec![
        col("id", "i64", 0.0, &["1", "2"]),
        col("name", "String", 0.0, &["a", "b"]),
    ];
    let b = a.clone();
    assert_eq!(table_fingerprint(&a), table_fingerprint(&b));

    let mut c = a.clone();
    c[0].missing_pct = 5.0;
    assert_ne!(table_fingerprint(&a), table_fingerprint(&c));

    let mut d = a.clone();
    d.push(col("extra", "String", 0.0, &["x"]));
    assert_ne!(table_fingerprint(&a), table_fingerprint(&d));
}

#[test]
fn diff_dictionaries_skips_the_full_diff_for_a_multitable_pair_with_one_unchanged_table() {
    let mut old = BTreeMap::new();
    old.insert("users".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    old.insert("orders".to_string(), vec![col("id", "i64", 0.0, &["1"])]);
    let mut new = old.clone();
    new.get_mut("orders")
        .unwrap()
        .push(col("total", "f64", 0.0, &["9.99"]));
    let report = diff_dictionaries(&old, &new);
    assert_eq!(report.unchanged_tables, vec!["users".to_string()]);
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.table == "orders" && e.column.as_deref() == Some("total"))
    );
}
