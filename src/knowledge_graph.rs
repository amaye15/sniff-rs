use super::code_facts::{self, CodeFacts};
use super::content_scan::{
    self, ColumnContent, CustomPattern, EntityKind, KnownFiles, Normalize, ScanGuard,
    register_custom_kind,
};
use super::people_facts::{self, PersonRef};
use super::*;
use std::collections::BTreeSet;
use std::sync::Arc;

/// Written into every directory this tool generates a graph or vault
/// into: directory walks skip a directory holding it (so a later run
/// never profiles its own `graph.json`), and a re-run may clear it.
pub(crate) const MARKER_FILE: &str = ".sniff-rs-graph";

/// Where per-file results are kept between runs, inside the output
/// directory.
pub(crate) const CACHE_DIR: &str = ".sniff-rs-cache";

/// Directories that are never user content: version-control
/// internals, caches, and editor state.
const SKIP_DIRS: [&str; 7] = [
    ".git",
    ".hg",
    ".ipynb_checkpoints",
    ".obsidian",
    ".svn",
    "__pycache__",
    "node_modules",
];

/// Operating-system clutter files.
const SKIP_FILES: [&str; 5] = [
    ".DS_Store",
    "Thumbs.db",
    "desktop.ini",
    ".sniff-rs.toml",
    ".sniff-rs.json",
];

/// Largest text file scanned for content; anything past this is left
/// unread (and the file's node says so).
const MAX_TEXT_SCAN_BYTES: u64 = 64 * 1024 * 1024;

/// Sample values longer than this are cut when a file is kept for the
/// graph: a long sample (a page of text, a base64 image) is never a
/// join key, and hundreds of files' worth of them is real memory.
const MAX_KEPT_SAMPLE_BYTES: usize = 256;

/// How one input file was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileKind {
    /// Profiled by one of this tool's readers.
    Data,
    /// Not a profiled format, but text: scanned for links only.
    Text,
    /// Neither (an image, a video, an archive): a node with no content.
    Binary,
    /// A recognized format whose reader failed.
    Failed,
}

impl FileKind {
    fn as_str(self) -> &'static str {
        match self {
            FileKind::Data => "data",
            FileKind::Text => "text",
            FileKind::Binary => "binary",
            FileKind::Failed => "failed",
        }
    }
}

/// One input file, read.
pub(crate) struct KgFile {
    pub(crate) rel: String,
    pub(crate) name: String,
    pub(crate) file_type: String,
    pub(crate) kind: FileKind,
    pub(crate) size: u64,
    pub(crate) tables: Vec<(String, Vec<ColumnProfile>)>,
    pub(crate) text: Option<ColumnContent>,
    pub(crate) error: Option<String>,
    /// Columns fixed by the format, not authored: never schema-linked.
    pub(crate) fixed_schema: bool,
    pub(crate) truncated_scan: bool,
    /// A 128-bit hash of the file's bytes, set for files that share a
    /// size with another file (the only ones that can be copies).
    pub(crate) hash: Option<(u64, u64)>,
    /// What the file says about who made it: `author` and
    /// `organization` entries from a PDF's information dictionary or
    /// an office document's properties.
    pub(crate) meta: Vec<(String, String)>,
    /// What source code or SQL says about files and tables: what it
    /// imports, reads and writes.
    pub(crate) code: Option<CodeFacts>,
    /// The people a mailbox, address book or calendar names (only
    /// read with `--people`).
    pub(crate) people: Vec<PersonRef>,
    /// Which sheets of a workbook its formulas reach (other sheets, or
    /// sheets of other workbooks).
    pub(crate) sheet_refs: Vec<doc_text::SheetRef>,
    /// Files that change in the same commits (only with `--git`; not
    /// cached, as it depends on the repository, not on this file):
    /// (other file, commits both are in, this file's, the other's).
    pub(crate) changes_with: Vec<(String, u32, u32, u32)>,
    /// When the file was last modified, in seconds since the epoch
    /// (0 when unknown): the last resort for ordering versions.
    pub(crate) mtime: u64,
    /// A perceptual hash of a PNG or JPEG (`image_hash`): pictures that
    /// differ in a few bits are the same picture, resized or saved again.
    pub(crate) image_hash: Option<u64>,
    /// Coarse places the file is about (grid-cell centres, only with
    /// `--geo`) and the days it is dated (only with `--timeline`).
    pub(crate) places: Vec<String>,
    pub(crate) days: Vec<String>,
}

pub(crate) struct CollectOptions {
    pub(crate) samples: usize,
    pub(crate) include: Vec<String>,
    pub(crate) exclude: Vec<String>,
    pub(crate) progress: bool,
    /// Worker threads reading files; `None` is the machine's
    /// available parallelism.
    pub(crate) jobs: Option<usize>,
    /// Where per-file results are cached between runs; `None` reads
    /// every file every time.
    pub(crate) cache_dir: Option<PathBuf>,
    /// The project's own identifier patterns, matched in every text.
    pub(crate) patterns: Vec<CustomPattern>,
    /// Stands for `patterns` in the cache key.
    pub(crate) patterns_fingerprint: u64,
    /// Read the people mail, contacts and calendars name.
    pub(crate) people: bool,
    /// Read the git history of the folder: who changed each file and
    /// which files change together.
    pub(crate) git: bool,
    /// Running databases to read the schema of (`--db`).
    pub(crate) databases: Vec<String>,
    /// Read where files are about, as grid cells of this many degrees
    /// (`--geo`); `None` reads no places.
    pub(crate) geo_cell: Option<f64>,
    /// Read when files are dated, as days (`--timeline`).
    pub(crate) timeline: bool,
    /// Honour `.gitignore` and `.sniff-rs-ignore` files (off with
    /// `--no-ignore` or `[graph] ignore = false`).
    pub(crate) ignore: bool,
}

/// Formats whose columns are fixed by the format itself rather than
/// authored - linking two files through them would mean "both are
/// PDFs", not that they are related.
fn has_fixed_schema(format: &InputFormat) -> bool {
    matches!(
        format,
        InputFormat::Pdf
            | InputFormat::Ipynb
            | InputFormat::Mbox
            | InputFormat::Vcf
            | InputFormat::Bed
            | InputFormat::Fasta
            | InputFormat::Fastq
            | InputFormat::Arff
            | InputFormat::Sam
            | InputFormat::Gff
            | InputFormat::Vcard
            | InputFormat::Ical
            | InputFormat::Har
            | InputFormat::Syslog
            | InputFormat::Syslog5424
            | InputFormat::CommonLog
            | InputFormat::CombinedLog
    )
}

fn root_cause(e: &Error) -> String {
    let mut cur = e;
    while let Some(next) = cur.source.as_deref() {
        cur = next;
    }
    cur.message.clone()
}

fn skipped_by_name(root: &Path, path: &Path) -> bool {
    if path
        .file_name()
        .is_some_and(|n| SKIP_FILES.iter().any(|s| n == *s))
    {
        return true;
    }
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components().any(|c| {
        let c = c.as_os_str();
        SKIP_DIRS.iter().any(|s| c == *s)
    })
}

/// The files of `input` that the graph reads, in walk (sorted path)
/// order, the root their paths are relative to, and how many files and
/// folders the ignore rules skipped.
fn select_paths(
    input: &Path,
    include: &[String],
    exclude: &[String],
    ignore: bool,
) -> Result<(PathBuf, Vec<PathBuf>, usize)> {
    if input.is_dir() {
        let mut files = Vec::new();
        let mut rules = ignore.then(|| ignore_rules::IgnoreRules::for_input(input));
        walk_files_sorted(input, input, &mut files, exclude, &mut rules)?;
        let files = files
            .into_iter()
            .filter(|p| {
                file_selected(input, p, include, exclude)
                    && !skipped_by_name(input, p)
                    && !looks_like_own_output(p)
            })
            .collect();
        Ok((input.to_path_buf(), files, rules.map_or(0, |r| r.skipped)))
    } else if input.is_file() {
        Ok((
            input.parent().map(Path::to_path_buf).unwrap_or_default(),
            vec![input.to_path_buf()],
            0,
        ))
    } else {
        bail!("{input:?} doesn't exist");
    }
}

/// `sniff-rs graph --list-files`: the relative paths (with `/`) of the
/// files the graph would read, in walk order.
pub(crate) fn list_files(
    input: &Path,
    include: &[String],
    exclude: &[String],
    ignore: bool,
) -> Result<Vec<String>> {
    let (root, paths, _) = select_paths(input, include, exclude, ignore)?;
    Ok(paths.iter().map(|p| display_rel(&root, p)).collect())
}

/// What `graph --watch` compares from one poll to the next: each file
/// the graph reads, by relative path (with `/`), with its size and
/// modified time in nanoseconds. A folder input (a Delta Lake or Iceberg
/// table) has size 0 and a hash of its tree (`tree_fingerprint`).
pub(crate) type WatchListing = BTreeMap<String, (u64, u64)>;

/// The `WatchListing` of `input`, by the walk of `collect`. `skip` is a
/// folder under the input (relative, with `/`) whose files are left out:
/// a cache folder that the builds write.
pub(crate) fn watch_listing(
    input: &Path,
    include: &[String],
    exclude: &[String],
    ignore: bool,
    skip: Option<&str>,
) -> Result<WatchListing> {
    let (root, paths, _) = select_paths(input, include, exclude, ignore)?;
    let mut out = WatchListing::new();
    for p in &paths {
        let rel = display_rel(&root, p);
        if let Some(s) = skip
            && (rel == s || rel.strip_prefix(s).is_some_and(|r| r.starts_with('/')))
        {
            continue;
        }
        let state = match fs::metadata(p) {
            Ok(m) if m.is_dir() => (0, tree_fingerprint(p).unwrap_or(0)),
            Ok(m) => (
                m.len(),
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| {
                        d.as_secs() * 1_000_000_000 + u64::from(d.subsec_nanos())
                    }),
            ),
            // Gone between the walk and now: the next poll sees it.
            Err(_) => (u64::MAX, u64::MAX),
        };
        out.insert(rel, state);
    }
    Ok(out)
}

/// The error for a folder with no file to graph. When the ignore rules
/// skipped files, it says so and names `--no-ignore`.
pub(crate) fn no_files_error(input: &Path, opts: &CollectOptions) -> Error {
    let skipped = if opts.ignore && input.is_dir() {
        select_paths(input, &opts.include, &opts.exclude, true).map_or(0, |(_, _, n)| n)
    } else {
        0
    };
    if skipped > 0 {
        anyhow!(
            "no files found under {input:?}: the .gitignore and .sniff-rs-ignore rules skip {skipped} file(s) and folder(s) there (--no-ignore reads them)"
        )
    } else {
        anyhow!("no files found under {input:?}")
    }
}

/// Every file under `input` (or `input` itself), read for the graph.
/// Returns the input's display name and one `KgFile` per file, in
/// sorted path order.
pub(crate) fn collect(input: &Path, opts: &CollectOptions) -> Result<(String, Vec<KgFile>)> {
    collect_with_stats(input, opts).map(|(name, files, _)| (name, files))
}

/// `collect`, and how the cache served the files.
pub(crate) fn collect_with_stats(
    input: &Path,
    opts: &CollectOptions,
) -> Result<(String, Vec<KgFile>, CacheStats)> {
    let (root, paths, _) = select_paths(input, &opts.include, &opts.exclude, opts.ignore)?;
    let known = Arc::new(
        KnownFiles::new(
            paths
                .iter()
                .filter_map(|p| p.file_name().and_then(|n| n.to_str())),
        )
        .with_patterns(opts.patterns.clone()),
    );
    // A cached result is good for any set of file names: each entry says
    // which names its scan could have found (see `ScanRecord`).
    let names = NameIndex::new(&known);
    // The options that change what one file reads as.
    let options = {
        let mut h = fnv64_extend(FNV_OFFSET, &opts.patterns_fingerprint.to_le_bytes());
        h = fnv64_extend(h, &[u8::from(opts.people)]);
        h = fnv64_extend(h, &opts.geo_cell.map_or(0, f64::to_bits).to_le_bytes());
        fnv64_extend(h, &[u8::from(opts.timeline)])
    };
    let candidates = same_size_paths(&paths);
    let mut out = Vec::with_capacity(paths.len());
    let mut stats = CacheStats::default();
    let cache = CacheContext {
        root: &root,
        opts,
        known: &known,
        names: &names,
        options,
    };
    // Files are read on a pool of worker threads and handed back in
    // path order, so the progress lines and the graph itself are the
    // same at any job count.
    run_batch_jobs(
        &paths,
        opts.jobs,
        true,
        |path| (cache.read(path, candidates.contains(path)), false),
        |i, (file, served)| {
            match served {
                Served::Reused => stats.reused += 1,
                Served::Rescanned => stats.rescanned += 1,
                Served::Read => stats.read += 1,
            }
            if opts.progress {
                let status = match file.kind {
                    FileKind::Data => format!("profiled ({})", file.file_type),
                    FileKind::Text => format!("scanned as text ({})", file.file_type),
                    FileKind::Binary => "no readable content (node only)".to_string(),
                    FileKind::Failed => format!(
                        "failed ({})",
                        file.error.as_deref().unwrap_or("unknown error")
                    ),
                };
                eprintln!("{}: {status}", paths[i].display());
            }
            out.push(file);
            Ok(())
        },
    )?;
    if let Some(dir) = &opts.cache_dir {
        let keep: HashSet<String> = paths
            .iter()
            .map(|p| cache_entry_name(&display_rel(&root, p)))
            .collect();
        prune_cache(dir, &keep);
    }
    if opts.git {
        attach_git_history(input, &mut out)?;
    }
    for spec in &opts.databases {
        let (label, tables) = live_db::read(spec)?;
        out.push(database_file(label, &tables));
    }
    let name = input
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| input.display().to_string());
    Ok((name, out, stats))
}

/// A running database as a file of tables: it has no bytes of its own
/// to read, only a catalog.
fn database_file(label: String, tables: &[sql_ddl::Table]) -> KgFile {
    KgFile {
        rel: label.clone(),
        name: label,
        file_type: "database".to_string(),
        kind: FileKind::Data,
        size: 0,
        tables: sql_ddl::to_profiles(tables),
        text: None,
        error: None,
        fixed_schema: false,
        truncated_scan: false,
        hash: None,
        meta: Vec::new(),
        code: None,
        people: Vec::new(),
        sheet_refs: Vec::new(),
        changes_with: Vec::new(),
        mtime: 0,
        image_hash: None,
        places: Vec::new(),
        days: Vec::new(),
    }
}

/// Reads the git history of the graphed folder and gives each file its
/// authors (as people, role `git-author`) and the files that change
/// with it. Run after the per-file cache, since the history belongs to
/// the repository, not to a file.
fn attach_git_history(input: &Path, files: &mut [KgFile]) -> Result<()> {
    let dir = if input.is_dir() {
        input
    } else {
        input.parent().unwrap_or_else(|| Path::new("."))
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let commits = git_history::read(dir, git_history::MAX_COMMITS)?;
    let known: HashSet<String> = files.iter().map(|f| f.rel.clone()).collect();
    let facts = git_history::analyze(&commits, &known);
    for f in files.iter_mut() {
        if let Some(authors) = facts.authors.get(&f.rel) {
            for a in authors {
                f.people.push(PersonRef {
                    group: 0,
                    email: Some(a.email.clone()),
                    name: Some(a.name.clone()).filter(|n| !n.is_empty()),
                    role: "git-author".to_string(),
                    count: a.commits,
                    org: None,
                });
            }
        }
    }
    let index: HashMap<&str, usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.rel.as_str(), i))
        .collect();
    let mut placed: Vec<(usize, (String, u32, u32, u32))> = Vec::new();
    for (a, b, together, own_a, own_b) in &facts.together {
        if let Some(&ai) = index.get(a.as_str()) {
            placed.push((ai, (b.clone(), *together, *own_a, *own_b)));
        }
    }
    for (ai, entry) in placed {
        files[ai].changes_with.push(entry);
    }
    Ok(())
}

// ---- Per-file cache ----

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;

fn fnv64_extend(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// The cache's own format version; bumped when an entry's shape
/// changes. 8: no hash of every file name in the key; a `ScanRecord`,
/// side files, a tree hash for a folder input, and a checksum line.
const CACHE_FORMAT: u64 = 8;

/// How the cache served the files of one run of `collect`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CacheStats {
    /// Results taken from the cache. A content hash may have been
    /// added, without a read of the content.
    pub(crate) reused: usize,
    /// Files read again because the names they can refer to changed
    /// (see `ScanRecord::check`).
    pub(crate) rescanned: usize,
    /// Files with no usable cache entry (new, changed, or damaged), and
    /// every file when there is no cache.
    pub(crate) read: usize,
}

impl CacheStats {
    pub(crate) fn summary(&self) -> String {
        format!(
            "cache: {} reused, {} re-scanned for new names, {} read",
            self.reused, self.rescanned, self.read
        )
    }
}

/// How one file came out of `CacheContext::read`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Served {
    Reused,
    Rescanned,
    Read,
}

/// The names a text can refer to (`KnownFiles`), indexed by the hash of
/// the word each one is looked up by (`content_scan::word_hash`).
struct NameIndex {
    /// A hash of every name: equal for two runs with the same names.
    fingerprint: u64,
    by_word: HashMap<u64, Vec<String>>,
}

impl NameIndex {
    fn new(known: &KnownFiles) -> Self {
        let mut fingerprint = FNV_OFFSET;
        let mut by_word: HashMap<u64, Vec<String>> = HashMap::new();
        for (word, name) in known.lookup_names() {
            fingerprint = fnv64_extend(fingerprint, name.as_bytes());
            fingerprint = fnv64_extend(fingerprint, &[0]);
            by_word
                .entry(content_scan::word_hash(&word))
                .or_default()
                .push(name);
        }
        for names in by_word.values_mut() {
            names.sort();
            names.dedup();
        }
        NameIndex {
            fingerprint,
            by_word,
        }
    }

    /// The names looked up by a word with one of these hashes: sorted,
    /// each once.
    fn names_for(&self, words: &[u64]) -> Vec<String> {
        let mut out: Vec<String> = words
            .iter()
            .filter_map(|w| self.by_word.get(w))
            .flatten()
            .cloned()
            .collect();
        out.sort();
        out.dedup();
        out
    }
}

/// What a cached file's references were found against. A scan finds a
/// reference only when a word of the text is the lookup word of a name
/// (`KnownFiles`), so the result is the same for any set of names that
/// agrees on the names of `words`.
#[derive(Clone, Debug, PartialEq)]
struct ScanRecord {
    /// `NameIndex::fingerprint` of the run that read the file.
    names_fp: u64,
    /// The hashes of the words the scan looked up, sorted; `None` when
    /// there were more than `content_scan::MAX_LOGGED_WORDS` (saturated).
    words: Option<Vec<u64>>,
    /// The names of that run that `words` look up, sorted.
    names: Vec<String>,
}

/// How the names of this run differ from those a `ScanRecord` was made
/// with.
#[derive(Debug, PartialEq, Eq)]
enum NameCheck {
    /// No difference that the scan could see.
    Same,
    /// Only names that the scan could see were removed: drop the
    /// references to them.
    Removed,
    /// A name that the scan could see was added, or the record is
    /// saturated and the names changed: scan again.
    Changed,
}

impl ScanRecord {
    fn new(log: content_scan::WordLog, names: &NameIndex) -> Self {
        let saturated = ScanRecord {
            names_fp: names.fingerprint,
            words: None,
            names: Vec::new(),
        };
        if log.saturated {
            return saturated;
        }
        let mut words: Vec<u64> = log.hashes.into_iter().collect();
        words.sort_unstable();
        let found = names.names_for(&words);
        if found.len() > content_scan::MAX_LOGGED_WORDS {
            return saturated;
        }
        ScanRecord {
            names_fp: names.fingerprint,
            words: Some(words),
            names: found,
        }
    }

    fn check(&self, names: &NameIndex) -> NameCheck {
        if self.names_fp == names.fingerprint {
            return NameCheck::Same;
        }
        let Some(words) = &self.words else {
            return NameCheck::Changed;
        };
        let now = names.names_for(words);
        if now == self.names {
            NameCheck::Same
        } else if now.iter().all(|n| self.names.binary_search(n).is_ok()) {
            NameCheck::Removed
        } else {
            NameCheck::Changed
        }
    }

    fn to_json(&self) -> JsonValue {
        let mut o = json_support::Map::new();
        o.insert(
            "names_fp".to_string(),
            JsonValue::from(format!("{:016x}", self.names_fp)),
        );
        o.insert(
            "words".to_string(),
            match &self.words {
                None => JsonValue::Null,
                Some(w) => JsonValue::Array(
                    w.iter()
                        .map(|h| JsonValue::from(format!("{h:016x}")))
                        .collect(),
                ),
            },
        );
        o.insert("names".to_string(), str_array(&self.names));
        JsonValue::Object(o)
    }

    fn from_json(v: &JsonValue) -> Option<Self> {
        let hex = |x: &JsonValue| -> Option<u64> {
            let s = x.as_str()?;
            (s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u64::from_str_radix(s, 16).ok())
                .flatten()
        };
        let words = match v.get("words")? {
            x if x.is_null() => None,
            x => {
                let w = x.as_array()?.iter().map(hex).collect::<Option<Vec<_>>>()?;
                // Sorted and each once, as `new` writes them.
                if w.len() > content_scan::MAX_LOGGED_WORDS || !w.is_sorted_by(|a, b| a < b) {
                    return None;
                }
                Some(w)
            }
        };
        let names = v
            .get("names")?
            .as_array()?
            .iter()
            .map(|n| n.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
        if !names.is_sorted_by(|a, b| a < b) {
            return None;
        }
        Some(ScanRecord {
            names_fp: hex(v.get("names_fp")?)?,
            words,
            names,
        })
    }
}

/// What was at a side file (`note_side_file`): its kind, size and
/// modified time; `None` when nothing was there.
type SideState = Option<(bool, u64, u64)>;

fn side_state(path: &Path) -> SideState {
    let m = fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| {
            d.as_secs() * 1_000_000_000 + u64::from(d.subsec_nanos())
        });
    Some((m.is_file(), m.len(), mtime))
}

/// A side file's path relative to the graph's root, with `/`. `None`
/// when it is not under the root (a reader of a decompressed copy looks
/// beside the copy, in a temporary folder).
fn side_rel(root: &Path, side: &Path) -> Option<String> {
    if root.as_os_str().is_empty() {
        return side
            .is_relative()
            .then(|| side.to_str().map(|s| s.replace('\\', "/")))
            .flatten();
    }
    let rest = side.strip_prefix(root).ok()?;
    rest.to_str()?;
    Some(relative_display_path(root, side))
}

/// For a folder input (a Delta Lake or Iceberg table): a hash of the
/// path, kind, size and modified time of every entry under it, in
/// sorted order. A change anywhere in the table changes it.
fn tree_fingerprint(dir: &Path) -> Option<u64> {
    let mut h = FNV_OFFSET;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let mut entries: Vec<fs::DirEntry> = fs::read_dir(&d)
            .ok()?
            .collect::<std::io::Result<Vec<_>>>()
            .ok()?;
        entries.sort_by_key(fs::DirEntry::file_name);
        let mut subdirs = Vec::new();
        for e in entries {
            let p = e.path();
            let m = fs::symlink_metadata(&p).ok()?;
            h = fnv64_extend(h, relative_display_path(dir, &p).as_bytes());
            h = fnv64_extend(h, &[0, u8::from(m.is_dir()), u8::from(m.is_file())]);
            h = fnv64_extend(h, &m.len().to_le_bytes());
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            h = fnv64_extend(h, &mtime.to_le_bytes());
            if m.is_dir() {
                subdirs.push(p);
            }
        }
        // Walked depth first, in sorted order.
        stack.extend(subdirs.into_iter().rev());
    }
    Some(h)
}

/// One cache entry, as read back.
struct CacheEntry {
    file: KgFile,
    scan: ScanRecord,
    side: Vec<(String, SideState)>,
}

fn side_to_json(side: &[(String, SideState)]) -> JsonValue {
    JsonValue::Array(
        side.iter()
            .map(|(rel, state)| {
                let mut v = vec![JsonValue::from(rel.clone())];
                if let Some((is_file, len, mtime)) = state {
                    v.push(JsonValue::from(*is_file));
                    v.push(JsonValue::from(*len));
                    v.push(JsonValue::from(*mtime));
                }
                JsonValue::Array(v)
            })
            .collect(),
    )
}

fn side_from_json(v: &JsonValue) -> Option<Vec<(String, SideState)>> {
    v.as_array()?
        .iter()
        .map(|s| {
            let s = s.as_array()?;
            let rel = s.first()?.as_str()?.to_string();
            let state = match s.len() {
                1 => None,
                4 => Some((s[1].as_bool()?, s[2].as_u64()?, s[3].as_u64()?)),
                _ => return None,
            };
            Some((rel, state))
        })
        .collect()
}

/// An entry is a line with the FNV-1a hash of the rest (16 hex digits),
/// then the JSON document. A damaged entry fails the hash (or the key)
/// and the file is read again: an entry is never trusted half way.
fn read_cache_entry(bytes: &[u8], key: &JsonValue) -> Option<CacheEntry> {
    let nl = bytes.iter().position(|&b| b == b'\n')?;
    let (head, body) = (&bytes[..nl], &bytes[nl + 1..]);
    if head.len() != 16 || !head.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let want = u64::from_str_radix(std::str::from_utf8(head).ok()?, 16).ok()?;
    if fnv64_extend(FNV_OFFSET, body) != want {
        return None;
    }
    let doc = json_support::from_str(std::str::from_utf8(body).ok()?).ok()?;
    if doc.get("key") != Some(key) {
        return None;
    }
    Some(CacheEntry {
        file: file_from_json(doc.get("file")?)?,
        scan: ScanRecord::from_json(doc.get("scan")?)?,
        side: side_from_json(doc.get("side")?)?,
    })
}

fn cache_entry_bytes(key: JsonValue, entry: &CacheEntry) -> Vec<u8> {
    let mut doc = json_support::Map::new();
    doc.insert("key".to_string(), key);
    doc.insert("file".to_string(), file_to_json(&entry.file));
    doc.insert("scan".to_string(), entry.scan.to_json());
    doc.insert("side".to_string(), side_to_json(&entry.side));
    let body = JsonValue::Object(doc).to_string();
    let mut out = format!("{:016x}\n", fnv64_extend(FNV_OFFSET, body.as_bytes())).into_bytes();
    out.extend_from_slice(body.as_bytes());
    out
}

/// Written beside the entry and renamed, so a reader never sees half a
/// file; a failed write only costs the next run a read.
fn write_cache_entry(path: &Path, bytes: &[u8]) {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    if fs::write(&tmp, bytes).is_err() || fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// Whether every reference list of `file` that is full
/// (`content_scan::MAX_REFS`) still holds only names that `known` has.
/// When a full list loses a reference, a new scan could find one that
/// the list had no room for.
fn full_ref_lists_keep(file: &KgFile, known: &KnownFiles) -> bool {
    let keeps = |c: &ColumnContent| {
        c.refs.len() < content_scan::MAX_REFS || c.refs.iter().all(|r| known.still_names(r))
    };
    file.text.as_ref().is_none_or(keeps)
        && file
            .tables
            .iter()
            .flat_map(|(_, cols)| cols)
            .filter_map(|c| c.content.as_deref())
            .all(keeps)
}

/// Drops the references to names that `known` does not have: the scan
/// that found them ran against more names.
fn drop_removed_refs(file: &mut KgFile, known: &KnownFiles) {
    if let Some(t) = file.text.as_mut() {
        t.refs.retain(|r| known.still_names(r));
    }
    for (_, cols) in &mut file.tables {
        for c in cols {
            if let Some(content) = c.content.as_deref_mut() {
                content.refs.retain(|r| known.still_names(r));
            }
        }
    }
}

/// What every file's cache lookup of one run shares.
struct CacheContext<'a> {
    root: &'a Path,
    opts: &'a CollectOptions,
    known: &'a Arc<KnownFiles>,
    names: &'a NameIndex,
    /// A hash of the options that change what one file reads as.
    options: u64,
}

impl CacheContext<'_> {
    /// One file, from the cache when its entry is good, else read (and
    /// its entry written). `may_be_copy`: the file shares its size with
    /// another, so it gets a content hash, as a run with no cache gives
    /// it.
    fn read(&self, path: &Path, may_be_copy: bool) -> (KgFile, Served) {
        let (root, opts, known) = (self.root, self.opts, self.known);
        let uncached = || {
            let mut file = read_one(root, path, opts, known);
            if may_be_copy {
                file.hash = file_hash(path);
            }
            (file, Served::Read)
        };
        let Some(dir) = &opts.cache_dir else {
            return uncached();
        };
        let rel = display_rel(root, path);
        let Ok(meta) = fs::metadata(path) else {
            return uncached();
        };
        let Some(mtime) = mtime_ns(path) else {
            return uncached();
        };
        let tree = if meta.is_dir() {
            match tree_fingerprint(path) {
                Some(t) => Some(t),
                None => return uncached(),
            }
        } else {
            None
        };
        let mut key = json_support::Map::new();
        key.insert("format".to_string(), JsonValue::from(CACHE_FORMAT));
        key.insert("build".to_string(), JsonValue::from(build_stamp()));
        key.insert("rel".to_string(), JsonValue::from(rel.clone()));
        key.insert("size".to_string(), JsonValue::from(meta.len()));
        key.insert("mtime_ns".to_string(), JsonValue::from(mtime));
        key.insert("samples".to_string(), JsonValue::from(opts.samples));
        key.insert(
            "options".to_string(),
            JsonValue::from(format!("{:016x}", self.options)),
        );
        if let Some(t) = tree {
            key.insert("tree".to_string(), JsonValue::from(format!("{t:016x}")));
        }
        let key = JsonValue::Object(key);
        let entry_path = dir.join(cache_entry_name(&rel));
        let entry = fs::read(&entry_path)
            .ok()
            .and_then(|bytes| read_cache_entry(&bytes, &key))
            .filter(|e| {
                e.side
                    .iter()
                    .all(|(rel, state)| side_state(&root.join(rel)) == *state)
            });
        let mut served = Served::Read;
        if let Some(mut entry) = entry {
            let check = entry.scan.check(self.names);
            served = Served::Rescanned;
            if check == NameCheck::Same
                || (check == NameCheck::Removed && full_ref_lists_keep(&entry.file, known))
            {
                // A hash is only worked out for files that share a size
                // with another, so a cached file may not have one yet.
                if may_be_copy && entry.file.hash.is_none() {
                    entry.file.hash = file_hash(path);
                    if entry.file.hash.is_some() {
                        write_cache_entry(&entry_path, &cache_entry_bytes(key, &entry));
                    }
                }
                let mut file = entry.file;
                if !may_be_copy {
                    file.hash = None;
                }
                if check == NameCheck::Removed {
                    drop_removed_refs(&mut file, known);
                }
                return (file, Served::Reused);
            }
        }
        let words = content_scan::WordLogGuard::new();
        let sides = SideFileLog::new();
        let mut file = read_one(root, path, opts, known);
        let side_paths = sides.finish();
        let log = words.finish();
        if may_be_copy {
            file.hash = file_hash(path);
        }
        let mut side: Vec<(String, SideState)> = Vec::new();
        for p in &side_paths {
            let under = if root.as_os_str().is_empty() {
                p.is_relative()
            } else {
                p.starts_with(root)
            };
            if !under {
                continue;
            }
            let Some(rel) = side_rel(root, p) else {
                // Not a UTF-8 path: the entry could not find the file
                // again, so none is written.
                return (file, served);
            };
            if !side.iter().any(|(r, _)| *r == rel) {
                side.push((rel, side_state(p)));
            }
        }
        let entry = CacheEntry {
            file,
            scan: ScanRecord::new(log, self.names),
            side,
        };
        write_cache_entry(&entry_path, &cache_entry_bytes(key, &entry));
        (entry.file, served)
    }
}

fn display_rel(root: &Path, path: &Path) -> String {
    if root.as_os_str().is_empty() {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        relative_display_path(root, path)
    }
}

fn cache_entry_name(rel: &str) -> String {
    format!("{:016x}.json", fnv64_extend(FNV_OFFSET, rel.as_bytes()))
}

fn mtime_ns(path: &Path) -> Option<u64> {
    let t = fs::metadata(path).ok()?.modified().ok()?;
    let d = t.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(d.as_secs() * 1_000_000_000 + u64::from(d.subsec_nanos()))
}

/// What identifies the running build: a rebuilt binary may read a file
/// differently, so its cached results are not trusted.
fn build_stamp() -> &'static str {
    static STAMP: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    STAMP.get_or_init(|| {
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| fs::metadata(p).ok());
        let (len, mtime) = exe
            .map(|m| {
                (
                    m.len(),
                    m.modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos()),
                )
            })
            .unwrap_or((0, 0));
        format!("{}-{len}-{mtime}", env!("CARGO_PKG_VERSION"))
    })
}

/// A 128-bit hash of a file's bytes (two independent 64-bit mixes), for
/// finding byte-identical copies together with the size.
fn file_hash(path: &Path) -> Option<(u64, u64)> {
    use std::io::Read;
    let mut f = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 1 << 16];
    let (mut a, mut b) = (0x243f_6a88_85a3_08d3u64, 0x1319_8a2e_0370_7344u64);
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        total += n as u64;
        let whole = n - n % 8;
        let mut at = 0;
        while at < whole {
            let mut word = [0u8; 8];
            word.copy_from_slice(&buf[at..at + 8]);
            let w = u64::from_le_bytes(word);
            a = (a ^ w).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
            b = (b.rotate_left(17) ^ w).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
            at += 8;
        }
        for &x in &buf[whole..n] {
            a = (a ^ u64::from(x))
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                .rotate_left(29);
            b = (b.rotate_left(17) ^ u64::from(x)).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
        }
    }
    // Fold in the length, so a file and the same file padded with
    // zeros of the right amount can't collide by construction.
    Some((a ^ total.rotate_left(32), b ^ total))
}

/// Files that share a size with another file, by path: the only
/// candidates for byte-identical copies.
fn same_size_paths(paths: &[PathBuf]) -> HashSet<PathBuf> {
    let mut by_size: HashMap<u64, Vec<&PathBuf>> = HashMap::new();
    for p in paths {
        if let Ok(m) = fs::metadata(p)
            && m.len() > 0
        {
            by_size.entry(m.len()).or_default().push(p);
        }
    }
    by_size
        .into_values()
        .filter(|v| v.len() > 1)
        .flatten()
        .cloned()
        .collect()
}

#[cfg(test)]
#[path = "graph_cache_tests.rs"]
pub(crate) mod cache_tests;

/// Removes cache entries no file of this run owns (a file that was
/// deleted or renamed), and any leftover partial writes.
fn prune_cache(dir: &Path, keep: &HashSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !keep.contains(&name) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn f64_json(x: f64) -> JsonValue {
    JsonValue::from(if x.is_finite() { x } else { 0.0 })
}

fn str_array(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().map(|s| JsonValue::from(s.clone())).collect())
}

fn strings_of(v: Option<&JsonValue>) -> Vec<String> {
    v.and_then(JsonValue::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn content_to_json(c: &ColumnContent) -> JsonValue {
    let mut o = json_support::Map::new();
    o.insert(
        "entities".to_string(),
        JsonValue::Array(
            c.entities
                .iter()
                .map(|(k, v, n)| {
                    JsonValue::Array(vec![
                        JsonValue::from(k.as_str()),
                        JsonValue::from(v.clone()),
                        JsonValue::from(u64::from(*n)),
                    ])
                })
                .collect(),
        ),
    );
    o.insert(
        "entities_truncated".to_string(),
        JsonValue::from(c.entities_truncated),
    );
    o.insert(
        "terms".to_string(),
        JsonValue::Array(
            c.terms
                .iter()
                .map(|(t, n)| {
                    JsonValue::Array(vec![
                        JsonValue::from(t.clone()),
                        JsonValue::from(u64::from(*n)),
                    ])
                })
                .collect(),
        ),
    );
    o.insert("refs".to_string(), str_array(&c.refs));
    o.insert(
        "sketch".to_string(),
        JsonValue::Array(c.sketch.iter().map(|h| JsonValue::from(*h)).collect()),
    );
    o.insert(
        "sketch_values".to_string(),
        JsonValue::from(c.sketch_values),
    );
    o.insert("text_chars".to_string(), JsonValue::from(c.text_chars));
    o.insert(
        "unmapped_chars".to_string(),
        JsonValue::from(c.unmapped_chars),
    );
    JsonValue::Object(o)
}

fn content_from_json(v: &JsonValue) -> Option<ColumnContent> {
    let entities = v
        .get("entities")?
        .as_array()?
        .iter()
        .map(|e| {
            let e = e.as_array()?;
            Some((
                EntityKind::parse(e.first()?.as_str()?)?,
                e.get(1)?.as_str()?.to_string(),
                u32::try_from(e.get(2)?.as_u64()?).ok()?,
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    let terms = v
        .get("terms")?
        .as_array()?
        .iter()
        .map(|t| {
            let t = t.as_array()?;
            Some((
                t.first()?.as_str()?.to_string(),
                u32::try_from(t.get(1)?.as_u64()?).ok()?,
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    let sketch = v
        .get("sketch")?
        .as_array()?
        .iter()
        .map(JsonValue::as_u64)
        .collect::<Option<Vec<_>>>()?;
    Some(ColumnContent {
        entities,
        entities_truncated: v.get("entities_truncated")?.as_bool()?,
        terms,
        refs: strings_of(v.get("refs")),
        sketch,
        sketch_values: v.get("sketch_values")?.as_u64()?,
        text_chars: v.get("text_chars")?.as_u64()?,
        unmapped_chars: v.get("unmapped_chars")?.as_u64()?,
    })
}

fn column_to_json(c: &ColumnProfile) -> JsonValue {
    let mut o = json_support::Map::new();
    o.insert("name".to_string(), JsonValue::from(c.name.clone()));
    o.insert(
        "current_type".to_string(),
        JsonValue::from(c.current_type.clone()),
    );
    o.insert(
        "ideal_type".to_string(),
        JsonValue::from(c.ideal_type.clone()),
    );
    o.insert(
        "description".to_string(),
        JsonValue::from(c.description.clone()),
    );
    o.insert("missing_pct".to_string(), f64_json(c.missing_pct));
    o.insert("sample_values".to_string(), str_array(&c.sample_values));
    o.insert("notes".to_string(), JsonValue::from(c.notes.clone()));
    o.insert("row_count".to_string(), JsonValue::from(c.row_count));
    if let Some(n) = &c.numeric_stats {
        let mut m = json_support::Map::new();
        m.insert("count".to_string(), JsonValue::from(n.count));
        for (k, x) in [
            ("min", n.min),
            ("max", n.max),
            ("mean", n.mean),
            ("stddev", n.stddev),
            ("median", n.median),
        ] {
            m.insert(k.to_string(), f64_json(x));
        }
        m.insert(
            "percentiles".to_string(),
            JsonValue::Array(
                n.percentiles
                    .iter()
                    .map(|(l, x)| JsonValue::Array(vec![JsonValue::from(l.clone()), f64_json(*x)]))
                    .collect(),
            ),
        );
        o.insert("numeric_stats".to_string(), JsonValue::Object(m));
    }
    if let Some(c) = &c.content {
        o.insert("content".to_string(), content_to_json(c));
    }
    if !c.references.is_empty() {
        o.insert(
            "references".to_string(),
            JsonValue::Array(
                c.references
                    .iter()
                    .map(|r| {
                        let mut m = json_support::Map::new();
                        m.insert("table".to_string(), JsonValue::from(r.table.clone()));
                        m.insert("column".to_string(), JsonValue::from(r.column.clone()));
                        m.insert(
                            "composite".to_string(),
                            JsonValue::Array(
                                r.composite
                                    .iter()
                                    .map(|(a, b)| {
                                        JsonValue::Array(vec![
                                            JsonValue::from(a.clone()),
                                            JsonValue::from(b.clone()),
                                        ])
                                    })
                                    .collect(),
                            ),
                        );
                        JsonValue::Object(m)
                    })
                    .collect(),
            ),
        );
    }
    if let Some(s) = &c.value_sketch {
        o.insert("value_sketch".to_string(), s.to_json());
    }
    JsonValue::Object(o)
}

fn column_from_json(v: &JsonValue) -> Option<ColumnProfile> {
    let numeric_stats = match v.get("numeric_stats") {
        None => None,
        Some(n) => Some(NumericStats {
            count: n.get("count")?.as_u64()?,
            min: n.get("min")?.as_f64()?,
            max: n.get("max")?.as_f64()?,
            mean: n.get("mean")?.as_f64()?,
            stddev: n.get("stddev")?.as_f64()?,
            median: n.get("median")?.as_f64()?,
            percentiles: n
                .get("percentiles")?
                .as_array()?
                .iter()
                .map(|p| {
                    let p = p.as_array()?;
                    Some((p.first()?.as_str()?.to_string(), p.get(1)?.as_f64()?))
                })
                .collect::<Option<Vec<_>>>()?,
        }),
    };
    let references = match v.get("references") {
        None => Vec::new(),
        Some(r) => r
            .as_array()?
            .iter()
            .map(|r| {
                Some(ColumnRef {
                    table: r.get("table")?.as_str()?.to_string(),
                    column: r.get("column")?.as_str()?.to_string(),
                    composite: r
                        .get("composite")?
                        .as_array()?
                        .iter()
                        .map(|p| {
                            let p = p.as_array()?;
                            Some((
                                p.first()?.as_str()?.to_string(),
                                p.get(1)?.as_str()?.to_string(),
                            ))
                        })
                        .collect::<Option<Vec<_>>>()?,
                })
            })
            .collect::<Option<Vec<_>>>()?,
    };
    Some(ColumnProfile {
        name: v.get("name")?.as_str()?.to_string(),
        current_type: v.get("current_type")?.as_str()?.to_string(),
        ideal_type: v.get("ideal_type")?.as_str()?.to_string(),
        description: v.get("description")?.as_str()?.to_string(),
        missing_pct: v.get("missing_pct")?.as_f64()?,
        sample_values: strings_of(v.get("sample_values")),
        notes: v.get("notes")?.as_str()?.to_string(),
        row_count: usize::try_from(v.get("row_count")?.as_u64()?).ok()?,
        numeric_stats,
        content: match v.get("content") {
            None => None,
            Some(c) => Some(Box::new(content_from_json(c)?)),
        },
        references,
        value_sketch: match v.get("value_sketch") {
            None => None,
            Some(s) => Some(ValueSketch::from_json(s)?),
        },
        temporal_format: None,
    })
}

fn file_to_json(f: &KgFile) -> JsonValue {
    let mut o = json_support::Map::new();
    o.insert("rel".to_string(), JsonValue::from(f.rel.clone()));
    o.insert("name".to_string(), JsonValue::from(f.name.clone()));
    o.insert(
        "file_type".to_string(),
        JsonValue::from(f.file_type.clone()),
    );
    o.insert("kind".to_string(), JsonValue::from(f.kind.as_str()));
    o.insert("size".to_string(), JsonValue::from(f.size));
    o.insert(
        "tables".to_string(),
        JsonValue::Array(
            f.tables
                .iter()
                .map(|(name, cols)| {
                    JsonValue::Array(vec![
                        JsonValue::from(name.clone()),
                        JsonValue::Array(cols.iter().map(column_to_json).collect()),
                    ])
                })
                .collect(),
        ),
    );
    if let Some(t) = &f.text {
        o.insert("text".to_string(), content_to_json(t));
    }
    if let Some(e) = &f.error {
        o.insert("error".to_string(), JsonValue::from(e.clone()));
    }
    if !f.meta.is_empty() {
        o.insert(
            "meta".to_string(),
            JsonValue::Array(
                f.meta
                    .iter()
                    .map(|(k, v)| {
                        JsonValue::Array(vec![
                            JsonValue::from(k.clone()),
                            JsonValue::from(v.clone()),
                        ])
                    })
                    .collect(),
            ),
        );
    }
    if let Some((a, b)) = f.hash {
        o.insert(
            "hash".to_string(),
            JsonValue::from(format!("{a:016x}{b:016x}")),
        );
    }
    o.insert("fixed_schema".to_string(), JsonValue::from(f.fixed_schema));
    o.insert(
        "truncated_scan".to_string(),
        JsonValue::from(f.truncated_scan),
    );
    if let Some(c) = &f.code {
        o.insert("code".to_string(), code_to_json(c));
    }
    if !f.people.is_empty() {
        o.insert(
            "people".to_string(),
            JsonValue::Array(
                f.people
                    .iter()
                    .map(|p| {
                        let opt =
                            |v: &Option<String>| v.clone().map_or(JsonValue::Null, JsonValue::from);
                        JsonValue::Array(vec![
                            JsonValue::from(u64::from(p.group)),
                            opt(&p.email),
                            opt(&p.name),
                            JsonValue::from(p.role.clone()),
                            JsonValue::from(u64::from(p.count)),
                            opt(&p.org),
                        ])
                    })
                    .collect(),
            ),
        );
    }
    if f.mtime != 0 {
        o.insert("mtime".to_string(), JsonValue::from(f.mtime));
    }
    if !f.places.is_empty() {
        o.insert(
            "places".to_string(),
            JsonValue::Array(f.places.iter().cloned().map(JsonValue::from).collect()),
        );
    }
    if !f.days.is_empty() {
        o.insert(
            "days".to_string(),
            JsonValue::Array(f.days.iter().cloned().map(JsonValue::from).collect()),
        );
    }
    if let Some(h) = f.image_hash {
        o.insert(
            "image_hash".to_string(),
            JsonValue::from(format!("{h:016x}")),
        );
    }
    if !f.sheet_refs.is_empty() {
        o.insert(
            "sheet_refs".to_string(),
            JsonValue::Array(
                f.sheet_refs
                    .iter()
                    .map(|r| {
                        JsonValue::Array(vec![
                            JsonValue::from(r.from.clone()),
                            r.external.clone().map_or(JsonValue::Null, JsonValue::from),
                            JsonValue::from(r.to.clone()),
                            JsonValue::from(u64::from(r.count)),
                        ])
                    })
                    .collect(),
            ),
        );
    }
    JsonValue::Object(o)
}

fn sheet_refs_from_json(v: &JsonValue) -> Option<Vec<doc_text::SheetRef>> {
    v.as_array()?
        .iter()
        .map(|r| {
            let r = r.as_array()?;
            Some(doc_text::SheetRef {
                from: r.first()?.as_str()?.to_string(),
                external: match r.get(1)? {
                    x if x.is_null() => None,
                    x => Some(x.as_str()?.to_string()),
                },
                to: r.get(2)?.as_str()?.to_string(),
                count: u32::try_from(r.get(3)?.as_u64()?).ok()?,
            })
        })
        .collect()
}

fn people_from_json(v: &JsonValue) -> Option<Vec<PersonRef>> {
    let text = |x: &JsonValue| -> Option<Option<String>> {
        if x.is_null() {
            Some(None)
        } else {
            Some(Some(x.as_str()?.to_string()))
        }
    };
    v.as_array()?
        .iter()
        .map(|p| {
            let p = p.as_array()?;
            Some(PersonRef {
                group: u32::try_from(p.first()?.as_u64()?).ok()?,
                email: text(p.get(1)?)?,
                name: text(p.get(2)?)?,
                role: p.get(3)?.as_str()?.to_string(),
                count: u32::try_from(p.get(4)?.as_u64()?).ok()?,
                org: text(p.get(5)?)?,
            })
        })
        .collect()
}

fn code_to_json(c: &CodeFacts) -> JsonValue {
    let strs = |v: &[String]| JsonValue::Array(v.iter().cloned().map(JsonValue::from).collect());
    let mut o = json_support::Map::new();
    o.insert("language".to_string(), JsonValue::from(c.language.clone()));
    o.insert(
        "imports".to_string(),
        JsonValue::Array(
            c.imports
                .iter()
                .map(|i| {
                    JsonValue::Array(vec![
                        JsonValue::from(i.module.clone()),
                        strs(&i.names),
                        JsonValue::from(i.dots),
                        JsonValue::from(i.dynamic),
                    ])
                })
                .collect(),
        ),
    );
    o.insert(
        "accesses".to_string(),
        JsonValue::Array(
            c.accesses
                .iter()
                .map(|a| {
                    JsonValue::Array(vec![
                        JsonValue::from(a.path.clone()),
                        JsonValue::from(a.write),
                        JsonValue::from(a.call.clone()),
                    ])
                })
                .collect(),
        ),
    );
    o.insert(
        "sql".to_string(),
        JsonValue::Array(
            c.sql
                .iter()
                .map(|r| {
                    JsonValue::Array(vec![
                        JsonValue::from(r.table.clone()),
                        JsonValue::from(r.write),
                        JsonValue::from(r.origin.clone()),
                        JsonValue::from(u64::from(r.statement)),
                        JsonValue::from(r.fills),
                    ])
                })
                .collect(),
        ),
    );
    if !c.columns.is_empty() {
        o.insert("columns".to_string(), strs(&c.columns));
    }
    JsonValue::Object(o)
}

fn code_from_json(v: &JsonValue) -> Option<CodeFacts> {
    let list = |x: &JsonValue| -> Option<Vec<JsonValue>> { Some(x.as_array()?.to_vec()) };
    let mut c = CodeFacts {
        language: v.get("language")?.as_str()?.to_string(),
        ..CodeFacts::default()
    };
    for i in list(v.get("imports")?)? {
        let i = i.as_array()?;
        c.imports.push(code_facts::Import {
            module: i.first()?.as_str()?.to_string(),
            names: i
                .get(1)?
                .as_array()?
                .iter()
                .map(|n| n.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?,
            dots: i.get(2)?.as_u64()? as usize,
            dynamic: i.get(3)?.as_bool()?,
        });
    }
    for a in list(v.get("accesses")?)? {
        let a = a.as_array()?;
        c.accesses.push(code_facts::Access {
            path: a.first()?.as_str()?.to_string(),
            write: a.get(1)?.as_bool()?,
            call: a.get(2)?.as_str()?.to_string(),
        });
    }
    for r in list(v.get("sql")?)? {
        let r = r.as_array()?;
        c.sql.push(code_facts::SqlRef {
            table: r.first()?.as_str()?.to_string(),
            write: r.get(1)?.as_bool()?,
            origin: r.get(2)?.as_str()?.to_string(),
            statement: u32::try_from(r.get(3)?.as_u64()?).ok()?,
            fills: r.get(4)?.as_bool()?,
        });
    }
    if let Some(cols) = v.get("columns") {
        c.columns = cols
            .as_array()?
            .iter()
            .map(|n| n.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
    }
    Some(c)
}

fn file_from_json(v: &JsonValue) -> Option<KgFile> {
    let kind = match v.get("kind")?.as_str()? {
        "data" => FileKind::Data,
        "text" => FileKind::Text,
        "binary" => FileKind::Binary,
        "failed" => FileKind::Failed,
        _ => return None,
    };
    let tables = v
        .get("tables")?
        .as_array()?
        .iter()
        .map(|t| {
            let t = t.as_array()?;
            let cols = t
                .get(1)?
                .as_array()?
                .iter()
                .map(column_from_json)
                .collect::<Option<Vec<_>>>()?;
            Some((t.first()?.as_str()?.to_string(), cols))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(KgFile {
        rel: v.get("rel")?.as_str()?.to_string(),
        name: v.get("name")?.as_str()?.to_string(),
        file_type: v.get("file_type")?.as_str()?.to_string(),
        kind,
        size: v.get("size")?.as_u64()?,
        tables,
        text: match v.get("text") {
            None => None,
            Some(t) => Some(content_from_json(t)?),
        },
        error: v.get("error").and_then(|e| e.as_str()).map(str::to_string),
        fixed_schema: v.get("fixed_schema")?.as_bool()?,
        truncated_scan: v.get("truncated_scan")?.as_bool()?,
        meta: match v.get("meta") {
            None => Vec::new(),
            Some(m) => m
                .as_array()?
                .iter()
                .map(|p| {
                    let p = p.as_array()?;
                    Some((
                        p.first()?.as_str()?.to_string(),
                        p.get(1)?.as_str()?.to_string(),
                    ))
                })
                .collect::<Option<Vec<_>>>()?,
        },
        hash: match v.get("hash") {
            None => None,
            Some(h) => {
                let h = h.as_str()?;
                if h.len() != 32 {
                    return None;
                }
                Some((
                    u64::from_str_radix(h.get(..16)?, 16).ok()?,
                    u64::from_str_radix(h.get(16..)?, 16).ok()?,
                ))
            }
        },
        code: match v.get("code") {
            None => None,
            Some(c) => Some(code_from_json(c)?),
        },
        people: match v.get("people") {
            None => Vec::new(),
            Some(p) => people_from_json(p)?,
        },
        sheet_refs: match v.get("sheet_refs") {
            None => Vec::new(),
            Some(p) => sheet_refs_from_json(p)?,
        },
        changes_with: Vec::new(),
        mtime: v.get("mtime").and_then(|m| m.as_u64()).unwrap_or(0),
        places: strings_of(v.get("places")),
        days: strings_of(v.get("days")),
        image_hash: v
            .get("image_hash")
            .and_then(|h| h.as_str())
            .and_then(|h| u64::from_str_radix(h, 16).ok()),
    })
}

fn extension_of(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => ext.to_lowercase(),
        _ => String::new(),
    }
}

fn graph_args(path: &Path, samples: usize) -> Args {
    Args {
        input_path: path.to_path_buf(),
        output_path: None,
        output_dir: None,
        samples,
        nrows: None,
        format: None,
        delimiter: None,
        skip_rows: None,
        widths: None,
        output_format: "json".to_string(),
        sql_mode: None,
        load_into: None,
        combine: false,
        continue_on_error: false,
        jobs: None,
        include: Vec::new(),
        exclude: Vec::new(),
        list_formats: false,
        encoding: None,
    }
}

fn cut_sample(s: &mut String) {
    if s.len() > MAX_KEPT_SAMPLE_BYTES {
        let mut end = MAX_KEPT_SAMPLE_BYTES;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push('…');
    }
}

fn read_one(root: &Path, path: &Path, opts: &CollectOptions, known: &Arc<KnownFiles>) -> KgFile {
    let mut file = read_one_inner(root, path, opts, known);
    file.mtime = mtime_ns(path).map_or(0, |ns| ns / 1_000_000_000);
    let ext = extension_of(&file.name);
    if file.kind != FileKind::Failed {
        file.meta = file_metadata(path, &ext);
    }
    file.code = code_facts_of(path, &ext);
    if image_hash::is_hashable_extension(&ext) && file.size <= 256 * 1024 * 1024 {
        file.image_hash = image_hash::hash(path);
    }
    if file.kind != FileKind::Failed {
        read_places_and_days(&mut file, path, &ext, opts);
    }
    file
}

/// Where and when the file is about, if `--geo` / `--timeline` ask.
fn read_places_and_days(file: &mut KgFile, path: &Path, ext: &str, opts: &CollectOptions) {
    if opts.geo_cell.is_none() && !opts.timeline {
        return;
    }
    let (mut places, mut days) = (Vec::new(), Vec::new());
    let size = opts.geo_cell.unwrap_or(0.1);
    if image_meta::is_image_extension(ext) {
        let (geo, taken) = image_meta::facts(path);
        if opts.geo_cell.is_some()
            && let Some((lat, lon)) = geo
            && let Some(c) = place_time::cell(lat, lon, size)
        {
            places.push(c);
        }
        if opts.timeline {
            days.extend(taken);
        }
    }
    if opts.geo_cell.is_some() {
        if place_time::is_track_extension(ext) {
            places.extend(place_time::track_cells(path, ext, size));
        }
        places.extend(place_time::table_cells(&file.tables, size));
    }
    if opts.timeline {
        if ext == "ics" || file.file_type == "icalendar" {
            days.extend(place_time::ics_days(path));
        } else if file.file_type == "mbox" || file.file_type == "eml" {
            days.extend(place_time::mail_days(path));
        } else if ext == "pdf" {
            days.extend(
                pdf_document_info(path)
                    .into_iter()
                    .find(|(k, _)| k == "creationdate")
                    .and_then(|(_, v)| place_time::created_day(&v)),
            );
        } else {
            days.extend(office_created(path, ext).and_then(|v| place_time::created_day(&v)));
        }
    }
    places.sort();
    places.dedup();
    places.truncate(16);
    days.sort();
    days.dedup();
    days.truncate(40);
    file.places = places;
    file.days = days;
}

/// When an office document says it was created (`dcterms:created` of an
/// OOXML package, `meta:creation-date` of an ODF one).
#[cfg(any(feature = "xlsx", feature = "npy"))]
fn office_created(path: &Path, ext: &str) -> Option<String> {
    let ooxml = matches!(
        ext,
        "docx" | "docm" | "pptx" | "pptm" | "xlsx" | "xlsm" | "dotx" | "potx" | "xltx"
    );
    let odf = matches!(ext, "odt" | "ods" | "odp");
    if !ooxml && !odf {
        return None;
    }
    let mut zip = zip_support::ZipArchive::open(path).ok()?;
    let (part, open) = if ooxml {
        ("docProps/core.xml", "<dcterms:created")
    } else {
        ("meta.xml", "<meta:creation-date")
    };
    let xml = String::from_utf8_lossy(&zip.read(part).ok()?).into_owned();
    let at = xml.find(open)?;
    let rest = &xml[at..];
    let start = rest.find('>')? + 1;
    let end = rest[start..].find('<')?;
    Some(rest[start..start + end].trim().to_string())
}

#[cfg(not(any(feature = "xlsx", feature = "npy")))]
fn office_created(_path: &Path, _ext: &str) -> Option<String> {
    None
}

/// What a source file, a SQL script or a notebook's code cells say
/// about files and tables; `None` for anything else.
fn code_facts_of(path: &Path, ext: &str) -> Option<CodeFacts> {
    const LIMIT: u64 = 32 * 1024 * 1024;
    if ext == "ipynb" {
        if fs::metadata(path).ok()?.len() > LIMIT {
            return None;
        }
        let doc = json_support::from_str(&fs::read_to_string(path).ok()?).ok()?;
        let lang = doc
            .get("metadata")
            .and_then(|m| {
                m.get("kernelspec")
                    .and_then(|k| k.get("language"))
                    .or_else(|| m.get("language_info").and_then(|k| k.get("name")))
            })
            .and_then(|l| l.as_str())
            .unwrap_or("python")
            .to_ascii_lowercase();
        let lang = match lang.as_str() {
            "python" | "python3" => code_facts::Lang::Python,
            "r" => code_facts::Lang::R,
            _ => return None,
        };
        let mut src = String::new();
        for cell in doc.get("cells")?.as_array()? {
            if cell.get("cell_type").and_then(|t| t.as_str()) != Some("code") {
                continue;
            }
            let text = match cell.get("source")? {
                JsonValue::String(s) => s.clone(),
                JsonValue::Array(parts) => parts.iter().filter_map(|p| p.as_str()).collect(),
                _ => continue,
            };
            for line in text.lines() {
                // IPython magics and shell escapes aren't Python.
                let t = line.trim_start();
                if !(t.starts_with('%') || t.starts_with('!') || t.starts_with('?')) {
                    src.push_str(line);
                }
                src.push('\n');
            }
        }
        let facts = code_facts::analyze(lang, &src);
        return Some(facts)
            .filter(|f| !(f.imports.is_empty() && f.accesses.is_empty() && f.sql.is_empty()));
    }
    let lang = code_facts::language_of(ext)?;
    if fs::metadata(path).ok()?.len() > 2 * 1024 * 1024 {
        return None;
    }
    let src = String::from_utf8_lossy(&fs::read(path).ok()?).into_owned();
    Some(code_facts::analyze(lang, &src))
}

/// Who made the file, from its own properties: a PDF's information
/// dictionary, the core properties of an office document, or an
/// image's EXIF and XMP (its photographer and the camera).
fn file_metadata(path: &Path, ext: &str) -> Vec<(String, String)> {
    let mut raw: Vec<(String, String)> = Vec::new();
    if ext == "pdf" {
        raw = pdf_document_info(path);
    } else if image_meta::is_image_extension(ext) {
        raw = image_meta::read(path);
    } else if audio_meta::is_audio_extension(ext) {
        raw = audio_meta::read(path);
    } else {
        raw.extend(package_metadata(path, ext));
        raw.extend(doc_text::properties(path, ext));
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in raw {
        let kind = match k.as_str() {
            "author" | "last_modified_by" | "creator" => "author",
            "company" | "organization" => "organization",
            "camera" => "camera",
            "artist" | "composer" | "album" => k.as_str(),
            _ => continue,
        };
        // A PDF's "creator" is the authoring program, not a person.
        if ext == "pdf" && k == "creator" {
            continue;
        }
        if !out.iter().any(|(ok, ov)| ok == kind && ov == &v) {
            out.push((kind.to_string(), v));
        }
    }
    out
}

/// Author, last editor and company from the properties parts of an
/// OOXML (`docProps/core.xml`, `docProps/app.xml`) or ODF (`meta.xml`)
/// package.
#[cfg(any(feature = "xlsx", feature = "npy"))]
fn package_metadata(path: &Path, ext: &str) -> Vec<(String, String)> {
    let ooxml = matches!(
        ext,
        "docx"
            | "docm"
            | "dotx"
            | "dotm"
            | "pptx"
            | "pptm"
            | "potx"
            | "potm"
            | "ppsx"
            | "xlsx"
            | "xlsm"
            | "xltx"
            | "xltm"
    );
    let odf = matches!(ext, "ods" | "odt" | "odp");
    if !ooxml && !odf {
        return Vec::new();
    }
    let Ok(mut zip) = zip_support::ZipArchive::open(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let tag = |xml: &str, name: &str, key: &str, out: &mut Vec<(String, String)>| {
        let open = format!("<{name}>");
        let close = format!("</{name}>");
        if let Some(a) = xml.find(&open)
            && let Some(b) = xml[a + open.len()..].find(&close)
        {
            let text = xml_unescape_text(&xml[a + open.len()..a + open.len() + b]);
            let text = text.trim();
            if !text.is_empty() {
                out.push((key.to_string(), text.to_string()));
            }
        }
    };
    if ooxml {
        if let Ok(bytes) = zip.read("docProps/core.xml") {
            let xml = String::from_utf8_lossy(&bytes);
            tag(&xml, "dc:creator", "author", &mut out);
            tag(&xml, "cp:lastModifiedBy", "last_modified_by", &mut out);
        }
        if let Ok(bytes) = zip.read("docProps/app.xml") {
            let xml = String::from_utf8_lossy(&bytes);
            tag(&xml, "Company", "company", &mut out);
        }
    } else if let Ok(bytes) = zip.read("meta.xml") {
        let xml = String::from_utf8_lossy(&bytes);
        tag(&xml, "dc:creator", "last_modified_by", &mut out);
        tag(&xml, "meta:initial-creator", "author", &mut out);
    }
    out
}

#[cfg(not(any(feature = "xlsx", feature = "npy")))]
fn package_metadata(_path: &Path, _ext: &str) -> Vec<(String, String)> {
    Vec::new()
}

/// Who made a piece of music, read from the tags inside the file: ID3
/// (v1, and v2.2, v2.3 and v2.4 at the start of an MP3 or a FLAC),
/// MP4 and M4A (`moov/udta/meta/ilst`) and Vorbis comments (FLAC, Ogg
/// Vorbis, Ogg Opus). What is read: the artist (and album artist), the
/// composer and the album; the title, year, genre and track number are
/// left alone because they name nothing that other files share. Every
/// length is checked against what is there and capped, and anything
/// unreadable is left out.
mod audio_meta {
    use super::*;
    use std::io::{Read, Seek, SeekFrom};

    /// Most of a tag or a header packet that is read.
    const MAX_TAG: usize = 4 << 20;

    pub(super) fn is_audio_extension(ext: &str) -> bool {
        matches!(
            ext,
            "mp3" | "mp2" | "m4a" | "m4b" | "m4p" | "mp4" | "flac" | "ogg" | "oga" | "opus"
        )
    }

    #[derive(Default)]
    pub(super) struct Tags {
        artist: Vec<String>,
        album_artist: Vec<String>,
        composer: Vec<String>,
        album: Vec<String>,
    }

    impl Tags {
        fn put(list: &mut Vec<String>, v: &str) {
            let v = v.trim().trim_matches('\0').trim();
            if !v.is_empty() && !list.iter().any(|x| x == v) {
                list.push(v.to_string());
            }
        }

        /// Artists (the album artist too) and composers as such; the album
        /// as `Album - Artist`, so two records called "Greatest Hits" by
        /// different acts are two albums.
        pub(super) fn into_pairs(self) -> Vec<(String, String)> {
            let mut out: Vec<(String, String)> = Vec::new();
            let mut add = |kind: &str, v: String| {
                if !out.iter().any(|(k, x)| k == kind && x == &v) {
                    out.push((kind.to_string(), v));
                }
            };
            let lead = self.album_artist.first().or(self.artist.first()).cloned();
            for a in self.artist.iter().chain(&self.album_artist) {
                add("artist", a.clone());
            }
            for c in &self.composer {
                add("composer", c.clone());
            }
            for al in &self.album {
                add(
                    "album",
                    match &lead {
                        Some(who) => format!("{al} - {who}"),
                        None => al.clone(),
                    },
                );
            }
            out
        }
    }

    pub(super) fn read(path: &Path) -> Vec<(String, String)> {
        let Ok(mut f) = fs::File::open(path) else {
            return Vec::new();
        };
        let mut tags = Tags::default();
        read_tags(&mut f, &mut tags);
        tags.into_pairs()
    }

    fn read_tags(f: &mut fs::File, tags: &mut Tags) {
        let mut head = [0u8; 12];
        if f.read_exact(&mut head).is_err() {
            return;
        }
        let mut start = 0u64;
        if &head[..3] == b"ID3" {
            let size = syncsafe(&head[6..10]) as u64;
            if let Some(bytes) = read_at(f, 0, (10 + size).min(MAX_TAG as u64) as usize) {
                id3v2(&bytes, tags);
            }
            start = 10 + size;
            if head[5] & 0x10 != 0 {
                start += 10; // footer
            }
            let mut magic = [0u8; 12];
            if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut magic).is_err() {
                id3v1(f, tags);
                return;
            }
            head = magic;
        }
        if &head[..4] == b"fLaC" {
            flac(f, start, tags);
        } else if &head[..4] == b"OggS" {
            ogg(f, start, tags);
        } else if &head[4..8] == b"ftyp" {
            mp4(f, tags);
        } else {
            id3v1(f, tags);
        }
    }

    fn read_at(f: &mut fs::File, at: u64, len: usize) -> Option<Vec<u8>> {
        f.seek(SeekFrom::Start(at)).ok()?;
        let mut buf = Vec::new();
        f.take(len as u64).read_to_end(&mut buf).ok()?;
        Some(buf)
    }

    fn syncsafe(b: &[u8]) -> u32 {
        b.iter()
            .take(4)
            .fold(0u32, |a, x| (a << 7) | u32::from(x & 0x7F))
    }

    fn be32(b: &[u8]) -> u32 {
        b.iter().take(4).fold(0u32, |a, x| (a << 8) | u32::from(*x))
    }

    // ---- ID3 ----

    /// Latin-1 is the first 256 code points.
    fn latin1(b: &[u8]) -> String {
        b.iter().map(|&c| c as char).collect()
    }

    /// One text frame body: an encoding byte, then text, possibly several
    /// values separated by NUL (ID3v2.4's way to list several artists).
    fn id3_text(body: &[u8]) -> Vec<String> {
        let Some((&enc, text)) = body.split_first() else {
            return Vec::new();
        };
        let utf16 = |b: &[u8], mut big: bool| -> String {
            let mut b = b;
            if b.len() >= 2 && b[0] == 0xFF && b[1] == 0xFE {
                big = false;
                b = &b[2..];
            } else if b.len() >= 2 && b[0] == 0xFE && b[1] == 0xFF {
                big = true;
                b = &b[2..];
            }
            let (pairs, _) = b.as_chunks::<2>();
            let units: Vec<u16> = pairs
                .iter()
                .map(|p| {
                    if big {
                        u16::from_be_bytes(*p)
                    } else {
                        u16::from_le_bytes(*p)
                    }
                })
                .collect();
            char::decode_utf16(units)
                .map(|r| r.unwrap_or('\u{FFFD}'))
                .collect()
        };
        let values: Vec<String> = match enc {
            0 => latin1(text).split('\0').map(str::to_string).collect(),
            3 => String::from_utf8_lossy(text)
                .split('\0')
                .map(str::to_string)
                .collect(),
            1 | 2 => {
                // Each value ends at a 16-bit NUL, and may start with its own
                // byte-order mark.
                let mut out = Vec::new();
                let mut start = 0;
                let mut i = 0;
                let mut big = enc == 2;
                // The byte-order mark of the first value decides for the rest.
                if text.len() >= 2 && text[..2] == [0xFE, 0xFF] {
                    big = true;
                } else if text.len() >= 2 && text[..2] == [0xFF, 0xFE] {
                    big = false;
                }
                while i + 1 < text.len() {
                    if text[i] == 0 && text[i + 1] == 0 {
                        out.push(utf16(&text[start..i], big));
                        start = i + 2;
                    }
                    i += 2;
                }
                if start < text.len() {
                    out.push(utf16(&text[start..], big));
                }
                out
            }
            _ => Vec::new(),
        };
        values
            .into_iter()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect()
    }

    fn unsync(b: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            out.push(b[i]);
            if b[i] == 0xFF && b.get(i + 1) == Some(&0) {
                i += 1;
            }
            i += 1;
        }
        out
    }

    fn id3v2(tag: &[u8], tags: &mut Tags) {
        if tag.len() < 10 {
            return;
        }
        let version = tag[3];
        let flags = tag[5];
        if !(2..=4).contains(&version) {
            return;
        }
        let mut body: Vec<u8> = tag[10..].to_vec();
        if flags & 0x80 != 0 && version < 4 {
            body = unsync(&body);
        }
        let mut pos = 0usize;
        if flags & 0x40 != 0 && version >= 3 && body.len() >= 4 {
            // Extended header: v2.3 size excludes its own four bytes, v2.4 includes them.
            let n = if version == 4 {
                syncsafe(&body[..4]) as usize
            } else {
                be32(&body[..4]) as usize + 4
            };
            pos = n.min(body.len());
        }
        let header = if version == 2 { 6 } else { 10 };
        while pos + header <= body.len() {
            let id = &body[pos..pos + if version == 2 { 3 } else { 4 }];
            if id[0] == 0 {
                break; // padding
            }
            let size = match version {
                2 => {
                    (usize::from(body[pos + 3]) << 16)
                        | (usize::from(body[pos + 4]) << 8)
                        | usize::from(body[pos + 5])
                }
                3 => be32(&body[pos + 4..pos + 8]) as usize,
                _ => syncsafe(&body[pos + 4..pos + 8]) as usize,
            };
            let frame_flags = if version == 2 {
                [0, 0]
            } else {
                [body[pos + 8], body[pos + 9]]
            };
            let start = pos + header;
            let Some(end) = start.checked_add(size).filter(|&e| e <= body.len()) else {
                break;
            };
            pos = end;
            let mut data: Vec<u8> = body[start..end].to_vec();
            if version == 3 && frame_flags[1] & 0xC0 != 0 {
                continue; // compressed or encrypted
            }
            if version == 4 {
                if frame_flags[1] & 0x0C != 0 {
                    continue; // compressed or encrypted
                }
                if frame_flags[1] & 0x01 != 0 && data.len() >= 4 {
                    data.drain(..4); // data length indicator
                }
                if frame_flags[1] & 0x02 != 0 {
                    data = unsync(&data);
                }
            }
            let id = String::from_utf8_lossy(id).into_owned();
            let slot = match id.as_str() {
                "TPE1" | "TP1" => &mut tags.artist,
                "TPE2" | "TP2" => &mut tags.album_artist,
                "TCOM" | "TCM" => &mut tags.composer,
                "TALB" | "TAL" => &mut tags.album,
                _ => continue,
            };
            for v in id3_text(&data) {
                Tags::put(slot, &v);
            }
        }
    }

    fn id3v1(f: &mut fs::File, tags: &mut Tags) {
        let Ok(len) = f.seek(SeekFrom::End(0)) else {
            return;
        };
        if len < 128 {
            return;
        }
        let Some(t) = read_at(f, len - 128, 128) else {
            return;
        };
        if &t[..3] != b"TAG" {
            return;
        }
        let field = |b: &[u8]| {
            latin1(b)
                .split('\0')
                .next()
                .unwrap_or("")
                .trim()
                .to_string()
        };
        // ID3v2 comes first; a v1 field only fills one that v2 left empty.
        if tags.artist.is_empty() {
            Tags::put(&mut tags.artist, &field(&t[33..63]));
        }
        if tags.album.is_empty() {
            Tags::put(&mut tags.album, &field(&t[63..93]));
        }
    }

    // ---- Vorbis comments ----

    fn vorbis_comments(b: &[u8], tags: &mut Tags) {
        let le32 = |at: usize| -> Option<usize> {
            let s = b.get(at..at + 4)?;
            Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
        };
        let Some(vendor) = le32(0) else {
            return;
        };
        let Some(mut pos) = 4usize.checked_add(vendor) else {
            return;
        };
        let Some(count) = le32(pos) else {
            return;
        };
        pos += 4;
        for _ in 0..count.min(10_000) {
            let Some(len) = le32(pos) else {
                return;
            };
            pos += 4;
            let Some(end) = pos.checked_add(len).filter(|&e| e <= b.len()) else {
                return;
            };
            let entry = String::from_utf8_lossy(&b[pos..end]).into_owned();
            pos = end;
            let Some((key, value)) = entry.split_once('=') else {
                continue;
            };
            match key.to_ascii_uppercase().as_str() {
                "ARTIST" | "PERFORMER" => Tags::put(&mut tags.artist, value),
                "ALBUMARTIST" | "ALBUM ARTIST" => Tags::put(&mut tags.album_artist, value),
                "COMPOSER" => Tags::put(&mut tags.composer, value),
                "ALBUM" => Tags::put(&mut tags.album, value),
                _ => {}
            }
        }
    }

    fn flac(f: &mut fs::File, start: u64, tags: &mut Tags) {
        let mut pos = start + 4;
        for _ in 0..1024 {
            let Some(h) = read_at(f, pos, 4) else {
                return;
            };
            if h.len() < 4 {
                return;
            }
            let last = h[0] & 0x80 != 0;
            let kind = h[0] & 0x7F;
            let len = (usize::from(h[1]) << 16) | (usize::from(h[2]) << 8) | usize::from(h[3]);
            if kind == 4 && len <= MAX_TAG {
                if let Some(b) = read_at(f, pos + 4, len) {
                    vorbis_comments(&b, tags);
                }
                return;
            }
            if last {
                return;
            }
            pos += 4 + len as u64;
        }
    }

    /// The first few packets of an Ogg stream, from its pages.
    fn ogg(f: &mut fs::File, start: u64, tags: &mut Tags) {
        let Some(data) = read_at(f, start, MAX_TAG) else {
            return;
        };
        let mut packets: Vec<Vec<u8>> = Vec::new();
        let mut cur: Vec<u8> = Vec::new();
        let mut pos = 0usize;
        while packets.len() < 2 && pos + 27 <= data.len() && &data[pos..pos + 4] == b"OggS" {
            let nseg = usize::from(data[pos + 26]);
            let Some(table) = data.get(pos + 27..pos + 27 + nseg) else {
                return;
            };
            let mut at = pos + 27 + nseg;
            for &lace in table {
                let Some(seg) = data.get(at..at + usize::from(lace)) else {
                    return;
                };
                cur.extend_from_slice(seg);
                at += usize::from(lace);
                if lace < 255 {
                    packets.push(std::mem::take(&mut cur));
                }
            }
            pos = at;
        }
        let Some(second) = packets.get(1) else {
            return;
        };
        if second.starts_with(b"\x03vorbis") {
            vorbis_comments(&second[7..], tags);
        } else if packets.first().is_some_and(|p| p.starts_with(b"OpusHead"))
            && second.starts_with(b"OpusTags")
        {
            vorbis_comments(&second[8..], tags);
        }
    }

    // ---- MP4 ----

    /// `(type, start of body, end of body)` of the atom at `at`.
    fn atom(f: &mut fs::File, at: u64, limit: u64) -> Option<([u8; 4], u64, u64)> {
        let h = read_at(f, at, 16)?;
        if h.len() < 8 || at + 8 > limit {
            return None;
        }
        let size = u64::from(be32(&h[..4]));
        let kind = [h[4], h[5], h[6], h[7]];
        let (body, end) = match size {
            0 => (at + 8, limit),
            1 => {
                if h.len() < 16 {
                    return None;
                }
                let big =
                    u64::from_be_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]);
                (at + 16, at.checked_add(big)?)
            }
            n if n < 8 => return None,
            n => (at + 8, at.checked_add(n)?),
        };
        (end <= limit && end >= body).then_some((kind, body, end))
    }

    fn mp4(f: &mut fs::File, tags: &mut Tags) {
        let Ok(len) = f.seek(SeekFrom::End(0)) else {
            return;
        };
        let mut at = 0u64;
        for _ in 0..4096 {
            let Some((kind, body, end)) = atom(f, at, len) else {
                return;
            };
            if &kind == b"moov" {
                if end - body <= MAX_TAG as u64 * 4 {
                    mp4_container(f, body, end, 0, tags);
                }
                return;
            }
            if end <= at {
                return;
            }
            at = end;
        }
    }

    fn mp4_container(f: &mut fs::File, from: u64, to: u64, depth: u32, tags: &mut Tags) {
        if depth > 6 {
            return;
        }
        let mut at = from;
        for _ in 0..100_000 {
            if at >= to {
                return;
            }
            let Some((kind, body, end)) = atom(f, at, to) else {
                return;
            };
            match &kind {
                b"udta" => mp4_container(f, body, end, depth + 1, tags),
                // `meta` is a full box: four bytes of version and flags first.
                b"meta" => mp4_container(f, body + 4, end, depth + 1, tags),
                b"ilst" => mp4_items(f, body, end, tags),
                _ => {}
            }
            if end <= at {
                return;
            }
            at = end;
        }
    }

    fn mp4_items(f: &mut fs::File, from: u64, to: u64, tags: &mut Tags) {
        let mut at = from;
        for _ in 0..10_000 {
            if at >= to {
                return;
            }
            let Some((kind, body, end)) = atom(f, at, to) else {
                return;
            };
            let slot = match &kind {
                [0xA9, b'A', b'R', b'T'] => Some(&mut tags.artist),
                b"aART" => Some(&mut tags.album_artist),
                [0xA9, b'w', b'r', b't'] => Some(&mut tags.composer),
                [0xA9, b'a', b'l', b'b'] => Some(&mut tags.album),
                _ => None,
            };
            if let Some(slot) = slot
                && let Some((k, dbody, dend)) = atom(f, body, end)
                && &k == b"data"
                && dend - dbody <= 64 * 1024
                && let Some(d) = read_at(f, dbody, (dend - dbody) as usize)
                && d.len() >= 8
                && d[3] == 1
            {
                // Version and flags (type 1 is UTF-8), a locale, then the text.
                Tags::put(slot, &String::from_utf8_lossy(&d[8..]));
            }
            if end <= at {
                return;
            }
            at = end;
        }
    }
}

/// Where and when a file is about, in coarse units. A position is kept
/// only as the centre of a grid cell (0.1 degrees, about 11 km, by
/// default) and a time only as a day, so the graph never holds an exact
/// place or moment - and both are read only when `--geo` or
/// `--timeline` asks for them, since even a cell is something a person
/// may not want to share.
///
/// Places: EXIF and XMP GPS in pictures; the points of GPX, TCX, KML
/// and GeoJSON files; a table's latitude and longitude columns when
/// together they span at most a degree; a column of `lat,lon` values.
/// Days: when a picture was taken; the `Date` of each mail message; the
/// start of each calendar event; when a PDF or an office document was
/// created.
mod place_time {
    use super::*;
    use std::io::{BufRead, BufReader};

    /// Most cells or days kept for one file.
    const MAX_PER_FILE: usize = 16;
    const MAX_DAYS_PER_FILE: usize = 40;
    /// Largest geo file read (bytes).
    const MAX_GEO_FILE: u64 = 32 * 1024 * 1024;

    /// The id of the grid cell holding a position: its centre.
    pub(super) fn cell(lat: f64, lon: f64, size: f64) -> Option<String> {
        if !(lat.is_finite() && lon.is_finite())
            || lat.abs() > 90.0
            || lon.abs() > 180.0
            || (lat == 0.0 && lon == 0.0)
            || !(size.is_finite() && size > 0.0 && size <= 10.0)
        {
            return None;
        }
        let decimals = (-size.log10()).ceil().max(0.0) as usize + 1;
        let centre = |v: f64| ((v / size + 1e-9).floor() + 0.5) * size;
        let clat = centre(lat).clamp(-90.0, 90.0);
        let clon = centre(lon).clamp(-180.0, 180.0);
        Some(format!("{clat:.decimals$},{clon:.decimals$}"))
    }

    fn top_by_count(counts: HashMap<String, u32>, cap: usize) -> Vec<String> {
        let mut v: Vec<(String, u32)> = counts.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        v.truncate(cap);
        let mut ids: Vec<String> = v.into_iter().map(|(id, _)| id).collect();
        ids.sort();
        ids
    }

    // ---- places ----

    pub(super) fn is_track_extension(ext: &str) -> bool {
        matches!(ext, "gpx" | "tcx" | "kml" | "geojson")
    }

    /// Cells of the points in a GPX, TCX, KML or GeoJSON file.
    pub(super) fn track_cells(path: &Path, ext: &str, size: f64) -> Vec<String> {
        let Ok(meta) = fs::metadata(path) else {
            return Vec::new();
        };
        if meta.len() > MAX_GEO_FILE {
            return Vec::new();
        }
        let Ok(bytes) = fs::read(path) else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut points: Vec<(f64, f64)> = Vec::new();
        match ext {
            "gpx" => attribute_points(&text, &mut points),
            "tcx" => tcx_points(&text, &mut points),
            "kml" => kml_points(&text, &mut points),
            _ => geojson_points(&text, &mut points),
        }
        let mut counts: HashMap<String, u32> = HashMap::new();
        for (lat, lon) in points {
            if let Some(c) = cell(lat, lon, size) {
                *counts.entry(c).or_insert(0) += 1;
            }
        }
        top_by_count(counts, MAX_PER_FILE)
    }

    fn number_after(text: &str, key: &str) -> Option<f64> {
        let at = text.find(key)? + key.len();
        let tail = &text[at..];
        let end = tail.find('"')?;
        tail[..end].trim().parse().ok()
    }

    /// GPX points: any tag carrying `lat="..."` and `lon="..."`.
    fn attribute_points(text: &str, out: &mut Vec<(f64, f64)>) {
        for tag in text.split('<').skip(1) {
            let tag = &tag[..tag.find('>').unwrap_or(tag.len()).min(300)];
            if let (Some(la), Some(lo)) =
                (number_after(tag, " lat=\""), number_after(tag, " lon=\""))
            {
                out.push((la, lo));
            }
        }
    }

    fn tcx_points(text: &str, out: &mut Vec<(f64, f64)>) {
        let mut rest = text;
        while let Some(a) = rest.find("<LatitudeDegrees>") {
            let after = &rest[a + 17..];
            let Some(end) = after.find('<') else {
                break;
            };
            let lat: Option<f64> = after[..end].trim().parse().ok();
            let Some(b) = after.find("<LongitudeDegrees>") else {
                break;
            };
            let tail = &after[b + 18..];
            let lon: Option<f64> = tail.find('<').and_then(|e| tail[..e].trim().parse().ok());
            if let (Some(la), Some(lo)) = (lat, lon) {
                out.push((la, lo));
            }
            rest = tail;
        }
    }

    /// KML `<coordinates>` hold `lon,lat[,alt]` separated by whitespace.
    fn kml_points(text: &str, out: &mut Vec<(f64, f64)>) {
        let mut rest = text;
        while let Some(a) = rest.find("<coordinates>") {
            let after = &rest[a + 13..];
            let Some(end) = after.find("</coordinates>") else {
                break;
            };
            for tuple in after[..end].split_whitespace() {
                let mut it = tuple.split(',');
                let lon: Option<f64> = it.next().and_then(|v| v.parse().ok());
                let lat: Option<f64> = it.next().and_then(|v| v.parse().ok());
                if let (Some(lo), Some(la)) = (lon, lat) {
                    out.push((la, lo));
                }
            }
            rest = &after[end..];
        }
    }

    /// GeoJSON positions: innermost arrays of two or three numbers after
    /// the first `"coordinates"`, as `[lon, lat(, altitude)]`.
    fn geojson_points(text: &str, out: &mut Vec<(f64, f64)>) {
        let Some(start) = text.find("\"coordinates\"") else {
            return;
        };
        let b = text.as_bytes();
        let mut i = start;
        while i < b.len() && out.len() < 2_000_000 {
            if b[i] == b'[' {
                // Try to read `[ number , number ( , number )? ]`.
                let mut j = i + 1;
                let mut nums: Vec<f64> = Vec::new();
                loop {
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    let s = j;
                    while j < b.len()
                        && (b[j].is_ascii_digit()
                            || matches!(b[j], b'-' | b'+' | b'.' | b'e' | b'E'))
                    {
                        j += 1;
                    }
                    let Some(n) = text[s..j].parse::<f64>().ok().filter(|_| j > s) else {
                        break;
                    };
                    nums.push(n);
                    while j < b.len() && b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < b.len() && b[j] == b',' && nums.len() < 3 {
                        j += 1;
                        continue;
                    }
                    break;
                }
                if (2..=3).contains(&nums.len()) && j < b.len() && b[j] == b']' {
                    out.push((nums[1], nums[0]));
                    i = j + 1;
                    continue;
                }
            }
            i += 1;
        }
    }

    fn canon(name: &str) -> String {
        canon_name(name)
    }

    /// Cells from the latitude and longitude columns of a table (when
    /// their values lie within a degree of each other) and from a column
    /// of `lat,lon` values.
    pub(super) fn table_cells(tables: &[(String, Vec<ColumnProfile>)], size: f64) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut add = |c: Option<String>| {
            if let Some(c) = c
                && !out.contains(&c)
                && out.len() < MAX_PER_FILE
            {
                out.push(c);
            }
        };
        for (_, cols) in tables {
            let find = |names: &[&str]| {
                cols.iter().find(|c| {
                    matches!(c.ideal_type.as_str(), "f64" | "i64")
                        && names.contains(&canon(&c.name).as_str())
                })
            };
            let lat = find(&[
                "lat",
                "latitude",
                "lat_deg",
                "latitude_deg",
                "gps_lat",
                "gps_latitude",
            ]);
            let lon = find(&[
                "lon",
                "lng",
                "long",
                "longitude",
                "lon_deg",
                "longitude_deg",
                "gps_lon",
                "gps_longitude",
            ]);
            if let (Some(la), Some(lo)) = (lat, lon)
                && let (Some(ls), Some(os)) = (&la.numeric_stats, &lo.numeric_stats)
                && ls.max - ls.min <= 1.0
                && os.max - os.min <= 1.0
                && ls.min.abs() <= 90.0
                && ls.max.abs() <= 90.0
                && os.min.abs() <= 180.0
                && os.max.abs() <= 180.0
            {
                add(cell(ls.median, os.median, size));
            }
            for c in cols {
                if c.ideal_type == "Geographic Coordinates" {
                    for v in &c.sample_values {
                        if let Some((a, b)) = v.split_once(',')
                            && let (Ok(la), Ok(lo)) =
                                (a.trim().parse::<f64>(), b.trim().parse::<f64>())
                        {
                            add(cell(la, lo, size));
                        }
                    }
                }
            }
        }
        out
    }

    // ---- days ----

    fn valid_day(y: u32, m: u32, d: u32) -> Option<String> {
        ((1900..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d))
            .then(|| format!("{y:04}-{m:02}-{d:02}"))
    }

    /// The calendar day of an RFC 5322 `Date:` value as written
    /// (`Mon, 15 Jan 2024 10:00:00 +0000`, the weekday and seconds optional).
    pub(super) fn mail_day(value: &str) -> Option<String> {
        const MONTHS: [&str; 12] = [
            "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
        ];
        let cleaned: String = value.split('(').next().unwrap_or("").replace(',', " ");
        let toks: Vec<&str> = cleaned.split_whitespace().collect();
        for w in toks.windows(3) {
            let Ok(d) = w[0].parse::<u32>() else {
                continue;
            };
            let month = w[1].to_ascii_lowercase();
            let Some(m) = MONTHS.iter().position(|x| month.starts_with(x)) else {
                continue;
            };
            // Two-digit years follow RFC 5322's obsolete rule.
            let y = match w[2].len() {
                4 => w[2].parse::<u32>().ok(),
                2 => w[2]
                    .parse::<u32>()
                    .ok()
                    .map(|y| if y < 50 { 2000 + y } else { 1900 + y }),
                _ => None,
            };
            if let Some(y) = y {
                return valid_day(y, m as u32 + 1, d);
            }
        }
        None
    }

    /// The days of the `Date:` headers of a mailbox or a message.
    pub(super) fn mail_days(path: &Path) -> Vec<String> {
        let Ok(f) = fs::File::open(path) else {
            return Vec::new();
        };
        let mut counts: HashMap<String, u32> = HashMap::new();
        let mut in_headers = true;
        let mut previous_blank = true;
        let mut seen = 0usize;
        let mut lines = BufReader::new(f).split(b'\n');
        while let Some(Ok(raw)) = lines.next() {
            let line = String::from_utf8_lossy(&raw);
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                in_headers = false;
                previous_blank = true;
                continue;
            }
            if previous_blank && line.starts_with("From ") {
                in_headers = true;
                previous_blank = false;
                continue;
            }
            previous_blank = false;
            if in_headers && line.len() > 5 && line.as_bytes()[..5].eq_ignore_ascii_case(b"date:") {
                seen += 1;
                if let Some(day) = mail_day(&line[5..]) {
                    *counts.entry(day).or_insert(0) += 1;
                }
                in_headers = false;
                if seen > 200_000 {
                    break;
                }
            }
        }
        top_by_count(counts, MAX_DAYS_PER_FILE)
    }

    /// The days of the `DTSTART` of each event in an iCalendar file.
    pub(super) fn ics_days(path: &Path) -> Vec<String> {
        let Ok(f) = fs::File::open(path) else {
            return Vec::new();
        };
        let mut counts: HashMap<String, u32> = HashMap::new();
        for raw in BufReader::new(f).split(b'\n').map_while(|r| r.ok()) {
            let line = String::from_utf8_lossy(&raw);
            let line = line.trim_end_matches('\r');
            let upper = line.get(..7).map(str::to_ascii_uppercase);
            if upper.as_deref() != Some("DTSTART") {
                continue;
            }
            let Some((_, value)) = line.split_once(':') else {
                continue;
            };
            let digits: String = value.chars().take(8).collect();
            if digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_digit()) {
                let (y, m, d) = (
                    digits[..4].parse().unwrap_or(0),
                    digits[4..6].parse().unwrap_or(0),
                    digits[6..8].parse().unwrap_or(0),
                );
                if let Some(day) = valid_day(y, m, d) {
                    *counts.entry(day).or_insert(0) += 1;
                }
            }
        }
        top_by_count(counts, MAX_DAYS_PER_FILE)
    }

    /// A PDF `D:20240309142211+01'00'`, or an ISO timestamp, as a day.
    pub(super) fn created_day(value: &str) -> Option<String> {
        let v = value.trim();
        let v = v.strip_prefix("D:").unwrap_or(v);
        let digits: String = v.chars().take_while(char::is_ascii_digit).collect();
        if digits.len() >= 8 {
            return valid_day(
                digits[..4].parse().ok()?,
                digits[4..6].parse().ok()?,
                digits[6..8].parse().ok()?,
            );
        }
        let b = v.as_bytes();
        if b.len() >= 10 && b[4] == b'-' && b[7] == b'-' {
            return valid_day(
                v[..4].parse().ok()?,
                v[5..7].parse().ok()?,
                v[8..10].parse().ok()?,
            );
        }
        None
    }
}

/// A perceptual hash of a picture, to find copies that are not
/// byte-identical: a resized, recompressed or re-saved image. The
/// picture is cut to nine by eight cells of average brightness and each
/// cell is compared with its right neighbour (a "difference hash", 64
/// bits). PNG is decoded in full, row by row, whatever the colour type,
/// bit depth or interlacing. JPEG is decoded only as far as the DC
/// coefficient of each luma block - an eighth-size picture - so the
/// AC coefficients are read to be skipped and never transformed. No
/// picture is held in memory beyond one row (PNG) or one DC value per
/// block (JPEG). A picture that is smaller than 32 pixels a side, flat,
/// too large (over 400 million pixels), or in a form not handled
/// (arithmetic-coded, 12-bit, lossless or CMYK/RGB JPEG; anything but
/// PNG and JPEG) has no hash.
mod image_hash {
    use super::*;
    use std::io::{BufReader, Read};

    const COLS: usize = 9;
    const ROWS: usize = 8;
    const MIN_SIDE: usize = 32;
    const MAX_PIXELS: u64 = 400_000_000;

    pub(super) fn is_hashable_extension(ext: &str) -> bool {
        matches!(ext, "png" | "jpg" | "jpeg" | "jpe" | "jfif")
    }

    /// Where a decoder puts the brightness it finds.
    pub(super) trait Plane {
        fn put(&mut self, x: usize, y: usize, luma: u8);
    }

    /// The nine-by-eight grid of average brightness.
    pub(super) struct Grid {
        w: usize,
        h: usize,
        xcell: Vec<u8>,
        ycell: Vec<u8>,
        sum: [u64; COLS * ROWS],
        count: [u64; COLS * ROWS],
    }

    impl Grid {
        fn new(w: usize, h: usize) -> Option<Grid> {
            if w < COLS || h < ROWS {
                return None;
            }
            Some(Grid {
                w,
                h,
                xcell: (0..w).map(|x| (x * COLS / w) as u8).collect(),
                ycell: (0..h).map(|y| (y * ROWS / h) as u8).collect(),
                sum: [0; COLS * ROWS],
                count: [0; COLS * ROWS],
            })
        }

        /// The 64-bit difference hash, or `None` for a flat picture.
        fn hash(&self) -> Option<u64> {
            let mut mean = [0f64; COLS * ROWS];
            for (c, m) in mean.iter_mut().enumerate() {
                if self.count[c] == 0 {
                    return None;
                }
                *m = self.sum[c] as f64 / self.count[c] as f64;
            }
            let lo = mean.iter().cloned().fold(f64::MAX, f64::min);
            let hi = mean.iter().cloned().fold(f64::MIN, f64::max);
            if hi - lo < 8.0 {
                return None;
            }
            let mut bits = 0u64;
            for r in 0..ROWS {
                for c in 0..COLS - 1 {
                    bits <<= 1;
                    if mean[r * COLS + c] > mean[r * COLS + c + 1] {
                        bits |= 1;
                    }
                }
            }
            (8..=56).contains(&bits.count_ones()).then_some(bits)
        }
    }

    impl Plane for Grid {
        fn put(&mut self, x: usize, y: usize, luma: u8) {
            if x < self.w && y < self.h {
                let c = usize::from(self.ycell[y]) * COLS + usize::from(self.xcell[x]);
                self.sum[c] += u64::from(luma);
                self.count[c] += 1;
            }
        }
    }

    /// The whole plane, for tests.
    pub(super) struct Collect {
        pub(super) w: usize,
        pub(super) h: usize,
        pub(super) data: Vec<u8>,
    }

    impl Plane for Collect {
        fn put(&mut self, x: usize, y: usize, luma: u8) {
            if x < self.w && y < self.h {
                self.data[y * self.w + x] = luma;
            }
        }
    }

    /// ITU-R 601 luma, as Pillow computes it.
    fn luma(r: u8, g: u8, b: u8) -> u8 {
        ((u32::from(r) * 19595 + u32::from(g) * 38470 + u32::from(b) * 7471 + 0x8000) >> 16) as u8
    }

    pub(super) fn hash(path: &Path) -> Option<u64> {
        decode_into(path, Grid::new)?.hash()
    }

    /// The luma plane as the hash sees it: pixels for a PNG, one value
    /// per 8x8 block for a JPEG. For tests and `oracles images-check` (tools/oracles).
    pub(super) fn plane(path: &Path) -> Option<Collect> {
        decode_into(path, |w, h| {
            Some(Collect {
                w,
                h,
                data: vec![0; w * h],
            })
        })
    }

    /// Reads the picture at `path`, asks `begin(w, h)` for the plane to
    /// fill (with its size), and fills it.
    fn decode_into<P: Plane>(
        path: &Path,
        begin: impl FnOnce(usize, usize) -> Option<P>,
    ) -> Option<P> {
        let f = fs::File::open(path).ok()?;
        let mut r = BufReader::with_capacity(64 * 1024, f);
        let mut sig = [0u8; 8];
        r.read_exact(&mut sig).ok()?;
        if sig == *b"\x89PNG\r\n\x1a\n" {
            png(&mut r, begin)
        } else if sig[..3] == [0xFF, 0xD8, 0xFF] {
            // Put back the bytes read past the start of the JPEG.
            let rest = std::io::Cursor::new(sig[..].to_vec()).chain(r);
            jpeg(rest, begin)
        } else {
            None
        }
    }

    // ---- PNG ----

    /// The data of consecutive IDAT chunks as one stream.
    struct Idat<R: Read> {
        r: R,
        remaining: u32,
        done: bool,
    }

    impl<R: Read> Read for Idat<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            while self.remaining == 0 {
                if self.done {
                    return Ok(0);
                }
                // The chunk's CRC, then the next chunk's header.
                let mut head = [0u8; 12];
                self.r.read_exact(&mut head)?;
                let len = u32::from_be_bytes([head[4], head[5], head[6], head[7]]);
                if &head[8..12] == b"IDAT" {
                    self.remaining = len;
                } else {
                    self.done = true;
                }
            }
            let n = buf.len().min(self.remaining as usize);
            let got = self.r.read(&mut buf[..n])?;
            self.remaining -= got as u32;
            Ok(got)
        }
    }

    struct Pass {
        x0: usize,
        y0: usize,
        dx: usize,
        dy: usize,
        w: usize,
        h: usize,
    }

    /// Defilters rows as they arrive and turns each into luma values.
    struct Rows<'a, P: Plane> {
        color: u8,
        depth: usize,
        palette: Vec<[u8; 3]>,
        passes: Vec<Pass>,
        pass: usize,
        row_in_pass: usize,
        prev: Vec<u8>,
        buf: Vec<u8>,
        bpp: usize,
        plane: &'a mut P,
        /// Set when data arrives after the last row. The write then fails,
        /// which ends the inflation: a stream can go on long after the
        /// picture (up to about 1,000 bytes for each byte of the file), and
        /// all of it was inflated and thrown away.
        past_end: bool,
    }

    impl<P: Plane> Rows<'_, P> {
        fn channels(color: u8) -> usize {
            match color {
                0 | 3 => 1,
                4 => 2,
                2 => 3,
                _ => 4,
            }
        }

        fn row_bytes(&self, width: usize) -> usize {
            (width * Self::channels(self.color) * self.depth).div_ceil(8)
        }

        fn start_pass(&mut self) {
            while self.pass < self.passes.len() {
                let p = &self.passes[self.pass];
                if p.w > 0 && p.h > 0 {
                    let n = self.row_bytes(p.w);
                    self.prev = vec![0; n];
                    self.buf = Vec::with_capacity(n + 1);
                    self.row_in_pass = 0;
                    return;
                }
                self.pass += 1;
            }
        }

        fn finished(&self) -> bool {
            self.pass >= self.passes.len()
        }

        fn row_done(&mut self) {
            let n = self.buf.len() - 1;
            let filter = self.buf[0];
            let bpp = self.bpp;
            let mut row = self.buf.split_off(1);
            self.buf.clear();
            for i in 0..n {
                let a = if i >= bpp { i32::from(row[i - bpp]) } else { 0 };
                let b = i32::from(self.prev[i]);
                let c = if i >= bpp {
                    i32::from(self.prev[i - bpp])
                } else {
                    0
                };
                let add = match filter {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => (a + b) / 2,
                    4 => {
                        let p = a + b - c;
                        let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                        if pa <= pb && pa <= pc {
                            a
                        } else if pb <= pc {
                            b
                        } else {
                            c
                        }
                    }
                    _ => 0,
                };
                row[i] = (i32::from(row[i]) + add) as u8;
            }
            let p = &self.passes[self.pass];
            let (x0, y0, dx, dy, w) = (p.x0, p.y0, p.dx, p.dy, p.w);
            let y = y0 + self.row_in_pass * dy;
            for i in 0..w {
                let l = self.pixel(&row, i);
                self.plane.put(x0 + i * dx, y, l);
            }
            self.prev = row;
            self.row_in_pass += 1;
            if self.row_in_pass >= self.passes[self.pass].h {
                self.pass += 1;
                self.start_pass();
            }
        }

        fn sample(&self, row: &[u8], index: usize) -> u32 {
            match self.depth {
                16 => u32::from(row[index * 2]),
                8 => u32::from(row[index]),
                d => {
                    let bit = index * d;
                    let shift = 8 - d - (bit % 8);
                    u32::from((row[bit / 8] >> shift) & ((1u8 << d) - 1))
                }
            }
        }

        fn pixel(&self, row: &[u8], i: usize) -> u8 {
            let ch = Self::channels(self.color);
            match self.color {
                0 | 4 => {
                    let v = self.sample(row, i * ch);
                    if self.depth < 8 {
                        (v * 255 / ((1 << self.depth) - 1)) as u8
                    } else {
                        v as u8
                    }
                }
                3 => {
                    let idx = self.sample(row, i) as usize;
                    // A 16-bit sample has no palette, and a bad index is black.
                    let [r, g, b] = self.palette.get(idx).copied().unwrap_or([0, 0, 0]);
                    luma(r, g, b)
                }
                _ => {
                    let r = self.sample(row, i * ch) as u8;
                    let g = self.sample(row, i * ch + 1) as u8;
                    let b = self.sample(row, i * ch + 2) as u8;
                    luma(r, g, b)
                }
            }
        }
    }

    impl<P: Plane> std::io::Write for Rows<'_, P> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            let mut rest = data;
            while !rest.is_empty() && !self.finished() {
                let want = self.row_bytes(self.passes[self.pass].w) + 1 - self.buf.len();
                let take = want.min(rest.len());
                self.buf.extend_from_slice(&rest[..take]);
                rest = &rest[take..];
                if self.buf.len() == self.row_bytes(self.passes[self.pass].w) + 1 {
                    self.row_done();
                }
            }
            if !rest.is_empty() {
                self.past_end = true;
                return Err(std::io::Error::other("data after the last row"));
            }
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn png<R: Read, P: Plane>(
        r: &mut R,
        begin: impl FnOnce(usize, usize) -> Option<P>,
    ) -> Option<P> {
        let mut palette: Vec<[u8; 3]> = Vec::new();
        let mut header: Option<(usize, usize, u8, u8, bool)> = None;
        let first_len = loop {
            let mut head = [0u8; 8];
            r.read_exact(&mut head).ok()?;
            let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
            match &head[4..8] {
                b"IHDR" if len == 13 => {
                    let mut h = [0u8; 13];
                    r.read_exact(&mut h).ok()?;
                    let w = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
                    let ht = u32::from_be_bytes([h[4], h[5], h[6], h[7]]) as usize;
                    if h[10] != 0 || h[11] != 0 || h[12] > 1 || w == 0 || ht == 0 {
                        return None;
                    }
                    let ok = match h[9] {
                        0 => matches!(h[8], 1 | 2 | 4 | 8 | 16),
                        3 => matches!(h[8], 1 | 2 | 4 | 8),
                        2 | 4 | 6 => matches!(h[8], 8 | 16),
                        _ => false,
                    };
                    if !ok || (w as u64) * (ht as u64) > MAX_PIXELS {
                        return None;
                    }
                    header = Some((w, ht, h[8], h[9], h[12] == 1));
                    let mut crc = [0u8; 4];
                    r.read_exact(&mut crc).ok()?;
                }
                b"PLTE" if len % 3 == 0 && len <= 768 => {
                    let mut p = vec![0u8; len as usize];
                    r.read_exact(&mut p).ok()?;
                    palette = p.as_chunks::<3>().0.to_vec();
                    let mut crc = [0u8; 4];
                    r.read_exact(&mut crc).ok()?;
                }
                b"IDAT" => break len,
                b"IEND" => return None,
                _ => {
                    std::io::copy(&mut r.take(u64::from(len) + 4), &mut std::io::sink()).ok()?;
                }
            }
        };
        let (w, h, depth, color, interlaced) = header?;
        if w < MIN_SIDE || h < MIN_SIDE {
            return None;
        }
        let mut plane = begin(w, h)?;
        let passes: Vec<Pass> = if interlaced {
            [
                (0, 0, 8, 8),
                (4, 0, 8, 8),
                (0, 4, 4, 8),
                (2, 0, 4, 4),
                (0, 2, 2, 4),
                (1, 0, 2, 2),
                (0, 1, 1, 2),
            ]
            .iter()
            .map(|&(x0, y0, dx, dy)| Pass {
                x0,
                y0,
                dx,
                dy,
                w: if w > x0 { (w - x0).div_ceil(dx) } else { 0 },
                h: if h > y0 { (h - y0).div_ceil(dy) } else { 0 },
            })
            .collect()
        } else {
            vec![Pass {
                x0: 0,
                y0: 0,
                dx: 1,
                dy: 1,
                w,
                h,
            }]
        };
        let depth = usize::from(depth);
        let mut rows = Rows {
            color,
            depth,
            palette,
            passes,
            pass: 0,
            row_in_pass: 0,
            prev: Vec::new(),
            buf: Vec::new(),
            bpp: (Rows::<P>::channels(color) * depth).div_ceil(8).max(1),
            plane: &mut plane,
            past_end: false,
        };
        rows.start_pass();
        let mut idat = Idat {
            r,
            remaining: first_len,
            done: false,
        };
        // The zlib header: deflate, 32 KiB window, no preset dictionary.
        let mut z = [0u8; 2];
        idat.read_exact(&mut z).ok()?;
        if z[0] & 0x0F != 8
            || z[1] & 0x20 != 0
            || (u32::from(z[0]) * 256 + u32::from(z[1])) % 31 != 0
        {
            return None;
        }
        let inflated = {
            let mut sink = GzipStreamSink::new(&mut rows);
            inflate_to(&mut idat, &mut sink).and_then(|()| sink.finish().map(|_| ()))
        };
        // The one error that is not a fault: the rows refused data after
        // the last row, and the picture is complete.
        if inflated.is_err() && !rows.past_end {
            return None;
        }
        let complete = rows.finished();
        complete.then_some(plane)
    }

    // ---- JPEG ----

    struct Huffman {
        mincode: [i32; 17],
        maxcode: [i32; 17],
        valptr: [i32; 17],
        vals: Vec<u8>,
    }

    impl Huffman {
        fn new(counts: &[u8; 16], vals: Vec<u8>) -> Option<Huffman> {
            let mut h = Huffman {
                mincode: [0; 17],
                maxcode: [-1; 17],
                valptr: [0; 17],
                vals,
            };
            let (mut code, mut k) = (0i32, 0i32);
            for l in 1..=16usize {
                let n = i32::from(counts[l - 1]);
                h.valptr[l] = k;
                h.mincode[l] = code;
                code += n;
                k += n;
                if n > 0 {
                    h.maxcode[l] = code - 1;
                }
                if code > (1 << l) {
                    return None;
                }
                code <<= 1;
            }
            (k as usize <= h.vals.len()).then_some(h)
        }
    }

    /// The entropy-coded bits of a scan: byte stuffing undone, and a
    /// marker met on the way is held (zeros are read after it).
    struct Bits<'a, R: Read> {
        r: &'a mut R,
        acc: u32,
        n: u32,
        marker: Option<u8>,
        /// How many of the `n` bits in `acc` came from the file. The rest
        /// are the zeros read after a marker or the end of the file.
        real: u32,
        /// Bytes of the scan read from the file.
        read: usize,
    }

    /// Blocks that a file may decode from zero bits after its data runs
    /// out, on top of 8 for each byte of scan data that it has.
    const PADDED_BLOCKS: usize = 4096;

    impl<R: Read> Bits<'_, R> {
        fn new(r: &mut R) -> Bits<'_, R> {
            Bits {
                r,
                acc: 0,
                n: 0,
                marker: None,
                real: 0,
                read: 0,
            }
        }

        fn byte(&mut self) -> Option<u8> {
            let mut b = [0u8; 1];
            self.r.read_exact(&mut b).ok()?;
            self.read += 1;
            Some(b[0])
        }

        fn fill(&mut self) {
            while self.n <= 24 {
                let (b, real) = if self.marker.is_some() {
                    (0, false)
                } else {
                    match self.byte() {
                        None => {
                            self.marker = Some(0xD9);
                            (0, false)
                        }
                        Some(0xFF) => {
                            let mut next = self.byte();
                            while next == Some(0xFF) {
                                next = self.byte();
                            }
                            match next {
                                Some(0) => (0xFF, true),
                                Some(m) => {
                                    self.marker = Some(m);
                                    (0, false)
                                }
                                None => {
                                    self.marker = Some(0xD9);
                                    (0, false)
                                }
                            }
                        }
                        Some(b) => (b, true),
                    }
                };
                self.acc |= u32::from(b) << (24 - self.n);
                self.n += 8;
                if real {
                    self.real += 8;
                }
            }
        }

        /// Whether every bit left to read is a zero after the end of the
        /// data. A block of a valid scan never starts so: it has at least
        /// one bit of its own.
        fn exhausted(&self) -> bool {
            self.marker.is_some() && self.real == 0
        }

        fn bits(&mut self, count: u32) -> u32 {
            if count == 0 {
                return 0;
            }
            if self.n < count {
                self.fill();
            }
            let v = self.acc >> (32 - count);
            self.acc <<= count;
            self.n -= count;
            self.real = self.real.saturating_sub(count);
            v
        }

        fn symbol(&mut self, h: &Huffman) -> Option<u8> {
            let mut code = 0i32;
            for l in 1..=16usize {
                code = (code << 1) | self.bits(1) as i32;
                if h.maxcode[l] >= 0 && code <= h.maxcode[l] {
                    let at = h.valptr[l] + code - h.mincode[l];
                    return h.vals.get(usize::try_from(at).ok()?).copied();
                }
            }
            None
        }

        /// Reads `s` bits as a signed value (JPEG's "extend").
        fn extend(&mut self, s: u32) -> i32 {
            if s == 0 {
                return 0;
            }
            let v = self.bits(s) as i32;
            if v < (1 << (s - 1)) {
                v - (1 << s) + 1
            } else {
                v
            }
        }

        /// After a restart interval: drop the partial byte, find the RSTn.
        fn restart(&mut self) -> bool {
            self.acc = 0;
            self.n = 0;
            self.real = 0;
            while self.marker.is_none() {
                match self.byte() {
                    None => return false,
                    Some(0xFF) => {
                        let mut next = self.byte();
                        while next == Some(0xFF) {
                            next = self.byte();
                        }
                        match next {
                            Some(0) => {}
                            Some(m) => self.marker = Some(m),
                            None => return false,
                        }
                    }
                    Some(_) => {}
                }
            }
            match self.marker {
                Some(m) if (0xD0..=0xD7).contains(&m) => {
                    self.marker = None;
                    true
                }
                _ => false,
            }
        }

        /// The marker that ends this scan.
        fn finish(&mut self) -> Option<u8> {
            self.acc = 0;
            self.n = 0;
            self.real = 0;
            loop {
                if let Some(m) = self.marker.take() {
                    // A restart marker inside a scan we are skipping.
                    if (0xD0..=0xD7).contains(&m) {
                        continue;
                    }
                    return Some(m);
                }
                if self.byte()? == 0xFF {
                    let mut next = self.byte()?;
                    while next == 0xFF {
                        next = self.byte()?;
                    }
                    if next != 0 {
                        self.marker = Some(next);
                    }
                }
            }
        }
    }

    struct Frame {
        width: usize,
        height: usize,
        progressive: bool,
        /// id, horizontal and vertical sampling, quantization table.
        comps: Vec<(u8, usize, usize, usize)>,
    }

    impl Frame {
        fn hmax(&self) -> usize {
            self.comps.iter().map(|c| c.1).max().unwrap_or(1)
        }

        fn vmax(&self) -> usize {
            self.comps.iter().map(|c| c.2).max().unwrap_or(1)
        }

        /// Blocks across and down of component `i`.
        fn blocks(&self, i: usize) -> (usize, usize) {
            let (_, h, v, _) = self.comps[i];
            let w = (self.width * h).div_ceil(self.hmax());
            let ht = (self.height * v).div_ceil(self.vmax());
            (w.div_ceil(8), ht.div_ceil(8))
        }
    }

    fn segment<R: Read>(r: &mut R) -> Option<Vec<u8>> {
        let mut len = [0u8; 2];
        r.read_exact(&mut len).ok()?;
        let n = usize::from(u16::from_be_bytes(len)).checked_sub(2)?;
        let mut buf = vec![0u8; n];
        r.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    fn jpeg<R: Read, P: Plane>(
        input: R,
        begin: impl FnOnce(usize, usize) -> Option<P>,
    ) -> Option<P> {
        let mut r = BufReader::with_capacity(64 * 1024, input);
        let mut soi = [0u8; 2];
        r.read_exact(&mut soi).ok()?;
        if soi != [0xFF, 0xD8] {
            return None;
        }
        let mut quant: [[u32; 64]; 4] = [[0; 64]; 4];
        let mut dc: [Option<Huffman>; 4] = [None, None, None, None];
        let mut ac: [Option<Huffman>; 4] = [None, None, None, None];
        let mut restart = 0usize;
        let mut frame: Option<Frame> = None;
        let mut adobe_transform: Option<u8> = None;
        // One DC value per block of the first component; `i32::MIN` is unread.
        let mut luma_dc: Vec<i32> = Vec::new();
        let mut pending: Option<u8> = None;
        // Bytes of scan data read in the scans so far, and the blocks
        // decoded from zero bits after the data of a scan ran out.
        let mut scan_read = 0usize;
        let mut padded = 0usize;
        loop {
            let m = match pending.take() {
                Some(m) => m,
                None => {
                    let mut b = [0u8; 1];
                    loop {
                        r.read_exact(&mut b).ok()?;
                        if b[0] == 0xFF {
                            break;
                        }
                    }
                    loop {
                        r.read_exact(&mut b).ok()?;
                        if b[0] != 0xFF {
                            break;
                        }
                    }
                    b[0]
                }
            };
            match m {
                0 | 1 | 0xD0..=0xD7 | 0xD8 => {}
                0xD9 => break,
                0xC0..=0xC2 => {
                    let s = segment(&mut r)?;
                    if s.len() < 6 || s[0] != 8 || frame.is_some() {
                        return None;
                    }
                    let height = usize::from(u16::from_be_bytes([s[1], s[2]]));
                    let width = usize::from(u16::from_be_bytes([s[3], s[4]]));
                    let n = usize::from(s[5]);
                    if height == 0
                        || width == 0
                        || !(n == 1 || n == 3)
                        || s.len() < 6 + 3 * n
                        || (width as u64) * (height as u64) > MAX_PIXELS
                    {
                        return None;
                    }
                    let mut comps = Vec::new();
                    for i in 0..n {
                        let c = &s[6 + 3 * i..9 + 3 * i];
                        let (h, v, tq) = (
                            usize::from(c[1] >> 4),
                            usize::from(c[1] & 15),
                            usize::from(c[2]),
                        );
                        if !(1..=4).contains(&h) || !(1..=4).contains(&v) || tq > 3 {
                            return None;
                        }
                        comps.push((c[0], h, v, tq));
                    }
                    // RGB stored as is: the first component is not brightness.
                    if n == 3
                        && (adobe_transform == Some(0)
                            || comps.iter().map(|c| c.0).collect::<Vec<_>>() == b"RGB")
                    {
                        return None;
                    }
                    let f = Frame {
                        width,
                        height,
                        progressive: m == 0xC2,
                        comps,
                    };
                    let (bw, bh) = f.blocks(0);
                    luma_dc = vec![i32::MIN; bw * bh];
                    frame = Some(f);
                }
                0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
                0xC4 => {
                    let s = segment(&mut r)?;
                    let mut at = 0;
                    while at + 17 <= s.len() {
                        let class = s[at] >> 4;
                        let id = usize::from(s[at] & 15);
                        let mut counts = [0u8; 16];
                        counts.copy_from_slice(&s[at + 1..at + 17]);
                        let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
                        let vals = s.get(at + 17..at + 17 + total)?.to_vec();
                        at += 17 + total;
                        if id > 3 || class > 1 {
                            return None;
                        }
                        let table = Huffman::new(&counts, vals)?;
                        if class == 0 {
                            dc[id] = Some(table);
                        } else {
                            ac[id] = Some(table);
                        }
                    }
                }
                0xDB => {
                    let s = segment(&mut r)?;
                    let mut at = 0;
                    while at < s.len() {
                        let wide = s[at] >> 4;
                        let id = usize::from(s[at] & 15);
                        at += 1;
                        if id > 3 || wide > 1 {
                            return None;
                        }
                        for slot in quant[id].iter_mut() {
                            let v = if wide == 1 {
                                let b = s.get(at..at + 2)?;
                                at += 2;
                                u32::from(u16::from_be_bytes([b[0], b[1]]))
                            } else {
                                let b = *s.get(at)?;
                                at += 1;
                                u32::from(b)
                            };
                            *slot = v;
                        }
                    }
                }
                0xDD => {
                    let s = segment(&mut r)?;
                    restart = usize::from(u16::from_be_bytes([*s.first()?, *s.get(1)?]));
                }
                0xEE => {
                    let s = segment(&mut r)?;
                    if s.len() >= 12 && &s[..5] == b"Adobe" {
                        adobe_transform = Some(s[11]);
                    }
                }
                0xDA => {
                    let s = segment(&mut r)?;
                    let f = frame.as_ref()?;
                    let n = usize::from(*s.first()?);
                    if n == 0 || n > 4 || s.len() < 1 + 2 * n + 3 {
                        return None;
                    }
                    let mut scan: Vec<(usize, usize, usize)> = Vec::new(); // comp, dc, ac
                    for i in 0..n {
                        let id = s[1 + 2 * i];
                        let tables = s[2 + 2 * i];
                        let ci = f.comps.iter().position(|c| c.0 == id)?;
                        scan.push((ci, usize::from(tables >> 4), usize::from(tables & 15)));
                    }
                    let (ss, se, a) = (s[1 + 2 * n], s[2 + 2 * n], s[3 + 2 * n]);
                    let (ah, al) = (a >> 4, u32::from(a & 15));
                    let mut bits = Bits::new(&mut r);
                    // A progressive file sends the DC values first (cut to fewer bits
                    // when `al` is not 0) and the missing bits in later scans.
                    let reads_dc = if f.progressive { ss == 0 } else { true };
                    if reads_dc && scan.iter().any(|&(ci, _, _)| ci == 0) {
                        if !f.progressive && se != 63 && ss != 0 {
                            return None;
                        }
                        scan_dc(
                            f,
                            &scan,
                            &dc,
                            &ac,
                            f.progressive,
                            if f.progressive && ah > 0 {
                                Some(al)
                            } else {
                                None
                            },
                            if f.progressive { al } else { 0 },
                            restart,
                            &quant,
                            &mut bits,
                            &mut luma_dc,
                            (scan_read, &mut padded),
                        )?;
                    }
                    pending = bits.finish();
                    scan_read += bits.read;
                    pending?;
                }
                0xE0..=0xED | 0xEF | 0xFE | 0xC8 | 0xCC | 0xDC..=0xDF | 0xF0..=0xFD => {
                    segment(&mut r)?;
                }
                _ => return None,
            }
        }
        let f = frame?;
        let (bw, bh) = f.blocks(0);
        if luma_dc.contains(&i32::MIN) {
            return None;
        }
        let mut plane = begin(bw, bh)?;
        // 64 bits: a DC value and a 16-bit quantizer can overflow 32.
        let q0 = i64::from(quant[f.comps[0].3][0]);
        for by in 0..bh {
            for bx in 0..bw {
                let mean = ((i64::from(luma_dc[by * bw + bx]) * q0 + 4) >> 3) + 128;
                plane.put(bx, by, mean.clamp(0, 255) as u8);
            }
        }
        Some(plane)
    }

    /// Decodes one scan, keeping the DC value of every luma block. In a
    /// sequential scan the AC coefficients are read and thrown away; a
    /// progressive DC scan has none.
    #[allow(clippy::too_many_arguments)]
    fn scan_dc<R: Read>(
        f: &Frame,
        scan: &[(usize, usize, usize)],
        dc: &[Option<Huffman>; 4],
        ac: &[Option<Huffman>; 4],
        progressive: bool,
        refine: Option<u32>,
        al: u32,
        restart: usize,
        quant: &[[u32; 64]; 4],
        bits: &mut Bits<'_, R>,
        luma_dc: &mut [i32],
        (read_before, padded): (usize, &mut usize),
    ) -> Option<()> {
        let _ = quant;
        let (bw0, bh0) = f.blocks(0);
        let mut pred = vec![0i32; scan.len()];
        // The units of the scan: (blocks per MCU for each component) x MCUs.
        let (mcus_x, mcus_y) = if scan.len() == 1 {
            f.blocks(scan[0].0)
        } else {
            (
                f.width.div_ceil(8 * f.hmax()),
                f.height.div_ceil(8 * f.vmax()),
            )
        };
        let mut counter = 0usize;
        // The DC difference that a block read from zero bits gives, for each
        // component of the scan: the same for every such block, because
        // the bits and the tables are the same.
        let mut zero_block: Vec<Option<i32>> = vec![None; scan.len()];
        for my in 0..mcus_y {
            for mx in 0..mcus_x {
                if restart > 0 && counter > 0 && counter.is_multiple_of(restart) {
                    if !bits.restart() {
                        return Some(());
                    }
                    pred.iter_mut().for_each(|p| *p = 0);
                }
                counter += 1;
                for (si, &(ci, dt, at)) in scan.iter().enumerate() {
                    let (_, ch, cv, _) = f.comps[ci];
                    let (nh, nv) = if scan.len() == 1 { (1, 1) } else { (ch, cv) };
                    for v in 0..nv {
                        for h in 0..nh {
                            let zeros = bits.exhausted();
                            if zeros {
                                // The data ran out before this block. The
                                // rest of the picture is decoded from zero
                                // bits, as libjpeg does for a cut file. But
                                // the header can ask for 400 million
                                // pixels and the file can hold many scans,
                                // so this work has a limit that grows with
                                // the data read: a 12 KB file took 5 s.
                                *padded += 1;
                                if *padded > PADDED_BLOCKS + 8 * (read_before + bits.read) {
                                    return None;
                                }
                            }
                            if let Some(bit_at) = refine {
                                // One more bit of this block's DC value.
                                let bit = bits.bits(1) as i32;
                                if ci == 0 {
                                    let (bx, by) = (mx * nh + h, my * nv + v);
                                    if bx < bw0 && by < bh0 {
                                        luma_dc[by * bw0 + bx] |= bit << bit_at;
                                    }
                                }
                                continue;
                            }
                            let cached = if zeros { zero_block[si] } else { None };
                            let diff = match cached {
                                Some(diff) => diff,
                                None => {
                                    let dctab = dc.get(dt)?.as_ref()?;
                                    let t = u32::from(bits.symbol(dctab)?);
                                    if t > 16 {
                                        return None;
                                    }
                                    bits.extend(t)
                                }
                            };
                            // Saturating: a hostile table can give a
                            // difference of -65,535 for each block, and
                            // 32,769 of them overflowed (a panic in a
                            // debug build).
                            pred[si] = pred[si].saturating_add(diff);
                            if ci == 0 {
                                let (bx, by) = (mx * nh + h, my * nv + v);
                                if bx < bw0 && by < bh0 {
                                    luma_dc[by * bw0 + bx] = if progressive {
                                        pred[si] << al
                                    } else {
                                        pred[si]
                                    };
                                }
                            }
                            if cached.is_some() {
                                // The AC part read from zero bits ended
                                // the same way the first time.
                                continue;
                            }
                            if !progressive {
                                let actab = ac.get(at)?.as_ref()?;
                                let mut k = 1;
                                while k < 64 {
                                    let rs = bits.symbol(actab)?;
                                    let (r, s) = (usize::from(rs >> 4), u32::from(rs & 15));
                                    if s == 0 {
                                        if r == 15 {
                                            k += 16;
                                            continue;
                                        }
                                        break;
                                    }
                                    k += r;
                                    bits.bits(s);
                                    k += 1;
                                }
                            }
                            if zeros {
                                zero_block[si] = Some(diff);
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }
}

/// Who took a photo and with what, read from the file's own EXIF and
/// XMP: JPEG (APP1), PNG (`eXIf`, `tEXt`, `iTXt`), WebP (`EXIF`,
/// `XMP `) and TIFF and the TIFF-based raw formats (the first image's
/// directory). Found by the file's leading bytes, never its name. What
/// is read: the photographer (EXIF `Artist` and Windows `XPAuthor`, XMP
/// `dc:creator`, a PNG `Author` text) and the camera (EXIF `Make` and
/// `Model`, or the same two in XMP). Nothing else is read - in
/// particular not the GPS position or the capture time. Every length,
/// offset and count is checked against what is actually there, a
/// segment is capped at 1 MiB, and anything unreadable is left out, so
/// a damaged file gives fewer facts and never a failure.
mod image_meta {
    use super::*;
    use std::io::{Cursor, Read, Seek, SeekFrom};

    const MAX_SEGMENT: u64 = 1 << 20;
    const MAX_CHUNKS: usize = 100_000;

    /// File extensions whose content is looked at for EXIF/XMP.
    pub(super) fn is_image_extension(ext: &str) -> bool {
        matches!(
            ext,
            "jpg"
                | "jpeg"
                | "jpe"
                | "jfif"
                | "png"
                | "webp"
                | "tif"
                | "tiff"
                | "dng"
                | "nef"
                | "cr2"
                | "arw"
        )
    }

    #[derive(Default)]
    pub(super) struct Found {
        authors: Vec<String>,
        make: Option<String>,
        model: Option<String>,
        /// Where the picture was taken (EXIF GPS or XMP), in degrees.
        geo: Option<(f64, f64)>,
        /// The day it was taken, `YYYY-MM-DD`.
        taken: Option<String>,
    }

    impl Found {
        fn author(&mut self, name: &str) {
            let name = name.trim();
            if !name.is_empty() && !self.authors.iter().any(|a| a == name) {
                self.authors.push(name.to_string());
            }
        }

        fn camera(&mut self, make: Option<String>, model: Option<String>) {
            if self.make.is_none() {
                self.make = make.filter(|m| !m.is_empty());
            }
            if self.model.is_none() {
                self.model = model.filter(|m| !m.is_empty());
            }
        }

        /// `author` and `camera` pairs. A camera is its make and model,
        /// the make left out when the model already starts with it
        /// (`Canon` and `Canon EOS R5` are one name).
        pub(super) fn into_pairs(self) -> Vec<(String, String)> {
            let mut out: Vec<(String, String)> = self
                .authors
                .into_iter()
                .map(|a| ("author".to_string(), a))
                .collect();
            let camera = match (self.make, self.model) {
                (Some(make), Some(model)) => {
                    if model.to_lowercase().starts_with(&make.to_lowercase()) {
                        Some(model)
                    } else {
                        Some(format!("{make} {model}"))
                    }
                }
                (Some(one), None) | (None, Some(one)) => Some(one),
                (None, None) => None,
            };
            if let Some(c) = camera {
                out.push(("camera".to_string(), c));
            }
            out
        }
    }

    pub(super) fn read(path: &Path) -> Vec<(String, String)> {
        let Ok(mut file) = fs::File::open(path) else {
            return Vec::new();
        };
        scan(&mut file).into_pairs()
    }

    pub(super) fn scan<R: Read + Seek>(src: &mut R) -> Found {
        let mut found = Found::default();
        let mut head = [0u8; 12];
        if src.read_exact(&mut head).is_err() {
            return found;
        }
        let _ = src.seek(SeekFrom::Start(0));
        if head[..3] == [0xFF, 0xD8, 0xFF] {
            jpeg(src, &mut found);
        } else if head[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
            png(src, &mut found);
        } else if &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
            webp(src, &mut found);
        } else if head[..4] == [b'I', b'I', 42, 0] || head[..4] == [b'M', b'M', 0, 42] {
            tiff(src, &mut found);
        }
        found
    }

    /// EXIF text is 7-bit ASCII by the standard, but cameras and
    /// software write UTF-8 or a Western code page into it: UTF-8 when
    /// the bytes are valid UTF-8, else Windows-1252 (the same rule a
    /// text file gets), never a replacement character.
    fn single_byte_text(bytes: &[u8]) -> String {
        match std::str::from_utf8(bytes) {
            Ok(s) => s.to_string(),
            Err(_) => match codepage_support::table("windows-1252") {
                Some(t) => codepage_support::decode(t, bytes),
                None => bytes.iter().map(|b| char::from(*b)).collect(),
            },
        }
    }

    /// `len` bytes at the reader's position, if that many exist and the
    /// length is within the cap.
    fn take<R: Read>(src: &mut R, len: u64) -> Option<Vec<u8>> {
        if len > MAX_SEGMENT {
            return None;
        }
        let mut buf = Vec::new();
        src.take(len).read_to_end(&mut buf).ok()?;
        (buf.len() as u64 == len).then_some(buf)
    }

    fn skip<R: Seek>(src: &mut R, len: u64) -> Option<()> {
        src.seek(SeekFrom::Current(i64::try_from(len).ok()?)).ok()?;
        Some(())
    }

    fn jpeg<R: Read + Seek>(src: &mut R, found: &mut Found) {
        if src.seek(SeekFrom::Start(2)).is_err() {
            return;
        }
        for _ in 0..512 {
            let mut b = [0u8; 1];
            // A marker is 0xFF, any number of 0xFF fill bytes, then its
            // code.
            loop {
                if src.read_exact(&mut b).is_err() {
                    return;
                }
                if b[0] == 0xFF {
                    break;
                }
            }
            let mut code = 0xFF;
            while code == 0xFF {
                if src.read_exact(&mut b).is_err() {
                    return;
                }
                code = b[0];
            }
            match code {
                // Start of scan, end of image: the metadata is behind us.
                0xD9 | 0xDA => return,
                // Standalone markers carry no length.
                0x00 | 0x01 | 0xD0..=0xD8 => continue,
                _ => {}
            }
            let mut len = [0u8; 2];
            if src.read_exact(&mut len).is_err() {
                return;
            }
            let len = u64::from(u16::from_be_bytes(len));
            if len < 2 {
                return;
            }
            let payload = len - 2;
            if code != 0xE1 {
                if skip(src, payload).is_none() {
                    return;
                }
                continue;
            }
            let Some(data) = take(src, payload) else {
                return;
            };
            if let Some(tiff_bytes) = data.strip_prefix(b"Exif\0\0") {
                exif(tiff_bytes, found);
            } else if let Some(xmp_bytes) = data.strip_prefix(b"http://ns.adobe.com/xap/1.0/\0") {
                xmp(&String::from_utf8_lossy(xmp_bytes), found);
            }
        }
    }

    fn png<R: Read + Seek>(src: &mut R, found: &mut Found) {
        if src.seek(SeekFrom::Start(8)).is_err() {
            return;
        }
        for _ in 0..MAX_CHUNKS {
            let mut h = [0u8; 8];
            if src.read_exact(&mut h).is_err() {
                return;
            }
            let len = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
            let kind = [h[4], h[5], h[6], h[7]];
            let wanted = matches!(&kind, b"eXIf" | b"tEXt" | b"iTXt");
            if &kind == b"IEND" {
                return;
            }
            if !wanted || len > MAX_SEGMENT {
                if skip(src, len + 4).is_none() {
                    return;
                }
                continue;
            }
            let Some(data) = take(src, len) else {
                return;
            };
            if skip(src, 4).is_none() {
                return;
            }
            match &kind {
                b"eXIf" => exif(&data, found),
                b"tEXt" => {
                    if let Some(nul) = data.iter().position(|b| *b == 0) {
                        let keyword = &data[..nul];
                        if keyword.eq_ignore_ascii_case(b"author") {
                            let text: String =
                                data[nul + 1..].iter().map(|b| char::from(*b)).collect();
                            found.author(&text);
                        }
                    }
                }
                _ => {
                    // iTXt: keyword, NUL, compression flag, method,
                    // language tag, NUL, translated keyword, NUL, text.
                    let Some(nul) = data.iter().position(|b| *b == 0) else {
                        continue;
                    };
                    let keyword = &data[..nul];
                    let rest = &data[nul + 1..];
                    if rest.len() < 2 || rest[0] != 0 {
                        continue;
                    }
                    let rest = &rest[2..];
                    let Some(l) = rest.iter().position(|b| *b == 0) else {
                        continue;
                    };
                    let rest = &rest[l + 1..];
                    let Some(t) = rest.iter().position(|b| *b == 0) else {
                        continue;
                    };
                    let text = String::from_utf8_lossy(&rest[t + 1..]).into_owned();
                    if keyword == b"XML:com.adobe.xmp" {
                        xmp(&text, found);
                    } else if keyword.eq_ignore_ascii_case(b"author") {
                        found.author(&text);
                    }
                }
            }
        }
    }

    fn webp<R: Read + Seek>(src: &mut R, found: &mut Found) {
        if src.seek(SeekFrom::Start(12)).is_err() {
            return;
        }
        for _ in 0..MAX_CHUNKS {
            let mut h = [0u8; 8];
            if src.read_exact(&mut h).is_err() {
                return;
            }
            let len = u64::from(u32::from_le_bytes([h[4], h[5], h[6], h[7]]));
            let padded = len + (len & 1);
            let kind = [h[0], h[1], h[2], h[3]];
            if !matches!(&kind, b"EXIF" | b"XMP ") || len > MAX_SEGMENT {
                if skip(src, padded).is_none() {
                    return;
                }
                continue;
            }
            let Some(data) = take(src, len) else {
                return;
            };
            if skip(src, padded - len).is_none() {
                return;
            }
            if &kind == b"EXIF" {
                exif(data.strip_prefix(b"Exif\0\0").unwrap_or(&data), found);
            } else {
                xmp(&String::from_utf8_lossy(&data), found);
            }
        }
    }

    fn tiff<R: Read + Seek>(src: &mut R, found: &mut Found) {
        ifd0(src, found);
    }

    fn exif(data: &[u8], found: &mut Found) {
        ifd0(&mut Cursor::new(data), found);
    }

    /// The first image directory of a TIFF stream: `Make`, `Model`,
    /// `Artist` and the Windows `XPAuthor`. Offsets are from the start
    /// of the stream.
    fn ifd0<R: Read + Seek>(src: &mut R, found: &mut Found) {
        if src.seek(SeekFrom::Start(0)).is_err() {
            return;
        }
        let Some(head) = take(src, 8) else {
            return;
        };
        let big = match &head[..2] {
            b"II" => false,
            b"MM" => true,
            _ => return,
        };
        let u16_at = |b: &[u8]| {
            let a = [b[0], b[1]];
            if big {
                u16::from_be_bytes(a)
            } else {
                u16::from_le_bytes(a)
            }
        };
        let u32_at = |b: &[u8]| {
            let a = [b[0], b[1], b[2], b[3]];
            if big {
                u32::from_be_bytes(a)
            } else {
                u32::from_le_bytes(a)
            }
        };
        if u16_at(&head[2..4]) != 42 {
            return;
        }
        let first = u64::from(u32_at(&head[4..8]));
        if src.seek(SeekFrom::Start(first)).is_err() {
            return;
        }
        let Some(count) = take(src, 2) else {
            return;
        };
        let count = u64::from(u16_at(&count)).min(1024);
        let Some(entries) = take(src, count * 12) else {
            return;
        };
        let (mut make, mut model) = (None, None);
        for i in 0..entries.len() / 12 {
            let e = &entries[i * 12..i * 12 + 12];
            let tag = u16_at(&e[0..2]);
            if !matches!(tag, 0x010F | 0x0110 | 0x013B | 0x9C9D) {
                continue;
            }
            let kind = u16_at(&e[2..4]);
            let n = u64::from(u32_at(&e[4..8]));
            // ASCII, BYTE and UNDEFINED values are one byte each.
            if !matches!(kind, 1 | 2 | 7) || n == 0 || n > 4096 {
                continue;
            }
            let value = if n <= 4 {
                e[8..8 + n as usize].to_vec()
            } else {
                let at = u64::from(u32_at(&e[8..12]));
                if src.seek(SeekFrom::Start(at)).is_err() {
                    continue;
                }
                match take(src, n) {
                    Some(v) => v,
                    None => continue,
                }
            };
            if tag == 0x9C9D {
                // UTF-16LE, whatever the file's byte order.
                let units: Vec<u16> = (0..value.len() / 2)
                    .map(|i| u16::from_le_bytes([value[2 * i], value[2 * i + 1]]))
                    .take_while(|u| *u != 0)
                    .collect();
                // Windows separates several authors with semicolons.
                for name in String::from_utf16_lossy(&units).split(';') {
                    found.author(name);
                }
                continue;
            }
            let end = value.iter().position(|b| *b == 0).unwrap_or(value.len());
            let text = single_byte_text(&value[..end]).trim().to_string();
            match tag {
                0x010F => make = Some(text),
                0x0110 => model = Some(text),
                _ => found.author(&text),
            }
        }
        found.camera(make, model);
        sub_directories(src, &entries, big, found);
    }

    fn type_size(kind: u16) -> u64 {
        match kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 => 4,
            5 | 10 | 12 => 8,
            _ => 0,
        }
    }

    fn rd16(b: &[u8], big: bool) -> u16 {
        let a = [b[0], b[1]];
        if big {
            u16::from_be_bytes(a)
        } else {
            u16::from_le_bytes(a)
        }
    }

    fn rd32(b: &[u8], big: bool) -> u32 {
        let a = [b[0], b[1], b[2], b[3]];
        if big {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        }
    }

    /// The 12-byte entries of the directory at `at`.
    fn directory<R: Read + Seek>(src: &mut R, at: u64, big: bool) -> Option<Vec<u8>> {
        src.seek(SeekFrom::Start(at)).ok()?;
        let n = take(src, 2)?;
        let n = u64::from(rd16(&n, big)).min(1024);
        take(src, n * 12)
    }

    /// The value bytes of one directory entry (inline or at its offset).
    fn entry_value<R: Read + Seek>(src: &mut R, e: &[u8], big: bool) -> Option<Vec<u8>> {
        let size = type_size(rd16(&e[2..4], big));
        let total = size.checked_mul(u64::from(rd32(&e[4..8], big)))?;
        if size == 0 || total == 0 || total > 4096 {
            return None;
        }
        if total <= 4 {
            return Some(e[8..8 + total as usize].to_vec());
        }
        src.seek(SeekFrom::Start(u64::from(rd32(&e[8..12], big))))
            .ok()?;
        take(src, total)
    }

    /// `YYYY:MM:DD HH:MM:SS` (or with dashes) as `YYYY-MM-DD`; zero and
    /// out-of-range dates, which cameras without a clock write, are not dates.
    fn exif_day(text: &[u8]) -> Option<String> {
        let t = std::str::from_utf8(text.get(..10)?).ok()?;
        let sep = |c: char| c == ':' || c == '-';
        let b: Vec<char> = t.chars().collect();
        if !sep(b[4]) || !sep(b[7]) {
            return None;
        }
        let num = |r: std::ops::Range<usize>| -> Option<u32> {
            b[r].iter().collect::<String>().parse().ok()
        };
        let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
        ((1900..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d))
            .then(|| format!("{y:04}-{m:02}-{d:02}"))
    }

    /// Degrees from up to three rationals (degrees, minutes, seconds).
    fn degrees(v: &[u8], big: bool) -> Option<f64> {
        let n = (v.len() / 8).min(3);
        if n == 0 {
            return None;
        }
        let mut total = 0.0;
        let mut scale = 1.0;
        for i in 0..n {
            let num = f64::from(rd32(&v[i * 8..i * 8 + 4], big));
            let den = f64::from(rd32(&v[i * 8 + 4..i * 8 + 8], big));
            if den == 0.0 {
                return None;
            }
            total += num / den / scale;
            scale *= 60.0;
        }
        Some(total)
    }

    /// The Exif directory (`DateTimeOriginal`) and the GPS directory
    /// (latitude and longitude) that IFD0 points at, and IFD0's own
    /// `DateTime` when nothing better is there.
    fn sub_directories<R: Read + Seek>(src: &mut R, ifd0: &[u8], big: bool, found: &mut Found) {
        let (mut exif_at, mut gps_at, mut modified) = (None, None, None);
        for e in ifd0.as_chunks::<12>().0 {
            match rd16(&e[0..2], big) {
                0x8769 => exif_at = Some(u64::from(rd32(&e[8..12], big))),
                0x8825 => gps_at = Some(u64::from(rd32(&e[8..12], big))),
                0x0132 => modified = entry_value(src, e, big).and_then(|v| exif_day(&v)),
                _ => {}
            }
        }
        if let Some(at) = exif_at
            && let Some(dir) = directory(src, at, big)
        {
            let mut original = None;
            let mut digitized = None;
            for e in dir.as_chunks::<12>().0 {
                match rd16(&e[0..2], big) {
                    0x9003 => original = entry_value(src, e, big).and_then(|v| exif_day(&v)),
                    0x9004 => digitized = entry_value(src, e, big).and_then(|v| exif_day(&v)),
                    _ => {}
                }
            }
            found.taken = original.or(digitized);
        }
        if found.taken.is_none() {
            found.taken = modified;
        }
        if let Some(at) = gps_at
            && let Some(dir) = directory(src, at, big)
        {
            let (mut lat_ref, mut lat, mut lon_ref, mut lon) = (None, None, None, None);
            for e in dir.as_chunks::<12>().0 {
                match rd16(&e[0..2], big) {
                    1 => lat_ref = entry_value(src, e, big).and_then(|v| v.first().copied()),
                    2 => lat = entry_value(src, e, big).and_then(|v| degrees(&v, big)),
                    3 => lon_ref = entry_value(src, e, big).and_then(|v| v.first().copied()),
                    4 => lon = entry_value(src, e, big).and_then(|v| degrees(&v, big)),
                    _ => {}
                }
            }
            if let (Some(la), Some(lo)) = (lat, lon) {
                let la = if lat_ref == Some(b'S') { -la } else { la };
                let lo = if lon_ref == Some(b'W') { -lo } else { lo };
                found.geo = Some((la, lo));
            }
        }
    }

    /// `dc:creator` (a list of names) and the TIFF make and model, from
    /// an XMP packet, whether written as elements or as attributes.
    fn xmp(xml: &str, found: &mut Found) {
        if let Some(a) = xml.find("<dc:creator")
            && let Some(b) = xml[a..].find("</dc:creator>")
        {
            let block = &xml[a..a + b];
            let mut rest = block;
            while let Some(i) = rest.find("<rdf:li") {
                let after = &rest[i..];
                let Some(open) = after.find('>') else {
                    break;
                };
                let body = &after[open + 1..];
                let Some(close) = body.find("</rdf:li>") else {
                    break;
                };
                found.author(&xml_unescape_text(&body[..close]));
                rest = &body[close..];
            }
        }
        let value = |name: &str| -> Option<String> {
            let attr = format!("{name}=\"");
            if let Some(a) = xml.find(&attr) {
                let tail = &xml[a + attr.len()..];
                let end = tail.find('"')?;
                return Some(xml_unescape_text(&tail[..end]).trim().to_string());
            }
            let open = format!("<{name}>");
            let a = xml.find(&open)?;
            let tail = &xml[a + open.len()..];
            let end = tail.find(&format!("</{name}>"))?;
            Some(xml_unescape_text(&tail[..end]).trim().to_string())
        };
        found.camera(value("tiff:Make"), value("tiff:Model"));
        if found.geo.is_none()
            && let (Some(la), Some(lo)) = (value("exif:GPSLatitude"), value("exif:GPSLongitude"))
            && let (Some(la), Some(lo)) = (xmp_degrees(&la), xmp_degrees(&lo))
        {
            found.geo = Some((la, lo));
        }
        if found.taken.is_none() {
            found.taken = value("exif:DateTimeOriginal")
                .or_else(|| value("photoshop:DateCreated"))
                .and_then(|v| exif_day(v.as_bytes()));
        }
    }

    /// XMP writes a coordinate as `DDD,MM.mmk` or `DDD,MM,SSk`, `k` being
    /// N, S, E or W.
    fn xmp_degrees(text: &str) -> Option<f64> {
        let text = text.trim();
        let last = text.chars().last()?;
        let (body, sign) = match last {
            'N' | 'E' => (&text[..text.len() - 1], 1.0),
            'S' | 'W' => (&text[..text.len() - 1], -1.0),
            _ => return None,
        };
        let mut total = 0.0;
        let mut scale = 1.0;
        for part in body.split(',').take(3) {
            total += part.trim().parse::<f64>().ok()? / scale;
            scale *= 60.0;
        }
        Some(sign * total)
    }

    /// Where and when a picture was taken, if it says.
    #[allow(clippy::type_complexity)]
    pub(super) fn facts(path: &Path) -> (Option<(f64, f64)>, Option<String>) {
        let Ok(mut file) = fs::File::open(path) else {
            return (None, None);
        };
        let found = scan(&mut file);
        (found.geo, found.taken)
    }
}

fn read_one_inner(
    root: &Path,
    path: &Path,
    opts: &CollectOptions,
    known: &Arc<KnownFiles>,
) -> KgFile {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = extension_of(&name);
    let mut file = KgFile {
        rel: if root.as_os_str().is_empty() {
            name.clone()
        } else {
            relative_display_path(root, path)
        },
        file_type: if ext.is_empty() {
            "file".to_string()
        } else {
            ext.clone()
        },
        name,
        kind: FileKind::Binary,
        size: fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        tables: Vec::new(),
        text: None,
        error: None,
        fixed_schema: false,
        truncated_scan: false,
        hash: None,
        meta: Vec::new(),
        code: None,
        people: Vec::new(),
        sheet_refs: Vec::new(),
        changes_with: Vec::new(),
        mtime: 0,
        image_hash: None,
        places: Vec::new(),
        days: Vec::new(),
    };
    let (read_path, logical_path, _decompressed) = match decompress_for_walk(path) {
        Ok(Some(paths)) => paths,
        // An archive holding several files stays an opaque file here.
        Ok(None) => (path.to_path_buf(), path.to_path_buf(), None),
        Err(e) => {
            file.kind = FileKind::Failed;
            file.error = Some(root_cause(&e));
            return file;
        }
    };
    let detected = match try_detect_and_normalize(&read_path, &logical_path, &None, None) {
        Ok(Ok(detected)) => Some(detected),
        Ok(Err(_)) => None,
        Err(e) => {
            file.kind = FileKind::Failed;
            file.error = Some(root_cause(&e));
            return file;
        }
    };
    if let Some((format, read_path, _text_tmp)) = detected {
        file.file_type = if matches!(format, InputFormat::Mbox) && (ext == "eml" || ext == "msg") {
            ext.clone()
        } else {
            format.as_str().to_string()
        };
        file.fixed_schema = has_fixed_schema(&format);
        let args = graph_args(path, opts.samples);
        let _scan = ScanGuard::new(Some(known.clone()));
        if opts.people {
            file.people = people_of(&format, &read_path);
        }
        match dispatch_reader(&read_path, &logical_path, format, &args) {
            Ok((tables, _)) => {
                file.kind = FileKind::Data;
                file.tables = tables
                    .into_iter()
                    .map(|(t, mut cols)| {
                        for c in &mut cols {
                            for s in &mut c.sample_values {
                                cut_sample(s);
                            }
                        }
                        (t, cols)
                    })
                    .collect();
                // A workbook's links to other files, and which of its
                // sheets its formulas read.
                #[cfg(any(feature = "xlsx", feature = "npy"))]
                if let Some(workbook) = doc_text::workbook(&read_path, &ext) {
                    file.sheet_refs = workbook.refs;
                    if !workbook.external.is_empty() {
                        let mut acc = content_scan::ContentAccumulator::new(false);
                        for target in &workbook.external {
                            acc.push(target);
                        }
                        file.text = Some(acc.finish("String"));
                    }
                }
            }
            Err(e) => {
                file.kind = FileKind::Failed;
                file.error = Some(root_cause(&e));
            }
        }
        return file;
    }
    if let Some(lines) = office_text(&read_path, &ext) {
        let _scan = ScanGuard::new(Some(known.clone()));
        let mut acc = content_scan::ContentAccumulator::new(false);
        for line in &lines {
            acc.push(line);
        }
        file.kind = FileKind::Text;
        file.text = Some(acc.finish("String"));
        return file;
    }
    if let Some((content, truncated)) = scan_text_file(&read_path, &ext, known) {
        file.kind = FileKind::Text;
        file.text = Some(content);
        file.truncated_scan = truncated;
    }
    // A SQL script that declares tables is a schema as well as code.
    if ext == "sql"
        && file.kind == FileKind::Text
        && let Ok(declared) = sql_ddl::parse_file(&read_path)
        && !declared.is_empty()
    {
        file.tables = sql_ddl::to_profiles(&declared);
        file.kind = FileKind::Data;
    }
    file
}

// --- Text of documents the graph reads (RTF, OpenDocument, EPUB) ---
//
// These are not formats sniff-rs profiles as data; the graph reads their
// text for identifiers, links and similar wording, and their properties for
// the author. Each reader returns the text as lines (a paragraph each) and
// leaves out anything that is not words a person wrote.
mod doc_text {
    use super::*;

    /// What a document says: its paragraphs, and who wrote it.
    #[derive(Default, Debug, PartialEq)]
    pub(crate) struct DocText {
        pub lines: Vec<String>,
        /// `("author", name)`, `("organization", name)`.
        pub meta: Vec<(String, String)>,
    }

    /// Most bytes of a document read.
    const MAX_DOCUMENT_BYTES: u64 = 256 * 1024 * 1024;

    // ---------------------------------------------------------------- RTF

    #[derive(Clone)]
    struct RtfGroup {
        /// Text in this group is not document text (a font table, a
        /// picture, an unknown `{\*...}` destination).
        skip: bool,
        /// Characters to drop after a `\uN` (`\ucN`, default 1).
        uc: usize,
        /// Where this group's text goes instead of the document.
        sink: Sink,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Sink {
        Body,
        /// Field instruction text (`HYPERLINK "url"`).
        Field,
        /// An `\info` property: author, company, operator.
        Info(&'static str),
    }

    fn rtf_codepage(n: u32) -> &'static str {
        match n {
            437 => "CP437",
            737 => "CP737",
            775 => "CP775",
            850 => "CP850",
            852 => "CP852",
            855 => "CP855",
            857 => "CP857",
            858 => "CP858",
            860 => "CP860",
            861 => "CP861",
            862 => "CP862",
            863 => "CP863",
            864 => "CP864",
            865 => "CP865",
            866 => "CP866",
            869 => "CP869",
            874 => "WINDOWS-874",
            1250 => "WINDOWS-1250",
            1251 => "WINDOWS-1251",
            1253 => "WINDOWS-1253",
            1254 => "WINDOWS-1254",
            1255 => "WINDOWS-1255",
            1256 => "WINDOWS-1256",
            1257 => "WINDOWS-1257",
            1258 => "WINDOWS-1258",
            10000 => "MACINTOSH",
            _ => "WINDOWS-1252",
        }
    }

    /// The text of an RTF document: one line per paragraph, with
    /// hyperlink targets as lines of their own and the properties of the
    /// `\info` group. `None` when the file is not RTF.
    pub(crate) fn rtf(path: &Path) -> Option<DocText> {
        use std::io::Read;
        let mut bytes = Vec::new();
        fs::File::open(path)
            .ok()?
            .take(MAX_DOCUMENT_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        rtf_bytes(&bytes)
    }

    pub(crate) fn rtf_bytes(b: &[u8]) -> Option<DocText> {
        if !b.starts_with(b"{\\rtf") {
            return None;
        }
        let mut out = DocText::default();
        let mut stack: Vec<RtfGroup> = Vec::new();
        let mut cur = RtfGroup {
            skip: false,
            uc: 1,
            sink: Sink::Body,
        };
        let mut codepage = "WINDOWS-1252";
        let mut para = String::new();
        let mut field = String::new();
        let mut info = String::new();
        let mut high_surrogate: Option<u16> = None;
        let mut links: Vec<String> = Vec::new();
        let mut skip_chars = 0usize;
        let mut i = 0usize;
        let hex = |c: u8| (c as char).to_digit(16);
        let flush = |para: &mut String, out: &mut DocText| {
            let t = para.trim();
            if !t.is_empty() {
                out.lines.push(t.to_string());
            }
            para.clear();
        };
        // Text goes to the group's sink.
        macro_rules! put {
            ($s:expr) => {{
                match cur.sink {
                    Sink::Body if !cur.skip => para.push_str($s),
                    Sink::Field => field.push_str($s),
                    Sink::Info(_) => info.push_str($s),
                    _ => {}
                }
            }};
        }
        while i < b.len() {
            let c = b[i];
            match c {
                b'{' => {
                    stack.push(cur.clone());
                    i += 1;
                }
                b'}' => {
                    // A closing group hands its collected text over.
                    match cur.sink {
                        Sink::Field => {
                            let inst = field.trim();
                            if let Some(rest) = inst
                                .strip_prefix("HYPERLINK")
                                .or_else(|| inst.strip_prefix("hyperlink"))
                            {
                                let url = rest
                                    .trim()
                                    .trim_start_matches("\\l")
                                    .trim()
                                    .trim_matches('"');
                                if !url.is_empty() {
                                    links.push(url.to_string());
                                }
                            }
                            field.clear();
                        }
                        Sink::Info(kind) => {
                            let v = info.trim();
                            if !v.is_empty() {
                                out.meta.push((kind.to_string(), v.to_string()));
                            }
                            info.clear();
                        }
                        Sink::Body => {}
                    }
                    cur = stack.pop().unwrap_or(RtfGroup {
                        skip: false,
                        uc: 1,
                        sink: Sink::Body,
                    });
                    i += 1;
                }
                b'\\' => {
                    i += 1;
                    let Some(&n) = b.get(i) else { break };
                    match n {
                        b'\\' | b'{' | b'}' => {
                            if skip_chars > 0 {
                                skip_chars -= 1;
                            } else {
                                put!(std::str::from_utf8(&[n]).unwrap_or(""));
                            }
                            i += 1;
                        }
                        b'\n' | b'\r' => {
                            if cur.sink == Sink::Body && !cur.skip {
                                flush(&mut para, &mut out);
                            }
                            i += 1;
                        }
                        b'~' => {
                            put!(" ");
                            i += 1;
                        }
                        b'_' => {
                            put!("-");
                            i += 1;
                        }
                        b'-' | b'|' | b':' => i += 1,
                        b'*' => {
                            // An ignorable destination: skipped unless it is
                            // one we read (`\*\fldinst`).
                            i += 1;
                            let rest = &b[i..];
                            if !rest.starts_with(b"\\fldinst") && !rest.starts_with(b"\\footnote") {
                                cur.skip = true;
                            }
                        }
                        b'\'' => {
                            let (Some(h), Some(l)) = (
                                b.get(i + 1).copied().and_then(hex),
                                b.get(i + 2).copied().and_then(hex),
                            ) else {
                                i += 1;
                                continue;
                            };
                            i += 3;
                            if skip_chars > 0 {
                                skip_chars -= 1;
                                continue;
                            }
                            let byte = (h * 16 + l) as u8;
                            let table = codepage_support::table(codepage);
                            let s = match table {
                                Some(t) => codepage_support::decode(t, &[byte]),
                                None => String::from_utf8_lossy(&[byte]).into_owned(),
                            };
                            put!(&s);
                        }
                        n if n.is_ascii_alphabetic() => {
                            let start = i;
                            while i < b.len() && b[i].is_ascii_alphabetic() {
                                i += 1;
                            }
                            let word = std::str::from_utf8(&b[start..i]).unwrap_or("");
                            // An optional signed parameter.
                            let (mut neg, mut num, mut has_num) = (false, 0i64, false);
                            if b.get(i) == Some(&b'-') {
                                neg = true;
                                i += 1;
                            }
                            while let Some(d) = b.get(i).filter(|d| d.is_ascii_digit()) {
                                num = (num * 10 + i64::from(d - b'0')).min(1 << 40);
                                has_num = true;
                                i += 1;
                            }
                            if !has_num && neg {
                                // A lone `-` after the word is text.
                                i -= 1;
                            }
                            if neg {
                                num = -num;
                            }
                            // One space ends the word.
                            if b.get(i) == Some(&b' ') {
                                i += 1;
                            }
                            match word {
                                "ansicpg" if has_num => {
                                    codepage = rtf_codepage(num as u32);
                                }
                                "uc" if has_num => cur.uc = num.max(0) as usize,
                                "u" if has_num => {
                                    let unit = (num as i32).rem_euclid(65536) as u16;
                                    if (0xD800..0xDC00).contains(&unit) {
                                        high_surrogate = Some(unit);
                                    } else {
                                        let ch = match high_surrogate.take() {
                                            Some(h) if (0xDC00..0xE000).contains(&unit) => {
                                                char::decode_utf16([h, unit])
                                                    .next()
                                                    .and_then(|r| r.ok())
                                            }
                                            _ => char::from_u32(u32::from(unit)),
                                        };
                                        let ch = ch.unwrap_or('\u{FFFD}');
                                        let mut buf = [0u8; 4];
                                        put!(ch.encode_utf8(&mut buf));
                                    }
                                    skip_chars = cur.uc;
                                }
                                "par" | "sect" | "page" | "row" => {
                                    if cur.sink == Sink::Body && !cur.skip {
                                        flush(&mut para, &mut out);
                                    }
                                }
                                "line" | "cell" | "nestcell" => put!(" "),
                                "tab" => put!("\t"),
                                "emdash" => put!("\u{2014}"),
                                "endash" => put!("\u{2013}"),
                                "lquote" => put!("\u{2018}"),
                                "rquote" => put!("\u{2019}"),
                                "ldblquote" => put!("\u{201C}"),
                                "rdblquote" => put!("\u{201D}"),
                                "bullet" => put!("\u{2022}"),
                                "emspace" | "enspace" | "qmspace" => put!(" "),
                                "fonttbl" | "colortbl" | "stylesheet" | "listtable"
                                | "listoverridetable" | "pict" | "themedata"
                                | "colorschememapping" | "datastore" | "latentstyles"
                                | "rsidtbl" | "generator" | "xmlnstbl" | "filetbl" | "revtbl"
                                | "template" | "mmathPr" | "pgptbl" | "protusertbl"
                                | "userprops" | "falt" | "panose" | "private" | "bkmkstart"
                                | "bkmkend" | "objdata" | "blipuid" | "listtext" | "pntext"
                                | "pnseclvl" | "ftnsep" | "ftnsepc" | "aftnsep" | "aftnsepc" => {
                                    cur.skip = true
                                }
                                "bin" if has_num => i = (i + num.max(0) as usize).min(b.len()),
                                "fldinst" => {
                                    cur.sink = Sink::Field;
                                    cur.skip = false;
                                    field.clear();
                                }
                                "author" | "manager" | "operator" if cur.sink == Sink::Body => {
                                    cur.sink = Sink::Info("author");
                                    cur.skip = false;
                                    info.clear();
                                }
                                "company" if cur.sink == Sink::Body => {
                                    cur.sink = Sink::Info("organization");
                                    cur.skip = false;
                                    info.clear();
                                }
                                "title" | "subject" | "keywords" | "comment" | "doccomm"
                                | "category" | "hlinkbase" | "buptim" | "creatim" | "revtim"
                                | "printim" => {
                                    // Properties we don't keep and don't
                                    // want mixed into the text.
                                    cur.skip = true;
                                }
                                _ => {}
                            }
                        }
                        _ => i += 1,
                    }
                }
                b'\r' | b'\n' => i += 1,
                _ => {
                    // A run of plain characters.
                    let start = i;
                    while i < b.len() && !matches!(b[i], b'{' | b'}' | b'\\' | b'\r' | b'\n') {
                        i += 1;
                    }
                    let mut run = &b[start..i];
                    if skip_chars > 0 {
                        let drop = skip_chars.min(run.len());
                        run = &run[drop..];
                        skip_chars -= drop;
                    }
                    if run.is_empty() {
                        continue;
                    }
                    let s = if run.is_ascii() {
                        String::from_utf8_lossy(run).into_owned()
                    } else {
                        match codepage_support::table(codepage) {
                            Some(t) => codepage_support::decode(t, run),
                            None => String::from_utf8_lossy(run).into_owned(),
                        }
                    };
                    put!(&s);
                }
            }
        }
        flush(&mut para, &mut out);
        out.lines.extend(links);
        Some(out)
    }

    // ------------------------------------------------------- OpenDocument

    /// Text of an OpenDocument text, presentation or drawing (`.odt`,
    /// `.odp`, `.odg` and their templates): `content.xml`'s paragraphs and
    /// headings in order, with each hyperlink target as a line of its own.
    /// A spreadsheet is data, not text, so it is not read here.
    #[cfg(any(feature = "xlsx", feature = "npy"))]
    pub(crate) fn odf(path: &Path) -> Option<DocText> {
        let mut zip = zip_support::ZipArchive::open(path).ok()?;
        let mime = zip.read("mimetype").ok()?;
        let mime = String::from_utf8_lossy(&mime);
        if !mime.starts_with("application/vnd.oasis.opendocument.") || mime.contains("spreadsheet")
        {
            return None;
        }
        let xml = zip.read("content.xml").ok()?;
        Some(DocText {
            lines: odf_paragraphs(&String::from_utf8_lossy(&xml)),
            meta: Vec::new(),
        })
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// An attribute's value in the text of one tag.
    fn attr(tag: &str, name: &str) -> Option<String> {
        let mut from = 0;
        while let Some(at) = tag[from..].find(name) {
            let at = from + at;
            let before_ok = at == 0 || tag.as_bytes()[at - 1].is_ascii_whitespace();
            let rest = &tag[at + name.len()..];
            if before_ok && let Some(rest) = rest.strip_prefix('=') {
                let q = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
                let rest = &rest[1..];
                let end = rest.find(q)?;
                return Some(xml_unescape_text(&rest[..end]));
            }
            from = at + name.len();
        }
        None
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    pub(crate) fn odf_paragraphs(xml: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut links = Vec::new();
        let mut para = String::new();
        let mut depth = 0usize;
        let mut in_citation = false;
        let mut i = 0usize;
        let flush = |para: &mut String, out: &mut Vec<String>| {
            let t = para.trim();
            if !t.is_empty() {
                out.push(t.to_string());
            }
            para.clear();
        };
        while i < xml.len() {
            let Some(lt) = xml[i..].find('<') else {
                break;
            };
            if depth > 0 && lt > 0 && !in_citation {
                para.push_str(&xml_unescape_text(&xml[i..i + lt]));
            }
            i += lt;
            if xml[i..].starts_with("<!--") {
                i = xml[i..].find("-->").map_or(xml.len(), |e| i + e + 3);
                continue;
            }
            if xml[i..].starts_with("<![CDATA[") {
                let end = xml[i..].find("]]>").map_or(xml.len(), |e| i + e);
                if depth > 0 {
                    para.push_str(&xml[i + 9..end]);
                }
                i = (end + 3).min(xml.len());
                continue;
            }
            let Some(gt) = xml[i..].find('>') else {
                break;
            };
            let tag = &xml[i + 1..i + gt];
            i += gt + 1;
            let closing = tag.starts_with('/');
            let self_closing = tag.ends_with('/');
            // The name: after a closing `/`, up to a space or `/`.
            let bare = tag.strip_prefix('/').unwrap_or(tag);
            let name = &bare[..bare
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(bare.len())];
            match name {
                "text:p" | "text:h" => {
                    if closing {
                        flush(&mut para, &mut out);
                        depth = depth.saturating_sub(1);
                    } else if !self_closing {
                        flush(&mut para, &mut out);
                        depth += 1;
                    }
                }
                "text:note-citation" => in_citation = !closing,
                "text:tab" if depth > 0 => para.push(' '),
                "text:line-break" if depth > 0 => para.push(' '),
                "text:s" if depth > 0 => {
                    let n = attr(tag, "text:c")
                        .and_then(|c| c.parse::<usize>().ok())
                        .unwrap_or(1);
                    para.extend(std::iter::repeat_n(' ', n.min(100)));
                }
                "text:a" if !closing => {
                    if let Some(href) = attr(tag, "xlink:href")
                        && !href.starts_with('#')
                    {
                        links.push(href);
                    }
                }
                _ => {}
            }
        }
        flush(&mut para, &mut out);
        out.extend(links);
        out
    }

    // --------------------------------------------------------------- EPUB

    /// Text of an EPUB: the spine's XHTML documents in reading order,
    /// markup removed, with link targets as lines of their own, and the
    /// package's `dc:creator` and `dc:publisher`.
    #[cfg(any(feature = "xlsx", feature = "npy"))]
    pub(crate) fn epub(path: &Path) -> Option<DocText> {
        let mut zip = zip_support::ZipArchive::open(path).ok()?;
        let read = |zip: &mut zip_support::ZipArchive, name: &str| -> Option<String> {
            zip.read(name)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        };
        let mime = read(&mut zip, "mimetype")?;
        if !mime.trim().starts_with("application/epub+zip") {
            return None;
        }
        let container = read(&mut zip, "META-INF/container.xml")?;
        let opf_path = container
            .split('<')
            .filter(|t| t.starts_with("rootfile"))
            .find_map(|t| attr(t, "full-path"))?;
        let opf = read(&mut zip, &opf_path)?;
        let base = opf_path.rsplit_once('/').map_or("", |(d, _)| d);
        let join = |href: &str| -> String {
            let href = href.split('#').next().unwrap_or(href);
            let decoded = percent_decode(href);
            let mut parts: Vec<&str> = if base.is_empty() {
                Vec::new()
            } else {
                base.split('/').collect()
            };
            for seg in decoded.split('/') {
                match seg {
                    ".." => {
                        parts.pop();
                    }
                    "." | "" => {}
                    s => parts.push(s),
                }
            }
            parts.join("/")
        };
        // manifest id -> (href, media type)
        let mut manifest: Vec<(String, String, String)> = Vec::new();
        let mut spine: Vec<String> = Vec::new();
        for t in opf.split('<') {
            if t.starts_with("item ") || t.starts_with("item\n") {
                if let (Some(id), Some(href)) = (attr(t, "id"), attr(t, "href")) {
                    manifest.push((id, href, attr(t, "media-type").unwrap_or_default()));
                }
            } else if t.starts_with("itemref")
                && let Some(idref) = attr(t, "idref")
            {
                spine.push(idref);
            }
        }
        // The first manifest item of each id. A search of the manifest for
        // each spine entry took time that grew with the product of the two
        // lists.
        let mut first: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, m) in manifest.iter().enumerate() {
            first.entry(m.0.as_str()).or_insert(i);
        }
        // Each chapter once, at its first place. A valid spine names an
        // item once (EPUBCheck reports a repeat as OPF-034), and a spine
        // that named one large chapter thousands of times read and kept it
        // each time: work and memory that grew with the product of the two.
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut names: Vec<String> = spine
            .iter()
            .filter_map(|id| first.get(id.as_str()).map(|&i| &manifest[i]))
            .filter(|m| m.2.contains("html") || m.2.is_empty())
            .map(|m| join(&m.1))
            .filter(|n| seen.insert(n.clone()))
            .collect();
        if names.is_empty() {
            names = zip
                .names()
                .filter(|n| n.ends_with(".xhtml") || n.ends_with(".html") || n.ends_with(".htm"))
                .map(str::to_string)
                .collect();
            names.sort();
        }
        let mut lines = Vec::new();
        for name in names {
            if let Some(html) = read(&mut zip, &name) {
                lines.extend(html_lines(&html));
            }
        }
        let mut meta = Vec::new();
        for (tag, kind) in [("dc:creator", "author"), ("dc:publisher", "organization")] {
            for part in opf.split(&format!("<{tag}")).skip(1) {
                let Some(open_end) = part.find('>') else {
                    continue;
                };
                if part[..open_end].ends_with('/')
                    || !part
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_whitespace() || c == '>')
                {
                    continue;
                }
                if let Some(close) = part[open_end..].find('<') {
                    let v = xml_unescape_text(&part[open_end + 1..open_end + close]);
                    let v = v.trim();
                    if !v.is_empty() {
                        meta.push((kind.to_string(), v.to_string()));
                    }
                }
            }
        }
        Some(DocText { lines, meta })
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    fn percent_decode(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%'
                && i + 2 < b.len()
                && let (Some(h), Some(l)) = (
                    (b[i + 1] as char).to_digit(16),
                    (b[i + 2] as char).to_digit(16),
                )
            {
                out.push((h * 16 + l) as u8);
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// The text of an (X)HTML document: block elements end a line, scripts
    /// and styles are dropped, and `href` targets that leave the document
    /// become lines of their own.
    pub(crate) fn html_lines(html: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut links = Vec::new();
        let mut line = String::new();
        let mut skip_until: Option<&'static str> = None;
        let mut i = 0usize;
        let body_start = html
            .find("<body")
            .or_else(|| html.find("<BODY"))
            .unwrap_or(0);
        let html = &html[body_start..];
        let flush = |line: &mut String, out: &mut Vec<String>| {
            let t: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
            if !t.is_empty() {
                out.push(t);
            }
            line.clear();
        };
        while i < html.len() {
            let Some(lt) = html[i..].find('<') else {
                if skip_until.is_none() {
                    line.push_str(&xml_unescape_text(&html[i..]));
                }
                break;
            };
            if skip_until.is_none() && lt > 0 {
                line.push_str(&xml_unescape_text(&html[i..i + lt]));
            }
            i += lt;
            if html[i..].starts_with("<!--") {
                i = html[i..].find("-->").map_or(html.len(), |e| i + e + 3);
                continue;
            }
            let Some(gt) = html[i..].find('>') else {
                break;
            };
            let tag = &html[i + 1..i + gt];
            i += gt + 1;
            let closing = tag.starts_with('/');
            let bare = tag.strip_prefix('/').unwrap_or(tag);
            let name = bare[..bare
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(bare.len())]
                .to_ascii_lowercase();
            let name = name.rsplit(':').next().unwrap_or("").to_string();
            if let Some(end) = skip_until {
                if closing && name == end {
                    skip_until = None;
                }
                continue;
            }
            match name.as_str() {
                "script" if !closing => skip_until = Some("script"),
                "style" if !closing => skip_until = Some("style"),
                "br" | "p" | "div" | "li" | "tr" | "td" | "th" | "h1" | "h2" | "h3" | "h4"
                | "h5" | "h6" | "blockquote" | "section" | "article" | "table" | "ul" | "ol"
                | "hr" | "pre" | "figure" | "figcaption" | "header" | "footer" | "dt" | "dd" => {
                    flush(&mut line, &mut out);
                }
                "a" if !closing => {
                    if let Some(href) = attr(tag, "href") {
                        let lower = href.to_ascii_lowercase();
                        if lower.starts_with("http://")
                            || lower.starts_with("https://")
                            || lower.starts_with("mailto:")
                            || lower.starts_with("ftp://")
                        {
                            links.push(href);
                        }
                    }
                }
                _ => {}
            }
        }
        flush(&mut line, &mut out);
        out.extend(links);
        out
    }

    // ----------------------------------------------- Excel formulas

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// How many formulas one sheet may contribute.
    const MAX_FORMULAS_PER_SHEET: usize = 5_000_000;
    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// Longest formula text read.
    const MAX_FORMULA_CHARS: usize = 16 * 1024;

    /// One sheet's references to another sheet, from its formulas.
    #[derive(Debug, Clone, PartialEq)]
    pub(crate) struct SheetRef {
        /// The sheet holding the formulas.
        pub from: String,
        /// The external workbook (its target path or URL) the formulas
        /// reach into, or `None` for another sheet of the same one.
        pub external: Option<String>,
        /// The sheet they refer to.
        pub to: String,
        /// How many formula cells refer to it (a shared formula counts
        /// once).
        pub count: u32,
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// What a workbook's formulas and links say about other sheets and
    /// files.
    #[derive(Default, Debug, PartialEq)]
    pub(crate) struct WorkbookFacts {
        /// Targets of the workbook's external links (other workbooks).
        pub external: Vec<String>,
        pub refs: Vec<SheetRef>,
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// A reference to a sheet, found in a formula: `[n]` is the
    /// external workbook's number.
    #[derive(Debug, PartialEq)]
    pub(crate) struct FormulaSheet {
        pub external: Option<usize>,
        pub sheet: String,
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// The sheets a formula's references name: `Data!A1`,
    /// `'My Sheet'!A1:B2`, `[1]Other!A1`, `'Jan:Mar'!A1` (both ends).
    /// Text in `"..."` is not a reference; `#REF!` is not a sheet.
    pub(crate) fn formula_sheets(f: &str) -> Vec<FormulaSheet> {
        let chars: Vec<char> = f.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
        while i < chars.len() {
            let c = chars[i];
            if c == '"' {
                // A string literal; `""` is a quote inside it.
                i += 1;
                while i < chars.len() {
                    if chars[i] == '"' {
                        if chars.get(i + 1) == Some(&'"') {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
                continue;
            }
            let start = i;
            let (external, name);
            if c == '\'' {
                // 'quoted name'!  ('' is a quote inside).
                let mut j = i + 1;
                let mut text = String::new();
                let mut closed = false;
                while j < chars.len() {
                    if chars[j] == '\'' {
                        if chars.get(j + 1) == Some(&'\'') {
                            text.push('\'');
                            j += 2;
                            continue;
                        }
                        closed = true;
                        break;
                    }
                    text.push(chars[j]);
                    j += 1;
                }
                if !closed || chars.get(j + 1) != Some(&'!') {
                    i = j + 1;
                    continue;
                }
                i = j + 2;
                let (ext, rest) = split_external(&text);
                external = ext;
                name = rest;
            } else if is_name(c) || c == '[' {
                if start > 0 && chars[start - 1] == '#' {
                    // `#REF!` and friends. The first character is always
                    // skipped: a `[` is not a name character, and `#[`
                    // left `i` where it was, so the loop never ended.
                    i += 1;
                    while i < chars.len() && is_name(chars[i]) {
                        i += 1;
                    }
                    continue;
                }
                let mut j = i;
                let mut text = String::new();
                if chars[j] == '[' {
                    while j < chars.len() && chars[j] != ']' {
                        text.push(chars[j]);
                        j += 1;
                    }
                    text.push(']');
                    j += 1;
                }
                while j < chars.len() && (is_name(chars[j]) || chars[j] == ':') {
                    text.push(chars[j]);
                    j += 1;
                }
                if chars.get(j) != Some(&'!') || text.is_empty() {
                    i = j.max(i + 1);
                    continue;
                }
                i = j + 1;
                let (ext, rest) = split_external(&text);
                external = ext;
                name = rest;
            } else {
                i += 1;
                continue;
            }
            // `Sheet1:Sheet3` names the sheets from one to the other;
            // both ends are kept.
            for part in name.split(':') {
                let part = part.trim();
                if !part.is_empty() {
                    out.push(FormulaSheet {
                        external,
                        sheet: part.to_string(),
                    });
                }
            }
        }
        out
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// `[3]Sheet` -> (Some(3), "Sheet"); a name with no bracket prefix
    /// is local. A path form (`C:\dir\[book.xlsx]Sheet`) names no
    /// numbered link, so it counts as external with number 0.
    fn split_external(text: &str) -> (Option<usize>, String) {
        if let Some(rest) = text.strip_prefix('[')
            && let Some(end) = rest.find(']')
        {
            let n = rest[..end].parse::<usize>().unwrap_or(0);
            return (Some(n), rest[end + 1..].to_string());
        }
        if let (Some(open), Some(close)) = (text.find('['), text.find(']'))
            && open < close
        {
            return (Some(0), text[close + 1..].to_string());
        }
        (None, text.to_string())
    }

    #[cfg(any(feature = "xlsx", feature = "npy"))]
    /// The formulas in a worksheet's XML, as they are read from `r`.
    fn each_formula(mut r: impl std::io::Read, mut on_formula: impl FnMut(&str)) {
        let mut buf = String::new();
        let mut chunk = vec![0u8; 64 * 1024];
        let mut carry: Vec<u8> = Vec::new();
        let mut formulas = 0usize;
        loop {
            let n = match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            carry.extend_from_slice(&chunk[..n]);
            // Keep an incomplete UTF-8 tail for the next chunk.
            let valid = match std::str::from_utf8(&carry) {
                Ok(_) => carry.len(),
                Err(e) => e.valid_up_to(),
            };
            buf.push_str(&String::from_utf8_lossy(&carry[..valid]));
            carry.drain(..valid);
            let mut pos = 0;
            loop {
                let Some(at) = buf[pos..].find("<f").map(|p| p + pos) else {
                    // Keep a possible `<` at the very end.
                    pos = buf.len().saturating_sub(1);
                    while !buf.is_char_boundary(pos) {
                        pos -= 1;
                    }
                    break;
                };
                let Some(gt) = buf[at..].find('>').map(|p| p + at) else {
                    pos = at;
                    break;
                };
                let tag = &buf[at + 2..gt];
                // `<f>` / `<f t="shared" ...>`, not `<formula1>` or `<fill>`.
                let is_f =
                    tag.is_empty() || tag.starts_with(|c: char| c.is_whitespace() || c == '/');
                if !is_f || tag.ends_with('/') {
                    pos = gt + 1;
                    continue;
                }
                let Some(end) = buf[gt..].find("</f>").map(|p| p + gt) else {
                    // Not all here yet; a formula that never ends is dropped.
                    if buf.len() - at > 4 * MAX_FORMULA_CHARS {
                        pos = gt + 1;
                        continue;
                    }
                    pos = at;
                    break;
                };
                let text = &buf[gt + 1..end];
                if !text.is_empty() && text.chars().count() <= MAX_FORMULA_CHARS {
                    on_formula(&xml_unescape_text(text));
                }
                formulas += 1;
                pos = end + 4;
                if formulas >= MAX_FORMULAS_PER_SHEET {
                    return;
                }
            }
            buf.drain(..pos);
        }
    }

    /// A spreadsheet's links to other files and between its sheets.
    /// `.xlsx` and the other Open XML workbooks; `None` for any other
    /// file.
    #[cfg(any(feature = "xlsx", feature = "npy"))]
    pub(crate) fn workbook(path: &Path, ext: &str) -> Option<WorkbookFacts> {
        if !matches!(ext, "xlsx" | "xlsm" | "xltx" | "xltm" | "xlam") {
            return None;
        }
        let mut zip = zip_support::ZipArchive::open(path).ok()?;
        let read = |zip: &mut zip_support::ZipArchive, name: &str| -> Option<String> {
            zip.read(name)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        };
        let workbook = read(&mut zip, "xl/workbook.xml")?;
        let rels = read(&mut zip, "xl/_rels/workbook.xml.rels").unwrap_or_default();
        // relationship id -> target
        let mut target_of: HashMap<String, String> = HashMap::new();
        for t in rels.split('<').filter(|t| t.starts_with("Relationship ")) {
            if let (Some(id), Some(target)) = (attr(t, "Id"), attr(t, "Target")) {
                target_of.insert(id, target);
            }
        }
        let part = |target: &str| -> String {
            match target.strip_prefix('/') {
                Some(abs) => abs.to_string(),
                None => format!("xl/{target}"),
            }
        };
        // The sheets, with the part holding each.
        let mut sheets: Vec<(String, String)> = Vec::new();
        for t in workbook.split('<').filter(|t| t.starts_with("sheet ")) {
            if let (Some(name), Some(id)) = (attr(t, "name"), attr(t, "r:id"))
                && let Some(target) = target_of.get(&id)
            {
                sheets.push((name, part(target)));
            }
        }
        // External workbooks, numbered by their place in the list.
        let mut external: Vec<String> = Vec::new();
        for t in workbook
            .split('<')
            .filter(|t| t.starts_with("externalReference "))
        {
            let Some(id) = attr(t, "r:id") else { continue };
            let target = target_of
                .get(&id)
                .map(|t| part(t))
                .and_then(|link| {
                    let (dir, file) = link.rsplit_once('/')?;
                    let rels = read(&mut zip, &format!("{dir}/_rels/{file}.rels"))?;
                    rels.split('<')
                        .filter(|t| t.starts_with("Relationship "))
                        .find_map(|t| attr(t, "Target"))
                })
                .unwrap_or_default();
            external.push(target);
        }
        let mut facts = WorkbookFacts {
            external: external.iter().filter(|t| !t.is_empty()).cloned().collect(),
            refs: Vec::new(),
        };
        for (name, part) in &sheets {
            let Ok(tmp) = zip.read_to_temp(part) else {
                continue;
            };
            let Ok(file) = fs::File::open(tmp.path()) else {
                continue;
            };
            let mut counts: BTreeMap<(Option<String>, String), u32> = BTreeMap::new();
            each_formula(std::io::BufReader::new(file), |formula| {
                let mut seen: Vec<(Option<String>, String)> = Vec::new();
                for r in formula_sheets(formula) {
                    let ext = r.external.map(|n| {
                        n.checked_sub(1)
                            .and_then(|k| external.get(k))
                            .cloned()
                            .unwrap_or_default()
                    });
                    if ext.is_none() && &r.sheet == name {
                        continue;
                    }
                    let key = (ext, r.sheet);
                    if !seen.contains(&key) {
                        seen.push(key);
                    }
                }
                for key in seen {
                    let n = counts.entry(key).or_insert(0);
                    *n = n.saturating_add(1);
                }
            });
            for ((ext, to), count) in counts {
                facts.refs.push(SheetRef {
                    from: name.clone(),
                    external: ext,
                    to,
                    count,
                });
            }
        }
        Some(facts)
    }

    /// Author and organization of a document whose properties are not in
    /// a zip package: RTF's `\info` group and an EPUB's package file.
    pub(crate) fn properties(path: &Path, ext: &str) -> Vec<(String, String)> {
        match ext {
            "rtf" => rtf(path).map(|d| d.meta).unwrap_or_default(),
            #[cfg(any(feature = "xlsx", feature = "npy"))]
            "epub" => epub(path).map(|d| d.meta).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn rtf_lines(rtf: &str) -> Vec<String> {
            rtf_bytes(rtf.as_bytes()).expect("rtf").lines
        }

        #[test]
        fn rtf_escapes_unicode_and_code_pages() {
            // A surrogate pair is one character; `\uc1` drops the fallback.
            assert_eq!(
                rtf_lines(r"{\rtf1\ansi\ansicpg1252\uc1 caf\'e9 \u55357?\u56832? \u8217?s\par}"),
                ["café 😀 ’s"]
            );
            // The code page decides what a high byte is.
            assert_eq!(
                rtf_lines(r"{\rtf1\ansi\ansicpg1251 \'cf\'f0\'e8\par}"),
                ["При"]
            );
            // `\uc0` has no fallback character to drop.
            assert_eq!(rtf_lines(r"{\rtf1\uc0 \u233 e\par}"), ["ée"]);
        }

        #[test]
        fn rtf_skips_what_is_not_text() {
            let rtf = r"{\rtf1{\fonttbl{\f0 Arial;}}{\*\generator X;}{\stylesheet{\s0 Normal;}}\pard Hello{\pict\bin3 }}}}world\par}";
            assert_eq!(rtf_lines(rtf), ["Helloworld"]);
            assert!(rtf_bytes(b"not rtf").is_none());
        }

        #[test]
        fn rtf_collects_hyperlinks_and_properties() {
            let d = rtf_bytes(
                    br#"{\rtf1{\info{\author Jane Smith}{\company Acme}}{\field{\*\fldinst HYPERLINK "https://x.org/a"}{\fldrslt link text}} end\par}"#,
                )
                .unwrap();
            assert_eq!(d.lines, ["link text end", "https://x.org/a"]);
            assert_eq!(
                d.meta,
                [
                    ("author".to_string(), "Jane Smith".to_string()),
                    ("organization".to_string(), "Acme".to_string())
                ]
            );
        }

        #[test]
        fn rtf_survives_broken_input() {
            for rtf in [
                r"{\rtf1 {{{{",
                r"{\rtf1 \",
                r"{\rtf1 \u",
                r"{\rtf1 \'",
                r"{\rtf1 \bin99999999999 x}",
                r"{\rtf1 }}}}",
            ] {
                let _ = rtf_bytes(rtf.as_bytes());
            }
        }

        #[cfg(any(feature = "xlsx", feature = "npy"))]
        #[test]
        fn formulas_name_the_sheets_they_read() {
            let sheets = |f: &str| -> Vec<(Option<usize>, String)> {
                formula_sheets(f)
                    .into_iter()
                    .map(|r| (r.external, r.sheet))
                    .collect()
            };
            let local = |names: &[&str]| -> Vec<(Option<usize>, String)> {
                names.iter().map(|n| (None, n.to_string())).collect()
            };
            assert_eq!(sheets("SUM(Data!B2:B6)"), local(&["Data"]));
            assert_eq!(
                sheets("'It''s here'!A1+Data!B1"),
                local(&["It's here", "Data"])
            );
            assert_eq!(sheets(r#""Data!A1"&Other!B1"#), local(&["Other"]));
            assert_eq!(sheets(r#"IF(A1>1,"x""y Z!A1",Z!A1)"#), local(&["Z"]));
            assert_eq!(sheets("[1]Rates!B2"), [(Some(1), "Rates".to_string())]);
            assert_eq!(
                sheets("'[2]My Sheet'!A1"),
                [(Some(2), "My Sheet".to_string())]
            );
            assert_eq!(sheets("SUM(Jan:Mar!A1)"), local(&["Jan", "Mar"]));
            assert_eq!(
                sheets("#REF!+Sheet1!A1+Sheet2!#REF!"),
                local(&["Sheet1", "Sheet2"])
            );
            assert!(sheets("Table1[Col]+SUM(A1:B2)+Name").is_empty());
            assert!(sheets("").is_empty());
            assert!(sheets("'unterminated!A1").is_empty());
        }

        /// `#[` made `formula_sheets` loop for ever: the skip of an error
        /// name such as `#REF!` did not move past a `[`. The second input
        /// is the one that the fuzz run of phase 0c found (target
        /// `formula_references`, iteration 1893, input seed
        /// 14968263386026622545), byte for byte
        /// (docs/history/34-graph-parser-fuzzing.md).
        #[cfg(any(feature = "xlsx", feature = "npy"))]
        #[test]
        fn an_error_name_before_a_bracket_ends() {
            assert!(formula_sheets("#[").is_empty());
            let found = "\u{1b}2]Sh%et1%A1#[1\u{10}]'Q 1'!B2";
            assert_eq!(found.len(), 25);
            assert_eq!(
                formula_sheets(found),
                [FormulaSheet {
                    external: None,
                    sheet: "Q 1".to_string()
                }]
            );
            assert_eq!(
                formula_sheets("#[1]Data!A1+#REF!+Other!B2")
                    .into_iter()
                    .map(|r| r.sheet)
                    .collect::<Vec<_>>(),
                ["Data", "Other"]
            );
        }

        #[cfg(any(feature = "xlsx", feature = "npy"))]
        #[test]
        fn odf_paragraphs_in_order_with_spaces_tabs_and_links() {
            let xml = "<office:text><text:p>a<text:s text:c=\"2\"/>b<text:tab/>c</text:p>\
                    <text:h>Head &amp; <text:span>span</text:span></text:h>\
                    <text:p><text:a xlink:href=\"https://x.org/\">l</text:a><text:note><text:note-citation>1</text:note-citation>\
                    <text:note-body><text:p>note</text:p></text:note-body></text:note></text:p></office:text>";
            assert_eq!(
                odf_paragraphs(xml),
                ["a  b c", "Head & span", "l", "note", "https://x.org/"]
            );
        }

        #[cfg(any(feature = "xlsx", feature = "npy"))]
        #[test]
        fn html_lines_drop_scripts_and_keep_block_breaks() {
            let html = "<html><head><title>no</title></head><body><h1>Title</h1><script>var a = '<p>x</p>';</script>\
                    <p>One <b>two</b><br/>three &amp; four</p><style>p { }</style><p><a href=\"https://x.org/q\">link</a> <a href=\"#top\">top</a></p></body></html>";
            assert_eq!(
                html_lines(html),
                [
                    "Title",
                    "One two",
                    "three & four",
                    "link top",
                    "https://x.org/q"
                ]
            );
        }

        #[test]
        fn the_word_style_rtf_fixture_reads_as_expected() {
            let d = rtf(Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/edge_rtf_word_style.rtf"
            )))
            .unwrap();
            assert_eq!(
                d.lines[0],
                "Café résumé –  em dash ’s apostrophe and 😀 emoji."
            );
            assert_eq!(d.lines[2], "after picture");
            assert_eq!(d.lines[4], "cd");
            assert_eq!(d.lines.last().unwrap(), "https://acme-corp.com/budget");
            let authors: Vec<&str> = d
                .meta
                .iter()
                .filter(|(k, _)| k == "author")
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(authors, ["Jane Smith", "Tom Brown"]);
        }
    }
}

/// The text of an Office Open XML document or presentation (`.docx`,
/// `.pptx`, and their macro-enabled and template variants), one
/// string per paragraph, plus the targets of its external
/// relationships (hyperlinks, linked files) - read for the graph
/// only; these aren't formats sniff-rs profiles as data. Word:
/// the body, headers, footers, footnotes, endnotes, and comments.
/// PowerPoint: every slide and its speaker notes, in slide order.
/// `None` for anything else, or a file that isn't a readable zip.
#[cfg(any(feature = "xlsx", feature = "npy"))]
fn ooxml_text(path: &Path, ext: &str) -> Option<Vec<String>> {
    let word = matches!(ext, "docx" | "docm" | "dotx" | "dotm");
    let slides = matches!(ext, "pptx" | "pptm" | "potx" | "potm" | "ppsx");
    if !word && !slides {
        return None;
    }
    let mut zip = zip_support::ZipArchive::open(path).ok()?;
    let part_number = |name: &str| -> u64 {
        name.rsplit('/')
            .next()
            .unwrap_or("")
            .trim_end_matches(".xml")
            .trim_start_matches(|c: char| c.is_ascii_alphabetic())
            .parse()
            .unwrap_or(0)
    };
    let mut parts: Vec<String> = zip
        .names()
        .filter(|n| {
            if word {
                n.starts_with("word/")
                    && n.ends_with(".xml")
                    && !n[5..].contains('/')
                    && [
                        "document",
                        "header",
                        "footer",
                        "footnotes",
                        "endnotes",
                        "comments",
                    ]
                    .iter()
                    .any(|p| n[5..].starts_with(p))
            } else {
                (n.starts_with("ppt/slides/slide") || n.starts_with("ppt/notesSlides/notesSlide"))
                    && n.ends_with(".xml")
            }
        })
        .map(str::to_string)
        .collect();
    parts.sort_by(|a, b| {
        let body =
            |n: &str| !(n.contains("/header") || n.contains("/footer") || n.contains("notesSlide"));
        body(b)
            .cmp(&body(a))
            .then_with(|| part_number(a).cmp(&part_number(b)))
            .then_with(|| a.cmp(b))
    });
    let rels: Vec<String> = zip
        .names()
        .filter(|n| {
            n.ends_with(".rels")
                && (n.starts_with("word/_rels/") || n.starts_with("ppt/slides/_rels/"))
        })
        .map(str::to_string)
        .collect();
    let mut lines = Vec::new();
    for part in parts {
        let bytes = zip.read(&part).ok()?;
        lines.extend(ooxml_paragraphs(&String::from_utf8_lossy(&bytes)));
    }
    for rel in rels {
        if let Ok(bytes) = zip.read(&rel) {
            lines.extend(external_targets(&String::from_utf8_lossy(&bytes)));
        }
    }
    Some(lines)
}

#[cfg(not(any(feature = "xlsx", feature = "npy")))]
fn ooxml_text(_path: &Path, _ext: &str) -> Option<Vec<String>> {
    None
}

/// The hash of an image and, on request, its plane (for the oracle).
#[allow(clippy::type_complexity)]
pub(crate) fn image_probe(
    path: &Path,
    plane: bool,
) -> (Option<u64>, Option<(usize, usize, Vec<u8>)>) {
    let p = if plane {
        image_hash::plane(path).map(|c| (c.w, c.h, c.data))
    } else {
        None
    };
    (image_hash::hash(path), p)
}

/// Places and days of one file, as a graph run would read them.
pub(crate) fn probe_places_and_days(
    path: &Path,
    cell: Option<f64>,
    timeline: bool,
) -> (Vec<String>, Vec<String>) {
    let opts = CollectOptions {
        samples: 3,
        include: Vec::new(),
        exclude: Vec::new(),
        progress: false,
        jobs: Some(1),
        cache_dir: None,
        patterns: Vec::new(),
        patterns_fingerprint: 0,
        people: false,
        git: false,
        databases: Vec::new(),
        geo_cell: cell,
        timeline,
        ignore: false,
    };
    let known = Arc::new(KnownFiles::new(std::iter::empty::<&str>()));
    let file = read_one(Path::new(""), path, &opts, &known);
    (file.places, file.days)
}

/// A file's own-property facts, by its extension.
pub(crate) fn file_facts(path: &Path) -> Vec<(String, String)> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    file_metadata(path, &extension_of(&name))
}

/// The count of sheets a formula names, for the fuzz tests of `fuzz_tests.rs`,
/// which cannot reach `doc_text`.
#[cfg(all(test, any(feature = "xlsx", feature = "npy")))]
pub(crate) fn fuzz_formula_sheets(formula: &str) -> usize {
    doc_text::formula_sheets(formula).len()
}

/// What the graph reads of a document, for `oracles doc-text-check` (tools/oracles).
pub(crate) fn document_text(path: &Path) -> Option<Vec<String>> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    office_text(path, &extension_of(&name))
}

/// The text of a document the graph reads without profiling: Word and
/// PowerPoint (OOXML), OpenDocument text, presentations and drawings,
/// EPUB and RTF. `None` for anything else.
fn office_text(path: &Path, ext: &str) -> Option<Vec<String>> {
    match ext {
        "rtf" => doc_text::rtf(path).map(|d| d.lines),
        #[cfg(any(feature = "xlsx", feature = "npy"))]
        "odt" | "odp" | "odg" | "ott" | "otp" | "otg" => doc_text::odf(path).map(|d| d.lines),
        #[cfg(any(feature = "xlsx", feature = "npy"))]
        "epub" => doc_text::epub(path).map(|d| d.lines),
        _ => ooxml_text(path, ext),
    }
}

#[cfg(any(feature = "xlsx", feature = "npy"))]
/// Paragraph texts of a WordprocessingML or DrawingML part: the
/// characters inside `<w:t>`/`<a:t>`/`<m:t>` runs, a `<w:tab/>` as a
/// tab and a break as a space, one string per `</w:p>`/`</a:p>`.
/// Markup-compatibility alternatives (ECMA-376 Part 3) are read the
/// way Word reads them: the `mc:Choice`, never the `mc:Fallback` -
/// Word writes every text box twice (a DrawingML shape and a VML
/// fallback), and reading both doubled its text.
fn ooxml_paragraphs(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut para = String::new();
    let mut in_text = false;
    let mut fallback_depth = 0usize;
    let mut i = 0;
    while i < xml.len() {
        if xml.as_bytes()[i] == b'<' {
            let Some(len) = xml[i..].find('>') else {
                break;
            };
            let tag = &xml[i + 1..i + len];
            let closing = tag.starts_with('/');
            let self_closing = tag.ends_with('/');
            let name = tag
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("");
            let local = name.rsplit(':').next().unwrap_or(name);
            if local == "Fallback" && !self_closing {
                if closing {
                    fallback_depth = fallback_depth.saturating_sub(1);
                } else {
                    fallback_depth += 1;
                }
                i += len + 1;
                continue;
            }
            if fallback_depth > 0 {
                i += len + 1;
                continue;
            }
            match (local, closing, self_closing) {
                ("t", false, false) => in_text = true,
                ("t", true, _) => in_text = false,
                ("tab", _, _) => para.push('\t'),
                ("br" | "cr", _, _) => para.push(' '),
                ("p", true, _) => {
                    if !para.trim().is_empty() {
                        out.push(std::mem::take(&mut para));
                    }
                    para.clear();
                }
                _ => {}
            }
            i += len + 1;
        } else {
            let next = xml[i..].find('<').map_or(xml.len(), |p| i + p);
            if in_text && fallback_depth == 0 {
                para.push_str(&xml_unescape_text(&xml[i..next]));
            }
            i = next;
        }
    }
    if !para.trim().is_empty() {
        out.push(para);
    }
    out
}

#[cfg(any(feature = "xlsx", feature = "npy"))]
/// `Target` values of the `TargetMode="External"` relationships in a
/// `.rels` part: hyperlinks and linked files.
fn external_targets(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    for element in xml.split('<').filter(|e| e.starts_with("Relationship ")) {
        if !element.contains("TargetMode=\"External\"") {
            continue;
        }
        if let Some(start) = element.find("Target=\"") {
            let rest = &element[start + 8..];
            if let Some(end) = rest.find('"') {
                out.push(xml_unescape_text(&rest[..end]));
            }
        }
    }
    out
}

/// XML character references and the five predefined entities.
fn xml_unescape_text(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let Some(semi) = rest.find(';').filter(|p| *p <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Markup whose tags are stripped before counting words (the tags'
/// own attributes still get scanned for identifiers and file names).
fn is_markup(ext: &str) -> bool {
    matches!(ext, "html" | "htm" | "xhtml" | "xml" | "svg")
}

/// A file this tool doesn't profile, read as text if it is text: no
/// NUL byte and valid UTF-8 in its first 8 KiB. Returns `None` for
/// anything binary. Lines past `MAX_TEXT_SCAN_BYTES`, or past the
/// first invalid UTF-8 line, are left unread (`true` in the result).
fn scan_text_file(
    path: &Path,
    ext: &str,
    known: &Arc<KnownFiles>,
) -> Option<(ColumnContent, bool)> {
    use std::io::{BufRead, Read};
    let mut f = fs::File::open(path).ok()?;
    let mut head = vec![0u8; 8192];
    let mut filled = 0;
    while filled < head.len() {
        match f.read(&mut head[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    head.truncate(filled);
    if head.is_empty() || head.contains(&0) {
        return None;
    }
    match std::str::from_utf8(&head) {
        Ok(_) => {}
        // A multi-byte character cut by the 8 KiB boundary is fine;
        // anything else is not text.
        Err(e) if e.error_len().is_none() && filled == head.capacity() => {}
        Err(_) => return None,
    }
    let f = fs::File::open(path).ok()?;
    let _scan = ScanGuard::new(Some(known.clone()));
    let mut acc = content_scan::ContentAccumulator::new(false);
    let markup = is_markup(ext);
    let mut in_tag = false;
    let mut read: u64 = 0;
    let mut truncated = false;
    let mut reader = std::io::BufReader::new(f);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(n) => read += n as u64,
            Err(_) => {
                truncated = true;
                break;
            }
        }
        if markup {
            let words = strip_tags(&line, &mut in_tag);
            acc.scan(line.trim(), &words);
        } else {
            acc.push(&line);
        }
        if read >= MAX_TEXT_SCAN_BYTES {
            truncated = true;
            break;
        }
    }
    Some((acc.finish("String"), truncated))
}

/// Text outside `<...>` tags, a tag becoming a space; `in_tag` carries
/// an open tag across lines.
fn strip_tags(line: &str, in_tag: &mut bool) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        match c {
            '<' => *in_tag = true,
            '>' if *in_tag => {
                *in_tag = false;
                out.push(' ');
            }
            _ if !*in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

// ---- The graph ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NodeType {
    File,
    Table,
    Entity,
    Schema,
    /// A directory of the input (only with `--folders`).
    Folder,
    /// A column shared by tables, or one a query uses (only with
    /// `--columns`).
    Column,
    /// Someone mail, contacts, calendars or document properties name
    /// (only with `--people`).
    Person,
}

impl NodeType {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            NodeType::File => "file",
            NodeType::Table => "table",
            NodeType::Entity => "entity",
            NodeType::Schema => "schema",
            NodeType::Folder => "folder",
            NodeType::Column => "column",
            NodeType::Person => "person",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<NodeType> {
        match s {
            "file" => Some(NodeType::File),
            "table" => Some(NodeType::Table),
            "entity" => Some(NodeType::Entity),
            "schema" => Some(NodeType::Schema),
            "folder" => Some(NodeType::Folder),
            "column" => Some(NodeType::Column),
            "person" => Some(NodeType::Person),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Relation {
    Contains,
    HasSchema,
    Joins,
    References,
    /// A source file importing another (directed, importer to imported).
    Imports,
    /// A script, notebook or query reading a file or table (directed).
    Reads,
    /// A script, notebook or query writing a file or table (directed).
    Writes,
    Mentions,
    SharesIds,
    SimilarTo,
    SameName,
    /// Two tables that both reference the same owner through the same
    /// key: a real join, but derived from those two references.
    SharesKey,
    /// A file whose bytes are identical to another's.
    DuplicateOf,
    /// A file whose own properties name a person or organization.
    Metadata,
    /// A file or folder sitting in a folder (only with `--folders`).
    InFolder,
    /// A link someone else asserted (an agent, a person, a config
    /// file) under a name this tool has no relation for; the name rides
    /// on the link as its `label`.
    RelatedTo,
    /// A table (or a schema) to a column node it has (`--columns`).
    HasColumn,
    /// Two column nodes that hold the same thing under two names - a
    /// join between `cust_id` and `customer_id` (`--columns`).
    SameColumn,
    /// A table whose column has another type than the same column in
    /// most other tables (`--columns`).
    TypeDrift,
    /// A program or query to a column it uses (`--columns`).
    UsesColumn,
    /// A file to a person named in it - a mailbox's sender or
    /// recipient, an address book's card, a calendar's organizer or
    /// attendee (`--people`).
    Involves,
    /// A document to the person its properties name as author, found
    /// by address or by name (`--people`).
    AuthoredBy,
    /// Two person nodes that bear the same name (`--people`).
    SamePerson,
    /// A person to the organization their address belongs to
    /// (`--people`).
    MemberOf,
    /// Two files that change in the same commits (`--git`).
    ChangesWith,
    /// A file or table to the older version of it, as the names say.
    VersionOf,
    /// A file or table to what it was made from: what a script that
    /// writes it also reads.
    DerivedFrom,
    /// A file to the database table it is an export of.
    ExportedFrom,
    /// Two pictures that look alike: the same picture resized or saved
    /// again.
    LooksLike,
    /// A file and a coarse place (a grid cell) or a day it is about
    /// (`--geo`, `--timeline`).
    Near,
}

/// The names `--relation` accepts, in declaration order.
pub(crate) fn relation_names() -> Vec<&'static str> {
    Relation::ALL.iter().map(|r| r.as_str()).collect()
}

/// The names `--type` accepts.
pub(crate) fn node_type_names() -> Vec<&'static str> {
    [
        NodeType::File,
        NodeType::Table,
        NodeType::Entity,
        NodeType::Schema,
        NodeType::Folder,
        NodeType::Column,
        NodeType::Person,
    ]
    .iter()
    .map(|t| t.as_str())
    .collect()
}

impl Relation {
    pub(crate) const ALL: [Relation; 30] = [
        Relation::Contains,
        Relation::HasSchema,
        Relation::Joins,
        Relation::References,
        Relation::Imports,
        Relation::Reads,
        Relation::Writes,
        Relation::Mentions,
        Relation::SharesIds,
        Relation::SimilarTo,
        Relation::SameName,
        Relation::SharesKey,
        Relation::DuplicateOf,
        Relation::Metadata,
        Relation::InFolder,
        Relation::RelatedTo,
        Relation::HasColumn,
        Relation::SameColumn,
        Relation::TypeDrift,
        Relation::UsesColumn,
        Relation::Involves,
        Relation::AuthoredBy,
        Relation::SamePerson,
        Relation::MemberOf,
        Relation::ChangesWith,
        Relation::VersionOf,
        Relation::DerivedFrom,
        Relation::ExportedFrom,
        Relation::LooksLike,
        Relation::Near,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Relation::Contains => "contains",
            Relation::HasSchema => "has_schema",
            Relation::Joins => "joins",
            Relation::References => "references",
            Relation::Imports => "imports",
            Relation::Reads => "reads",
            Relation::Writes => "writes",
            Relation::Mentions => "mentions",
            Relation::SharesIds => "shares_identifiers",
            Relation::SimilarTo => "similar_to",
            Relation::SameName => "same_name",
            Relation::SharesKey => "shares_key",
            Relation::DuplicateOf => "duplicate_of",
            Relation::Metadata => "metadata",
            Relation::InFolder => "in_folder",
            Relation::RelatedTo => "related_to",
            Relation::HasColumn => "has_column",
            Relation::SameColumn => "same_column",
            Relation::TypeDrift => "type_drift",
            Relation::UsesColumn => "uses_column",
            Relation::Involves => "involves",
            Relation::AuthoredBy => "authored_by",
            Relation::SamePerson => "same_person",
            Relation::MemberOf => "member_of",
            Relation::ChangesWith => "changes_with",
            Relation::VersionOf => "version_of",
            Relation::DerivedFrom => "derived_from",
            Relation::ExportedFrom => "exported_from",
            Relation::LooksLike => "looks_like",
            Relation::Near => "near",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Relation> {
        Relation::ALL.into_iter().find(|r| r.as_str() == s)
    }

    /// A file holding its own tables: structure, not a relationship
    /// to anything else. Degree rankings ("god nodes") and the
    /// isolated-file check leave it out.
    pub(crate) fn structural(self) -> bool {
        matches!(
            self,
            Relation::Contains | Relation::InFolder | Relation::HasColumn
        )
    }

    /// A link implied by two others (two tables referencing one
    /// owner): real, kept, and left out of degree counts so a hub
    /// with forty spokes doesn't read as forty-one mutual hubs.
    pub(crate) fn derived(self) -> bool {
        matches!(self, Relation::SharesKey | Relation::TypeDrift)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Conf {
    Extracted,
    Inferred,
    Ambiguous,
}

impl Conf {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Conf::Extracted => "EXTRACTED",
            Conf::Inferred => "INFERRED",
            Conf::Ambiguous => "AMBIGUOUS",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Conf> {
        match s.to_ascii_uppercase().as_str() {
            "EXTRACTED" => Some(Conf::Extracted),
            "INFERRED" => Some(Conf::Inferred),
            "AMBIGUOUS" => Some(Conf::Ambiguous),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct KgNode {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) node_type: NodeType,
    /// File/table: the data type (`csv`, `pdf`, `txt`, `png`, ...).
    /// Entity: its kind (`email`, `doi`, ...). Schema: `schema`.
    pub(crate) file_type: String,
    pub(crate) source_file: Option<String>,
    /// Everything else graph.json carries for this node.
    pub(crate) attrs: json_support::Map,
    pub(crate) community: usize,
}

/// Who a link comes from: this tool's own reading of the input, a
/// link handed in from outside (`--links`, `graph merge`), or one a
/// person wrote into the config file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Provenance {
    Extracted,
    External,
    Manual,
}

impl Provenance {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Provenance::Extracted => "extracted",
            Provenance::External => "external",
            Provenance::Manual => "manual",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Provenance> {
        match s {
            "extracted" => Some(Provenance::Extracted),
            "external" => Some(Provenance::External),
            "manual" => Some(Provenance::Manual),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct KgEdge {
    pub(crate) source: usize,
    pub(crate) target: usize,
    pub(crate) relation: Relation,
    pub(crate) confidence: Conf,
    pub(crate) score: f64,
    pub(crate) weight: f64,
    pub(crate) evidence: Vec<String>,
    /// The link points from `source` to `target` (a foreign key from
    /// the referencing table to the referenced one); every other link
    /// is undirected.
    pub(crate) directed: bool,
    pub(crate) provenance: Provenance,
    /// Who asserted an external or manual link, as they named
    /// themselves.
    pub(crate) by: Option<String>,
    /// The relation's own name when it is a `related_to` link.
    pub(crate) label: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Community {
    pub(crate) label: String,
    pub(crate) members: Vec<usize>,
}

#[derive(Clone)]
pub(crate) struct KnowledgeGraph {
    pub(crate) input: String,
    pub(crate) nodes: Vec<KgNode>,
    pub(crate) edges: Vec<KgEdge>,
    pub(crate) communities: Vec<Community>,
    /// File references that named no input file (or too many).
    pub(crate) unresolved_references: usize,
    /// The files nothing links to, with what could link them (only
    /// with `--unlinked-report`).
    pub(crate) unlinked: Vec<Unlinked>,
}

/// One file that shares nothing detectable with any other, and what
/// there is to go on in linking it by hand or by an agent.
#[derive(Clone)]
pub(crate) struct Unlinked {
    /// The file's node.
    pub(crate) node: usize,
    pub(crate) why: String,
    pub(crate) terms: Vec<String>,
    /// (kind, value) of the identifiers found in it.
    pub(crate) entities: Vec<(String, String)>,
    pub(crate) columns: Vec<String>,
    /// Files that share a few words with it, below the similarity bar:
    /// (node, cosine, the words).
    pub(crate) candidates: Vec<(usize, f64, Vec<String>)>,
}

/// Distinct neighbors of every node, over non-structural, non-derived
/// links.
fn content_degrees_of(nodes: usize, edges: &[KgEdge]) -> Vec<usize> {
    let mut neighbors: Vec<HashSet<usize>> = vec![HashSet::new(); nodes];
    for e in edges {
        if e.relation.structural() || e.relation.derived() || e.source == e.target {
            continue;
        }
        neighbors[e.source].insert(e.target);
        neighbors[e.target].insert(e.source);
    }
    neighbors.iter().map(HashSet::len).collect()
}

impl KnowledgeGraph {
    /// Distinct neighbors of every node, over non-structural,
    /// non-derived links.
    pub(crate) fn content_degrees(&self) -> Vec<usize> {
        content_degrees_of(self.nodes.len(), &self.edges)
    }

    /// Distinct neighbors of every node, over every link.
    pub(crate) fn degrees(&self) -> Vec<usize> {
        let mut neighbors: Vec<HashSet<usize>> = vec![HashSet::new(); self.nodes.len()];
        for e in &self.edges {
            if e.source == e.target {
                continue;
            }
            neighbors[e.source].insert(e.target);
            neighbors[e.target].insert(e.source);
        }
        neighbors.iter().map(HashSet::len).collect()
    }

    /// Incident edge indices per node.
    pub(crate) fn incidence(&self) -> Vec<Vec<usize>> {
        let mut inc = vec![Vec::new(); self.nodes.len()];
        for (i, e) in self.edges.iter().enumerate() {
            inc[e.source].push(i);
            if e.target != e.source {
                inc[e.target].push(i);
            }
        }
        inc
    }
}

/// Everything one file's content scan found, merged across its
/// columns.
#[derive(Default)]
struct FileContent {
    /// entity -> (occurrences, the first column it was found in)
    entities: BTreeMap<(EntityKind, String), (u64, String)>,
    terms: HashMap<String, u64>,
    refs: Vec<String>,
    text_chars: u64,
    unmapped_chars: u64,
    entities_truncated: bool,
}

impl FileContent {
    fn absorb(&mut self, column: &str, content: &ColumnContent) {
        for (kind, value, count) in &content.entities {
            let slot = self
                .entities
                .entry((*kind, value.clone()))
                .or_insert((0, column.to_string()));
            slot.0 += u64::from(*count);
        }
        for (term, count) in &content.terms {
            *self.terms.entry(term.clone()).or_insert(0) += u64::from(*count);
        }
        for r in &content.refs {
            if !self.refs.contains(r) {
                self.refs.push(r.clone());
            }
        }
        self.text_chars += content.text_chars;
        self.unmapped_chars += content.unmapped_chars;
        self.entities_truncated |= content.entities_truncated;
    }
}

fn file_content(file: &KgFile) -> FileContent {
    let mut fc = FileContent::default();
    for (_, cols) in &file.tables {
        for col in cols {
            if let Some(content) = &col.content {
                fc.absorb(&col.name, content);
            }
        }
    }
    if let Some(text) = &file.text {
        fc.absorb("(text)", text);
    }
    fc
}

/// Entity node ids are `<kind>:<value>`.
pub(crate) fn entity_id(kind: EntityKind, value: &str) -> String {
    format!("{}:{value}", kind.as_str())
}

fn entity_label(kind: EntityKind, value: &str) -> String {
    match kind {
        EntityKind::Card => format!("card {}", value.split('#').next().unwrap_or(value)),
        _ => value.to_string(),
    }
}

struct Builder {
    nodes: Vec<KgNode>,
    edges: Vec<KgEdge>,
    node_index: HashMap<String, usize>,
}

impl Builder {
    fn add_node(
        &mut self,
        id: String,
        label: String,
        node_type: NodeType,
        file_type: String,
        source_file: Option<String>,
        attrs: json_support::Map,
    ) -> usize {
        if let Some(&i) = self.node_index.get(&id) {
            return i;
        }
        let i = self.nodes.len();
        self.node_index.insert(id.clone(), i);
        self.nodes.push(KgNode {
            id,
            label,
            node_type,
            file_type,
            source_file,
            attrs,
            community: 0,
        });
        i
    }

    #[allow(clippy::too_many_arguments)]
    fn add_edge(
        &mut self,
        source: usize,
        target: usize,
        relation: Relation,
        confidence: Conf,
        score: f64,
        weight: f64,
        evidence: Vec<String>,
    ) {
        self.edges.push(KgEdge {
            source,
            target,
            relation,
            confidence,
            score,
            weight,
            evidence,
            directed: false,
            provenance: Provenance::Extracted,
            by: None,
            label: None,
        });
    }
}

fn table_rows(cols: &[ColumnProfile]) -> usize {
    cols.first().map(|c| c.row_count).unwrap_or(0)
}

/// Column names and ideal types on a table-bearing node (the first 60).
fn insert_column_attrs(attrs: &mut json_support::Map, cols: &[ColumnProfile]) {
    attrs.insert(
        "column_names".to_string(),
        JsonValue::Array(
            cols.iter()
                .take(60)
                .map(|c| JsonValue::from(c.name.clone()))
                .collect(),
        ),
    );
    attrs.insert(
        "column_types".to_string(),
        JsonValue::Array(
            cols.iter()
                .take(60)
                .map(|c| JsonValue::from(c.ideal_type.clone()))
                .collect(),
        ),
    );
}

/// Build the graph from read files. Deterministic: the same files in
/// the same order always produce the same nodes, links, and
/// communities.
#[cfg(test)]
pub(crate) fn build(input: String, files: Vec<KgFile>) -> KnowledgeGraph {
    build_with(input, files, &BuildOptions::default())
        .expect("a build with no overrides cannot fail")
}

/// What a build adds beyond the content links.
pub(crate) struct BuildOptions {
    /// Folder nodes, so files in one directory pull together.
    pub(crate) folders: bool,
    /// Community resolution (see `louvain`); 1.0 is standard.
    pub(crate) resolution: f64,
    /// Column nodes for the columns tables share or queries use.
    pub(crate) columns: bool,
    /// Person nodes for the people mail, contacts and calendars name.
    pub(crate) people: bool,
    /// Links from outside, rejects, aliases and ignored identifiers.
    pub(crate) overrides: Overrides,
    /// Work out, for each file nothing links to, what could link it.
    pub(crate) unlinked_report: bool,
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            folders: false,
            resolution: 1.0,
            columns: false,
            people: false,
            overrides: Overrides::default(),
            unlinked_report: false,
        }
    }
}

pub(crate) fn build_with(
    input: String,
    files: Vec<KgFile>,
    opts: &BuildOptions,
) -> Result<KnowledgeGraph> {
    let mut b = Builder {
        nodes: Vec::new(),
        edges: Vec::new(),
        node_index: HashMap::new(),
    };
    let contents: Vec<FileContent> = files.iter().map(file_content).collect();

    // Files, and the tables inside multi-table files.
    let mut file_node = Vec::with_capacity(files.len());
    // (node, file index, table index) for every table of every
    // readable file: the node is the table's own node in a multi-table
    // file, the file's node otherwise.
    let mut table_nodes: Vec<(usize, usize, usize)> = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        let mut attrs = json_support::Map::new();
        attrs.insert("kind".to_string(), JsonValue::from(file.kind.as_str()));
        attrs.insert(
            "readable".to_string(),
            JsonValue::from(matches!(file.kind, FileKind::Data | FileKind::Text)),
        );
        attrs.insert("size_bytes".to_string(), JsonValue::from(file.size));
        if !file.tables.is_empty() {
            attrs.insert("tables".to_string(), JsonValue::from(file.tables.len()));
            let rows: usize = file.tables.iter().map(|(_, c)| table_rows(c)).sum();
            attrs.insert("rows".to_string(), JsonValue::from(rows));
            let columns: usize = file.tables.iter().map(|(_, c)| c.len()).sum();
            attrs.insert("columns".to_string(), JsonValue::from(columns));
        }
        let fc = &contents[fi];
        if matches!(file.kind, FileKind::Data | FileKind::Text) {
            attrs.insert("text_chars".to_string(), JsonValue::from(fc.text_chars));
        }
        if fc.text_chars >= 200 && fc.unmapped_chars > 0 {
            let pct = (fc.unmapped_chars as f64 / fc.text_chars as f64 * 1000.0).round() / 10.0;
            attrs.insert("unmapped_char_pct".to_string(), JsonValue::from(pct));
        }
        if file.truncated_scan {
            attrs.insert("scan_truncated".to_string(), JsonValue::from(true));
        }
        if let Some(code) = &file.code {
            attrs.insert(
                "language".to_string(),
                JsonValue::from(code.language.clone()),
            );
        }
        if fc.entities_truncated {
            // A column held more distinct identifiers than the scan
            // keeps (1,024 per column): some went unlinked.
            attrs.insert("identifiers_truncated".to_string(), JsonValue::from(true));
        }
        if let Some(err) = &file.error {
            attrs.insert("error".to_string(), JsonValue::from(err.clone()));
        }
        if let [(_, cols)] = file.tables.as_slice() {
            insert_column_attrs(&mut attrs, cols);
        }
        let node = b.add_node(
            file.rel.clone(),
            file.name.clone(),
            NodeType::File,
            file.file_type.clone(),
            Some(file.rel.clone()),
            attrs,
        );
        file_node.push(node);
        if file.tables.len() == 1 {
            table_nodes.push((node, fi, 0));
        } else {
            for (ti, (table, cols)) in file.tables.iter().enumerate() {
                let mut attrs = json_support::Map::new();
                attrs.insert("rows".to_string(), JsonValue::from(table_rows(cols)));
                attrs.insert("columns".to_string(), JsonValue::from(cols.len()));
                insert_column_attrs(&mut attrs, cols);
                let tnode = b.add_node(
                    format!("{}#{table}", file.rel),
                    table.clone(),
                    NodeType::Table,
                    file.file_type.clone(),
                    Some(file.rel.clone()),
                    attrs,
                );
                b.add_edge(
                    node,
                    tnode,
                    Relation::Contains,
                    Conf::Extracted,
                    1.0,
                    1.0,
                    vec![format!("table {table:?} of {}", file.name)],
                );
                table_nodes.push((tnode, fi, ti));
            }
        }
    }

    link_entities(&mut b, &files, &contents, &file_node, &opts.overrides);
    let code_links = link_code(&mut b, &files, &file_node, &table_nodes);
    let unresolved = link_references(&mut b, &files, &contents, &file_node, &code_links.typed);
    link_sheet_refs(&mut b, &files, &file_node, &table_nodes);
    link_changes_with(&mut b, &files, &file_node);
    link_same_names(&mut b, &files, &file_node);
    link_versions(&mut b, &files, &file_node);
    link_duplicates(&mut b, &files, &file_node);
    link_looks_like(&mut b, &files, &file_node);
    link_near(&mut b, &files, &file_node);
    link_metadata(&mut b, &files, &file_node);
    if opts.folders {
        link_folders(&mut b, &files, &file_node);
    }
    if opts.people {
        link_people(&mut b, &files, &file_node);
    }
    let doc_terms = link_similar(&mut b, &files, &contents, &file_node);
    let column_ctx = link_schemas_and_joins(&mut b, &files, &table_nodes);
    link_exports(&mut b, &files, &table_nodes);
    if opts.columns {
        link_columns(&mut b, &files, &file_node, &column_ctx, &code_links);
    }
    apply_overrides(&mut b.nodes, &mut b.edges, &opts.overrides)?;

    // Top terms on each file node, for labels and notes.
    for (fi, terms) in doc_terms.iter().enumerate() {
        if !terms.is_empty() {
            b.nodes[file_node[fi]].attrs.insert(
                "top_terms".to_string(),
                JsonValue::Array(
                    terms
                        .iter()
                        .take(8)
                        .map(|(t, _)| JsonValue::from(t.clone()))
                        .collect(),
                ),
            );
        }
    }

    let membership = louvain(
        b.nodes.len(),
        &b.edges
            .iter()
            .map(|e| (e.source, e.target, e.weight))
            .collect::<Vec<_>>(),
        opts.resolution,
    );
    let communities = communities_from(&mut b.nodes, &membership, &doc_terms, &file_node, &b.edges);

    let unlinked = if opts.unlinked_report {
        unlinked_files(
            &b.nodes, &b.edges, &files, &contents, &doc_terms, &file_node,
        )
    } else {
        Vec::new()
    };
    let mut graph = KnowledgeGraph {
        input,
        nodes: b.nodes,
        edges: b.edges,
        communities,
        unresolved_references: unresolved,
        unlinked,
    };
    let degrees = graph.degrees();
    for (node, d) in graph.nodes.iter_mut().zip(degrees) {
        node.attrs.insert("degree".to_string(), JsonValue::from(d));
    }
    Ok(graph)
}

/// An identifier of a file with how often and where it was found.
type EntityRow<'a> = (&'a (EntityKind, String), &'a (u64, String));
/// A candidate's running score and the words that make it.
type WordScore<'a> = (f64, Vec<(f64, &'a str)>);

/// Terms two files must share to be offered as candidates.
const UNLINKED_MIN_SHARED: usize = 2;
/// Cosine floor for a candidate (a link needs `SIMILARITY_THRESHOLD`).
const UNLINKED_MIN_COSINE: f64 = 0.05;
/// Candidates listed per file.
const UNLINKED_CANDIDATES: usize = 5;

/// The files nothing links to (no link but structural ones), with what a
/// person or an agent has to go on: why nothing was found, the words and
/// identifiers in the file, and other files that share a few words with
/// it, below the similarity bar.
fn unlinked_files(
    nodes: &[KgNode],
    edges: &[KgEdge],
    files: &[KgFile],
    contents: &[FileContent],
    doc_terms: &[Vec<(String, f64)>],
    file_node: &[usize],
) -> Vec<Unlinked> {
    let degrees = content_degrees_of(nodes.len(), edges);
    let lonely: Vec<usize> = (0..files.len())
        .filter(|&fi| degrees[file_node[fi]] == 0)
        .collect();
    if lonely.is_empty() {
        return Vec::new();
    }
    // Inverted index of every file's weighted terms.
    let mut postings: HashMap<&str, Vec<(usize, f64)>> = HashMap::new();
    for (fi, v) in doc_terms.iter().enumerate() {
        for (t, w) in v {
            postings.entry(t.as_str()).or_default().push((fi, *w));
        }
    }
    let norm = |v: &[(String, f64)]| v.iter().map(|(_, w)| w * w).sum::<f64>().sqrt();
    let norms: Vec<f64> = doc_terms.iter().map(|v| norm(v)).collect();
    let mut out = Vec::new();
    for fi in lonely {
        let f = &files[fi];
        let fc = &contents[fi];
        let why = if let Some(e) = &f.error {
            format!("the file could not be read: {e}")
        } else if f.kind == FileKind::Binary {
            "binary file with no readable content (an image, video or archive): only a name, a folder or a person can tie it to others".to_string()
        } else if fc.text_chars == 0 {
            "no text found in it (a scan or image-only document has no text layer)".to_string()
        } else if fc.text_chars >= 200 && fc.unmapped_chars * 100 >= fc.text_chars {
            format!(
                "the text did not decode ({:.0}% of its characters have no Unicode mapping)",
                fc.unmapped_chars as f64 * 100.0 / fc.text_chars as f64
            )
        } else {
            "nothing shared with any other file: no common words, identifiers, names, references or columns".to_string()
        };
        let mut entities: Vec<EntityRow<'_>> = fc.entities.iter().collect();
        entities.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(b.0)));
        let entities: Vec<(String, String)> = entities
            .into_iter()
            .take(10)
            .map(|((k, v), _)| (k.as_str().to_string(), v.clone()))
            .collect();
        let mut columns: Vec<String> = Vec::new();
        for (_, cols) in &f.tables {
            for c in cols {
                if columns.len() < 20 && !columns.contains(&c.name) {
                    columns.push(c.name.clone());
                }
            }
        }
        let terms: Vec<String> = doc_terms[fi]
            .iter()
            .take(12)
            .map(|(t, _)| t.clone())
            .collect();
        // Candidates: other files sharing words, below the bar for a link.
        let mut scores: HashMap<usize, WordScore<'_>> = HashMap::new();
        if norms[fi] > 0.0 {
            for (t, wa) in &doc_terms[fi] {
                let Some(list) = postings.get(t.as_str()) else {
                    continue;
                };
                for (other, wb) in list {
                    if *other == fi {
                        continue;
                    }
                    let slot = scores.entry(*other).or_default();
                    slot.0 += wa * wb;
                    slot.1.push((wa * wb, t.as_str()));
                }
            }
        }
        let mut candidates: Vec<(usize, f64, Vec<String>)> = scores
            .into_iter()
            .filter(|(other, (_, shared))| {
                shared.len() >= UNLINKED_MIN_SHARED && norms[*other] > 0.0
            })
            .map(|(other, (dot, mut shared))| {
                let cos = dot / (norms[fi] * norms[other]);
                shared.sort_by(|a, b| {
                    b.0.partial_cmp(&a.0)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.1.cmp(b.1))
                });
                (
                    file_node[other],
                    cos,
                    shared
                        .into_iter()
                        .take(5)
                        .map(|(_, t)| t.to_string())
                        .collect(),
                )
            })
            .filter(|(_, cos, _)| *cos >= UNLINKED_MIN_COSINE)
            .collect();
        candidates.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| nodes[a.0].id.cmp(&nodes[b.0].id))
        });
        candidates.truncate(UNLINKED_CANDIDATES);
        out.push(Unlinked {
            node: file_node[fi],
            why,
            terms,
            entities,
            columns,
            candidates,
        });
    }
    out.sort_by(|a, b| nodes[a.node].id.cmp(&nodes[b.node].id));
    out
}

/// The `--unlinked-report` document: for each file nothing links to,
/// what it is, why nothing was found, what is in it, who looks close,
/// and an empty link ready to fill in and hand to `--links` or
/// `graph merge`.
pub(crate) fn render_unlinked(kg: &KnowledgeGraph) -> String {
    let str_array =
        |v: &[String]| JsonValue::Array(v.iter().cloned().map(JsonValue::from).collect());
    let mut files = Vec::new();
    for u in &kg.unlinked {
        let n = &kg.nodes[u.node];
        let mut o = json_support::Map::new();
        o.insert("id".to_string(), JsonValue::from(n.id.clone()));
        o.insert(
            "file_type".to_string(),
            JsonValue::from(n.file_type.clone()),
        );
        if let Some(size) = attr_f64(n, "size_bytes") {
            o.insert("size_bytes".to_string(), JsonValue::from(size as u64));
        }
        o.insert("why".to_string(), JsonValue::from(u.why.clone()));
        o.insert("terms".to_string(), str_array(&u.terms));
        o.insert(
            "identifiers".to_string(),
            JsonValue::Array(
                u.entities
                    .iter()
                    .map(|(k, v)| {
                        let mut e = json_support::Map::new();
                        e.insert("kind".to_string(), JsonValue::from(k.clone()));
                        e.insert("value".to_string(), JsonValue::from(v.clone()));
                        JsonValue::Object(e)
                    })
                    .collect(),
            ),
        );
        o.insert("columns".to_string(), str_array(&u.columns));
        o.insert(
            "candidates".to_string(),
            JsonValue::Array(
                u.candidates
                    .iter()
                    .map(|(other, cos, shared)| {
                        let mut c = json_support::Map::new();
                        c.insert(
                            "id".to_string(),
                            JsonValue::from(kg.nodes[*other].id.clone()),
                        );
                        c.insert(
                            "cosine".to_string(),
                            JsonValue::from((cos * 1000.0).round() / 1000.0),
                        );
                        c.insert("shared_terms".to_string(), str_array(shared));
                        JsonValue::Object(c)
                    })
                    .collect(),
            ),
        );
        let mut t = json_support::Map::new();
        t.insert("source".to_string(), JsonValue::from(n.id.clone()));
        t.insert("target".to_string(), JsonValue::from(""));
        t.insert("relation".to_string(), JsonValue::from("related_to"));
        t.insert("label".to_string(), JsonValue::from(""));
        t.insert("confidence".to_string(), JsonValue::from("INFERRED"));
        t.insert("evidence".to_string(), JsonValue::from(""));
        t.insert("by".to_string(), JsonValue::from(""));
        o.insert("link_template".to_string(), JsonValue::Object(t));
        files.push(JsonValue::Object(o));
    }
    let mut doc = json_support::Map::new();
    doc.insert("version".to_string(), JsonValue::from(1));
    doc.insert("input".to_string(), JsonValue::from(kg.input.clone()));
    doc.insert("count".to_string(), JsonValue::from(kg.unlinked.len()));
    doc.insert(
            "how_to_use".to_string(),
            JsonValue::from(
                "Each file below shares nothing detectable with any other. Read what is in it (terms, identifiers, columns) and the candidates, decide what it relates to, and for each real relation fill in the target (a node id from graph.json), a short relation label, the evidence, and who decided (by). Put the filled links in a JSON file as {\"links\": [...]} and either re-run `sniff-rs graph <INPUT> --links FILE` or add them with `sniff-rs graph merge graph.json FILE -o DIR`. Delete templates you leave empty.",
            ),
        );
    doc.insert("files".to_string(), JsonValue::Array(files));
    let mut text = json_support::to_pretty_string(&JsonValue::Object(doc));
    text.push('\n');
    text
}

/// One file's mention of an identifier: (file index, occurrences, the
/// first column it appeared in).
type Mention = (usize, u64, String);

/// Shared identifiers kept as their own nodes per exact set of files
/// sharing them; see `link_entities`.
const ENTITY_NODES_PER_FILE_SET: usize = 12;

/// Which shared identifiers become nodes first when a set of files
/// shares more than `ENTITY_NODES_PER_FILE_SET`: the most specific
/// kinds first.
fn kind_priority(kind: EntityKind) -> u16 {
    match kind {
        // What a project names itself is what it cares about most.
        EntityKind::Custom(i) => i,
        EntityKind::Email => 256,
        EntityKind::Iban => 257,
        EntityKind::Doi => 258,
        EntityKind::Isbn => 259,
        EntityKind::Vin => 260,
        EntityKind::Uuid => 261,
        EntityKind::Url => 262,
        EntityKind::Card => 263,
        EntityKind::Code => 264,
        EntityKind::Domain => 265,
        EntityKind::Ip => 266,
        EntityKind::Id => 267,
    }
}

/// `mentions`: every identifier two or more files share becomes an
/// entity node linked from each of them. An identifier only one file
/// mentions links nothing and is left out. A link to an entity many
/// files mention weighs less (it says less about any one pair).
///
/// Two to four files sharing a large set of identifiers (the same
/// customer list saved as CSV and as Excel shares every email in it)
/// keep the first `ENTITY_NODES_PER_FILE_SET` as nodes, most specific
/// kinds first, and the rest become one `shares_identifiers` link per
/// pair of those files, counted by kind - hundreds of nodes that each
/// connect the same two files say nothing one link doesn't.
fn link_entities(
    b: &mut Builder,
    files: &[KgFile],
    contents: &[FileContent],
    file_node: &[usize],
    ov: &Overrides,
) {
    let mut by_entity: BTreeMap<(EntityKind, String), Vec<Mention>> = BTreeMap::new();
    for (fi, fc) in contents.iter().enumerate() {
        for ((kind, value), (count, column)) in &fc.entities {
            let (mut kind, mut value) = (*kind, value.clone());
            if !ov.aliases.is_empty()
                && let Some(to) = ov.alias_of(&entity_id(kind, &value).to_lowercase())
                && let Some((k, v)) = to.split_once(':')
                && let Some(k) = EntityKind::parse(k)
            {
                (kind, value) = (k, v.to_string());
            }
            if ov.ignores(&entity_id(kind, &value).to_lowercase()) {
                continue;
            }
            let slot = by_entity.entry((kind, value)).or_default();
            // Two spellings aliased to one identifier from the same
            // file are one mention.
            if let Some(m) = slot.iter_mut().find(|m| m.0 == fi) {
                m.1 += *count;
            } else {
                slot.push((fi, *count, column.clone()));
            }
        }
    }
    let mut by_set: BTreeMap<Vec<usize>, Vec<(EntityKind, String)>> = BTreeMap::new();
    for ((kind, value), mentions) in &by_entity {
        if mentions.len() >= 2 {
            let set: Vec<usize> = mentions.iter().map(|m| m.0).collect();
            by_set.entry(set).or_default().push((*kind, value.clone()));
        }
    }
    let mut summarized: HashSet<(EntityKind, String)> = HashSet::new();
    for (set, mut shared) in by_set {
        if shared.len() <= ENTITY_NODES_PER_FILE_SET || set.len() > 4 {
            continue;
        }
        shared.sort_by(|x, y| (kind_priority(x.0), &x.1).cmp(&(kind_priority(y.0), &y.1)));
        let rest = &shared[ENTITY_NODES_PER_FILE_SET..];
        let mut kinds: BTreeMap<u16, (EntityKind, usize)> = BTreeMap::new();
        for (k, _) in rest {
            kinds.entry(kind_priority(*k)).or_insert((*k, 0)).1 += 1;
        }
        let breakdown = kinds
            .values()
            .map(|(k, n)| format!("{} {n}", k.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let examples = rest
            .iter()
            .take(3)
            .map(|(k, v)| entity_label(*k, v))
            .collect::<Vec<_>>()
            .join(", ");
        let confidence = if rest.iter().any(|(k, _)| k.is_validated()) {
            Conf::Extracted
        } else {
            Conf::Inferred
        };
        for (i, &x) in set.iter().enumerate() {
            for &y in &set[i + 1..] {
                b.add_edge(
                    file_node[x],
                    file_node[y],
                    Relation::SharesIds,
                    confidence,
                    1.0,
                    3.0,
                    vec![
                        format!(
                            "{} more identifiers only these {} files share ({breakdown})",
                            rest.len(),
                            set.len()
                        ),
                        format!("e.g. {examples}"),
                    ],
                );
            }
        }
        summarized.extend(rest.iter().cloned());
    }
    for ((kind, value), mentions) in by_entity {
        if mentions.len() < 2 || summarized.contains(&(kind, value.clone())) {
            continue;
        }
        let mut attrs = json_support::Map::new();
        attrs.insert("entity_kind".to_string(), JsonValue::from(kind.as_str()));
        attrs.insert("files".to_string(), JsonValue::from(mentions.len()));
        let node = b.add_node(
            entity_id(kind, &value),
            entity_label(kind, &value),
            NodeType::Entity,
            kind.as_str().to_string(),
            None,
            attrs,
        );
        let weight = 2.0 / (1.0 + mentions.len() as f64).ln();
        let confidence = if kind.is_validated() {
            Conf::Extracted
        } else {
            Conf::Inferred
        };
        for (fi, count, column) in mentions {
            let where_ = if files[fi].kind == FileKind::Text {
                String::new()
            } else {
                format!(" (column {column:?})")
            };
            let times = if count == 1 {
                "once".to_string()
            } else {
                format!("{count}×")
            };
            b.add_edge(
                file_node[fi],
                node,
                Relation::Mentions,
                confidence,
                if confidence == Conf::Extracted {
                    1.0
                } else {
                    0.6
                },
                weight,
                vec![format!("mentioned {times}{where_}")],
            );
        }
    }
}

/// `references`: a file naming another file. Resolved by file name; a
/// name several files share resolves by path (`data/x.csv`) or by
/// sitting in the same directory, and otherwise links to each
/// candidate as AMBIGUOUS (up to five - a name shared more widely than
/// that is left unresolved rather than guessed across). Returns how
/// many references stayed unresolved.
fn link_references(
    b: &mut Builder,
    files: &[KgFile],
    contents: &[FileContent],
    file_node: &[usize],
    typed: &HashSet<(usize, usize)>,
) -> usize {
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        by_name.entry(f.name.to_lowercase()).or_default().push(fi);
    }
    let dir_of = |rel: &str| rel.rsplit_once('/').map_or("", |(d, _)| d).to_lowercase();
    let mut unresolved = 0;
    for (fi, fc) in contents.iter().enumerate() {
        let mut linked: BTreeSet<usize> = BTreeSet::new();
        // What an import statement names is a module, not a file name.
        let specs: HashSet<String> = files[fi]
            .code
            .iter()
            .flat_map(|c| c.imports.iter())
            .map(|i| {
                i.module
                    .to_lowercase()
                    .trim_start_matches("./")
                    .trim_start_matches("../")
                    .to_string()
            })
            .collect();
        for reference in &fc.refs {
            if specs.contains(reference.trim_start_matches("./").trim_start_matches("../")) {
                continue;
            }
            let base = reference.rsplit('/').next().unwrap_or(reference);
            let candidates: Vec<usize> = by_name
                .get(base)
                .map(|v| v.iter().copied().filter(|c| *c != fi).collect())
                .unwrap_or_default();
            if candidates.is_empty() {
                continue;
            }
            let (targets, conf): (Vec<usize>, Conf) = if candidates.len() == 1 {
                (candidates, Conf::Extracted)
            } else {
                let by_path: Vec<usize> = if reference.contains('/') {
                    candidates
                        .iter()
                        .copied()
                        .filter(|c| {
                            let rel = files[*c].rel.to_lowercase();
                            rel == *reference || rel.ends_with(&format!("/{reference}"))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let here = dir_of(&files[fi].rel);
                let same_dir: Vec<usize> = candidates
                    .iter()
                    .copied()
                    .filter(|c| dir_of(&files[*c].rel) == here)
                    .collect();
                if by_path.len() == 1 {
                    (by_path, Conf::Extracted)
                } else if same_dir.len() == 1 {
                    (same_dir, Conf::Extracted)
                } else if candidates.len() <= 5 {
                    (candidates, Conf::Ambiguous)
                } else {
                    unresolved += 1;
                    continue;
                }
            };
            let n = targets.len();
            for t in targets {
                // A code link already says what the file does with it.
                if typed.contains(&(fi, t)) || !linked.insert(t) {
                    continue;
                }
                let mut evidence = vec![format!("names {reference:?}")];
                if conf == Conf::Ambiguous {
                    evidence.push(format!("{n} files share that name"));
                }
                b.add_edge(
                    file_node[fi],
                    file_node[t],
                    Relation::References,
                    conf,
                    if conf == Conf::Ambiguous {
                        1.0 / n as f64
                    } else {
                        1.0
                    },
                    if conf == Conf::Ambiguous { 1.0 } else { 3.0 },
                    evidence,
                );
            }
        }
    }
    unresolved
}

// ---- Source code and SQL ----

/// A relative path with `.` and `..` resolved and slashes forward,
/// lower-cased; `None` when it climbs above the root.
fn join_rel(dir: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = if path.starts_with('/') || dir.is_empty() {
        Vec::new()
    } else {
        dir.split('/').collect()
    };
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/").to_lowercase())
}

/// The part of a path a program wrote that names a real place:
/// forward slashes, no drive letter, and nothing before a component
/// holding a placeholder or wildcard (`{base}/sales.csv` is
/// `sales.csv`). `None` when the last component is itself a pattern.
fn clean_code_path(raw: &str) -> Option<String> {
    let p = raw.trim().replace('\\', "/");
    let p = match p.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => p[2..].to_string(),
        _ => p,
    };
    let comps: Vec<&str> = p.split('/').collect();
    let pattern = |c: &str| c.contains(['*', '?', '{', '}', '$', '[', '%']);
    if comps.last().is_none_or(|l| l.is_empty() || pattern(l)) {
        return None;
    }
    let start = comps.iter().rposition(|c| pattern(c)).map_or(0, |i| i + 1);
    let tail = comps[start..].join("/");
    let absolute = start == 0 && p.starts_with('/');
    Some(if absolute {
        format!("/{}", tail.trim_start_matches('/'))
    } else {
        tail
    })
}

struct CodeIndex {
    rel: Vec<String>,
    by_rel: HashMap<String, usize>,
    by_name: HashMap<String, Vec<usize>>,
}

impl CodeIndex {
    fn new(files: &[KgFile]) -> CodeIndex {
        let rel: Vec<String> = files.iter().map(|f| f.rel.to_lowercase()).collect();
        let mut by_rel = HashMap::new();
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in rel.iter().enumerate() {
            by_rel.entry(r.clone()).or_insert(i);
            by_name
                .entry(r.rsplit('/').next().unwrap_or(r).to_string())
                .or_default()
                .push(i);
        }
        CodeIndex {
            rel,
            by_rel,
            by_name,
        }
    }

    fn dir(&self, fi: usize) -> &str {
        self.rel[fi].rsplit_once('/').map_or("", |(d, _)| d)
    }

    /// The file a program means by a path it reads or writes: next to
    /// the program, then from the root, then by the end of the path or
    /// the name alone. A name several files share links to each as
    /// AMBIGUOUS (up to five).
    fn resolve_path(&self, from: usize, raw: &str) -> Option<(Vec<usize>, Conf)> {
        let p = clean_code_path(raw)?.to_lowercase();
        let rel_form = p.trim_start_matches('/');
        for exact in [join_rel(self.dir(from), rel_form), join_rel("", rel_form)]
            .into_iter()
            .flatten()
        {
            if let Some(&t) = self.by_rel.get(&exact)
                && t != from
                && !p.starts_with("../../../")
            {
                return Some((vec![t], Conf::Extracted));
            }
        }
        let base = rel_form.rsplit('/').next().unwrap_or(rel_form);
        let tail: Vec<&str> = rel_form
            .split('/')
            .filter(|c| !matches!(*c, "" | "." | ".."))
            .collect();
        let tail = tail.join("/");
        let cands: Vec<usize> = self
            .by_name
            .get(base)?
            .iter()
            .copied()
            .filter(|&c| c != from)
            .filter(|&c| self.rel[c] == tail || self.rel[c].ends_with(&format!("/{tail}")))
            .collect();
        match cands.len() {
            0 => None,
            1 => Some((cands, Conf::Extracted)),
            2..=5 => {
                let here = self.dir(from);
                let near: Vec<usize> = cands
                    .iter()
                    .copied()
                    .filter(|&c| self.dir(c) == here)
                    .collect();
                if near.len() == 1 {
                    Some((near, Conf::Extracted))
                } else {
                    Some((cands, Conf::Ambiguous))
                }
            }
            _ => None,
        }
    }

    /// The files an import statement brings in.
    fn resolve_import(
        &self,
        from: usize,
        language: &str,
        imp: &code_facts::Import,
    ) -> Option<(Vec<usize>, Conf)> {
        let dir = self.dir(from).to_string();
        let join = |base: &str, rest: &str| -> String {
            match (base.is_empty(), rest.is_empty()) {
                (_, true) => base.to_string(),
                (true, false) => rest.to_string(),
                _ => format!("{base}/{rest}"),
            }
        };
        let hit = |cands: Vec<String>| -> Vec<usize> {
            let mut found: Vec<usize> = Vec::new();
            for c in cands {
                if let Some(&t) = self.by_rel.get(&c)
                    && t != from
                    && !found.contains(&t)
                {
                    found.push(t);
                }
            }
            found
        };
        match language {
            "python" => {
                let parts = imp.module.to_lowercase().replace('.', "/");
                let names: Vec<String> = imp
                    .names
                    .iter()
                    .filter(|n| *n != "*")
                    .map(|n| n.to_lowercase())
                    .collect();
                let mut bases: Vec<(String, bool)> = Vec::new();
                if imp.dots > 0 {
                    let mut d = dir.as_str();
                    for _ in 1..imp.dots {
                        d = d.rsplit_once('/').map_or("", |(up, _)| up);
                    }
                    bases.push((d.to_string(), true));
                } else {
                    let mut d = dir.as_str();
                    bases.push((d.to_string(), true));
                    while let Some((up, _)) = d.rsplit_once('/') {
                        d = up;
                        bases.push((d.to_string(), false));
                    }
                    if !dir.is_empty() {
                        bases.push((String::new(), false));
                    }
                }
                for (base, near) in bases {
                    let prefix = join(&base, &parts);
                    let mut cands: Vec<String> = Vec::new();
                    if !parts.is_empty() {
                        cands.push(format!("{prefix}.py"));
                        cands.push(format!("{prefix}/__init__.py"));
                    }
                    for n in &names {
                        cands.push(format!("{}.py", join(&prefix, n)));
                        cands.push(format!("{}/__init__.py", join(&prefix, n)));
                    }
                    let found = hit(cands);
                    if !found.is_empty() {
                        return Some((
                            found,
                            if near {
                                Conf::Extracted
                            } else {
                                Conf::Inferred
                            },
                        ));
                    }
                }
                None
            }
            "javascript" => {
                if !imp.module.starts_with('.') {
                    return None;
                }
                let target = join_rel(&dir, &imp.module)?;
                let mut cands = vec![target.clone()];
                for ext in ["js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts", "json"] {
                    cands.push(format!("{target}.{ext}"));
                }
                for ext in ["js", "jsx", "ts", "tsx", "mjs", "cjs"] {
                    cands.push(format!("{target}/index.{ext}"));
                }
                // TypeScript names the compiled file in an import.
                for (from_ext, to) in [
                    (".js", [".ts", ".tsx"]),
                    (".mjs", [".mts", ".mts"]),
                    (".cjs", [".cts", ".cts"]),
                ] {
                    if let Some(stem) = target.strip_suffix(from_ext) {
                        for e in to {
                            cands.push(format!("{stem}{e}"));
                        }
                    }
                }
                let found = hit(cands);
                (!found.is_empty()).then(|| (found.into_iter().take(1).collect(), Conf::Extracted))
            }
            "rust" => {
                let name = imp.module.to_lowercase();
                let file = self.rel[from].rsplit('/').next().unwrap_or("");
                let base = if matches!(file, "mod.rs" | "lib.rs" | "main.rs") {
                    dir.clone()
                } else {
                    join(&dir, file.trim_end_matches(".rs"))
                };
                let found = hit(vec![
                    format!("{}.rs", join(&base, &name)),
                    format!("{}/mod.rs", join(&base, &name)),
                ]);
                (!found.is_empty()).then(|| (found.into_iter().take(1).collect(), Conf::Extracted))
            }
            "java" => {
                let parts: Vec<String> = imp.module.split('.').map(|p| p.to_lowercase()).collect();
                // `a.b.C.member` for a static import: drop members until a file matches.
                for k in (1..=parts.len()).rev() {
                    let class = format!("{}.java", parts[k - 1]);
                    let suffix = format!("{}.java", parts[..k].join("/"));
                    let cands: Vec<usize> = self
                        .by_name
                        .get(&class)
                        .map(|v| {
                            v.iter()
                                .copied()
                                .filter(|&c| {
                                    c != from
                                        && (self.rel[c] == suffix
                                            || self.rel[c].ends_with(&format!("/{suffix}")))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    match cands.len() {
                        0 => continue,
                        1 => return Some((cands, Conf::Extracted)),
                        2..=5 => return Some((cands, Conf::Ambiguous)),
                        _ => return None,
                    }
                }
                None
            }
            "r" => self.resolve_path(from, &imp.module),
            _ => None,
        }
    }
}

fn add_directed(
    b: &mut Builder,
    source: usize,
    target: usize,
    relation: Relation,
    confidence: Conf,
    evidence: Vec<String>,
) {
    b.add_edge(
        source,
        target,
        relation,
        confidence,
        if confidence == Conf::Ambiguous {
            0.5
        } else {
            1.0
        },
        if confidence == Conf::Ambiguous {
            1.0
        } else {
            3.0
        },
        evidence,
    );
    b.edges.last_mut().expect("just pushed").directed = true;
}

/// `imports`, `reads`, `writes`: what source code, notebooks and SQL
/// say about files and tables (see `code_facts`). A path or table
/// naming a file or table in the input links to it; one nothing in the
/// input has but two or more code files name becomes a `path:` or
/// `table:` node between them, so a script that writes `clean.csv`
/// and one that reads it connect though the file isn't there. A link
/// here replaces the plain `references` link between the same two
/// files. Returns those (file, file) pairs.
fn link_code(
    b: &mut Builder,
    files: &[KgFile],
    file_node: &[usize],
    table_nodes: &[(usize, usize, usize)],
) -> CodeLinks {
    let mut typed: HashSet<(usize, usize)> = HashSet::new();
    // Code file -> the data tables its SQL names (file, table index).
    let mut used: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
    if files.iter().all(|f| f.code.is_none()) {
        return CodeLinks { typed, used };
    }
    let index = CodeIndex::new(files);
    // Data tables by name: a CSV's stem, a SQLite or Excel table.
    let mut tables: HashMap<String, Vec<(usize, usize, usize)>> = HashMap::new();
    for &(node, fi, ti) in table_nodes {
        if files[fi].fixed_schema || files[fi].kind != FileKind::Data {
            continue;
        }
        tables
            .entry(files[fi].tables[ti].0.to_lowercase())
            .or_default()
            .push((node, fi, ti));
    }
    // dbt models: SQL files by name.
    let mut models: HashMap<String, Vec<usize>> = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        if f.code.as_ref().is_some_and(|c| c.language == "sql") {
            let stem = f.name.rsplit_once('.').map_or(f.name.as_str(), |(s, _)| s);
            models.entry(stem.to_lowercase()).or_default().push(fi);
        }
    }

    // A phantom is a path or table that one code file writes or reads
    // and no input file is: (key) -> (label, [(file, write, evidence)]).
    type Phantom = (String, Vec<(usize, bool, String)>);
    let mut phantoms: BTreeMap<(&'static str, String), Phantom> = BTreeMap::new();
    // What each code file reads and writes, by statement (group 0 is a
    // whole file's file accesses), for `derived_from`.
    let mut all_flows: Vec<(usize, Vec<Flow>)> = Vec::new();

    for (fi, f) in files.iter().enumerate() {
        let Some(code) = &f.code else { continue };
        let mut flows: Vec<Flow> = Vec::new();
        // (target node, relation) -> (confidence, evidence), in order.
        let mut edges: BTreeMap<(usize, Relation), (Conf, Vec<String>)> = BTreeMap::new();
        let note = |edges: &mut BTreeMap<(usize, Relation), (Conf, Vec<String>)>,
                    node: usize,
                    rel: Relation,
                    conf: Conf,
                    ev: String| {
            let e = edges.entry((node, rel)).or_insert((conf, Vec::new()));
            if e.1.len() < 3 && !e.1.contains(&ev) {
                e.1.push(ev);
            }
            if conf > e.0 {
                e.0 = conf;
            }
        };

        for imp in &code.imports {
            let Some((targets, conf)) = index.resolve_import(fi, &code.language, imp) else {
                continue;
            };
            let what = match code.language.as_str() {
                "python" => {
                    let dots = ".".repeat(imp.dots);
                    if imp.names.is_empty() {
                        format!("import {dots}{}", imp.module)
                    } else {
                        format!("from {dots}{} import {}", imp.module, imp.names.join(", "))
                    }
                }
                "rust" => format!("mod {};", imp.module),
                "r" => format!("source({:?})", imp.module),
                _ => format!("imports {:?}", imp.module),
            };
            for t in targets {
                typed.insert((fi, t));
                note(
                    &mut edges,
                    file_node[t],
                    Relation::Imports,
                    conf,
                    what.clone(),
                );
            }
        }

        for acc in &code.accesses {
            let rel = if acc.write {
                Relation::Writes
            } else {
                Relation::Reads
            };
            let ev = format!("{}({:?})", acc.call, acc.path);
            match index.resolve_path(fi, &acc.path) {
                Some((targets, conf)) => {
                    for t in targets {
                        typed.insert((fi, t));
                        note(&mut edges, file_node[t], rel, conf, ev.clone());
                        flows.push(Flow {
                            group: 0,
                            write: acc.write,
                            end: FlowEnd::Node(file_node[t]),
                        });
                    }
                }
                None => {
                    if let Some(key) = clean_code_path(&acc.path)
                        && code_facts::known_extension(&key)
                    {
                        flows.push(Flow {
                            group: 0,
                            write: acc.write,
                            end: FlowEnd::Phantom(format!("path:{}", key.to_lowercase())),
                        });
                        let label = key.rsplit('/').next().unwrap_or(&key).to_string();
                        phantoms
                            .entry(("path", key.to_lowercase()))
                            .or_insert_with(|| (label, Vec::new()))
                            .1
                            .push((fi, acc.write, ev));
                    }
                }
            }
        }

        for r in &code.sql {
            let rel = if r.write {
                Relation::Writes
            } else {
                Relation::Reads
            };
            let lower = r.table.to_lowercase();
            let last = lower.rsplit('.').next().unwrap_or(&lower).to_string();
            let ev = match r.origin.as_str() {
                "sql" => format!(
                    "sql {} table {:?}",
                    if r.write { "writes" } else { "reads" },
                    r.table
                ),
                o => format!("{o}({:?})", r.table),
            };
            // dbt: a ref is a model, a source is a table.
            if r.origin == "dbt ref"
                && let Some(ms) = models.get(&last)
            {
                let ms: Vec<usize> = ms.iter().copied().filter(|&m| m != fi).collect();
                if !ms.is_empty() {
                    let conf = if ms.len() == 1 {
                        Conf::Extracted
                    } else {
                        Conf::Ambiguous
                    };
                    for m in ms.into_iter().take(5) {
                        typed.insert((fi, m));
                        note(&mut edges, file_node[m], rel, conf, ev.clone());
                        flows.push(Flow {
                            group: r.statement + 1,
                            write: false,
                            end: FlowEnd::Node(file_node[m]),
                        });
                        // A dbt model is the table it selects into.
                        flows.push(Flow {
                            group: r.statement + 1,
                            write: true,
                            end: FlowEnd::Node(file_node[fi]),
                        });
                    }
                    continue;
                }
            }
            match tables.get(&last).map(|v| {
                v.iter()
                    .copied()
                    .filter(|&(_, tfi, _)| tfi != fi)
                    .collect::<Vec<_>>()
            }) {
                Some(ts) if !ts.is_empty() && ts.len() <= 5 => {
                    let conf = if ts.len() == 1 {
                        Conf::Extracted
                    } else {
                        Conf::Ambiguous
                    };
                    for (node, tfi, ti) in ts {
                        typed.insert((fi, tfi));
                        let u = used.entry(fi).or_default();
                        if !u.contains(&(tfi, ti)) {
                            u.push((tfi, ti));
                        }
                        note(&mut edges, node, rel, conf, ev.clone());
                        if !r.write || r.fills {
                            flows.push(Flow {
                                group: r.statement + 1,
                                write: r.write,
                                end: FlowEnd::Node(node),
                            });
                        }
                        if r.origin.starts_with("dbt") {
                            flows.push(Flow {
                                group: r.statement + 1,
                                write: true,
                                end: FlowEnd::Node(file_node[fi]),
                            });
                        }
                    }
                }
                Some(_) => {}
                None => {
                    if !r.write || r.fills {
                        flows.push(Flow {
                            group: r.statement + 1,
                            write: r.write,
                            end: FlowEnd::Phantom(format!("table:{lower}")),
                        });
                    }
                    if r.origin.starts_with("dbt") {
                        flows.push(Flow {
                            group: r.statement + 1,
                            write: true,
                            end: FlowEnd::Node(file_node[fi]),
                        });
                    }
                    phantoms
                        .entry(("table", lower.clone()))
                        .or_insert_with(|| (r.table.clone(), Vec::new()))
                        .1
                        .push((fi, r.write, ev));
                }
            }
        }

        for ((node, rel), (conf, evidence)) in edges {
            add_directed(b, file_node[fi], node, rel, conf, evidence);
        }
        if !flows.is_empty() {
            all_flows.push((fi, flows));
        }
    }

    for ((kind, key), (label, uses)) in phantoms {
        let distinct: BTreeSet<usize> = uses.iter().map(|u| u.0).collect();
        if distinct.len() < 2 {
            continue;
        }
        let mut attrs = json_support::Map::new();
        attrs.insert("entity_kind".to_string(), JsonValue::from(kind));
        attrs.insert("files".to_string(), JsonValue::from(distinct.len()));
        attrs.insert("in_input".to_string(), JsonValue::from(false));
        let node = b.add_node(
            format!("{kind}:{key}"),
            label,
            NodeType::Entity,
            kind.to_string(),
            None,
            attrs,
        );
        let mut per_file: BTreeMap<(usize, Relation), Vec<String>> = BTreeMap::new();
        for (fi, write, ev) in uses {
            let rel = if write {
                Relation::Writes
            } else {
                Relation::Reads
            };
            let e = per_file.entry((fi, rel)).or_default();
            if e.len() < 3 && !e.contains(&ev) {
                e.push(ev);
            }
        }
        for ((fi, rel), evidence) in per_file {
            // Not in the input, so named rather than seen: INFERRED.
            add_directed(b, file_node[fi], node, rel, Conf::Inferred, evidence);
        }
    }
    link_derived_from(b, files, file_node, &all_flows);
    CodeLinks { typed, used }
}

/// One thing a piece of code reads or writes, as a node.
struct Flow {
    /// Which statement (`1 +` its index) or 0 for the whole file.
    group: u32,
    write: bool,
    end: FlowEnd,
}

enum FlowEnd {
    Node(usize),
    /// A path or table no input file has: its phantom node's id, which
    /// exists only if two code files name it.
    Phantom(String),
}

/// Most pairs one statement or script contributes.
const MAX_DERIVED_PER_GROUP: usize = 12;

/// `derived_from`: what a script or statement writes was made from what
/// it reads. Within one statement for SQL, within the file for the
/// calls of other languages. A dbt model is derived from the models and
/// sources it refs. INFERRED: the code need not use every input for
/// every output.
fn link_derived_from(
    b: &mut Builder,
    files: &[KgFile],
    file_node: &[usize],
    all_flows: &[(usize, Vec<Flow>)],
) {
    let mut found: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();
    for (fi, flows) in all_flows {
        let mut groups: BTreeMap<u32, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
        for fl in flows {
            let node = match &fl.end {
                FlowEnd::Node(n) => Some(*n),
                FlowEnd::Phantom(id) => b.node_index.get(id).copied(),
            };
            let Some(n) = node else { continue };
            let g = groups.entry(fl.group).or_default();
            let side = if fl.write { &mut g.0 } else { &mut g.1 };
            if !side.contains(&n) {
                side.push(n);
            }
        }
        for (writes, reads) in groups.values() {
            let mut pairs = 0;
            'pairs: for &w in writes {
                for &r in reads {
                    if w == r {
                        continue;
                    }
                    if pairs >= MAX_DERIVED_PER_GROUP {
                        break 'pairs;
                    }
                    pairs += 1;
                    let ev = if w == file_node[*fi] {
                        format!(
                            "{} is a model made from {}",
                            files[*fi].name, b.nodes[r].label
                        )
                    } else {
                        format!(
                            "{} writes {} and reads {}",
                            files[*fi].name, b.nodes[w].label, b.nodes[r].label
                        )
                    };
                    let e = found.entry((w, r)).or_default();
                    if e.len() < 3 && !e.contains(&ev) {
                        e.push(ev);
                    }
                }
            }
        }
    }
    for ((w, r), evidence) in found {
        add_directed(b, w, r, Relation::DerivedFrom, Conf::Inferred, evidence);
    }
}

/// What `link_code` found that later passes use.
struct CodeLinks {
    /// (file, file) pairs now linked by a typed link, so the plain
    /// `references` link is not added a second time.
    typed: HashSet<(usize, usize)>,
    /// Code file -> the data tables its SQL names, as (file, table).
    used: BTreeMap<usize, Vec<(usize, usize)>>,
}

// ---- Column nodes ----

/// Column names that mean nothing when two tables share them: row ids
/// and the attributes nearly every table has.
fn generic_column(canon: &str) -> bool {
    if canon.len() < 2 || is_surrogate_key_name(canon) {
        return true;
    }
    // Positional names (`col_3`, `unnamed_0`, `field12`) and bare numbers.
    let digits = canon.trim_end_matches(|c: char| c.is_ascii_digit());
    if digits.len() < canon.len()
        && matches!(
            digits.trim_end_matches('_'),
            "" | "col" | "column" | "field" | "unnamed" | "var" | "v" | "x" | "c"
        )
    {
        return true;
    }
    matches!(
        canon,
        "name"
            | "names"
            | "date"
            | "time"
            | "datetime"
            | "timestamp"
            | "type"
            | "value"
            | "values"
            | "status"
            | "description"
            | "notes"
            | "note"
            | "comment"
            | "comments"
            | "title"
            | "label"
            | "year"
            | "month"
            | "day"
            | "week"
            | "count"
            | "total"
            | "created"
            | "created_at"
            | "created_on"
            | "updated"
            | "updated_at"
            | "updated_on"
            | "modified"
            | "modified_at"
            | "deleted_at"
            | "text"
            | "data"
            | "flag"
            | "active"
            | "is_active"
            | "order"
            | "rank"
            | "level"
            | "size"
            | "version"
            | "source"
    )
}

/// A column type for comparing across tables. A category column holds
/// whatever its values are, so it votes for nothing.
fn drift_type(ideal: &str) -> Option<&str> {
    match ideal {
        "enum / category" | "" => None,
        t if t.starts_with("mixed(") => None,
        t => Some(t),
    }
}

/// Where a table has a column: the table, or - when every table of a
/// schema group has it - the group's schema node, once.
struct ColumnHolder {
    node: usize,
    /// Tables this stands for.
    tables: usize,
    /// This column's type there, and the evidence line for the link.
    ideal: String,
    spelling: String,
    evidence: String,
}

#[derive(Default)]
struct ColumnConcept {
    holders: Vec<ColumnHolder>,
    /// Counted by the tables behind them.
    forced: bool,
}

/// Most tables a column can be in and still be worth a node: a name in
/// hundreds of tables says "tables have this", not "these are related".
const MAX_COLUMN_TABLES: usize = 200;

/// `--columns`: a node for each column that two or more tables (or
/// schema groups) share, that a join matches under two names, or that
/// a query uses; generic names (`id`, `name`, `date`, ...) get none.
///
/// `has_column` joins a table - or, for a column every member of a
/// schema group has, the group's schema node - to the column node.
/// `type_drift` joins a table whose type for the column differs from the
/// one most other tables have. `same_column` joins two column nodes a
/// join matched under different names (`cust_id` and `customer_id`).
/// `uses_column` joins a SQL file to a column of a table it reads or
/// writes that its SQL mentions.
fn link_columns(
    b: &mut Builder,
    files: &[KgFile],
    file_node: &[usize],
    ctx: &ColumnContext,
    code: &CodeLinks,
) {
    let mut concepts: BTreeMap<String, ColumnConcept> = BTreeMap::new();
    let mut schema_seen: HashSet<(usize, String)> = HashSet::new();
    for (idx, &(node, fi, ti)) in ctx.tables.iter().enumerate() {
        let (table, cols) = &files[fi].tables[ti];
        let mut seen_here: HashSet<String> = HashSet::new();
        for c in cols {
            let canon = canon_name(&c.name);
            if generic_column(&canon) || !seen_here.insert(canon.clone()) {
                continue;
            }
            let concept = concepts.entry(canon.clone()).or_default();
            let missing = if c.missing_pct > 0.0 {
                format!(", {:.1}% missing", c.missing_pct)
            } else {
                String::new()
            };
            match ctx.schema_of[idx] {
                Some(sn) if ctx.schema_common[&sn].contains(&canon) => {
                    // Once for the group; the group's tables stand behind it.
                    if schema_seen.insert((sn, canon.clone())) {
                        let members = ctx.schema_of.iter().filter(|s| **s == Some(sn)).count();
                        concept.holders.push(ColumnHolder {
                            node: sn,
                            tables: members,
                            ideal: c.ideal_type.clone(),
                            spelling: c.name.clone(),
                            evidence: format!(
                                "all {members} tables of the schema have {}: {}{missing}",
                                c.name, c.ideal_type
                            ),
                        });
                    }
                }
                _ => concept.holders.push(ColumnHolder {
                    node,
                    tables: 1,
                    ideal: c.ideal_type.clone(),
                    spelling: c.name.clone(),
                    evidence: format!("{table}.{}: {}{missing}", c.name, c.ideal_type),
                }),
            }
        }
    }
    // Columns a join matched under two names, and columns a query uses.
    let mut renames: Vec<&Rename> = Vec::new();
    for r in &ctx.renames {
        if concepts.contains_key(&r.a.1) && concepts.contains_key(&r.b.1) {
            concepts.get_mut(&r.a.1).expect("checked").forced = true;
            concepts.get_mut(&r.b.1).expect("checked").forced = true;
            renames.push(r);
        }
    }
    let mut uses: Vec<(usize, String, String)> = Vec::new();
    for (&fi, used_tables) in &code.used {
        let Some(facts) = &files[fi].code else {
            continue;
        };
        let words: BTreeSet<String> = facts.columns.iter().map(|w| canon_name(w)).collect();
        for &(tfi, ti) in used_tables {
            let (table, cols) = &files[tfi].tables[ti];
            for c in cols {
                let canon = canon_name(&c.name);
                if words.contains(&canon)
                    && let Some(concept) = concepts.get_mut(&canon)
                {
                    concept.forced = true;
                    uses.push((
                        fi,
                        canon,
                        format!("mentions {}, a column of {table}", c.name),
                    ));
                }
            }
        }
    }

    let mut node_of: BTreeMap<String, usize> = BTreeMap::new();
    for (canon, concept) in &concepts {
        let tables: usize = concept.holders.iter().map(|h| h.tables).sum();
        let enough = concept.holders.len() >= 2 && tables <= MAX_COLUMN_TABLES;
        if !(enough || concept.forced) {
            continue;
        }
        // Spelling and type by vote, ties to the first in order.
        let mut spellings: BTreeMap<&str, usize> = BTreeMap::new();
        let mut types: BTreeMap<&str, usize> = BTreeMap::new();
        for h in &concept.holders {
            *spellings.entry(h.spelling.as_str()).or_default() += h.tables;
            if let Some(t) = drift_type(&h.ideal) {
                *types.entry(t).or_default() += h.tables;
            }
        }
        let top = |m: &BTreeMap<&str, usize>| -> Option<String> {
            m.iter()
                .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(k, _)| (*k).to_string())
        };
        let label = top(&spellings).unwrap_or_else(|| canon.clone());
        let majority = top(&types);
        let tie = majority.as_ref().is_some_and(|m| {
            types
                .iter()
                .filter(|(_, n)| **n == types[m.as_str()])
                .count()
                > 1
        });
        let mut attrs = json_support::Map::new();
        attrs.insert("tables".to_string(), JsonValue::from(tables));
        attrs.insert(
            "holders".to_string(),
            JsonValue::from(concept.holders.len()),
        );
        if types.len() > 1 {
            attrs.insert("drift".to_string(), JsonValue::from(true));
            let mut tm = json_support::Map::new();
            for (t, n) in &types {
                tm.insert((*t).to_string(), JsonValue::from(*n));
            }
            attrs.insert("types".to_string(), JsonValue::Object(tm));
        }
        if spellings.len() > 1 {
            attrs.insert(
                "spellings".to_string(),
                JsonValue::Array(
                    spellings
                        .keys()
                        .take(6)
                        .map(|k| JsonValue::from(*k))
                        .collect(),
                ),
            );
        }
        let node = b.add_node(
            format!("column:{canon}"),
            label.clone(),
            NodeType::Column,
            majority.clone().unwrap_or_else(|| "column".to_string()),
            None,
            attrs,
        );
        node_of.insert(canon.clone(), node);
        for h in &concept.holders {
            b.add_edge(
                h.node,
                node,
                Relation::HasColumn,
                Conf::Extracted,
                1.0,
                0.5,
                vec![h.evidence.clone()],
            );
            b.edges.last_mut().expect("just pushed").directed = true;
            if let (Some(m), false) = (&majority, tie)
                && let Some(t) = drift_type(&h.ideal)
                && t != m
            {
                let others = types[m.as_str()];
                b.add_edge(
                    h.node,
                    node,
                    Relation::TypeDrift,
                    Conf::Extracted,
                    1.0,
                    0.1,
                    vec![format!(
                        "{label} is {t} here, {m} in {others} other table{}",
                        if others == 1 { "" } else { "s" }
                    )],
                );
                b.edges.last_mut().expect("just pushed").directed = true;
            }
        }
    }

    let mut renamed: BTreeSet<(usize, usize)> = BTreeSet::new();
    for r in renames {
        let (Some(&x), Some(&y)) = (node_of.get(&r.a.1), node_of.get(&r.b.1)) else {
            continue;
        };
        if x == y || !renamed.insert((x.min(y), x.max(y))) {
            continue;
        }
        b.add_edge(
            x,
            y,
            Relation::SameColumn,
            r.confidence,
            (r.score * 1000.0).round() / 1000.0,
            2.0,
            vec![r.evidence.clone()],
        );
    }
    let mut used_seen: BTreeSet<(usize, usize)> = BTreeSet::new();
    for (fi, canon, evidence) in uses {
        let Some(&node) = node_of.get(&canon) else {
            continue;
        };
        if !used_seen.insert((fi, node)) {
            continue;
        }
        b.add_edge(
            file_node[fi],
            node,
            Relation::UsesColumn,
            Conf::Inferred,
            0.6,
            1.0,
            vec![evidence],
        );
        b.edges.last_mut().expect("just pushed").directed = true;
    }
}

// ---- People ----

/// A mailbox's, address book's or calendar's role for a person, as words.
fn role_phrase(role: &str, n: u32) -> String {
    let plural = |what: &str| format!("{what}{}", if n == 1 { "" } else { "s" });
    match role {
        "from" => format!("sender of {n} {}", plural("message")),
        "sender" => format!("Sender: header on {n} {}", plural("message")),
        "to" => format!("recipient of {n} {}", plural("message")),
        "cc" => format!("cc'd on {n} {}", plural("message")),
        "bcc" => format!("bcc'd on {n} {}", plural("message")),
        "reply-to" => format!("reply-to on {n} {}", plural("message")),
        "organizer" => format!("organizer of {n} {}", plural("event")),
        "attendee" => format!("attendee of {n} {}", plural("event")),
        "git-author" => format!("author of {n} {}", plural("commit")),
        "card" => "has a contact card".to_string(),
        other => format!("{other} ×{n}"),
    }
}

/// Roles in the order a reader expects them.
const ROLE_ORDER: [&str; 10] = [
    "from",
    "sender",
    "to",
    "cc",
    "bcc",
    "reply-to",
    "organizer",
    "attendee",
    "git-author",
    "card",
];

#[derive(Default)]
struct Identity {
    emails: BTreeSet<String>,
    /// Lower-cased name -> (as written, times seen).
    names: BTreeMap<String, (String, u32)>,
    /// File -> role -> count.
    files: BTreeMap<usize, BTreeMap<String, u32>>,
    /// Files whose author property names this person: (file, how, why).
    authored: Vec<(usize, Conf, String)>,
    card: bool,
    org: Option<String>,
}

/// A name as people write it: spaces collapsed, `Last, First` turned
/// round (but not `Smith, Jr.`).
fn tidy_name(name: &str) -> String {
    let n = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((last, first)) = n.split_once(',') {
        let (last, first) = (last.trim(), first.trim());
        let suffix = first.trim_end_matches('.').to_ascii_lowercase();
        if !last.is_empty()
            && !first.is_empty()
            && !first.contains(',')
            && !matches!(
                suffix.as_str(),
                "jr" | "sr" | "ii" | "iii" | "iv" | "phd" | "md" | "esq"
            )
        {
            return format!("{first} {last}");
        }
    }
    n
}

fn find_root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

/// `--people`: a node for each person that two or more files name
/// (a mailbox, an address book, a calendar, a document's author) or
/// that an address book has a card for. A person is an address; the
/// addresses of one vCard card are one person. Role mailboxes
/// (`noreply@`, `info@`) are not people.
///
/// `involves` joins a mailbox, address book or calendar to a person
/// with their role. `authored_by` joins a document to the person its
/// author property names - EXTRACTED when the property holds an
/// address, INFERRED when a name matches one person, AMBIGUOUS when it
/// matches several. `same_person` joins people who share a name under
/// different addresses (AMBIGUOUS, up to five). `member_of` joins a
/// person to the organization domain of their address when that is
/// already a node.
/// Files that change in the same commits (`--git`): an undirected
/// `changes_with` link, INFERRED, scored by the share of the
/// less-changed file's commits the other is in.
fn link_changes_with(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    let index: HashMap<&str, usize> = files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.rel.as_str(), i))
        .collect();
    for (fi, f) in files.iter().enumerate() {
        for (other, together, own, other_own) in &f.changes_with {
            let Some(&oi) = index.get(other.as_str()) else {
                continue;
            };
            let ratio = f64::from(*together) / f64::from((*own).min(*other_own)).max(1.0);
            b.add_edge(
                file_node[fi],
                file_node[oi],
                Relation::ChangesWith,
                Conf::Inferred,
                ratio.min(1.0),
                1.0 + ratio.min(1.0),
                vec![format!(
                    "changed together in {together} commits ({own} and {other_own} commits each)"
                )],
            );
        }
    }
}

/// A workbook's formulas that read another sheet become a directed
/// `references` link from the sheet to the one it reads; formulas that
/// reach into another workbook link to that workbook's sheet (or the
/// workbook, when only the file is among the inputs).
fn link_sheet_refs(
    b: &mut Builder,
    files: &[KgFile],
    file_node: &[usize],
    table_nodes: &[(usize, usize, usize)],
) {
    let mut sheet_node: HashMap<(usize, String), usize> = HashMap::new();
    for &(node, fi, ti) in table_nodes {
        sheet_node.insert((fi, files[fi].tables[ti].0.to_lowercase()), node);
    }
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        by_name.entry(f.name.to_lowercase()).or_default().push(fi);
    }
    for (fi, f) in files.iter().enumerate() {
        // (from node, to node) -> (cells, sheet names)
        let mut agg: BTreeMap<(usize, usize), (u32, String, String)> = BTreeMap::new();
        for r in &f.sheet_refs {
            let Some(&from) = sheet_node.get(&(fi, r.from.to_lowercase())) else {
                continue;
            };
            let to = match &r.external {
                None => sheet_node.get(&(fi, r.to.to_lowercase())).copied(),
                Some(target) => {
                    let base = target
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or(target)
                        .replace("%20", " ")
                        .to_lowercase();
                    match by_name.get(&base).map(Vec::as_slice) {
                        Some([other]) if *other != fi => sheet_node
                            .get(&(*other, r.to.to_lowercase()))
                            .copied()
                            .or(Some(file_node[*other])),
                        _ => None,
                    }
                }
            };
            let Some(to) = to.filter(|t| *t != from) else {
                continue;
            };
            let e = agg
                .entry((from, to))
                .or_insert((0, r.from.clone(), r.to.clone()));
            e.0 = e.0.saturating_add(r.count);
        }
        for ((from, to), (cells, from_name, to_name)) in agg {
            b.add_edge(
                from,
                to,
                Relation::References,
                Conf::Extracted,
                1.0,
                1.0,
                vec![format!(
                    "{} formula cell{} in sheet \"{from_name}\" read sheet \"{to_name}\"",
                    cells,
                    if cells == 1 { "" } else { "s" }
                )],
            );
            b.edges.last_mut().expect("just pushed").directed = true;
        }
    }
}

fn link_people(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    // Identities: an address, or the name of a contact with none.
    let mut key_of: HashMap<String, usize> = HashMap::new();
    let mut keys: Vec<String> = Vec::new();
    let mut parent: Vec<usize> = Vec::new();
    let key_index = |key: String,
                     key_of: &mut HashMap<String, usize>,
                     keys: &mut Vec<String>,
                     parent: &mut Vec<usize>|
     -> usize {
        *key_of.entry(key.clone()).or_insert_with(|| {
            keys.push(key);
            parent.push(parent.len());
            parent.len() - 1
        })
    };
    // (file, identity index, ref)
    let mut refs: Vec<(usize, usize, &PersonRef)> = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let mut groups: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        for r in &f.people {
            let key = match (&r.email, &r.name) {
                (Some(e), _) if people_facts::is_role_mailbox(e) => continue,
                (Some(e), _) => e.clone(),
                (None, Some(n)) if r.role == "card" => match people_facts::name_key(n) {
                    Some(k) => format!("name:{k}"),
                    None => continue,
                },
                _ => continue,
            };
            let idx = key_index(key, &mut key_of, &mut keys, &mut parent);
            if r.group > 0 {
                groups.entry(r.group).or_default().push(idx);
            }
            refs.push((fi, idx, r));
        }
        for members in groups.values() {
            for w in members.windows(2) {
                let (a, c) = (find_root(&mut parent, w[0]), find_root(&mut parent, w[1]));
                if a != c {
                    parent[c.max(a)] = c.min(a);
                }
            }
        }
    }
    if refs.is_empty() && files.iter().all(|f| f.meta.is_empty()) {
        return;
    }
    let mut idents: BTreeMap<usize, Identity> = BTreeMap::new();
    for (fi, idx, r) in &refs {
        let root = find_root(&mut parent, *idx);
        let id = idents.entry(root).or_default();
        if keys[*idx].contains('@') && !keys[*idx].starts_with("name:") {
            id.emails.insert(keys[*idx].clone());
        }
        if let Some(n) = &r.name {
            let n = tidy_name(n);
            let e = id.names.entry(n.to_lowercase()).or_insert((n, 0));
            e.1 += r.count;
        }
        *id.files
            .entry(*fi)
            .or_default()
            .entry(r.role.clone())
            .or_default() += r.count;
        if r.role == "card" {
            id.card = true;
        }
        if id.org.is_none() {
            id.org = r.org.clone();
        }
    }
    // Names -> identities, for matching a document's author.
    let mut by_name: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (root, id) in &idents {
        for (display, _) in id.names.values() {
            if let Some(k) = people_facts::name_key(display) {
                by_name.entry(k).or_default().insert(*root);
            }
        }
    }
    let by_email: HashMap<String, usize> = idents
        .iter()
        .flat_map(|(root, id)| id.emails.iter().map(|e| (e.clone(), *root)))
        .collect();
    for (fi, f) in files.iter().enumerate() {
        for (kind, value) in &f.meta {
            if kind != "author" {
                continue;
            }
            let mut matched = false;
            for a in people_facts::address_list(value) {
                if let Some(&root) = by_email.get(&a.email) {
                    idents.get_mut(&root).expect("known").authored.push((
                        fi,
                        Conf::Extracted,
                        format!("author {value:?}"),
                    ));
                    matched = true;
                }
            }
            if matched {
                continue;
            }
            if let Some(roots) = people_facts::name_key(value).and_then(|k| by_name.get(&k)) {
                let conf = if roots.len() == 1 {
                    Conf::Inferred
                } else {
                    Conf::Ambiguous
                };
                if roots.len() <= 5 {
                    for &root in roots {
                        idents.get_mut(&root).expect("known").authored.push((
                            fi,
                            conf,
                            format!("author {value:?} matches by name"),
                        ));
                    }
                }
            }
        }
    }

    // Which identities become nodes, in a stable order.
    let mut people: Vec<(String, usize)> = Vec::new();
    for (root, id) in &idents {
        let mut all: BTreeSet<usize> = id.files.keys().copied().collect();
        all.extend(id.authored.iter().map(|a| a.0));
        if all.len() >= 2 || id.card {
            let primary = id
                .emails
                .iter()
                .next()
                .cloned()
                .unwrap_or_else(|| keys[*root].clone());
            people.push((primary, *root));
        }
    }
    people.sort();
    let mut node_of: BTreeMap<usize, usize> = BTreeMap::new();
    for (primary, root) in &people {
        let id = &idents[root];
        let label = id
            .names
            .values()
            .max_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| a.0.chars().count().cmp(&b.0.chars().count()))
                    .then_with(|| b.0.cmp(&a.0))
            })
            .map(|(n, _)| n.clone())
            .unwrap_or_else(|| primary.trim_start_matches("name:").to_string());
        let mut all_files: BTreeSet<usize> = id.files.keys().copied().collect();
        all_files.extend(id.authored.iter().map(|a| a.0));
        let mut attrs = json_support::Map::new();
        attrs.insert("files".to_string(), JsonValue::from(all_files.len()));
        if !id.emails.is_empty() {
            attrs.insert(
                "emails".to_string(),
                JsonValue::Array(
                    id.emails
                        .iter()
                        .take(10)
                        .cloned()
                        .map(JsonValue::from)
                        .collect(),
                ),
            );
        }
        if id.names.len() > 1 {
            attrs.insert(
                "names".to_string(),
                JsonValue::Array(
                    id.names
                        .values()
                        .take(6)
                        .map(|(n, _)| JsonValue::from(n.clone()))
                        .collect(),
                ),
            );
        }
        let mut roles: BTreeMap<&str, u32> = BTreeMap::new();
        for per_file in id.files.values() {
            for (role, n) in per_file {
                *roles.entry(role.as_str()).or_default() += n;
            }
        }
        let mut rm = json_support::Map::new();
        for r in ROLE_ORDER {
            if let Some(n) = roles.get(r) {
                rm.insert(r.to_string(), JsonValue::from(*n));
            }
        }
        if !rm.is_empty() {
            attrs.insert("roles".to_string(), JsonValue::Object(rm));
        }
        if let Some(o) = &id.org {
            attrs.insert("org".to_string(), JsonValue::from(o.clone()));
        }
        let node = b.add_node(
            format!("person:{primary}"),
            label,
            NodeType::Person,
            "person".to_string(),
            None,
            attrs,
        );
        node_of.insert(*root, node);
        for (fi, per_file) in &id.files {
            let phrases: Vec<String> = ROLE_ORDER
                .iter()
                .filter_map(|r| per_file.get(*r).map(|n| role_phrase(r, *n)))
                .collect();
            add_directed(
                b,
                file_node[*fi],
                node,
                Relation::Involves,
                Conf::Extracted,
                vec![phrases.join(", ")],
            );
        }
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut authored = id.authored.clone();
        authored.sort_by(|a, c| a.0.cmp(&c.0).then_with(|| a.1.cmp(&c.1)));
        for (fi, conf, why) in authored {
            if seen.insert(fi) {
                add_directed(
                    b,
                    file_node[fi],
                    node,
                    Relation::AuthoredBy,
                    conf,
                    vec![why],
                );
            }
        }
        // The organization behind the address, when it is a node.
        if let Some(domain) = id
            .emails
            .iter()
            .filter_map(|e| e.rsplit_once('@').map(|(_, d)| d))
            .find(|d| !content_scan::is_webmail_domain(d))
            && let Some(&dn) = b.node_index.get(&entity_id(EntityKind::Domain, domain))
        {
            add_directed(
                b,
                node,
                dn,
                Relation::MemberOf,
                Conf::Inferred,
                vec![format!("address at {domain}")],
            );
        }
    }
    // The same name under different addresses.
    let mut by_key: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (_, root) in &people {
        for (display, _) in idents[root].names.values() {
            if let Some(k) = people_facts::name_key(display) {
                let v = by_key.entry(k).or_default();
                if !v.contains(root) {
                    v.push(*root);
                }
            }
        }
    }
    let mut paired: BTreeSet<(usize, usize)> = BTreeSet::new();
    for (key, roots) in by_key {
        if roots.len() < 2 || roots.len() > 5 {
            continue;
        }
        for (i, &x) in roots.iter().enumerate() {
            for &y in &roots[i + 1..] {
                let (nx, ny) = (node_of[&x], node_of[&y]);
                if paired.insert((nx.min(ny), nx.max(ny))) {
                    b.add_edge(
                        nx,
                        ny,
                        Relation::SamePerson,
                        Conf::Ambiguous,
                        0.5,
                        1.0,
                        vec![format!("both are named {key:?}")],
                    );
                }
            }
        }
    }
}

/// Generic stems that say nothing when two files share them.
const GENERIC_STEMS: [&str; 14] = [
    "copy", "data", "document", "download", "file", "image", "img", "index", "main", "new",
    "readme", "temp", "tmp", "untitled",
];

/// A file's name without its extension and without a browser's
/// `" (1)"` duplicate suffix or a trailing `" copy"`.
fn name_stem(name: &str) -> String {
    let lower = name.to_lowercase();
    let mut stem = match lower.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s.to_string(),
        _ => lower,
    };
    loop {
        let trimmed = stem.trim_end();
        let before = trimmed.len();
        let mut s = trimmed.to_string();
        if s.ends_with(')')
            && let Some(open) = s.rfind(" (")
            && s[open + 2..s.len() - 1].bytes().all(|c| c.is_ascii_digit())
            && s.len() > open + 3
        {
            s.truncate(open);
        }
        for suffix in [" copy", "_copy", "-copy"] {
            if let Some(t) = s.strip_suffix(suffix) {
                s = t.to_string();
            }
        }
        stem = s;
        if stem.len() == before {
            break;
        }
    }
    stem
}

// ---- Versions ----

/// What a file name says about which version it is.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct VersionName {
    /// The name without its version marks, lower case, words joined by `_`.
    pub(crate) base: String,
    /// `v2` -> [2], `v1.10` -> [1, 10].
    pub(crate) number: Option<Vec<u64>>,
    /// (year, month, day); the day is 0 for a year and month only.
    pub(crate) date: Option<(u32, u32, u32)>,
    /// `draft`, `old`, `backup` count -1 each; `final`, `latest`, `new` +1.
    pub(crate) rank: i32,
}

impl VersionName {
    pub(crate) fn marked(&self) -> bool {
        self.number.is_some() || self.date.is_some() || self.rank != 0
    }
}

fn valid_date(y: u32, m: u32, d: u32) -> bool {
    (1990..=2100).contains(&y) && (1..=12).contains(&m) && (d == 0 || (1..=31).contains(&d))
}

/// Reads version marks out of a file's name without its extension.
pub(crate) fn version_name(stem: &str) -> VersionName {
    let chars: Vec<char> = stem.to_lowercase().chars().collect();
    let n = chars.len();
    let alnum = |i: usize| chars.get(i).is_some_and(|c| c.is_alphanumeric());
    let digit_run = |i: usize| chars[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut out = VersionName::default();
    let mut base = String::new();
    let mut i = 0;
    while i < n {
        let word_start = i == 0 || !alnum(i - 1);
        let c = chars[i];
        if c.is_ascii_digit() && word_start {
            let run = digit_run(i);
            let num = |a: usize, b: usize| -> u32 {
                chars[a..b].iter().collect::<String>().parse().unwrap_or(0)
            };
            // YYYYMMDD
            if run == 8 && !alnum(i + 8) {
                let (y, m, d) = (num(i, i + 4), num(i + 4, i + 6), num(i + 6, i + 8));
                if valid_date(y, m, d) && d != 0 {
                    out.date.get_or_insert((y, m, d));
                    i += 8;
                    continue;
                }
            }
            // YYYY-MM-DD, YYYY_MM_DD, YYYY.MM.DD, then YYYY-MM
            if run == 4 && matches!(chars.get(i + 4), Some('-' | '_' | '.')) {
                let sep = chars[i + 4];
                if digit_run(i + 5) == 2 {
                    let (y, m) = (num(i, i + 4), num(i + 5, i + 7));
                    if chars.get(i + 7) == Some(&sep) && digit_run(i + 8) == 2 {
                        let d = num(i + 8, i + 10);
                        if valid_date(y, m, d) && d != 0 && !alnum(i + 10) {
                            out.date.get_or_insert((y, m, d));
                            i += 10;
                            continue;
                        }
                    }
                    if valid_date(y, m, 0) && sep != '.' && !alnum(i + 7) {
                        out.date.get_or_insert((y, m, 0));
                        i += 7;
                        continue;
                    }
                }
            }
        }
        // v2, ver2, version 2, rev3, v1.2.3
        if word_start && c.is_alphabetic() {
            let word: String = chars[i..]
                .iter()
                .take_while(|c| c.is_alphabetic())
                .collect();
            let after = i + word.chars().count();
            if matches!(word.as_str(), "v" | "ver" | "version" | "rev" | "revision") {
                let mut j = after;
                if matches!(chars.get(j), Some(' ' | '_' | '-')) {
                    j += 1;
                }
                let run = if j < n { digit_run(j) } else { 0 };
                if run > 0 && run <= 6 {
                    let mut parts: Vec<u64> = Vec::new();
                    let mut k = j;
                    loop {
                        let r = digit_run(k);
                        if r == 0 || r > 6 {
                            break;
                        }
                        parts.push(
                            chars[k..k + r]
                                .iter()
                                .collect::<String>()
                                .parse()
                                .unwrap_or(0),
                        );
                        k += r;
                        if chars.get(k) == Some(&'.')
                            && chars.get(k + 1).is_some_and(|c| c.is_ascii_digit())
                        {
                            k += 1;
                        } else {
                            break;
                        }
                    }
                    if !alnum(k) {
                        out.number.get_or_insert(parts);
                        i = k;
                        continue;
                    }
                }
            }
            if !alnum(after) || after >= n {
                match word.as_str() {
                    "draft" | "wip" | "rough" | "old" | "orig" | "original" | "bak" | "backup" => {
                        out.rank -= 1;
                        i = after;
                        continue;
                    }
                    "final" | "latest" | "current" | "new" | "fin" => {
                        out.rank += 1;
                        i = after;
                        continue;
                    }
                    _ => {}
                }
            }
            base.push_str(&word);
            i = after;
            continue;
        }
        if c.is_alphanumeric() {
            base.push(c);
        } else if !base.ends_with('_') && !base.is_empty() {
            base.push('_');
        }
        i += 1;
    }
    out.base = base.trim_matches('_').to_string();
    out
}

/// Most files in one version series.
const MAX_VERSION_SERIES: usize = 1000;

/// `version_of`: files whose names mark them as versions of one
/// another (`report_v1.docx`, `report_v2.docx`, `report_final.docx`,
/// `sales_2024-01.csv`, `sales_2024-02.csv`), in the same folder with
/// the same extension. Each is linked to the one before it, newer to
/// older, in the order the names give: version numbers, then dates,
/// then draft/final marks, then the modified time. EXTRACTED when two
/// numbers or two dates settle the order, INFERRED when a mark or the
/// modified time does.
fn link_versions(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    type Series = Vec<(usize, VersionName)>;
    let mut series: BTreeMap<(String, String, String), Series> = BTreeMap::new();
    for (fi, f) in files.iter().enumerate() {
        let Some((stem, ext)) = f.name.rsplit_once('.') else {
            continue;
        };
        let name = version_name(stem);
        if name.base.chars().count() < 3 {
            continue;
        }
        let dir = f.rel.rsplit_once('/').map_or("", |(d, _)| d).to_string();
        series
            .entry((dir, name.base.clone(), ext.to_lowercase()))
            .or_default()
            .push((fi, name));
    }
    // Numbered names and dated names of one base are two series, not one
    // line: nothing says where `log_v2` falls among `log_2024-02-10`. An
    // unmarked name (the original) goes with the numbered ones if there
    // are any, else with the dated ones.
    let mut split: Vec<(String, Series)> = Vec::new();
    for ((_, base, _), members) in series {
        let (numbered, rest): (Series, Series) =
            members.into_iter().partition(|(_, v)| v.number.is_some());
        let (dated, plain): (Series, Series) =
            rest.into_iter().partition(|(_, v)| v.date.is_some());
        if numbered.is_empty() || dated.is_empty() {
            let mut all = numbered;
            all.extend(dated);
            all.extend(plain);
            split.push((base, all));
        } else {
            let mut with_plain = numbered;
            with_plain.extend(plain);
            split.push((base.clone(), with_plain));
            split.push((base, dated));
        }
    }
    for (base, mut members) in split {
        if members.len() < 2 || members.len() > MAX_VERSION_SERIES {
            continue;
        }
        if !members.iter().any(|(_, v)| v.marked()) {
            continue;
        }
        members.sort_by(|(fa, a), (fb, c)| {
            a.number
                .cmp(&c.number)
                .then(a.date.cmp(&c.date))
                .then(a.rank.cmp(&c.rank))
                .then(files[*fa].mtime.cmp(&files[*fb].mtime))
                .then(files[*fa].rel.cmp(&files[*fb].rel))
        });
        for pair in members.windows(2) {
            let ((old, a), (new, c)) = (&pair[0], &pair[1]);
            if a == c && files[*old].mtime == files[*new].mtime {
                continue;
            }
            let (conf, why) = if a.number.is_some() && c.number.is_some() && a.number != c.number {
                (Conf::Extracted, "its version number is higher")
            } else if a.date.is_some() && c.date.is_some() && a.date != c.date {
                (Conf::Extracted, "its date is later")
            } else if a.rank != c.rank {
                (Conf::Inferred, "its name marks it as the later one")
            } else {
                (Conf::Inferred, "it was modified later")
            };
            b.add_edge(
                file_node[*new],
                file_node[*old],
                Relation::VersionOf,
                conf,
                if conf == Conf::Extracted { 1.0 } else { 0.7 },
                2.0,
                vec![format!(
                    "{} is a later version of {} ({base}: {why})",
                    files[*new].name, files[*old].name
                )],
            );
            b.edges.last_mut().expect("just pushed").directed = true;
        }
    }
}

/// `same_name`: files sharing a name stem - one document saved as
/// several formats, a download saved twice, the same dataset in two
/// folders. Groups larger than eight, and generic stems, are skipped.
fn link_same_names(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (fi, f) in files.iter().enumerate() {
        let stem = name_stem(&f.name);
        if stem.chars().count() < 3 || GENERIC_STEMS.contains(&stem.as_str()) {
            continue;
        }
        groups.entry(stem).or_default().push(fi);
    }
    for (stem, members) in groups {
        if !(2..=8).contains(&members.len()) {
            continue;
        }
        for (i, &a) in members.iter().enumerate() {
            for &c in &members[i + 1..] {
                b.add_edge(
                    file_node[a],
                    file_node[c],
                    Relation::SameName,
                    Conf::Inferred,
                    0.7,
                    2.0,
                    vec![format!(
                        "same name {stem:?} ({} and {})",
                        files[a].file_type, files[c].file_type
                    )],
                );
            }
        }
    }
}

/// A table name a reader gives when the file has no name for it (an INI
/// section, a sheet): two files sharing it say nothing.
fn generic_table_name(canon: &str) -> bool {
    let letters = canon.trim_end_matches(|c: char| c.is_ascii_digit() || c == '_');
    matches!(
        letters,
        "data"
            | "sheet"
            | "table"
            | "records"
            | "rows"
            | "items"
            | "main"
            | "export"
            | "output"
            | "result"
            | "results"
            | "dataset"
            | "value"
            | "values"
            | "untitled"
            | "query"
            | "report"
            | "stdin"
    )
}

/// `exported_from`: a flat file (CSV, spreadsheet, JSON lines, Parquet)
/// that is an export of a database table - a table of a SQLite file, a
/// SQL script or a running database. The columns have to be (nearly)
/// the same set, and either the values show it (the file's values are
/// found in the table, from the value sketches) or, when the table has
/// no values to compare (a dump's schema, a live catalog), the file is
/// named for the table. Directed, file to table.
fn link_exports(b: &mut Builder, files: &[KgFile], table_nodes: &[(usize, usize, usize)]) {
    let is_source = |f: &KgFile| matches!(f.file_type.as_str(), "sqlite" | "database" | "sql");
    let sources: Vec<&(usize, usize, usize)> = table_nodes
        .iter()
        .filter(|&&(_, fi, ti)| is_source(&files[fi]) && files[fi].tables[ti].1.len() >= 3)
        .collect();
    if sources.is_empty() {
        return;
    }
    let canon_set = |cols: &[ColumnProfile]| -> BTreeSet<String> {
        cols.iter().map(|c| canon_name(&c.name)).collect()
    };
    let source_sets: Vec<BTreeSet<String>> = sources
        .iter()
        .map(|&&(_, fi, ti)| canon_set(&files[fi].tables[ti].1))
        .collect();
    let mut by_column: HashMap<&str, Vec<usize>> = HashMap::new();
    for (si, set) in source_sets.iter().enumerate() {
        for c in set {
            by_column.entry(c.as_str()).or_default().push(si);
        }
    }
    for &(node, fi, ti) in table_nodes {
        let f = &files[fi];
        if is_source(f) || f.fixed_schema || f.kind != FileKind::Data {
            continue;
        }
        let (table_name, cols) = &f.tables[ti];
        if cols.len() < 3 {
            continue;
        }
        let set = canon_set(cols);
        let mut shared: BTreeMap<usize, usize> = BTreeMap::new();
        for c in &set {
            if let Some(holders) = by_column.get(c.as_str())
                && holders.len() <= 200
            {
                for &si in holders {
                    *shared.entry(si).or_insert(0) += 1;
                }
            }
        }
        let stem = canon_name(f.name.rsplit_once('.').map_or(f.name.as_str(), |(s, _)| s));
        let table_stem = canon_name(table_name);
        let mut best: Option<(f64, usize, Conf, Vec<String>)> = None;
        for (si, common) in shared {
            let union = set.len() + source_sets[si].len() - common;
            let jaccard = common as f64 / union as f64;
            if common < 3 || jaccard < 0.8 {
                continue;
            }
            let (snode, sfi, sti) = *sources[si];
            if snode == node {
                continue;
            }
            let s_cols = &files[sfi].tables[sti].1;
            let s_table = canon_name(&files[sfi].tables[sti].0);
            // The file is named for the table: `orders.csv`, `orders_2024.csv`.
            let named = s_table.len() >= 4
                && (stem == s_table
                    || stem.starts_with(&format!("{s_table}_"))
                    || stem.ends_with(&format!("_{s_table}"))
                    || (table_stem == s_table && !generic_table_name(&s_table)));
            // Values: how much of the file's column is in the table's.
            let mut best_in = 0.0f64;
            let mut contradicted = false;
            let mut value_col = String::new();
            for c in cols {
                let canon = canon_name(&c.name);
                let Some(sc) = s_cols.iter().find(|x| canon_name(&x.name) == canon) else {
                    continue;
                };
                let (Some(a), Some(z)) = (&c.content, &sc.content) else {
                    continue;
                };
                if a.distinct_estimate() < 5.0 || z.distinct_estimate() < 5.0 {
                    continue;
                }
                let (in_table, _) = content_scan::containment_estimates(a, z);
                if in_table > best_in {
                    best_in = in_table;
                    value_col = c.name.clone();
                }
                if a.distinct_estimate() >= 20.0 && in_table < 0.2 {
                    contradicted = true;
                }
            }
            if contradicted && best_in < 0.5 {
                continue;
            }
            let have_values = best_in > 0.0;
            let (conf, score, mut evidence) = if best_in >= 0.9 {
                (
                    if named && jaccard >= 0.95 {
                        Conf::Extracted
                    } else {
                        Conf::Inferred
                    },
                    0.5 * jaccard + 0.5 * best_in,
                    vec![format!(
                        "{:.0}% of the values in column \"{value_col}\" are in the table",
                        best_in * 100.0
                    )],
                )
            } else if !have_values && named && jaccard >= 0.9 {
                (
                    Conf::Inferred,
                    0.8 * jaccard,
                    vec!["named for the table (the table has no values to compare)".to_string()],
                )
            } else {
                continue;
            };
            evidence.insert(
                0,
                format!(
                    "{common} of {union} column names are the same as table \"{}\"",
                    files[sfi].tables[sti].0
                ),
            );
            if best.as_ref().is_none_or(|(s, ..)| score > *s) {
                best = Some((score, si, conf, evidence));
            }
        }
        if let Some((_, si, conf, evidence)) = best {
            add_directed(
                b,
                node,
                sources[si].0,
                Relation::ExportedFrom,
                conf,
                evidence,
            );
        }
    }
}

/// `near`: files about the same coarse place (a grid cell) or the same
/// day, through a `place:` or `day:` node that two or more files name
/// (and at most a quarter of them - a cell or day nearly everything is
/// in says nothing). Only files read with `--geo` / `--timeline` have
/// any.
fn link_near(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    let cap = (files.len() / 4).max(200);
    for (kind, prefix, label_prefix) in [("place", "place", "near "), ("day", "day", "")] {
        let mut by: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (fi, f) in files.iter().enumerate() {
            let facts = if kind == "place" { &f.places } else { &f.days };
            for id in facts {
                let slot = by.entry(id.as_str()).or_default();
                if !slot.contains(&fi) {
                    slot.push(fi);
                }
            }
        }
        for (id, members) in by {
            if members.len() < 2 || members.len() > cap {
                continue;
            }
            let mut attrs = json_support::Map::new();
            attrs.insert("entity_kind".to_string(), JsonValue::from(kind));
            attrs.insert("files".to_string(), JsonValue::from(members.len()));
            let node = b.add_node(
                format!("{prefix}:{id}"),
                format!("{label_prefix}{id}"),
                NodeType::Entity,
                kind.to_string(),
                None,
                attrs,
            );
            let weight = 1.5 / (1.0 + (members.len() as f64).ln());
            let why = if kind == "place" {
                format!("located in the same grid cell, centred on {id}")
            } else {
                format!("dated {id}")
            };
            for fi in members {
                b.add_edge(
                    file_node[fi],
                    node,
                    Relation::Near,
                    Conf::Inferred,
                    0.4,
                    weight,
                    vec![why.clone()],
                );
            }
        }
    }
}

/// Most bits two image hashes may differ in (of 64) to link them.
const LOOKS_LIKE_MAX_BITS: u32 = 5;
/// Each image links to at most this many of its closest copies.
const LOOKS_LIKE_NEIGHBORS: usize = 5;
/// A hash band shared by more images than this says nothing (a flat
/// background, a template): the band is not used to propose pairs.
const LOOKS_LIKE_BAND_CAP: usize = 200;

/// `looks_like`: pictures that differ in at most `LOOKS_LIKE_MAX_BITS`
/// of their 64 hash bits - the same picture resized, recompressed or
/// saved again. Byte-identical copies are `duplicate_of` already and
/// are left out. Pairs are found by splitting each hash into nine bands
/// (a pair within eight bits agrees exactly in at least one band,
/// pigeonhole) and checking only images that share a band.
fn link_looks_like(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    let hashed: Vec<(usize, u64)> = files
        .iter()
        .enumerate()
        .filter_map(|(fi, f)| f.image_hash.map(|h| (fi, h)))
        .collect();
    if hashed.len() < 2 {
        return;
    }
    // 64 bits in nine bands of 7 (the last holds 8).
    let band = |h: u64, k: u32| -> u64 {
        let shift = k * 7;
        if k == 8 {
            (h >> shift) & 0xFF
        } else {
            (h >> shift) & 0x7F
        }
    };
    let mut buckets: HashMap<(u32, u64), Vec<usize>> = HashMap::new();
    for (i, (_, h)) in hashed.iter().enumerate() {
        for k in 0..9 {
            buckets.entry((k, band(*h, k))).or_default().push(i);
        }
    }
    let mut pairs: BTreeMap<(usize, usize), u32> = BTreeMap::new();
    for members in buckets.values() {
        if members.len() < 2 || members.len() > LOOKS_LIKE_BAND_CAP {
            continue;
        }
        for (x, &a) in members.iter().enumerate() {
            for &c in &members[x + 1..] {
                let (a, c) = (a.min(c), a.max(c));
                pairs
                    .entry((a, c))
                    .or_insert_with(|| (hashed[a].1 ^ hashed[c].1).count_ones());
            }
        }
    }
    let mut near: Vec<Vec<(u32, usize, usize)>> = vec![Vec::new(); hashed.len()];
    for (&(a, c), &bits) in &pairs {
        if bits > LOOKS_LIKE_MAX_BITS {
            continue;
        }
        let (fa, fc) = (hashed[a].0, hashed[c].0);
        // Byte-identical copies have a `duplicate_of` link already.
        if files[fa].size == files[fc].size
            && files[fa].hash.is_some()
            && files[fa].hash == files[fc].hash
        {
            continue;
        }
        near[a].push((bits, c, a));
        near[c].push((bits, a, c));
    }
    let mut chosen: BTreeSet<(usize, usize)> = BTreeSet::new();
    for list in &mut near {
        list.sort();
        for &(_, other, me) in list.iter().take(LOOKS_LIKE_NEIGHBORS) {
            chosen.insert((me.min(other), me.max(other)));
        }
    }
    for (a, c) in chosen {
        let bits = pairs[&(a, c)];
        let (fa, fc) = (hashed[a].0, hashed[c].0);
        b.add_edge(
            file_node[fa],
            file_node[fc],
            Relation::LooksLike,
            Conf::Inferred,
            1.0 - f64::from(bits) / 64.0,
            2.0,
            vec![format!(
                "{} and {} look alike: their perceptual hashes differ in {bits} of 64 bits",
                files[fa].name, files[fc].name
            )],
        );
    }
}

/// `duplicate_of`: files with identical bytes (same size and 128-bit
/// hash). A group links as a star around its first file by path, so a
/// hundred copies cost a hundred links, not five thousand.
fn link_duplicates(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    let mut groups: BTreeMap<(u64, (u64, u64)), Vec<usize>> = BTreeMap::new();
    for (fi, f) in files.iter().enumerate() {
        if let (Some(h), true) = (f.hash, f.size > 0) {
            groups.entry((f.size, h)).or_default().push(fi);
        }
    }
    for ((size, _), members) in groups {
        if members.len() < 2 {
            continue;
        }
        let anchor = members[0];
        for &m in &members[1..] {
            b.add_edge(
                file_node[m],
                file_node[anchor],
                Relation::DuplicateOf,
                Conf::Extracted,
                1.0,
                2.0,
                vec![format!(
                    "byte-identical to {:?} ({size} bytes)",
                    files[anchor].rel
                )],
            );
        }
    }
}

/// Weight of a folder link in community detection: enough that files
/// in one directory pull together when nothing else links them, not
/// enough to override what the content says.
const FOLDER_WEIGHT: f64 = 0.3;

/// `in_folder`: a node per directory holding at least two files (in
/// itself or below), linked from the files and subfolders in it. Never
/// the input's own top directory, which would hold everything.
fn link_folders(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for f in files {
        let mut end = 0;
        while let Some(i) = f.rel[end..].find('/') {
            end += i;
            *count.entry(f.rel[..end].to_string()).or_insert(0) += 1;
            end += 1;
        }
    }
    let mut node_of: HashMap<&str, usize> = HashMap::new();
    for (dir, n) in &count {
        if *n < 2 {
            continue;
        }
        let label = format!("{}/", dir.rsplit('/').next().unwrap_or(dir));
        let mut attrs = json_support::Map::new();
        attrs.insert("files".to_string(), JsonValue::from(*n));
        let node = b.add_node(
            format!("folder:{dir}"),
            label,
            NodeType::Folder,
            "folder".to_string(),
            Some(dir.clone()),
            attrs,
        );
        node_of.insert(dir.as_str(), node);
    }
    for (fi, f) in files.iter().enumerate() {
        if let Some((dir, _)) = f.rel.rsplit_once('/')
            && let Some(&node) = node_of.get(dir)
        {
            b.add_edge(
                file_node[fi],
                node,
                Relation::InFolder,
                Conf::Extracted,
                1.0,
                FOLDER_WEIGHT,
                vec![format!("in folder {dir:?}")],
            );
        }
    }
    for (&dir, &node) in &node_of {
        if let Some((parent, _)) = dir.rsplit_once('/')
            && let Some(&pnode) = node_of.get(parent)
        {
            b.add_edge(
                node,
                pnode,
                Relation::InFolder,
                Conf::Extracted,
                1.0,
                FOLDER_WEIGHT,
                vec![format!("folder {dir:?} is in {parent:?}")],
            );
        }
    }
}

/// Names too generic to say who made a file.
const GENERIC_AUTHORS: [&str; 16] = [
    "admin",
    "administrator",
    "user",
    "owner",
    "unknown",
    "author",
    "anonymous",
    "guest",
    "microsoft",
    "microsoft office user",
    "office user",
    "none",
    "null",
    "n/a",
    "pc",
    "system",
];

/// `metadata`: files whose own properties name the same person or
/// organization. Each becomes an entity node its files link to,
/// INFERRED (the same name is not proof of the same person). A name
/// shared by a large share of the input is a default or a tool, not a
/// link, and is left out.
fn link_metadata(b: &mut Builder, files: &[KgFile], file_node: &[usize]) {
    let mut by: BTreeMap<(String, String), (String, Vec<usize>)> = BTreeMap::new();
    for (fi, f) in files.iter().enumerate() {
        for (kind, value) in &f.meta {
            let norm = value
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            if norm.chars().count() < 3
                || GENERIC_AUTHORS.contains(&norm.as_str())
                || norm
                    .chars()
                    .all(|c| c.is_ascii_digit() || c.is_ascii_punctuation())
            {
                continue;
            }
            let slot = by
                .entry((kind.clone(), norm))
                .or_insert_with(|| (value.clone(), Vec::new()));
            if !slot.1.contains(&fi) {
                slot.1.push(fi);
            }
        }
    }
    let too_common = (files.len() / 20).max(12);
    // An album or an artist is meant to hold many tracks.
    let too_common_music = (files.len() / 2).max(500);
    for ((kind, norm), (display, members)) in by {
        let cap = if matches!(kind.as_str(), "artist" | "composer" | "album") {
            too_common_music
        } else {
            too_common
        };
        if members.len() < 2 || members.len() > cap {
            continue;
        }
        let mut attrs = json_support::Map::new();
        attrs.insert("entity_kind".to_string(), JsonValue::from(kind.clone()));
        attrs.insert("files".to_string(), JsonValue::from(members.len()));
        let node = b.add_node(
            format!("{kind}:{norm}"),
            display,
            NodeType::Entity,
            kind.clone(),
            None,
            attrs,
        );
        let weight = 2.0 / (1.0 + members.len() as f64).ln();
        for fi in members {
            b.add_edge(
                file_node[fi],
                node,
                Relation::Metadata,
                Conf::Inferred,
                0.5,
                weight,
                vec![format!("the file's own properties name this {kind}")],
            );
        }
    }
}

/// Minimum cosine for a `similar_to` link.
pub(crate) const SIMILARITY_THRESHOLD: f64 = 0.3;
/// Each file links to at most this many of its most similar files
/// (plus any that picked it among theirs).
const SIMILAR_NEIGHBORS: usize = 5;
/// Terms per file kept in its TF-IDF vector.
const VECTOR_TERMS: usize = 64;
/// Distinct words two files must share for a `similar_to` link.
const MIN_SHARED_TERMS: usize = 3;

/// `similar_to`: TF-IDF cosine over each file's words, linking every
/// file to its closest few above `SIMILARITY_THRESHOLD`. Returns each
/// file's weighted terms (most distinctive first), which also label
/// communities.
fn link_similar(
    b: &mut Builder,
    files: &[KgFile],
    contents: &[FileContent],
    file_node: &[usize],
) -> Vec<Vec<(String, f64)>> {
    let n_files = files.len();
    let mut df: HashMap<&str, usize> = HashMap::new();
    let mut kept: Vec<Vec<(&str, u64)>> = Vec::with_capacity(n_files);
    for fc in contents {
        let mut terms: Vec<(&str, u64)> = fc.terms.iter().map(|(t, c)| (t.as_str(), *c)).collect();
        terms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        terms.truncate(content_scan::TERMS_KEPT);
        for (t, _) in &terms {
            *df.entry(t).or_insert(0) += 1;
        }
        kept.push(terms);
    }
    let docs = kept.iter().filter(|t| !t.is_empty()).count();
    let mut vectors: Vec<Vec<(String, f64)>> = vec![Vec::new(); n_files];
    if docs == 0 {
        return vectors;
    }
    let n = docs as f64;
    for (fi, terms) in kept.iter().enumerate() {
        let mut weighted: Vec<(String, f64)> = terms
            .iter()
            .filter_map(|(t, c)| {
                let d = *df.get(t).unwrap_or(&1) as f64;
                // Words in over half the files, once there are enough
                // files for that to mean anything, are effectively
                // stop words here.
                if docs >= 20 && d > n * 0.5 {
                    return None;
                }
                let idf = (1.0 + n / d).ln();
                Some((t.to_string(), (1.0 + (*c as f64).ln()) * idf))
            })
            .collect();
        weighted.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        weighted.truncate(VECTOR_TERMS);
        vectors[fi] = weighted;
    }
    // Inverted index over terms at least two files share.
    let mut postings: HashMap<&str, Vec<(usize, f64)>> = HashMap::new();
    for (fi, v) in vectors.iter().enumerate() {
        for (t, w) in v {
            postings.entry(t.as_str()).or_default().push((fi, *w));
        }
    }
    let norms: Vec<f64> = vectors
        .iter()
        .map(|v| v.iter().map(|(_, w)| w * w).sum::<f64>().sqrt())
        .collect();
    let mut scores = vec![0.0f64; n_files];
    let mut touched: Vec<usize> = Vec::new();
    let mut candidates: Vec<(usize, usize, f64)> = Vec::new();
    for a in 0..n_files {
        if norms[a] == 0.0 {
            continue;
        }
        for (t, wa) in &vectors[a] {
            let Some(list) = postings.get(t.as_str()) else {
                continue;
            };
            if list.len() < 2 {
                continue;
            }
            for (bi, wb) in list {
                if *bi <= a {
                    continue;
                }
                if scores[*bi] == 0.0 {
                    touched.push(*bi);
                }
                scores[*bi] += wa * wb;
            }
        }
        for &bi in &touched {
            let cos = scores[bi] / (norms[a] * norms[bi]);
            if cos >= SIMILARITY_THRESHOLD {
                candidates.push((a, bi, cos.min(1.0)));
            }
            scores[bi] = 0.0;
        }
        touched.clear();
    }
    // Each file's closest few; a pair is linked if either side picked it.
    let mut best: Vec<Vec<(f64, usize)>> = vec![Vec::new(); n_files];
    for (i, (a, c, cos)) in candidates.iter().enumerate() {
        best[*a].push((*cos, i));
        best[*c].push((*cos, i));
    }
    let mut chosen: BTreeSet<usize> = BTreeSet::new();
    for list in &mut best {
        list.sort_by(|x, y| {
            y.0.partial_cmp(&x.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| x.1.cmp(&y.1))
        });
        for (_, i) in list.iter().take(SIMILAR_NEIGHBORS) {
            chosen.insert(*i);
        }
    }
    for i in chosen {
        let (a, c, cos) = candidates[i];
        let wc: HashMap<&str, f64> = vectors[c].iter().map(|(t, w)| (t.as_str(), *w)).collect();
        let mut shared: Vec<(&str, f64)> = vectors[a]
            .iter()
            .filter_map(|(t, w)| wc.get(t.as_str()).map(|w2| (t.as_str(), w * w2)))
            .collect();
        shared.sort_by(|x, y| {
            y.1.partial_cmp(&x.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| x.0.cmp(y.0))
        });
        // One or two shared words can make short texts look alike;
        // a link needs at least three.
        if shared.len() < MIN_SHARED_TERMS {
            continue;
        }
        let words: Vec<&str> = shared.iter().take(6).map(|(t, _)| *t).collect();
        let mut evidence = vec![format!("cosine {cos:.2} over their words")];
        if cos >= 0.95 {
            evidence.push("near-identical wording".to_string());
        }
        if !words.is_empty() {
            evidence.push(format!("shared terms: {}", words.join(", ")));
        }
        b.add_edge(
            file_node[a],
            file_node[c],
            Relation::SimilarTo,
            Conf::Inferred,
            (cos * 1000.0).round() / 1000.0,
            3.0 * cos,
            evidence,
        );
    }
    vectors
}

fn is_key_like_name(canon: &str) -> bool {
    canon == "id"
        || [
            "_id", "_key", "_code", "_uuid", "_guid", "_no", "_num", "_number", "_ref",
        ]
        .iter()
        .any(|s| canon.ends_with(s))
        || [
            "uuid", "guid", "email", "sku", "isbn", "iban", "vin", "code",
        ]
        .contains(&canon)
}

/// A small-integer column counting up from 0 or 1 (a row number, an
/// autoincrement key, a notebook's execution count): its values
/// overlap any other such column's by construction, so overlap alone
/// proves nothing.
fn sequential_ints(col: &ColumnProfile) -> bool {
    if col.ideal_type != "i64" {
        return false;
    }
    let (Some(stats), Some(content)) = (&col.numeric_stats, &col.content) else {
        return false;
    };
    let distinct = content.distinct_estimate().max(1.0);
    stats.min >= 0.0 && stats.min <= 1.0 && (stats.max - stats.min + 1.0) <= distinct * 1.25
}

fn pct(x: f64) -> String {
    format!("~{:.0}%", x * 100.0)
}

/// `has_schema` and `joins`, over tables whose schema was authored.
fn link_schemas_and_joins(
    b: &mut Builder,
    files: &[KgFile],
    table_nodes: &[(usize, usize, usize)],
) -> ColumnContext {
    let authored: Vec<&(usize, usize, usize)> = table_nodes
        .iter()
        .filter(|(_, fi, _)| !files[*fi].fixed_schema && files[*fi].kind == FileKind::Data)
        .filter(|(_, fi, ti)| !files[*fi].tables[*ti].1.is_empty())
        .collect();
    let tables: Vec<(usize, usize, &str, &Vec<ColumnProfile>)> = authored
        .iter()
        .map(|(node, fi, ti)| {
            let (name, cols) = &files[*fi].tables[*ti];
            (*node, *fi, name.as_str(), cols)
        })
        .collect();
    let mut ctx = ColumnContext {
        tables: authored.iter().map(|t| **t).collect(),
        schema_of: vec![None; tables.len()],
        schema_common: HashMap::new(),
        renames: Vec::new(),
    };
    // Schema groups: tables sharing at least 80% of their column
    // names, grouped transitively.
    let canon: Vec<BTreeSet<String>> = tables
        .iter()
        .map(|(_, _, _, cols)| {
            cols.iter()
                .map(|c| canon_name(&c.name))
                .filter(|c| !c.is_empty())
                .collect()
        })
        .collect();
    let (parent_roots, best_similarity) =
        near_duplicate_groups(&canon, DUPLICATE_SCHEMA_SIMILARITY);
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, r) in parent_roots.iter().enumerate() {
        groups.entry(*r).or_default().push(i);
    }
    let mut group_of = vec![usize::MAX; tables.len()];
    for (gid, members) in &groups {
        if members.len() < 2 {
            continue;
        }
        // The schema's columns: those every member shares, in the
        // first member's column order.
        let first = tables[members[0]].3;
        let common: Vec<String> = first
            .iter()
            .map(|c| c.name.clone())
            .filter(|n| {
                let cn = canon_name(n);
                members.iter().all(|m| canon[*m].contains(&cn))
            })
            .collect();
        let shown: Vec<&str> = common.iter().take(6).map(String::as_str).collect();
        let mut label = format!("schema: {}", shown.join(", "));
        if common.len() > shown.len() {
            label.push_str(", …");
        }
        let key: Vec<&str> = canon[members[0]].iter().map(String::as_str).collect();
        let mut id = format!("schema:{}", key.join(","));
        if id.len() > 160 {
            let mut end = 150;
            while !id.is_char_boundary(end) {
                end -= 1;
            }
            id = format!(
                "{}…{:08x}",
                &id[..end],
                content_scan::value_hash(&key.join(",")) >> 32
            );
        }
        let mut attrs = json_support::Map::new();
        attrs.insert(
            "columns".to_string(),
            JsonValue::Array(common.iter().map(|c| JsonValue::from(c.clone())).collect()),
        );
        attrs.insert("tables".to_string(), JsonValue::from(members.len()));
        let snode = b.add_node(
            id,
            label,
            NodeType::Schema,
            "schema".to_string(),
            None,
            attrs,
        );
        ctx.schema_common.insert(
            snode,
            common
                .iter()
                .map(|c| canon_name(c))
                .collect::<BTreeSet<String>>(),
        );
        for m in members {
            group_of[*m] = *gid;
            ctx.schema_of[*m] = Some(snode);
            let others = members.len() - 1;
            b.add_edge(
                tables[*m].0,
                snode,
                Relation::HasSchema,
                Conf::Inferred,
                (best_similarity[*m] * 1000.0).round() / 1000.0,
                1.0,
                vec![format!(
                    "shares {:.0}% or more of its column names with {others} other table{}",
                    best_similarity[*m] * 100.0,
                    if others == 1 { "" } else { "s" }
                )],
            );
        }
    }

    // Joins between tables that are not copies of each other. The
    // link index (name/value document frequencies, key owners) is
    // built once over every authored table; a table name repeated
    // across files keeps its first occurrence. Its copy of each
    // column drops the content summary, which the index never reads.
    let mut index_tables: BTreeMap<String, Vec<ColumnProfile>> = BTreeMap::new();
    for (_, _, name, cols) in &tables {
        index_tables.entry(name.to_string()).or_insert_with(|| {
            cols.iter()
                .map(|c| ColumnProfile {
                    content: None,
                    ..c.clone()
                })
                .collect()
        });
    }
    let link_index = LinkIndex::build(&index_tables);
    drop(index_tables);
    // Only the table pairs whose names or values point at a join are
    // looked at (`join_candidates`), not every pair of tables.
    let sigs: Vec<Vec<ColSig>> = tables
        .iter()
        .map(|(_, _, _, cols)| cols.iter().map(col_sig).collect())
        .collect();
    let stems: Vec<Vec<String>> = tables
        .iter()
        .map(|(_, _, name, _)| table_stem_forms(name))
        .collect();
    let plans = join_candidates(&tables, &group_of, &link_index);
    let mut pending = evaluate_joins(&tables, &sigs, &stems, &link_index, plans);
    add_declared_joins(&tables, &mut pending);
    relabel_shared_keys(&mut pending, &tables);
    ctx.renames = pending
        .iter()
        .flat_map(|e| e.renames.iter().cloned())
        .collect();
    for e in pending {
        let weight = match (e.relation, e.confidence) {
            (Relation::SharesKey, _) => SHARES_KEY_WEIGHT,
            (_, Conf::Extracted) => 3.0,
            _ => 1.0,
        };
        b.add_edge(
            e.from,
            e.to,
            e.relation,
            e.confidence,
            (e.score * 1000.0).round() / 1000.0,
            weight,
            e.evidence,
        );
        if e.directed {
            b.edges.last_mut().expect("just pushed").directed = true;
        }
    }
    ctx
}

/// What the schema and join pass found that column nodes build on.
struct ColumnContext {
    /// The authored data tables, as (node, file, table index).
    tables: Vec<(usize, usize, usize)>,
    /// For each of them, the schema node of the group it is in.
    schema_of: Vec<Option<usize>>,
    /// For each schema node, the canonical names of the columns every
    /// member has.
    schema_common: HashMap<usize, BTreeSet<String>>,
    /// Columns the joins matched under two names.
    renames: Vec<Rename>,
}

/// Looks at each planned table pair and returns the joins found, one
/// per pair, in pair order.
fn evaluate_joins(
    tables: &[(usize, usize, &str, &Vec<ColumnProfile>)],
    sigs: &[Vec<ColSig>],
    stems: &[Vec<String>],
    link_index: &LinkIndex,
    plans: BTreeMap<(usize, usize), PairPlan>,
) -> Vec<PendingJoin> {
    let mut pending: Vec<PendingJoin> = Vec::new();
    for ((i, j), plan) in plans {
        let by_value = plan.by_value;
        let (na, _, ta, cols_a) = tables[i];
        let (nb, _, tb, cols_b) = tables[j];
        if na == nb {
            continue;
        }
        let mut found: Vec<ColumnJoin> = Vec::new();
        let mut look = |xa: usize, xb: usize| {
            if let Some(link) = column_join(
                (ta, &cols_a[xa], &sigs[i][xa], &stems[i]),
                (tb, &cols_b[xb], &sigs[j][xb], &stems[j]),
                by_value,
                link_index,
            ) {
                found.push(link);
            }
        };
        if by_value {
            for xa in 0..cols_a.len() {
                for xb in 0..cols_b.len() {
                    look(xa, xb);
                }
            }
        } else {
            for &(xa, xb) in &plan.cols {
                look(xa as usize, xb as usize);
            }
        }
        if found.is_empty() {
            continue;
        }
        found.sort_by(|x, y| {
            x.conf
                .cmp(&y.conf)
                .then_with(|| {
                    y.score
                        .partial_cmp(&x.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| x.evidence.cmp(&y.evidence))
        });
        let confidence = found[0].conf;
        let score = found.iter().map(|f| f.score).fold(0.0, f64::max);
        let mut evidence: Vec<String> = found.iter().take(5).map(|f| f.evidence.clone()).collect();
        if found.len() > 5 {
            evidence.push(format!("+{} more column pairs", found.len() - 5));
        }
        // Which side references the other, when the best column pair
        // says so; and the key the two share by name, if they do.
        let (from, to, key) = match found[0].referencing_a {
            Some(true) => (na, nb, found[0].canon_b.clone()),
            Some(false) => (nb, na, found[0].canon_a.clone()),
            None => (na, nb, String::new()),
        };
        let shared_key = if found[0].canon_a == found[0].canon_b {
            found[0].canon_a.clone()
        } else {
            String::new()
        };
        pending.push(PendingJoin {
            from,
            to,
            directed: found[0].referencing_a.is_some(),
            key,
            shared_key,
            relation: Relation::Joins,
            confidence,
            score,
            evidence,
            renames: found
                .iter()
                .filter(|f| f.canon_a != f.canon_b)
                .map(|f| Rename {
                    a: (na, f.canon_a.clone()),
                    b: (nb, f.canon_b.clone()),
                    confidence: f.conf,
                    score: f.score,
                    evidence: f.evidence.clone(),
                })
                .collect(),
        });
    }
    pending
}

/// Weight of a `shares_key` link in community detection: a fraction of
/// a direct join's, since it is derived from two joins to one owner.
const SHARES_KEY_WEIGHT: f64 = 0.5;

/// A join between two tables, before it is added to the graph.
struct PendingJoin {
    /// Node of the referencing side when `directed`, else either.
    from: usize,
    to: usize,
    directed: bool,
    /// The canonical name of the referenced column, when `directed`.
    key: String,
    /// The canonical column name both tables share, if the best pair
    /// matched by name.
    shared_key: String,
    relation: Relation,
    confidence: Conf,
    score: f64,
    evidence: Vec<String>,
    /// Column pairs the join matched under two different names.
    renames: Vec<Rename>,
}

/// Two columns of two tables that hold the same thing under two names:
/// (table node, canonical name) on each side.
#[derive(Clone)]
struct Rename {
    a: (usize, String),
    b: (usize, String),
    confidence: Conf,
    score: f64,
    evidence: String,
}

/// Tables whose column-name sets are `threshold`-similar or more
/// (Jaccard), joined transitively: each table's group (the lowest table
/// index in it) and the best similarity it reached. Found with prefix
/// filtering - two sets can only be similar enough if their rarest
/// names overlap - so a folder of thousands of tables is not compared
/// pair by pair. Tables with identical name sets are one class, linked
/// at once.
fn near_duplicate_groups(sets: &[BTreeSet<String>], threshold: f64) -> (Vec<usize>, Vec<f64>) {
    let n = sets.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(parent: &mut [usize], x: usize) -> usize {
        let mut r = x;
        while parent[r] != r {
            r = parent[r];
        }
        let mut c = x;
        while parent[c] != r {
            let next = parent[c];
            parent[c] = r;
            c = next;
        }
        r
    }
    let mut best = vec![0.0f64; n];
    let mut classes: BTreeMap<&BTreeSet<String>, Vec<usize>> = BTreeMap::new();
    for (i, s) in sets.iter().enumerate() {
        if !s.is_empty() {
            classes.entry(s).or_default().push(i);
        }
    }
    let classes: Vec<(&BTreeSet<String>, Vec<usize>)> = classes.into_iter().collect();
    for (_, members) in &classes {
        if members.len() > 1 {
            for &m in &members[1..] {
                let (a, b) = (find(&mut parent, members[0]), find(&mut parent, m));
                if a != b {
                    parent[a.max(b)] = a.min(b);
                }
            }
            for &m in members {
                best[m] = 1.0;
            }
        }
    }
    let mut df: HashMap<&str, usize> = HashMap::new();
    for (set, _) in &classes {
        for t in set.iter() {
            *df.entry(t.as_str()).or_insert(0) += 1;
        }
    }
    // Each class's names, rarest first.
    let ordered: Vec<Vec<&str>> = classes
        .iter()
        .map(|(set, _)| {
            let mut v: Vec<&str> = set.iter().map(String::as_str).collect();
            v.sort_by(|a, b| df[a].cmp(&df[b]).then_with(|| a.cmp(b)));
            v
        })
        .collect();
    let mut index: HashMap<&str, Vec<usize>> = HashMap::new();
    for (ci, toks) in ordered.iter().enumerate() {
        let len = toks.len();
        let prefix = len - ((threshold * len as f64).ceil() as usize).min(len) + 1;
        let mut seen: HashSet<usize> = HashSet::new();
        for t in &toks[..prefix.min(len)] {
            if let Some(list) = index.get(t) {
                for &cj in list {
                    if !seen.insert(cj) {
                        continue;
                    }
                    let (a, c) = (classes[ci].0, classes[cj].0);
                    let (small, large) = if a.len() <= c.len() {
                        (a.len(), c.len())
                    } else {
                        (c.len(), a.len())
                    };
                    if (small as f64) < threshold * large as f64 {
                        continue;
                    }
                    let shared = a.intersection(c).count() as f64;
                    let jac = shared / (a.len() as f64 + c.len() as f64 - shared);
                    if jac >= threshold {
                        let (ri, rj) = (
                            find(&mut parent, classes[ci].1[0]),
                            find(&mut parent, classes[cj].1[0]),
                        );
                        if ri != rj {
                            parent[ri.max(rj)] = ri.min(rj);
                        }
                        for &m in classes[ci].1.iter().chain(classes[cj].1.iter()) {
                            best[m] = best[m].max(jac);
                        }
                    }
                }
            }
        }
        for t in &toks[..prefix.min(len)] {
            index.entry(t).or_default().push(ci);
        }
    }
    let roots = (0..n).map(|i| find(&mut parent, i)).collect();
    (roots, best)
}

/// What to look at between two tables: every column pair when a shared
/// value proposed them (a value can match under any names), else only
/// the column pairs whose names proposed them.
#[derive(Default)]
struct PairPlan {
    by_value: bool,
    cols: Vec<(u32, u32)>,
}

/// The most columns one value hash may appear in before it stops
/// proposing pairs: a value held by hundreds of columns (a small
/// counter, a common word) says nothing about any two of them.
const MAX_HASH_POSTING: usize = 64;

/// The most columns one name group may hold before it stops pairing
/// every member with every other: past that, a name is shared by so
/// many tables that it names a convention. The tables that own the
/// key still pair with all of them.
pub(crate) const MAX_NAME_GROUP: usize = 512;

/// Table pairs `(i, j)`, `i < j`, in different schema groups, that can
/// hold a join, in ascending order. Two ways make a column pair
/// worth looking at: a name signal (`name_candidates`), or - for
/// identifier columns and text columns with plenty of distinct values,
/// which join under any name - a shared value-sketch hash. Every
/// other pair is rejected by `column_join` anyway, so it is never
/// built.
fn join_candidates(
    tables: &[(usize, usize, &str, &Vec<ColumnProfile>)],
    group_of: &[usize],
    idx: &LinkIndex,
) -> BTreeMap<(usize, usize), PairPlan> {
    let mut out: BTreeMap<(usize, usize), PairPlan> = BTreeMap::new();
    let skip =
        |a: usize, b: usize| a == b || (group_of[a] != usize::MAX && group_of[a] == group_of[b]);
    // (hash, table)
    let mut entries: Vec<(u64, u32)> = Vec::new();
    let mut joinable: BTreeSet<(u32, u32)> = BTreeSet::new();
    for (ti, (_, _, _, cols)) in tables.iter().enumerate() {
        for (ci, c) in cols.iter().enumerate() {
            if !joinable_column(c) {
                continue;
            }
            joinable.insert((ti as u32, ci as u32));
            let (Some(content), Some(base)) = (&c.content, join_base(&c.ideal_type)) else {
                continue;
            };
            let distinct = content.distinct_estimate();
            let by_value = if base.is_identifier_domain() {
                true
            } else {
                distinct >= 20.0
                    && matches!(base, JoinBase::PlainString | JoinBase::OtherSemantic(_))
            };
            if by_value {
                for &h in &content.sketch {
                    entries.push((h, ti as u32));
                }
            }
        }
    }
    entries.sort_unstable();
    entries.dedup();
    let mut i = 0;
    while i < entries.len() {
        let mut j = i;
        while j < entries.len() && entries[j].0 == entries[i].0 {
            j += 1;
        }
        let posting = &entries[i..j];
        if (2..=MAX_HASH_POSTING).contains(&posting.len()) {
            for x in 0..posting.len() {
                for y in x + 1..posting.len() {
                    let (a, b) = (posting[x].1 as usize, posting[y].1 as usize);
                    if !skip(a, b) {
                        out.entry((a.min(b), a.max(b))).or_default().by_value = true;
                    }
                }
            }
        }
        i = j;
    }
    drop(entries);
    let mut skipped = 0;
    for ((ta, ca), (tb, cb)) in
        name_candidates(tables, &joinable, idx, MAX_NAME_GROUP, &mut skipped)
    {
        if skip(ta, tb) {
            continue;
        }
        let (key, pair) = if ta < tb {
            ((ta, tb), (ca, cb))
        } else {
            ((tb, ta), (cb, ca))
        };
        out.entry(key).or_default().cols.push(pair);
    }
    for plan in out.values_mut() {
        plan.cols.sort_unstable();
        plan.cols.dedup();
    }
    out
}

/// A column that can be one end of a measured join: a key-domain value
/// type that isn't a flag or a small category.
fn joinable_column(c: &ColumnProfile) -> bool {
    if matches!(c.ideal_type.as_str(), "enum / category" | "bool") {
        return false;
    }
    join_base(&c.ideal_type).is_some_and(|b| b.is_key_domain())
}

/// Table pairs among `cols` (table, column) whose names could make
/// them a join: the same name, a bare key and the name of a foreign
/// key to that table, a role-prefixed copy of another table's key, or
/// the same noun. The name signals `join_candidate` weighs, applied to
/// every joinable column - only columns of a compatible kind (numbers
/// with numbers, text and identifiers with each other) are paired.
pub(crate) fn name_candidates(
    tables: &[(usize, usize, &str, &Vec<ColumnProfile>)],
    cols: &BTreeSet<(u32, u32)>,
    idx: &LinkIndex,
    max_group: usize,
    skipped: &mut usize,
) -> Vec<((usize, u32), (usize, u32))> {
    if cols.is_empty() {
        return Vec::new();
    }
    struct Col {
        table: usize,
        col: u32,
        /// 0: integers, 1: text and identifiers.
        class: u8,
        canon: String,
        nouns: Vec<String>,
        fk_forms: Vec<String>,
    }
    let list: Vec<Col> = cols
        .iter()
        .filter_map(|&(t, c)| {
            let col = &tables[t as usize].3[c as usize];
            let canon = canon_name(&col.name);
            if canon.is_empty() {
                return None;
            }
            let class = u8::from(join_base(&col.ideal_type)? != JoinBase::Int);
            let sig = col_sig(col);
            Some(Col {
                table: t as usize,
                col: c,
                class,
                nouns: sig.nouns,
                fk_forms: sig.fk_forms,
                canon,
            })
        })
        .collect();
    // Columns by (class, canonical name), and by (class, noun) with the
    // names under each noun.
    let mut by_canon: HashMap<(u8, &str), Vec<usize>> = HashMap::new();
    let mut by_noun: HashMap<(u8, &str), BTreeMap<&str, Vec<usize>>> = HashMap::new();
    // Columns by the table a foreign key of that name would point at.
    let mut by_fk: HashMap<(u8, &str), Vec<usize>> = HashMap::new();
    for (i, c) in list.iter().enumerate() {
        by_canon
            .entry((c.class, c.canon.as_str()))
            .or_default()
            .push(i);
        for f in &c.fk_forms {
            by_fk.entry((c.class, f.as_str())).or_default().push(i);
        }
        for n in &c.nouns {
            by_noun
                .entry((c.class, n.as_str()))
                .or_default()
                .entry(c.canon.as_str())
                .or_default()
                .push(i);
        }
    }
    let mut out: Vec<((usize, u32), (usize, u32))> = Vec::new();
    let at = |i: usize| (list[i].table, list[i].col);
    // The same name, under the rules `join_candidate` applies: a
    // surrogate key's name is every table's own, so it only pairs
    // through identical values (never by name); a key-marked name pairs
    // every table that holds it (past `MAX_NAME_GROUP`, only the
    // tables it belongs to pair with the rest); any other name pairs
    // only with the table that owns it - one named for it, or the one
    // table that leads with it when it is a name of just two tables.
    for (&(_, name), group) in &by_canon {
        if is_surrogate_key_name(name) {
            continue;
        }
        let marked = has_key_marker(name);
        if marked && group.len() <= max_group {
            for x in 0..group.len() {
                for y in x + 1..group.len() {
                    out.push((at(group[x]), at(group[y])));
                }
            }
            continue;
        }
        if marked {
            // Too many tables hold it: only its owners pair with the rest.
            *skipped += 1;
        }
        let lead_owner: Option<&str> =
            if idx.name_tables.get(name).is_some_and(|ts| ts.len() == 2) || marked {
                match idx.lead_tables.get(name).map(Vec::as_slice) {
                    Some([t]) if !idx.owned_names.contains(name) => Some(t.as_str()),
                    _ => None,
                }
            } else {
                None
            };
        for &o in group.iter().filter(|&&g| {
            let t = list[g].table;
            owns_key(tables[t].2, name) || Some(tables[t].2) == lead_owner
        }) {
            for &g in group {
                out.push((at(o), at(g)));
            }
        }
    }
    // The same noun under different names (`customer`, `customer_id`).
    for names in by_noun.values() {
        if names.len() < 2 {
            continue;
        }
        let groups: Vec<&Vec<usize>> = names.values().collect();
        let total: usize = groups.iter().map(|g| g.len()).sum();
        if total > max_group {
            *skipped += 1;
            continue;
        }
        for x in 0..groups.len() {
            for y in x + 1..groups.len() {
                for &a in groups[x] {
                    for &b in groups[y] {
                        out.push((at(a), at(b)));
                    }
                }
            }
        }
    }
    // A bare key against the foreign keys named for its table.
    for c in &list {
        if !matches!(c.canon.as_str(), "id" | "uuid" | "guid" | "pk" | "key") {
            continue;
        }
        for form in table_stem_forms(tables[c.table].2) {
            if let Some(group) = by_fk.get(&(c.class, form.as_str())) {
                if group.len() > max_group {
                    continue;
                }
                for &g in group {
                    out.push(((c.table, c.col), at(g)));
                }
            }
        }
    }
    // A role-prefixed key: `manager_staff_id` ends with `staff_id`.
    for c in &list {
        let mut rest = c.canon.as_str();
        while let Some((_, tail)) = rest.split_once('_') {
            rest = tail;
            if !rest.contains('_') {
                break;
            }
            if let Some(group) = by_canon.get(&(c.class, rest))
                && group.len() <= max_group
            {
                for &g in group {
                    out.push(((c.table, c.col), at(g)));
                }
            }
        }
    }
    out
}

/// Adds every declared foreign key (a SQLite `REFERENCES` clause) as a
/// directed, extracted join: an edge already found between the same two
/// tables is upgraded in place, one the heuristics missed is added.
/// A key to a table outside the file, or to its own table, adds
/// nothing (the graph links tables, so a loop has nowhere to go).
fn add_declared_joins(
    tables: &[(usize, usize, &str, &Vec<ColumnProfile>)],
    pending: &mut Vec<PendingJoin>,
) {
    let mut by_file: HashMap<usize, Vec<usize>> = HashMap::new();
    for (ti, (_, fi, _, _)) in tables.iter().enumerate() {
        by_file.entry(*fi).or_default().push(ti);
    }
    // (referencing node, referenced node) -> declared evidence, in
    // table order.
    type Declared = ((usize, usize), String, Vec<String>, Vec<Rename>);
    let mut declared: Vec<Declared> = Vec::new();
    for (node, fi, tname, cols) in tables.iter() {
        for col in cols.iter() {
            for r in &col.references {
                let Some(&target) = by_file[fi]
                    .iter()
                    .find(|&&t| tables[t].2.eq_ignore_ascii_case(&r.table))
                else {
                    continue;
                };
                let tnode = tables[target].0;
                if tnode == *node {
                    continue;
                }
                let mut text = format!(
                    "declared foreign key: {tname}.{} → {}.{}",
                    col.name, tables[target].2, r.column
                );
                if !r.composite.is_empty() {
                    text.push_str(" (one column pair of a composite key)");
                }
                let key = canon_name(&r.column);
                let own = canon_name(&col.name);
                let renamed = (own != key).then(|| Rename {
                    a: (*node, own),
                    b: (tnode, key.clone()),
                    confidence: Conf::Extracted,
                    score: 1.0,
                    evidence: text.clone(),
                });
                match declared.iter_mut().find(|d| d.0 == (*node, tnode)) {
                    Some(d) => {
                        d.2.push(text);
                        d.3.extend(renamed);
                    }
                    None => declared.push((
                        (*node, tnode),
                        key,
                        vec![text],
                        renamed.into_iter().collect(),
                    )),
                }
            }
        }
    }
    for ((from, to), key, mut evidence, renames) in declared {
        if evidence.len() > 5 {
            let more = evidence.len() - 5;
            evidence.truncate(5);
            evidence.push(format!("+{more} more declared key columns"));
        }
        match pending
            .iter_mut()
            .find(|p| (p.from, p.to) == (from, to) || (p.from, p.to) == (to, from))
        {
            Some(p) => {
                let mut merged = evidence;
                merged.extend(p.evidence.iter().take(5).cloned());
                p.from = from;
                p.to = to;
                p.directed = true;
                p.key = key;
                p.relation = Relation::Joins;
                p.confidence = Conf::Extracted;
                p.score = 1.0;
                p.evidence = merged;
                p.renames.extend(renames);
            }
            None => pending.push(PendingJoin {
                from,
                to,
                directed: true,
                key,
                shared_key: String::new(),
                relation: Relation::Joins,
                confidence: Conf::Extracted,
                score: 1.0,
                evidence,
                renames,
            }),
        }
    }
}

/// When two tables both reference the same owner through the same key
/// (`orders.customer_id` and `invoices.customer_id`, both into
/// `customers`), the direct link between them is real, because the join
/// works. But it comes from the two references and is not a relationship
/// of its own. Counting it as one turns every star schema into a clique,
/// so it is relabelled `shares_key` (kept, weighted low, left out of
/// degree counts) and the hub keeps its spokes.
fn relabel_shared_keys(
    pending: &mut [PendingJoin],
    tables: &[(usize, usize, &str, &Vec<ColumnProfile>)],
) {
    // (owner node, key) -> referencing nodes. Ordered, so when two
    // owners both qualify the lower node is always the one named.
    let mut spokes: BTreeMap<(usize, String), BTreeSet<usize>> = BTreeMap::new();
    for p in pending.iter() {
        if p.directed && p.relation == Relation::Joins && !p.key.is_empty() {
            spokes
                .entry((p.to, p.key.clone()))
                .or_default()
                .insert(p.from);
        }
    }
    let name_of = |node: usize| -> &str {
        tables
            .iter()
            .find(|t| t.0 == node)
            .map(|t| t.2)
            .unwrap_or("")
    };
    let mut relabel: Vec<(usize, usize, String)> = Vec::new();
    for (idx, p) in pending.iter().enumerate() {
        if p.relation != Relation::Joins || p.shared_key.is_empty() {
            continue;
        }
        // A shared owner both ends point at, through this very key.
        for ((hub, key), members) in &spokes {
            if *key == p.shared_key && members.contains(&p.from) && members.contains(&p.to) {
                relabel.push((idx, *hub, key.clone()));
                break;
            }
        }
    }
    for (idx, hub, key) in relabel {
        let hub_name = name_of(hub).to_string();
        let p = &mut pending[idx];
        p.relation = Relation::SharesKey;
        p.directed = false;
        p.evidence.insert(
            0,
            format!("both tables reference {hub_name}.{key}, which owns the key"),
        );
    }
}

/// What a column's name says about what it can join, worked out once.
struct ColSig {
    canon: String,
    /// The noun the name stands for once a key suffix is dropped
    /// (`customers`, `customer_id` -> customer, customers, ...).
    nouns: Vec<String>,
    /// Nouns a table a foreign key names could be called: the stem of
    /// `customer_id`, and its last segment (`parent_user_id` -> user).
    fk_forms: Vec<String>,
    /// A bare surrogate key (`id`, `uuid`, ...).
    bare_id: bool,
    /// Names of the table this column could be the key of
    /// (`customer_id` -> customer, customers).
    owner_forms: Vec<String>,
    /// The join domain of the column's values; `None` for a flag, a
    /// small category, or anything with no single domain.
    base: Option<JoinBase>,
}

fn col_sig(c: &ColumnProfile) -> ColSig {
    let canon = canon_name(&c.name);
    let stem = strip_id_suffix(&canon);
    let mut fk_forms = Vec::new();
    if stem != canon {
        fk_forms.extend(singular_forms(stem));
        if let Some((_, entity)) = stem.rsplit_once('_') {
            fk_forms.extend(singular_forms(entity));
        }
    }
    let mut owner_forms: Vec<String> = Vec::new();
    for s in owner_stems(&canon) {
        for f in singular_forms(s) {
            if !owner_forms.contains(&f) {
                owner_forms.push(f);
            }
        }
    }
    let base = if matches!(c.ideal_type.as_str(), "enum / category" | "bool") {
        None
    } else {
        join_base(&c.ideal_type)
    };
    ColSig {
        base,
        nouns: singular_forms(stem),
        bare_id: matches!(canon.as_str(), "id" | "uuid" | "guid" | "pk" | "key"),
        fk_forms,
        owner_forms,
        canon,
    }
}

/// Every name a table could be called for what it holds, as singular
/// forms (`dim_customers` -> customers, customer).
fn table_stem_forms(name: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for stem in table_stems(name) {
        for f in singular_forms(&stem) {
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

/// Whether two columns' names could make them a join - the same name,
/// the same noun, a foreign key to the other's table, a role-prefixed
/// copy of a key, or two identifiers of one kind. Everything
/// `join_candidate` accepts passes (it also applies stricter rules of
/// its own); a pair that fails can only join by its values.
fn names_related(
    a: &ColSig,
    stems_a: &[String],
    ba: &JoinBase,
    b: &ColSig,
    stems_b: &[String],
    bb: &JoinBase,
    idx: &LinkIndex,
) -> bool {
    if a.canon.is_empty() || b.canon.is_empty() {
        return false;
    }
    let identifiers = ba == bb && ba.is_identifier_domain();
    if identifiers {
        return true;
    }
    if a.canon == b.canon {
        // The same name joins only as a key: a surrogate key's name is
        // every table's own, and any other name needs a key marker, a
        // table it belongs to, or to be one of just two (see
        // `join_candidate`).
        if is_surrogate_key_name(&a.canon) {
            return false;
        }
        return has_key_marker(&a.canon)
            || idx
                .name_tables
                .get(&a.canon)
                .is_some_and(|ts| ts.len() == 2)
            || a.owner_forms.iter().any(|f| stems_a.contains(f))
            || a.owner_forms.iter().any(|f| stems_b.contains(f));
    }
    if a.nouns.iter().any(|n| b.nouns.contains(n)) {
        return true;
    }
    if (a.bare_id && b.fk_forms.iter().any(|f| stems_a.contains(f)))
        || (b.bare_id && a.fk_forms.iter().any(|f| stems_b.contains(f)))
    {
        return true;
    }
    let role = |long: &str, short: &str| {
        long.len() > short.len()
            && long.ends_with(short)
            && long.as_bytes()[long.len() - short.len() - 1] == b'_'
            && short.contains('_')
            && has_key_marker(short)
    };
    role(&a.canon, &b.canon) || role(&b.canon, &a.canon)
}

/// One column pair's join: how it was found, how sure, which side (if
/// either) refers to the other, and the pair's canonical names.
struct ColumnJoin {
    conf: Conf,
    score: f64,
    evidence: String,
    /// `Some(true)`: the first column's table references the second's.
    referencing_a: Option<bool>,
    canon_a: String,
    canon_b: String,
}

/// One column pair's join, if the evidence supports it. The naming
/// signals `join_candidate` already weighs (same name, the
/// `users.id <- orders.user_id` pattern, a shared identifier domain)
/// are checked against how much the two columns' full value sets
/// actually overlap, from their sketches; string-like columns whose
/// values line up can also join with no naming signal at all. What
/// never joins: an empty column, a low-cardinality one (fewer than 5
/// distinct values - a role, a category), a pair where neither side
/// is key-like by its values (at least 90% distinct), a counter
/// running from 0 or 1, and an integer column with an ordinary name
/// (a count or a measurement overlaps others by coincidence).
fn column_join(
    (ta, ca, sig_a, stems_a): (&str, &ColumnProfile, &ColSig, &[String]),
    (tb, cb, sig_b, stems_b): (&str, &ColumnProfile, &ColSig, &[String]),
    value_only_ok: bool,
    idx: &LinkIndex,
) -> Option<ColumnJoin> {
    let (ba, bb) = (sig_a.base.as_ref()?, sig_b.base.as_ref()?);
    if !join_compatible(ba, bb) {
        return None;
    }
    let stats = |c: &ColumnProfile| {
        c.content
            .as_ref()
            .map(|x| (x.sketch_values, x.distinct_estimate()))
    };
    let (sa, sb) = (stats(ca), stats(cb));
    if matches!(sa, Some((0, _))) || matches!(sb, Some((0, _))) {
        return None;
    }
    let uniqueness = |s: Option<(u64, f64)>| s.map_or(0.0, |(n, d)| (d / n.max(1) as f64).min(1.0));
    let key_by_values = uniqueness(sa).max(uniqueness(sb)) >= 0.9;
    let distinct = |s: Option<(u64, f64)>, min: f64| s.is_some_and(|(_, d)| d >= min);
    let string_like = |b: &JoinBase| {
        matches!(
            b,
            JoinBase::PlainString
                | JoinBase::Uuid
                | JoinBase::Ulid
                | JoinBase::Email
                | JoinBase::OtherSemantic(_)
        )
    };
    // A join is either one the names suggest (checked, with the
    // values, below) or one only the values show: text columns whose
    // distinct values mostly line up.
    let related = names_related(sig_a, stems_a, ba, sig_b, stems_b, bb, idx);
    let by_values_only = value_only_ok
        && string_like(ba)
        && string_like(bb)
        && key_by_values
        && distinct(sa, 20.0)
        && distinct(sb, 20.0);
    if !related && !by_values_only {
        return None;
    }
    // Overlap is only a measurement when each side has two or more
    // distinct values: a column holding one value (a one-row table)
    // can neither confirm nor refute a join.
    let measurable = |c: &ColumnProfile| {
        c.content
            .as_ref()
            .is_some_and(|x| x.distinct_estimate() >= 2.0)
    };
    let measured = match (&ca.content, &cb.content) {
        (Some(x), Some(y)) if measurable(ca) && measurable(cb) => {
            let (xa, xb) = content_scan::containment_estimates(x, y);
            Some(xa.max(xb))
        }
        _ => None,
    };
    // Measured and nothing in common: no rule below keeps such a pair.
    if measured.is_some_and(|m| m <= 0.0) {
        return None;
    }
    let sequential = sequential_ints(ca) || sequential_ints(cb);
    let (canon_a, canon_b) = (&sig_a.canon, &sig_b.canon);
    let key_named = is_key_like_name(canon_a)
        || is_key_like_name(canon_b)
        || ba.is_identifier_domain()
        || bb.is_identifier_domain();
    let pair = format!("{ta}.{} ↔ {tb}.{}", ca.name, cb.name);
    let make = |conf: Conf, score: f64, evidence: String, referencing_a: Option<bool>| ColumnJoin {
        conf,
        score,
        evidence,
        referencing_a,
        canon_a: canon_a.clone(),
        canon_b: canon_b.clone(),
    };
    if let Some(rel) = related
        .then(|| join_candidate(ta, ca, tb, cb, false, idx))
        .flatten()
    {
        let orientation = rel.reference.as_ref().and_then(|r| {
            if ta == tb {
                None
            } else if r.referencing_table == ta {
                Some(true)
            } else if r.referencing_table == tb {
                Some(false)
            } else {
                None
            }
        });
        let fk = rel.reference.is_some();
        if matches!(ba, JoinBase::Date | JoinBase::Time) && !fk {
            return None;
        }
        if fk {
            return match measured {
                Some(m) if m > 0.0 => Some(make(
                    Conf::Extracted,
                    m,
                    format!("{pair}: foreign-key naming, {} of values shared", pct(m)),
                    orientation,
                )),
                // Measured, and nothing in common: the data disproves
                // the naming, so there is no join to report.
                Some(_) => None,
                None => Some(make(
                    Conf::Inferred,
                    0.7,
                    format!("{pair}: foreign-key naming"),
                    orientation,
                )),
            };
        }
        let naming = if canon_a == canon_b {
            "same name".to_string()
        } else if same_noun(strip_id_suffix(canon_a), strip_id_suffix(canon_b)) {
            "similar names".to_string()
        } else {
            format!("both {}", ba.label())
        };
        if let Some(m) = measured {
            let int_ok = !matches!(ba, JoinBase::Int) || key_named;
            if m >= 0.3
                && distinct(sa, 5.0)
                && distinct(sb, 5.0)
                && key_by_values
                && !sequential
                && int_ok
            {
                return Some(make(
                    Conf::Extracted,
                    m,
                    format!("{pair}: {naming}, {} of values shared", pct(m)),
                    orientation.or_else(|| contained_side(ca, cb)),
                ));
            }
            return None;
        }
        // No scan data at all (a dictionary input): a same-named
        // key-like column is a guess, labelled as one. (A column too
        // thin to measure doesn't get this: a name alone is not
        // evidence once the data was there to check.)
        if ca.content.is_none() && cb.content.is_none() && key_named && canon_a == canon_b {
            return Some(make(
                Conf::Inferred,
                0.6,
                format!("{pair}: same key-like name"),
                orientation,
            ));
        }
        return None;
    }
    let m = measured?;
    if m >= 0.6 && by_values_only {
        return Some(make(
            Conf::Extracted,
            m,
            format!("{pair}: {} of values shared (names differ)", pct(m)),
            contained_side(ca, cb),
        ));
    }
    None
}

/// Which of two columns' values sit inside the other's: the contained
/// side references the other when that other is unique (a key). `None`
/// when both directions hold, neither does, or the referenced side
/// isn't unique - the data never guesses a direction it can't see.
fn contained_side(ca: &ColumnProfile, cb: &ColumnProfile) -> Option<bool> {
    let (x, y) = (ca.content.as_ref()?, cb.content.as_ref()?);
    let (a_in_b, b_in_a) = content_scan::containment_estimates(x, y);
    let unique = |c: &ColumnContent| {
        c.sketch_values > 0 && c.distinct_estimate() / c.sketch_values as f64 >= 0.9
    };
    let (a_refs, b_refs) = (
        a_in_b >= 0.95 && unique(y) && x.distinct_estimate() >= 2.0,
        b_in_a >= 0.95 && unique(x) && y.distinct_estimate() >= 2.0,
    );
    match (a_refs, b_refs) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

// ---- Communities ----

/// Louvain modularity communities (Blondel et al. 2008), made
/// deterministic: nodes are visited in index order every pass, a node
/// only moves for a strictly better gain, and ties go to the lowest
/// community index. Returns each node's community.
/// Louvain communities. `resolution` scales how much the null model
/// counts against joining: 1.0 is standard modularity, lower finds
/// fewer, larger communities, higher finds more, smaller ones.
pub(crate) fn louvain(n: usize, edges: &[(usize, usize, f64)], resolution: f64) -> Vec<usize> {
    struct G {
        n: usize,
        adj: Vec<Vec<(usize, f64)>>,
        self_w: Vec<f64>,
    }
    fn from_edges(n: usize, edges: &[(usize, usize, f64)]) -> G {
        let mut maps: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); n];
        let mut self_w = vec![0.0; n];
        for &(a, c, w) in edges {
            if w <= 0.0 || !w.is_finite() {
                continue;
            }
            if a == c {
                self_w[a] += w;
            } else {
                *maps[a].entry(c).or_insert(0.0) += w;
                *maps[c].entry(a).or_insert(0.0) += w;
            }
        }
        G {
            n,
            adj: maps.into_iter().map(|m| m.into_iter().collect()).collect(),
            self_w,
        }
    }
    fn one_level(g: &G, resolution: f64) -> (Vec<usize>, bool) {
        let k: Vec<f64> = (0..g.n)
            .map(|i| g.adj[i].iter().map(|(_, w)| w).sum::<f64>() + 2.0 * g.self_w[i])
            .collect();
        let m2: f64 = k.iter().sum();
        let mut comm: Vec<usize> = (0..g.n).collect();
        if m2 <= 0.0 {
            return (comm, false);
        }
        let mut tot = k.clone();
        let mut neigh = vec![0.0f64; g.n];
        let mut touched: Vec<usize> = Vec::new();
        let mut improved = false;
        for _pass in 0..100 {
            let mut moves = 0;
            for i in 0..g.n {
                let ci = comm[i];
                for &(j, w) in &g.adj[i] {
                    let cj = comm[j];
                    if neigh[cj] == 0.0 {
                        touched.push(cj);
                    }
                    neigh[cj] += w;
                }
                tot[ci] -= k[i];
                let mut best = ci;
                let mut best_gain = neigh[ci] - resolution * tot[ci] * k[i] / m2;
                touched.sort_unstable();
                for &c in &touched {
                    let gain = neigh[c] - resolution * tot[c] * k[i] / m2;
                    if gain > best_gain + 1e-12 {
                        best = c;
                        best_gain = gain;
                    }
                }
                tot[best] += k[i];
                comm[i] = best;
                if best != ci {
                    moves += 1;
                }
                for &c in &touched {
                    neigh[c] = 0.0;
                }
                touched.clear();
            }
            if moves == 0 {
                break;
            }
            improved = true;
        }
        // Renumber by first appearance.
        let mut map: HashMap<usize, usize> = HashMap::new();
        let renum: Vec<usize> = comm
            .iter()
            .map(|c| {
                let next = map.len();
                *map.entry(*c).or_insert(next)
            })
            .collect();
        (renum, improved)
    }
    fn aggregate(g: &G, comm: &[usize], c: usize) -> G {
        let mut maps: Vec<BTreeMap<usize, f64>> = vec![BTreeMap::new(); c];
        let mut self_w = vec![0.0; c];
        for i in 0..g.n {
            self_w[comm[i]] += g.self_w[i];
            for &(j, w) in &g.adj[i] {
                let (a, b) = (comm[i], comm[j]);
                if a == b {
                    // Each internal edge is seen from both ends.
                    self_w[a] += w / 2.0;
                } else {
                    *maps[a].entry(b).or_insert(0.0) += w;
                }
            }
        }
        G {
            n: c,
            adj: maps.into_iter().map(|m| m.into_iter().collect()).collect(),
            self_w,
        }
    }
    let mut membership: Vec<usize> = (0..n).collect();
    let mut g = from_edges(n, edges);
    for _level in 0..32 {
        let (comm, improved) = one_level(&g, resolution);
        for m in membership.iter_mut() {
            *m = comm[*m];
        }
        let c = comm.iter().max().map_or(0, |m| m + 1);
        if !improved || c == g.n {
            break;
        }
        g = aggregate(&g, &comm, c);
    }
    membership
}

/// Communities numbered by size (largest first, ties by first member),
/// each labelled by the words its files share most - or, for a
/// community with no text, by its best-connected member.
fn communities_from(
    nodes: &mut [KgNode],
    membership: &[usize],
    doc_terms: &[Vec<(String, f64)>],
    file_node: &[usize],
    edges: &[KgEdge],
) -> Vec<Community> {
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (node, c) in membership.iter().enumerate() {
        groups.entry(*c).or_default().push(node);
    }
    let mut list: Vec<Vec<usize>> = groups.into_values().collect();
    list.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a[0].cmp(&b[0])));
    let mut terms_of_node: HashMap<usize, &Vec<(String, f64)>> = HashMap::new();
    for (fi, node) in file_node.iter().enumerate() {
        terms_of_node.insert(*node, &doc_terms[fi]);
    }
    let mut degree = vec![0usize; nodes.len()];
    for e in edges {
        if !e.relation.structural() && e.source != e.target {
            degree[e.source] += 1;
            degree[e.target] += 1;
        }
    }
    // How many communities each word turns up in: a word in most of
    // them says nothing about any one.
    let spread: HashMap<String, usize> = {
        let mut m: HashMap<String, usize> = HashMap::new();
        for members in &list {
            let mut words: HashSet<&str> = HashSet::new();
            for n in members {
                if let Some(terms) = terms_of_node.get(n) {
                    words.extend(terms.iter().take(20).map(|(t, _)| t.as_str()));
                }
            }
            for w in words {
                *m.entry(w.to_string()).or_insert(0) += 1;
            }
        }
        m
    };
    let n_communities = list.len();
    let mut out = Vec::with_capacity(list.len());
    for (id, members) in list.into_iter().enumerate() {
        for m in &members {
            nodes[*m].community = id;
        }
        let label = community_label(
            nodes,
            &members,
            &terms_of_node,
            &degree,
            &spread,
            n_communities,
        );
        out.push(Community { label, members });
    }
    out
}

fn community_label(
    nodes: &[KgNode],
    members: &[usize],
    terms_of_node: &HashMap<usize, &Vec<(String, f64)>>,
    degree: &[usize],
    spread: &HashMap<String, usize>,
    n_communities: usize,
) -> String {
    let mut sum: HashMap<&str, (f64, usize)> = HashMap::new();
    let mut docs = 0;
    for m in members {
        if let Some(terms) = terms_of_node.get(m)
            && !terms.is_empty()
        {
            docs += 1;
            for (t, w) in terms.iter().take(20) {
                let slot = sum.entry(t.as_str()).or_insert((0.0, 0));
                slot.0 += w;
                slot.1 += 1;
            }
        }
    }
    let min_docs = if docs >= 2 { 2 } else { 1 };
    // A word's weight here, discounted by how many communities share
    // it: what sets this group apart, not what the whole input says.
    let mut ranked: Vec<(&str, f64)> = sum
        .into_iter()
        .filter(|(_, (_, c))| *c >= min_docs)
        .map(|(t, (w, _))| {
            let in_communities = spread.get(t).copied().unwrap_or(1).max(1);
            (
                t,
                w * (1.0 + n_communities as f64 / in_communities as f64).ln(),
            )
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(b.0))
    });
    // With folder nodes, the folder holding the most files names the
    // group before its words do.
    let folder = members
        .iter()
        .filter(|m| nodes[**m].node_type == NodeType::Folder)
        .max_by(|a, b| {
            let files = |i: &usize| {
                nodes[*i]
                    .attrs
                    .get("files")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(0)
            };
            files(a).cmp(&files(b)).then_with(|| b.cmp(a))
        })
        .map(|m| nodes[*m].source_file.clone().unwrap_or_default());
    let words: Vec<&str> = ranked.iter().take(3).map(|(t, _)| *t).collect();
    if let Some(folder) = folder.filter(|f| !f.is_empty()) {
        let mut parts = vec![format!("{folder}/")];
        parts.extend(words.iter().take(2).map(|w| w.to_string()));
        return parts.join(" · ");
    }
    if !words.is_empty() {
        return words.join(" · ");
    }
    let hub = members
        .iter()
        .copied()
        .max_by(|a, b| degree[*a].cmp(&degree[*b]).then_with(|| b.cmp(a)))
        .expect("a community has members");
    if members.len() == 1 {
        nodes[hub].label.clone()
    } else {
        format!("{}-centered", nodes[hub].label)
    }
}

// ---- graph.json (networkx node-link shape, as graphify writes) ----

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

fn count_map<'a>(items: impl Iterator<Item = &'a str>) -> Vec<(String, usize)> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for i in items {
        *counts.entry(i).or_insert(0) += 1;
    }
    let mut v: Vec<(String, usize)> = counts
        .into_iter()
        .map(|(k, c)| (k.to_string(), c))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

fn counts_json(counts: &[(String, usize)]) -> JsonValue {
    let mut m = json_support::Map::with_capacity(counts.len());
    for (k, c) in counts {
        m.push_unique(k.clone(), JsonValue::from(*c));
    }
    JsonValue::Object(m)
}

/// A community's composition: file nodes by data type, then tables,
/// entities, and schemas.
fn composition(kg: &KnowledgeGraph, members: &[usize]) -> Vec<(String, usize)> {
    count_map(members.iter().map(|m| {
        let n = &kg.nodes[*m];
        match n.node_type {
            NodeType::File => n.file_type.as_str(),
            NodeType::Table => "table",
            NodeType::Entity => "entity",
            NodeType::Schema => "schema",
            NodeType::Folder => "folder",
            NodeType::Column => "column",
            NodeType::Person => "person",
        }
    }))
}

/// The shape of `graph.json`, bumped when a field changes meaning or
/// goes away (adding one does not). Version 1 is the shape written
/// before the field existed, so a file with none reads as 1.
pub(crate) const GRAPH_JSON_VERSION: u64 = 1;

/// The JSON Schema (draft-07) `graph.json` follows.
pub(crate) const GRAPH_JSON_SCHEMA: &str = include_str!("graph.schema.json");

/// The `graph` object at the top of `graph.json`: counts and communities.
fn graph_header_json(kg: &KnowledgeGraph) -> json_support::Map {
    let mut graph = json_support::Map::new();
    graph.insert(
        "generator".to_string(),
        JsonValue::from(format!("sniff-rs {}", env!("CARGO_PKG_VERSION"))),
    );
    graph.insert("version".to_string(), JsonValue::from(GRAPH_JSON_VERSION));
    graph.insert("input".to_string(), JsonValue::from(kg.input.clone()));
    let files: Vec<&KgNode> = kg
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::File)
        .collect();
    graph.insert("files".to_string(), JsonValue::from(files.len()));
    graph.insert(
        "file_types".to_string(),
        counts_json(&count_map(files.iter().map(|n| n.file_type.as_str()))),
    );
    graph.insert(
        "relations".to_string(),
        counts_json(&count_map(kg.edges.iter().map(|e| e.relation.as_str()))),
    );
    graph.insert(
        "unresolved_references".to_string(),
        JsonValue::from(kg.unresolved_references),
    );
    graph.insert(
        "communities".to_string(),
        JsonValue::Array(
            kg.communities
                .iter()
                .enumerate()
                .map(|(id, c)| {
                    let mut m = json_support::Map::new();
                    m.insert("id".to_string(), JsonValue::from(id));
                    m.insert("label".to_string(), JsonValue::from(c.label.clone()));
                    m.insert("size".to_string(), JsonValue::from(c.members.len()));
                    m.insert(
                        "composition".to_string(),
                        counts_json(&composition(kg, &c.members)),
                    );
                    JsonValue::Object(m)
                })
                .collect(),
        ),
    );
    graph
}

fn node_to_json(n: &KgNode) -> JsonValue {
    let mut m = json_support::Map::with_capacity(6 + n.attrs.len());
    m.insert("id".to_string(), JsonValue::from(n.id.clone()));
    m.insert("label".to_string(), JsonValue::from(n.label.clone()));
    m.insert("type".to_string(), JsonValue::from(n.node_type.as_str()));
    m.insert(
        "file_type".to_string(),
        JsonValue::from(n.file_type.clone()),
    );
    if let Some(s) = &n.source_file {
        m.insert("source_file".to_string(), JsonValue::from(s.clone()));
    }
    m.insert("community".to_string(), JsonValue::from(n.community));
    for (k, v) in n.attrs.iter() {
        m.insert(k.clone(), v.clone());
    }
    JsonValue::Object(m)
}

fn link_to_json(kg: &KnowledgeGraph, e: &KgEdge) -> JsonValue {
    let mut m = json_support::Map::with_capacity(7);
    m.insert(
        "source".to_string(),
        JsonValue::from(kg.nodes[e.source].id.clone()),
    );
    m.insert(
        "target".to_string(),
        JsonValue::from(kg.nodes[e.target].id.clone()),
    );
    m.insert("relation".to_string(), JsonValue::from(e.relation.as_str()));
    m.insert(
        "confidence".to_string(),
        JsonValue::from(e.confidence.as_str()),
    );
    m.insert(
        "confidence_score".to_string(),
        JsonValue::from(round3(e.score)),
    );
    m.insert("weight".to_string(), JsonValue::from(round3(e.weight)));
    m.insert(
        "evidence".to_string(),
        JsonValue::Array(e.evidence.iter().cloned().map(JsonValue::from).collect()),
    );
    if e.directed {
        m.insert("directed".to_string(), JsonValue::from(true));
    }
    if e.provenance != Provenance::Extracted {
        m.insert(
            "provenance".to_string(),
            JsonValue::from(e.provenance.as_str()),
        );
    }
    if let Some(by) = &e.by {
        m.insert("by".to_string(), JsonValue::from(by.clone()));
    }
    if let Some(label) = &e.label {
        m.insert("label".to_string(), JsonValue::from(label.clone()));
    }
    JsonValue::Object(m)
}

pub(crate) fn to_json(kg: &KnowledgeGraph) -> JsonValue {
    let nodes: Vec<JsonValue> = kg.nodes.iter().map(node_to_json).collect();
    let links: Vec<JsonValue> = kg.edges.iter().map(|e| link_to_json(kg, e)).collect();
    let mut doc = json_support::Map::with_capacity(5);
    doc.insert("directed".to_string(), JsonValue::from(false));
    doc.insert("multigraph".to_string(), JsonValue::from(true));
    doc.insert(
        "graph".to_string(),
        JsonValue::Object(graph_header_json(kg)),
    );
    doc.insert("nodes".to_string(), JsonValue::Array(nodes));
    doc.insert("links".to_string(), JsonValue::Array(links));
    JsonValue::Object(doc)
}

/// Writes exactly the text `to_pretty_string(&to_json(kg))` gives, one node
/// or link at a time, so a graph of a million links never exists as a
/// value tree. No trailing newline.
pub(crate) fn write_graph_json(
    kg: &KnowledgeGraph,
    w: &mut dyn std::io::Write,
) -> std::io::Result<()> {
    const FLUSH_AT: usize = 1 << 16;
    let mut buf = String::with_capacity(FLUSH_AT * 2);
    buf.push_str("{\n  \"directed\": false,\n  \"multigraph\": true,\n  \"graph\": ");
    json_support::write_pretty_at(&mut buf, &JsonValue::Object(graph_header_json(kg)), 2);
    for (name, count) in [("nodes", kg.nodes.len()), ("links", kg.edges.len())] {
        buf.push_str(",\n  \"");
        buf.push_str(name);
        buf.push_str("\": ");
        if count == 0 {
            buf.push_str("[]");
            continue;
        }
        buf.push('[');
        for i in 0..count {
            buf.push_str(if i == 0 { "\n    " } else { ",\n    " });
            let v = if name == "nodes" {
                node_to_json(&kg.nodes[i])
            } else {
                link_to_json(kg, &kg.edges[i])
            };
            json_support::write_pretty_at(&mut buf, &v, 4);
            if buf.len() >= FLUSH_AT {
                w.write_all(buf.as_bytes())?;
                buf.clear();
            }
        }
        buf.push_str("\n  ]");
    }
    buf.push_str("\n}");
    w.write_all(buf.as_bytes())
}

/// Whether a file looks like a `graph.json` this tool wrote: a
/// node-link document (`"directed"` and `"links"` near its start) whose
/// generator is sniff-rs.
pub(crate) fn looks_like_graph_json(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut head = vec![0u8; 4096];
    let n = f.read(&mut head).unwrap_or(0);
    let head = String::from_utf8_lossy(&head[..n]);
    head.trim_start().starts_with('{')
        && head.contains("\"directed\"")
        && head.contains("\"generator\": \"sniff-rs")
}

/// Read a `graph.json` back (for `explain`/`path`/`rank`).
/// Reads the `graph` object of a `graph.json`: the input name, the
/// unresolved-reference count, the community labels, and the version
/// check.
fn read_graph_header(
    path: &Path,
    g: JsonValue,
    input: &mut String,
    unresolved: &mut usize,
    labels: &mut Vec<String>,
) -> Result<()> {
    let JsonValue::Object(g) = g else {
        return Ok(());
    };
    for (gk, gv) in g {
        match (gk.as_str(), gv) {
            ("version", n) => {
                let v = n.as_u64().unwrap_or(0);
                if v > GRAPH_JSON_VERSION {
                    bail!(
                        "{path:?} is graph.json version {v}, written by a newer sniff-rs; this one reads up to version {GRAPH_JSON_VERSION}"
                    );
                }
            }
            ("input", JsonValue::String(s)) => *input = s,
            ("unresolved_references", n) => {
                *unresolved = n.as_u64().unwrap_or(0) as usize;
            }
            ("communities", JsonValue::Array(cs)) => {
                for c in cs {
                    labels.push(
                        c.get("label")
                            .and_then(|l| l.as_str())
                            .unwrap_or("")
                            .to_string(),
                    );
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// One node of a `graph.json`.
fn node_from_json(path: &Path, v: JsonValue) -> Result<KgNode> {
    let JsonValue::Object(obj) = v else {
        bail!("{path:?}: a node isn't a JSON object");
    };
    let mut id = None;
    let mut label = String::new();
    let mut node_type = NodeType::File;
    let mut file_type = String::new();
    let mut source_file = None;
    let mut community = 0usize;
    let mut attrs = json_support::Map::new();
    for (k, v) in obj {
        match k.as_str() {
            "id" => id = v.as_str().map(str::to_string),
            "label" => label = v.as_str().unwrap_or("").to_string(),
            "type" => {
                node_type = v
                    .as_str()
                    .and_then(NodeType::parse)
                    .unwrap_or(NodeType::File)
            }
            "file_type" => file_type = v.as_str().unwrap_or("").to_string(),
            "source_file" => source_file = v.as_str().map(str::to_string),
            "community" => community = v.as_u64().unwrap_or(0) as usize,
            _ => {
                attrs.insert(k, v);
            }
        }
    }
    let id = id.ok_or_else(|| anyhow!("{path:?}: a node has no \"id\""))?;
    Ok(KgNode {
        id,
        label,
        node_type,
        file_type,
        source_file,
        attrs,
        community,
    })
}

/// One link of a `graph.json`; both ends must name a node already read.
fn edge_from_json(path: &Path, v: &JsonValue, index: &HashMap<String, usize>) -> Result<KgEdge> {
    let node_of = |key: &str| -> Result<usize> {
        let id = v
            .get(key)
            .and_then(|s| s.as_str())
            .ok_or_else(|| anyhow!("{path:?}: a link has no {key:?}"))?;
        index
            .get(id)
            .copied()
            .ok_or_else(|| anyhow!("{path:?}: a link names unknown node {id:?}"))
    };
    let source = node_of("source")?;
    let target = node_of("target")?;
    let relation = v
        .get("relation")
        .and_then(|s| s.as_str())
        .and_then(Relation::parse)
        .unwrap_or(Relation::Mentions);
    let confidence = v
        .get("confidence")
        .and_then(|s| s.as_str())
        .and_then(Conf::parse)
        .unwrap_or(Conf::Inferred);
    let score = v
        .get("confidence_score")
        .and_then(|s| s.as_f64())
        .unwrap_or(0.0);
    let weight = v.get("weight").and_then(|s| s.as_f64()).unwrap_or(1.0);
    let evidence = v
        .get("evidence")
        .and_then(|e| e.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let directed = v
        .get("directed")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let provenance = v
        .get("provenance")
        .and_then(JsonValue::as_str)
        .and_then(Provenance::parse)
        .unwrap_or(Provenance::Extracted);
    let by = v.get("by").and_then(JsonValue::as_str).map(str::to_string);
    let label = v
        .get("label")
        .and_then(JsonValue::as_str)
        .map(str::to_string);
    Ok(KgEdge {
        source,
        target,
        relation,
        confidence,
        score,
        weight,
        evidence,
        directed,
        provenance,
        by,
        label,
    })
}

pub(crate) fn from_json(path: &Path) -> Result<KnowledgeGraph> {
    use json_support::MemberMode;
    // The file is read in two passes that walk past what they don't
    // need, so a graph of a million links is never one value tree. Pass
    // one takes the header and the nodes; pass two takes the links,
    // which need the node index.
    let open = || fs::File::open(path).with_context(|| format!("failed to read {path:?}"));
    let mut input = String::new();
    let mut labels: Vec<String> = Vec::new();
    let mut unresolved = 0;
    let mut nodes: Vec<KgNode> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut first_error: Option<Error> = None;
    let streamed = json_support::stream_object_members(
        open()?,
        |k| match k {
            "graph" => MemberMode::Whole,
            "nodes" => MemberMode::Elements,
            _ => MemberMode::Skip,
        },
        |k, v| {
            let step = if k == "graph" {
                read_graph_header(path, v, &mut input, &mut unresolved, &mut labels)
            } else {
                node_from_json(path, v).map(|node| {
                    index.insert(node.id.clone(), nodes.len());
                    nodes.push(node);
                })
            };
            step.map_err(|e| {
                let message = e.to_string();
                first_error = Some(e);
                json_support::ParseError::custom(message)
            })
        },
    );
    if let Some(e) = first_error.take() {
        return Err(e);
    }
    streamed.with_context(|| format!("{path:?} is not valid JSON"))?;

    let mut edges: Vec<KgEdge> = Vec::new();
    let streamed = json_support::stream_object_members(
        open()?,
        |k| {
            if k == "links" {
                MemberMode::Elements
            } else {
                MemberMode::Skip
            }
        },
        |_, v| {
            edge_from_json(path, &v, &index)
                .map(|edge| edges.push(edge))
                .map_err(|e| {
                    let message = e.to_string();
                    first_error = Some(e);
                    json_support::ParseError::custom(message)
                })
        },
    );
    if let Some(e) = first_error.take() {
        return Err(e);
    }
    streamed.with_context(|| format!("{path:?} is not valid JSON"))?;
    let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (i, n) in nodes.iter().enumerate() {
        members.entry(n.community).or_default().push(i);
    }
    let count = members
        .keys()
        .next_back()
        .map_or(0, |m| m + 1)
        .max(labels.len());
    let communities = (0..count)
        .map(|id| Community {
            label: labels.get(id).cloned().unwrap_or_default(),
            members: members.remove(&id).unwrap_or_default(),
        })
        .collect();
    Ok(KnowledgeGraph {
        input,
        nodes,
        edges,
        communities,
        unresolved_references: unresolved,
        unlinked: Vec::new(),
    })
}

// ---- Links from outside: external, manual, rejected, aliased ----
//
// The graph this tool reads out of files is not the whole picture: an
// agent (or a person) knows things the files do not say. This is how
// that knowledge gets in without a model inside the tool. A link
// handed in through `--links`, `graph merge`, or a `[[link]]` in the
// config file lands in the same graph as the extracted ones (so the
// communities see it) and says where it came from (`provenance`,
// `by`). A `[[reject]]` removes an extracted link someone has looked at
// and ruled out; an `[[alias]]` says two identifiers are one; an
// `[ignore]` entity is never linked.

pub(crate) struct ExtNode {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) node_type: NodeType,
    pub(crate) kind: String,
}

pub(crate) struct ExtLink {
    pub(crate) source: String,
    pub(crate) target: String,
    pub(crate) relation: Relation,
    pub(crate) label: Option<String>,
    pub(crate) confidence: Conf,
    pub(crate) score: f64,
    pub(crate) weight: f64,
    pub(crate) evidence: Vec<String>,
    pub(crate) by: Option<String>,
    pub(crate) provenance: Provenance,
    pub(crate) directed: bool,
}

pub(crate) struct RejectRule {
    pub(crate) source: Option<String>,
    pub(crate) target: Option<String>,
    pub(crate) relation: Option<Relation>,
}

#[derive(Default)]
pub(crate) struct Overrides {
    pub(crate) nodes: Vec<ExtNode>,
    pub(crate) links: Vec<ExtLink>,
    pub(crate) rejects: Vec<RejectRule>,
    /// (from entity id, to entity id), both lowercase `kind:value`.
    pub(crate) aliases: Vec<(String, String)>,
    /// Lowercase globs over an entity id.
    pub(crate) ignore: Vec<String>,
}

impl Overrides {
    pub(crate) fn alias_of(&self, id: &str) -> Option<&str> {
        self.aliases
            .iter()
            .find(|(from, _)| from == id)
            .map(|(_, to)| to.as_str())
    }

    pub(crate) fn ignores(&self, id: &str) -> bool {
        self.ignore.iter().any(|g| glob_match(g, id))
    }
}

fn string_field<'a>(v: &'a JsonValue, key: &str) -> Option<&'a str> {
    v.get(key).and_then(JsonValue::as_str)
}

/// Links and nodes from a JSON document: `{"nodes": [...], "links":
/// [...]}` or a bare array of links. `provenance` and `default_by` say
/// where they come from; `origin` names the file for error messages.
pub(crate) fn parse_links(
    doc: &JsonValue,
    provenance: Provenance,
    default_by: Option<&str>,
    origin: &str,
) -> Result<(Vec<ExtNode>, Vec<ExtLink>)> {
    let (nodes_json, links_json): (&[JsonValue], &[JsonValue]) = match doc {
        JsonValue::Array(a) => (&[], a),
        JsonValue::Object(_) => (
            doc.get("nodes")
                .and_then(JsonValue::as_array)
                .map_or(&[][..], |v| v),
            doc.get("links")
                .and_then(JsonValue::as_array)
                .map_or(&[][..], |v| v),
        ),
        _ => bail!("{origin}: expected an object with \"links\" (or an array of links)"),
    };
    let mut nodes = Vec::new();
    for (i, n) in nodes_json.iter().enumerate() {
        let at = format!("{origin}: node {}", i + 1);
        let id = string_field(n, "id").ok_or_else(|| anyhow!("{at} has no \"id\""))?;
        let node_type = match string_field(n, "type") {
            None => NodeType::Entity,
            Some(t) => NodeType::parse(t).ok_or_else(|| {
                anyhow!("{at}: unknown type {t:?} (file, table, entity, schema, folder)")
            })?,
        };
        let kind = string_field(n, "kind")
            .map(str::to_string)
            .or_else(|| id.split_once(':').map(|(k, _)| k.to_string()))
            .unwrap_or_else(|| "concept".to_string());
        nodes.push(ExtNode {
            id: id.to_string(),
            label: string_field(n, "label")
                .map(str::to_string)
                .unwrap_or_else(|| id.split_once(':').map_or(id, |(_, v)| v).to_string()),
            node_type,
            kind,
        });
    }
    let mut links = Vec::new();
    for (i, l) in links_json.iter().enumerate() {
        let at = format!("{origin}: link {}", i + 1);
        let source = string_field(l, "source").ok_or_else(|| anyhow!("{at} has no \"source\""))?;
        let target = string_field(l, "target").ok_or_else(|| anyhow!("{at} has no \"target\""))?;
        let name = string_field(l, "relation").unwrap_or("related_to");
        let (relation, label) = match Relation::parse(name) {
            Some(r) => (r, string_field(l, "label").map(str::to_string)),
            None => (
                Relation::RelatedTo,
                Some(string_field(l, "label").unwrap_or(name).to_string()),
            ),
        };
        let confidence = match string_field(l, "confidence") {
            None => {
                if provenance == Provenance::Manual {
                    Conf::Extracted
                } else {
                    Conf::Inferred
                }
            }
            Some(c) => Conf::parse(c).ok_or_else(|| {
                anyhow!("{at}: confidence {c:?} is not EXTRACTED, INFERRED or AMBIGUOUS")
            })?,
        };
        let number = |key: &str| -> Result<Option<f64>> {
            match l.get(key) {
                None => Ok(None),
                Some(v) => v
                    .as_f64()
                    .filter(|x| x.is_finite())
                    .map(Some)
                    .ok_or_else(|| anyhow!("{at}: {key:?} must be a number")),
            }
        };
        let score = number("confidence_score")?
            .or(number("score")?)
            .unwrap_or(match confidence {
                Conf::Extracted => 1.0,
                Conf::Inferred => 0.5,
                Conf::Ambiguous => 0.25,
            })
            .clamp(0.0, 1.0);
        let weight = number("weight")?.unwrap_or(1.0).clamp(0.05, 10.0);
        let evidence = match l.get("evidence") {
            None => Vec::new(),
            Some(JsonValue::String(s)) => vec![s.clone()],
            Some(JsonValue::Array(a)) => a
                .iter()
                .filter_map(|e| e.as_str().map(str::to_string))
                .collect(),
            Some(_) => bail!("{at}: \"evidence\" must be a string or an array of strings"),
        };
        links.push(ExtLink {
            source: source.to_string(),
            target: target.to_string(),
            relation,
            label,
            confidence,
            score,
            weight,
            evidence,
            by: string_field(l, "by").or(default_by).map(str::to_string),
            provenance,
            directed: l
                .get("directed")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
        });
    }
    Ok((nodes, links))
}

/// What `apply_overrides` did.
#[derive(Default, Debug, PartialEq)]
pub(crate) struct OverrideSummary {
    pub(crate) rejected: usize,
    pub(crate) nodes_added: usize,
    pub(crate) links_added: usize,
    pub(crate) links_merged: usize,
}

/// An entity id is `kind:value` with a plain kind word.
fn entity_form(spec: &str) -> Option<(&str, &str)> {
    let (kind, value) = spec.split_once(':')?;
    let plain = !kind.is_empty()
        && kind
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    (plain && !value.is_empty()).then_some((kind, value))
}

/// The node a link endpoint names: an id, `./`-prefixed or not, a
/// unique label, or a unique file name. `None` when it names nothing.
fn find_endpoint(nodes: &[KgNode], index: &HashMap<String, usize>, spec: &str) -> Option<usize> {
    let spec = spec.trim();
    let plain = spec.strip_prefix("./").unwrap_or(spec);
    if let Some(&i) = index.get(plain) {
        return Some(i);
    }
    let by = |pred: &dyn Fn(&KgNode) -> bool| {
        let mut hits = nodes.iter().enumerate().filter(|(_, n)| pred(n));
        match (hits.next(), hits.next()) {
            (Some((i, _)), None) => Some(i),
            _ => None,
        }
    };
    by(&|n: &KgNode| n.label == plain && n.node_type != NodeType::Entity)
        .or_else(|| by(&|n: &KgNode| n.id.rsplit('/').next() == Some(plain)))
}

/// Applies the rejects, then adds the nodes and links. An endpoint of
/// the form `kind:value` that names no node becomes an entity node; any
/// other unknown endpoint is an error naming it.
pub(crate) fn apply_overrides(
    nodes: &mut Vec<KgNode>,
    edges: &mut Vec<KgEdge>,
    ov: &Overrides,
) -> Result<OverrideSummary> {
    let mut summary = OverrideSummary::default();
    if !ov.rejects.is_empty() {
        let before = edges.len();
        let ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        edges.retain(|e| {
            !ov.rejects.iter().any(|r| {
                let rel_ok = r.relation.is_none_or(|x| x == e.relation);
                let (a, b) = (&ids[e.source], &ids[e.target]);
                let side = |pat: &Option<String>, id: &str| {
                    pat.as_deref().is_none_or(|p| glob_match(p, id))
                };
                rel_ok
                    && ((side(&r.source, a) && side(&r.target, b))
                        || (side(&r.source, b) && side(&r.target, a)))
            })
        });
        summary.rejected = before - edges.len();
    }
    let mut index: HashMap<String, usize> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.clone(), i))
        .collect();
    for n in &ov.nodes {
        if index.contains_key(&n.id) {
            continue;
        }
        let mut attrs = json_support::Map::new();
        attrs.insert("external".to_string(), JsonValue::from(true));
        if n.node_type == NodeType::Entity {
            attrs.insert("entity_kind".to_string(), JsonValue::from(n.kind.clone()));
        }
        index.insert(n.id.clone(), nodes.len());
        nodes.push(KgNode {
            id: n.id.clone(),
            label: n.label.clone(),
            node_type: n.node_type,
            file_type: n.kind.clone(),
            source_file: None,
            attrs,
            community: 0,
        });
        summary.nodes_added += 1;
    }
    let mut unknown: Vec<String> = Vec::new();
    let mut resolved: Vec<(usize, usize, &ExtLink)> = Vec::new();
    for l in &ov.links {
        let mut ends = [0usize; 2];
        let mut ok = true;
        for (slot, spec) in [&l.source, &l.target].into_iter().enumerate() {
            match find_endpoint(nodes, &index, spec) {
                Some(i) => ends[slot] = i,
                None => match entity_form(spec.trim()) {
                    Some((kind, value)) => {
                        let id = spec.trim().to_string();
                        let mut attrs = json_support::Map::new();
                        attrs.insert("external".to_string(), JsonValue::from(true));
                        attrs.insert("entity_kind".to_string(), JsonValue::from(kind));
                        index.insert(id.clone(), nodes.len());
                        ends[slot] = nodes.len();
                        nodes.push(KgNode {
                            id,
                            label: value.to_string(),
                            node_type: NodeType::Entity,
                            file_type: kind.to_string(),
                            source_file: None,
                            attrs,
                            community: 0,
                        });
                        summary.nodes_added += 1;
                    }
                    None => {
                        ok = false;
                        if !unknown.contains(spec) {
                            unknown.push(spec.clone());
                        }
                    }
                },
            }
        }
        if ok {
            resolved.push((ends[0], ends[1], l));
        }
    }
    if !unknown.is_empty() {
        let shown: Vec<String> = unknown.iter().take(10).map(|u| format!("{u:?}")).collect();
        bail!(
            "{} link endpoint(s) match no node: {}{} (name a node by its relative path, file#table, or kind:value)",
            unknown.len(),
            shown.join(", "),
            if unknown.len() > 10 { ", ..." } else { "" }
        );
    }
    for (s, t, l) in resolved {
        if s == t {
            continue;
        }
        let mut evidence: Vec<String> = Vec::new();
        match (&l.by, l.provenance) {
            (Some(by), _) => evidence.push(format!("asserted by {by}")),
            (None, Provenance::Manual) => evidence.push("asserted in the config file".to_string()),
            (None, _) => evidence.push("asserted from outside".to_string()),
        }
        if let (Relation::RelatedTo, Some(label)) = (l.relation, &l.label) {
            evidence.push(format!("relation: {label}"));
        }
        evidence.extend(l.evidence.iter().cloned());
        let same = |e: &KgEdge| {
            e.relation == l.relation
                && e.label == l.label
                && ((e.source == s && e.target == t) || (e.source == t && e.target == s))
        };
        if let Some(e) = edges.iter_mut().find(|e| same(e)) {
            e.confidence = e.confidence.min(l.confidence);
            e.score = e.score.max(l.score);
            e.weight = e.weight.max(l.weight);
            for line in evidence {
                if !e.evidence.contains(&line) {
                    e.evidence.push(line);
                }
            }
            summary.links_merged += 1;
        } else {
            edges.push(KgEdge {
                source: s,
                target: t,
                relation: l.relation,
                confidence: l.confidence,
                score: l.score,
                weight: l.weight,
                evidence,
                directed: l.directed,
                provenance: l.provenance,
                by: l.by.clone(),
                label: l.label.clone(),
            });
            summary.links_added += 1;
        }
    }
    Ok(summary)
}

// ---- Merging graphs ----

/// Reclusters a graph whose nodes and links have changed (graphs merged,
/// links added): Louvain over every link, the communities relabelled,
/// and every node's degree counted again. The words that label a
/// community come from each file node's `top_terms`.
pub(crate) fn recluster(kg: &mut KnowledgeGraph, resolution: f64) {
    let file_node: Vec<usize> = kg
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.node_type == NodeType::File)
        .map(|(i, _)| i)
        .collect();
    let doc_terms: Vec<Vec<(String, f64)>> = file_node
        .iter()
        .map(|&i| {
            let terms: Vec<String> = kg.nodes[i]
                .attrs
                .get("top_terms")
                .and_then(JsonValue::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let n = terms.len().max(1) as f64;
            terms
                .into_iter()
                .enumerate()
                .map(|(k, t)| (t, 1.0 - k as f64 / n))
                .collect()
        })
        .collect();
    let membership = louvain(
        kg.nodes.len(),
        &kg.edges
            .iter()
            .map(|e| (e.source, e.target, e.weight))
            .collect::<Vec<_>>(),
        resolution,
    );
    kg.communities = communities_from(
        &mut kg.nodes,
        &membership,
        &doc_terms,
        &file_node,
        &kg.edges,
    );
    let degrees = kg.degrees();
    for (node, d) in kg.nodes.iter_mut().zip(degrees) {
        node.attrs.insert("degree".to_string(), JsonValue::from(d));
    }
}

/// One graph from several: nodes by id (the first graph's version of a
/// node wins), links by their two ends, relation and label. A link in
/// more than one graph keeps the strongest confidence, the highest score
/// and weight, every line of evidence, and the most trusted provenance
/// (this tool's own reading, then a person's, then an outside one). The
/// result still needs `recluster`.
pub(crate) fn merge_graphs(graphs: Vec<KnowledgeGraph>) -> KnowledgeGraph {
    let mut nodes: Vec<KgNode> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<KgEdge> = Vec::new();
    let mut edge_index: HashMap<(usize, usize, Relation, Option<String>), usize> = HashMap::new();
    let mut inputs: Vec<String> = Vec::new();
    let mut unresolved = 0;
    let trust = |p: Provenance| match p {
        Provenance::Extracted => 0,
        Provenance::Manual => 1,
        Provenance::External => 2,
    };
    for g in graphs {
        if !g.input.is_empty() && !inputs.contains(&g.input) {
            inputs.push(g.input.clone());
        }
        unresolved += g.unresolved_references;
        let mut map: Vec<usize> = Vec::with_capacity(g.nodes.len());
        for n in g.nodes {
            let i = *index.entry(n.id.clone()).or_insert_with(|| {
                nodes.push(n);
                nodes.len() - 1
            });
            map.push(i);
        }
        for e in g.edges {
            let (s, t) = (map[e.source], map[e.target]);
            let (lo, hi) = if e.directed || s <= t { (s, t) } else { (t, s) };
            let key = (lo, hi, e.relation, e.label.clone());
            match edge_index.get(&key) {
                Some(&at) => {
                    let m = &mut edges[at];
                    m.confidence = m.confidence.min(e.confidence);
                    m.score = m.score.max(e.score);
                    m.weight = m.weight.max(e.weight);
                    for line in e.evidence {
                        if !m.evidence.contains(&line) {
                            m.evidence.push(line);
                        }
                    }
                    if trust(e.provenance) < trust(m.provenance) {
                        m.provenance = e.provenance;
                        m.by = e.by.clone().or(m.by.take());
                    }
                    m.directed |= e.directed;
                }
                None => {
                    edge_index.insert(key, edges.len());
                    // Written the way the first graph had it.
                    edges.push(KgEdge {
                        source: s,
                        target: t,
                        ..e
                    });
                }
            }
        }
    }
    KnowledgeGraph {
        input: inputs.join(" + "),
        nodes,
        edges,
        communities: Vec::new(),
        unresolved_references: unresolved,
        unlinked: Vec::new(),
    }
}

// ---- The config file (.sniff-rs.toml / .sniff-rs.json) ----

/// A project's settings for `sniff-rs graph` and the queries that read
/// a directory: kept in the folder being graphed, so every run (and
/// everyone) reads it the same way. The keys, in TOML (`.sniff-rs.json`
/// has the same shape as JSON):
///
/// ```toml
/// [graph]                      # the same as the flags; a flag wins
/// include = ["**/*.csv"]
/// exclude = ["tmp/**"]
/// folders = true
/// resolution = 1.0
/// samples = 3
/// jobs = 4
///
/// [[identifier]]               # an identifier this project has
/// name = "ticket"
/// pattern = '\b[A-Z]{2,5}-[0-9]{1,6}\b'
/// normalize = "upper"          # none (default), lower or upper
///
/// [[link]]                     # a link someone knows is there
/// source = "docs/design.md"
/// target = "src/main.rs"
/// relation = "references"      # any name; unknown ones are related_to
/// evidence = "the design doc describes this file"
///
/// [[reject]]                   # an extracted link ruled out
/// source = "a.csv"             # globs over node ids; either may be left out
/// target = "b.csv"
/// relation = "joins"           # optional
///
/// [[alias]]                    # two identifiers that are one
/// from = "email:j.smith@acme.com"
/// to = "email:jane.smith@acme.com"
///
/// [ignore]
/// entities = ["email:noreply@*", "domain:example.com"]
/// ```
///
/// A key this does not know is an error, so a typo is not silently a
/// setting that does nothing.
pub(crate) mod config {
    use super::*;

    pub(crate) const CONFIG_NAMES: [&str; 2] = [".sniff-rs.toml", ".sniff-rs.json"];

    pub(crate) struct IdentifierRule {
        pub(crate) name: String,
        pub(crate) pattern: String,
        pub(crate) normalize: Normalize,
    }

    #[derive(Default)]
    pub(crate) struct GraphConfig {
        pub(crate) include: Vec<String>,
        pub(crate) exclude: Vec<String>,
        pub(crate) folders: Option<bool>,
        pub(crate) columns: Option<bool>,
        pub(crate) people: Option<bool>,
        pub(crate) git: Option<bool>,
        pub(crate) geo: Option<bool>,
        pub(crate) timeline: Option<bool>,
        pub(crate) geo_cell: Option<f64>,
        /// `ignore = false`: do not read `.gitignore` and `.sniff-rs-ignore`.
        pub(crate) ignore: Option<bool>,
        pub(crate) resolution: Option<f64>,
        pub(crate) samples: Option<usize>,
        pub(crate) jobs: Option<usize>,
        pub(crate) identifiers: Vec<IdentifierRule>,
        pub(crate) overrides: Overrides,
    }

    impl GraphConfig {
        /// The identifier patterns compiled, their kinds registered.
        pub(crate) fn patterns(&self) -> Result<Vec<CustomPattern>> {
            self.identifiers
                .iter()
                .map(|r| {
                    let regex = regex_lite::Regex::new(&r.pattern).map_err(|e| {
                        anyhow!("identifier {:?}: pattern {:?}: {e}", r.name, r.pattern)
                    })?;
                    Ok(CustomPattern {
                        kind: register_custom_kind(&r.name)?,
                        regex,
                        normalize: r.normalize,
                    })
                })
                .collect()
        }

        /// A number that changes when the identifier rules do, for the
        /// per-file cache.
        pub(crate) fn fingerprint(&self) -> u64 {
            let mut h = FNV_OFFSET;
            for r in &self.identifiers {
                for part in [r.name.as_bytes(), r.pattern.as_bytes()] {
                    h = fnv64_extend(h, part);
                    h = fnv64_extend(h, &[0]);
                }
                h = fnv64_extend(h, &[r.normalize as u8]);
            }
            h
        }
    }

    /// The config file in `dir`, if there is one.
    pub(crate) fn discover(dir: &Path) -> Option<PathBuf> {
        CONFIG_NAMES
            .iter()
            .map(|n| dir.join(n))
            .find(|p| p.is_file())
    }

    pub(crate) fn load(path: &Path) -> Result<GraphConfig> {
        let origin = path.display().to_string();
        let doc = if path.extension().is_some_and(|e| e == "json") {
            let text =
                fs::read_to_string(path).with_context(|| format!("failed to read {origin}"))?;
            json_support::from_str(&text).with_context(|| format!("{origin} is not valid JSON"))?
        } else {
            #[cfg(feature = "toml")]
            {
                JsonValue::Object(
                    toml_support::document_object(path)
                        .with_context(|| format!("failed to read {origin}"))?,
                )
            }
            #[cfg(not(feature = "toml"))]
            {
                bail!(
                    "{origin}: a TOML config needs a build with --features toml (or write .sniff-rs.json)"
                );
            }
        };
        parse(&doc, &origin)
    }

    fn only_keys(v: &JsonValue, allowed: &[&str], what: &str, origin: &str) -> Result<()> {
        let JsonValue::Object(m) = v else {
            bail!("{origin}: {what} must be a table");
        };
        for (k, _) in m.iter() {
            if !allowed.contains(&k.as_str()) {
                bail!(
                    "{origin}: unknown key {k:?} in {what} (expected {})",
                    allowed.join(", ")
                );
            }
        }
        Ok(())
    }

    fn strings(v: Option<&JsonValue>, what: &str, origin: &str) -> Result<Vec<String>> {
        match v {
            None => Ok(Vec::new()),
            Some(JsonValue::Array(a)) => a
                .iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| anyhow!("{origin}: {what} must be a list of strings"))
                })
                .collect(),
            Some(_) => bail!("{origin}: {what} must be a list of strings"),
        }
    }

    fn tables<'a>(v: Option<&'a JsonValue>, what: &str, origin: &str) -> Result<&'a [JsonValue]> {
        match v {
            None => Ok(&[]),
            Some(JsonValue::Array(a)) => Ok(a),
            Some(_) => bail!("{origin}: {what} must be written as [[{what}]] entries"),
        }
    }

    pub(crate) fn parse(doc: &JsonValue, origin: &str) -> Result<GraphConfig> {
        only_keys(
            doc,
            &["graph", "identifier", "link", "reject", "alias", "ignore"],
            "the file",
            origin,
        )?;
        let mut cfg = GraphConfig::default();
        if let Some(g) = doc.get("graph") {
            only_keys(
                g,
                &[
                    "include",
                    "exclude",
                    "folders",
                    "columns",
                    "people",
                    "git",
                    "geo",
                    "timeline",
                    "geo_cell",
                    "ignore",
                    "resolution",
                    "samples",
                    "jobs",
                ],
                "[graph]",
                origin,
            )?;
            if let Some(c) = g.get("ignore") {
                cfg.ignore =
                    Some(c.as_bool().ok_or_else(|| {
                        anyhow!("{origin}: [graph] ignore must be true or false")
                    })?);
            }
            cfg.include = strings(g.get("include"), "[graph] include", origin)?;
            cfg.exclude = strings(g.get("exclude"), "[graph] exclude", origin)?;
            if let Some(f) = g.get("folders") {
                cfg.folders =
                    Some(f.as_bool().ok_or_else(|| {
                        anyhow!("{origin}: [graph] folders must be true or false")
                    })?);
            }
            if let Some(c) = g.get("columns") {
                cfg.columns =
                    Some(c.as_bool().ok_or_else(|| {
                        anyhow!("{origin}: [graph] columns must be true or false")
                    })?);
            }
            if let Some(c) = g.get("people") {
                cfg.people =
                    Some(c.as_bool().ok_or_else(|| {
                        anyhow!("{origin}: [graph] people must be true or false")
                    })?);
            }
            if let Some(c) = g.get("geo") {
                cfg.geo = Some(
                    c.as_bool()
                        .ok_or_else(|| anyhow!("{origin}: [graph] geo must be true or false"))?,
                );
            }
            if let Some(c) = g.get("timeline") {
                cfg.timeline =
                    Some(c.as_bool().ok_or_else(|| {
                        anyhow!("{origin}: [graph] timeline must be true or false")
                    })?);
            }
            if let Some(c) = g.get("geo_cell") {
                cfg.geo_cell = Some(
                        c.as_f64()
                            .filter(|x| x.is_finite() && *x >= 0.001 && *x <= 10.0)
                            .ok_or_else(|| {
                                anyhow!(
                                    "{origin}: [graph] geo_cell must be a number of degrees from 0.001 to 10"
                                )
                            })?,
                    );
            }
            if let Some(c) = g.get("git") {
                cfg.git = Some(
                    c.as_bool()
                        .ok_or_else(|| anyhow!("{origin}: [graph] git must be true or false"))?,
                );
            }
            if let Some(r) = g.get("resolution") {
                cfg.resolution = Some(
                    r.as_f64()
                        .filter(|x| x.is_finite() && *x > 0.0)
                        .ok_or_else(|| {
                            anyhow!("{origin}: [graph] resolution must be a positive number")
                        })?,
                );
            }
            for (key, slot) in [("samples", &mut cfg.samples), ("jobs", &mut cfg.jobs)] {
                if let Some(n) = g.get(key) {
                    *slot = Some(
                        n.as_u64()
                            .filter(|n| *n > 0)
                            .map(|n| n as usize)
                            .ok_or_else(|| {
                                anyhow!("{origin}: [graph] {key} must be a positive integer")
                            })?,
                    );
                }
            }
        }
        for (i, r) in tables(doc.get("identifier"), "identifier", origin)?
            .iter()
            .enumerate()
        {
            let at = format!("[[identifier]] {}", i + 1);
            only_keys(r, &["name", "pattern", "normalize"], &at, origin)?;
            let name =
                string_field(r, "name").ok_or_else(|| anyhow!("{origin}: {at} has no name"))?;
            let plain = name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if !plain {
                bail!(
                    "{origin}: {at}: name {name:?} must be lowercase letters, digits and _, starting with a letter"
                );
            }
            if EntityKind::parse(name).is_some_and(|k| !matches!(k, EntityKind::Custom(_))) {
                bail!("{origin}: {at}: {name:?} is a built-in identifier kind; pick another name");
            }
            if cfg.identifiers.iter().any(|x| x.name == name) {
                bail!("{origin}: identifier {name:?} is defined twice");
            }
            let pattern = string_field(r, "pattern")
                .ok_or_else(|| anyhow!("{origin}: {at} has no pattern"))?;
            let regex = regex_lite::Regex::new(pattern)
                .map_err(|e| anyhow!("{origin}: {at}: pattern {pattern:?}: {e}"))?;
            if regex.matches_empty() {
                bail!(
                    "{origin}: {at}: pattern {pattern:?} matches the empty string, so it would find nothing"
                );
            }
            let normalize = match string_field(r, "normalize") {
                None | Some("none") => Normalize::None,
                Some("lower") => Normalize::Lower,
                Some("upper") => Normalize::Upper,
                Some(other) => {
                    bail!("{origin}: {at}: normalize {other:?} must be none, lower or upper")
                }
            };
            cfg.identifiers.push(IdentifierRule {
                name: name.to_string(),
                pattern: pattern.to_string(),
                normalize,
            });
        }
        // Identifier kinds must exist before an alias names one.
        let _ = cfg.patterns()?;
        let link_tables = tables(doc.get("link"), "link", origin)?;
        for (i, l) in link_tables.iter().enumerate() {
            only_keys(
                l,
                &[
                    "source",
                    "target",
                    "relation",
                    "label",
                    "confidence",
                    "evidence",
                    "weight",
                    "directed",
                    "score",
                ],
                &format!("[[link]] {}", i + 1),
                origin,
            )?;
        }
        if !link_tables.is_empty() {
            let wrapped = {
                let mut m = json_support::Map::new();
                m.insert("links".to_string(), JsonValue::Array(link_tables.to_vec()));
                JsonValue::Object(m)
            };
            let (nodes, links) = parse_links(&wrapped, Provenance::Manual, None, origin)?;
            cfg.overrides.nodes = nodes;
            cfg.overrides.links = links;
        }
        for (i, r) in tables(doc.get("reject"), "reject", origin)?
            .iter()
            .enumerate()
        {
            let at = format!("[[reject]] {}", i + 1);
            only_keys(r, &["source", "target", "relation"], &at, origin)?;
            let relation = match string_field(r, "relation") {
                None => None,
                Some(n) => Some(
                    Relation::parse(n)
                        .ok_or_else(|| anyhow!("{origin}: {at}: unknown relation {n:?}"))?,
                ),
            };
            let rule = RejectRule {
                source: string_field(r, "source").map(str::to_string),
                target: string_field(r, "target").map(str::to_string),
                relation,
            };
            if rule.source.is_none() && rule.target.is_none() && rule.relation.is_none() {
                bail!(
                    "{origin}: {at} says nothing to reject (give a source, a target or a relation)"
                );
            }
            cfg.overrides.rejects.push(rule);
        }
        for (i, a) in tables(doc.get("alias"), "alias", origin)?
            .iter()
            .enumerate()
        {
            let at = format!("[[alias]] {}", i + 1);
            only_keys(a, &["from", "to"], &at, origin)?;
            let (Some(from), Some(to)) = (string_field(a, "from"), string_field(a, "to")) else {
                bail!("{origin}: {at} needs both from and to");
            };
            for (what, id) in [("from", from), ("to", to)] {
                let known = id.split_once(':').is_some_and(|(k, v)| {
                    !v.is_empty() && EntityKind::parse(&k.to_lowercase()).is_some()
                });
                if !known {
                    bail!(
                        "{origin}: {at}: {what} {id:?} must be kind:value with a known identifier kind (email, domain, url, doi, isbn, uuid, ip, vin, iban, card, code, id, or one of your own)"
                    );
                }
            }
            // The kind is a lowercase word; the target keeps its value's case.
            let to = match to.split_once(':') {
                Some((k, v)) => format!("{}:{v}", k.to_lowercase()),
                None => to.to_string(),
            };
            cfg.overrides.aliases.push((from.to_lowercase(), to));
        }
        if let Some(ig) = doc.get("ignore") {
            only_keys(ig, &["entities"], "[ignore]", origin)?;
            cfg.overrides.ignore = strings(ig.get("entities"), "[ignore] entities", origin)?
                .into_iter()
                .map(|g| g.to_lowercase())
                .collect();
        }
        Ok(cfg)
    }
}

// ---- GRAPH_REPORT.md ----

fn md(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

fn node_ref(n: &KgNode) -> String {
    match n.node_type {
        NodeType::File | NodeType::Table => format!("`{}` ({})", md(&n.id), n.file_type),
        NodeType::Entity => format!("`{}` ({})", md(&n.label), n.file_type),
        NodeType::Schema => format!("`{}`", md(&n.label)),
        NodeType::Folder => format!("`{}` (folder)", md(&n.label)),
        NodeType::Column => format!("`{}` (column)", md(&n.label)),
        NodeType::Person => format!("`{}` (person)", md(&n.label)),
    }
}

fn attr_f64(n: &KgNode, key: &str) -> Option<f64> {
    n.attrs.get(key).and_then(JsonValue::as_f64)
}

fn attr_str<'a>(n: &'a KgNode, key: &str) -> Option<&'a str> {
    n.attrs.get(key).and_then(JsonValue::as_str)
}

/// Pairs of files of different data types the graph links, strongest
/// first: direct links between them, and specific shared entities
/// (mentioned by at most five files).
pub(crate) fn cross_type_connections(kg: &KnowledgeGraph) -> Vec<(usize, usize, Conf, String)> {
    let mut out: Vec<(u8, Conf, i64, usize, usize, String)> = Vec::new();
    let is_data_node = |i: usize| matches!(kg.nodes[i].node_type, NodeType::File | NodeType::Table);
    let file_of = |i: usize| {
        kg.nodes[i]
            .source_file
            .clone()
            .unwrap_or_else(|| kg.nodes[i].id.clone())
    };
    let mut seen: HashSet<(usize, usize)> = HashSet::new();
    for e in &kg.edges {
        if e.relation.structural() || e.relation == Relation::Mentions {
            continue;
        }
        if !(is_data_node(e.source) && is_data_node(e.target)) {
            continue;
        }
        let (a, c) = (&kg.nodes[e.source], &kg.nodes[e.target]);
        if a.file_type == c.file_type || file_of(e.source) == file_of(e.target) {
            continue;
        }
        let rank = match e.relation {
            Relation::References | Relation::Imports | Relation::Reads | Relation::Writes => 0,
            Relation::DuplicateOf => 0,
            Relation::Joins | Relation::SharesIds | Relation::SharesKey => 1,
            Relation::SimilarTo => 3,
            _ => 4,
        };
        let key = (e.source.min(e.target), e.source.max(e.target));
        if seen.insert(key) {
            let why = format!(
                "{} — {}",
                e.relation.as_str(),
                e.evidence.first().cloned().unwrap_or_default()
            );
            out.push((
                rank,
                e.confidence,
                -((e.score * 1000.0) as i64),
                e.source,
                e.target,
                why,
            ));
        }
    }
    let inc = kg.incidence();
    for (ei, n) in kg.nodes.iter().enumerate() {
        if n.node_type != NodeType::Entity {
            continue;
        }
        let files: Vec<usize> = inc[ei]
            .iter()
            .map(|x| {
                let e = &kg.edges[*x];
                if e.source == ei { e.target } else { e.source }
            })
            .filter(|x| is_data_node(*x))
            .collect();
        if files.len() > 5 {
            continue;
        }
        let conf = inc[ei]
            .first()
            .map_or(Conf::Inferred, |x| kg.edges[*x].confidence);
        for (i, &a) in files.iter().enumerate() {
            for &c in &files[i + 1..] {
                if kg.nodes[a].file_type == kg.nodes[c].file_type {
                    continue;
                }
                let key = (a.min(c), a.max(c));
                if seen.insert(key) {
                    let why = format!("both mention {} `{}`", n.file_type, md(&n.label));
                    out.push((2, conf, 0, a, c, why));
                }
            }
        }
    }
    out.sort_by(|x, y| {
        x.1.cmp(&y.1)
            .then_with(|| x.0.cmp(&y.0))
            .then_with(|| x.2.cmp(&y.2))
            .then_with(|| kg.nodes[x.3].id.cmp(&kg.nodes[y.3].id))
            .then_with(|| kg.nodes[x.4].id.cmp(&kg.nodes[y.4].id))
    });
    out.into_iter()
        .map(|(_, conf, _, a, c, why)| (a, c, conf, why))
        .collect()
}

pub(crate) fn render_report(kg: &KnowledgeGraph) -> String {
    let mut out = String::new();
    let files: Vec<usize> = (0..kg.nodes.len())
        .filter(|i| kg.nodes[*i].node_type == NodeType::File)
        .collect();
    let kinds = count_map(
        files
            .iter()
            .map(|i| attr_str(&kg.nodes[*i], "kind").unwrap_or("data")),
    );
    let kind_count = |k: &str| kinds.iter().find(|(x, _)| x == k).map_or(0, |(_, c)| *c);
    out.push_str(&format!("# Knowledge graph: {}\n\n", md(&kg.input)));
    out.push_str(&format!(
            "**{} files** ({} profiled, {} scanned as text, {} with no readable content, {} failed) · {} nodes · {} links · {} communities\n\n",
            files.len(),
            kind_count("data"),
            kind_count("text"),
            kind_count("binary"),
            kind_count("failed"),
            kg.nodes.len(),
            kg.edges.len(),
            kg.communities.len()
        ));
    out.push_str("Links carry graphify's confidence tags: EXTRACTED (read directly from the data), INFERRED (a heuristic's judgment), AMBIGUOUS (several candidates).\n\n");

    out.push_str("## Links\n\n| Relation | Links | EXTRACTED | INFERRED | AMBIGUOUS |\n|---|---|---|---|---|\n");
    for r in Relation::ALL {
        let of: Vec<&KgEdge> = kg.edges.iter().filter(|e| e.relation == r).collect();
        if of.is_empty() {
            continue;
        }
        let c = |conf: Conf| of.iter().filter(|e| e.confidence == conf).count();
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            r.as_str(),
            of.len(),
            c(Conf::Extracted),
            c(Conf::Inferred),
            c(Conf::Ambiguous)
        ));
    }
    if kg.unresolved_references > 0 {
        out.push_str(&format!(
                "\n{} file reference(s) matched more than five files of that name and were left unlinked.\n",
                kg.unresolved_references
            ));
    }

    let content_degree = kg.content_degrees();
    out.push_str("\n## Files by type\n\n| Type | Files | Linked | Isolated |\n|---|---|---|---|\n");
    for (t, count) in count_map(files.iter().map(|i| kg.nodes[*i].file_type.as_str())) {
        let linked = files
            .iter()
            .filter(|i| kg.nodes[**i].file_type == t && content_degree[**i] > 0)
            .count();
        out.push_str(&format!(
            "| {} | {count} | {linked} | {} |\n",
            md(&t),
            count - linked
        ));
    }

    out.push_str("\n## God nodes\n\nThe most-connected files and tables (distinct neighbors over every link but a file's own tables):\n\n| Node | Type | Degree | Community |\n|---|---|---|---|\n");
    let mut ranked: Vec<usize> = (0..kg.nodes.len())
        .filter(|i| {
            matches!(kg.nodes[*i].node_type, NodeType::File | NodeType::Table)
                && content_degree[*i] > 0
        })
        .collect();
    ranked.sort_by(|a, b| {
        content_degree[*b]
            .cmp(&content_degree[*a])
            .then_with(|| kg.nodes[*a].id.cmp(&kg.nodes[*b].id))
    });
    for i in ranked.iter().take(15) {
        let n = &kg.nodes[*i];
        out.push_str(&format!(
            "| `{}` | {} | {} | {} |\n",
            md(&n.id),
            n.file_type,
            content_degree[*i],
            n.community
        ));
    }
    let mut entities: Vec<usize> = (0..kg.nodes.len())
        .filter(|i| kg.nodes[*i].node_type == NodeType::Entity)
        .collect();
    entities.sort_by(|a, b| {
        content_degree[*b]
            .cmp(&content_degree[*a])
            .then_with(|| kg.nodes[*a].id.cmp(&kg.nodes[*b].id))
    });
    if !entities.is_empty() {
        out.push_str(&format!(
                "\nThe most widely shared identifiers ({} shared in total):\n\n| Entity | Kind | Files |\n|---|---|---|\n",
                entities.len()
            ));
        for i in entities.iter().take(15) {
            let n = &kg.nodes[*i];
            out.push_str(&format!(
                "| `{}` | {} | {} |\n",
                md(&n.label),
                n.file_type,
                content_degree[*i]
            ));
        }
    }

    out.push_str("\n## Communities\n\nLouvain modularity over every link, labelled by the words their files share most.\n\n");
    let shown = kg
        .communities
        .iter()
        .filter(|c| c.members.len() > 1)
        .take(40);
    for (id, c) in shown.enumerate() {
        let comp = composition(kg, &c.members)
            .iter()
            .map(|(t, n)| format!("{t} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "### {id} · {} ({} nodes: {comp})\n\n",
            md(&c.label),
            c.members.len()
        ));
        let mut members: Vec<usize> = c
            .members
            .iter()
            .copied()
            .filter(|m| matches!(kg.nodes[*m].node_type, NodeType::File | NodeType::Table))
            .collect();
        members.sort_by(|a, b| {
            content_degree[*b]
                .cmp(&content_degree[*a])
                .then_with(|| kg.nodes[*a].id.cmp(&kg.nodes[*b].id))
        });
        let names: Vec<String> = members
            .iter()
            .take(12)
            .map(|m| format!("`{}`", md(&kg.nodes[*m].id)))
            .collect();
        if !names.is_empty() {
            out.push_str(&names.join(", "));
            if members.len() > 12 {
                out.push_str(&format!(", …and {} more", members.len() - 12));
            }
            out.push_str("\n\n");
        }
    }
    let singletons = kg
        .communities
        .iter()
        .filter(|c| c.members.len() == 1)
        .count();
    if singletons > 0 {
        out.push_str(&format!(
            "{singletons} node(s) link to nothing and form communities of their own.\n"
        ));
    }

    let cross = cross_type_connections(kg);
    out.push_str(&format!(
            "\n## Connections across data types\n\n{} pairs of files of different types are linked directly or through a specific shared identifier. The strongest:\n\n",
            cross.len()
        ));
    for (a, c, conf, why) in cross.iter().take(30) {
        out.push_str(&format!(
            "- {} ↔ {} — {why} [{}]\n",
            node_ref(&kg.nodes[*a]),
            node_ref(&kg.nodes[*c]),
            conf.as_str()
        ));
    }

    let mut unmapped: Vec<(usize, f64)> = files
        .iter()
        .filter_map(|i| attr_f64(&kg.nodes[*i], "unmapped_char_pct").map(|p| (*i, p)))
        .filter(|(_, p)| *p >= 1.0)
        .collect();
    unmapped.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| kg.nodes[a.0].id.cmp(&kg.nodes[b.0].id))
    });
    if !unmapped.is_empty() {
        out.push_str(&format!(
                "\n## Text that didn't decode\n\n{} file(s) have at least 1% of their characters as U+FFFD (a font or encoding with no Unicode mapping): their words are missing from the similarity links. An OCR or model pass over these recovers them.\n\n",
                unmapped.len()
            ));
        for (i, p) in unmapped.iter().take(25) {
            out.push_str(&format!("- `{}` — {p:.1}%\n", md(&kg.nodes[*i].id)));
        }
        if unmapped.len() > 25 {
            out.push_str(&format!("- …and {} more\n", unmapped.len() - 25));
        }
    }

    // Documents that should hold text but gave none: scanned pages,
    // image-only exports.
    let textless: Vec<usize> = files
        .iter()
        .copied()
        .filter(|i| {
            let n = &kg.nodes[*i];
            matches!(n.file_type.as_str(), "pdf" | "docx" | "pptx")
                && n.attrs.get("text_chars").and_then(JsonValue::as_u64) == Some(0)
        })
        .collect();
    if !textless.is_empty() {
        out.push_str(&format!(
                "\n## Documents with no extractable text\n\n{} document(s) hold no text layer at all (scanned or image-only pages), so nothing in them can link: OCR would recover them.\n\n",
                textless.len()
            ));
        for i in textless.iter().take(25) {
            out.push_str(&format!("- `{}`\n", md(&kg.nodes[*i].id)));
        }
        if textless.len() > 25 {
            out.push_str(&format!("- …and {} more\n", textless.len() - 25));
        }
    }

    let isolated: Vec<usize> = files
        .iter()
        .copied()
        .filter(|i| content_degree[*i] == 0)
        .collect();
    let dups: Vec<&KgEdge> = kg
        .edges
        .iter()
        .filter(|e| e.relation == Relation::DuplicateOf)
        .collect();
    if !dups.is_empty() {
        let mut by_anchor: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for e in &dups {
            by_anchor.entry(e.target).or_default().push(e.source);
        }
        let wasted: u64 = dups
            .iter()
            .map(|e| attr_f64(&kg.nodes[e.source], "size_bytes").unwrap_or(0.0) as u64)
            .sum();
        out.push_str(&format!(
                "\n## Duplicate files\n\n{} copies in {} group(s) are byte-identical to another file ({} bytes in the copies):\n\n",
                dups.len(),
                by_anchor.len(),
                wasted
            ));
        for (anchor, copies) in by_anchor.iter().take(20) {
            out.push_str(&format!(
                "- {} — {} cop{}\n",
                node_ref(&kg.nodes[*anchor]),
                copies.len(),
                if copies.len() == 1 { "y" } else { "ies" }
            ));
        }
        if by_anchor.len() > 20 {
            out.push_str(&format!("- …and {} more groups\n", by_anchor.len() - 20));
        }
    }
    if !isolated.is_empty() {
        out.push_str(&format!("\n## Isolated files\n\n{} file(s) share nothing detectable with any other file (`--unlinked-report` lists what is in each and which files come close):\n\n", isolated.len()));
        for i in isolated.iter().take(40) {
            out.push_str(&format!("- {}\n", node_ref(&kg.nodes[*i])));
        }
        if isolated.len() > 40 {
            out.push_str(&format!("- …and {} more\n", isolated.len() - 40));
        }
    }

    let failed: Vec<usize> = files
        .iter()
        .copied()
        .filter(|i| attr_str(&kg.nodes[*i], "kind") == Some("failed"))
        .collect();
    if !failed.is_empty() {
        out.push_str(&format!(
            "\n## Failed\n\n{} file(s) couldn't be read:\n\n",
            failed.len()
        ));
        for i in failed.iter().take(25) {
            let n = &kg.nodes[*i];
            out.push_str(&format!(
                "- `{}` — {}\n",
                md(&n.id),
                md(attr_str(n, "error").unwrap_or(""))
            ));
        }
    }
    out
}

// ---- Obsidian vault ----

fn sanitize_component(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            if c.is_control() || "\\/:*?\"<>|#^[]".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = out.trim_end_matches(['.', ' ']).trim_start().to_string();
    out = trimmed;
    if out.starts_with('.') {
        out.insert(0, '_');
    }
    if out.is_empty() {
        out.push('_');
    }
    if out.len() > 120 {
        let hash = content_scan::value_hash(s) >> 40;
        let mut end = 110;
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push_str(&format!("…{hash:06x}"));
    }
    out
}

fn tag_part(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if t.chars().all(|c| c.is_ascii_digit()) {
        format!("_{t}")
    } else {
        t
    }
}

fn yaml_str(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

fn alias(s: &str) -> String {
    s.replace('|', "/")
        .replace('[', "(")
        .replace(']', ")")
        .replace('\n', " ")
}

fn wikilink(path: &str, label: &str) -> String {
    format!("[[{path}|{}]]", alias(label))
}

/// Vault-relative note paths (without `.md`), unique case-insensitively.
fn note_paths(kg: &KnowledgeGraph) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(kg.nodes.len());
    for n in &kg.nodes {
        let base = match n.node_type {
            NodeType::File => {
                let parts: Vec<String> = n.id.split('/').map(sanitize_component).collect();
                format!("files/{}", parts.join("/"))
            }
            NodeType::Table => {
                let file = n.source_file.clone().unwrap_or_default();
                let parts: Vec<String> = file.split('/').map(sanitize_component).collect();
                format!("files/{}/{}", parts.join("/"), sanitize_component(&n.label))
            }
            NodeType::Entity => format!(
                "entities/{}/{}",
                sanitize_component(&n.file_type),
                sanitize_component(&n.label)
            ),
            NodeType::Schema => format!(
                "schemas/{}",
                sanitize_component(n.label.strip_prefix("schema: ").unwrap_or(&n.label))
            ),
            NodeType::Column => format!(
                "columns/{}",
                sanitize_component(n.id.strip_prefix("column:").unwrap_or(&n.id))
            ),
            NodeType::Person => format!(
                "people/{}",
                sanitize_component(n.id.strip_prefix("person:").unwrap_or(&n.id))
            ),
            NodeType::Folder => {
                let parts: Vec<String> =
                    n.id.trim_start_matches("folder:")
                        .split('/')
                        .map(sanitize_component)
                        .collect();
                format!("folders/{}", parts.join("/"))
            }
        };
        let mut path = base.clone();
        let mut k = 2;
        while !used.insert(path.to_lowercase()) {
            path = format!("{base} ({k})");
            k += 1;
        }
        out.push(path);
    }
    out
}

fn community_note(id: usize, c: &Community) -> String {
    format!("communities/{id:02} {}", sanitize_component(&c.label))
}

/// The log that the block of `sniff-rs graph hook` writes into the output
/// folder, which it may make before the first build.
pub(crate) const HOOK_LOG: &str = "hook.log";

/// Whether `dir` (a folder) can take generated output: it is marked as
/// this tool's, or it holds nothing (or only `HOOK_LOG`).
pub(crate) fn may_write_into(dir: &Path) -> Result<bool> {
    if dir.join(MARKER_FILE).exists() {
        return Ok(true);
    }
    for entry in fs::read_dir(dir).with_context(|| format!("failed to read {dir:?}"))? {
        let entry = entry.with_context(|| format!("failed to read {dir:?}"))?;
        if entry.file_name() != HOOK_LOG {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Make `dir` ready to hold generated output: create it if missing;
/// accept it empty (or holding only the `HOOK_LOG` of `graph hook`) or
/// already marked as this tool's; otherwise refuse, so a real folder is
/// never written into (or cleared) by mistake.
pub(crate) fn prepare_generated_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        if !dir.is_dir() {
            bail!("{dir:?} exists and isn't a directory");
        }
        if !may_write_into(dir)? {
            bail!(
                "{dir:?} already exists and wasn't written by sniff-rs graph - pass a new or empty directory"
            );
        }
    }
    fs::create_dir_all(dir).with_context(|| format!("failed to create {dir:?}"))?;
    remove_stale_temp_files(dir);
    write_atomically(&dir.join(MARKER_FILE), |out| {
        use std::io::Write;
        out.write_all(
            b"Generated by sniff-rs graph. Directory walks skip this folder, and re-running the graph may replace its contents.\n",
        )
    })
}

/// Write an Obsidian vault: one note per node, linked with
/// `[[wikilinks]]` grouped by relation, plus a note per community, a
/// home note, and a graph-view color scheme by data type. Returns the
/// number of notes written.
pub(crate) fn write_obsidian(kg: &KnowledgeGraph, dir: &Path) -> Result<usize> {
    prepare_generated_dir(dir)?;
    for sub in ["files", "entities", "schemas", "communities"] {
        let p = dir.join(sub);
        if p.exists() {
            fs::remove_dir_all(&p).with_context(|| format!("failed to clear {p:?}"))?;
        }
    }
    let paths = note_paths(kg);
    let inc = kg.incidence();
    let content_degree = kg.content_degrees();
    let write_note = |rel: &str, body: &str| -> Result<()> {
        let path = dir.join(format!("{rel}.md"));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("failed to create {parent:?}"))?;
        }
        write_atomically(&path, |out| {
            use std::io::Write;
            out.write_all(body.as_bytes())
        })
    };
    let mut written = 0;
    for (i, n) in kg.nodes.iter().enumerate() {
        let c = &kg.communities[n.community];
        let mut note = String::new();
        note.push_str("---\n");
        note.push_str(&format!("type: {}\n", n.node_type.as_str()));
        match n.node_type {
            NodeType::Entity => {
                note.push_str(&format!("entity_kind: {}\n", yaml_str(&n.file_type)))
            }
            _ => note.push_str(&format!("file_type: {}\n", yaml_str(&n.file_type))),
        }
        if let Some(s) = &n.source_file {
            note.push_str(&format!("source_file: {}\n", yaml_str(s)));
        }
        note.push_str(&format!("community: {}\n", n.community));
        note.push_str(&format!("community_label: {}\n", yaml_str(&c.label)));
        note.push_str(&format!("degree: {}\n", content_degree[i]));
        note.push_str("tags:\n");
        match n.node_type {
            NodeType::File | NodeType::Table => {
                note.push_str(&format!("  - type/{}\n", tag_part(&n.file_type)));
            }
            NodeType::Entity => note.push_str(&format!("  - entity/{}\n", tag_part(&n.file_type))),
            NodeType::Schema => note.push_str("  - schema\n"),
            NodeType::Folder => note.push_str("  - folder\n"),
            NodeType::Column => note.push_str("  - column\n"),
            NodeType::Person => note.push_str("  - person\n"),
        }
        note.push_str(&format!("  - node/{}\n", n.node_type.as_str()));
        note.push_str(&format!("  - community/{}\n", n.community));
        note.push_str("---\n");
        note.push_str(&format!("# {}\n\n", n.label));
        let mut facts: Vec<String> = Vec::new();
        match n.node_type {
            NodeType::File | NodeType::Table => {
                if let Some(s) = &n.source_file {
                    facts.push(format!("`{s}`"));
                }
                facts.push(format!("**{}**", n.file_type));
                let plural =
                    |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
                if let Some(r) = n.attrs.get("rows").and_then(JsonValue::as_u64) {
                    facts.push(plural(r, "row"));
                }
                if let Some(k) = n.attrs.get("columns").and_then(JsonValue::as_u64) {
                    facts.push(plural(k, "column"));
                }
                if let Some(k) = attr_str(n, "kind")
                    && k != "data"
                {
                    facts.push(k.to_string());
                }
            }
            NodeType::Entity => {
                facts.push(format!("**{}**", n.file_type));
                facts.push(format!("mentioned by {} files", content_degree[i]));
            }
            NodeType::Schema => {
                if let Some(t) = n.attrs.get("tables").and_then(JsonValue::as_u64) {
                    facts.push(format!("shared by {t} tables"));
                }
            }
            NodeType::Column => {
                facts.push(format!("**{}**", n.file_type));
                if let Some(t) = n.attrs.get("tables").and_then(JsonValue::as_u64) {
                    facts.push(format!("in {t} tables"));
                }
            }
            NodeType::Person => {
                if let Some(t) = n.attrs.get("files").and_then(JsonValue::as_u64) {
                    facts.push(format!("named in {t} files"));
                }
            }
            NodeType::Folder => {
                if let Some(t) = n.attrs.get("files").and_then(JsonValue::as_u64) {
                    facts.push(format!("holds {t} files"));
                }
            }
        }
        facts.push(format!(
            "community {}",
            wikilink(
                &community_note(n.community, c),
                &format!("{}: {}", n.community, c.label)
            )
        ));
        note.push_str(&facts.join(" · "));
        note.push_str("\n\n");
        if let Some(terms) = n.attrs.get("top_terms").and_then(JsonValue::as_array) {
            let words: Vec<&str> = terms.iter().filter_map(JsonValue::as_str).collect();
            if !words.is_empty() {
                note.push_str(&format!("**Top terms:** {}\n\n", words.join(", ")));
            }
        }
        if let Some(err) = attr_str(n, "error") {
            note.push_str(&format!("**Couldn't be read:** {err}\n\n"));
        }
        if let Some(p) = attr_f64(n, "unmapped_char_pct") {
            note.push_str(&format!(
                "**{p:.1}% of characters didn't decode** (U+FFFD).\n\n"
            ));
        }
        // Connections, grouped by relation.
        let mut by_rel: BTreeMap<Relation, Vec<(Conf, String, String)>> = BTreeMap::new();
        for &ei in &inc[i] {
            let e = &kg.edges[ei];
            let other = if e.source == i { e.target } else { e.source };
            let dir_mark = match (e.relation, e.source == i) {
                (Relation::References, false) => "referenced by ",
                (Relation::Imports, false) => "imported by ",
                (Relation::Reads, false) => "read by ",
                (Relation::Writes, false) => "written by ",
                (Relation::Involves, false) => "names ",
                (Relation::AuthoredBy, false) => "author of ",
                (Relation::Contains, false) => "part of ",
                _ => "",
            };
            let line = format!(
                "{dir_mark}{} — {} · {}",
                wikilink(&paths[other], &kg.nodes[other].label),
                e.evidence.join("; "),
                e.confidence.as_str()
            );
            by_rel.entry(e.relation).or_default().push((
                e.confidence,
                kg.nodes[other].label.to_lowercase(),
                line,
            ));
        }
        if !by_rel.is_empty() {
            note.push_str("## Connections\n\n");
            for (rel, mut lines) in by_rel {
                lines.sort();
                note.push_str(&format!(
                    "### {} ({})\n\n",
                    rel.as_str().replace('_', " "),
                    lines.len()
                ));
                for (_, _, line) in lines {
                    note.push_str(&format!("- {line}\n"));
                }
                note.push('\n');
            }
        }
        if let (Some(names), Some(types)) = (
            n.attrs.get("column_names").and_then(JsonValue::as_array),
            n.attrs.get("column_types").and_then(JsonValue::as_array),
        ) {
            note.push_str("## Columns\n\n| Column | Type |\n|---|---|\n");
            for (name, ty) in names.iter().zip(types) {
                note.push_str(&format!(
                    "| {} | {} |\n",
                    md(name.as_str().unwrap_or("")),
                    md(ty.as_str().unwrap_or(""))
                ));
            }
            note.push('\n');
        }
        write_note(&paths[i], &note)?;
        written += 1;
    }
    // Community notes.
    for (id, c) in kg.communities.iter().enumerate() {
        if c.members.len() < 2 {
            continue;
        }
        let mut note = format!(
            "---\ntype: community\ncommunity: {id}\nmembers: {}\ntags:\n  - community/{id}\n---\n# Community {id} · {}\n\n",
            c.members.len(),
            c.label
        );
        let comp = composition(kg, &c.members)
            .iter()
            .map(|(t, n)| format!("{t} {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        note.push_str(&format!(
            "{} nodes: {comp}\n\n## Members\n\n",
            c.members.len()
        ));
        let mut members = c.members.clone();
        members.sort_by(|a, b| {
            content_degree[*b]
                .cmp(&content_degree[*a])
                .then_with(|| kg.nodes[*a].id.cmp(&kg.nodes[*b].id))
        });
        for m in members {
            let n = &kg.nodes[m];
            note.push_str(&format!(
                "- {} ({}, degree {})\n",
                wikilink(&paths[m], &n.label),
                n.file_type,
                content_degree[m]
            ));
        }
        let mut across: BTreeMap<usize, usize> = BTreeMap::new();
        for e in &kg.edges {
            let (ca, cb) = (kg.nodes[e.source].community, kg.nodes[e.target].community);
            if ca != cb && (ca == id || cb == id) {
                *across.entry(if ca == id { cb } else { ca }).or_insert(0) += 1;
            }
        }
        if !across.is_empty() {
            note.push_str("\n## Links to other communities\n\n");
            for (other, count) in across {
                let oc = &kg.communities[other];
                note.push_str(&format!(
                    "- {} — {count} link(s)\n",
                    wikilink(
                        &community_note(other, oc),
                        &format!("{other}: {}", oc.label)
                    )
                ));
            }
        }
        write_note(&community_note(id, c), &note)?;
        written += 1;
    }
    // Home note.
    let mut home = format!(
        "# {} knowledge graph\n\nGenerated by sniff-rs: {} nodes, {} links. Every file is a note under `files/`; identifiers two or more files share are notes under `entities/`; links carry EXTRACTED / INFERRED / AMBIGUOUS confidence and their evidence. Open the graph view to see the network, colored by data type.\n\n## Communities\n\n",
        kg.input,
        kg.nodes.len(),
        kg.edges.len()
    );
    for (id, c) in kg
        .communities
        .iter()
        .enumerate()
        .filter(|(_, c)| c.members.len() > 1)
    {
        home.push_str(&format!(
            "- {} ({} nodes)\n",
            wikilink(&community_note(id, c), &format!("{id}: {}", c.label)),
            c.members.len()
        ));
    }
    home.push_str("\n## Most connected\n\n");
    let mut ranked: Vec<usize> = (0..kg.nodes.len())
        .filter(|i| content_degree[*i] > 0)
        .collect();
    ranked.sort_by(|a, b| {
        content_degree[*b]
            .cmp(&content_degree[*a])
            .then_with(|| kg.nodes[*a].id.cmp(&kg.nodes[*b].id))
    });
    for i in ranked.iter().take(25) {
        home.push_str(&format!(
            "- {} ({}, degree {})\n",
            wikilink(&paths[*i], &kg.nodes[*i].label),
            kg.nodes[*i].file_type,
            content_degree[*i]
        ));
    }
    write_note("index", &home)?;
    written += 1;
    // Graph view: color by data type.
    const PALETTE: [u32; 12] = [
        0xE74C3C, 0x3498DB, 0x2ECC71, 0xF39C12, 0x9B59B6, 0x1ABC9C, 0xE67E22, 0xF1C40F, 0x16A085,
        0xD35400, 0x8E44AD, 0x2980B9,
    ];
    let types = count_map(
        kg.nodes
            .iter()
            .filter(|n| matches!(n.node_type, NodeType::File | NodeType::Table))
            .map(|n| n.file_type.as_str()),
    );
    let mut groups: Vec<JsonValue> = types
        .iter()
        .take(PALETTE.len())
        .enumerate()
        .map(|(i, (t, _))| {
            json!({
                "query": format!("tag:#type/{}", tag_part(t)),
                "color": {"a": 1, "rgb": PALETTE[i]}
            })
        })
        .collect();
    groups.push(json!({"query": "tag:#node/entity", "color": {"a": 1, "rgb": 0x95A5A6u32}}));
    groups.push(json!({"query": "tag:#node/schema", "color": {"a": 1, "rgb": 0x7F8C8Du32}}));
    let config = json!({
        "collapse-filter": false,
        "search": "",
        "showTags": false,
        "showAttachments": false,
        "hideUnresolved": false,
        "showOrphans": true,
        "collapse-color-groups": false,
        "colorGroups": JsonValue::Array(groups)
    });
    let obsidian = dir.join(".obsidian");
    fs::create_dir_all(&obsidian).with_context(|| format!("failed to create {obsidian:?}"))?;
    remove_stale_temp_files(&obsidian);
    let config = json_support::to_pretty_string(&config);
    write_atomically(&obsidian.join("graph.json"), |out| {
        use std::io::Write;
        out.write_all(config.as_bytes())
    })?;
    Ok(written)
}

// ---- Queries: explain / path / rank over a knowledge graph ----

/// A node by id (a file's path relative to the input, `file#table`, or
/// `kind:value`), else by unique label, else case-insensitively, else
/// by a unique substring of its id.
pub(crate) fn resolve_node(kg: &KnowledgeGraph, spec: &str) -> Result<usize> {
    if let Some(i) = kg.nodes.iter().position(|n| n.id == spec) {
        return Ok(i);
    }
    let by_label: Vec<usize> = (0..kg.nodes.len())
        .filter(|i| kg.nodes[*i].label == spec)
        .collect();
    if by_label.len() == 1 {
        return Ok(by_label[0]);
    }
    let lower = spec.to_lowercase();
    let ci: Vec<usize> = (0..kg.nodes.len())
        .filter(|i| {
            kg.nodes[*i].id.to_lowercase() == lower || kg.nodes[*i].label.to_lowercase() == lower
        })
        .collect();
    if ci.len() == 1 {
        return Ok(ci[0]);
    }
    let sub: Vec<usize> = (0..kg.nodes.len())
        .filter(|i| kg.nodes[*i].id.to_lowercase().contains(&lower))
        .collect();
    if sub.len() == 1 {
        return Ok(sub[0]);
    }
    let candidates = if !by_label.is_empty() {
        by_label
    } else if !ci.is_empty() {
        ci
    } else {
        sub
    };
    if candidates.is_empty() {
        bail!(
            "no node matches {spec:?} - pass a file path relative to the input, a table as file#table, or an identifier as kind:value (e.g. email:alice@example.com)"
        );
    }
    bail!(
        "{spec:?} matches several nodes - pass one of: {}",
        capped_name_list(
            candidates
                .iter()
                .map(|i| kg.nodes[*i].id.as_str())
                .collect()
        )
    )
}

// ---- Exports ----

/// The formats `graph --export` writes besides `graph.json`.
pub(crate) const EXPORT_FORMATS: [&str; 8] = [
    "graphml", "dot", "cypher", "html", "gexf", "jsonld", "mermaid", "sqlite",
];

/// The file an export is written to.
pub(crate) fn export_file_name(kind: &str) -> String {
    format!(
        "graph.{}",
        match kind {
            "mermaid" => "mmd",
            other => other,
        }
    )
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c if (c as u32) < 0x20 && c != '\t' && c != '\n' && c != '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// GraphML: nodes and links with their attributes. Undirected by
/// default; a foreign key's link says `directed="true"`.
fn render_graphml(kg: &KnowledgeGraph) -> String {
    let degrees = kg.degrees();
    let mut out = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\">\n",
        "  <key id=\"label\" for=\"node\" attr.name=\"label\" attr.type=\"string\"/>\n",
        "  <key id=\"type\" for=\"node\" attr.name=\"type\" attr.type=\"string\"/>\n",
        "  <key id=\"file_type\" for=\"node\" attr.name=\"file_type\" attr.type=\"string\"/>\n",
        "  <key id=\"source_file\" for=\"node\" attr.name=\"source_file\" attr.type=\"string\"/>\n",
        "  <key id=\"community\" for=\"node\" attr.name=\"community\" attr.type=\"int\"/>\n",
        "  <key id=\"degree\" for=\"node\" attr.name=\"degree\" attr.type=\"int\"/>\n",
        "  <key id=\"relation\" for=\"edge\" attr.name=\"relation\" attr.type=\"string\"/>\n",
        "  <key id=\"confidence\" for=\"edge\" attr.name=\"confidence\" attr.type=\"string\"/>\n",
        "  <key id=\"score\" for=\"edge\" attr.name=\"score\" attr.type=\"double\"/>\n",
        "  <key id=\"weight\" for=\"edge\" attr.name=\"weight\" attr.type=\"double\"/>\n",
        "  <key id=\"evidence\" for=\"edge\" attr.name=\"evidence\" attr.type=\"string\"/>\n",
        "  <graph id=\"G\" edgedefault=\"undirected\">\n"
    ));
    for (i, n) in kg.nodes.iter().enumerate() {
        out.push_str(&format!("    <node id=\"n{i}\">\n"));
        for (k, v) in [
            ("label", n.label.as_str()),
            ("type", n.node_type.as_str()),
            ("file_type", n.file_type.as_str()),
            ("source_file", n.source_file.as_deref().unwrap_or("")),
        ] {
            if !v.is_empty() {
                out.push_str(&format!(
                    "      <data key=\"{k}\">{}</data>\n",
                    xml_escape(v)
                ));
            }
        }
        out.push_str(&format!(
                "      <data key=\"community\">{}</data>\n      <data key=\"degree\">{}</data>\n    </node>\n",
                n.community, degrees[i]
            ));
    }
    for (i, e) in kg.edges.iter().enumerate() {
        out.push_str(&format!(
                "    <edge id=\"e{i}\" source=\"n{}\" target=\"n{}\"{}>\n      <data key=\"relation\">{}</data>\n      <data key=\"confidence\">{}</data>\n      <data key=\"score\">{}</data>\n      <data key=\"weight\">{}</data>\n      <data key=\"evidence\">{}</data>\n    </edge>\n",
                e.source,
                e.target,
                if e.directed { " directed=\"true\"" } else { "" },
                e.relation.as_str(),
                e.confidence.as_str(),
                round3(e.score),
                round3(e.weight),
                xml_escape(&e.evidence.join("; ")),
            ));
    }
    out.push_str("  </graph>\n</graphml>\n");
    out
}

fn dot_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Graphviz DOT, an undirected graph; a foreign key's link carries
/// `dir=forward`. Nodes are colored by community, shaped by kind.
fn render_dot(kg: &KnowledgeGraph) -> String {
    const PALETTE: [&str; 12] = [
        "#4e79a7", "#f28e2b", "#e15759", "#76b7b2", "#59a14f", "#edc948", "#b07aa1", "#ff9da7",
        "#9c755f", "#bab0ac", "#86bcb6", "#d37295",
    ];
    let mut out =
        String::from("graph knowledge {\n  overlap=false;\n  node [style=filled, fontsize=10];\n");
    for (i, n) in kg.nodes.iter().enumerate() {
        let shape = match n.node_type {
            NodeType::File => "box",
            NodeType::Table => "box3d",
            NodeType::Entity => "ellipse",
            NodeType::Schema => "hexagon",
            NodeType::Folder => "folder",
            NodeType::Column => "note",
            NodeType::Person => "oval",
        };
        out.push_str(&format!(
            "  n{i} [label=\"{}\", shape={shape}, fillcolor=\"{}\"];\n",
            dot_escape(&n.label),
            PALETTE[n.community % PALETTE.len()]
        ));
    }
    for e in &kg.edges {
        out.push_str(&format!(
            "  n{} -- n{} [label=\"{}\", color=\"{}\"{}];\n",
            e.source,
            e.target,
            e.relation.as_str(),
            match e.confidence {
                Conf::Extracted => "#333333",
                Conf::Inferred => "#999999",
                Conf::Ambiguous => "#cc6666",
            },
            if e.directed { ", dir=forward" } else { "" }
        ));
    }
    out.push_str("}\n");
    out
}

fn cypher_string(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Cypher `CREATE` statements for Neo4j and compatible stores: a node
/// per node (labeled by its kind) and a relationship per link.
fn render_cypher(kg: &KnowledgeGraph) -> String {
    let degrees = kg.degrees();
    let mut out = String::from(
        "// Generated by sniff-rs graph. Run with cypher-shell or paste into the Neo4j browser.\n",
    );
    for (i, n) in kg.nodes.iter().enumerate() {
        let label = match n.node_type {
            NodeType::File => "File",
            NodeType::Table => "Table",
            NodeType::Entity => "Entity",
            NodeType::Schema => "Schema",
            NodeType::Folder => "Folder",
            NodeType::Column => "Column",
            NodeType::Person => "Person",
        };
        out.push_str(&format!(
                "CREATE (n{i}:{label} {{id: {}, label: {}, file_type: {}, community: {}, degree: {}}})\n",
                cypher_string(&n.id),
                cypher_string(&n.label),
                cypher_string(&n.file_type),
                n.community,
                degrees[i]
            ));
    }
    for e in &kg.edges {
        out.push_str(&format!(
            "CREATE (n{})-[:{} {{confidence: {}, score: {}, weight: {}, evidence: {}}}]->(n{})\n",
            e.source,
            e.relation.as_str().to_ascii_uppercase(),
            cypher_string(e.confidence.as_str()),
            round3(e.score),
            round3(e.weight),
            cypher_string(&e.evidence.join("; ")),
            e.target
        ));
    }
    out.push_str(";\n");
    out
}

/// The most nodes the HTML viewer draws: a force layout in a browser
/// tab is readable up to about this many.
const HTML_MAX_NODES: usize = 1200;

/// One self-contained HTML page - the graph's data and a small force
/// layout, no network needed: drag to pan, wheel to zoom, hover a node
/// for its details, type to find one, click a relation to hide it.
fn render_html(kg: &KnowledgeGraph) -> String {
    let degrees = kg.content_degrees();
    let mut order: Vec<usize> = (0..kg.nodes.len()).collect();
    order.sort_by(|a, b| degrees[*b].cmp(&degrees[*a]).then(a.cmp(b)));
    order.truncate(HTML_MAX_NODES);
    let mut keep: Vec<usize> = order;
    keep.sort_unstable();
    let index: HashMap<usize, usize> = keep.iter().enumerate().map(|(k, &i)| (i, k)).collect();
    let nodes: Vec<JsonValue> = keep
        .iter()
        .map(|&i| {
            let n = &kg.nodes[i];
            JsonValue::Array(vec![
                JsonValue::from(n.label.clone()),
                JsonValue::from(n.node_type.as_str()),
                JsonValue::from(n.file_type.clone()),
                JsonValue::from(n.community),
                JsonValue::from(degrees[i]),
            ])
        })
        .collect();
    let links: Vec<JsonValue> = kg
        .edges
        .iter()
        .filter(|e| index.contains_key(&e.source) && index.contains_key(&e.target))
        .filter(|e| !(e.relation == Relation::Contains))
        .map(|e| {
            JsonValue::Array(vec![
                JsonValue::from(index[&e.source]),
                JsonValue::from(index[&e.target]),
                JsonValue::from(e.relation.as_str()),
                JsonValue::from(e.confidence.as_str()),
                JsonValue::from(round3(e.weight)),
            ])
        })
        .collect();
    let data = JsonValue::Array(vec![JsonValue::Array(nodes), JsonValue::Array(links)])
        .to_string()
        .replace("</", "<\\/");
    let shown = if kg.nodes.len() > HTML_MAX_NODES {
        format!(
            "the {HTML_MAX_NODES} most connected of {} nodes",
            kg.nodes.len()
        )
    } else {
        format!("all {} nodes", kg.nodes.len())
    };
    HTML_VIEWER
        .replace("__TITLE__", &xml_escape(&kg.input))
        .replace("__SHOWN__", &shown)
        .replace("__DATA__", &data)
}

/// The viewer page; `__TITLE__`, `__SHOWN__` and `__DATA__` are filled
/// in. Data is `[[label, type, file_type, community, degree]...]` and
/// `[[source, target, relation, confidence, weight]...]`.
const HTML_VIEWER: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Knowledge graph: __TITLE__</title>
<style>
:root{--bg:#fff;--fg:#1c1c1e;--muted:#6b6b70;--panel:#f4f4f6;--line:#d4d4d8}
@media (prefers-color-scheme:dark){:root{--bg:#161618;--fg:#ececf0;--muted:#a0a0a8;--panel:#232326;--line:#3a3a40}}
html,body{margin:0;height:100%;background:var(--bg);color:var(--fg);font:14px/1.4 system-ui,sans-serif}
#bar{position:fixed;top:0;left:0;right:0;display:flex;flex-wrap:wrap;gap:8px;align-items:center;padding:8px 16px;background:var(--panel);border-bottom:1px solid var(--line);z-index:2}
#bar h1{font-size:15px;margin:0 8px 0 0}#bar .muted{color:var(--muted)}
input[type=search]{padding:4px 8px;border:1px solid var(--line);border-radius:6px;background:var(--bg);color:var(--fg);min-width:160px}
.rel{padding:2px 8px;border:1px solid var(--line);border-radius:12px;cursor:pointer;user-select:none;font-size:12px}
.rel.off{opacity:.35;text-decoration:line-through}
canvas{position:fixed;top:0;left:0;width:100%;height:100%}
#tip{position:fixed;pointer-events:none;background:var(--panel);border:1px solid var(--line);border-radius:6px;padding:6px 8px;font-size:12px;max-width:360px;display:none;z-index:3}
</style></head><body>
<div id="bar"><h1>__TITLE__</h1><span class="muted">__SHOWN__</span><input id="q" type="search" placeholder="find a node"><span id="rels"></span></div>
<canvas id="c"></canvas><div id="tip"></div>
<script>
const D=__DATA__, N=D[0].map((n,i)=>({i,label:n[0],type:n[1],ft:n[2],comm:n[3],deg:n[4],x:0,y:0,vx:0,vy:0})), E=D[1].map(l=>({s:N[l[0]],t:N[l[1]],rel:l[2],conf:l[3],w:l[4]}));
const cv=document.getElementById('c'),cx=cv.getContext('2d'),tip=document.getElementById('tip'),q=document.getElementById('q');
let W,H,sc=1,ox=0,oy=0,hover=null,hidden=new Set(),found=null,alpha=1;
const pal=['#4e79a7','#f28e2b','#e15759','#76b7b2','#59a14f','#edc948','#b07aa1','#ff9da7','#9c755f','#bab0ac','#86bcb6','#d37295'];
function size(){W=cv.width=innerWidth*devicePixelRatio;H=cv.height=innerHeight*devicePixelRatio;cv.style.width=innerWidth+'px';cv.style.height=innerHeight+'px'}
addEventListener('resize',size);size();
N.forEach((n,k)=>{const a=k*2.399963,r=14*Math.sqrt(k+1);n.x=r*Math.cos(a);n.y=r*Math.sin(a)});
const rels=[...new Set(E.map(e=>e.rel))].sort();
rels.forEach(r=>{const b=document.createElement('span');b.className='rel';b.textContent=r;b.onclick=()=>{hidden.has(r)?hidden.delete(r):hidden.add(r);b.classList.toggle('off');alpha=Math.max(alpha,.3)};document.getElementById('rels').appendChild(b)});
function step(){
  const cell=60,g=new Map();
  for(const n of N){const k=Math.floor(n.x/cell)+','+Math.floor(n.y/cell);(g.get(k)||g.set(k,[]).get(k)).push(n)}
  for(const n of N){const cx0=Math.floor(n.x/cell),cy0=Math.floor(n.y/cell);
    for(let a=-1;a<=1;a++)for(let b=-1;b<=1;b++){const c=g.get((cx0+a)+','+(cy0+b));if(!c)continue;
      for(const m of c){if(m===n)continue;let dx=n.x-m.x,dy=n.y-m.y,d=dx*dx+dy*dy+.01;if(d<cell*cell){const f=60/d;n.vx+=dx*f;n.vy+=dy*f}}}}
  for(const e of E){if(hidden.has(e.rel))continue;const dx=e.t.x-e.s.x,dy=e.t.y-e.s.y,d=Math.sqrt(dx*dx+dy*dy)+.01,f=(d-40)*.02*Math.min(2,e.w+.2);
    e.s.vx+=dx/d*f;e.s.vy+=dy/d*f;e.t.vx-=dx/d*f;e.t.vy-=dy/d*f}
  for(const n of N){n.vx-=n.x*.002;n.vy-=n.y*.002;n.x+=n.vx*alpha;n.y+=n.vy*alpha;n.vx*=.6;n.vy*=.6}
  alpha=Math.max(.02,alpha*.992)}
function rad(n){return 3+Math.min(10,Math.sqrt(n.deg))}
function draw(){
  cx.setTransform(1,0,0,1,0,0);cx.clearRect(0,0,W,H);
  cx.setTransform(sc*devicePixelRatio,0,0,sc*devicePixelRatio,W/2+ox*devicePixelRatio,H/2+oy*devicePixelRatio);
  const dark=matchMedia('(prefers-color-scheme:dark)').matches;
  for(const e of E){if(hidden.has(e.rel))continue;
    cx.strokeStyle=e.conf==='EXTRACTED'?(dark?'#8a8a92':'#555'):(dark?'#55555b':'#bbb');cx.lineWidth=(e.conf==='EXTRACTED'?1.2:.7)/sc;
    cx.beginPath();cx.moveTo(e.s.x,e.s.y);cx.lineTo(e.t.x,e.t.y);cx.stroke()}
  for(const n of N){cx.fillStyle=pal[n.comm%pal.length];cx.globalAlpha=found&&!found.has(n)?.15:1;
    cx.beginPath();if(n.type==='file'||n.type==='table'){cx.rect(n.x-rad(n),n.y-rad(n),2*rad(n),2*rad(n))}else if(n.type==='entity'){cx.arc(n.x,n.y,rad(n),0,7)}else{cx.moveTo(n.x,n.y-rad(n));cx.lineTo(n.x+rad(n),n.y);cx.lineTo(n.x,n.y+rad(n));cx.lineTo(n.x-rad(n),n.y)}
    cx.fill();if(n===hover){cx.strokeStyle=dark?'#fff':'#000';cx.lineWidth=2/sc;cx.stroke()}}
  cx.globalAlpha=1}
function loop(){step();draw();requestAnimationFrame(loop)}
loop();
function at(ev){const x=(ev.clientX-innerWidth/2-ox)/sc,y=(ev.clientY-innerHeight/2-oy)/sc;let best=null,bd=1e9;
  for(const n of N){const d=Math.hypot(n.x-x,n.y-y);if(d<rad(n)+4/sc&&d<bd){best=n;bd=d}}return best}
let drag=null;
cv.onmousedown=e=>{drag={x:e.clientX-ox,y:e.clientY-oy}};
addEventListener('mouseup',()=>drag=null);
addEventListener('mousemove',e=>{if(drag){ox=e.clientX-drag.x;oy=e.clientY-drag.y;return}
  hover=at(e);if(hover){const nb=E.filter(x=>!hidden.has(x.rel)&&(x.s===hover||x.t===hover)).length;
    tip.style.display='block';tip.style.left=(e.clientX+12)+'px';tip.style.top=(e.clientY+12)+'px';
    tip.textContent=hover.label+' · '+hover.ft+' · '+nb+' links · community '+hover.comm}else tip.style.display='none'});
cv.onwheel=e=>{e.preventDefault();const k=Math.exp(-e.deltaY*.0015),px=e.clientX-innerWidth/2,py=e.clientY-innerHeight/2;
  ox=px-(px-ox)*k;oy=py-(py-oy)*k;sc*=k};
q.oninput=()=>{const t=q.value.trim().toLowerCase();found=t?new Set(N.filter(n=>n.label.toLowerCase().includes(t))):null};
</script></body></html>
"##;

/// One export, as text.
pub(crate) fn render_export(kg: &KnowledgeGraph, kind: &str) -> Result<String> {
    match kind {
        "graphml" => Ok(render_graphml(kg)),
        "dot" => Ok(render_dot(kg)),
        "cypher" => Ok(render_cypher(kg)),
        "html" => Ok(render_html(kg)),
        "gexf" => Ok(render_gexf(kg)),
        "jsonld" => Ok(render_jsonld(kg)),
        "mermaid" => Ok(render_mermaid(kg)),
        "sqlite" => bail!("the sqlite export is a binary file; use render_export_bytes"),
        other => bail!(
            "unknown export format {other:?} (expected {})",
            EXPORT_FORMATS.join(", ")
        ),
    }
}

/// GEXF 1.2, the format Gephi reads: nodes and links with their
/// attributes. A foreign key or a lineage link is `directed`.
fn render_gexf(kg: &KnowledgeGraph) -> String {
    let degrees = kg.degrees();
    let mut out = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<gexf xmlns=\"http://www.gexf.net/1.2draft\" version=\"1.2\">\n",
        "  <meta>\n    <creator>sniff-rs</creator>\n    <description>",
    ));
    out.push_str(&xml_escape(&format!("Knowledge graph of {}", kg.input)));
    out.push_str(
        "</description>\n  </meta>\n  <graph mode=\"static\" defaultedgetype=\"undirected\">\n",
    );
    out.push_str(concat!(
        "    <attributes class=\"node\">\n",
        "      <attribute id=\"0\" title=\"type\" type=\"string\"/>\n",
        "      <attribute id=\"1\" title=\"file_type\" type=\"string\"/>\n",
        "      <attribute id=\"2\" title=\"source_file\" type=\"string\"/>\n",
        "      <attribute id=\"3\" title=\"community\" type=\"integer\"/>\n",
        "      <attribute id=\"4\" title=\"degree\" type=\"integer\"/>\n",
        "      <attribute id=\"5\" title=\"node_id\" type=\"string\"/>\n",
        "    </attributes>\n",
        "    <attributes class=\"edge\">\n",
        "      <attribute id=\"0\" title=\"relation\" type=\"string\"/>\n",
        "      <attribute id=\"1\" title=\"confidence\" type=\"string\"/>\n",
        "      <attribute id=\"2\" title=\"score\" type=\"double\"/>\n",
        "      <attribute id=\"3\" title=\"evidence\" type=\"string\"/>\n",
        "    </attributes>\n",
        "    <nodes>\n",
    ));
    for (i, n) in kg.nodes.iter().enumerate() {
        out.push_str(&format!(
            "      <node id=\"n{i}\" label=\"{}\">\n        <attvalues>\n",
            xml_escape(&n.label)
        ));
        for (k, v) in [
            (0, n.node_type.as_str().to_string()),
            (1, n.file_type.clone()),
            (2, n.source_file.clone().unwrap_or_default()),
            (3, n.community.to_string()),
            (4, degrees[i].to_string()),
            (5, n.id.clone()),
        ] {
            out.push_str(&format!(
                "          <attvalue for=\"{k}\" value=\"{}\"/>\n",
                xml_escape(&v)
            ));
        }
        out.push_str("        </attvalues>\n      </node>\n");
    }
    out.push_str("    </nodes>\n    <edges>\n");
    for (i, e) in kg.edges.iter().enumerate() {
        out.push_str(&format!(
                "      <edge id=\"e{i}\" source=\"n{}\" target=\"n{}\" type=\"{}\" label=\"{}\" weight=\"{}\">\n        <attvalues>\n",
                e.source,
                e.target,
                if e.directed { "directed" } else { "undirected" },
                e.relation.as_str(),
                round3(e.weight)
            ));
        for (k, v) in [
            (0, e.relation.as_str().to_string()),
            (1, e.confidence.as_str().to_string()),
            (2, round3(e.score).to_string()),
            (3, e.evidence.join("; ")),
        ] {
            out.push_str(&format!(
                "          <attvalue for=\"{k}\" value=\"{}\"/>\n",
                xml_escape(&v)
            ));
        }
        out.push_str("        </attvalues>\n      </edge>\n");
    }
    out.push_str("    </edges>\n  </graph>\n</gexf>\n");
    out
}

/// The IRI of a node or link in the JSON-LD export: a `urn:sniff-rs:`
/// name with everything but unreserved characters percent-encoded.
fn jsonld_iri(kind: &str, id: &str) -> String {
    let mut out = format!("urn:sniff-rs:{kind}:");
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// JSON-LD: each node is a resource typed by what it is; each link is
/// both a plain statement (`source --relation--> target`, a property
/// named for the relation) and a `Link` resource that carries its
/// confidence, score, weight and evidence, so it loads into any RDF
/// store and can be queried with SPARQL.
fn render_jsonld(kg: &KnowledgeGraph) -> String {
    let degrees = kg.degrees();
    let mut ctx = json_support::Map::new();
    ctx.insert("@vocab".to_string(), JsonValue::from("urn:sniff-rs:vocab:"));
    ctx.insert(
        "label".to_string(),
        JsonValue::from("http://www.w3.org/2000/01/rdf-schema#label"),
    );
    for r in Relation::ALL {
        let mut t = json_support::Map::new();
        t.insert(
            "@id".to_string(),
            JsonValue::from(format!("urn:sniff-rs:rel:{}", r.as_str())),
        );
        t.insert("@type".to_string(), JsonValue::from("@id"));
        ctx.insert(r.as_str().to_string(), JsonValue::Object(t));
    }
    let mut graph: Vec<JsonValue> = Vec::new();
    // Statements keyed by source node, in node order.
    let mut statements: Vec<BTreeMap<&str, Vec<JsonValue>>> = vec![BTreeMap::new(); kg.nodes.len()];
    for e in &kg.edges {
        let mut target = json_support::Map::new();
        target.insert(
            "@id".to_string(),
            JsonValue::from(jsonld_iri("node", &kg.nodes[e.target].id)),
        );
        statements[e.source]
            .entry(e.relation.as_str())
            .or_default()
            .push(JsonValue::Object(target));
    }
    for (i, n) in kg.nodes.iter().enumerate() {
        let mut o = json_support::Map::new();
        o.insert(
            "@id".to_string(),
            JsonValue::from(jsonld_iri("node", &n.id)),
        );
        o.insert(
            "@type".to_string(),
            JsonValue::from(match n.node_type {
                NodeType::File => "File",
                NodeType::Table => "Table",
                NodeType::Entity => "Entity",
                NodeType::Schema => "Schema",
                NodeType::Folder => "Folder",
                NodeType::Column => "Column",
                NodeType::Person => "Person",
            }),
        );
        o.insert("label".to_string(), JsonValue::from(n.label.clone()));
        o.insert("nodeId".to_string(), JsonValue::from(n.id.clone()));
        o.insert("fileType".to_string(), JsonValue::from(n.file_type.clone()));
        if let Some(s) = &n.source_file {
            o.insert("sourceFile".to_string(), JsonValue::from(s.clone()));
        }
        o.insert("community".to_string(), JsonValue::from(n.community));
        o.insert("degree".to_string(), JsonValue::from(degrees[i]));
        for (rel, targets) in std::mem::take(&mut statements[i]) {
            o.insert(rel.to_string(), JsonValue::Array(targets));
        }
        graph.push(JsonValue::Object(o));
    }
    for (i, e) in kg.edges.iter().enumerate() {
        let mut o = json_support::Map::new();
        o.insert(
            "@id".to_string(),
            JsonValue::from(jsonld_iri("link", &i.to_string())),
        );
        o.insert("@type".to_string(), JsonValue::from("Link"));
        let iri = |n: usize| {
            let mut m = json_support::Map::new();
            m.insert(
                "@id".to_string(),
                JsonValue::from(jsonld_iri("node", &kg.nodes[n].id)),
            );
            JsonValue::Object(m)
        };
        o.insert("linkSource".to_string(), iri(e.source));
        o.insert("linkTarget".to_string(), iri(e.target));
        o.insert("relation".to_string(), JsonValue::from(e.relation.as_str()));
        o.insert(
            "confidence".to_string(),
            JsonValue::from(e.confidence.as_str()),
        );
        o.insert("score".to_string(), JsonValue::from(round3(e.score)));
        o.insert("weight".to_string(), JsonValue::from(round3(e.weight)));
        o.insert("directed".to_string(), JsonValue::from(e.directed));
        o.insert(
            "evidence".to_string(),
            JsonValue::Array(e.evidence.iter().cloned().map(JsonValue::from).collect()),
        );
        graph.push(JsonValue::Object(o));
    }
    let mut doc = json_support::Map::new();
    doc.insert("@context".to_string(), JsonValue::Object(ctx));
    doc.insert("@graph".to_string(), JsonValue::Array(graph));
    let mut text = json_support::to_pretty_string(&JsonValue::Object(doc));
    text.push('\n');
    text
}

/// Nodes in a Mermaid diagram: more than this and a renderer gives up.
const MERMAID_MAX_NODES: usize = 120;
const MERMAID_MAX_EDGES: usize = 400;

/// Text for a Mermaid label: quotes, `#`, angle brackets and the other
/// characters its parser reads as syntax become numeric entities.
fn mermaid_text(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '"' | '#' | '<' | '>' | '&' | '\\' | '`' | '|' | '[' | ']' | '(' | ')' | '{' | '}'
            | ';' => out.push_str(&format!("#{};", c as u32)),
            '\n' | '\r' | '\t' => out.push(' '),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// A Mermaid flowchart of the most connected part of the graph: up to
/// 120 nodes, by degree, and the links among them (a bigger diagram is
/// not something a renderer or a person can read).
fn render_mermaid(kg: &KnowledgeGraph) -> String {
    let degrees = kg.degrees();
    let mut order: Vec<usize> = (0..kg.nodes.len()).collect();
    order.sort_by(|a, b| degrees[*b].cmp(&degrees[*a]).then_with(|| a.cmp(b)));
    order.truncate(MERMAID_MAX_NODES);
    let mut keep: Vec<usize> = order;
    keep.sort_unstable();
    let kept: HashSet<usize> = keep.iter().copied().collect();
    let mut out = String::from("%% sniff-rs knowledge graph\n");
    if keep.len() < kg.nodes.len() {
        out.push_str(&format!(
            "%% the {} most connected of {} nodes\n",
            keep.len(),
            kg.nodes.len()
        ));
    }
    out.push_str("graph LR\n");
    for &i in &keep {
        let n = &kg.nodes[i];
        let class = n.node_type.as_str();
        out.push_str(&format!(
            "  n{i}[\"{}\"]:::{class}\n",
            mermaid_text(&n.label)
        ));
    }
    let mut written = 0;
    for e in &kg.edges {
        if written >= MERMAID_MAX_EDGES {
            out.push_str("  %% more links were left out\n");
            break;
        }
        if e.source == e.target || !kept.contains(&e.source) || !kept.contains(&e.target) {
            continue;
        }
        let arrow = match (e.directed, e.confidence) {
            (true, Conf::Ambiguous) => "-.->",
            (true, _) => "-->",
            (false, Conf::Ambiguous) => "-.-",
            (false, _) => "---",
        };
        out.push_str(&format!(
            "  n{} {arrow}|\"{}\"| n{}\n",
            e.source,
            e.relation.as_str(),
            e.target
        ));
        written += 1;
    }
    for (class, fill) in [
        ("file", "#4e79a7"),
        ("table", "#59a14f"),
        ("entity", "#f28e2b"),
        ("schema", "#b07aa1"),
        ("folder", "#bab0ac"),
        ("column", "#76b7b2"),
        ("person", "#e15759"),
    ] {
        out.push_str(&format!("  classDef {class} fill:{fill},color:#fff\n"));
    }
    out
}

/// A SQLite database of the graph: `nodes`, `links`, `evidence` and
/// `communities` tables, a `link_names` view, and `meta`.
fn render_sqlite(kg: &KnowledgeGraph) -> Result<Vec<u8>> {
    use sqlite_writer::{Table, Val};
    let degrees = kg.degrees();
    let text = |s: &str| Val::Text(s.to_string());
    let mut meta_rows = Vec::new();
    for (i, (k, v)) in [
        (
            "generator",
            format!("sniff-rs {}", env!("CARGO_PKG_VERSION")),
        ),
        ("graph_version", GRAPH_JSON_VERSION.to_string()),
        ("input", kg.input.clone()),
        ("nodes", kg.nodes.len().to_string()),
        ("links", kg.edges.len().to_string()),
        ("communities", kg.communities.len().to_string()),
    ]
    .iter()
    .enumerate()
    {
        meta_rows.push((i as i64 + 1, vec![text(k), text(v)]));
    }
    let node_rows = kg
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let attrs = JsonValue::Object(n.attrs.clone()).to_string();
            (
                i as i64 + 1,
                vec![
                    Val::Null, // id: the rowid
                    text(&n.id),
                    text(&n.label),
                    text(n.node_type.as_str()),
                    text(&n.file_type),
                    n.source_file.as_deref().map_or(Val::Null, text),
                    Val::Int(n.community as i64),
                    Val::Int(degrees[i] as i64),
                    text(&attrs),
                ],
            )
        })
        .collect();
    let mut link_rows = Vec::new();
    let mut evidence_rows = Vec::new();
    for (i, e) in kg.edges.iter().enumerate() {
        link_rows.push((
            i as i64 + 1,
            vec![
                Val::Null,
                Val::Int(e.source as i64 + 1),
                Val::Int(e.target as i64 + 1),
                text(e.relation.as_str()),
                text(e.confidence.as_str()),
                Val::Real(round3(e.score)),
                Val::Real(round3(e.weight)),
                Val::Int(i64::from(e.directed)),
                text(e.provenance.as_str()),
                e.by.as_deref().map_or(Val::Null, text),
                e.label.as_deref().map_or(Val::Null, text),
            ],
        ));
        for (k, line) in e.evidence.iter().enumerate() {
            evidence_rows.push((
                evidence_rows.len() as i64 + 1,
                vec![Val::Int(i as i64 + 1), Val::Int(k as i64 + 1), text(line)],
            ));
        }
    }
    let community_rows = kg
        .communities
        .iter()
        .enumerate()
        .map(|(i, c)| {
            (
                i as i64 + 1,
                vec![Val::Null, text(&c.label), Val::Int(c.members.len() as i64)],
            )
        })
        .collect();
    let tables = vec![
            Table {
                name: "meta".into(),
                sql: "CREATE TABLE meta (key TEXT, value TEXT)".into(),
                rows: meta_rows,
            },
            Table {
                name: "nodes".into(),
                sql: "CREATE TABLE nodes (id INTEGER PRIMARY KEY, node_id TEXT, label TEXT, type TEXT, file_type TEXT, source_file TEXT, community INTEGER, degree INTEGER, attrs TEXT)".into(),
                rows: node_rows,
            },
            Table {
                name: "links".into(),
                sql: "CREATE TABLE links (id INTEGER PRIMARY KEY, source INTEGER, target INTEGER, relation TEXT, confidence TEXT, score REAL, weight REAL, directed INTEGER, provenance TEXT, by_who TEXT, label TEXT)".into(),
                rows: link_rows,
            },
            Table {
                name: "evidence".into(),
                sql: "CREATE TABLE evidence (link INTEGER, seq INTEGER, text TEXT)".into(),
                rows: evidence_rows,
            },
            Table {
                name: "communities".into(),
                sql: "CREATE TABLE communities (id INTEGER PRIMARY KEY, label TEXT, size INTEGER)".into(),
                rows: community_rows,
            },
        ];
    let views = vec![(
            "link_names".to_string(),
            "CREATE VIEW link_names AS SELECT l.id AS id, s.node_id AS source, t.node_id AS target, l.relation AS relation, l.confidence AS confidence, l.score AS score, l.directed AS directed FROM links l JOIN nodes s ON s.id = l.source JOIN nodes t ON t.id = l.target".to_string(),
        )];
    sqlite_writer::write_database(&tables, &views)
}

/// An export as bytes: text for every format but SQLite.
pub(crate) fn render_export_bytes(kg: &KnowledgeGraph, kind: &str) -> Result<Vec<u8>> {
    if kind == "sqlite" {
        render_sqlite(kg)
    } else {
        Ok(render_export(kg, kind)?.into_bytes())
    }
}

// ---- search, neighbors, subgraph, communities ----

/// Terms of a text for `search`: runs of letters and digits, lower case
/// (`order_id` is `order` and `id`); a run of a script written without
/// spaces is cut into overlapping character pairs, a lone character
/// standing for itself. A term followed by `*` in a query is a prefix.
pub(crate) fn search_tokens(text: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_alphanumeric() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_alphanumeric() {
            i += 1;
        }
        let prefix = chars.get(i) == Some(&'*');
        // Cut the run into words of one kind: spaceless script or not.
        let mut j = start;
        while j < i {
            let spaceless = content_scan::spaceless_script(chars[j]);
            let mut k = j;
            while k < i && content_scan::spaceless_script(chars[k]) == spaceless {
                k += 1;
            }
            let last_piece = k == i;
            if spaceless {
                let run = &chars[j..k];
                if run.len() == 1 {
                    out.push((run[0].to_string(), prefix && last_piece));
                } else {
                    for w in run.windows(2) {
                        out.push((w.iter().collect(), false));
                    }
                }
            } else {
                let word: String = chars[j..k].iter().flat_map(|c| c.to_lowercase()).collect();
                out.push((word, prefix && last_piece));
            }
            j = k;
        }
    }
    out
}

const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
/// The searched fields of a node and how much a word in each counts.
const SEARCH_FIELDS: [(&str, f64); 5] = [
    ("label", 4.0),
    ("id", 3.0),
    ("terms", 2.0),
    ("kind", 1.0),
    ("community", 0.5),
];

pub(crate) struct SearchHit {
    pub(crate) node: usize,
    pub(crate) score: f64,
    pub(crate) fields: Vec<&'static str>,
}

fn node_search_fields(kg: &KnowledgeGraph, i: usize) -> [String; 5] {
    let n = &kg.nodes[i];
    let list = |key: &str| -> String {
        n.attrs
            .get(key)
            .and_then(JsonValue::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
    };
    let terms = format!(
        "{} {} {}",
        list("top_terms"),
        list("column_names"),
        list("columns")
    );
    let kind = format!(
        "{} {} {}",
        n.node_type.as_str(),
        n.file_type,
        attr_str(n, "entity_kind").unwrap_or("")
    );
    [
        n.label.clone(),
        n.id.clone(),
        terms,
        kind,
        kg.communities
            .get(n.community)
            .map(|c| c.label.clone())
            .unwrap_or_default(),
    ]
}

/// Ranks the nodes of the graph for a query with BM25 over weighted
/// fields (label, id, words and column names, kind, community label):
/// the formula of SQLite's FTS5 `bm25()`, `k1 = 1.2`, `b = 0.75`, a
/// word's idf `ln((N - n + 0.5) / (n + 0.5))` floored at 1e-6, the
/// frequency of a word the sum of its counts times the weight of the
/// field, the length the number of words in all fields. A node needs at
/// least one query word; the best come first.
pub(crate) fn search(
    kg: &KnowledgeGraph,
    query: &str,
    only: Option<NodeType>,
    top: usize,
) -> Vec<SearchHit> {
    let mut terms: Vec<(String, bool)> = Vec::new();
    for t in search_tokens(query) {
        if !terms.contains(&t) {
            terms.push(t);
        }
    }
    if terms.is_empty() || kg.nodes.is_empty() {
        return Vec::new();
    }
    let n_docs = kg.nodes.len();
    // Word counts per field, for every node.
    let mut docs: Vec<[HashMap<String, u32>; 5]> = Vec::with_capacity(n_docs);
    let mut lengths: Vec<f64> = Vec::with_capacity(n_docs);
    for i in 0..n_docs {
        let fields = node_search_fields(kg, i);
        let mut maps: [HashMap<String, u32>; 5] = Default::default();
        let mut len = 0usize;
        for (f, text) in fields.iter().enumerate() {
            for (w, _) in search_tokens(text) {
                *maps[f].entry(w).or_insert(0) += 1;
                len += 1;
            }
        }
        docs.push(maps);
        lengths.push(len as f64);
    }
    let avg = lengths.iter().sum::<f64>() / n_docs as f64;
    let mut scores = vec![0.0f64; n_docs];
    let mut hit_fields: Vec<[bool; 5]> = vec![[false; 5]; n_docs];
    for (term, prefix) in &terms {
        let count_in = |map: &HashMap<String, u32>| -> u32 {
            if *prefix {
                map.iter()
                    .filter(|(w, _)| w.starts_with(term.as_str()))
                    .map(|(_, c)| *c)
                    .sum()
            } else {
                map.get(term.as_str()).copied().unwrap_or(0)
            }
        };
        let mut weighted = vec![0.0f64; n_docs];
        let mut with_hit = 0usize;
        for (d, maps) in docs.iter().enumerate() {
            let mut tf = 0.0;
            for (f, map) in maps.iter().enumerate() {
                let c = count_in(map);
                if c > 0 {
                    tf += f64::from(c) * SEARCH_FIELDS[f].1;
                    hit_fields[d][f] = true;
                }
            }
            if tf > 0.0 {
                weighted[d] = tf;
                with_hit += 1;
            }
        }
        if with_hit == 0 {
            continue;
        }
        let mut idf = ((n_docs - with_hit) as f64 + 0.5) / (with_hit as f64 + 0.5);
        idf = idf.ln();
        if idf <= 0.0 {
            idf = 1e-6;
        }
        for d in 0..n_docs {
            if weighted[d] > 0.0 {
                let tf = weighted[d];
                scores[d] += idf * (tf * (BM25_K1 + 1.0))
                    / (tf + BM25_K1 * (1.0 - BM25_B + BM25_B * lengths[d] / avg));
            }
        }
    }
    let mut hits: Vec<SearchHit> = (0..n_docs)
        .filter(|&d| scores[d] > 0.0 && only.is_none_or(|t| kg.nodes[d].node_type == t))
        .map(|d| SearchHit {
            node: d,
            score: scores[d],
            fields: SEARCH_FIELDS
                .iter()
                .enumerate()
                .filter(|(f, _)| hit_fields[d][*f])
                .map(|(_, (name, _))| *name)
                .collect(),
        })
        .collect();
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.node.cmp(&b.node))
    });
    hits.truncate(top);
    hits
}

pub(crate) fn render_search(
    kg: &KnowledgeGraph,
    query: &str,
    hits: &[SearchHit],
    format: &GraphFormat,
) -> String {
    match format {
        GraphFormat::Json => {
            let mut doc = json_support::Map::new();
            doc.insert("query".to_string(), JsonValue::from(query));
            doc.insert("count".to_string(), JsonValue::from(hits.len()));
            doc.insert(
                "results".to_string(),
                JsonValue::Array(
                    hits.iter()
                        .enumerate()
                        .map(|(rank, h)| {
                            let n = &kg.nodes[h.node];
                            let mut m = json_support::Map::new();
                            m.insert("rank".to_string(), JsonValue::from(rank + 1));
                            m.insert("score".to_string(), JsonValue::from(h.score));
                            m.insert("id".to_string(), JsonValue::from(n.id.clone()));
                            m.insert("label".to_string(), JsonValue::from(n.label.clone()));
                            m.insert("type".to_string(), JsonValue::from(n.node_type.as_str()));
                            m.insert(
                                "file_type".to_string(),
                                JsonValue::from(n.file_type.clone()),
                            );
                            m.insert("community".to_string(), JsonValue::from(n.community));
                            m.insert(
                                "matched_fields".to_string(),
                                JsonValue::Array(
                                    h.fields.iter().map(|f| JsonValue::from(*f)).collect(),
                                ),
                            );
                            JsonValue::Object(m)
                        })
                        .collect(),
                ),
            );
            let mut text = json_support::to_pretty_string(&JsonValue::Object(doc));
            text.push('\n');
            text
        }
        GraphFormat::Md => {
            let mut out = format!("# Search: {query}\n\n");
            if hits.is_empty() {
                out.push_str("Nothing matches.\n");
                return out;
            }
            out.push_str(
                "| # | Score | Node | Type | Community | Matched in |\n|---|---|---|---|---|---|\n",
            );
            for (rank, h) in hits.iter().enumerate() {
                let n = &kg.nodes[h.node];
                out.push_str(&format!(
                    "| {} | {:.3} | {} | {} | {} | {} |\n",
                    rank + 1,
                    h.score,
                    node_ref(n),
                    n.node_type.as_str(),
                    n.community,
                    h.fields.join(", ")
                ));
            }
            out
        }
    }
}

/// The nodes within `depth` links of `start` over every link: the
/// distance, the neighbor one step closer it was reached from, and the
/// links between the two.
pub(crate) fn render_neighbors(
    kg: &KnowledgeGraph,
    start: usize,
    depth: usize,
    format: &GraphFormat,
) -> String {
    let inc = kg.incidence();
    let mut dist: HashMap<usize, (usize, usize)> = HashMap::new(); // node -> (distance, parent)
    dist.insert(start, (0, start));
    let mut order: Vec<usize> = Vec::new();
    let mut frontier = vec![start];
    for d in 1..=depth {
        let mut next: Vec<usize> = Vec::new();
        for &node in &frontier {
            let mut around: Vec<usize> = inc[node]
                .iter()
                .filter_map(|&ei| {
                    let e = &kg.edges[ei];
                    (e.source != e.target).then_some(if e.source == node {
                        e.target
                    } else {
                        e.source
                    })
                })
                .collect();
            around.sort_by(|a, b| kg.nodes[*a].id.cmp(&kg.nodes[*b].id));
            around.dedup();
            for other in around {
                if let std::collections::hash_map::Entry::Vacant(v) = dist.entry(other) {
                    v.insert((d, node));
                    order.push(other);
                    next.push(other);
                }
            }
        }
        frontier = next;
    }
    order.sort_by(|a, b| {
        dist[a]
            .0
            .cmp(&dist[b].0)
            .then_with(|| kg.nodes[*a].id.cmp(&kg.nodes[*b].id))
    });
    let links_between = |a: usize,
                         b: usize|
     -> Vec<(&'static str, &'static str, &'static str, f64)> {
        let mut v: Vec<(&'static str, &'static str, &'static str, f64)> = inc[a]
            .iter()
            .filter_map(|&ei| {
                let e = &kg.edges[ei];
                let touches = (e.source == a && e.target == b) || (e.source == b && e.target == a);
                touches.then(|| {
                    let direction = if !e.directed {
                        "--"
                    } else if e.source == b {
                        // From the neighbor's side: a link b -> a points at the parent.
                        "<-"
                    } else {
                        "->"
                    };
                    (
                        e.relation.as_str(),
                        direction,
                        e.confidence.as_str(),
                        e.score,
                    )
                })
            })
            .collect();
        v.sort_by(|x, y| {
            y.3.partial_cmp(&x.3)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(x.0.cmp(y.0))
        });
        v
    };
    match format {
        GraphFormat::Json => {
            let mut doc = json_support::Map::new();
            doc.insert("node".to_string(), node_json(kg, start, inc[start].len()));
            doc.insert("depth".to_string(), JsonValue::from(depth));
            doc.insert("count".to_string(), JsonValue::from(order.len()));
            doc.insert(
                "neighbors".to_string(),
                JsonValue::Array(
                    order
                        .iter()
                        .map(|&o| {
                            let (d, parent) = dist[&o];
                            let mut m = json_support::Map::new();
                            m.insert("id".to_string(), JsonValue::from(kg.nodes[o].id.clone()));
                            m.insert(
                                "label".to_string(),
                                JsonValue::from(kg.nodes[o].label.clone()),
                            );
                            m.insert(
                                "type".to_string(),
                                JsonValue::from(kg.nodes[o].node_type.as_str()),
                            );
                            m.insert("distance".to_string(), JsonValue::from(d));
                            m.insert(
                                "via".to_string(),
                                JsonValue::from(kg.nodes[parent].id.clone()),
                            );
                            m.insert(
                                "links".to_string(),
                                JsonValue::Array(
                                    links_between(parent, o)
                                        .into_iter()
                                        .map(|(rel, dir, conf, score)| {
                                            let mut l = json_support::Map::new();
                                            l.insert("relation".to_string(), JsonValue::from(rel));
                                            // Seen from the parent: "->" the parent points at this node.
                                            l.insert("direction".to_string(), JsonValue::from(dir));
                                            l.insert(
                                                "confidence".to_string(),
                                                JsonValue::from(conf),
                                            );
                                            l.insert(
                                                "score".to_string(),
                                                JsonValue::from(round3(score)),
                                            );
                                            JsonValue::Object(l)
                                        })
                                        .collect(),
                                ),
                            );
                            JsonValue::Object(m)
                        })
                        .collect(),
                ),
            );
            let mut text = json_support::to_pretty_string(&JsonValue::Object(doc));
            text.push('\n');
            text
        }
        GraphFormat::Md => {
            let mut out = format!(
                "# Neighbors of {}\n\n{} node(s) within {} link(s):\n\n",
                node_ref(&kg.nodes[start]),
                order.len(),
                depth
            );
            if order.is_empty() {
                return out;
            }
            out.push_str("| Distance | Node | Type | Via | Links |\n|---|---|---|---|---|\n");
            for &o in order.iter().take(MAX_TOC_ENTRIES * 4) {
                let (d, parent) = dist[&o];
                let links = links_between(parent, o)
                    .iter()
                    .map(|(rel, dir, conf, _)| format!("{rel} {dir} ({})", conf.to_lowercase()))
                    .collect::<Vec<_>>()
                    .join("; ");
                out.push_str(&format!(
                    "| {d} | {} | {} | {} | {links} |\n",
                    node_ref(&kg.nodes[o]),
                    kg.nodes[o].node_type.as_str(),
                    if d == 1 {
                        String::new()
                    } else {
                        node_ref(&kg.nodes[parent])
                    },
                ));
            }
            if order.len() > MAX_TOC_ENTRIES * 4 {
                out.push_str(&format!(
                    "\n…and {} more (use --output-format json for all)\n",
                    order.len() - MAX_TOC_ENTRIES * 4
                ));
            }
            out
        }
    }
}

/// The part of the graph within `depth` links of the seed nodes: every
/// node reached and every link between two of them, as a graph of its own
/// (communities kept and renumbered, degrees recounted).
pub(crate) fn subgraph(kg: &KnowledgeGraph, seeds: &[usize], depth: usize) -> KnowledgeGraph {
    let inc = kg.incidence();
    let mut keep: Vec<bool> = vec![false; kg.nodes.len()];
    let mut frontier: Vec<usize> = Vec::new();
    for &s in seeds {
        if !keep[s] {
            keep[s] = true;
            frontier.push(s);
        }
    }
    for _ in 0..depth {
        let mut next = Vec::new();
        for &node in &frontier {
            for &ei in &inc[node] {
                let e = &kg.edges[ei];
                let other = if e.source == node { e.target } else { e.source };
                if !keep[other] {
                    keep[other] = true;
                    next.push(other);
                }
            }
        }
        frontier = next;
    }
    let mut new_index: Vec<Option<usize>> = vec![None; kg.nodes.len()];
    let mut nodes: Vec<KgNode> = Vec::new();
    let mut comm_map: BTreeMap<usize, usize> = BTreeMap::new();
    for (i, n) in kg.nodes.iter().enumerate() {
        if keep[i] {
            new_index[i] = Some(nodes.len());
            let next_id = comm_map.len();
            let community = *comm_map.entry(n.community).or_insert(next_id);
            let copy = KgNode {
                id: n.id.clone(),
                label: n.label.clone(),
                node_type: n.node_type,
                file_type: n.file_type.clone(),
                source_file: n.source_file.clone(),
                attrs: n.attrs.clone(),
                community,
            };
            nodes.push(copy);
        }
    }
    let edges: Vec<KgEdge> = kg
        .edges
        .iter()
        .filter_map(|e| {
            let (s, t) = (new_index[e.source]?, new_index[e.target]?);
            Some(KgEdge {
                source: s,
                target: t,
                relation: e.relation,
                confidence: e.confidence,
                score: e.score,
                weight: e.weight,
                evidence: e.evidence.clone(),
                directed: e.directed,
                provenance: e.provenance,
                by: e.by.clone(),
                label: e.label.clone(),
            })
        })
        .collect();
    // Communities in the order they were first met; labels as they were.
    let mut order: Vec<(usize, usize)> = comm_map.iter().map(|(old, new)| (*new, *old)).collect();
    order.sort();
    let mut communities: Vec<Community> = order
        .iter()
        .map(|(_, old)| Community {
            label: kg
                .communities
                .get(*old)
                .map(|c| c.label.clone())
                .unwrap_or_default(),
            members: Vec::new(),
        })
        .collect();
    for (i, n) in nodes.iter().enumerate() {
        communities[n.community].members.push(i);
    }
    let mut sub = KnowledgeGraph {
        input: format!("{} (around {} node(s))", kg.input, seeds.len()),
        nodes,
        edges,
        communities,
        unresolved_references: 0,
        unlinked: Vec::new(),
    };
    let degrees = sub.degrees();
    for (n, d) in sub.nodes.iter_mut().zip(degrees) {
        n.attrs.insert("degree".to_string(), JsonValue::from(d));
    }
    sub
}

/// Modularity of the communities over the weighted links (parallel links
/// add up, self links are ignored): the share of link weight inside
/// communities minus what a random graph with the same degrees would
/// have.
pub(crate) fn modularity(kg: &KnowledgeGraph) -> f64 {
    let mut strength = vec![0.0f64; kg.nodes.len()];
    let mut total = 0.0;
    let mut inside: BTreeMap<usize, f64> = BTreeMap::new();
    for e in &kg.edges {
        if e.source == e.target {
            continue;
        }
        strength[e.source] += e.weight;
        strength[e.target] += e.weight;
        total += e.weight;
        if kg.nodes[e.source].community == kg.nodes[e.target].community {
            *inside.entry(kg.nodes[e.source].community).or_insert(0.0) += e.weight;
        }
    }
    if total == 0.0 {
        return 0.0;
    }
    // Ordered, so the floating-point sum is the same on every run.
    let mut by_comm: BTreeMap<usize, f64> = BTreeMap::new();
    for (i, n) in kg.nodes.iter().enumerate() {
        *by_comm.entry(n.community).or_insert(0.0) += strength[i];
    }
    by_comm
        .iter()
        .map(|(c, d)| inside.get(c).copied().unwrap_or(0.0) / total - (d / (2.0 * total)).powi(2))
        .sum()
}

pub(crate) fn render_communities(
    kg: &KnowledgeGraph,
    top: Option<usize>,
    members: bool,
    format: &GraphFormat,
) -> String {
    let degrees = kg.degrees();
    let n_comm = kg.communities.len();
    let mut internal = vec![0usize; n_comm];
    let mut boundary = vec![0usize; n_comm];
    let mut bridges: Vec<BTreeMap<usize, usize>> = vec![BTreeMap::new(); n_comm];
    for e in &kg.edges {
        if e.source == e.target {
            continue;
        }
        let (a, b) = (kg.nodes[e.source].community, kg.nodes[e.target].community);
        if a == b {
            internal[a] += 1;
        } else {
            boundary[a] += 1;
            boundary[b] += 1;
            *bridges[a].entry(b).or_insert(0) += 1;
            *bridges[b].entry(a).or_insert(0) += 1;
        }
    }
    let mut order: Vec<usize> = (0..n_comm).collect();
    order.sort_by(|a, b| {
        kg.communities[*b]
            .members
            .len()
            .cmp(&kg.communities[*a].members.len())
            .then_with(|| a.cmp(b))
    });
    let shown = top.unwrap_or(order.len()).min(order.len());
    let q = modularity(kg);
    let hubs = |c: usize| -> Vec<usize> {
        let mut m = kg.communities[c].members.clone();
        m.sort_by(|a, b| degrees[*b].cmp(&degrees[*a]).then_with(|| a.cmp(b)));
        m.truncate(3);
        m
    };
    let words = |c: usize| -> Vec<String> {
        let mut count: HashMap<&str, usize> = HashMap::new();
        for &m in &kg.communities[c].members {
            if let Some(a) = kg.nodes[m]
                .attrs
                .get("top_terms")
                .and_then(JsonValue::as_array)
            {
                for w in a.iter().filter_map(JsonValue::as_str) {
                    *count.entry(w).or_insert(0) += 1;
                }
            }
        }
        let mut v: Vec<(&str, usize)> = count.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        v.into_iter().take(8).map(|(w, _)| w.to_string()).collect()
    };
    let cohesion = |c: usize| -> f64 {
        let total = internal[c] + boundary[c];
        if total == 0 {
            1.0
        } else {
            internal[c] as f64 / total as f64
        }
    };
    match format {
        GraphFormat::Json => {
            let mut doc = json_support::Map::new();
            doc.insert("communities".to_string(), JsonValue::from(n_comm));
            doc.insert("modularity".to_string(), JsonValue::from(q));
            let list: Vec<JsonValue> = order
                .iter()
                .take(shown)
                .map(|&c| {
                    let com = &kg.communities[c];
                    let mut m = json_support::Map::new();
                    m.insert("id".to_string(), JsonValue::from(c));
                    m.insert("label".to_string(), JsonValue::from(com.label.clone()));
                    m.insert("size".to_string(), JsonValue::from(com.members.len()));
                    m.insert(
                        "composition".to_string(),
                        counts_json(&composition(kg, &com.members)),
                    );
                    m.insert("internal_links".to_string(), JsonValue::from(internal[c]));
                    m.insert("boundary_links".to_string(), JsonValue::from(boundary[c]));
                    m.insert("cohesion".to_string(), JsonValue::from(round3(cohesion(c))));
                    m.insert(
                        "hubs".to_string(),
                        JsonValue::Array(
                            hubs(c)
                                .into_iter()
                                .map(|h| JsonValue::from(kg.nodes[h].id.clone()))
                                .collect(),
                        ),
                    );
                    m.insert(
                        "top_terms".to_string(),
                        JsonValue::Array(words(c).into_iter().map(JsonValue::from).collect()),
                    );
                    let mut bridged: Vec<(&usize, &usize)> = bridges[c].iter().collect();
                    bridged.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                    m.insert(
                        "linked_communities".to_string(),
                        JsonValue::Array(
                            bridged
                                .into_iter()
                                .take(5)
                                .map(|(other, links)| {
                                    let mut o = json_support::Map::new();
                                    o.insert("id".to_string(), JsonValue::from(*other));
                                    o.insert("links".to_string(), JsonValue::from(*links));
                                    JsonValue::Object(o)
                                })
                                .collect(),
                        ),
                    );
                    if members {
                        m.insert(
                            "members".to_string(),
                            JsonValue::Array(
                                com.members
                                    .iter()
                                    .map(|i| JsonValue::from(kg.nodes[*i].id.clone()))
                                    .collect(),
                            ),
                        );
                    }
                    JsonValue::Object(m)
                })
                .collect();
            doc.insert("list".to_string(), JsonValue::Array(list));
            let mut text = json_support::to_pretty_string(&JsonValue::Object(doc));
            text.push('\n');
            text
        }
        GraphFormat::Md => {
            let mut out = format!(
                "# Communities\n\n{n_comm} communities, modularity {q:.3}. Cohesion is the share of a community's links that stay inside it.\n\n"
            );
            out.push_str(
                "| ID | Community | Size | Cohesion | Hubs | Words |\n|---|---|---|---|---|---|\n",
            );
            for &c in order.iter().take(shown) {
                out.push_str(&format!(
                    "| {c} | {} | {} | {:.2} | {} | {} |\n",
                    md(&kg.communities[c].label),
                    kg.communities[c].members.len(),
                    cohesion(c),
                    hubs(c)
                        .iter()
                        .map(|h| node_ref(&kg.nodes[*h]))
                        .collect::<Vec<_>>()
                        .join(", "),
                    words(c).join(", ")
                ));
            }
            if members {
                for &c in order.iter().take(shown) {
                    out.push_str(&format!(
                        "\n## {} (community {c})\n\n",
                        md(&kg.communities[c].label)
                    ));
                    for &i in kg.communities[c].members.iter().take(40) {
                        out.push_str(&format!("- {}\n", node_ref(&kg.nodes[i])));
                    }
                    if kg.communities[c].members.len() > 40 {
                        out.push_str(&format!(
                            "- …and {} more\n",
                            kg.communities[c].members.len() - 40
                        ));
                    }
                }
            }
            out
        }
    }
}

// ---- Query filters ----

/// Which links a query looks at: only some relations, only links at
/// least as sure as a confidence tier, only links scoring at least
/// so much. The graph is trimmed before the query runs, so every
/// answer - what a node connects to, the route between two nodes,
/// importance, cut nodes - is about the links that were kept.
#[derive(Default, Clone)]
pub(crate) struct GraphFilter {
    pub(crate) relations: Option<Vec<Relation>>,
    /// The weakest tier kept: `Extracted` keeps only extracted links,
    /// `Inferred` keeps extracted and inferred.
    pub(crate) min_confidence: Option<Conf>,
    pub(crate) min_score: Option<f64>,
}

impl GraphFilter {
    pub(crate) fn is_default(&self) -> bool {
        self.relations.is_none() && self.min_confidence.is_none() && self.min_score.is_none()
    }

    /// A comma-separated list of relation names (`joins,references`).
    pub(crate) fn parse_relations(list: &str) -> Result<Vec<Relation>> {
        let mut out = Vec::new();
        for name in list.split(',') {
            let name = name.trim().to_ascii_lowercase();
            if name.is_empty() {
                continue;
            }
            match Relation::parse(&name) {
                Some(r) => {
                    if !out.contains(&r) {
                        out.push(r);
                    }
                }
                None => bail!(
                    "unknown relation {name:?} (expected {})",
                    Relation::ALL
                        .iter()
                        .map(|r| r.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        }
        Ok(out)
    }

    pub(crate) fn apply(&self, kg: &mut KnowledgeGraph) {
        if self.is_default() {
            return;
        }
        kg.edges.retain(|e| {
            self.relations
                .as_ref()
                .is_none_or(|rs| rs.contains(&e.relation))
                && self.min_confidence.is_none_or(|c| e.confidence <= c)
                && self.min_score.is_none_or(|m| e.score >= m)
        });
    }
}

// ---- Graph drift ----

/// What changed between two builds of a graph.
pub(crate) struct GraphDiff {
    pub(crate) nodes_added: Vec<String>,
    pub(crate) nodes_removed: Vec<String>,
    /// (source, target, relation, confidence, evidence)
    pub(crate) links_added: Vec<(String, String, String, String, String)>,
    pub(crate) links_removed: Vec<(String, String, String, String, String)>,
    /// (source, target, relation, old, new) where a link's confidence
    /// or score moved.
    pub(crate) links_changed: Vec<(String, String, String, String, String)>,
    /// (node, old community label, new community label) for files
    /// whose group changed.
    pub(crate) moved: Vec<(String, String, String)>,
    pub(crate) became_isolated: Vec<String>,
    pub(crate) no_longer_isolated: Vec<String>,
    pub(crate) relation_counts: Vec<(String, usize, usize)>,
    pub(crate) communities: (usize, usize),
}

impl GraphDiff {
    pub(crate) fn is_empty(&self) -> bool {
        self.nodes_added.is_empty()
            && self.nodes_removed.is_empty()
            && self.links_added.is_empty()
            && self.links_removed.is_empty()
            && self.links_changed.is_empty()
            && self.moved.is_empty()
    }
}

type LinkKey = (String, String, Relation);

fn link_map(kg: &KnowledgeGraph) -> BTreeMap<LinkKey, &KgEdge> {
    let mut out = BTreeMap::new();
    for e in &kg.edges {
        let (a, b) = (&kg.nodes[e.source].id, &kg.nodes[e.target].id);
        let key = if a <= b {
            (a.clone(), b.clone(), e.relation)
        } else {
            (b.clone(), a.clone(), e.relation)
        };
        out.entry(key).or_insert(e);
    }
    out
}

/// Compares two knowledge graphs: nodes and links gained and lost,
/// links whose confidence or score moved, files that changed group,
/// and files that gained or lost every link.
pub(crate) fn diff_graphs(old: &KnowledgeGraph, new: &KnowledgeGraph) -> GraphDiff {
    let old_ids: HashMap<&str, usize> = old
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let new_ids: HashMap<&str, usize> = new
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let mut d = GraphDiff {
        nodes_added: new
            .nodes
            .iter()
            .filter(|n| !old_ids.contains_key(n.id.as_str()))
            .map(|n| n.id.clone())
            .collect(),
        nodes_removed: old
            .nodes
            .iter()
            .filter(|n| !new_ids.contains_key(n.id.as_str()))
            .map(|n| n.id.clone())
            .collect(),
        links_added: Vec::new(),
        links_removed: Vec::new(),
        links_changed: Vec::new(),
        moved: Vec::new(),
        became_isolated: Vec::new(),
        no_longer_isolated: Vec::new(),
        relation_counts: Vec::new(),
        communities: (old.communities.len(), new.communities.len()),
    };
    let (lo, ln) = (link_map(old), link_map(new));
    let brief = |e: &KgEdge| e.evidence.first().cloned().unwrap_or_default();
    for (k, e) in &ln {
        match lo.get(k) {
            None => d.links_added.push((
                k.0.clone(),
                k.1.clone(),
                k.2.as_str().to_string(),
                e.confidence.as_str().to_string(),
                brief(e),
            )),
            Some(o) => {
                if o.confidence != e.confidence || (o.score - e.score).abs() >= 0.1 {
                    d.links_changed.push((
                        k.0.clone(),
                        k.1.clone(),
                        k.2.as_str().to_string(),
                        format!("{} {:.2}", o.confidence.as_str(), o.score),
                        format!("{} {:.2}", e.confidence.as_str(), e.score),
                    ));
                }
            }
        }
    }
    for (k, e) in &lo {
        if !ln.contains_key(k) {
            d.links_removed.push((
                k.0.clone(),
                k.1.clone(),
                k.2.as_str().to_string(),
                e.confidence.as_str().to_string(),
                brief(e),
            ));
        }
    }
    for r in Relation::ALL {
        let (a, b) = (
            old.edges.iter().filter(|e| e.relation == r).count(),
            new.edges.iter().filter(|e| e.relation == r).count(),
        );
        if a != 0 || b != 0 {
            d.relation_counts.push((r.as_str().to_string(), a, b));
        }
    }
    // A file's group: each old community is matched to the new one it
    // overlaps most (by shared node ids); a file moved when its new
    // community is not its old community's match.
    let mut overlap: HashMap<(usize, usize), usize> = HashMap::new();
    for (i, n) in old.nodes.iter().enumerate() {
        let _ = i;
        if let Some(&j) = new_ids.get(n.id.as_str()) {
            *overlap
                .entry((n.community, new.nodes[j].community))
                .or_insert(0) += 1;
        }
    }
    let mut best: HashMap<usize, (usize, usize)> = HashMap::new();
    for (&(oc, nc), &count) in &overlap {
        let slot = best.entry(oc).or_insert((nc, count));
        if count > slot.1 || (count == slot.1 && nc < slot.0) {
            *slot = (nc, count);
        }
    }
    for n in &old.nodes {
        if n.node_type != NodeType::File {
            continue;
        }
        let Some(&j) = new_ids.get(n.id.as_str()) else {
            continue;
        };
        let nn = &new.nodes[j];
        if best.get(&n.community).map(|b| b.0) != Some(nn.community) {
            d.moved.push((
                n.id.clone(),
                old.communities[n.community].label.clone(),
                new.communities[nn.community].label.clone(),
            ));
        }
    }
    let (dold, dnew) = (old.content_degrees(), new.content_degrees());
    for n in &old.nodes {
        if n.node_type != NodeType::File {
            continue;
        }
        let Some(&j) = new_ids.get(n.id.as_str()) else {
            continue;
        };
        let oi = old_ids[n.id.as_str()];
        match (dold[oi] == 0, dnew[j] == 0) {
            (false, true) => d.became_isolated.push(n.id.clone()),
            (true, false) => d.no_longer_isolated.push(n.id.clone()),
            _ => {}
        }
    }
    d
}

fn diff_section(out: &mut String, title: &str, rows: &[String]) {
    if rows.is_empty() {
        return;
    }
    out.push_str(&format!("\n## {title} ({})\n\n", rows.len()));
    for r in rows.iter().take(MAX_TOC_ENTRIES) {
        out.push_str(&format!("- {r}\n"));
    }
    if rows.len() > MAX_TOC_ENTRIES {
        out.push_str(&format!("- …and {} more\n", rows.len() - MAX_TOC_ENTRIES));
    }
}

pub(crate) fn render_graph_diff_md(old: &Path, new: &Path, d: &GraphDiff) -> String {
    let mut out = format!(
        "# Knowledge graph drift\n\n`{}` → `{}`\n\n",
        md(&old.display().to_string()),
        md(&new.display().to_string())
    );
    if d.is_empty() {
        out.push_str("No differences: the two graphs have the same nodes and links.\n");
        return out;
    }
    out.push_str(&format!(
            "{} node(s) added, {} removed · {} link(s) added, {} removed, {} changed · {} file(s) moved group · communities {} → {}\n",
            d.nodes_added.len(),
            d.nodes_removed.len(),
            d.links_added.len(),
            d.links_removed.len(),
            d.links_changed.len(),
            d.moved.len(),
            d.communities.0,
            d.communities.1
        ));
    out.push_str("\n| Relation | Old | New |\n|---|---|---|\n");
    for (r, a, b) in &d.relation_counts {
        out.push_str(&format!("| {r} | {a} | {b} |\n"));
    }
    let ids = |v: &[String]| -> Vec<String> { v.iter().map(|x| format!("`{}`", md(x))).collect() };
    diff_section(&mut out, "Nodes added", &ids(&d.nodes_added));
    diff_section(&mut out, "Nodes removed", &ids(&d.nodes_removed));
    let link = |l: &(String, String, String, String, String)| {
        format!(
            "`{}` — {} — `{}` [{}] {}",
            md(&l.0),
            l.2,
            md(&l.1),
            l.3,
            md(&l.4)
        )
    };
    diff_section(
        &mut out,
        "Links added",
        &d.links_added.iter().map(link).collect::<Vec<_>>(),
    );
    diff_section(
        &mut out,
        "Links removed",
        &d.links_removed.iter().map(link).collect::<Vec<_>>(),
    );
    diff_section(
        &mut out,
        "Links changed",
        &d.links_changed
            .iter()
            .map(|l| {
                format!(
                    "`{}` — {} — `{}`: {} → {}",
                    md(&l.0),
                    l.2,
                    md(&l.1),
                    l.3,
                    l.4
                )
            })
            .collect::<Vec<_>>(),
    );
    diff_section(
        &mut out,
        "Files that moved group",
        &d.moved
            .iter()
            .map(|m| format!("`{}`: {} → {}", md(&m.0), md(&m.1), md(&m.2)))
            .collect::<Vec<_>>(),
    );
    diff_section(
        &mut out,
        "Files that lost every link",
        &ids(&d.became_isolated),
    );
    diff_section(
        &mut out,
        "Files that gained a link",
        &ids(&d.no_longer_isolated),
    );
    out
}

pub(crate) fn render_graph_diff_json(old: &Path, new: &Path, d: &GraphDiff) -> String {
    let strs = |v: &[String]| JsonValue::Array(v.iter().cloned().map(JsonValue::from).collect());
    let links = |v: &[(String, String, String, String, String)], last: &str| {
        JsonValue::Array(
            v.iter()
                .map(|l| {
                    let mut m = json_support::Map::new();
                    m.insert("source".to_string(), JsonValue::from(l.0.clone()));
                    m.insert("target".to_string(), JsonValue::from(l.1.clone()));
                    m.insert("relation".to_string(), JsonValue::from(l.2.clone()));
                    m.insert("confidence".to_string(), JsonValue::from(l.3.clone()));
                    m.insert(last.to_string(), JsonValue::from(l.4.clone()));
                    JsonValue::Object(m)
                })
                .collect(),
        )
    };
    let mut doc = json_support::Map::new();
    doc.insert(
        "old".to_string(),
        JsonValue::from(old.display().to_string()),
    );
    doc.insert(
        "new".to_string(),
        JsonValue::from(new.display().to_string()),
    );
    doc.insert("identical".to_string(), JsonValue::from(d.is_empty()));
    doc.insert("nodes_added".to_string(), strs(&d.nodes_added));
    doc.insert("nodes_removed".to_string(), strs(&d.nodes_removed));
    doc.insert("links_added".to_string(), links(&d.links_added, "evidence"));
    doc.insert(
        "links_removed".to_string(),
        links(&d.links_removed, "evidence"),
    );
    doc.insert(
        "links_changed".to_string(),
        JsonValue::Array(
            d.links_changed
                .iter()
                .map(|l| {
                    let mut m = json_support::Map::new();
                    m.insert("source".to_string(), JsonValue::from(l.0.clone()));
                    m.insert("target".to_string(), JsonValue::from(l.1.clone()));
                    m.insert("relation".to_string(), JsonValue::from(l.2.clone()));
                    m.insert("old".to_string(), JsonValue::from(l.3.clone()));
                    m.insert("new".to_string(), JsonValue::from(l.4.clone()));
                    JsonValue::Object(m)
                })
                .collect(),
        ),
    );
    doc.insert(
        "moved".to_string(),
        JsonValue::Array(
            d.moved
                .iter()
                .map(|m| {
                    let mut o = json_support::Map::new();
                    o.insert("node".to_string(), JsonValue::from(m.0.clone()));
                    o.insert("old_community".to_string(), JsonValue::from(m.1.clone()));
                    o.insert("new_community".to_string(), JsonValue::from(m.2.clone()));
                    JsonValue::Object(o)
                })
                .collect(),
        ),
    );
    doc.insert("became_isolated".to_string(), strs(&d.became_isolated));
    doc.insert(
        "no_longer_isolated".to_string(),
        strs(&d.no_longer_isolated),
    );
    doc.insert(
        "relation_counts".to_string(),
        JsonValue::Array(
            d.relation_counts
                .iter()
                .map(|(r, a, b)| {
                    let mut m = json_support::Map::new();
                    m.insert("relation".to_string(), JsonValue::from(r.clone()));
                    m.insert("old".to_string(), JsonValue::from(*a));
                    m.insert("new".to_string(), JsonValue::from(*b));
                    JsonValue::Object(m)
                })
                .collect(),
        ),
    );
    doc.insert(
        "communities".to_string(),
        JsonValue::Array(vec![
            JsonValue::from(d.communities.0),
            JsonValue::from(d.communities.1),
        ]),
    );
    json_support::to_pretty_string(&JsonValue::Object(doc))
}

/// Weighted PageRank over the content links (structural and derived
/// links left out), scaled so the average node is 1.0: a node is
/// important when important nodes link to it, not merely when it has
/// many links - a document linked by several hubs outranks a file in
/// a long tail. Damping 0.85; a node with no links spreads its mass
/// evenly.
pub(crate) fn node_importance(kg: &KnowledgeGraph) -> Vec<f64> {
    let n = kg.nodes.len();
    if n == 0 {
        return Vec::new();
    }
    let mut out_w = vec![0.0f64; n];
    let mut arcs: Vec<(usize, usize, f64)> = Vec::new();
    for e in &kg.edges {
        if e.relation.structural() || e.relation.derived() || e.source == e.target {
            continue;
        }
        arcs.push((e.source, e.target, e.weight));
        arcs.push((e.target, e.source, e.weight));
        out_w[e.source] += e.weight;
        out_w[e.target] += e.weight;
    }
    let d = 0.85;
    let mut rank = vec![1.0 / n as f64; n];
    for _ in 0..100 {
        let dangling: f64 = (0..n).filter(|&i| out_w[i] == 0.0).map(|i| rank[i]).sum();
        let base = (1.0 - d) / n as f64 + d * dangling / n as f64;
        let mut next = vec![base; n];
        for &(a, b, w) in &arcs {
            next[b] += d * rank[a] * w / out_w[a];
        }
        let delta: f64 = next.iter().zip(&rank).map(|(x, y)| (x - y).abs()).sum();
        rank = next;
        if delta < 1e-9 {
            break;
        }
    }
    let total: f64 = rank.iter().sum();
    rank.iter().map(|r| r / total * n as f64).collect()
}

/// Nodes whose removal splits the content graph: every path between
/// some pair of other nodes runs through them (Tarjan's cut vertices,
/// iterative). Structural and derived links are left out.
pub(crate) fn cut_vertices(kg: &KnowledgeGraph) -> Vec<bool> {
    let n = kg.nodes.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for e in &kg.edges {
        if e.relation.structural() || e.relation.derived() || e.source == e.target {
            continue;
        }
        adj[e.source].push(e.target);
        adj[e.target].push(e.source);
    }
    for a in &mut adj {
        a.sort_unstable();
        a.dedup();
    }
    let mut disc = vec![0usize; n];
    let mut low = vec![0usize; n];
    let mut is_cut = vec![false; n];
    let mut time = 0usize;
    for root in 0..n {
        if disc[root] != 0 || adj[root].is_empty() {
            continue;
        }
        time += 1;
        disc[root] = time;
        low[root] = time;
        let mut root_children = 0;
        // (node, parent, next neighbor index)
        let mut stack: Vec<(usize, usize, usize)> = vec![(root, usize::MAX, 0)];
        while let Some(&mut (u, parent, ref mut next)) = stack.last_mut() {
            if *next < adj[u].len() {
                let v = adj[u][*next];
                *next += 1;
                if v == parent {
                    continue;
                }
                if disc[v] == 0 {
                    time += 1;
                    disc[v] = time;
                    low[v] = time;
                    if u == root {
                        root_children += 1;
                    }
                    stack.push((v, u, 0));
                } else {
                    low[u] = low[u].min(disc[v]);
                }
            } else {
                stack.pop();
                if let Some(&(p, _, _)) = stack.last() {
                    low[p] = low[p].min(low[u]);
                    if p != root && low[u] >= disc[p] {
                        is_cut[p] = true;
                    }
                }
            }
        }
        if root_children > 1 {
            is_cut[root] = true;
        }
    }
    is_cut
}

fn node_json(kg: &KnowledgeGraph, i: usize, degree: usize) -> JsonValue {
    let n = &kg.nodes[i];
    let mut m = json_support::Map::new();
    m.insert("id".to_string(), JsonValue::from(n.id.clone()));
    m.insert("label".to_string(), JsonValue::from(n.label.clone()));
    m.insert("type".to_string(), JsonValue::from(n.node_type.as_str()));
    m.insert(
        "file_type".to_string(),
        JsonValue::from(n.file_type.clone()),
    );
    if let Some(s) = &n.source_file {
        m.insert("source_file".to_string(), JsonValue::from(s.clone()));
    }
    m.insert("community".to_string(), JsonValue::from(n.community));
    if let Some(c) = kg.communities.get(n.community) {
        m.insert(
            "community_label".to_string(),
            JsonValue::from(c.label.clone()),
        );
    }
    m.insert("degree".to_string(), JsonValue::from(degree));
    JsonValue::Object(m)
}

/// `explain` over a knowledge graph: the node, then every link it
/// has, grouped by relation, strongest first.
/// Nodes within `depth` hops of `i` over the content links, nearest
/// first: (node, distance, the neighbor it was reached through).
fn neighborhood(kg: &KnowledgeGraph, i: usize, depth: usize) -> Vec<(usize, usize, usize)> {
    let inc = kg.incidence();
    let mut seen: HashMap<usize, usize> = HashMap::new();
    seen.insert(i, 0);
    let mut out = Vec::new();
    let mut frontier: Vec<(usize, usize)> = vec![(i, i)];
    for d in 1..=depth {
        let mut next: Vec<(usize, usize)> = Vec::new();
        for &(node, via) in &frontier {
            for &ei in &inc[node] {
                let e = &kg.edges[ei];
                if e.relation.structural() || e.source == e.target {
                    continue;
                }
                let other = if e.source == node { e.target } else { e.source };
                if seen.contains_key(&other) {
                    continue;
                }
                seen.insert(other, d);
                let reached_via = if d == 1 { other } else { via };
                out.push((other, d, reached_via));
                next.push((other, reached_via));
            }
        }
        frontier = next;
    }
    out.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| kg.nodes[a.0].id.cmp(&kg.nodes[b.0].id))
    });
    out
}

pub(crate) fn render_explain(
    kg: &KnowledgeGraph,
    i: usize,
    format: &GraphFormat,
    depth: usize,
) -> Result<String> {
    let degrees = kg.content_degrees();
    let inc = kg.incidence();
    let mut links: Vec<(Relation, Conf, i64, String, usize, &'static str, usize)> = inc[i]
        .iter()
        .map(|ei| {
            let e = &kg.edges[*ei];
            let (other, direction) = if e.source == e.target {
                (i, "self")
            } else if e.source == i {
                (e.target, "out")
            } else {
                (e.source, "in")
            };
            (
                e.relation,
                e.confidence,
                -((e.score * 1000.0) as i64),
                kg.nodes[other].label.to_lowercase(),
                other,
                direction,
                *ei,
            )
        })
        .collect();
    links.sort();
    let n = &kg.nodes[i];
    match format {
        GraphFormat::Json => {
            let mut doc = json_support::Map::new();
            let mut node = node_json(kg, i, degrees[i]);
            if let JsonValue::Object(m) = &mut node {
                for (k, v) in n.attrs.iter() {
                    if k != "degree" {
                        m.insert(k.clone(), v.clone());
                    }
                }
            }
            doc.insert("node".to_string(), node);
            if depth > 1 {
                doc.insert(
                    "neighborhood".to_string(),
                    JsonValue::Array(
                        neighborhood(kg, i, depth)
                            .iter()
                            .filter(|(_, d, _)| *d > 1)
                            .map(|(o, d, via)| {
                                let mut m = json_support::Map::new();
                                m.insert(
                                    "node".to_string(),
                                    JsonValue::from(kg.nodes[*o].id.clone()),
                                );
                                m.insert("distance".to_string(), JsonValue::from(*d));
                                m.insert(
                                    "via".to_string(),
                                    JsonValue::from(kg.nodes[*via].id.clone()),
                                );
                                JsonValue::Object(m)
                            })
                            .collect(),
                    ),
                );
            }
            doc.insert(
                "connections".to_string(),
                JsonValue::Array(
                    links
                        .iter()
                        .map(|(rel, conf, _, _, other, direction, ei)| {
                            let e = &kg.edges[*ei];
                            let mut m = json_support::Map::new();
                            m.insert(
                                "node".to_string(),
                                JsonValue::from(kg.nodes[*other].id.clone()),
                            );
                            m.insert(
                                "label".to_string(),
                                JsonValue::from(kg.nodes[*other].label.clone()),
                            );
                            m.insert(
                                "type".to_string(),
                                JsonValue::from(kg.nodes[*other].node_type.as_str()),
                            );
                            m.insert(
                                "file_type".to_string(),
                                JsonValue::from(kg.nodes[*other].file_type.clone()),
                            );
                            m.insert("relation".to_string(), JsonValue::from(rel.as_str()));
                            m.insert("direction".to_string(), JsonValue::from(*direction));
                            m.insert("confidence".to_string(), JsonValue::from(conf.as_str()));
                            m.insert(
                                "confidence_score".to_string(),
                                JsonValue::from(round3(e.score)),
                            );
                            m.insert(
                                "evidence".to_string(),
                                JsonValue::Array(
                                    e.evidence.iter().cloned().map(JsonValue::from).collect(),
                                ),
                            );
                            JsonValue::Object(m)
                        })
                        .collect(),
                ),
            );
            Ok(json_support::to_pretty_string(&JsonValue::Object(doc)))
        }
        GraphFormat::Md => {
            let mut out = format!("# {}\n\n", md(&n.label));
            out.push_str(&format!("- **Id:** `{}`\n", md(&n.id)));
            out.push_str(&format!(
                "- **Type:** {} ({})\n",
                n.node_type.as_str(),
                n.file_type
            ));
            if let Some(s) = &n.source_file {
                out.push_str(&format!("- **Source file:** `{}`\n", md(s)));
            }
            let label = kg
                .communities
                .get(n.community)
                .map_or("", |c| c.label.as_str());
            out.push_str(&format!(
                "- **Community:** {} ({})\n",
                n.community,
                md(label)
            ));
            out.push_str(&format!(
                "- **Degree:** {} (distinct neighbors, not counting a file's own tables)\n",
                degrees[i]
            ));
            for key in [
                "rows",
                "columns",
                "tables",
                "files",
                "size_bytes",
                "unmapped_char_pct",
            ] {
                if let Some(v) = n.attrs.get(key)
                    && !v.is_null()
                {
                    out.push_str(&format!("- **{}:** {v}\n", key.replace('_', " ")));
                }
            }
            if let Some(terms) = n.attrs.get("top_terms").and_then(JsonValue::as_array) {
                let words: Vec<&str> = terms.iter().filter_map(JsonValue::as_str).collect();
                out.push_str(&format!("- **Top terms:** {}\n", words.join(", ")));
            }
            if let Some(err) = attr_str(n, "error") {
                out.push_str(&format!("- **Error:** {}\n", md(err)));
            }
            out.push_str(&format!("\n## Connections ({})\n", links.len()));
            let mut rel_start = 0;
            while rel_start < links.len() {
                let rel = links[rel_start].0;
                let rel_end = links[rel_start..]
                    .iter()
                    .position(|l| l.0 != rel)
                    .map_or(links.len(), |p| rel_start + p);
                let group = &links[rel_start..rel_end];
                out.push_str(&format!(
                    "\n### {} ({})\n\n| Node | Type | Confidence | Evidence |\n|---|---|---|---|\n",
                    rel.as_str(),
                    group.len()
                ));
                for (_, conf, _, _, other, direction, ei) in group.iter().take(MAX_TOC_ENTRIES) {
                    let arrow = match (*direction, rel, kg.edges[*ei].directed) {
                        ("in", Relation::References, _) => "referenced by ",
                        ("in", Relation::Imports, _) => "imported by ",
                        ("in", Relation::Reads, _) => "read by ",
                        ("in", Relation::Writes, _) => "written by ",
                        ("in", Relation::Contains, _) => "part of ",
                        ("out", Relation::Joins, true) => "references → ",
                        ("in", Relation::Joins, true) => "referenced by ← ",
                        _ => "",
                    };
                    let o = &kg.nodes[*other];
                    out.push_str(&format!(
                        "| {arrow}`{}` | {} | {} | {} |\n",
                        md(&o.id),
                        o.file_type,
                        conf.as_str(),
                        md(&kg.edges[*ei].evidence.join("; "))
                    ));
                }
                if group.len() > MAX_TOC_ENTRIES {
                    out.push_str(&format!(
                        "| …and {} more (--output-format json lists them all) | | | |\n",
                        group.len() - MAX_TOC_ENTRIES
                    ));
                }
                rel_start = rel_end;
            }
            if depth > 1 {
                let near = neighborhood(kg, i, depth);
                for d in 2..=depth {
                    let at: Vec<&(usize, usize, usize)> =
                        near.iter().filter(|x| x.1 == d).collect();
                    if at.is_empty() {
                        continue;
                    }
                    out.push_str(&format!("\n## {} hops away ({})\n\n", d, at.len()));
                    for (o, _, via) in at.iter().take(MAX_TOC_ENTRIES) {
                        out.push_str(&format!(
                            "- {} (through `{}`)\n",
                            node_ref(&kg.nodes[*o]),
                            md(&kg.nodes[*via].id)
                        ));
                    }
                    if at.len() > MAX_TOC_ENTRIES {
                        out.push_str(&format!(
                            "- …and {} more (--output-format json lists them all)\n",
                            at.len() - MAX_TOC_ENTRIES
                        ));
                    }
                }
            }
            Ok(out)
        }
    }
}

/// What one hop costs: every hop the same, plus a little more for an
/// INFERRED or AMBIGUOUS link and for passing through an identifier
/// many files share - so a route prefers specific, extracted links when
/// two are otherwise equally short.
fn hop_cost(kg: &KnowledgeGraph, degrees: &[usize], e: &KgEdge, next: usize, to: usize) -> u64 {
    let mut cost = 1000u64
        + match e.confidence {
            Conf::Extracted => 0,
            Conf::Inferred => 250,
            Conf::Ambiguous => 500,
        };
    if e.relation.derived() {
        cost += 200;
    }
    if next != to && kg.nodes[next].node_type == NodeType::Entity {
        cost += 20 * degrees[next].min(50) as u64;
    }
    cost
}

/// Cheapest route between two nodes, as edge indices, never using a
/// banned edge or stepping on a banned node. Ties break by node order,
/// so the answer is stable.
fn cheapest_route(
    kg: &KnowledgeGraph,
    inc: &[Vec<usize>],
    degrees: &[usize],
    from: usize,
    to: usize,
    banned_edges: &HashSet<usize>,
    banned_nodes: &HashSet<usize>,
) -> Option<Vec<usize>> {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;
    let mut dist = vec![u64::MAX; kg.nodes.len()];
    let mut prev: Vec<Option<usize>> = vec![None; kg.nodes.len()];
    let mut heap = BinaryHeap::new();
    dist[from] = 0;
    heap.push(Reverse((0u64, from)));
    while let Some(Reverse((d, node))) = heap.pop() {
        if d > dist[node] {
            continue;
        }
        if node == to {
            break;
        }
        for &ei in &inc[node] {
            if banned_edges.contains(&ei) {
                continue;
            }
            let e = &kg.edges[ei];
            let next = if e.source == node { e.target } else { e.source };
            if next == node || banned_nodes.contains(&next) {
                continue;
            }
            let nd = d + hop_cost(kg, degrees, e, next, to);
            if nd < dist[next] {
                dist[next] = nd;
                prev[next] = Some(ei);
                heap.push(Reverse((nd, next)));
            }
        }
    }
    if from != to && prev[to].is_none() {
        return None;
    }
    let mut hops = Vec::new();
    let mut cur = to;
    while cur != from {
        let ei = prev[cur]?;
        hops.push(ei);
        let e = &kg.edges[ei];
        cur = if e.source == cur { e.target } else { e.source };
    }
    hops.reverse();
    Some(hops)
}

/// Up to `k` different routes between two nodes, cheapest first, none
/// repeating a node (Yen's algorithm over `cheapest_route`).
pub(crate) fn ranked_paths(
    kg: &KnowledgeGraph,
    from: usize,
    to: usize,
    k: usize,
) -> Vec<Vec<usize>> {
    let inc = kg.incidence();
    let degrees = kg.content_degrees();
    let none = HashSet::new();
    let Some(first) = cheapest_route(kg, &inc, &degrees, from, to, &none, &none) else {
        return Vec::new();
    };
    let cost = |hops: &[usize]| -> u64 {
        let mut cur = from;
        let mut total = 0;
        for &ei in hops {
            let e = &kg.edges[ei];
            let next = if e.source == cur { e.target } else { e.source };
            total += hop_cost(kg, &degrees, e, next, to);
            cur = next;
        }
        total
    };
    // The node reached after each hop prefix.
    let nodes_of = |hops: &[usize]| -> Vec<usize> {
        let mut out = vec![from];
        let mut cur = from;
        for &ei in hops {
            let e = &kg.edges[ei];
            cur = if e.source == cur { e.target } else { e.source };
            out.push(cur);
        }
        out
    };
    let mut found: Vec<Vec<usize>> = vec![first];
    let mut candidates: Vec<(u64, Vec<usize>)> = Vec::new();
    while found.len() < k {
        let last = found.last().expect("non-empty").clone();
        let last_nodes = nodes_of(&last);
        for i in 0..last.len() {
            let spur = last_nodes[i];
            let root = &last[..i];
            let mut banned_edges: HashSet<usize> = HashSet::new();
            for p in &found {
                if p.len() > i && p[..i] == *root {
                    banned_edges.insert(p[i]);
                }
            }
            let banned_nodes: HashSet<usize> = last_nodes[..i].iter().copied().collect();
            if let Some(tail) =
                cheapest_route(kg, &inc, &degrees, spur, to, &banned_edges, &banned_nodes)
            {
                let mut hops = root.to_vec();
                hops.extend(tail);
                if !found.contains(&hops) && !candidates.iter().any(|c| c.1 == hops) {
                    candidates.push((cost(&hops), hops));
                }
            }
        }
        if candidates.is_empty() {
            break;
        }
        candidates.sort();
        found.push(candidates.remove(0).1);
    }
    found
}

/// Several routes as one report; one route reads exactly as
/// `render_path` does.
pub(crate) fn render_paths(
    kg: &KnowledgeGraph,
    from: usize,
    to: usize,
    routes: &[Vec<usize>],
    format: &GraphFormat,
) -> Result<String> {
    if routes.len() == 1 {
        return render_path(kg, from, to, &routes[0], format);
    }
    match format {
        GraphFormat::Json => {
            let mut doc = json_support::Map::new();
            doc.insert(
                "from".to_string(),
                JsonValue::from(kg.nodes[from].id.clone()),
            );
            doc.insert("to".to_string(), JsonValue::from(kg.nodes[to].id.clone()));
            let mut all = Vec::new();
            for r in routes {
                let one = render_path(kg, from, to, r, format)?;
                all.push(json_support::from_str(&one).map_err(|e| anyhow!("{e}"))?);
            }
            doc.insert("paths".to_string(), JsonValue::Array(all));
            Ok(json_support::to_pretty_string(&JsonValue::Object(doc)))
        }
        GraphFormat::Md => {
            let mut out = format!(
                "# {} routes: {} → {}\n\n",
                routes.len(),
                md(&kg.nodes[from].label),
                md(&kg.nodes[to].label)
            );
            for (n, r) in routes.iter().enumerate() {
                let one = render_path(kg, from, to, r, format)?;
                let body = one.split_once("\n\n").map_or(one.as_str(), |x| x.1);
                out.push_str(&format!(
                    "## Route {} ({} hop{})\n\n{body}\n",
                    n + 1,
                    r.len(),
                    if r.len() == 1 { "" } else { "s" }
                ));
            }
            Ok(out)
        }
    }
}

pub(crate) fn render_path(
    kg: &KnowledgeGraph,
    from: usize,
    to: usize,
    hops: &[usize],
    format: &GraphFormat,
) -> Result<String> {
    let mut steps = Vec::with_capacity(hops.len());
    let mut cur = from;
    for &ei in hops {
        let e = &kg.edges[ei];
        let next = if e.source == cur { e.target } else { e.source };
        steps.push((cur, next, ei));
        cur = next;
    }
    match format {
        GraphFormat::Json => {
            let mut doc = json_support::Map::new();
            doc.insert(
                "from".to_string(),
                JsonValue::from(kg.nodes[from].id.clone()),
            );
            doc.insert("to".to_string(), JsonValue::from(kg.nodes[to].id.clone()));
            doc.insert("length".to_string(), JsonValue::from(hops.len()));
            doc.insert(
                "hops".to_string(),
                JsonValue::Array(
                    steps
                        .iter()
                        .map(|(a, c, ei)| {
                            let e = &kg.edges[*ei];
                            let mut m = json_support::Map::new();
                            m.insert("from".to_string(), JsonValue::from(kg.nodes[*a].id.clone()));
                            m.insert("to".to_string(), JsonValue::from(kg.nodes[*c].id.clone()));
                            m.insert("relation".to_string(), JsonValue::from(e.relation.as_str()));
                            m.insert(
                                "confidence".to_string(),
                                JsonValue::from(e.confidence.as_str()),
                            );
                            m.insert(
                                "evidence".to_string(),
                                JsonValue::Array(
                                    e.evidence.iter().cloned().map(JsonValue::from).collect(),
                                ),
                            );
                            JsonValue::Object(m)
                        })
                        .collect(),
                ),
            );
            Ok(json_support::to_pretty_string(&JsonValue::Object(doc)))
        }
        GraphFormat::Md => {
            let mut out = format!(
                "# Path: {} → {} ({} hop{})\n\n",
                md(&kg.nodes[from].label),
                md(&kg.nodes[to].label),
                hops.len(),
                if hops.len() == 1 { "" } else { "s" }
            );
            for (step, (a, c, ei)) in steps.iter().enumerate() {
                let e = &kg.edges[*ei];
                out.push_str(&format!(
                    "{}. {} —{} [{}]→ {}\n   - {}\n",
                    step + 1,
                    node_ref(&kg.nodes[*a]),
                    e.relation.as_str(),
                    e.confidence.as_str(),
                    node_ref(&kg.nodes[*c]),
                    md(&e.evidence.join("; "))
                ));
            }
            Ok(out)
        }
    }
}

pub(crate) fn render_rank(
    kg: &KnowledgeGraph,
    format: &GraphFormat,
    input: &Path,
    top: Option<usize>,
    by_importance: bool,
) -> Result<String> {
    let cap = top.unwrap_or(MAX_TOC_ENTRIES);
    let degrees = kg.content_degrees();
    let importance = node_importance(kg);
    let cut = cut_vertices(kg);
    let mut order: Vec<usize> = (0..kg.nodes.len()).collect();
    order.sort_by(|a, b| {
        if by_importance {
            importance[*b]
                .partial_cmp(&importance[*a])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| kg.nodes[*a].id.cmp(&kg.nodes[*b].id))
        } else {
            degrees[*b]
                .cmp(&degrees[*a])
                .then_with(|| kg.nodes[*a].id.cmp(&kg.nodes[*b].id))
        }
    });
    match format {
        GraphFormat::Json => {
            let mut doc = json_support::Map::new();
            doc.insert(
                "input".to_string(),
                JsonValue::from(input.display().to_string()),
            );
            doc.insert(
                "nodes".to_string(),
                JsonValue::Array(
                    order
                        .iter()
                        .map(|i| {
                            let mut node = node_json(kg, *i, degrees[*i]);
                            if let JsonValue::Object(m) = &mut node {
                                m.insert(
                                    "importance".to_string(),
                                    JsonValue::from(round3(importance[*i])),
                                );
                                m.insert("cut_vertex".to_string(), JsonValue::from(cut[*i]));
                            }
                            node
                        })
                        .collect(),
                ),
            );
            doc.insert(
                "communities".to_string(),
                JsonValue::Array(
                    kg.communities
                        .iter()
                        .enumerate()
                        .map(|(id, c)| {
                            let mut m = json_support::Map::new();
                            m.insert("id".to_string(), JsonValue::from(id));
                            m.insert("label".to_string(), JsonValue::from(c.label.clone()));
                            m.insert("size".to_string(), JsonValue::from(c.members.len()));
                            m.insert(
                                "composition".to_string(),
                                counts_json(&composition(kg, &c.members)),
                            );
                            m.insert(
                                "members".to_string(),
                                JsonValue::Array(
                                    c.members
                                        .iter()
                                        .map(|x| JsonValue::from(kg.nodes[*x].id.clone()))
                                        .collect(),
                                ),
                            );
                            JsonValue::Object(m)
                        })
                        .collect(),
                ),
            );
            Ok(json_support::to_pretty_string(&JsonValue::Object(doc)))
        }
        GraphFormat::Md => {
            let mut out = String::from(
                "# Most connected nodes\n\nDegree counts distinct neighbors over every link but a file's own tables (joins, shared schemas, references, mentions, similarity, names). Importance is weighted PageRank over the same links (1.00 is average): high for what important nodes link to, not just what has many links. Cut marks a node every path between some other pair runs through.\n\n| Node | Type | Degree | Importance | Cut | Community |\n|---|---|---|---|---|---|\n",
            );
            let data: Vec<usize> = order
                .iter()
                .copied()
                .filter(|i| matches!(kg.nodes[*i].node_type, NodeType::File | NodeType::Table))
                .collect();
            for i in data.iter().take(cap) {
                let n = &kg.nodes[*i];
                out.push_str(&format!(
                    "| `{}` | {} | {} | {:.2} | {} | {} |\n",
                    md(&n.id),
                    n.file_type,
                    degrees[*i],
                    importance[*i],
                    if cut[*i] { "yes" } else { "" },
                    n.community
                ));
            }
            if data.len() > cap {
                out.push_str(&format!("| …and {} more | | | | | |\n", data.len() - cap));
            }
            let entities: Vec<usize> = order
                .iter()
                .copied()
                .filter(|i| kg.nodes[*i].node_type == NodeType::Entity)
                .collect();
            if !entities.is_empty() {
                out.push_str("\n## Most shared identifiers\n\n| Identifier | Kind | Files |\n|---|---|---|\n");
                for i in entities.iter().take(25) {
                    let n = &kg.nodes[*i];
                    out.push_str(&format!(
                        "| `{}` | {} | {} |\n",
                        md(&n.label),
                        n.file_type,
                        degrees[*i]
                    ));
                }
            }
            out.push_str("\n## Communities\n\n");
            for (id, c) in kg.communities.iter().enumerate() {
                let comp = composition(kg, &c.members)
                    .iter()
                    .map(|(t, n)| format!("{t} {n}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                out.push_str(&format!(
                    "- Community {id} ({}, {} nodes: {comp})\n",
                    md(&c.label),
                    c.members.len()
                ));
                if id + 1 >= MAX_TOC_ENTRIES && kg.communities.len() > MAX_TOC_ENTRIES {
                    out.push_str(&format!(
                        "- …and {} more communities\n",
                        kg.communities.len() - MAX_TOC_ENTRIES
                    ));
                    break;
                }
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod override_tests {
    use super::*;

    fn kg_file(rel: &str, text: &str, known: &Arc<KnownFiles>) -> KgFile {
        let _scan = ScanGuard::new(Some(known.clone()));
        let mut acc = content_scan::ContentAccumulator::new(false);
        acc.push(text);
        KgFile {
            rel: rel.to_string(),
            name: rel.rsplit('/').next().unwrap().to_string(),
            file_type: "txt".to_string(),
            kind: FileKind::Text,
            size: text.len() as u64,
            tables: Vec::new(),
            text: Some(acc.finish("String")),
            error: None,
            fixed_schema: false,
            truncated_scan: false,
            hash: None,
            meta: Vec::new(),
            code: None,
            people: Vec::new(),
            sheet_refs: Vec::new(),
            changes_with: Vec::new(),
            mtime: 0,
            image_hash: None,
            places: Vec::new(),
            days: Vec::new(),
        }
    }

    /// Three notes sharing an e-mail address and a ticket number.
    fn three_notes(opts: &BuildOptions) -> KnowledgeGraph {
        let known = Arc::new(KnownFiles::new(["a.txt", "b.txt", "c.txt"]));
        let files = vec![
            kg_file("a.txt", "mail jane@acme.com about SIT720", &known),
            kg_file("b.txt", "jane@acme.com owns SIT720", &known),
            kg_file("c.txt", "j.smith@acme.com wrote this, not SIT720", &known),
        ];
        build_with("t".to_string(), files, opts).unwrap()
    }

    fn parse(json: &str, p: Provenance) -> Overrides {
        let doc = json_support::from_str(json).unwrap();
        let (nodes, links) = parse_links(&doc, p, None, "test").unwrap();
        Overrides {
            nodes,
            links,
            ..Overrides::default()
        }
    }

    fn has_link(kg: &KnowledgeGraph, rel: Relation, a: &str, b: &str) -> bool {
        kg.edges.iter().any(|e| {
            e.relation == rel && {
                let (x, y) = (&kg.nodes[e.source].id, &kg.nodes[e.target].id);
                (x == a && y == b) || (x == b && y == a)
            }
        })
    }

    #[test]
    fn links_files_take_an_object_or_an_array_and_default_sensibly() {
        let doc = json_support::from_str(
            r#"[{"source":"a","target":"b"},
                    {"source":"a","target":"c","relation":"cites","evidence":["x","y"],"by":"me",
                     "confidence":"extracted","weight":99,"confidence_score":3}]"#,
        )
        .unwrap();
        let (nodes, links) = parse_links(&doc, Provenance::External, Some("agent"), "t").unwrap();
        assert!(nodes.is_empty());
        assert_eq!(links[0].relation, Relation::RelatedTo);
        assert_eq!(
            links[0].label, None,
            "no relation named is plain related_to"
        );
        assert_eq!(links[0].confidence, Conf::Inferred);
        assert_eq!(links[0].by.as_deref(), Some("agent"));
        assert_eq!(links[1].label.as_deref(), Some("cites"));
        assert_eq!(links[1].confidence, Conf::Extracted);
        assert_eq!(links[1].weight, 10.0, "weight is clamped");
        assert_eq!(links[1].score, 1.0, "score is clamped");
        assert_eq!(links[1].by.as_deref(), Some("me"), "a link's own by wins");
        assert_eq!(links[1].evidence, vec!["x", "y"]);
        // A known relation name keeps its relation and takes no label.
        let doc = json_support::from_str(
            r#"{"links":[{"source":"a","target":"b","relation":"mentions"}]}"#,
        )
        .unwrap();
        let (_, links) = parse_links(&doc, Provenance::Manual, None, "t").unwrap();
        assert_eq!(links[0].relation, Relation::Mentions);
        assert_eq!(links[0].label, None);
        assert_eq!(
            links[0].confidence,
            Conf::Extracted,
            "a person's link defaults to extracted"
        );
    }

    #[test]
    fn bad_links_say_which_one_and_why() {
        for (json, needle) in [
            (r#"[{"target":"b"}]"#, "link 1 has no \"source\""),
            (r#"[{"source":"a"}]"#, "link 1 has no \"target\""),
            (
                r#"[{"source":"a","target":"b","confidence":"sure"}]"#,
                "confidence \"sure\"",
            ),
            (
                r#"[{"source":"a","target":"b","weight":"x"}]"#,
                "\"weight\" must be a number",
            ),
            (
                r#"[{"source":"a","target":"b","evidence":3}]"#,
                "\"evidence\" must be",
            ),
            (r#"{"nodes":[{"label":"x"}]}"#, "node 1 has no \"id\""),
            (r#"{"nodes":[{"id":"x","type":"blob"}]}"#, "unknown type"),
            (r#"7"#, "expected an object"),
        ] {
            let doc = json_support::from_str(json).unwrap();
            let err = parse_links(&doc, Provenance::External, None, "t")
                .err()
                .expect(json);
            assert!(err.to_string().contains(needle), "{json}: {err}");
        }
    }

    #[test]
    fn outside_links_join_the_graph_before_its_communities() {
        let plain = three_notes(&BuildOptions::default());
        assert!(!has_link(&plain, Relation::RelatedTo, "a.txt", "c.txt"));
        let opts = BuildOptions {
            overrides: parse(
                r#"{"links":[{"source":"c.txt","target":"a.txt","relation":"extends","by":"me","weight":10}]}"#,
                Provenance::External,
            ),
            ..BuildOptions::default()
        };
        let kg = three_notes(&opts);
        assert!(has_link(&kg, Relation::RelatedTo, "a.txt", "c.txt"));
        let e = kg
            .edges
            .iter()
            .find(|e| e.relation == Relation::RelatedTo)
            .unwrap();
        assert_eq!(e.provenance, Provenance::External);
        assert_eq!(e.by.as_deref(), Some("me"));
        assert_eq!(e.label.as_deref(), Some("extends"));
        assert!(e.evidence.iter().any(|l| l == "asserted by me"));
        assert!(e.evidence.iter().any(|l| l == "relation: extends"));
        let community = |id: &str| kg.nodes.iter().find(|n| n.id == id).unwrap().community;
        assert_eq!(
            community("a.txt"),
            community("c.txt"),
            "a heavy link pulls its ends together"
        );
    }

    #[test]
    fn an_endpoint_that_names_nothing_is_an_error_unless_it_is_kind_value() {
        let known = Arc::new(KnownFiles::new(["a.txt"]));
        let files = vec![kg_file("a.txt", "hello", &known)];
        let bad = BuildOptions {
            overrides: parse(
                r#"[{"source":"a.txt","target":"missing.txt"},{"source":"zzz","target":"a.txt"}]"#,
                Provenance::External,
            ),
            ..BuildOptions::default()
        };
        let err = build_with("t".to_string(), files, &bad)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("2 link endpoint(s) match no node"), "{err}");
        assert!(
            err.contains("\"missing.txt\"") && err.contains("\"zzz\""),
            "{err}"
        );
        let known = Arc::new(KnownFiles::new(["a.txt"]));
        let files = vec![kg_file("a.txt", "hello", &known)];
        let ok = BuildOptions {
            overrides: parse(
                r#"[{"source":"./a.txt","target":"concept:churn"}]"#,
                Provenance::External,
            ),
            ..BuildOptions::default()
        };
        let kg = build_with("t".to_string(), files, &ok).unwrap();
        let n = kg.nodes.iter().find(|n| n.id == "concept:churn").unwrap();
        assert_eq!(
            (n.node_type, n.file_type.as_str(), n.label.as_str()),
            (NodeType::Entity, "concept", "churn")
        );
    }

    #[test]
    fn a_link_the_tool_already_found_is_strengthened_not_doubled() {
        let opts = BuildOptions {
            overrides: parse(
                r#"[{"source":"a.txt","target":"email:jane@acme.com","relation":"mentions","confidence":"EXTRACTED","by":"me","evidence":"seen by eye"}]"#,
                Provenance::External,
            ),
            ..BuildOptions::default()
        };
        let kg = three_notes(&opts);
        let hits: Vec<&KgEdge> = kg
            .edges
            .iter()
            .filter(|e| {
                e.relation == Relation::Mentions
                    && kg.nodes[e.source].id == "a.txt"
                    && kg.nodes[e.target].id == "email:jane@acme.com"
            })
            .collect();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].provenance, Provenance::Extracted);
        assert!(hits[0].evidence.iter().any(|l| l == "seen by eye"));
        assert!(hits[0].evidence.iter().any(|l| l.starts_with("mentioned")));
    }

    #[test]
    fn rejects_remove_extracted_links_by_glob_and_relation() {
        let kg = three_notes(&BuildOptions::default());
        assert!(has_link(&kg, Relation::Mentions, "a.txt", "ticket-none").not_or(true));
        let before = kg.edges.len();
        let opts = BuildOptions {
            overrides: Overrides {
                rejects: vec![RejectRule {
                    source: Some("*.txt".into()),
                    target: Some("email:*".into()),
                    relation: Some(Relation::Mentions),
                }],
                ..Overrides::default()
            },
            ..BuildOptions::default()
        };
        let kg2 = three_notes(&opts);
        assert!(kg2.edges.len() < before);
        assert!(
            !kg2.edges.iter().any(|e| e.relation == Relation::Mentions
                && kg2.nodes[e.target].id.starts_with("email:"))
        );
        // The other relations are untouched.
        let count =
            |kg: &KnowledgeGraph, r: Relation| kg.edges.iter().filter(|e| e.relation == r).count();
        assert_eq!(
            count(&kg, Relation::References),
            count(&kg2, Relation::References)
        );
    }

    trait NotOr {
        fn not_or(self, v: bool) -> bool;
    }
    impl NotOr for bool {
        fn not_or(self, v: bool) -> bool {
            !self || v
        }
    }

    #[test]
    fn aliases_make_two_identifiers_one_and_ignores_drop_one() {
        let plain = three_notes(&BuildOptions::default());
        assert!(
            !plain.nodes.iter().any(|n| n.id == "email:j.smith@acme.com"),
            "one mention is no link"
        );
        let opts = BuildOptions {
            overrides: Overrides {
                aliases: vec![(
                    "email:j.smith@acme.com".into(),
                    "email:jane@acme.com".into(),
                )],
                ..Overrides::default()
            },
            ..BuildOptions::default()
        };
        let kg = three_notes(&opts);
        assert!(has_link(
            &kg,
            Relation::Mentions,
            "c.txt",
            "email:jane@acme.com"
        ));
        let node = kg
            .nodes
            .iter()
            .find(|n| n.id == "email:jane@acme.com")
            .unwrap();
        assert_eq!(node.attrs.get("files").and_then(JsonValue::as_u64), Some(3));
        let opts = BuildOptions {
            overrides: Overrides {
                ignore: vec!["email:jane@*".into(), "domain:*".into()],
                ..Overrides::default()
            },
            ..BuildOptions::default()
        };
        let kg = three_notes(&opts);
        assert!(
            !kg.nodes
                .iter()
                .any(|n| n.id.starts_with("email:") || n.id.starts_with("domain:"))
        );
        assert!(
            kg.nodes
                .iter()
                .any(|n| n.id.to_lowercase() == "code:sit720"),
            "other identifiers stay"
        );
    }

    #[test]
    fn custom_identifier_kinds_are_found_normalized_and_linked() {
        let kind = register_custom_kind("ticket_t1").unwrap();
        assert_eq!(
            register_custom_kind("ticket_t1").unwrap(),
            kind,
            "registering twice is one kind"
        );
        assert_eq!(EntityKind::parse("ticket_t1"), Some(kind));
        assert_eq!(kind.as_str(), "ticket_t1");
        let patterns = vec![CustomPattern {
            kind,
            regex: regex_lite::Regex::new(r"(?i)\bproj-\d+\b").unwrap(),
            normalize: Normalize::Upper,
        }];
        let known = Arc::new(KnownFiles::new(["a.txt", "b.txt"]).with_patterns(patterns));
        let files = vec![
            kg_file("a.txt", "fixes proj-1 and PROJ-22", &known),
            kg_file("b.txt", "PROJ-1 shipped", &known),
        ];
        let kg = build("t".to_string(), files);
        let n = kg
            .nodes
            .iter()
            .find(|n| n.id == "ticket_t1:PROJ-1")
            .expect("normalized to upper");
        assert_eq!(
            (n.node_type, n.file_type.as_str()),
            (NodeType::Entity, "ticket_t1")
        );
        assert!(has_link(
            &kg,
            Relation::Mentions,
            "a.txt",
            "ticket_t1:PROJ-1"
        ));
        assert!(has_link(
            &kg,
            Relation::Mentions,
            "b.txt",
            "ticket_t1:PROJ-1"
        ));
        assert!(
            !kg.nodes.iter().any(|n| n.id == "ticket_t1:PROJ-22"),
            "one mention is no link"
        );
    }

    #[test]
    fn merging_a_graph_with_itself_changes_nothing_but_keeps_provenance_honest() {
        let opts = BuildOptions {
            overrides: parse(
                r#"[{"source":"a.txt","target":"b.txt","relation":"cites"}]"#,
                Provenance::External,
            ),
            ..BuildOptions::default()
        };
        let a = three_notes(&opts);
        let b = three_notes(&opts);
        let n_edges = a.edges.len();
        let n_nodes = a.nodes.len();
        let mut merged = merge_graphs(vec![a, b]);
        recluster(&mut merged, 1.0);
        assert_eq!(merged.nodes.len(), n_nodes);
        assert_eq!(merged.edges.len(), n_edges);
        let cites = merged
            .edges
            .iter()
            .find(|e| e.relation == Relation::RelatedTo)
            .unwrap();
        assert_eq!(cites.provenance, Provenance::External);
        assert_eq!(
            cites
                .evidence
                .iter()
                .filter(|l| l.starts_with("asserted"))
                .count(),
            1,
            "evidence is not repeated"
        );
        // A tool-found link beats an outside one of the same name.
        let mut x = three_notes(&BuildOptions::default());
        let mut y = three_notes(&BuildOptions::default());
        x.edges
            .iter_mut()
            .for_each(|e| e.provenance = Provenance::External);
        y.edges
            .iter_mut()
            .for_each(|e| e.confidence = Conf::Ambiguous);
        let merged = merge_graphs(vec![x, y]);
        assert!(
            merged
                .edges
                .iter()
                .all(|e| e.provenance == Provenance::Extracted)
        );
        assert!(
            merged
                .edges
                .iter()
                .all(|e| e.confidence == Conf::Extracted || e.confidence == Conf::Inferred)
        );
    }

    #[test]
    fn shares_key_evidence_names_the_same_hub_every_time() {
        // Two owners of one key, both pointed at by the same two
        // tables: which hub the evidence names must not depend on
        // hash order.
        let pending = || -> Vec<PendingJoin> {
            let spoke = |from: usize, to: usize| PendingJoin {
                from,
                to,
                directed: true,
                key: "customer_id".to_string(),
                shared_key: String::new(),
                relation: Relation::Joins,
                confidence: Conf::Extracted,
                score: 1.0,
                evidence: Vec::new(),
                renames: Vec::new(),
            };
            let mut v = vec![spoke(2, 0), spoke(3, 0), spoke(2, 1), spoke(3, 1)];
            v.push(PendingJoin {
                from: 2,
                to: 3,
                directed: false,
                key: String::new(),
                shared_key: "customer_id".to_string(),
                relation: Relation::Joins,
                confidence: Conf::Extracted,
                score: 1.0,
                evidence: Vec::new(),
                renames: Vec::new(),
            });
            v
        };
        let cols: Vec<ColumnProfile> = Vec::new();
        let tables = [
            (0usize, 0usize, "customers", &cols),
            (1, 0, "customers_archive", &cols),
            (2, 0, "orders", &cols),
            (3, 0, "invoices", &cols),
        ];
        for _ in 0..40 {
            let mut p = pending();
            relabel_shared_keys(&mut p, &tables);
            assert_eq!(p[4].relation, Relation::SharesKey);
            assert_eq!(
                p[4].evidence[0],
                "both tables reference customers.customer_id, which owns the key"
            );
        }
    }

    #[test]
    fn recluster_is_deterministic_and_labels_every_community() {
        let mut a = three_notes(&BuildOptions::default());
        let before: Vec<usize> = a.nodes.iter().map(|n| n.community).collect();
        recluster(&mut a, 1.0);
        let after: Vec<usize> = a.nodes.iter().map(|n| n.community).collect();
        assert_eq!(before, after, "the same links give the same communities");
        assert!(a.communities.iter().all(|c| !c.label.is_empty()));
        assert_eq!(
            a.communities.iter().map(|c| c.members.len()).sum::<usize>(),
            a.nodes.len()
        );
    }

    #[test]
    fn graph_json_round_trips_provenance_label_and_version() {
        let opts = BuildOptions {
            overrides: parse(
                r#"[{"source":"a.txt","target":"c.txt","relation":"extends","by":"me","evidence":"why"}]"#,
                Provenance::External,
            ),
            ..BuildOptions::default()
        };
        let kg = three_notes(&opts);
        let dir =
            std::env::temp_dir().join(format!("sniff-rs-kg-roundtrip-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("graph.json");
        let text = json_support::to_pretty_string(&to_json(&kg));
        fs::write(&path, &text).unwrap();
        let doc = json_support::from_str(&text).unwrap();
        assert_eq!(
            doc.get("graph")
                .and_then(|g| g.get("version"))
                .and_then(JsonValue::as_u64),
            Some(GRAPH_JSON_VERSION)
        );
        let back = from_json(&path).unwrap();
        let e = back
            .edges
            .iter()
            .find(|e| e.relation == Relation::RelatedTo)
            .unwrap();
        assert_eq!(
            (e.provenance, e.by.as_deref(), e.label.as_deref()),
            (Provenance::External, Some("me"), Some("extends"))
        );
        // A tool-found link has none of the three on the page.
        let plain = back
            .edges
            .iter()
            .position(|e| e.relation == Relation::Mentions)
            .unwrap();
        let links = doc.get("links").and_then(JsonValue::as_array).unwrap();
        let m = &links[plain];
        assert!(m.get("provenance").is_none() && m.get("by").is_none() && m.get("label").is_none());
        // A graph from a newer sniff-rs is refused, not misread.
        let newer = text.replacen("\"version\": 1", "\"version\": 99", 1);
        fs::write(&path, newer).unwrap();
        let err = from_json(&path).err().unwrap().to_string();
        assert!(err.contains("version 99") && err.contains("newer"), "{err}");
        // One without a version field is version 1.
        let older = text.replacen("\"version\": 1,", "", 1);
        fs::write(&path, older).unwrap();
        assert!(from_json(&path).is_ok());
        fs::remove_dir_all(&dir).ok();
    }

    /// A checker for the part of JSON Schema `graph.schema.json` uses:
    /// type, enum, required, properties, items, minimum and
    /// additionalProperties as a schema.
    fn conforms(v: &JsonValue, schema: &JsonValue, at: &str, errors: &mut Vec<String>) {
        if let Some(t) = schema.get("type").and_then(JsonValue::as_str) {
            let ok = match t {
                "object" => matches!(v, JsonValue::Object(_)),
                "array" => matches!(v, JsonValue::Array(_)),
                "string" => matches!(v, JsonValue::String(_)),
                "boolean" => v.as_bool().is_some(),
                "integer" => v.as_u64().is_some() || v.as_i64().is_some(),
                "number" => v.as_f64().is_some(),
                _ => true,
            };
            if !ok {
                errors.push(format!("{at}: not a {t}"));
                return;
            }
        }
        if let Some(options) = schema.get("enum").and_then(JsonValue::as_array)
            && !options.iter().any(|o| o == v)
        {
            errors.push(format!("{at}: {v:?} is not one of the allowed values"));
        }
        if let Some(min) = schema.get("minimum").and_then(JsonValue::as_f64)
            && v.as_f64().is_some_and(|x| x < min)
        {
            errors.push(format!("{at}: below the minimum"));
        }
        if let (JsonValue::Object(m), Some(req)) =
            (v, schema.get("required").and_then(JsonValue::as_array))
        {
            for r in req.iter().filter_map(JsonValue::as_str) {
                if m.get(r).is_none() {
                    errors.push(format!("{at}: missing {r}"));
                }
            }
        }
        if let (JsonValue::Object(m), Some(JsonValue::Object(props))) =
            (v, schema.get("properties"))
        {
            for (k, sub) in props.iter() {
                if let Some(x) = m.get(k) {
                    conforms(x, sub, &format!("{at}.{k}"), errors);
                }
            }
        }
        if let (JsonValue::Object(m), Some(extra)) = (v, schema.get("additionalProperties"))
            && matches!(extra, JsonValue::Object(_))
        {
            let known: Vec<&String> = match schema.get("properties") {
                Some(JsonValue::Object(p)) => p.iter().map(|(k, _)| k).collect(),
                _ => Vec::new(),
            };
            for (k, x) in m.iter() {
                if !known.contains(&k) {
                    conforms(x, extra, &format!("{at}.{k}"), errors);
                }
            }
        }
        if let (JsonValue::Array(items), Some(sub)) = (v, schema.get("items")) {
            for (i, x) in items.iter().enumerate() {
                conforms(x, sub, &format!("{at}[{i}]"), errors);
            }
        }
    }

    #[test]
    fn graph_json_follows_its_json_schema() {
        let schema = json_support::from_str(GRAPH_JSON_SCHEMA).unwrap();
        // The schema names every relation this tool writes.
        let listed: Vec<&str> = schema
            .get("properties")
            .and_then(|p| p.get("links"))
            .and_then(|l| l.get("items"))
            .and_then(|i| i.get("properties"))
            .and_then(|p| p.get("relation"))
            .and_then(|r| r.get("enum"))
            .and_then(JsonValue::as_array)
            .unwrap()
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();
        for r in Relation::ALL {
            assert!(
                listed.contains(&r.as_str()),
                "{} is missing from the schema",
                r.as_str()
            );
        }
        assert_eq!(listed.len(), Relation::ALL.len());
        let opts = BuildOptions {
            folders: true,
            overrides: parse(
                r#"[{"source":"a.txt","target":"concept:x","relation":"cites","by":"me"}]"#,
                Provenance::External,
            ),
            ..BuildOptions::default()
        };
        let kg = three_notes(&opts);
        let doc = json_support::from_str(&json_support::to_pretty_string(&to_json(&kg))).unwrap();
        let mut errors = Vec::new();
        conforms(&doc, &schema, "$", &mut errors);
        assert!(errors.is_empty(), "{errors:?}");
        // And the checker is not vacuous: a broken graph fails it.
        let mut broken = json_support::to_pretty_string(&to_json(&kg));
        broken = broken.replacen("\"EXTRACTED\"", "\"CERTAIN\"", 1).replacen(
            "\"source\":",
            "\"sauce\":",
            1,
        );
        let doc = json_support::from_str(&broken).unwrap();
        let mut errors = Vec::new();
        conforms(&doc, &schema, "$", &mut errors);
        assert!(errors.len() >= 2, "{errors:?}");
    }
}

#[cfg(test)]
mod config_tests {
    use super::config::parse;
    use super::*;

    fn cfg(json: &str) -> Result<config::GraphConfig> {
        parse(&json_support::from_str(json).unwrap(), "test.json")
    }

    fn err(json: &str) -> String {
        cfg(json).err().expect(json).to_string()
    }

    #[test]
    fn a_full_config_is_read() {
        let c = cfg(
                r#"{
                "graph": {"include": ["**/*.csv"], "exclude": ["tmp/**"], "folders": true,
                          "resolution": 0.5, "samples": 5, "jobs": 2},
                "identifier": [{"name": "ticket_c1", "pattern": "[A-Z]+-[0-9]+", "normalize": "upper"}],
                "link": [{"source": "a.md", "target": "b.csv", "relation": "describes", "evidence": "why"}],
                "reject": [{"source": "a.csv", "relation": "joins"}],
                "alias": [{"from": "Email:J@X.org", "to": "email:Jane@x.org"}],
                "ignore": {"entities": ["Email:noreply@*"]}
            }"#,
            )
            .unwrap();
        assert_eq!(c.include, vec!["**/*.csv"]);
        assert_eq!(c.exclude, vec!["tmp/**"]);
        assert_eq!(
            (c.folders, c.resolution, c.samples, c.jobs),
            (Some(true), Some(0.5), Some(5), Some(2))
        );
        assert_eq!(c.identifiers.len(), 1);
        assert_eq!(c.identifiers[0].normalize, Normalize::Upper);
        assert_eq!(c.overrides.links.len(), 1);
        assert_eq!(c.overrides.links[0].provenance, Provenance::Manual);
        assert_eq!(c.overrides.links[0].label.as_deref(), Some("describes"));
        assert_eq!(c.overrides.rejects.len(), 1);
        assert_eq!(c.overrides.rejects[0].relation, Some(Relation::Joins));
        assert_eq!(
            c.overrides.aliases,
            vec![("email:j@x.org".to_string(), "email:Jane@x.org".to_string())],
            "the target keeps its case"
        );
        assert_eq!(c.overrides.ignore, vec!["email:noreply@*"]);
        assert_eq!(c.patterns().unwrap().len(), 1);
    }

    #[test]
    fn an_empty_config_is_fine_and_a_typo_is_not() {
        assert!(cfg("{}").is_ok());
        assert!(err(r#"{"grph": {}}"#).contains("unknown key \"grph\" in the file"));
        assert!(
            err(r#"{"graph": {"folder": true}}"#).contains("unknown key \"folder\" in [graph]")
        );
        assert!(
            err(r#"{"identifier": [{"name": "x1", "pattern": "a", "format": "u"}]}"#)
                .contains("unknown key \"format\"")
        );
        assert!(
            err(r#"{"link": [{"source": "a", "target": "b", "by": "x"}]}"#)
                .contains("unknown key \"by\"")
        );
    }

    #[test]
    fn values_are_checked() {
        assert!(
            err(r#"{"graph": {"resolution": 0}}"#).contains("resolution must be a positive number")
        );
        assert!(err(r#"{"graph": {"samples": 0}}"#).contains("samples must be a positive integer"));
        assert!(err(r#"{"graph": {"folders": "yes"}}"#).contains("folders must be true or false"));
        assert!(err(r#"{"graph": {"include": "*.csv"}}"#).contains("must be a list of strings"));
        assert!(err(r#"{"link": [{"source": "a"}]}"#).contains("link 1 has no \"target\""));
        assert!(err(r#"{"reject": [{}]}"#).contains("says nothing to reject"));
        assert!(
            err(r#"{"reject": [{"source": "a", "relation": "nope"}]}"#)
                .contains("unknown relation \"nope\"")
        );
        assert!(err(r#"{"alias": [{"from": "email:a@b.c"}]}"#).contains("needs both from and to"));
        assert!(
            err(r#"{"alias": [{"from": "nothing", "to": "email:a@b.c"}]}"#)
                .contains("must be kind:value")
        );
        assert!(
            err(r#"{"alias": [{"from": "color:red", "to": "email:a@b.c"}]}"#)
                .contains("known identifier kind")
        );
        assert!(err(r#"{"link": {"source": "a"}}"#).contains("must be written as [[link]]"));
    }

    #[test]
    fn identifier_rules_are_checked() {
        assert!(err(r#"{"identifier": [{"pattern": "a"}]}"#).contains("has no name"));
        assert!(err(r#"{"identifier": [{"name": "x1"}]}"#).contains("has no pattern"));
        assert!(
            err(r#"{"identifier": [{"name": "Bad Name", "pattern": "a"}]}"#)
                .contains("lowercase letters")
        );
        assert!(
            err(r#"{"identifier": [{"name": "email", "pattern": "a"}]}"#)
                .contains("built-in identifier kind")
        );
        assert!(err(r#"{"identifier": [{"name": "dup_c2", "pattern": "a"}, {"name": "dup_c2", "pattern": "b"}]}"#).contains("defined twice"));
        assert!(
            err(r#"{"identifier": [{"name": "x_c3", "pattern": "(a"}]}"#)
                .contains("a group is not closed")
        );
        assert!(
            err(r#"{"identifier": [{"name": "x_c4", "pattern": "a*"}]}"#)
                .contains("matches the empty string")
        );
        assert!(
            err(r#"{"identifier": [{"name": "x_c5", "pattern": "a", "normalize": "title"}]}"#)
                .contains("must be none, lower or upper")
        );
    }

    #[test]
    fn an_alias_may_name_a_kind_the_config_defines() {
        let c = cfg(
            r#"{"identifier": [{"name": "ticket_c6", "pattern": "T-[0-9]+"}],
                    "alias": [{"from": "ticket_c6:T-1", "to": "ticket_c6:T-2"}]}"#,
        )
        .unwrap();
        assert_eq!(c.overrides.aliases.len(), 1);
    }

    #[test]
    fn the_fingerprint_changes_with_the_identifier_rules_only() {
        let a = cfg(r#"{"identifier": [{"name": "fp_a", "pattern": "A-[0-9]+"}]}"#).unwrap();
        let same = cfg(
            r#"{"identifier": [{"name": "fp_a", "pattern": "A-[0-9]+"}], "graph": {"samples": 9}}"#,
        )
        .unwrap();
        let other = cfg(r#"{"identifier": [{"name": "fp_a", "pattern": "A-[0-9]{2}"}]}"#).unwrap();
        let upper = cfg(
            r#"{"identifier": [{"name": "fp_a", "pattern": "A-[0-9]+", "normalize": "upper"}]}"#,
        )
        .unwrap();
        assert_eq!(a.fingerprint(), same.fingerprint());
        assert_ne!(a.fingerprint(), other.fingerprint());
        assert_ne!(a.fingerprint(), upper.fingerprint());
    }
}

#[cfg(test)]
mod image_meta_tests {
    use super::image_meta::{Found, scan};
    use std::io::Cursor;

    /// A TIFF stream (either byte order) with `entries` of (tag, type,
    /// bytes); a value over four bytes goes after the directory.
    fn tiff(big: bool, entries: &[(u16, u16, &[u8])]) -> Vec<u8> {
        let u16b = |v: u16| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let u32b = |v: u32| {
            if big {
                v.to_be_bytes()
            } else {
                v.to_le_bytes()
            }
        };
        let mut out = Vec::new();
        out.extend_from_slice(if big { b"MM" } else { b"II" });
        out.extend_from_slice(&u16b(42));
        out.extend_from_slice(&u32b(8));
        out.extend_from_slice(&u16b(entries.len() as u16));
        let mut tail = Vec::new();
        let data_start = 8 + 2 + 12 * entries.len() + 4;
        for (tag, kind, value) in entries {
            out.extend_from_slice(&u16b(*tag));
            out.extend_from_slice(&u16b(*kind));
            out.extend_from_slice(&u32b(value.len() as u32));
            if value.len() <= 4 {
                let mut inline = value.to_vec();
                inline.resize(4, 0);
                out.extend_from_slice(&inline);
            } else {
                out.extend_from_slice(&u32b((data_start + tail.len()) as u32));
                tail.extend_from_slice(value);
            }
        }
        out.extend_from_slice(&u32b(0));
        out.extend_from_slice(&tail);
        out
    }

    fn pairs(bytes: &[u8]) -> Vec<(String, String)> {
        scan(&mut Cursor::new(bytes.to_vec())).into_pairs()
    }

    fn kv(k: &str, v: &str) -> (String, String) {
        (k.to_string(), v.to_string())
    }

    fn jpeg(app1: &[&[u8]]) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        // An APP0 first, as a JFIF file has, then 0xFF fill bytes.
        out.extend_from_slice(&[0xFF, 0xE0, 0, 7, b'J', b'F', b'I', b'F', 0]);
        out.extend_from_slice(&[0xFF, 0xFF]);
        for seg in app1 {
            out.extend_from_slice(&[0xFF, 0xE1]);
            out.extend_from_slice(&((seg.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(seg);
        }
        out
    }

    #[test]
    fn exif_reads_artist_make_and_model_in_either_byte_order() {
        for big in [false, true] {
            let t = tiff(
                big,
                &[
                    (0x010F, 2, b"Canon\0"),
                    (0x0110, 2, b"Canon EOS R5\0"),
                    // Three bytes, so it sits inside the entry.
                    (0x013B, 2, b"Al\0"),
                    // The GPS pointer is skipped, not read.
                    (0x8825, 4, &[1, 2, 3, 4]),
                ],
            );
            let mut app1 = b"Exif\0\0".to_vec();
            app1.extend_from_slice(&t);
            assert_eq!(
                pairs(&jpeg(&[&app1])),
                vec![kv("author", "Al"), kv("camera", "Canon EOS R5")],
                "big-endian {big}"
            );
            // A bare TIFF file reads the same way.
            assert_eq!(pairs(&t), pairs(&jpeg(&[&app1])));
        }
    }

    #[test]
    fn camera_name_does_not_repeat_the_make() {
        let make_only = tiff(false, &[(0x010F, 2, b"Leica\0")]);
        assert_eq!(pairs(&make_only), vec![kv("camera", "Leica")]);
        let both = tiff(
            false,
            &[(0x010F, 2, b"Apple\0"), (0x0110, 2, b"iPhone 13\0")],
        );
        assert_eq!(pairs(&both), vec![kv("camera", "Apple iPhone 13")]);
        let same = tiff(
            false,
            &[
                (0x010F, 2, b"NIKON CORPORATION\0"),
                (0x0110, 2, b"NIKON D850\0"),
            ],
        );
        assert_eq!(
            pairs(&same),
            vec![kv("camera", "NIKON CORPORATION NIKON D850")]
        );
    }

    #[test]
    fn exif_text_is_utf8_or_windows_1252_never_a_replacement_character() {
        let latin = tiff(false, &[(0x013B, 2, b"\xd8rjan Bakke\0")]);
        assert_eq!(pairs(&latin), vec![kv("author", "Ørjan Bakke")]);
        let utf8 = tiff(false, &[(0x013B, 2, "Ørjan Bakke\0".as_bytes())]);
        assert_eq!(pairs(&utf8), vec![kv("author", "Ørjan Bakke")]);
    }

    #[test]
    fn xp_author_is_utf16_and_may_list_several_people() {
        let units: Vec<u8> = "Ana Souza;李明"
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        for big in [false, true] {
            let t = tiff(big, &[(0x9C9D, 1, &units)]);
            assert_eq!(
                pairs(&t),
                vec![kv("author", "Ana Souza"), kv("author", "李明")]
            );
        }
    }

    #[test]
    fn xmp_creators_and_camera_come_from_elements_or_attributes() {
        let xml = "<x:xmpmeta><rdf:Description tiff:Make=\"Sony\">\
                <tiff:Model>ILCE-7M3</tiff:Model>\
                <dc:creator><rdf:Seq><rdf:li xml:lang=\"x-default\">Jane &amp; Co</rdf:li>\
                <rdf:li>Bob Lee</rdf:li></rdf:Seq></dc:creator>\
                </rdf:Description></x:xmpmeta>";
        let mut seg = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        seg.extend_from_slice(xml.as_bytes());
        assert_eq!(
            pairs(&jpeg(&[&seg])),
            vec![
                kv("author", "Jane & Co"),
                kv("author", "Bob Lee"),
                kv("camera", "Sony ILCE-7M3")
            ]
        );
    }

    #[test]
    fn nothing_after_the_start_of_scan_is_read() {
        let t = tiff(false, &[(0x013B, 2, b"Early Bird\0")]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&t);
        let mut bytes = jpeg(&[]);
        // Start of scan, then a segment that looks like an APP1.
        bytes.extend_from_slice(&[0xFF, 0xDA, 0, 2]);
        bytes.extend_from_slice(&[0xFF, 0xE1]);
        bytes.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        bytes.extend_from_slice(&app1);
        assert!(pairs(&bytes).is_empty());
    }

    #[test]
    fn png_and_webp_carry_the_same_facts() {
        let t = tiff(false, &[(0x013B, 2, b"Pat Doe\0")]);
        let chunk = |kind: &[u8; 4], data: &[u8]| {
            let mut c = (data.len() as u32).to_be_bytes().to_vec();
            c.extend_from_slice(kind);
            c.extend_from_slice(data);
            c.extend_from_slice(&[0, 0, 0, 0]);
            c
        };
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend(chunk(b"IHDR", &[0; 13]));
        png.extend(chunk(b"eXIf", &t));
        png.extend(chunk(b"tEXt", b"Author\0Sam Roe"));
        png.extend(chunk(b"IEND", &[]));
        assert_eq!(
            pairs(&png),
            vec![kv("author", "Pat Doe"), kv("author", "Sam Roe")]
        );
        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0, 0, 0, 0]);
        webp.extend_from_slice(b"WEBP");
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend_from_slice(&t);
        webp.extend_from_slice(b"EXIF");
        webp.extend_from_slice(&(exif.len() as u32).to_le_bytes());
        webp.extend_from_slice(&exif);
        if exif.len() % 2 == 1 {
            webp.push(0);
        }
        assert_eq!(pairs(&webp), vec![kv("author", "Pat Doe")]);
    }

    #[test]
    fn damaged_images_give_fewer_facts_and_never_a_panic() {
        let t = tiff(
            false,
            &[
                (0x010F, 2, b"Canon\0"),
                (0x0110, 2, b"Canon EOS R5\0"),
                (0x013B, 2, b"Jane Photographer\0"),
            ],
        );
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&t);
        let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        xmp.extend_from_slice(b"<dc:creator><rdf:Seq><rdf:li>Jane</rdf:li></rdf:Seq></dc:creator>");
        let samples = vec![jpeg(&[&app1, &xmp]), t.clone(), {
            let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
            png.extend_from_slice(&(t.len() as u32).to_be_bytes());
            png.extend_from_slice(b"eXIf");
            png.extend_from_slice(&t);
            png.extend_from_slice(&[0; 4]);
            png
        }];
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for sample in &samples {
            for end in 0..=sample.len() {
                let _ = pairs(&sample[..end]);
            }
            for _ in 0..3000 {
                let mut bytes = sample.clone();
                for _ in 0..1 + next() % 4 {
                    let at = (next() % bytes.len() as u64) as usize;
                    bytes[at] ^= 1 << (next() % 8);
                }
                let _ = pairs(&bytes);
            }
        }
        let _ = Found::default();
    }
}

#[cfg(test)]
mod audio_meta_tests {
    use super::audio_meta;
    use std::path::{Path, PathBuf};

    fn dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/edge_graph_audio")
    }

    fn facts(name: &str) -> Vec<(String, String)> {
        audio_meta::read(&dir().join(name))
    }

    fn pair(k: &str, v: &str) -> (String, String) {
        (k.to_string(), v.to_string())
    }

    #[test]
    fn every_tag_format_gives_the_artist_and_the_album() {
        let want = vec![
            pair("artist", "Sigur Rós"),
            pair("album", "Ágætis byrjun - Sigur Rós"),
        ];
        for name in [
            "sigur_01.mp3", // ID3v2.4, UTF-8
            "sigur_02.mp3", // ID3v2.3, UTF-16
            "sigur_03.mp3", // ID3v2.2, Latin-1
            "sigur_04.flac",
            "sigur_05.ogg",
        ] {
            assert_eq!(facts(name), want, "{name}");
        }
        let radiohead = vec![
            pair("artist", "Radiohead"),
            pair("album", "Kid A - Radiohead"),
        ];
        for name in ["radiohead_01.m4a", "radiohead_02.opus", "radiohead_03.mp3"] {
            assert_eq!(facts(name), radiohead, "{name}");
        }
    }

    #[test]
    fn a_cut_or_damaged_file_gives_fewer_facts_and_never_a_panic() {
        let tmp = std::env::temp_dir().join(format!("sniff-rs-audio-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        for entry in std::fs::read_dir(dir()).unwrap() {
            let path = entry.unwrap().path();
            let ext = path.extension().unwrap().to_string_lossy().into_owned();
            let bytes = std::fs::read(&path).unwrap();
            let probe = tmp.join(format!("probe.{ext}"));
            for cut in (0..bytes.len().min(3000)).step_by(7) {
                std::fs::write(&probe, &bytes[..cut]).unwrap();
                let _ = audio_meta::read(&probe);
            }
            // Flip each byte of the head in turn.
            for at in 0..bytes.len().min(400) {
                let mut bad = bytes.clone();
                bad[at] = !bad[at];
                std::fs::write(&probe, &bad).unwrap();
                let _ = audio_meta::read(&probe);
            }
        }
        // A size field that claims far more than the file holds.
        let mut huge = b"ID3\x04\x00\x00\x7f\x7f\x7f\x7f".to_vec();
        huge.extend_from_slice(b"TPE1\x7f\x7f\x7f\x7f\x00\x00\x03abc");
        let probe = tmp.join("huge.mp3");
        std::fs::write(&probe, &huge).unwrap();
        assert!(audio_meta::read(&probe).is_empty());
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}

#[cfg(test)]
mod image_hash_tests {
    use super::image_hash::{hash, plane};
    use std::path::{Path, PathBuf};

    fn dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/edge_graph_images")
    }

    fn bits(a: u64, b: u64) -> u32 {
        (a ^ b).count_ones()
    }

    #[test]
    fn copies_of_a_picture_hash_within_a_few_bits() {
        let scene = hash(&dir().join("scene.png")).expect("the scene has detail");
        // Interlaced and plain PNG decode to the very same pixels.
        assert_eq!(hash(&dir().join("scene_adam7.png")), Some(scene));
        let a = plane(&dir().join("scene.png")).unwrap();
        let b = plane(&dir().join("scene_adam7.png")).unwrap();
        assert_eq!((a.w, a.h), (192, 144));
        assert_eq!(a.data, b.data);
        for name in ["scene_half.png", "scene_q75.jpg", "scene_progressive.jpg"] {
            let h = hash(&dir().join(name)).unwrap_or_else(|| panic!("{name}"));
            assert!(bits(scene, h) <= 5, "{name}: {} bits", bits(scene, h));
        }
        let other = hash(&dir().join("other.png")).unwrap();
        assert!(bits(scene, other) >= 16, "{} bits", bits(scene, other));
    }

    #[test]
    fn a_jpeg_plane_is_one_value_per_block() {
        let p = plane(&dir().join("scene_q75.jpg")).unwrap();
        assert_eq!((p.w, p.h), (24, 18));
        assert_eq!(p.data.len(), 24 * 18);
    }

    #[test]
    fn tiny_and_flat_pictures_have_no_hash() {
        assert_eq!(hash(&dir().join("icon.png")), None);
        assert_eq!(hash(&dir().join("flat.png")), None);
        assert_eq!(hash(&dir().join("no_such_file.png")), None);
    }

    /// A PNG with a given IDAT payload is built by hand: 8-bit grey, 40x40.
    fn grey_png(width: u32, height: u32, raw: &[u8]) -> Vec<u8> {
        fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(data);
            out.extend_from_slice(&[0, 0, 0, 0]); // CRC (not checked)
        }
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
        // zlib header, one stored deflate block, and an unchecked Adler-32.
        let mut z = vec![0x78, 0x01, 0x01];
        z.extend_from_slice(&(raw.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
        z.extend_from_slice(raw);
        z.extend_from_slice(&[0, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A grey 64 x 64 PNG whose zlib stream holds the rows in a stored
    /// block and then `copies` copies of 258 bytes (fixed Huffman codes,
    /// 13 bits each): data after the picture, about 160 times the size of
    /// its codes.
    fn png_with_a_long_tail(copies: usize) -> Vec<u8> {
        let (w, h) = (64usize, 64usize);
        let mut raw = Vec::new();
        for y in 0..h {
            raw.push(0);
            raw.extend((0..w).map(|x| ((x * 4 + y * 2) % 256) as u8));
        }
        // Bits are packed from the low end of each byte; a Huffman code is
        // sent from its high bit.
        fn code(bits: &mut Vec<bool>, v: u32, n: u32) {
            for i in (0..n).rev() {
                bits.push((v >> i) & 1 == 1);
            }
        }
        let mut bits: Vec<bool> = Vec::new();
        bits.push(true); // BFINAL
        bits.extend([true, false]); // BTYPE 01 (fixed codes), low bit first
        for _ in 0..copies {
            code(&mut bits, 0b1100_0101, 8); // length code 285: 258 bytes
            code(&mut bits, 0, 5); // distance code 0: distance 1
        }
        code(&mut bits, 0, 7); // end of block (256)
        let mut tail = vec![0u8; bits.len().div_ceil(8)];
        for (i, b) in bits.iter().enumerate() {
            if *b {
                tail[i / 8] |= 1 << (i % 8);
            }
        }
        let mut z = vec![0x78, 0x01, 0x00]; // a stored block, not the last
        z.extend((raw.len() as u16).to_le_bytes());
        z.extend((!(raw.len() as u16)).to_le_bytes());
        z.extend(&raw);
        z.extend(tail);
        z.extend([0, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in [
            (b"IHDR", {
                let mut d = (w as u32).to_be_bytes().to_vec();
                d.extend((h as u32).to_be_bytes());
                d.extend([8, 0, 0, 0, 0]);
                d
            }),
            (b"IDAT", z),
            (b"IEND", Vec::new()),
        ] {
            out.extend((data.len() as u32).to_be_bytes());
            out.extend(kind);
            out.extend(&data);
            out.extend([0, 0, 0, 0]);
        }
        out
    }

    /// The stream goes on long after the picture: 200,000 copies of 258
    /// bytes, 52 MB from 325 KB. All of it was inflated and thrown away
    /// (found by `fuzz_tests`, target `image_meta_png`). The rows now
    /// refuse data after the last row, which ends the inflation, and the
    /// picture is the same.
    #[test]
    fn a_stream_that_goes_on_after_the_picture_stops_there() {
        let tmp = std::env::temp_dir().join(format!("sniff-rs-ihtl-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let short = tmp.join("short.png");
        let long = tmp.join("long.png");
        std::fs::write(&short, png_with_a_long_tail(1)).unwrap();
        std::fs::write(&long, png_with_a_long_tail(200_000)).unwrap();
        let start = std::time::Instant::now();
        let p = plane(&long).expect("a plane");
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
        let q = plane(&short).expect("a plane");
        assert_eq!((p.w, p.h), (64, 64));
        assert_eq!(p.data, q.data);
        // Row 1, column 3: 3 * 4 + 1 * 2.
        assert_eq!(p.data[64 + 3], 14);
        assert_eq!(hash(&long), hash(&short));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    /// The input of the fuzz run that found it (target `image_meta_png`,
    /// input seed 10784650072093543060), byte for byte: a PNG of 160 x 120
    /// whose IDAT length field is broken, so the rest of the file is its
    /// stream. About 10 MB came after the picture, and then the end of the
    /// file, which was an error: no picture. The picture is now complete
    /// before the extra data, and that ends it.
    #[test]
    fn the_png_that_the_fuzz_run_found_ends_with_its_picture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/malformed_png_long_stream.png");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 10_344);
        let p = plane(&path).expect("a plane");
        assert_eq!((p.w, p.h), (160, 120));
    }

    #[test]
    fn every_png_filter_is_undone() {
        // A row per filter type 0..4 over a 40-pixel-wide image whose true
        // pixels are a ramp; each row is stored filtered, and the plane
        // must come back as the ramp.
        let w = 40usize;
        let ramp: Vec<Vec<u8>> = (0..5)
            .map(|r| (0..w).map(|x| (x * 5 + r * 7) as u8).collect())
            .collect();
        let mut raw = Vec::new();
        let mut prev = vec![0u8; w];
        for (f, row) in ramp.iter().enumerate() {
            raw.push(f as u8);
            for i in 0..w {
                let a = if i > 0 { i32::from(row[i - 1]) } else { 0 };
                let b = i32::from(prev[i]);
                let c = if i > 0 { i32::from(prev[i - 1]) } else { 0 };
                let pred = match f {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => (a + b) / 2,
                    _ => {
                        let p = a + b - c;
                        let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                        if pa <= pb && pa <= pc {
                            a
                        } else if pb <= pc {
                            b
                        } else {
                            c
                        }
                    }
                };
                raw.push((i32::from(row[i]) - pred) as u8);
            }
            prev = row.clone();
        }
        // 40 pixels wide, five rows high is under the 32-pixel minimum on
        // height, so pad to 40 rows with repeats of the last row (filter 0).
        for _ in 5..40 {
            raw.push(0);
            raw.extend_from_slice(&prev);
        }
        let path = std::env::temp_dir().join(format!("sniff-rs-ih-{}.png", std::process::id()));
        std::fs::write(&path, grey_png(40, 40, &raw)).unwrap();
        let p = plane(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        for (r, row) in ramp.iter().enumerate() {
            assert_eq!(&p.data[r * w..(r + 1) * w], &row[..], "row {r}");
        }
    }

    /// The input of the fuzz run of phase 0c that found it (target
    /// `image_hash_jpeg`, input seed 627962618295326601), byte for byte: a
    /// JPEG of 12,027 bytes whose frame header says 65,535 pixels wide.
    /// Its data runs out after a few blocks, and the other 220,000 blocks
    /// were decoded from zero bits, 5 s in a debug build
    /// (docs/history/34-graph-parser-fuzzing.md). The decoder now stops
    /// when the blocks read from zero bits pass a limit that grows with the
    /// data, and the picture has no hash.
    #[test]
    fn a_frame_far_larger_than_its_data_stops_soon() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/malformed_jpeg_wide_frame.jpg");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 12_027);
        let start = std::time::Instant::now();
        assert_eq!(hash(&path), None);
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    }

    /// A grey JPEG, 8,000 blocks wide and `rows` blocks high, with one DC
    /// table whose only code (`0`) means a difference of 16 bits, one AC
    /// table whose only code (`0`) ends the block, and `scans` scans: the
    /// first holds `data`, the others hold nothing.
    fn wide_grey_jpeg(rows: u16, scans: usize, data: &[u8]) -> Vec<u8> {
        let mut j = vec![0xFF, 0xD8];
        // Quantization table 0: all ones.
        j.extend([0xFF, 0xDB, 0, 67, 0]);
        j.extend([1u8; 64]);
        // Frame: 8 bits, 8 x rows high, 64,000 wide, one component.
        j.extend([0xFF, 0xC0, 0, 11, 8]);
        j.extend((rows * 8).to_be_bytes());
        j.extend(64_000u16.to_be_bytes());
        j.extend([1, 1, 0x11, 0]);
        // DC table 0: one code of length 1, the value 16.
        j.extend([0xFF, 0xC4, 0, 20, 0x00, 1]);
        j.extend([0u8; 15]);
        j.push(16);
        // AC table 0: one code of length 1, the value 0 (end of block).
        j.extend([0xFF, 0xC4, 0, 20, 0x10, 1]);
        j.extend([0u8; 15]);
        j.push(0);
        // Scan: the one component, tables 0 and 0, Ss 0, Se 63, Ah Al 0.
        for k in 0..scans {
            j.extend([0xFF, 0xDA, 0, 8, 1, 1, 0x00, 0, 63, 0]);
            if k == 0 {
                j.extend(data);
            }
        }
        j.extend([0xFF, 0xD9]);
        j
    }

    /// Each block of all-zero bits has a DC difference of -65,535. After
    /// 32,769 blocks the sum passed `i32::MIN`: a panic in a debug build
    /// (found by a review of the decoder in phase 0c). The sum now
    /// saturates. 40,000 blocks take 18 bits each: 90,000 bytes of real
    /// zero data, and then the zeros after the end of the data.
    #[test]
    fn dc_differences_that_overflow_saturate() {
        let tmp = std::env::temp_dir().join(format!("sniff-rs-ihov-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        for (name, data) in [("real", vec![0u8; 90_000]), ("cut", vec![0u8; 8_000])] {
            let path = tmp.join(format!("{name}.jpg"));
            std::fs::write(&path, wide_grey_jpeg(5, 1, &data)).unwrap();
            // A flat picture (every block clamps to black) has no hash.
            assert_eq!(hash(&path), None, "{name}");
        }
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    /// A frame of 384 million pixels (6 million blocks) and 200 scans with
    /// no data: each scan decoded every block from zero bits, minutes of
    /// work from a file of 2,130 bytes (found by a review of the decoder in
    /// phase 0c). The blocks read from zero bits now have a limit for the
    /// whole file, and the picture has no hash.
    #[test]
    fn many_empty_scans_stop_soon() {
        let tmp = std::env::temp_dir().join(format!("sniff-rs-ihsc-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let path = tmp.join("scans.jpg");
        std::fs::write(&path, wide_grey_jpeg(750, 200, &[])).unwrap();
        let start = std::time::Instant::now();
        assert_eq!(hash(&path), None);
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(2), "{took:?}");
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn damaged_pictures_give_nothing_and_never_panic() {
        let tmp = std::env::temp_dir().join(format!("sniff-rs-ihd-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        for name in [
            "scene.png",
            "scene_adam7.png",
            "scene_q75.jpg",
            "scene_progressive.jpg",
        ] {
            let bytes = std::fs::read(dir().join(name)).unwrap();
            let ext = name.rsplit('.').next().unwrap();
            let probe = tmp.join(format!("probe.{ext}"));
            for cut in (0..bytes.len()).step_by(bytes.len() / 150 + 1) {
                std::fs::write(&probe, &bytes[..cut]).unwrap();
                let _ = hash(&probe);
            }
            for at in (0..bytes.len().min(2000)).step_by(3) {
                let mut bad = bytes.clone();
                bad[at] = !bad[at];
                std::fs::write(&probe, &bad).unwrap();
                let _ = hash(&probe);
            }
        }
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}

#[cfg(test)]
mod place_time_tests {
    use super::place_time::*;

    #[test]
    fn a_cell_is_the_centre_of_its_square() {
        assert_eq!(cell(48.8566, 2.3522, 0.1).as_deref(), Some("48.85,2.35"));
        assert_eq!(
            cell(-33.8688, 151.2093, 0.1).as_deref(),
            Some("-33.85,151.25")
        );
        assert_eq!(cell(48.8566, 2.3522, 1.0).as_deref(), Some("48.5,2.5"));
        // 0.3 / 0.1 is 2.9999999999999996 in doubles; a position on a
        // cell's edge belongs to the cell above it.
        assert_eq!(cell(0.3, 0.3, 0.1).as_deref(), Some("0.35,0.35"));
        assert_eq!(cell(10.0, 20.0, 0.1), cell(10.0001, 20.0001, 0.1));
        // The poles and the date line stay on the globe.
        assert_eq!(cell(90.0, 180.0, 0.1).as_deref(), Some("90.00,180.00"));
    }

    #[test]
    fn impossible_and_empty_positions_are_no_place() {
        assert_eq!(cell(0.0, 0.0, 0.1), None);
        assert_eq!(cell(91.0, 0.0, 0.1), None);
        assert_eq!(cell(0.0, 181.0, 0.1), None);
        assert_eq!(cell(f64::NAN, 1.0, 0.1), None);
        assert_eq!(cell(1.0, f64::INFINITY, 0.1), None);
        assert_eq!(cell(1.0, 1.0, 0.0), None);
    }

    #[test]
    fn mail_dates_are_read_as_written() {
        for (text, day) in [
            (" Mon, 15 Jan 2024 10:00:00 +0000", Some("2024-01-15")),
            ("15 Jan 2024 10:00 -0800", Some("2024-01-15")),
            (" Tue, 5 Mar 24 08:00 -0500 (EST)", Some("2024-03-05")),
            (" Sat, 1 Jun 1999 23:59:59 GMT", Some("1999-06-01")),
            (" Thu, 32 Jan 2024 10:00:00 +0000", None),
            (" soon", None),
            ("", None),
        ] {
            assert_eq!(mail_day(text).as_deref(), day, "{text:?}");
        }
    }

    /// A picture's GPS and date are read from its own bytes; cut or damaged
    /// ones give less, never a panic.
    #[test]
    fn a_damaged_photo_gives_fewer_facts_and_never_a_panic() {
        use super::image_meta::facts;
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/edge_graph_geotime");
        let good = std::fs::read(dir.join("eiffel_1.jpg")).unwrap();
        let tmp = std::env::temp_dir().join(format!("sniff-rs-pt-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let probe = tmp.join("probe.jpg");
        std::fs::write(&probe, &good).unwrap();
        let (geo, day) = facts(&probe);
        let (lat, lon) = geo.expect("the fixture has GPS");
        assert!((lat - 48.8584).abs() < 1e-4 && (lon - 2.2945).abs() < 1e-4);
        assert_eq!(day.as_deref(), Some("2024-06-01"));
        for cut in 0..good.len() {
            std::fs::write(&probe, &good[..cut]).unwrap();
            let _ = facts(&probe);
        }
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] = !bad[at];
            std::fs::write(&probe, &bad).unwrap();
            let _ = facts(&probe);
        }
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn creation_dates_in_pdf_and_iso_forms() {
        assert_eq!(
            created_day("D:20240309142211+01'00'").as_deref(),
            Some("2024-03-09")
        );
        assert_eq!(created_day("D:20240309").as_deref(), Some("2024-03-09"));
        assert_eq!(
            created_day("2024-03-09T14:22:11Z").as_deref(),
            Some("2024-03-09")
        );
        assert_eq!(created_day("D:2024"), None);
        assert_eq!(created_day("D:20241399"), None);
        assert_eq!(created_day("yesterday"), None);
    }
}

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn numbers_and_their_styles() {
        for (stem, base, number) in [
            ("budget_v2", "budget", vec![2]),
            ("Budget-V3", "budget", vec![3]),
            ("budget v1.10", "budget", vec![1, 10]),
            ("budget_ver4", "budget", vec![4]),
            ("survey results version 5", "survey_results", vec![5]),
            ("plan_rev7", "plan", vec![7]),
        ] {
            let v = version_name(stem);
            assert_eq!(v.base, base, "{stem}");
            assert_eq!(v.number, Some(number), "{stem}");
        }
    }

    #[test]
    fn dates_in_three_shapes_and_months() {
        assert_eq!(version_name("report_2024-03-09").date, Some((2024, 3, 9)));
        assert_eq!(version_name("report_20240309").date, Some((2024, 3, 9)));
        assert_eq!(version_name("report_2024_03_09").date, Some((2024, 3, 9)));
        assert_eq!(version_name("report_2024-03").date, Some((2024, 3, 0)));
        assert_eq!(version_name("report_2024-03-09").base, "report");
        // A month 13 or a year out of range is not a date.
        assert_eq!(version_name("report_2024-13-09").date, None);
        assert_eq!(version_name("report_1850-01-01").date, None);
    }

    #[test]
    fn markers_rank_below_and_above_the_plain_name() {
        assert_eq!(version_name("minutes_draft").rank, -1);
        assert_eq!(version_name("minutes_old_backup").rank, -2);
        assert_eq!(version_name("minutes").rank, 0);
        assert_eq!(version_name("minutes_final").rank, 1);
        assert!(version_name("minutes_final").marked());
        assert!(!version_name("minutes").marked());
    }

    #[test]
    fn words_and_numbers_that_only_look_like_versions() {
        for stem in [
            "part_1", "chapter2", "data_2", "figure 4", "overview", "version",
        ] {
            let v = version_name(stem);
            assert_eq!(v.number, None, "{stem}");
            assert_eq!(v.date, None, "{stem}");
        }
        // A word that merely starts with a marker is a word.
        assert_eq!(version_name("newsletter").rank, 0);
        assert_eq!(version_name("finalists").rank, 0);
        // Seven digits after `v` is a number in the name, not a version.
        assert_eq!(version_name("v1234567").number, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(name: &str, ideal: &str, values: &[&str]) -> ColumnProfile {
        let mut acc = content_scan::ContentAccumulator::new(true);
        for v in values {
            acc.push(v);
        }
        ColumnProfile {
            name: name.to_string(),
            current_type: ideal.to_string(),
            ideal_type: ideal.to_string(),
            row_count: values.len(),
            content: Some(Box::new(acc.finish(ideal))),
            ..Default::default()
        }
    }

    fn strings(prefix: &str, n: usize) -> Vec<String> {
        (0..n).map(|i| format!("{prefix}{i}")).collect()
    }

    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }

        fn below(&mut self, n: usize) -> usize {
            self.next() as usize % n
        }
    }

    /// A random set of tables with names, key-like columns, shared
    /// value pools and near-copies, shaped like the inputs the join
    /// finder sees.
    fn random_tables(rng: &mut Lcg) -> Vec<(String, Vec<ColumnProfile>)> {
        const TABLES: [&str; 11] = [
            "customers",
            "orders",
            "order_items",
            "users",
            "staff",
            "dim_customer",
            "products",
            "categories",
            "shippers",
            "departments",
            "events",
        ];
        const COLUMNS: [&str; 24] = [
            "id",
            "uuid",
            "customer_id",
            "customers",
            "customer",
            "order_id",
            "user_id",
            "users_id",
            "name",
            "email",
            "contact_email",
            "code",
            "country_code",
            "parent_user_id",
            "manager_staff_id",
            "staff_id",
            "sku",
            "amount",
            "Customer ID",
            "CustomerId",
            "dept_name",
            "department",
            "ShipVia",
            "shippers_id",
        ];
        const UUIDS: [&str; 6] = [
            "550e8400-e29b-41d4-a716-446655440000",
            "6fa459ea-ee8a-3ca4-894e-db77e160355e",
            "16fd2706-8baf-433b-82eb-8c7fada847da",
            "9b2d3c3e-4a1f-4a57-9c1e-0d7e1f9a2b10",
            "f47ac10b-58cc-4372-a567-0e02b2c3d479",
            "1b4e28ba-2fa1-11d2-883f-0016d3cca427",
        ];
        let n_tables = 6 + rng.below(30);
        let mut tables: Vec<(String, Vec<ColumnProfile>)> = Vec::new();
        for t in 0..n_tables {
            if t > 2 && rng.below(4) == 0 {
                // A near-copy of an earlier table.
                let from = rng.below(tables.len());
                let copy = tables[from].1.clone();
                tables.push((format!("{}_{t}", tables[from].0), copy));
                continue;
            }
            let name = TABLES[rng.below(TABLES.len())].to_string();
            let mut cols: Vec<ColumnProfile> = Vec::new();
            for _ in 0..2 + rng.below(6) {
                let cname = COLUMNS[rng.below(COLUMNS.len())];
                if cols.iter().any(|c| c.name == cname) {
                    continue;
                }
                let kind = rng.below(7);
                let (ideal, values): (&str, Vec<String>) = match kind {
                    0 | 1 => {
                        let k = 3 + rng.below(40);
                        let sparse = rng.below(3) == 0;
                        (
                            "i64",
                            (1..=k)
                                .map(|i| if sparse { i * 7 } else { i }.to_string())
                                .collect(),
                        )
                    }
                    2 | 3 => {
                        let prefix = ["a", "b", "c"][rng.below(3)];
                        ("String", strings(prefix, 5 + rng.below(60)))
                    }
                    4 => (
                        "UUID",
                        (0..2 + rng.below(5))
                            .map(|_| UUIDS[rng.below(UUIDS.len())].to_string())
                            .collect(),
                    ),
                    5 => (
                        "Email",
                        (0..2 + rng.below(5))
                            .map(|_| format!("u{}@example.com", rng.below(8)))
                            .collect(),
                    ),
                    _ => ("f64", vec!["1.5".to_string(), "2.5".to_string()]),
                };
                let refs: Vec<&str> = values.iter().map(String::as_str).collect();
                let mut col = profile(cname, ideal, &refs);
                col.sample_values = values.iter().take(3).cloned().collect();
                cols.push(col);
            }
            if cols.is_empty() {
                cols.push(profile("id", "i64", &["1", "2", "3"]));
            }
            tables.push((name, cols));
        }
        tables
    }

    fn describe(p: &PendingJoin) -> String {
        format!(
            "{}->{} dir={} key={:?} shared={:?} {:?} {:?} {:.6} {:?}",
            p.from,
            p.to,
            p.directed,
            p.key,
            p.shared_key,
            p.relation,
            p.confidence,
            p.score,
            p.evidence
        )
    }

    #[test]
    fn join_candidates_miss_no_join_a_scan_of_every_pair_finds() {
        // `KG_DIFF_ROUNDS` / `KG_DIFF_SEED` run a longer search.
        let rounds: usize = std::env::var("KG_DIFF_ROUNDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(400);
        let seed: u64 = std::env::var("KG_DIFF_SEED")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0x5eed);
        let mut rng = Lcg(seed);
        for round in 0..rounds {
            let owned = random_tables(&mut rng);
            let tables: Vec<(usize, usize, &str, &Vec<ColumnProfile>)> = owned
                .iter()
                .enumerate()
                .map(|(i, (n, c))| (i, i, n.as_str(), c))
                .collect();
            let canon: Vec<BTreeSet<String>> = tables
                .iter()
                .map(|t| t.3.iter().map(|c| canon_name(&c.name)).collect())
                .collect();
            let (roots, _) = near_duplicate_groups(&canon, DUPLICATE_SCHEMA_SIMILARITY);
            let mut size: HashMap<usize, usize> = HashMap::new();
            for r in &roots {
                *size.entry(*r).or_insert(0) += 1;
            }
            let group_of: Vec<usize> = roots
                .iter()
                .map(|r| if size[r] > 1 { *r } else { usize::MAX })
                .collect();
            let mut index_tables: BTreeMap<String, Vec<ColumnProfile>> = BTreeMap::new();
            for (n, c) in &owned {
                index_tables.entry(n.clone()).or_insert_with(|| {
                    c.iter()
                        .map(|x| ColumnProfile {
                            content: None,
                            ..x.clone()
                        })
                        .collect()
                });
            }
            let idx = LinkIndex::build(&index_tables);
            let sigs: Vec<Vec<ColSig>> = tables
                .iter()
                .map(|t| t.3.iter().map(col_sig).collect())
                .collect();
            let stems: Vec<Vec<String>> = tables.iter().map(|t| table_stem_forms(t.2)).collect();
            let mut all: BTreeMap<(usize, usize), PairPlan> = BTreeMap::new();
            for i in 0..tables.len() {
                for j in i + 1..tables.len() {
                    if group_of[i] == usize::MAX || group_of[i] != group_of[j] {
                        all.insert(
                            (i, j),
                            PairPlan {
                                by_value: true,
                                cols: Vec::new(),
                            },
                        );
                    }
                }
            }
            let want: Vec<String> = evaluate_joins(&tables, &sigs, &stems, &idx, all)
                .iter()
                .map(describe)
                .collect();
            let got: Vec<String> = evaluate_joins(
                &tables,
                &sigs,
                &stems,
                &idx,
                join_candidates(&tables, &group_of, &idx),
            )
            .iter()
            .map(describe)
            .collect();
            let missing: Vec<&String> = want.iter().filter(|w| !got.contains(w)).collect();
            let extra: Vec<&String> = got.iter().filter(|g| !want.contains(g)).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "round {round}: tables {:?}\nmissing from the candidates: {missing:#?}\nextra: {extra:#?}",
                owned
                    .iter()
                    .map(|t| (
                        &t.0,
                        t.1.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()
                    ))
                    .collect::<Vec<_>>()
            );
            assert_eq!(got, want);
        }
    }

    #[test]
    fn near_duplicate_groups_match_a_pairwise_scan() {
        let mut rng = Lcg(77);
        let names = [
            "id", "name", "email", "amount", "date", "zip", "city", "code", "x", "y", "z", "w",
        ];
        for round in 0..300 {
            let n = 2 + rng.below(40);
            let sets: Vec<BTreeSet<String>> = (0..n)
                .map(|_| {
                    let len = rng.below(8);
                    (0..len)
                        .map(|_| names[rng.below(names.len())].to_string())
                        .collect()
                })
                .collect();
            let (roots, best) = near_duplicate_groups(&sets, 0.8);
            // The pairwise scan this replaced.
            let mut parent: Vec<usize> = (0..n).collect();
            fn find(parent: &mut [usize], mut x: usize) -> usize {
                while parent[x] != x {
                    x = parent[x];
                }
                x
            }
            let mut want_best = vec![0.0f64; n];
            for i in 0..n {
                for j in i + 1..n {
                    let (a, c) = (&sets[i], &sets[j]);
                    if a.is_empty() || c.is_empty() {
                        continue;
                    }
                    let shared = a.intersection(c).count() as f64;
                    let jac = shared / (a.len() as f64 + c.len() as f64 - shared);
                    if jac >= 0.8 {
                        let (ri, rj) = (find(&mut parent, i), find(&mut parent, j));
                        if ri != rj {
                            parent[ri.max(rj)] = ri.min(rj);
                        }
                        want_best[i] = want_best[i].max(jac);
                        want_best[j] = want_best[j].max(jac);
                    }
                }
            }
            let want_roots: Vec<usize> = (0..n).map(|i| find(&mut parent, i)).collect();
            assert_eq!(roots, want_roots, "round {round}: groups for {sets:?}");
            assert_eq!(best, want_best, "round {round}: similarity for {sets:?}");
        }
    }

    #[test]
    #[cfg(any(feature = "xlsx", feature = "npy"))]
    fn ooxml_paragraphs_read_runs_tabs_entities_and_skip_fallbacks() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>Hello</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve"> world &amp; co</w:t></w:r></w:p><w:p><mc:AlternateContent><mc:Choice Requires="wps"><w:t>box</w:t></mc:Choice><mc:Fallback><w:pict><w:t>box</w:t></w:pict></mc:Fallback></mc:AlternateContent></w:p><w:p><m:oMath><m:r><m:t>x=1</m:t></m:r></m:oMath></w:p><w:p></w:p></w:body></w:document>"#;
        assert_eq!(
            ooxml_paragraphs(xml),
            vec!["Hello\t world & co", "box", "x=1"]
        );
        let slide = r#"<p:sld><a:p><a:r><a:t>Title</a:t></a:r><a:br/><a:r><a:t>line</a:t></a:r></a:p></p:sld>"#;
        assert_eq!(ooxml_paragraphs(slide), vec!["Title line"]);
    }

    #[test]
    #[cfg(any(feature = "xlsx", feature = "npy"))]
    fn only_external_relationship_targets_are_read() {
        let rels = r#"<Relationships><Relationship Id="rId1" Type="x/image" Target="media/image1.png"/><Relationship Id="rId2" Type="x/hyperlink" Target="https://example.com/a?b=1&amp;c=2" TargetMode="External"/></Relationships>"#;
        assert_eq!(
            external_targets(rels),
            vec!["https://example.com/a?b=1&c=2"]
        );
    }

    #[test]
    #[cfg(any(feature = "xlsx", feature = "npy"))]
    fn xml_entities_unescape_and_bad_ones_stay_literal() {
        assert_eq!(
            xml_unescape_text("&lt;a&gt; &#65;&#x42; &bogus; &"),
            "<a> AB &bogus; &"
        );
    }

    #[test]
    fn name_stems_drop_extension_and_copy_suffixes() {
        assert_eq!(name_stem("Report (1).pdf"), "report");
        assert_eq!(name_stem("report copy.docx"), "report");
        assert_eq!(name_stem("a.b.c.txt"), "a.b.c");
        assert_eq!(name_stem(".bashrc"), ".bashrc");
        assert_eq!(name_stem("version (2a).pdf"), "version (2a)");
    }

    fn words(text: &str) -> Vec<(String, bool)> {
        search_tokens(text)
    }

    #[test]
    fn search_words_split_on_punctuation_and_fold_case() {
        let plain = |w: &str| (w.to_string(), false);
        assert_eq!(
            words("Order_ID 42, Café"),
            vec![plain("order"), plain("id"), plain("42"), plain("café")]
        );
        assert_eq!(words("  --  "), Vec::new());
        // A trailing star makes the last word of the run a prefix.
        assert_eq!(words("ord*"), vec![("ord".to_string(), true)]);
        assert_eq!(words("a*b"), vec![("a".to_string(), true), plain("b")]);
    }

    #[test]
    fn search_cuts_spaceless_scripts_into_pairs() {
        let plain = |w: &str| (w.to_string(), false);
        assert_eq!(
            words("数据分析"),
            vec![plain("数据"), plain("据分"), plain("分析")]
        );
        // One character stands for itself; a Latin word beside it stays whole.
        assert_eq!(words("数"), vec![plain("数")]);
        assert_eq!(words("abc数据"), vec![plain("abc"), plain("数据")]);
        assert_eq!(words("数*"), vec![("数".to_string(), true)]);
    }

    fn tiny_graph() -> KnowledgeGraph {
        // a - b - c - d in a line; {a, b} and {c, d} are the communities.
        let node = |id: &str, community: usize| KgNode {
            id: id.to_string(),
            label: id.to_string(),
            node_type: NodeType::File,
            file_type: "csv".to_string(),
            source_file: Some(id.to_string()),
            attrs: json_support::Map::new(),
            community,
        };
        let edge = |s: usize, t: usize| KgEdge {
            source: s,
            target: t,
            relation: Relation::Joins,
            confidence: Conf::Extracted,
            score: 1.0,
            weight: 1.0,
            evidence: Vec::new(),
            directed: false,
            provenance: Provenance::Extracted,
            by: None,
            label: None,
        };
        KnowledgeGraph {
            input: "tiny".to_string(),
            nodes: vec![node("a", 0), node("b", 0), node("c", 1), node("d", 1)],
            edges: vec![edge(0, 1), edge(1, 2), edge(2, 3)],
            communities: vec![
                Community {
                    label: "left".to_string(),
                    members: vec![0, 1],
                },
                Community {
                    label: "right".to_string(),
                    members: vec![2, 3],
                },
            ],
            unresolved_references: 0,
            unlinked: Vec::new(),
        }
    }

    #[test]
    fn subgraph_keeps_the_nodes_within_depth_and_renumbers_communities() {
        let kg = tiny_graph();
        let one = subgraph(&kg, &[0], 1);
        assert_eq!(
            one.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert_eq!(one.edges.len(), 1);
        assert_eq!(one.communities.len(), 1);
        let two = subgraph(&kg, &[0], 2);
        assert_eq!(two.nodes.len(), 3);
        assert_eq!(two.edges.len(), 2);
        // Seeds in the far community: its number becomes 0 in the result.
        let far = subgraph(&kg, &[3], 1);
        assert_eq!(far.communities.len(), 1);
        assert!(far.nodes.iter().all(|n| n.community == 0));
        assert_eq!(far.communities[0].label, "right");
        // Degrees are recounted for the part that was kept.
        assert_eq!(
            far.nodes[0].attrs.get("degree"),
            Some(&JsonValue::from(1usize))
        );
    }

    #[test]
    fn modularity_matches_the_hand_computed_value() {
        // 3 links, 2 inside a community: a-b and c-d. Degrees 1,2,2,1.
        // Q = (1/3 - (3/6)^2) + (1/3 - (3/6)^2) = 2/3 - 1/2.
        let kg = tiny_graph();
        assert!((modularity(&kg) - (2.0 / 3.0 - 0.5)).abs() < 1e-12);
        let mut one = tiny_graph();
        for n in &mut one.nodes {
            n.community = 0;
        }
        assert!(modularity(&one).abs() < 1e-12);
        let mut none = tiny_graph();
        none.edges.clear();
        assert_eq!(modularity(&none), 0.0);
    }

    #[test]
    fn modularity_is_the_same_on_every_call() {
        // Many communities and weights that are not exact in binary: a sum
        // taken in a different order each call would differ in the last bits.
        let mut kg = tiny_graph();
        kg.nodes = (0..90usize)
            .map(|i| KgNode {
                id: format!("n{i}"),
                label: format!("n{i}"),
                node_type: NodeType::File,
                file_type: "csv".to_string(),
                source_file: None,
                attrs: json_support::Map::new(),
                community: i % 30,
            })
            .collect();
        kg.edges = (0..89usize)
            .map(|i| KgEdge {
                source: i,
                target: i + 1,
                relation: Relation::Joins,
                confidence: Conf::Extracted,
                score: 1.0,
                weight: 0.1 + (i as f64) * 0.037,
                evidence: Vec::new(),
                directed: false,
                provenance: Provenance::Extracted,
                by: None,
                label: None,
            })
            .collect();
        let first = modularity(&kg).to_bits();
        for _ in 0..40 {
            assert_eq!(modularity(&kg).to_bits(), first);
        }
    }

    #[test]
    fn streamed_graph_json_is_the_text_of_the_value_tree() {
        let mut graphs = vec![tiny_graph()];
        let mut no_links = tiny_graph();
        no_links.edges.clear();
        graphs.push(no_links);
        let mut empty = tiny_graph();
        empty.nodes.clear();
        empty.edges.clear();
        empty.communities.clear();
        graphs.push(empty);
        for kg in &graphs {
            let mut streamed = Vec::new();
            write_graph_json(kg, &mut streamed).unwrap();
            assert_eq!(
                String::from_utf8(streamed).unwrap(),
                json_support::to_pretty_string(&to_json(kg))
            );
        }
    }

    #[test]
    fn from_json_reads_links_listed_before_the_nodes_and_names_a_bad_link() {
        let kg = tiny_graph();
        let text = json_support::to_pretty_string(&to_json(&kg));
        let JsonValue::Object(doc) = json_support::from_str(&text).unwrap() else {
            panic!("a graph.json is an object");
        };
        // The same members, links first: a file from another writer may do this.
        let mut flipped = json_support::Map::new();
        for key in ["links", "nodes", "graph", "directed", "multigraph"] {
            flipped.insert(key.to_string(), doc.get(key).unwrap().clone());
        }
        let dir = std::env::temp_dir().join(format!("sniff-rs-kg-order-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("graph.json");
        fs::write(
            &path,
            json_support::to_pretty_string(&JsonValue::Object(flipped)),
        )
        .unwrap();
        let back = from_json(&path).unwrap();
        assert_eq!(back.nodes.len(), kg.nodes.len());
        assert_eq!(back.edges.len(), kg.edges.len());
        // A link to a node that is not there is an error that says so.
        let broken = text.replacen("\"target\": \"", "\"target\": \"no-such-", 1);
        fs::write(&path, broken).unwrap();
        let err = from_json(&path).err().unwrap().to_string();
        assert!(err.contains("unknown node"), "{err}");
        // So is a document that is not an object.
        fs::write(&path, "[1, 2]").unwrap();
        assert!(from_json(&path).is_err());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn search_scores_a_rarer_word_higher_and_needs_a_match() {
        let mut kg = tiny_graph();
        kg.nodes[0].label = "alpha budget".to_string();
        kg.nodes[1].label = "budget".to_string();
        kg.nodes[2].label = "budget".to_string();
        let hits = search(&kg, "alpha", None, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].node, 0);
        assert!(hits[0].fields.contains(&"label"));
        let all = search(&kg, "budget", None, 10);
        assert_eq!(all.len(), 3);
        assert!(search(&kg, "zzz", None, 10).is_empty());
        assert!(search(&kg, "", None, 10).is_empty());
        // A node-type filter and the result cap both apply.
        assert!(search(&kg, "budget", Some(NodeType::Table), 10).is_empty());
        assert_eq!(search(&kg, "budget", None, 2).len(), 2);
    }

    #[test]
    fn louvain_separates_two_loosely_linked_cliques_deterministically() {
        let mut edges = Vec::new();
        for (a, b) in [(0, 1), (0, 2), (1, 2), (3, 4), (3, 5), (4, 5)] {
            edges.push((a, b, 1.0));
        }
        edges.push((2, 3, 0.1));
        let first = louvain(7, &edges, 1.0);
        assert_eq!(first, louvain(7, &edges, 1.0));
        assert_eq!(first[0], first[1]);
        assert_eq!(first[1], first[2]);
        assert_eq!(first[3], first[4]);
        assert_eq!(first[4], first[5]);
        assert_ne!(first[0], first[3]);
        // Node 6 has no links: a community of its own.
        assert!(first[..6].iter().all(|c| *c != first[6]));
    }

    /// `column_join` over a two-table link index built from just the
    /// pair, the smallest index `join_candidate` can weigh against.
    fn join_pair(
        ta: &str,
        ca: &ColumnProfile,
        tb: &str,
        cb: &ColumnProfile,
    ) -> Option<(Conf, f64, String)> {
        let mut tables = BTreeMap::new();
        tables.insert(ta.to_string(), vec![ca.clone()]);
        tables.insert(tb.to_string(), vec![cb.clone()]);
        let (sig_a, sig_b) = (col_sig(ca), col_sig(cb));
        let (stems_a, stems_b) = (table_stem_forms(ta), table_stem_forms(tb));
        column_join(
            (ta, ca, &sig_a, &stems_a),
            (tb, cb, &sig_b, &stems_b),
            true,
            &LinkIndex::build(&tables),
        )
        .map(|j| (j.conf, j.score, j.evidence))
    }

    #[test]
    fn a_foreign_key_name_with_no_shared_values_is_not_a_join() {
        // The naming says "foreign key", the data says otherwise: two
        // disjoint ID spaces.
        let customers: Vec<String> = (1..=30).map(|i| i.to_string()).collect();
        let orders: Vec<String> = (1001..=1030).map(|i| i.to_string()).collect();
        let id = profile(
            "id",
            "i64",
            &customers.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let customer_id = profile(
            "customer_id",
            "i64",
            &orders.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        assert!(join_pair("customers", &id, "orders", &customer_id).is_none());
    }

    #[test]
    fn foreign_keys_join_when_their_values_overlap() {
        let ids: Vec<String> = (1..=30).map(|i| i.to_string()).collect();
        let refs: Vec<String> = (1..=30).map(|i| ((i % 10) + 1).to_string()).collect();
        let id = profile(
            "id",
            "i64",
            &ids.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let customer_id = profile(
            "customer_id",
            "i64",
            &refs.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let (conf, _, evidence) =
            join_pair("customers", &id, "orders", &customer_id).expect("joins");
        assert_eq!(conf, Conf::Extracted);
        assert!(evidence.contains("foreign-key naming"));
    }

    #[test]
    fn low_cardinality_empty_and_measurement_columns_never_join() {
        let roles_a = profile("role", "String", &["user", "model", "user", "model"]);
        let roles_b = profile("role", "String", &["model", "user"]);
        assert!(join_pair("a", &roles_a, "b", &roles_b).is_none());
        let empty_a = profile("user_id", "i64", &[]);
        let empty_b = profile("user_id", "i64", &[]);
        assert!(join_pair("a", &empty_a, "b", &empty_b).is_none());
        let counts: Vec<String> = (100..160).map(|i| i.to_string()).collect();
        let c: Vec<&str> = counts.iter().map(String::as_str).collect();
        let tokens_a = profile("token_count", "i64", &c);
        let tokens_b = profile("token_count", "i64", &c);
        assert!(join_pair("a", &tokens_a, "b", &tokens_b).is_none());
    }

    #[test]
    fn string_values_join_even_when_names_differ() {
        let skus = strings("SKU-", 40);
        let s: Vec<&str> = skus.iter().map(String::as_str).collect();
        let a = profile("product", "String", &s);
        let b = profile("item_code_text", "String", &s[..30]);
        let (conf, score, evidence) = join_pair("catalog", &a, "sales", &b).expect("joins");
        assert_eq!(conf, Conf::Extracted);
        assert!(score > 0.9, "{score}");
        assert!(evidence.contains("names differ"));
    }

    fn kg_file(rel: &str, text: &str, known: &Arc<KnownFiles>) -> KgFile {
        let _scan = ScanGuard::new(Some(known.clone()));
        let mut acc = content_scan::ContentAccumulator::new(false);
        acc.push(text);
        KgFile {
            rel: rel.to_string(),
            name: rel.rsplit('/').next().unwrap().to_string(),
            file_type: "txt".to_string(),
            kind: FileKind::Text,
            size: text.len() as u64,
            tables: Vec::new(),
            text: Some(acc.finish("String")),
            error: None,
            fixed_schema: false,
            truncated_scan: false,
            hash: None,
            meta: Vec::new(),
            code: None,
            people: Vec::new(),
            sheet_refs: Vec::new(),
            changes_with: Vec::new(),
            mtime: 0,
            image_hash: None,
            places: Vec::new(),
            days: Vec::new(),
        }
    }

    #[test]
    fn references_resolve_by_path_and_directory_before_ambiguity() {
        let known = Arc::new(KnownFiles::new(["data.csv", "a.txt", "b.txt", "c.txt"]));
        let files = vec![
            kg_file("x/data.csv", "", &known),
            kg_file("y/data.csv", "", &known),
            kg_file("x/a.txt", "load data.csv", &known),
            kg_file("z/b.txt", "load y/data.csv", &known),
            kg_file("z/c.txt", "load data.csv", &known),
        ];
        let kg = build("t".to_string(), files);
        let refs: Vec<(String, String, Conf)> = kg
            .edges
            .iter()
            .filter(|e| e.relation == Relation::References)
            .map(|e| {
                (
                    kg.nodes[e.source].id.clone(),
                    kg.nodes[e.target].id.clone(),
                    e.confidence,
                )
            })
            .collect();
        assert!(refs.contains(&("x/a.txt".into(), "x/data.csv".into(), Conf::Extracted)));
        assert!(refs.contains(&("z/b.txt".into(), "y/data.csv".into(), Conf::Extracted)));
        assert!(refs.contains(&("z/c.txt".into(), "x/data.csv".into(), Conf::Ambiguous)));
        assert!(refs.contains(&("z/c.txt".into(), "y/data.csv".into(), Conf::Ambiguous)));
        assert_eq!(refs.len(), 4);
    }

    #[test]
    fn many_identifiers_shared_by_two_files_collapse_into_one_link() {
        let known = Arc::new(KnownFiles::new(Vec::<&str>::new()));
        let emails: String = (0..40).map(|i| format!("user{i}@example.org ")).collect();
        let files = vec![
            kg_file("a.txt", &emails, &known),
            kg_file("b.txt", &emails, &known),
        ];
        let kg = build("t".to_string(), files);
        let entities = kg
            .nodes
            .iter()
            .filter(|n| n.node_type == NodeType::Entity)
            .count();
        assert_eq!(entities, ENTITY_NODES_PER_FILE_SET);
        let shares: Vec<&KgEdge> = kg
            .edges
            .iter()
            .filter(|e| e.relation == Relation::SharesIds)
            .collect();
        assert_eq!(shares.len(), 1);
        // 40 emails plus the domain they share; 12 are nodes.
        assert!(
            shares[0].evidence[0].starts_with("29 more identifiers"),
            "{:?}",
            shares[0].evidence
        );
    }

    #[test]
    fn the_graph_round_trips_through_graph_json() {
        let known = Arc::new(KnownFiles::new(["b.txt"]));
        let files = vec![
            kg_file("a.txt", "see b.txt and ops@example.org", &known),
            kg_file("b.txt", "mail ops@example.org", &known),
        ];
        let kg = build("t".to_string(), files);
        let dir = std::env::temp_dir().join(format!("sniff-kg-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("graph.json");
        fs::write(&path, json_support::to_pretty_string(&to_json(&kg))).unwrap();
        assert!(looks_like_graph_json(&path));
        let back = from_json(&path).unwrap();
        assert_eq!(back.nodes.len(), kg.nodes.len());
        assert_eq!(back.edges.len(), kg.edges.len());
        assert_eq!(back.communities.len(), kg.communities.len());
        for (x, y) in kg.edges.iter().zip(&back.edges) {
            assert_eq!(
                (x.source, x.target, x.relation, x.confidence),
                (y.source, y.target, y.relation, y.confidence)
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
