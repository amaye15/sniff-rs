//! Independent checks and generators for sniff-rs. See README.md.

mod address_vectors;
mod audio_fixtures;
mod cjk_vectors;
mod code_access_vectors;
mod code_ts_vectors;
mod code_vectors;
mod ddl_vectors;
mod geotime_fixtures;
mod image_fixtures;
mod msg_fixtures;
mod people_vectors;
mod pyjson;
mod pyrandom;
mod regex_vectors;
mod sniff;
mod sql_vectors;
mod walk;

use std::process::ExitCode;

type Runner = fn(&[String]) -> Result<(), String>;

/// Every check: its name, its function and what it does.
const CHECKS: &[(&str, Runner, &str)] = &[
    (
        "regex-vectors",
        regex_vectors::run,
        "generate | compare   tests/fixtures/regex_vectors.jsonl (regex crate)",
    ),
    (
        "address-vectors",
        address_vectors::run,
        "generate | compare   tests/fixtures/address_vectors.jsonl (mail-parser)",
    ),
    (
        "cjk-vectors",
        cjk_vectors::run,
        "generate | compare   tests/fixtures/cjk_bigram_vectors.jsonl (unicode_names2)",
    ),
    (
        "ddl-vectors",
        ddl_vectors::run,
        "generate | compare   tests/fixtures/ddl_vectors.jsonl (needs PostgreSQL and MySQL servers)",
    ),
    (
        "audio-fixtures",
        audio_fixtures::run,
        "generate | compare   tests/fixtures/edge_graph_audio/ (lofty, symphonia, ogg)",
    ),
    (
        "geotime-fixtures",
        geotime_fixtures::run,
        "generate | compare   tests/fixtures/edge_graph_geotime/ (little_exif, lopdf, mail-builder)",
    ),
    (
        "image-fixtures",
        image_fixtures::run,
        "generate | compare   tests/fixtures/edge_graph_images/ (image, jpeg-encoder, png, image_hasher)",
    ),
    (
        "msg-fixtures",
        msg_fixtures::run,
        "generate | compare   tests/fixtures/edge_msg_*.msg (cfb writer, msg_parser reader)",
    ),
    (
        "people-vectors",
        people_vectors::run,
        "generate | compare   tests/fixtures/people_vectors.jsonl (mail-builder, mail-parser, ical)",
    ),
    (
        "sql-vectors",
        sql_vectors::run,
        "generate | compare   tests/fixtures/sql_table_vectors.jsonl (sqlparser)",
    ),
    (
        "code-access-vectors",
        code_access_vectors::run,
        "generate | compare | files   tests/fixtures/code_access_vectors.jsonl (Ruff parser)",
    ),
    (
        "code-vectors",
        code_vectors::run,
        "files OUT DIR...   Python imports of real files (Ruff parser)",
    ),
    (
        "code-ts-vectors",
        code_ts_vectors::run,
        "files OUT DIR...   imports and accesses of JS, Rust, Java, Go files (tree-sitter)",
    ),
];

fn usage() -> String {
    let mut s = String::from("usage: oracles <check> ...\n\nchecks:\n");
    for (name, _, what) in CHECKS {
        s.push_str(&format!("  {name:<22} {what}\n"));
    }
    s
}

fn run(args: &[String]) -> Result<(), String> {
    let Some((check, rest)) = args.split_first() else {
        return Err(usage());
    };
    match CHECKS.iter().find(|(name, _, _)| name == check) {
        Some((_, runner, _)) => runner(rest),
        None => Err(format!("unknown check {check:?}\n{}", usage())),
    }
}

/// Writes lines to a file, each ending in a newline.
fn write_lines(path: &str, lines: &[String]) -> Result<(), String> {
    let mut text = lines.join("\n");
    text.push('\n');
    std::fs::write(path, text).map_err(|e| format!("{path}: {e}"))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    /// A committed vector file, and the function that makes its lines.
    type Vectors = (&'static str, fn() -> Result<Vec<String>, String>);

    const COMMITTED: &[Vectors] = &[
        ("regex_vectors.jsonl", crate::regex_vectors::lines),
        ("address_vectors.jsonl", crate::address_vectors::lines),
        ("cjk_bigram_vectors.jsonl", crate::cjk_vectors::lines),
        ("sql_table_vectors.jsonl", crate::sql_vectors::lines),
        (
            "code_access_vectors.jsonl",
            crate::code_access_vectors::lines,
        ),
        ("people_vectors.jsonl", crate::people_vectors::lines),
    ];

    /// Each committed vector file is exactly what its generator writes. A
    /// change in a generator, in a library that it uses, or in the file shows
    /// here. To make a file again, run `oracles <check> generate FILE`.
    #[test]
    fn committed_vector_files_are_the_generators_output() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        for (file, lines) in COMMITTED {
            let want = std::fs::read_to_string(dir.join(file)).unwrap();
            let mut got = lines().unwrap().join("\n");
            got.push('\n');
            assert!(got == want, "{file} differs from its generator's output");
        }
    }
}
