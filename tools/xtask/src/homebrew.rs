//! `xtask homebrew VERSION SUMS_FILE`: renders the Homebrew formula for one
//! release. The release workflow runs it and pushes the result to the tap.
//!
//! The template is `dist/homebrew/sniff-rs.rb`, compiled into this binary.
//! The command makes these changes to the template:
//!
//! - `version "0.1.0"` becomes `version "VERSION"`.
//! - Each `/v0.1.0/` in a download URL becomes `/vVERSION/`.
//! - Each `UPDATE_ME_FROM_SHA256SUMS_TXT` becomes the checksum of the
//!   archive that the nearest `url` line above it names.
//!
//! SUMS_FILE is the output of `sha256sum`: one `DIGEST  NAME` pair per line.
//! The command fails when the file has no checksum for an archive.

const TEMPLATE: &str = include_str!("../../../dist/homebrew/sniff-rs.rb");
const PLACEHOLDER: &str = "UPDATE_ME_FROM_SHA256SUMS_TXT";

/// Reads `sha256sum` output into `(name, digest)` pairs. A leading `*` on a
/// name (the binary-mode marker) is dropped.
fn parse_sums(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut sums = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next(), parts.next()) {
            (Some(digest), Some(name), None) => {
                sums.push((name.trim_start_matches('*').to_string(), digest.to_string()));
            }
            _ => return Err(format!("sums file line {}: expected `DIGEST NAME`", n + 1)),
        }
    }
    Ok(sums)
}

/// The archive name on a `url` line: the text between `/sniff-rs-` and a
/// closing `"`, ending in `.tar.gz`, with no `/` inside. Returns the name
/// with its `sniff-rs-` prefix.
fn archive_on_line(line: &str) -> Option<&str> {
    let mut from = 0;
    while let Some(i) = line[from..].find("/sniff-rs-") {
        let start = from + i + 1;
        let rest = &line[start..];
        let end = rest.find(['/', '"']).unwrap_or(rest.len());
        let name = &rest[..end];
        let stopped_on_quote = rest[end..].starts_with('"');
        if stopped_on_quote
            && name
                .strip_suffix(".tar.gz")
                .is_some_and(|stem| stem.len() > "sniff-rs-".len())
        {
            return Some(name);
        }
        from = start;
    }
    None
}

/// Renders `template` for `version` with the checksums in `sums`.
pub fn render(template: &str, version: &str, sums: &str) -> Result<String, String> {
    let sums = parse_sums(sums)?;
    let mut out = String::with_capacity(template.len() + 64);
    let mut last_asset: Option<String> = None;
    for line in template.lines() {
        let mut line = line
            .replace("version \"0.1.0\"", &format!("version \"{version}\""))
            .replace("/v0.1.0/", &format!("/v{version}/"));
        if let Some(name) = archive_on_line(&line) {
            last_asset = Some(name.to_string());
        }
        if line.contains(PLACEHOLDER) {
            let digest = last_asset
                .as_ref()
                .and_then(|a| sums.iter().find(|(name, _)| name == a))
                .map(|(_, digest)| digest)
                .ok_or_else(|| {
                    format!(
                        "no checksum for {}",
                        last_asset.as_deref().unwrap_or("(no archive)")
                    )
                })?;
            line = line.replace(PLACEHOLDER, digest);
        }
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

/// The `homebrew` subcommand: prints the formula on stdout.
pub fn run(args: &[String]) -> Result<bool, String> {
    let [version, sums_path] = args else {
        return Err("usage: xtask homebrew VERSION SUMS_FILE".into());
    };
    let sums =
        std::fs::read_to_string(sums_path).map_err(|e| format!("can't read {sums_path}: {e}"))?;
    let formula = render(TEMPLATE, version, &sums)?;
    use std::io::Write as _;
    std::io::stdout()
        .write_all(formula.as_bytes())
        .map_err(|e| format!("can't write the formula: {e}"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUMS: &str = "\
aaaa  sniff-rs-aarch64-apple-darwin.tar.gz
bbbb  sniff-rs-x86_64-apple-darwin.tar.gz
cccc  sniff-rs-aarch64-unknown-linux-gnu.tar.gz
dddd *sniff-rs-x86_64-unknown-linux-gnu.tar.gz
eeee  sniff-rs-x86_64-pc-windows-msvc.zip
";

    #[test]
    fn each_archive_gets_its_own_checksum_and_the_version_changes() {
        let out = render(TEMPLATE, "9.8.7", SUMS).unwrap();
        assert!(out.contains("version \"9.8.7\""));
        assert!(!out.contains("0.1.0"));
        assert!(!out.contains(PLACEHOLDER));
        let url = "/v9.8.7/sniff-rs-aarch64-apple-darwin.tar.gz\"\n      sha256 \"aaaa\"";
        assert!(out.contains(url), "{out}");
        let url = "/v9.8.7/sniff-rs-x86_64-unknown-linux-gnu.tar.gz\"\n      sha256 \"dddd\"";
        assert!(out.contains(url), "{out}");
        assert!(out.ends_with("end\n"));
    }

    #[test]
    fn a_missing_checksum_is_an_error_that_names_the_archive() {
        let sums = "aaaa  sniff-rs-aarch64-apple-darwin.tar.gz\n";
        let err = render(TEMPLATE, "1.0.0", sums).unwrap_err();
        assert_eq!(err, "no checksum for sniff-rs-x86_64-apple-darwin.tar.gz");
    }

    #[test]
    fn a_malformed_sums_line_is_an_error() {
        assert!(parse_sums("onlyonetoken\n").is_err());
        assert!(parse_sums("a b c\n").is_err());
        assert_eq!(parse_sums("\n\n").unwrap(), vec![]);
    }

    #[test]
    fn the_archive_name_is_found_only_on_a_quoted_tar_gz_url() {
        let line = "      url \"https://h/releases/download/v1/sniff-rs-a-b.tar.gz\"";
        assert_eq!(archive_on_line(line), Some("sniff-rs-a-b.tar.gz"));
        assert_eq!(archive_on_line("url \"https://h/sniff-rs-a.zip\""), None);
        assert_eq!(archive_on_line("url \"https://h/sniff-rs-.tar.gz\""), None);
        assert_eq!(archive_on_line("# see /sniff-rs-x.tar.gz here"), None);
    }
}
