use super::json_support;
use super::regex_lite::Regex;

fn spans(pattern: &str, text: &str) -> Vec<(usize, usize)> {
    Regex::new(pattern).unwrap().find_all(text)
}

fn found<'a>(pattern: &str, text: &'a str) -> Vec<&'a str> {
    spans(pattern, text)
        .into_iter()
        .map(|(a, b)| &text[a..b])
        .collect()
}

#[test]
fn matches_python_re() {
    // Every line is [pattern, text, [[start, end], ...]] in characters,
    // from `oracles regex-vectors` (the regex crate, ASCII mode).
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/regex_vectors.jsonl"
    );
    let data = std::fs::read_to_string(path).unwrap();
    let mut checked = 0;
    let mut with_matches = 0;
    for line in data.lines() {
        let v = json_support::from_str(line).unwrap();
        let a = v.as_array().unwrap();
        let (pattern, text) = (a[0].as_str().unwrap(), a[1].as_str().unwrap());
        let want: Vec<(usize, usize)> = a[2]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                let p = p.as_array().unwrap();
                (
                    p[0].as_u64().unwrap() as usize,
                    p[1].as_u64().unwrap() as usize,
                )
            })
            .collect();
        let re = Regex::new(pattern).unwrap_or_else(|e| panic!("{pattern:?}: {e}"));
        let got: Vec<(usize, usize)> = re
            .find_all(text)
            .into_iter()
            .map(|(s, e)| (text[..s].chars().count(), text[..e].chars().count()))
            .collect();
        assert_eq!(got, want, "pattern {pattern:?} on {text:?}");
        checked += 1;
        with_matches += usize::from(!want.is_empty());
    }
    assert_eq!(checked, 3000);
    assert!(
        with_matches > 1500,
        "only {with_matches} cases have a match"
    );
}

#[test]
fn leftmost_first_not_longest() {
    assert_eq!(found("a|ab", "ab"), vec!["a"]);
    assert_eq!(found("ab|a", "ab"), vec!["ab"]);
    assert_eq!(found("a+?", "aaa"), vec!["a", "a", "a"]);
    assert_eq!(found("a+", "baaac aa"), vec!["aaa", "aa"]);
}

#[test]
fn identifier_shapes_people_actually_write() {
    assert_eq!(
        found(
            r"\b[A-Z]{2,5}-\d{1,6}\b",
            "see PROJ-123, ab-12 and XYZABC-9 plus QA-7."
        ),
        vec!["PROJ-123", "QA-7"]
    );
    assert_eq!(
        found(r"INV-\d{4}-\d{5}", "INV-2024-00123 INV-24-1"),
        vec!["INV-2024-00123"]
    );
    assert_eq!(
        found(r"(?i)emp[_-]?\d+", "EMP_42 emp-7 Emp9 empx"),
        vec!["EMP_42", "emp-7", "Emp9"]
    );
    assert_eq!(
        found(
            r"[^\s,;]+@acme\.com",
            "a@acme.com,b.c@acme.com; d@other.com"
        ),
        vec!["a@acme.com", "b.c@acme.com"]
    );
}

#[test]
fn unicode_text_is_matched_by_character() {
    assert_eq!(found(r"\d+", "日本語 123 café 45"), vec!["123", "45"]);
    assert_eq!(found(r"caf.", "un café"), vec!["café"]);
    assert_eq!(found(r"[^a-z ]+", "ab ñandú cd"), vec!["ñ", "ú"]);
}

#[test]
fn bad_patterns_are_refused_with_a_reason() {
    for bad in [
        "(", "a)", "[a", "*a", "a**", "a{3,2}", "a{200}", r"\q", "a\\", "(?=a)", "[z-a]", "^*",
    ] {
        assert!(Regex::new(bad).is_err(), "{bad:?} should be refused");
    }
    assert!(Regex::new(&"a".repeat(513)).is_err());
    assert!(Regex::new(&format!("{}a{}", "(".repeat(70), ")".repeat(70))).is_err());
    // A `{` that is not a repeat is a literal.
    assert_eq!(found("a{x}", "a{x} a"), vec!["a{x}"]);
}

#[test]
fn a_pattern_that_matches_nothing_is_detected() {
    assert!(Regex::new("a*").unwrap().matches_empty());
    assert!(Regex::new("(x|)").unwrap().matches_empty());
    assert!(!Regex::new("a+").unwrap().matches_empty());
    assert!(!Regex::new(r"\d{3}").unwrap().matches_empty());
}

#[test]
fn time_is_linear_in_the_text_whatever_the_pattern() {
    // A backtracking engine takes exponential time on these.
    let text = format!("{}c", "a".repeat(50_000));
    let start = std::time::Instant::now();
    assert!(spans("(a*)*b", &text).is_empty());
    assert!(spans("(a|aa)+$", &text).is_empty());
    assert!(spans("(a+)+b", &text).is_empty());
    assert!(spans(&format!("{}b", "a?".repeat(100)), &text).is_empty());
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn random_patterns_and_texts_never_panic() {
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    let atoms = [
        "a", "b", ".", "\\d", "\\w", "[a-c]", "[^b]", "(", ")", "|", "*", "+", "?", "{2}", "{1,3}",
        "^", "$", "\\b", "\\", "[", "]", "é", "(?i)",
    ];
    for _ in 0..4000 {
        let pattern: String = (0..1 + next(8)).map(|_| atoms[next(atoms.len())]).collect();
        let text: String = (0..next(20))
            .map(|_| ["a", "b", "é", " ", "1", "\n"][next(6)])
            .collect();
        if let Ok(re) = Regex::new(&pattern) {
            let _ = re.find_all(&text);
            let _ = re.matches_empty();
        }
    }
}

// ---- Findings of the fuzz run of phase 0c (docs/history/34) ----

/// Nested repeats of a body that emits no instruction: the size cap never
/// applied, and the compiler counted 100 to the power of the depth. The
/// first version did not return from this pattern.
#[test]
fn nested_repeats_of_an_empty_body_compile_at_once() {
    let start = std::time::Instant::now();
    for pattern in [
        "(?:(?:(?:(?:(?:){100}){100}){100}){100}){100}",
        "(?:(?:(?:(?:a{0}){100}){100}){100}){100}",
        "((((((((((){100}){100}){100}){100}){100}){100}){100}){100}){100}){100}",
    ] {
        let re = Regex::new(pattern).unwrap();
        // The body matches the empty string, so there is nothing to find.
        assert!(re.matches_empty());
        assert!(re.find_all("abc").is_empty());
    }
    assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
}

#[test]
fn pattern_size_bombs_give_a_clean_error() {
    for pattern in [
        // A repeat count over 100.
        "a{1000}{1000}".to_string(),
        // 100 to the power of 3 instructions.
        "(?:(?:a{100}){100}){100}".to_string(),
        // Nesting over 64 groups deep.
        format!("{}a{}", "(".repeat(100), ")".repeat(100)),
        // A pattern over 512 characters.
        "(".repeat(10_000),
        // Groups 10,000 deep, closed.
        format!("{}a{}", "(".repeat(10_000), ")".repeat(10_000)),
        format!("{}a{}", "(?:".repeat(10_000), ")".repeat(10_000)),
        "a".repeat(513),
        format!("{}a{}", "(?:".repeat(200), ")".repeat(200)),
    ] {
        let start = std::time::Instant::now();
        assert!(
            Regex::new(&pattern).is_err(),
            "{:?}",
            &pattern[..20.min(pattern.len())]
        );
        assert!(start.elapsed().as_secs() < 5);
    }
}

/// `a*b|a` keeps a thread alive to the end of a text of `a`, so every
/// search read the rest of the text again: 10,000 `a` took 38 s in a debug
/// build, and the time grew with the square of the length.
#[test]
fn a_pattern_that_keeps_a_thread_alive_does_not_make_find_all_quadratic() {
    let re = Regex::new("a*b|a").unwrap();
    // A short text is read in full, and the results are as before.
    assert_eq!(re.find_all("aaaa"), vec![(0, 1), (1, 2), (2, 3), (3, 4)]);
    assert_eq!(re.find_all("aab a"), vec![(0, 3), (4, 5)]);
    let text = "a".repeat(100_000);
    let start = std::time::Instant::now();
    let found = re.find_all(&text);
    assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
    // A long text gives the first matches and then stops. Each is right.
    assert!(found.len() > 10);
    for (i, m) in found.iter().enumerate() {
        assert_eq!(*m, (i, i + 1));
    }
}

#[test]
fn nested_stars_match_a_long_text_in_linear_time() {
    let text = "a".repeat(100_000);
    for pattern in ["(((a*)*)*)*", "(((a*)*)*)*b", "(a|a)*b", "(a*)*$"] {
        let re = Regex::new(pattern).unwrap();
        let start = std::time::Instant::now();
        let _ = re.find_all(&text);
        assert!(
            start.elapsed().as_secs() < 20,
            "{pattern}: {:?}",
            start.elapsed()
        );
    }
}
