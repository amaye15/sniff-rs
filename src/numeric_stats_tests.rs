
use super::*;

#[test]
fn numeric_stats_accumulator_computes_min_max_mean_and_stddev() {
    let mut acc = NumericStatsAccumulator::new();
    for v in ["2", "4", "4", "4", "5", "5", "7", "9"] {
        acc.push(v);
    }
    let stats = acc.finish().unwrap();
    assert_eq!(stats.count, 8);
    assert_eq!(stats.min, 2.0);
    assert_eq!(stats.max, 9.0);
    assert_eq!(stats.mean, 5.0);
    // Population standard deviation of this exact textbook example is
    // 2.0; sample stddev (dividing by n-1, this accumulator's own
    // documented convention - matching pandas/Excel's own default) is
    // slightly higher.
    assert!((stats.stddev - 2.13809).abs() < 1e-4);
}

#[test]
fn numeric_stats_accumulator_ignores_non_numeric_and_non_finite_values() {
    let mut acc = NumericStatsAccumulator::new();
    for v in ["10", "not a number", "Infinity", "-NaN", "20"] {
        acc.push(v);
    }
    let stats = acc.finish().unwrap();
    assert_eq!(stats.count, 2);
    assert_eq!(stats.min, 10.0);
    assert_eq!(stats.max, 20.0);
}

#[test]
fn numeric_stats_accumulator_is_none_for_an_empty_or_all_non_numeric_column() {
    assert!(NumericStatsAccumulator::new().finish().is_none());
    let mut acc = NumericStatsAccumulator::new();
    acc.push("hello");
    acc.push("world");
    assert!(acc.finish().is_none());
}

#[test]
fn numeric_stats_accumulator_reports_zero_stddev_for_a_single_value() {
    let mut acc = NumericStatsAccumulator::new();
    acc.push("42");
    let stats = acc.finish().unwrap();
    assert_eq!(stats.count, 1);
    assert_eq!(stats.mean, 42.0);
    assert_eq!(stats.stddev, 0.0);
}

#[test]
fn profile_column_populates_numeric_stats_for_an_i64_column_and_not_for_a_string_column() {
    let numeric = ColumnInput {
        name: "age".to_string(),
        current_type: "i64".to_string(),
        raw_values: vec!["10".to_string(), "20".to_string(), "30".to_string()],
        total: 3,
        skip_heuristics: false,
    };
    let profile = profile_column(numeric, 3);
    assert_eq!(profile.ideal_type, "i64");
    let stats = profile.numeric_stats.expect("i64 column should have stats");
    assert_eq!(stats.count, 3);
    assert_eq!(stats.min, 10.0);
    assert_eq!(stats.max, 30.0);
    assert_eq!(stats.mean, 20.0);

    let stringy = ColumnInput {
        name: "name".to_string(),
        current_type: "String".to_string(),
        raw_values: vec!["alice".to_string(), "bob".to_string()],
        total: 2,
        skip_heuristics: false,
    };
    let profile = profile_column(stringy, 3);
    assert_eq!(profile.ideal_type, "String");
    assert!(profile.numeric_stats.is_none());
}

#[test]
fn p2_quantile_is_exact_for_five_or_fewer_values() {
    // Below the fifth observation, `value()` reports the real, exact
    // sorted median of whatever's been buffered so far - no
    // approximation kicks in until there's genuinely too much data
    // to keep exactly.
    let mut q = P2Quantile::new(0.5);
    assert_eq!(q.value(), None);
    q.push(3.0);
    assert_eq!(q.value(), Some(3.0));
    q.push(1.0);
    // [1, 3] -> even count, average of the two middle (only) values.
    assert_eq!(q.value(), Some(2.0));
    q.push(2.0);
    // [1, 2, 3] -> exact middle.
    assert_eq!(q.value(), Some(2.0));
    q.push(100.0);
    q.push(4.0);
    // [1, 2, 3, 4, 100] -> exact middle is 3, unaffected by the
    // outlier - proves this isn't secretly just an average.
    assert_eq!(q.value(), Some(3.0));
}

#[test]
fn p2_quantile_is_exact_for_a_non_median_percentile_at_exactly_five_values() {
    // A real, found-and-fixed bug: the P² algorithm's own marker-
    // seeding step sets the middle marker to the raw 3rd-ranked (of
    // 5) sorted value, which only equals the *target* quantile when
    // p=0.5 - for any other p, that marker only converges toward the
    // real answer once a 6th value arrives and triggers a real
    // update. A column with exactly 5 values never gets that 6th
    // push, so `value()` has to keep answering from the exact,
    // interpolated buffer (not the seeded marker) through the 5th
    // push specifically - every value here cross-checked directly
    // against `numpy.percentile(..., method="linear")`.
    let values = [0.0, 1.0, 3.0, 7.0, 12.0];
    for &(p, expected) in &[
        (0.25, 1.0),
        (0.75, 7.0),
        (0.90, 10.0),
        (0.95, 11.0),
        (0.99, 11.8),
    ] {
        let mut q = P2Quantile::new(p);
        for &v in &values {
            q.push(v);
        }
        let got = q.value().unwrap();
        assert!(
            (got - expected).abs() < 1e-9,
            "p={p}: expected {expected}, got {got}"
        );
    }
}

#[test]
fn p2_quantile_converges_close_to_the_true_median_of_a_large_uniform_dataset() {
    // 1..=1001 has a real, exact median of 501 - the P² estimate
    // should land close to it (a real, published property of the
    // algorithm: it converges quickly and never drifts far for a
    // smoothly-distributed dataset), even though it never sorts or
    // buffers the 1,001 values it sees.
    let mut q = P2Quantile::new(0.5);
    for i in 1..=1001 {
        q.push(i as f64);
    }
    let estimate = q.value().unwrap();
    assert!(
        (estimate - 501.0).abs() < 15.0,
        "expected the P2 median estimate to land near 501, got {estimate}"
    );
}

#[test]
fn p2_quantile_estimate_always_stays_within_the_observed_range() {
    // A real, structural guarantee of the algorithm (the middle
    // marker's own sorted-order invariant relative to its neighbors) -
    // worth locking in directly, not just "the number looks plausible".
    let mut q = P2Quantile::new(0.5);
    for i in 0..500 {
        // A skewed, non-uniform sequence (not just 0..n) to exercise
        // the parabolic/linear fallback branches on genuinely uneven
        // spacing, not just a smooth linear ramp.
        let v = ((i * 37) % 251) as f64;
        q.push(v);
        let estimate = q.value().unwrap();
        assert!(
            (0.0..=250.0).contains(&estimate),
            "estimate {estimate} left the observed [0, 250] range at i={i}"
        );
    }
}

#[test]
fn numeric_stats_accumulator_reports_a_median_close_to_the_true_value() {
    let mut acc = NumericStatsAccumulator::new();
    for i in 1..=101 {
        acc.push(&i.to_string());
    }
    let stats = acc.finish().unwrap();
    // Exact median of 1..=101 is 51; a small approximation tolerance
    // is expected and disclosed (see `NumericStats.median`'s own doc
    // comment) - this is the property actually worth locking in,
    // not exact equality with the true value.
    assert!((stats.median - 51.0).abs() < 5.0);
}

#[test]
fn numeric_stats_round_trips_through_to_json() {
    let p = ColumnProfile {
        name: "amount".to_string(),
        current_type: "f64".to_string(),
        ideal_type: "f64".to_string(),
        description: String::new(),
        missing_pct: 0.0,
        sample_values: vec!["1.5".to_string()],
        notes: String::new(),
        row_count: 2,
        numeric_stats: Some(NumericStats {
            count: 2,
            min: 1.5,
            max: 2.5,
            mean: 2.0,
            median: 2.0,
            stddev: std::f64::consts::FRAC_1_SQRT_2,
            percentiles: vec![
                ("p25".to_string(), 1.5),
                ("p75".to_string(), 2.5),
                ("p90".to_string(), 2.5),
                ("p95".to_string(), 2.5),
                ("p99".to_string(), 2.5),
            ],
        }),
        content: None,
        references: Vec::new(),
        value_sketch: None,
        temporal_format: None,
    };
    let text = json_support::to_pretty_string(&p.to_json());
    let via_real: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(via_real["numeric_stats"]["count"], 2);
    assert_eq!(via_real["numeric_stats"]["min"], 1.5);
    assert_eq!(via_real["numeric_stats"]["max"], 2.5);
    assert_eq!(via_real["numeric_stats"]["mean"], 2.0);
    assert_eq!(via_real["numeric_stats"]["median"], 2.0);
    assert_eq!(via_real["numeric_stats"]["percentiles"]["p25"], 1.5);
    assert_eq!(via_real["numeric_stats"]["percentiles"]["p75"], 2.5);
    assert_eq!(via_real["numeric_stats"]["percentiles"]["p99"], 2.5);

    // A non-numeric column's `numeric_stats` renders as a real JSON
    // `null`, never an omitted key - a consumer can always find the
    // key present, just sometimes null, matching every other
    // optional-looking field this tool's JSON output already has.
    let mut p2 = p.clone();
    p2.numeric_stats = None;
    let text2 = json_support::to_pretty_string(&p2.to_json());
    let via_real2: serde_json::Value = serde_json::from_str(&text2).unwrap();
    assert!(via_real2["numeric_stats"].is_null());
}
