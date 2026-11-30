use super::json_support::{self, Value};
use super::sql_ddl::{Table, parse_str};

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Each foreign key as `cols -> table(target)`, a missing target column
/// list filled in from the referenced table's primary key.
fn resolved(tables: &[Table], table: &Table) -> Vec<String> {
    let mut out: Vec<String> = table
        .foreign_keys
        .iter()
        .map(|fk| {
            let target = if fk.target.is_empty() {
                tables
                    .iter()
                    .find(|t| t.name.eq_ignore_ascii_case(&fk.table))
                    .map(|t| t.primary_key.clone())
                    .unwrap_or_default()
            } else {
                fk.target.clone()
            };
            format!(
                "{} -> {}({})",
                fk.columns.join(","),
                fk.table,
                target.join(",")
            )
        })
        .collect();
    out.sort();
    out
}

/// One server-written dump against the server's own catalog.
fn check_vector(v: &Value) -> Result<(), String> {
    let sql = v.get("sql").and_then(|x| x.as_str()).ok_or("no sql")?;
    let got = parse_str(sql);
    let want = v
        .get("tables")
        .and_then(|x| x.as_array())
        .ok_or("no tables")?;
    let mut want_names: Vec<String> = want
        .iter()
        .filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(str::to_string))
        .collect();
    let mut got_names: Vec<String> = got.iter().map(|t| t.name.clone()).collect();
    want_names.sort();
    got_names.sort();
    if want_names != got_names {
        return Err(format!("tables: want {want_names:?}, got {got_names:?}"));
    }
    for w in want {
        let name = w.get("name").and_then(|n| n.as_str()).unwrap();
        let t = got.iter().find(|t| t.name == name).unwrap();
        let cols: Vec<String> = t.columns.iter().map(|c| c.name.clone()).collect();
        if cols != strings(w.get("columns")) {
            return Err(format!(
                "{name} columns: want {:?}, got {cols:?}",
                strings(w.get("columns"))
            ));
        }
        if t.primary_key != strings(w.get("pk")) {
            return Err(format!(
                "{name} pk: want {:?}, got {:?}",
                strings(w.get("pk")),
                t.primary_key
            ));
        }
        let mut want_fks: Vec<String> = w
            .get("fks")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .map(|fk| {
                        format!(
                            "{} -> {}({})",
                            strings(fk.get("cols")).join(","),
                            fk.get("table").and_then(|x| x.as_str()).unwrap_or(""),
                            strings(fk.get("target")).join(",")
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        want_fks.sort();
        let got_fks = resolved(&got, t);
        if want_fks != got_fks {
            return Err(format!(
                "{name} foreign keys: want {want_fks:?}, got {got_fks:?}"
            ));
        }
    }
    Ok(())
}

fn run(path: &str, limit: usize) -> (usize, Vec<String>) {
    let text = std::fs::read_to_string(path).unwrap();
    let (mut checked, mut bad) = (0, Vec::new());
    for (n, line) in text.lines().enumerate() {
        let v = json_support::from_str(line).unwrap();
        checked += 1;
        if let Err(e) = check_vector(&v)
            && bad.len() < limit
        {
            let dialect = v.get("dialect").and_then(|x| x.as_str()).unwrap_or("?");
            bad.push(format!("vector {n} ({dialect}): {e}"));
        }
    }
    (checked, bad)
}

fn names(sql: &str) -> Vec<String> {
    parse_str(sql).into_iter().map(|t| t.name).collect()
}

#[test]
fn comments_and_strings_hide_statements() {
    let sql = "CREATE TABLE a (x int); -- CREATE TABLE b (y int);\n\
                   /* CREATE TABLE c (z int); */ # CREATE TABLE e (q int);\n\
                   INSERT INTO a VALUES ('CREATE TABLE d (w int);');\n\
                   /*!40101 SET @x = 1 */;";
    assert_eq!(names(sql), ["a"]);
}

#[test]
fn a_backslash_escapes_unless_strings_are_standard() {
    // MySQL: the backslash keeps the quote inside the string.
    assert_eq!(
        names(
            "INSERT INTO t VALUES ('it\\'s; CREATE TABLE no (id int);'); CREATE TABLE yes (id int);"
        ),
        ["yes"]
    );
    // PostgreSQL with standard strings: a backslash is just a character.
    assert_eq!(
        names(
            "SET standard_conforming_strings = on;\n\
                 INSERT INTO t VALUES ('C:\\'); CREATE TABLE after (id int);"
        ),
        ["after"]
    );
    // ...except in an E'' string.
    assert_eq!(
        names(
            "SET standard_conforming_strings = on;\n\
                 SELECT E'a\\'b; CREATE TABLE no (id int);'; CREATE TABLE yes (id int);"
        ),
        ["yes"]
    );
}

#[test]
fn dollar_quoted_bodies_and_copy_blocks_are_skipped() {
    let sql = "CREATE FUNCTION f() RETURNS void AS $a$ BEGIN CREATE TABLE no1 (i int); \
                   SELECT $$ x; $$; END $a$;\n\
                   COPY public.t (a, b) FROM stdin;\n1\tCREATE TABLE no2 (i int);\n\
                   2\t\\N\n\\.\n\
                   CREATE TABLE public.t (a int, b text);";
    assert_eq!(names(sql), ["t"]);
}

#[test]
fn keys_indexes_and_columns_with_those_names() {
    let t = &parse_str(
        "CREATE TABLE t (key text, index int, `id` int NOT NULL, KEY k1 (id), \
             INDEX (id), UNIQUE KEY u (id), PRIMARY KEY (id), v varchar(20) DEFAULT 'x,y');",
    )[0];
    let cols: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(cols, ["key", "index", "id", "v"]);
    assert_eq!(t.primary_key, ["id"]);
    assert_eq!(t.columns[3].ty, "varchar(20)");
    assert!(t.columns[2].not_null);
}

#[test]
fn alter_table_adds_columns_and_keys() {
    let tables = parse_str(
        "CREATE TABLE a (id int); CREATE TABLE b (id int, a_id int);\n\
             ALTER TABLE ONLY public.b ADD COLUMN extra text, \
               ADD CONSTRAINT fk FOREIGN KEY (a_id) REFERENCES public.a (id) ON DELETE CASCADE;\n\
             ALTER TABLE a ADD PRIMARY KEY (id);\n\
             ALTER TABLE nothere ADD CONSTRAINT x FOREIGN KEY (q) REFERENCES a (id);",
    );
    let b = &tables[1];
    assert_eq!(b.columns.len(), 3);
    assert_eq!(b.foreign_keys.len(), 1);
    assert_eq!(b.foreign_keys[0].table, "a");
    assert_eq!(tables[0].primary_key, ["id"]);
}

#[test]
fn broken_scripts_do_not_panic() {
    for sql in [
        "CREATE TABLE t (a int, b",
        "CREATE TABLE t ((((",
        "CREATE TABLE 'x' (a int)",
        "SELECT 'unterminated",
        "CREATE TABLE t (a int) /* open",
        "COPY t FROM stdin;\nrow",
        "CREATE TABLE t (a int REFERENCES",
        "ALTER TABLE",
        "$a$ never closed",
        "--",
        "-",
    ] {
        let _ = parse_str(sql);
    }
}

/// pg_dump and mysqldump output for random schemas, against the
/// servers' catalogs (`oracles ddl-vectors`, tools/oracles).
#[test]
fn dumps_match_the_servers_catalogs() {
    let (checked, bad) = run(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/ddl_vectors.jsonl"
        ),
        10,
    );
    assert!(checked >= 40, "only {checked} vectors");
    assert!(
        bad.is_empty(),
        "{} of {checked} differ:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// The same, on a file named by `SNIFF_DDL_VECTORS` (a larger run).
#[test]
#[ignore]
fn dumps_match_the_servers_catalogs_on_a_corpus() {
    let path = std::env::var("SNIFF_DDL_VECTORS").expect("set SNIFF_DDL_VECTORS");
    let (checked, bad) = run(&path, 20);
    assert!(
        bad.is_empty(),
        "{} of {checked} differ:\n{}",
        bad.len(),
        bad.join("\n")
    );
}
