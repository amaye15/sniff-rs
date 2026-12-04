//! Independent checks and generators for sniff-rs. See README.md.

mod address_vectors;
mod agent_files_check;
mod audio_check;
mod audio_fixtures;
mod cjk_check;
mod cjk_vectors;
mod code_access_vectors;
mod code_ts_vectors;
mod code_vectors;
mod columns_check;
mod common;
mod ddl_vectors;
mod derived_check;
mod doc_text_check;
mod eml_check;
mod export_formats_check;
mod exports_check;
mod formula_refs_check;
mod geotime_check;
mod geotime_fixtures;
mod git_check;
mod gitignore_check;
mod image_fixtures;
mod images_check;
mod incremental_check;
mod live_db_check;
mod mcp_check;
mod msg_check;
mod msg_fixtures;
mod people_check;
mod people_vectors;
mod pyjson;
mod pyrandom;
mod queries_check;
mod regex_vectors;
mod renames_check;
mod sniff;
mod sql_vectors;
mod unlinked_check;
mod uses_column_check;
mod versions_check;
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
    (
        "renames-check",
        renames_check::run,
        "[--seeds N]   same_column links of planted renames (graph --columns)",
    ),
    (
        "versions-check",
        versions_check::run,
        "[--folders N]   version_of links of scripted file series",
    ),
    (
        "unlinked-check",
        unlinked_check::run,
        "[--folders N]   graph --unlinked-report against the links of graph.json",
    ),
    (
        "cjk-check",
        cjk_check::run,
        "[--docs N] [--baseline BIN]   similar_to in Chinese, Japanese, Korean and Thai",
    ),
    (
        "columns-check",
        columns_check::run,
        "[--seeds N]   graph --columns against the csv crate and a type inference",
    ),
    (
        "uses-column-check",
        uses_column_check::run,
        "[--seeds N]   uses_column links against sqlparser",
    ),
    (
        "derived-check",
        derived_check::run,
        "[--folders N]   derived_from links against sqlparser and the Ruff parser",
    ),
    (
        "git-check",
        git_check::run,
        "[--repos N]   graph --git against scripted repositories (needs git)",
    ),
    (
        "eml-check",
        eml_check::run,
        "[--seeds N]   a .eml file reads like the same message in an mbox (mail-parser)",
    ),
    (
        "msg-check",
        msg_check::run,
        "[FILE.msg...]   Outlook .msg files against msg_parser",
    ),
    (
        "people-check",
        people_check::run,
        "[--seeds N]   graph --people against a union-find over mail-parser and ical",
    ),
    (
        "exports-check",
        exports_check::run,
        "[--folders N]   exported_from links between CSV files and SQLite tables (rusqlite, csv)",
    ),
    (
        "formula-refs-check",
        formula_refs_check::run,
        "[--books N]   sheet references of formulas (rust_xlsxwriter, calamine, formualizer-parse)",
    ),
    (
        "queries-check",
        queries_check::run,
        "[--queries N]   search, neighbors, subgraph, communities (FTS5, petgraph, jsonschema)",
    ),
    (
        "export-formats-check",
        export_formats_check::run,
        "[--writer PATH] [--fuzz N]   SQLite, GEXF, JSON-LD and Mermaid exports (rusqlite, roxmltree, oxjsonld, merman-core)",
    ),
    (
        "geotime-check",
        geotime_check::run,
        "[--example PATH] [--n N]   places and days of files (little_exif, lopdf, rust_xlsxwriter, rust_decimal)",
    ),
    (
        "images-check",
        images_check::run,
        "[--example PATH] [--png N] [--jpeg N] [--groups N]   PNG planes, JPEG block means, looks_like (png, zune-jpeg, image_hasher)",
    ),
    (
        "audio-check",
        audio_check::run,
        "[--example PATH] [--files N]   audio tags against lofty",
    ),
    (
        "doc-text-check",
        doc_text_check::run,
        "[--docs N] [--soffice PATH]   document text against LibreOffice (needs soffice)",
    ),
    (
        "live-db-check",
        live_db_check::run,
        "[--seeds N] [--pg-host H] [--pg-port N] [--my-port N]   graph --db against server catalogs (needs servers)",
    ),
    (
        "mcp-check",
        mcp_check::run,
        "[DIR...]   sniff-rs mcp against rmcp (the official MCP SDK), jsonschema and the CLI",
    ),
    (
        "agent-files",
        agent_files_check::run,
        "[--seeds N] [--seed S] [PATH...]   sniff-rs agent init|install against serde_json, toml, serde_yaml_ng, pulldown-cmark",
    ),
    (
        "gitignore-check",
        gitignore_check::run,
        "[--trees N] [--patterns N] [--seed S] [DIR...]   the graph walk's ignore rules against git and the ignore crate (needs git)",
    ),
    (
        "incremental-check",
        incremental_check::run,
        "[--trees N] [--steps N] [--seed S] [DIR...]   the graph cache against runs with --no-cache, and its cache line",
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
