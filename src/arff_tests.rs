
use super::*;

fn dense(s: &str) -> Vec<Option<String>> {
    arff_dense_values(s.as_bytes())
        .unwrap()
        .into_iter()
        .map(|v| v.map(|b| String::from_utf8(b).unwrap()))
        .collect()
}

#[test]
fn dense_values_handle_quotes_escapes_and_missing() {
    assert_eq!(
        dense(r#"1, 'a, b', "c\"d", ?, '?', x y"#),
        [
            Some("1".into()),
            Some("a, b".into()),
            Some("c\"d".into()),
            None,
            Some("?".into()),
            Some("x y".into()),
        ]
    );
    // A trailing comma is one more, empty, value.
    assert_eq!(
        dense("1,2,"),
        [Some("1".into()), Some("2".into()), Some(String::new())]
    );
    assert!(arff_dense_values(b"'unterminated").is_err());
    assert!(arff_dense_values(b"'a' b").is_err());
}

#[test]
fn sparse_values_read_index_value_pairs_and_skip_a_weight() {
    let row = arff_sparse_values(br#"{0 1, 3 "a, b", 5 ?}, {0.5}"#).unwrap();
    assert_eq!(row.len(), 3);
    assert_eq!(row[0], (0, Some(b"1".to_vec())));
    assert_eq!(row[1], (3, Some(b"a, b".to_vec())));
    assert_eq!(row[2], (5, None));
    assert!(arff_sparse_values(b"{}").unwrap().is_empty());
    assert!(arff_sparse_values(b"{0 1").is_err());
    assert!(arff_sparse_values(b"{0 1} junk").is_err());
    // A brace inside a quoted value doesn't close the row.
    assert_eq!(
        arff_sparse_values(br#"{1 "}"}"#).unwrap(),
        [(1, Some(b"}".to_vec()))]
    );
}
