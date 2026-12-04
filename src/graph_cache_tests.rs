//! The per-file cache of the graph (`knowledge_graph::CacheContext`): a
//! cached run gives the files that a run with no cache gives, after any
//! change, and reads only what it must.

use super::*;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("sniff-rs-cache-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("in")).unwrap();
        fs::create_dir_all(dir.join("cache")).unwrap();
        Scratch(dir)
    }

    fn input(&self) -> PathBuf {
        self.0.join("in")
    }

    fn put(&self, rel: &str, text: &str) {
        let p = self.input().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        bump(&p);
    }

    /// A cached run and a run with no cache: the files must be the same.
    /// Returns the cache's counts.
    fn check(&self) -> CacheStats {
        let (_, cached, stats) =
            collect_with_stats(&self.input(), &options(Some(self.0.join("cache")))).unwrap();
        let (_, cold, _) = collect_with_stats(&self.input(), &options(None)).unwrap();
        assert_eq!(cached.len(), cold.len());
        for (a, b) in cached.iter().zip(&cold) {
            assert_eq!(
                file_to_json(a).to_string(),
                file_to_json(b).to_string(),
                "{}",
                a.rel
            );
        }
        stats
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A new modified time for each write, a second apart, so a change is
/// always seen.
fn bump(path: &Path) {
    static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = CLOCK.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000 + n);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn options(cache_dir: Option<PathBuf>) -> CollectOptions {
    CollectOptions {
        samples: 3,
        include: Vec::new(),
        exclude: Vec::new(),
        progress: false,
        jobs: Some(2),
        cache_dir,
        patterns: Vec::new(),
        patterns_fingerprint: 0,
        people: false,
        git: false,
        databases: Vec::new(),
        geo_cell: None,
        timeline: false,
        ignore: false,
    }
}

fn counts(s: CacheStats) -> (usize, usize, usize) {
    (s.reused, s.rescanned, s.read)
}

/// One file whose cache entry the fuzz test (`fuzz_tests.rs`) damages.
pub(crate) struct FuzzTarget {
    dir: Scratch,
    entry: PathBuf,
    /// The file as a run with no cache reads it.
    cold: String,
    /// A good entry, and entries with a good checksum that the reader
    /// must still refuse.
    pub(crate) seeds: Vec<Vec<u8>>,
}

/// An entry with a good checksum line over `body`.
fn with_checksum(body: &str) -> Vec<u8> {
    let mut v = format!("{:016x}\n", fnv64_extend(FNV_OFFSET, body.as_bytes())).into_bytes();
    v.extend_from_slice(body.as_bytes());
    v
}

/// Whether `bytes` have a good checksum line (so a reader may take them
/// for an entry that sniff-rs wrote).
pub(crate) fn checksum_ok(bytes: &[u8]) -> bool {
    let Some(nl) = bytes.iter().position(|&b| b == b'\n') else {
        return false;
    };
    std::str::from_utf8(&bytes[..nl])
        .ok()
        .filter(|h| h.len() == 16)
        .and_then(|h| u64::from_str_radix(h, 16).ok())
        == Some(fnv64_extend(FNV_OFFSET, &bytes[nl + 1..]))
}

impl FuzzTarget {
    pub(crate) fn new() -> FuzzTarget {
        let dir = Scratch::new("fuzz");
        dir.put(
            "a.csv",
            "id,ref,note\n1,a.csv,see Plan 3.md\n2,sub/a.csv,e.g. x.y\n",
        );
        let cold = {
            let (_, files, _) = collect_with_stats(&dir.input(), &options(None)).unwrap();
            file_to_json(&files[0]).to_string()
        };
        assert_eq!(counts(dir.check()), (0, 0, 1));
        let entry = dir.0.join("cache").join(cache_entry_name("a.csv"));
        let good = fs::read(&entry).unwrap();
        let body = String::from_utf8(good[17..].to_vec()).unwrap();
        let mut seeds = vec![good.clone()];
        for (from, to) in [
            (
                format!("\"format\":{CACHE_FORMAT}"),
                format!("\"format\":{}", CACHE_FORMAT + 1),
            ),
            (
                "\"row_count\":2".to_string(),
                "\"row_count\":18446744073709551616".to_string(),
            ),
            (
                "\"words\":[".to_string(),
                "\"words\":[\"ffffffffffffffff\",".to_string(),
            ),
            (
                "\"side\":[]".to_string(),
                "\"side\":[[\"x\",1]]".to_string(),
            ),
            ("\"names\":[".to_string(), "\"names\":[\"zz\",".to_string()),
            (
                "\"kind\":\"data\"".to_string(),
                "\"kind\":\"other\"".to_string(),
            ),
        ] {
            let changed = body.replacen(&from, &to, 1);
            assert_ne!(changed, body, "{from}");
            seeds.push(with_checksum(&changed));
        }
        // Words past the cap.
        let many: Vec<String> = (0..=content_scan::MAX_LOGGED_WORDS as u64)
            .map(|i| format!("\"{i:016x}\""))
            .collect();
        let words_at = body.find("\"words\":[").unwrap() + "\"words\":[".len();
        let words_end = words_at + body[words_at..].find(']').unwrap();
        let mut long = body.clone();
        long.replace_range(words_at..words_end, &many.join(","));
        seeds.push(with_checksum(&long));
        FuzzTarget {
            dir,
            entry,
            cold,
            seeds,
        }
    }

    /// Writes `bytes` as the entry and reads the file through the cache.
    /// True when the file is what a run with no cache reads.
    pub(crate) fn run(&self, bytes: &[u8]) -> bool {
        fs::write(&self.entry, bytes).unwrap();
        let (_, files, _) =
            collect_with_stats(&self.dir.input(), &options(Some(self.dir.0.join("cache"))))
                .unwrap();
        files.len() == 1 && file_to_json(&files[0]).to_string() == self.cold
    }
}

#[test]
fn every_fuzz_seed_but_the_good_one_is_refused() {
    let t = FuzzTarget::new();
    for (i, seed) in t.seeds.iter().enumerate() {
        assert!(checksum_ok(seed), "seed {i}");
        assert!(t.run(seed), "seed {i}");
        let entry = fs::read(&t.entry).unwrap();
        // A refused entry is read again and written back good.
        assert_eq!(entry, t.seeds[0], "seed {i}");
    }
}

#[test]
fn a_new_name_scans_again_only_the_files_whose_words_hold_it() {
    let s = Scratch::new("new-name");
    s.put("a.txt", "see Later.csv, and Plan 3.md.\n");
    s.put("b.txt", "nothing to see here\n");
    s.put("c.csv", "id,ref\n1,sub/later.csv\n");
    assert_eq!(counts(s.check()), (0, 0, 3));
    assert_eq!(counts(s.check()), (3, 0, 0));
    s.put("other.csv", "id\n1\n");
    assert_eq!(counts(s.check()), (3, 0, 1));
    // a.txt and c.csv hold the word later.csv.
    s.put("sub/later.csv", "id\n2\n");
    assert_eq!(counts(s.check()), (2, 2, 1));
    // A multi-word name is looked up by its last word, 3.md.
    s.put("week 3.md", "x\n");
    assert_eq!(counts(s.check()), (4, 1, 1));
    s.put("plan 3.md", "y\n");
    assert_eq!(counts(s.check()), (5, 1, 1));
}

#[test]
fn a_removed_name_drops_its_references_without_a_scan() {
    let s = Scratch::new("removed");
    s.put("a.txt", "see b.csv and c.csv\n");
    s.put("b.csv", "id\n1\n");
    s.put("c.csv", "id\n2\n");
    assert_eq!(counts(s.check()), (0, 0, 3));
    fs::remove_file(s.input().join("b.csv")).unwrap();
    assert_eq!(counts(s.check()), (2, 0, 0));
    // Back again: the entry was made with b.csv, so it holds the
    // reference still.
    s.put("b.csv", "id\n3\n");
    assert_eq!(counts(s.check()), (2, 0, 1));
}

#[test]
fn a_full_reference_list_that_loses_a_name_is_scanned_again() {
    let s = Scratch::new("full");
    let n = content_scan::MAX_REFS + 20;
    let mut text = String::new();
    for i in 0..n {
        text.push_str(&format!("f{i:03}.csv "));
        s.put(&format!("f{i:03}.csv"), &format!("id\n{i}\n"));
    }
    s.put("a.txt", &text);
    assert_eq!(counts(s.check()), (0, 0, n + 1));
    // A name past the end of the full list: nothing to do.
    fs::remove_file(s.input().join(format!("f{:03}.csv", n - 1))).unwrap();
    assert_eq!(counts(s.check()), (n, 0, 0));
    // A name in the full list: a new scan finds one more.
    fs::remove_file(s.input().join("f000.csv")).unwrap();
    assert_eq!(counts(s.check()), (n - 2, 1, 0));
}

#[test]
fn a_saturated_entry_is_scanned_again_when_any_name_changes() {
    let s = Scratch::new("saturated");
    let mut text = String::new();
    for i in 0..content_scan::MAX_LOGGED_WORDS + 10 {
        text.push_str(&format!("w{i}.x\n"));
    }
    s.put("big.txt", &text);
    assert_eq!(counts(s.check()), (0, 0, 1));
    assert_eq!(counts(s.check()), (1, 0, 0));
    s.put("unrelated.csv", "id\n1\n");
    assert_eq!(counts(s.check()), (0, 1, 1));
    fs::remove_file(s.input().join("unrelated.csv")).unwrap();
    assert_eq!(counts(s.check()), (0, 1, 0));
}

#[test]
fn a_content_hash_is_added_without_a_read() {
    let s = Scratch::new("hash");
    s.put("a.csv", "id\n1\n");
    s.put("b.txt", "hello world\n");
    assert_eq!(counts(s.check()), (0, 0, 2));
    // Same size as a.csv: a.csv needs a hash now.
    s.put("c.csv", "id\n2\n");
    assert_eq!(counts(s.check()), (2, 0, 1));
    assert_eq!(counts(s.check()), (3, 0, 0));
    // c.csv grows: a.csv has a hash in its entry and none in the graph.
    s.put("c.csv", "id\n22\n");
    assert_eq!(counts(s.check()), (2, 0, 1));
}

#[test]
fn a_damaged_entry_is_read_again() {
    let s = Scratch::new("damaged");
    s.put("a.txt", "see b.csv\n");
    s.put("b.csv", "id\n1\n");
    assert_eq!(counts(s.check()), (0, 0, 2));
    let entry = s.0.join("cache").join(cache_entry_name("a.txt"));
    let good = fs::read(&entry).unwrap();
    let mut damaged: Vec<Vec<u8>> = Vec::new();
    let mut flipped = good.clone();
    let at = good.len() / 2;
    flipped[at] ^= 0x20;
    damaged.push(flipped);
    damaged.push(good[..good.len() - 7].to_vec());
    damaged.push(good[17..].to_vec());
    damaged.push(Vec::new());
    // A good checksum over a key of another format.
    let body = String::from_utf8(good[17..].to_vec()).unwrap();
    let other = body.replacen(
        &format!("\"format\":{CACHE_FORMAT}"),
        &format!("\"format\":{}", CACHE_FORMAT - 1),
        1,
    );
    assert_ne!(other, body);
    let mut v = format!("{:016x}\n", fnv64_extend(FNV_OFFSET, other.as_bytes())).into_bytes();
    v.extend_from_slice(other.as_bytes());
    damaged.push(v);
    for bytes in damaged {
        fs::write(&entry, &bytes).unwrap();
        assert_eq!(counts(s.check()), (1, 0, 1));
        // The read wrote a good entry back.
        assert_eq!(fs::read(&entry).unwrap(), good);
    }
}

#[test]
fn the_scan_record_reads_back_and_tells_added_from_removed() {
    let known = |names: &[&str]| NameIndex::new(&KnownFiles::new(names.iter().copied()));
    let at_scan = known(&["a.csv", "b.csv", "plan 3.md", "zzz.txt"]);
    let log = content_scan::WordLog {
        hashes: ["a.csv", "b.csv", "3.md", "nothing.here"]
            .iter()
            .map(|w| content_scan::word_hash(w))
            .collect(),
        saturated: false,
    };
    let rec = ScanRecord::new(log, &at_scan);
    assert_eq!(rec.names, ["a.csv", "b.csv", "plan 3.md"]);
    assert_eq!(ScanRecord::from_json(&rec.to_json()), Some(rec.clone()));
    assert_eq!(rec.check(&at_scan), NameCheck::Same);
    // A name the text does not hold: no difference.
    assert_eq!(
        rec.check(&known(&["a.csv", "b.csv", "plan 3.md"])),
        NameCheck::Same
    );
    assert_eq!(
        rec.check(&known(&["a.csv", "plan 3.md", "new.csv"])),
        NameCheck::Removed
    );
    assert_eq!(
        rec.check(&known(&["a.csv", "b.csv", "plan 3.md", "nothing.here"])),
        NameCheck::Changed
    );
    assert_eq!(
        rec.check(&known(&["a.csv", "b.csv", "week 3.md", "plan 3.md"])),
        NameCheck::Changed
    );
    let full = ScanRecord::new(
        content_scan::WordLog {
            hashes: HashSet::new(),
            saturated: true,
        },
        &at_scan,
    );
    assert_eq!(full.words, None);
    assert_eq!(full.check(&at_scan), NameCheck::Same);
    assert_eq!(full.check(&known(&["a.csv"])), NameCheck::Changed);
    // Words out of order: not trusted.
    let mut v = rec.to_json();
    if let JsonValue::Object(o) = &mut v {
        o.insert(
            "words".to_string(),
            JsonValue::Array(vec![
                JsonValue::from("00000000000000ff"),
                JsonValue::from("0000000000000001"),
            ]),
        );
    }
    assert_eq!(ScanRecord::from_json(&v), None);
}

#[cfg(feature = "sqlite")]
#[test]
fn a_new_write_ahead_log_reads_its_database_again() {
    let s = Scratch::new("wal");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let db = s.input().join("log.db");
    fs::copy(fixtures.join("edge_sqlite_wal_logonly.db"), &db).unwrap();
    bump(&db);
    assert_eq!(counts(s.check()), (0, 0, 1));
    let wal = s.input().join("log.db-wal");
    fs::copy(fixtures.join("edge_sqlite_wal_logonly.db-wal"), &wal).unwrap();
    bump(&wal);
    // The database reads again (the log is a side file of it); the log is
    // a file of its own too.
    assert_eq!(counts(s.check()), (0, 0, 2));
    assert_eq!(counts(s.check()), (2, 0, 0));
    // A changed log reads the database again.
    bump(&wal);
    assert_eq!(counts(s.check()), (0, 0, 2));
}

#[cfg(feature = "dbase")]
#[test]
fn a_memo_file_that_comes_or_goes_reads_its_table_again() {
    let s = Scratch::new("memo");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let dbf = s.input().join("t.dbf");
    fs::copy(fixtures.join("edge_dbase_memo_db3.dbf"), &dbf).unwrap();
    bump(&dbf);
    assert_eq!(counts(s.check()), (0, 0, 1));
    let memo = s.input().join("t.dbt");
    fs::copy(fixtures.join("edge_dbase_memo_db3.dbt"), &memo).unwrap();
    bump(&memo);
    assert_eq!(counts(s.check()), (0, 0, 2));
    fs::remove_file(&memo).unwrap();
    assert_eq!(counts(s.check()), (0, 0, 1));
}

#[cfg(feature = "delta")]
#[test]
fn a_change_inside_a_lakehouse_table_reads_the_table_again() {
    let s = Scratch::new("delta");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let table = s.input().join("tbl");
    let src = fixtures.join("edge_delta_table");
    let mut files = Vec::new();
    collect_files_sorted(&src, &src, &mut files, &[]).unwrap();
    for f in &files {
        let to = table.join(f.strip_prefix(&src).unwrap());
        fs::create_dir_all(to.parent().unwrap()).unwrap();
        fs::copy(f, &to).unwrap();
    }
    s.put("note.txt", "hello\n");
    assert_eq!(counts(s.check()), (0, 0, 2));
    assert_eq!(counts(s.check()), (2, 0, 0));
    // A file two folders down: the time of the table folder stays.
    let part = files
        .iter()
        .find(|f| f.to_string_lossy().contains("category=b"))
        .unwrap();
    fs::remove_file(table.join(part.strip_prefix(&src).unwrap())).unwrap();
    assert_eq!(counts(s.check()), (1, 0, 1));
}

#[test]
fn temporary_files_of_a_stopped_run_are_removed() {
    let s = Scratch::new("stale");
    let dir = s.0.join("out");
    fs::create_dir_all(&dir).unwrap();
    let own = dir.join(format!(".sniff-rs-tmp-{}-graph.json", std::process::id()));
    let fresh = dir.join(".sniff-rs-tmp-1-graph.json");
    let old = dir.join(".sniff-rs-tmp-2-GRAPH_REPORT.md");
    let other = dir.join(".sniff-rs-tmp-x-graph.json");
    for p in [&own, &fresh, &old, &other] {
        fs::write(p, "partial").unwrap();
    }
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    remove_stale_temp_files(&dir);
    assert!(!own.exists() && !old.exists());
    // Another run may write it now; not the pattern.
    assert!(fresh.exists() && other.exists());
    write_atomically(&dir.join("graph.json"), |out| {
        use std::io::Write;
        out.write_all(b"{}")
    })
    .unwrap();
    assert_eq!(fs::read(dir.join("graph.json")).unwrap(), b"{}");
    assert!(!own.exists());
    // A failed write leaves the old file and no temporary file.
    let err = write_atomically(&dir.join("graph.json"), |_| {
        Err(std::io::Error::other("stop"))
    });
    assert!(err.is_err());
    assert_eq!(fs::read(dir.join("graph.json")).unwrap(), b"{}");
    assert!(!own.exists());
}
