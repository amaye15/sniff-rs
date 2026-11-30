//! Makes the synthetic inputs behind the scale numbers in
//! `docs/history/31-connect-everything-roadmap.md` ("Phase 10"). It replaces
//! `tools/gen_scale.py`.
//!
//!   gen_scale files  OUT_DIR N               N small files in 200 folders
//!   gen_scale tables OUT_DIR NFILES PER      NFILES SQLite files of PER tables
//!
//! `files` writes small CSV, JSONL, Markdown and text files in 200 folders.
//! They share 20,000 customer e-mails, so there is about one link in the
//! graph for each mention. `tables` writes SQLite files in which each table
//! has an `id` and three of twelve shared column names, so a few key names
//! belong to thousands of tables.
//!
//! The Python script drew from `random.Random(7)` and `random.Random(11)`.
//! This tool reproduces those generators (see `PyRandom`), so it writes the
//! same files for the same arguments. Then, for example:
//!
//!   sniff-rs graph OUT_DIR OUT_DIR.graph
//!   sniff-rs rank OUT_DIR/db00000.sqlite

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use rand_mt::Mt;

/// Python's `random.Random`: MT19937 seeded with `init_by_array([seed])`,
/// plus the four methods the script used. Each method follows CPython's own
/// algorithm (`random()`, `getrandbits()`, `_randbelow()`, `sample()`,
/// `choices()`), so the same seed gives the same values.
struct PyRandom(Mt);

impl PyRandom {
    fn new(seed: u32) -> Self {
        PyRandom(Mt::new_with_key([seed]))
    }

    /// `random()`: a double in [0, 1) from two 32-bit draws.
    fn random(&mut self) -> f64 {
        let a = u64::from(self.0.next_u32() >> 5);
        let b = u64::from(self.0.next_u32() >> 6);
        (a as f64 * 67_108_864.0 + b as f64) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// `_randbelow(n)` (and so `randrange(n)`): bits drawn from the top of
    /// a 32-bit word, until the value is below `n`.
    fn randbelow(&mut self, n: usize) -> usize {
        assert!(n > 0 && n <= u32::MAX as usize);
        let bits = usize::BITS - n.leading_zeros();
        loop {
            let r = (self.0.next_u32() >> (32 - bits)) as usize;
            if r < n {
                return r;
            }
        }
    }

    /// `sample(population, k)`. Small populations use a shrinking pool;
    /// large ones use a set of chosen indexes. CPython picks by size.
    fn sample<T: Clone>(&mut self, population: &[T], k: usize) -> Vec<T> {
        let n = population.len();
        assert!(k <= n);
        let mut setsize: usize = 21;
        if k > 5 {
            // 4 ** ceil(log(k * 3, 4))
            let mut power = 1;
            while power < k * 3 {
                power *= 4;
            }
            setsize += power;
        }
        let mut result = Vec::with_capacity(k);
        if n <= setsize {
            let mut pool: Vec<T> = population.to_vec();
            for i in 0..k {
                let j = self.randbelow(n - i);
                result.push(pool[j].clone());
                pool[j] = pool[n - i - 1].clone();
            }
        } else {
            let mut selected: Vec<usize> = Vec::with_capacity(k);
            for _ in 0..k {
                let mut j = self.randbelow(n);
                while selected.contains(&j) {
                    j = self.randbelow(n);
                }
                selected.push(j);
                result.push(population[j].clone());
            }
        }
        result
    }

    /// `choices(population, k=k)`: with replacement, no weights.
    fn choices<T: Clone>(&mut self, population: &[T], k: usize) -> Vec<T> {
        let n = population.len() as f64;
        (0..k)
            .map(|_| population[(self.random() * n).floor() as usize].clone())
            .collect()
    }
}

fn make_files(root: &Path, count: usize) -> Result<(), String> {
    let mut rng = PyRandom::new(7);
    let words: Vec<String> = (0..4000).map(|i| format!("w{i}")).collect();
    let customers: Vec<String> = (0..20_000)
        .map(|i| format!("c{i:07}@shop{}.example.com", i % 300))
        .collect();
    const FOLDERS: usize = 200;
    for d in 0..FOLDERS {
        let dir = root.join(format!("d{d:03}"));
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    for i in 0..count {
        let dir = root.join(format!("d{:03}", i % FOLDERS));
        let mut text = String::new();
        let name = match i % 5 {
            0 => {
                text.push_str("order_id,customer_id,amount,note\n");
                for r in 0..30 {
                    let customer = rng.randbelow(20_000);
                    let amount = rng.random() * 100.0;
                    let note = rng.sample(&words, 3).join(" ");
                    let _ = writeln!(text, "{},{customer},{amount:.2},{note}", i * 100 + r);
                }
                format!("orders_{i}.csv")
            }
            1 => {
                text.push_str("customer_id,email,region\n");
                for _ in 0..30 {
                    let c = rng.randbelow(20_000);
                    let _ = writeln!(text, "{c},{},r{}", customers[c], c % 12);
                }
                format!("customers_{i}.csv")
            }
            2 => {
                for r in 0..20 {
                    let user = &customers[rng.randbelow(20_000)];
                    let tags = rng.sample(&words, 2);
                    let _ = writeln!(
                        text,
                        "{{\"id\": {}, \"user\": \"{user}\", \"tags\": [\"{}\", \"{}\"]}}",
                        i * 50 + r,
                        tags[0],
                        tags[1]
                    );
                }
                format!("events_{i}.jsonl")
            }
            3 => {
                text.push_str("# Notes\n");
                text.push_str(&rng.choices(&words, 120).join(" "));
                let _ = writeln!(text, "\nContact {}", customers[rng.randbelow(20_000)]);
                format!("notes_{i}.md")
            }
            _ => {
                text.push_str(&rng.choices(&words, 200).join(" "));
                text.push('\n');
                format!("report_{i}.txt")
            }
        };
        let path = dir.join(name);
        fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

fn make_tables(root: &Path, files: usize, per_file: usize) -> Result<(), String> {
    let mut rng = PyRandom::new(11);
    let columns = [
        "customer_id",
        "order_id",
        "product_id",
        "region",
        "amount",
        "qty",
        "sku",
        "email",
        "created",
        "status",
        "store_id",
        "note",
    ];
    let is_integer = |c: &str| c.ends_with("id") || c == "qty";
    let is_key = |c: &str| c.ends_with("_id") || c == "qty";
    for f in 0..files {
        let path = root.join(format!("db{f:05}.sqlite"));
        let _ = fs::remove_file(&path);
        let mut con =
            rusqlite::Connection::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let tx = con.transaction().map_err(|e| e.to_string())?;
        for t in 0..per_file {
            let mut cs: Vec<&str> = vec!["id"];
            cs.extend(rng.sample(&columns, 3));
            let ddl: Vec<String> = cs
                .iter()
                .map(|c| format!("{c}{}", if is_integer(c) { " integer" } else { " text" }))
                .collect();
            tx.execute_batch(&format!("create table t{f}_{t} ({})", ddl.join(", ")))
                .map_err(|e| e.to_string())?;
            let placeholders = vec!["?"; cs.len()].join(",");
            let mut insert = tx
                .prepare(&format!("insert into t{f}_{t} values ({placeholders})"))
                .map_err(|e| e.to_string())?;
            for i in 0..6 {
                let values: Vec<rusqlite::types::Value> = cs
                    .iter()
                    .map(|c| {
                        if *c == "id" {
                            rusqlite::types::Value::Integer(i)
                        } else if is_key(c) {
                            rusqlite::types::Value::Integer(rng.randbelow(5000) as i64)
                        } else {
                            rusqlite::types::Value::Text(format!("{c}{}", rng.randbelow(5000)))
                        }
                    })
                    .collect();
                insert
                    .execute(rusqlite::params_from_iter(values))
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())?;
        con.close().map_err(|(_, e)| e.to_string())?;
    }
    Ok(())
}

const USAGE: &str = "usage:\n  gen_scale files  OUT_DIR N\n  gen_scale tables OUT_DIR NFILES PER";

fn run(args: &[String]) -> Result<(), String> {
    let number = |s: &String| s.parse::<usize>().map_err(|_| format!("not a number: {s}"));
    match args {
        [mode, out, n] if mode == "files" => {
            fs::create_dir_all(out).map_err(|e| format!("{out}: {e}"))?;
            make_files(Path::new(out), number(n)?)
        }
        [mode, out, files, per] if mode == "tables" => {
            fs::create_dir_all(out).map_err(|e| format!("{out}: {e}"))?;
            make_tables(Path::new(out), number(files)?, number(per)?)
        }
        _ => Err(USAGE.to_string()),
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Known values of Python's `random.seed(42)` then `random.random()`.
    #[test]
    fn random_matches_python_seed_42() {
        let mut rng = PyRandom::new(42);
        let got: Vec<f64> = (0..5).map(|_| rng.random()).collect();
        assert_eq!(
            got,
            [
                0.6394267984578837,
                0.025010755222666936,
                0.27502931836911926,
                0.22321073814882275,
                0.7364712141640124
            ]
        );
    }

    /// Known first values for seeds 0 and 1.
    #[test]
    fn random_matches_python_seeds_0_and_1() {
        assert_eq!(PyRandom::new(0).random(), 0.8444218515250481);
        assert_eq!(PyRandom::new(1).random(), 0.13436424411240122);
    }

    /// `random.seed(42); [random.randint(1, 100) for _ in range(10)]`.
    #[test]
    fn randbelow_matches_python_seed_42() {
        let mut rng = PyRandom::new(42);
        let got: Vec<usize> = (0..10).map(|_| 1 + rng.randbelow(100)).collect();
        assert_eq!(got, [82, 15, 4, 95, 36, 32, 29, 18, 95, 14]);
    }

    /// `random.seed(42); random.sample(range(100), 3)` takes the set path;
    /// `random.sample(range(10), 3)` takes the pool path.
    #[test]
    fn sample_matches_python_on_both_paths() {
        let big: Vec<usize> = (0..100).collect();
        assert_eq!(PyRandom::new(42).sample(&big, 3), [81, 14, 3]);
        let small: Vec<usize> = (0..10).collect();
        assert_eq!(PyRandom::new(42).sample(&small, 3), [1, 0, 4]);
    }

    /// `random.seed(42); random.choices(range(10), k=3)`: each pick is
    /// `floor(random() * 10)` of the first three values above.
    #[test]
    fn choices_use_one_random_per_pick() {
        let population: Vec<usize> = (0..10).collect();
        assert_eq!(PyRandom::new(42).choices(&population, 3), [6, 0, 2]);
    }

    #[test]
    fn files_have_the_documented_shape() {
        let dir = std::env::temp_dir().join(format!("gen-scale-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        make_files(&dir, 10).unwrap();
        let orders = fs::read_to_string(dir.join("d000/orders_0.csv")).unwrap();
        assert_eq!(orders.lines().count(), 31);
        assert!(orders.starts_with("order_id,customer_id,amount,note\n0,"));
        let events = fs::read_to_string(dir.join("d002/events_2.jsonl")).unwrap();
        assert_eq!(events.lines().count(), 20);
        assert!(events.starts_with("{\"id\": 100, \"user\": \"c"));
        let notes = fs::read_to_string(dir.join("d003/notes_3.md")).unwrap();
        assert!(notes.starts_with("# Notes\nw") && notes.contains("\nContact c0"));
        let _ = fs::remove_dir_all(&dir);
    }
}
