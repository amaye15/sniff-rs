
use super::*;

#[test]
fn to_json_preserves_declared_field_order() {
    let p = ColumnProfile {
        name: "zip_code".to_string(),
        current_type: "i64".to_string(),
        ideal_type: "String".to_string(),
        description: String::new(),
        missing_pct: 0.0,
        sample_values: vec!["02134".to_string(), "90210".to_string()],
        notes: "leading zeros".to_string(),
        row_count: 2,
        numeric_stats: None,
        content: None,
        references: Vec::new(),
        value_sketch: None,
        temporal_format: None,
    };
    let json_support::Value::Object(obj) = p.to_json() else {
        panic!("expected an Object");
    };
    let keys: Vec<&String> = obj.keys().collect();
    assert_eq!(
        keys,
        vec![
            "name",
            "current_type",
            "ideal_type",
            "description",
            "missing_pct",
            "sample_values",
            "notes",
            "row_count",
            "numeric_stats",
            "references",
            "value_sketch"
        ]
    );
    assert_eq!(
        obj.get("name"),
        Some(&json_support::Value::from("zip_code".to_string()))
    );
    assert_eq!(
        obj.get("missing_pct"),
        Some(&json_support::Value::from(0.0))
    );
    assert_eq!(obj.get("row_count"), Some(&json_support::Value::from(2)));
}

#[test]
fn to_json_produces_valid_json_via_real_serde_json() {
    let p = ColumnProfile {
        name: "signup_date".to_string(),
        current_type: "String".to_string(),
        ideal_type: "NaiveDate / DateTime".to_string(),
        description: String::new(),
        missing_pct: 40.0,
        sample_values: vec!["2024-01-15".to_string()],
        notes: "".to_string(),
        row_count: 5,
        numeric_stats: None,
        content: None,
        references: Vec::new(),
        value_sketch: None,
        temporal_format: None,
    };
    // `to_json()` rendered through the hand-rolled pretty-printer,
    // then parsed by a genuinely independent reference implementation
    // (real serde_json, kept as a dev-only oracle) to prove it's
    // valid, standards-conformant JSON with the expected fields.
    let text = json_support::to_pretty_string(&p.to_json());
    let via_real: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(via_real["name"], "signup_date");
    assert_eq!(via_real["missing_pct"], 40.0);
    assert_eq!(via_real["sample_values"][0], "2024-01-15");
    assert_eq!(via_real["description"], "");
    assert_eq!(via_real["row_count"], 5);
}
