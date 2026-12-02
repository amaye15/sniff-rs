//! `renames-check`: `same_column` links of `sniff-rs graph --columns` on
//! planted renames.
//!
//!   oracles renames-check [--bin PATH] [--seeds N]
//!
//! Each seed writes parent tables with a unique code column and child tables
//! whose column of a different name holds codes drawn from one parent (a
//! foreign key under another name), plus columns of unrelated words. The
//! graph must link exactly the planted pairs of column nodes with
//! `same_column`, and nothing else.
//!
//! No independent library is involved: the generator plants the answer, so
//! the expected links are written by hand from the plan, as the old script
//! did. The draws follow Python's `random.Random(seed)`, so seed N plants the
//! same tables as the old script did.

use std::collections::BTreeSet;

use crate::common::{graph_to_dir, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const NAMES: [&str; 12] = [
    "sku_code",
    "product_ref",
    "store_code",
    "outlet_ref",
    "vendor_code",
    "supplier_ref",
    "route_code",
    "lane_ref",
    "asset_code",
    "device_ref",
    "badge_code",
    "member_ref",
];

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["seeds"])?;
    let seeds = opts.num("seeds", 20)?;
    let scratch = Scratch::new("renames")?;
    let (mut bad, mut planted_total) = (0, 0);
    for seed in 1..=seeds as u32 {
        let mut rng = PyRandom::new(seed);
        let mut pool: Vec<&str> = NAMES.to_vec();
        rng.shuffle(&mut pool);
        let folder = scratch.0.join(format!("in{seed}"));
        let mut planted: BTreeSet<(String, String)> = BTreeSet::new();
        let pairs = rng.randint(1, 3);
        for p in 0..pairs {
            let key = pool.pop().ok_or("the name pool is empty")?;
            let fk = pool.pop().ok_or("the name pool is empty")?;
            let count = rng.randint(24, 40);
            let prefix = key[..2].to_uppercase();
            let mut codes: Vec<String> = (0..count)
                .map(|_| format!("{prefix}{:06x}", rng.randrange(16usize.pow(6))))
                .collect();
            codes.sort();
            codes.dedup();
            let mut parent = format!("{key},label{p}\n");
            for c in &codes {
                let colour = rng.choice(&["red", "green", "blue"]);
                parent.push_str(&format!("{c},{colour}\n"));
            }
            write(&folder.join(format!("parent{p}.csv")), parent)?;
            let mut child = format!("line{p},{fk},qty{p}\n");
            for i in 0..rng.randint(40, 60) {
                let code = rng.choice(&codes).clone();
                let qty = rng.randint(1, 9);
                child.push_str(&format!("{i},{code},{qty}\n"));
            }
            write(&folder.join(format!("child{p}.csv")), child)?;
            planted.insert(pair(key, fk));
        }
        if opts.broken && seed == 1 {
            // A pair that nobody planted: the check must say it is missing.
            planted.insert(pair("sku_code", "no_such_column"));
        }
        let out = scratch.0.join(format!("out{seed}"));
        let graph = match graph_to_dir(&opts.bin, &folder, &out, &["--columns"]) {
            Ok(g) => g,
            Err(e) => {
                println!("{seed} failed {e}");
                bad += 1;
                continue;
            }
        };
        let got: BTreeSet<(String, String)> = items(&graph, "links")
            .iter()
            .filter(|l| text(l, "relation") == "same_column")
            .map(|l| {
                pair(
                    text(l, "source").trim_start_matches("column:"),
                    text(l, "target").trim_start_matches("column:"),
                )
            })
            .collect();
        planted_total += planted.len();
        if got != planted {
            bad += 1;
            println!(
                "seed {seed}: missing {:?} extra {:?}",
                planted.difference(&got).collect::<Vec<_>>(),
                got.difference(&planted).collect::<Vec<_>>()
            );
        } else {
            println!("seed {seed}: ok ({} renames)", planted.len());
        }
    }
    println!("planted {planted_total}");
    verdict(bad, "seed(s) differ")
}

/// An unordered pair, as an ordered one.
fn pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.to_string(), b.to_string())
    } else {
        (b.to_string(), a.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_is_the_same_in_either_order() {
        assert_eq!(pair("b", "a"), pair("a", "b"));
        assert_eq!(pair("a", "b"), ("a".to_string(), "b".to_string()));
    }

    #[test]
    fn the_seeds_plant_the_same_number_of_renames_as_the_old_script_did() {
        // `random.Random(seed)`: the number of planted pairs is the first
        // draw after the shuffle of the 12 names: `randint(1, 3)`.
        let planted: usize = (1..=25u32)
            .map(|seed| {
                let mut rng = PyRandom::new(seed);
                let mut pool: Vec<&str> = NAMES.to_vec();
                rng.shuffle(&mut pool);
                rng.randint(1, 3)
            })
            .sum();
        // The history of phase 5 says: "plants 49 foreign keys".
        assert_eq!(planted, 49);
    }
}
