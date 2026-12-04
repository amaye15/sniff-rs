use super::*;

/// `(words, help)`: a command as typed after `sniff-rs`, and its help.
/// The empty command is the profiler itself.
const COMMANDS: &[(&str, &str)] = &[
    ("", HELP_TEXT),
    ("diff", DIFF_HELP_TEXT),
    ("explain", EXPLAIN_HELP_TEXT),
    ("path", PATH_HELP_TEXT),
    ("rank", RANK_HELP_TEXT),
    ("search", SEARCH_HELP_TEXT),
    ("neighbors", NEIGHBORS_HELP_TEXT),
    ("subgraph", SUBGRAPH_HELP_TEXT),
    ("communities", COMMUNITIES_HELP_TEXT),
    ("graph", GRAPH_HELP_TEXT),
    ("graph merge", GRAPH_MERGE_HELP_TEXT),
    ("graph hook", graph_hook::GRAPH_HOOK_HELP_TEXT),
    ("completions", COMPLETIONS_HELP_TEXT),
    ("mcp", MCP_HELP_TEXT),
    ("agent", AGENT_HELP_TEXT),
];

/// Subcommands whose second word is an action from a fixed list.
const ACTIONS: &[(&str, &[&str])] = &[
    ("agent", &["init", "install", "print"]),
    ("graph hook", &["install", "uninstall"]),
];

pub(super) const SHELLS: [&str; 4] = ["bash", "zsh", "fish", "powershell"];

struct Flag {
    /// `--name`, or `-h`.
    name: String,
    takes_value: bool,
    values: Vec<String>,
}

struct Command {
    /// `"graph merge"`, or `""` for the profiler.
    words: &'static str,
    /// One line, from the help's first line (`sniff-rs diff - compare ...`).
    summary: String,
    flags: Vec<Flag>,
}

/// The options a help text lists: lines inside `OPTIONS:` with at most
/// eight spaces of indent that start with a dash (longer-indented lines
/// continue the description above them).
fn flags_in(help: &str) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut in_options = false;
    for line in help.lines() {
        if line.trim_end() == "OPTIONS:" {
            in_options = true;
            continue;
        }
        if !in_options {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let t = line.trim_start();
        if indent > 8 || !t.starts_with('-') {
            continue;
        }
        // The spec ends where the description starts: two spaces.
        let spec = t.split("  ").next().unwrap_or(t);
        let takes_value = spec.contains('<');
        for part in spec.split(", ") {
            let name = part.split_whitespace().next().unwrap_or("");
            if name.starts_with('-') && !out.iter().any(|(n, _)| n == name) {
                out.push((name.to_string(), takes_value));
            }
        }
    }
    out
}

fn summary_of(help: &str) -> String {
    let first = help.lines().next().unwrap_or("");
    match first.split_once(" - ") {
        Some((_, rest)) => rest.trim().to_string(),
        None => String::new(),
    }
}

fn values_for(words: &str, flag: &str) -> Vec<String> {
    let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    match flag {
        "--output-format" => match words {
            "" => v(&["md", "json", "json-schema", "sql"]),
            "graph" => {
                let mut all = v(&["md", "json"]);
                all.extend(
                    knowledge_graph::EXPORT_FORMATS
                        .iter()
                        .map(|s| s.to_string()),
                );
                all
            }
            _ => v(&["md", "json"]),
        },
        "--sql-mode" => v(&["inline", "staging"]),
        "--format" if words.is_empty() || words == "diff" => FORMAT_CATALOG
            .iter()
            .filter(|f| !f.directory)
            .map(|f| f.name.to_string())
            .collect(),
        "--encoding" => v(&[
            "utf-8",
            "utf-16",
            "utf-16le",
            "utf-16be",
            "utf-32",
            "utf-32le",
            "utf-32be",
            "windows-1252",
            "latin1",
            "iso-8859-1",
            "iso-8859-15",
            "cp437",
            "cp866",
            "koi8-r",
            "macintosh",
            "shift_jis",
            "euc-jp",
            "iso-2022-jp",
            "euc-kr",
            "gbk",
            "gb18030",
            "big5",
        ]),
        "--confidence" => v(&["extracted", "inferred", "any"]),
        "--relation" => knowledge_graph::relation_names()
            .into_iter()
            .map(str::to_string)
            .collect(),
        "--export" => knowledge_graph::EXPORT_FORMATS
            .iter()
            .map(|s| s.to_string())
            .collect(),
        "--sort" => v(&["degree", "importance"]),
        "--type" => knowledge_graph::node_type_names()
            .into_iter()
            .map(str::to_string)
            .collect(),
        "--assistant" => v(&["claude", "cursor", "codex", "gemini", "vscode", "windsurf"]),
        _ => Vec::new(),
    }
}

fn commands() -> Vec<Command> {
    COMMANDS
        .iter()
        .map(|&(words, help)| Command {
            words,
            summary: summary_of(help),
            flags: flags_in(help)
                .into_iter()
                .map(|(name, takes_value)| Flag {
                    values: if takes_value {
                        values_for(words, &name)
                    } else {
                        Vec::new()
                    },
                    takes_value,
                    name,
                })
                .collect(),
        })
        .collect()
}

/// The first words of the subcommands (`graph merge` is under `graph`).
fn subcommand_names(cmds: &[Command]) -> Vec<&'static str> {
    cmds.iter()
        .filter(|c| !c.words.is_empty() && !c.words.contains(' '))
        .map(|c| c.words)
        .collect()
}

/// The second words of the `graph` subcommands (`merge`, `hook`).
fn graph_subs(cmds: &[Command]) -> Vec<&'static str> {
    cmds.iter()
        .filter_map(|c| c.words.strip_prefix("graph "))
        .collect()
}

/// The word position of the action of `cmd` (`agent install`: 2,
/// `graph hook install`: 3).
fn action_position(cmd: &str) -> usize {
    cmd.split(' ').count() + 1
}

fn id_of(words: &str) -> String {
    words.replace(' ', "_")
}

pub(super) fn script(shell: &str) -> Result<String> {
    let cmds = commands();
    match shell {
        "bash" => Ok(bash(&cmds)),
        "zsh" => Ok(zsh(&cmds)),
        "fish" => Ok(fish(&cmds)),
        "powershell" | "pwsh" => Ok(powershell(&cmds)),
        other => bail!(
            "unknown shell {other:?} - choose one of {}",
            SHELLS.join(", ")
        ),
    }
}

fn bash(cmds: &[Command]) -> String {
    let subs = subcommand_names(cmds).join(" ");
    let mut s = String::new();
    s.push_str("# bash completion for sniff-rs. Load it with:\n");
    s.push_str("#   source <(sniff-rs completions bash)\n");
    s.push_str("_sniff_rs() {\n");
    s.push_str("    local cur prev cmd\n");
    s.push_str("    cur=\"${COMP_WORDS[COMP_CWORD]}\"\n");
    s.push_str("    prev=\"${COMP_WORDS[COMP_CWORD-1]}\"\n");
    s.push_str("    cmd=\"\"\n");
    s.push_str("    case \"${COMP_WORDS[1]}\" in\n");
    s.push_str(&format!(
        "        {}) cmd=\"${{COMP_WORDS[1]}}\" ;;\n",
        subs.replace(' ', "|")
    ));
    s.push_str("    esac\n");
    for sub in graph_subs(cmds) {
        s.push_str(&format!(
            "    if [[ \"$cmd\" == graph && \"${{COMP_WORDS[2]}}\" == {sub} ]]; then cmd=graph_{sub}; fi\n"
        ));
    }
    s.push_str("    case \"$cmd:$prev\" in\n");
    for c in cmds {
        for f in &c.flags {
            if !f.values.is_empty() {
                s.push_str(&format!(
                        "        \"{}:{}\") COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ); return ;;\n",
                        id_of(c.words),
                        f.name,
                        f.values.join(" ")
                    ));
            }
        }
    }
    s.push_str("    esac\n");
    s.push_str("    local opts\n");
    s.push_str("    case \"$cmd\" in\n");
    for c in cmds {
        let names: Vec<&str> = c.flags.iter().map(|f| f.name.as_str()).collect();
        let label = if c.words.is_empty() {
            "\"\"".to_string()
        } else {
            id_of(c.words)
        };
        s.push_str(&format!(
            "        {label}) opts=\"{}\" ;;\n",
            names.join(" ")
        ));
    }
    s.push_str("    esac\n");
    s.push_str("    if [[ \"$cur\" == -* ]]; then\n");
    s.push_str("        COMPREPLY=( $(compgen -W \"$opts\" -- \"$cur\") )\n");
    s.push_str("    elif [[ $COMP_CWORD -eq 1 ]]; then\n");
    s.push_str(&format!(
        "        COMPREPLY=( $(compgen -W \"{subs}\" -- \"$cur\") $(compgen -f -- \"$cur\") )\n"
    ));
    s.push_str("    elif [[ \"$cmd\" == graph && $COMP_CWORD -eq 2 ]]; then\n");
    s.push_str(&format!(
        "        COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") $(compgen -f -- \"$cur\") )\n",
        graph_subs(cmds).join(" ")
    ));
    for (cmd, actions) in ACTIONS {
        s.push_str(&format!(
            "    elif [[ \"$cmd\" == {} && $COMP_CWORD -eq {} ]]; then\n",
            id_of(cmd),
            action_position(cmd)
        ));
        s.push_str(&format!(
            "        COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") )\n",
            actions.join(" ")
        ));
    }
    s.push_str("    else\n");
    s.push_str("        COMPREPLY=( $(compgen -f -- \"$cur\") )\n");
    s.push_str("    fi\n");
    s.push_str("}\n");
    s.push_str("complete -o filenames -o bashdefault -F _sniff_rs sniff-rs\n");
    s
}

/// Flags whose value is a file or directory name.
fn is_path_flag(name: &str) -> bool {
    name.contains("dir")
        || matches!(
            name,
            "--config" | "--links" | "--resolution-sql" | "--obsidian" | "--widths-file"
        )
}

fn zsh_quote(text: &str) -> String {
    text.replace('\'', "'\\''")
}

fn zsh(cmds: &[Command]) -> String {
    let mut s = String::new();
    s.push_str("#compdef sniff-rs\n");
    s.push_str("# zsh completion for sniff-rs. Put it on your fpath as _sniff-rs, or:\n");
    s.push_str("#   source <(sniff-rs completions zsh)\n");
    s.push_str("_sniff-rs() {\n");
    s.push_str("    local -a subcommands\n    subcommands=(\n");
    for c in cmds
        .iter()
        .filter(|c| !c.words.is_empty() && !c.words.contains(' '))
    {
        s.push_str(&format!(
            "        '{}:{}'\n",
            c.words,
            zsh_quote(&c.summary.replace(':', " "))
        ));
    }
    s.push_str("    )\n");
    s.push_str("    local cmd=\"\"\n");
    s.push_str("    if (( CURRENT > 2 )) && (( ${subcommands[(I)${words[2]}:*]} )); then cmd=${words[2]}; fi\n");
    for sub in graph_subs(cmds) {
        s.push_str(&format!(
            "    if [[ $cmd == graph && ${{words[3]}} == {sub} ]]; then cmd=graph_{sub}; fi\n"
        ));
    }
    s.push_str("    if (( CURRENT == 2 )); then\n");
    s.push_str("        _describe -t subcommands 'subcommand' subcommands\n");
    s.push_str("        _files\n");
    s.push_str("        return\n    fi\n");
    s.push_str("    case $cmd in\n");
    for c in cmds {
        let label = if c.words.is_empty() {
            "''".to_string()
        } else {
            id_of(c.words)
        };
        s.push_str(&format!("        {label})\n            _arguments \\\n"));
        for f in &c.flags {
            let spec = if f.takes_value {
                let action = if !f.values.is_empty() {
                    format!("({})", f.values.join(" "))
                } else if is_path_flag(&f.name) {
                    "_files".to_string()
                } else {
                    " ".to_string()
                };
                format!("'{}=:value:{}'", f.name, zsh_quote(&action))
            } else {
                format!("'{}'", f.name)
            };
            s.push_str(&format!("                {spec} \\\n"));
        }
        // The words of the subcommand come first, so the action is the
        // argument after them.
        if let Some((_, actions)) = ACTIONS.iter().find(|(w, _)| *w == c.words) {
            s.push_str(&format!(
                "                '{}:action:({})' \\\n",
                action_position(c.words),
                actions.join(" ")
            ));
        }
        s.push_str("                '*:file:_files'\n            ;;\n");
    }
    s.push_str("    esac\n}\n");
    s.push_str("if [[ ${funcstack[1]} == _sniff-rs ]]; then _sniff-rs \"$@\"; else compdef _sniff-rs sniff-rs; fi\n");
    s
}

fn fish(cmds: &[Command]) -> String {
    let subs = subcommand_names(cmds);
    let mut s = String::new();
    s.push_str("# fish completion for sniff-rs. Load it with:\n");
    s.push_str("#   sniff-rs completions fish | source\n");
    for c in cmds
        .iter()
        .filter(|c| !c.words.is_empty() && !c.words.contains(' '))
    {
        s.push_str(&format!(
            "complete -c sniff-rs -n '__fish_use_subcommand' -a {} -d '{}'\n",
            c.words,
            c.summary.replace('\'', "")
        ));
    }
    let graph_subs = graph_subs(cmds);
    for c in cmds.iter().filter(|c| c.words.starts_with("graph ")) {
        s.push_str(&format!(
            "complete -c sniff-rs -n '__fish_seen_subcommand_from graph; and not __fish_seen_subcommand_from {}' -a {} -d '{}'\n",
            graph_subs.join(" "),
            &c.words["graph ".len()..],
            c.summary.replace('\'', "")
        ));
    }
    // Each word of a command must be there (`graph hook`: graph and hook).
    let seen_all = |words: &str| {
        words
            .split(' ')
            .map(|w| format!("__fish_seen_subcommand_from {w}"))
            .collect::<Vec<_>>()
            .join("; and ")
    };
    for (cmd, actions) in ACTIONS {
        s.push_str(&format!(
            "complete -c sniff-rs -n '{}; and not __fish_seen_subcommand_from {1}' -a '{1}'\n",
            seen_all(cmd),
            actions.join(" ")
        ));
    }
    for c in cmds {
        let cond = if c.words.is_empty() {
            format!("-n 'not __fish_seen_subcommand_from {}'", subs.join(" "))
        } else if c.words.starts_with("graph ") {
            format!("-n '{}'", seen_all(c.words))
        } else if c.words == "graph" {
            format!(
                "-n '__fish_seen_subcommand_from graph; and not __fish_seen_subcommand_from {}'",
                graph_subs.join(" ")
            )
        } else {
            format!("-n '__fish_seen_subcommand_from {}'", c.words)
        };
        for f in &c.flags {
            let mut line = format!("complete -c sniff-rs {cond}");
            if let Some(long) = f.name.strip_prefix("--") {
                line.push_str(&format!(" -l {long}"));
            } else if let Some(short) = f.name.strip_prefix('-') {
                line.push_str(&format!(" -s {short}"));
            }
            if f.takes_value {
                if f.values.is_empty() {
                    line.push_str(if is_path_flag(&f.name) {
                        " -r -F"
                    } else {
                        " -x"
                    });
                } else {
                    line.push_str(&format!(" -x -a '{}'", f.values.join(" ")));
                }
            }
            line.push('\n');
            s.push_str(&line);
        }
    }
    s
}

fn powershell(cmds: &[Command]) -> String {
    let subs = subcommand_names(cmds);
    let mut s = String::new();
    s.push_str("# PowerShell completion for sniff-rs. Load it with:\n");
    s.push_str("#   sniff-rs completions powershell | Out-String | Invoke-Expression\n");
    s.push_str("Register-ArgumentCompleter -Native -CommandName 'sniff-rs' -ScriptBlock {\n");
    s.push_str("    param($wordToComplete, $commandAst, $cursorPosition)\n");
    s.push_str("    $words = @($commandAst.CommandElements | ForEach-Object { $_.ToString() })\n");
    s.push_str(&format!(
        "    $subs = @({})\n",
        subs.iter()
            .map(|w| format!("'{w}'"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    s.push_str("    $cmd = ''\n");
    s.push_str("    if ($words.Count -gt 1 -and $subs -contains $words[1]) { $cmd = $words[1] }\n");
    for sub in graph_subs(cmds) {
        s.push_str(&format!(
            "    if ($cmd -eq 'graph' -and $words.Count -gt 2 -and $words[2] -eq '{sub}') {{ $cmd = 'graph_{sub}' }}\n"
        ));
    }
    s.push_str("    $prev = if ($wordToComplete -eq '') { $words[-1] } else { if ($words.Count -gt 1) { $words[-2] } else { '' } }\n");
    s.push_str("    $values = @{\n");
    for c in cmds {
        for f in &c.flags {
            if !f.values.is_empty() {
                s.push_str(&format!(
                    "        '{}:{}' = @({})\n",
                    id_of(c.words),
                    f.name,
                    f.values
                        .iter()
                        .map(|v| format!("'{v}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        }
    }
    s.push_str("    }\n");
    s.push_str("    $key = \"${cmd}:${prev}\"\n");
    s.push_str("    if ($values.ContainsKey($key)) {\n");
    s.push_str("        $values[$key] | Where-Object { $_ -like \"$wordToComplete*\" } | ForEach-Object {\n");
    s.push_str("            [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n");
    s.push_str("        }\n        return\n    }\n");
    s.push_str("    $flags = @{\n");
    for c in cmds {
        let names: Vec<String> = c.flags.iter().map(|f| format!("'{}'", f.name)).collect();
        s.push_str(&format!(
            "        '{}' = @({})\n",
            id_of(c.words),
            names.join(", ")
        ));
    }
    s.push_str("    }\n");
    s.push_str("    if ($wordToComplete -like '-*') {\n");
    s.push_str("        $flags[$cmd] | Where-Object { $_ -like \"$wordToComplete*\" } | ForEach-Object {\n");
    s.push_str("            [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterName', $_)\n");
    s.push_str("        }\n");
    // `sniff-rs agent <TAB>` (two words and an empty one) or
    // `sniff-rs agent in<TAB>`: the action, before the subcommand branch.
    for (cmd, actions) in ACTIONS {
        let n = action_position(cmd);
        s.push_str(&format!(
            "    }} elseif ($cmd -eq '{}' -and (($words.Count -eq {n} -and $wordToComplete -eq '') -or ($words.Count -eq {} -and $wordToComplete -ne ''))) {{\n",
            id_of(cmd),
            n + 1
        ));
        s.push_str(&format!(
            "        @({}) | Where-Object {{ $_ -like \"$wordToComplete*\" }} | ForEach-Object {{\n",
            actions
                .iter()
                .map(|a| format!("'{a}'"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        s.push_str("            [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n");
        s.push_str("        }\n");
    }
    s.push_str("    } elseif ($words.Count -le 2) {\n");
    s.push_str(
        "        $subs | Where-Object { $_ -like \"$wordToComplete*\" } | ForEach-Object {\n",
    );
    s.push_str("            [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)\n");
    s.push_str("        }\n");
    s.push_str("    }\n");
    s.push_str("}\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_come_out_of_the_options_section_only() {
        let help = "USAGE:\n    sniff-rs x\n\n    prose with --not-a-flag in it\n\nOPTIONS:\n        --samples <N>   how many\n                        --wrapped-mention in a description\n    -h, --help          Print this help\n        --combine       one output\n";
        let flags = flags_in(help);
        let names: Vec<&str> = flags.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["--samples", "-h", "--help", "--combine"]);
        assert!(flags[0].1);
        assert!(!flags[3].1);
    }

    #[test]
    fn every_command_lists_its_help_and_the_main_flags_are_found() {
        let cmds = commands();
        assert_eq!(cmds.len(), COMMANDS.len());
        for c in &cmds {
            assert!(
                c.flags.iter().any(|f| f.name == "--help"),
                "{:?} lists no --help",
                c.words
            );
        }
        let main = &cmds[0];
        for want in [
            "--output-format",
            "--format",
            "--encoding",
            "--nrows",
            "--combine",
        ] {
            assert!(
                main.flags.iter().any(|f| f.name == want),
                "main lacks {want}"
            );
        }
        let of = main
            .flags
            .iter()
            .find(|f| f.name == "--output-format")
            .unwrap();
        assert_eq!(of.values, ["md", "json", "json-schema", "sql"]);
        let graph = cmds.iter().find(|c| c.words == "graph").unwrap();
        assert!(graph.flags.iter().any(|f| f.name == "--export"));
        assert!(graph.flags.iter().any(|f| f.name == "--links"));
        let merge = cmds.iter().find(|c| c.words == "graph merge").unwrap();
        assert!(merge.flags.iter().any(|f| f.name == "--by"));
    }

    #[test]
    fn every_value_list_names_something_the_parser_accepts() {
        let cmds = commands();
        for c in &cmds {
            for f in &c.flags {
                if f.name == "--relation" {
                    for v in &f.values {
                        assert!(knowledge_graph::Relation::parse(v).is_some(), "{v}");
                    }
                }
                if f.name == "--type" {
                    for v in &f.values {
                        assert!(knowledge_graph::NodeType::parse(v).is_some(), "{v}");
                    }
                }
                if f.name == "--format" && c.words.is_empty() {
                    assert!(f.values.iter().any(|v| v == "csv"));
                    assert!(!f.values.iter().any(|v| v == "delta"));
                }
            }
        }
    }

    #[test]
    fn each_script_mentions_every_subcommand_and_rejects_an_unknown_shell() {
        for shell in SHELLS {
            let text = script(shell).unwrap();
            for sub in subcommand_names(&commands()) {
                assert!(text.contains(sub), "{shell} script lacks {sub}");
            }
            // fish spells a long flag `-l name`.
            let flag = if shell == "fish" {
                "-l output-format"
            } else {
                "--output-format"
            };
            assert!(text.contains(flag), "{shell}");
        }
        let err = script("tcsh").unwrap_err().to_string();
        assert!(
            err.contains("unknown shell") && err.contains("bash"),
            "{err}"
        );
    }
}
