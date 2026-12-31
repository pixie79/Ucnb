//! The examples folder is tried, so that what people copy from is correct.
use std::path::Path;
use std::process::Command;

fn ucnb(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ucnb"))
        .args(args)
        .env_remove("UCNB_CONFIG")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .output()
        .unwrap()
}

#[test]
fn every_example_config_is_a_valid_config() {
    let mut seen = 0;
    for file in std::fs::read_dir("examples/config").unwrap() {
        let file = file.unwrap().path();
        ucnb::config::Config::load(Some(&file))
            .unwrap_or_else(|e| panic!("{}: {e:#}", file.display()));
        seen += 1;
    }
    assert_eq!(seen, 5);
}

#[test]
fn the_example_jobs_pass_their_check_and_the_readme_shows_their_graph() {
    let root = "examples/jobs-repo";
    let check = ucnb(&["jobs", "check", "--root", root]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let graph = ucnb(&["jobs", "graph", "--root", root]);
    let graph = String::from_utf8_lossy(&graph.stdout).replace("\r\n", "\n");
    let readme = std::fs::read_to_string(Path::new(root).join("README.md")).unwrap();
    assert!(
        readme.replace("\r\n", "\n").contains(graph.trim_end()),
        "{graph}"
    );
    // Its platform file's stack section becomes a template.
    let infra = ucnb(&["jobs", "infra", "--root", root]);
    assert!(
        infra.status.success(),
        "{}",
        String::from_utf8_lossy(&infra.stderr)
    );
    let template: serde_json::Value = serde_json::from_slice(&infra.stdout).unwrap();
    assert_eq!(template["AWSTemplateFormatVersion"], "2010-09-09");
    assert!(template["Resources"]["CriticalAlarm"].is_object());
}

#[test]
fn the_first_example_notebook_runs_with_no_workspace_and_no_writing() {
    let notebook = "examples/notebooks/first-look.ipynb";
    let run = ucnb(&["--local", "run", notebook, "--param", "min_stake=150"]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(String::from_utf8_lossy(&run.stdout).contains("football"));
}

/// Needs uv, which builds a Python environment on the first run: skipped where there is none.
#[test]
fn the_python_example_notebook_runs() {
    if Command::new("uv").arg("--version").output().is_err() {
        eprintln!("skipped: uv is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    std::fs::write(&config, "[python]\nenabled = true\n").unwrap();
    let notebook = "examples/notebooks/sql-and-python.ipynb";
    let run = ucnb(&[
        "--local",
        "--config",
        config.to_str().unwrap(),
        "run",
        notebook,
        "--python",
    ]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let out = String::from_utf8_lossy(&run.stdout);
    assert!(out.contains("total 29") && out.contains("south"), "{out}");
}

/// Every Markdown file a reader is sent to: the documentation, the README, the
/// examples and the skills for using ucnb.
fn pages() -> Vec<std::path::PathBuf> {
    let mut pages = vec!["README.md".into(), "examples/README.md".into()];
    pages.push("examples/jobs-repo/README.md".into());
    for folder in ["docs", ".claude/skills"] {
        let mut stack = vec![std::path::PathBuf::from(folder)];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                match path.is_dir() {
                    // Decision records are history: they say what was true when written.
                    true if !path.ends_with("adr") => stack.push(path),
                    false if path.extension().is_some_and(|e| e == "md") => pages.push(path),
                    _ => {}
                }
            }
        }
    }
    pages
}

/// The fenced blocks of one language in a page.
fn blocks(text: &str, language: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut inside: Option<String> = None;
    for line in text.lines() {
        let fence = line.trim_start().starts_with("```");
        match inside.take() {
            Some(block) if fence => found.push(block),
            Some(block) => inside = Some(block + line + "\n"),
            None if line.trim_start() == format!("```{language}") => inside = Some(String::new()),
            None => {}
        }
    }
    found
}

#[test]
fn every_link_in_the_documentation_leads_somewhere() {
    let slug = |heading: &str| -> String {
        let kept = heading.to_lowercase().replace(' ', "-");
        kept.chars()
            .filter(|c| c.is_alphanumeric() || "-_".contains(*c))
            .collect()
    };
    for page in pages() {
        let text = std::fs::read_to_string(&page).unwrap();
        for (at, _) in text.match_indices("](") {
            let link: String = text[at + 2..].chars().take_while(|c| *c != ')').collect();
            if link.starts_with("http") || link.contains(' ') || link.contains('<') {
                continue;
            }
            let (path, anchor) = link.split_once('#').unwrap_or((&link, ""));
            let target = match path {
                "" => page.clone(),
                path => page.parent().unwrap().join(path),
            };
            assert!(target.exists(), "{}: {link} leads nowhere", page.display());
            if !anchor.is_empty() {
                let there = std::fs::read_to_string(&target).unwrap();
                let found = there
                    .lines()
                    .filter_map(|l| l.strip_prefix('#'))
                    .any(|l| slug(l.trim_start_matches('#').trim()) == anchor);
                assert!(found, "{}: no heading for {link}", page.display());
            }
        }
    }
}

#[test]
fn the_documentation_names_only_options_and_settings_that_exist() {
    // Everything the command line accepts, from its own help.
    let mut help = String::new();
    for command in [
        vec![],
        vec!["sql"],
        vec!["run"],
        vec!["ask"],
        vec!["genie"],
        vec!["jobs"],
    ] {
        let out = ucnb(&[&command[..], &["--help"]].concat());
        help += &String::from_utf8_lossy(&out.stdout);
    }
    for action in ["check", "plan", "apply", "graph", "fold", "status", "infra"] {
        help += &String::from_utf8_lossy(&ucnb(&["jobs", action, "--help"]).stdout);
    }
    let settings = std::fs::read_to_string("src/config.rs").unwrap();
    let job_fields = std::fs::read_to_string("src/jobs.rs").unwrap()
        + &std::fs::read_to_string("src/schedule.rs").unwrap();
    for page in pages() {
        let text = std::fs::read_to_string(&page).unwrap();
        let at = page.display();
        // A `ucnb ...` line in a shell block: its command and options.
        for line in blocks(&text, "zsh")
            .iter()
            .flat_map(|b| b.lines().map(str::to_owned).collect::<Vec<_>>())
        {
            let Some(rest) = line
                .split("ucnb ")
                .nth(1)
                .filter(|_| !line.contains("docker"))
            else {
                continue;
            };
            for word in rest.split_whitespace() {
                let option = word.split('=').next().unwrap();
                if option.starts_with("--") && option.len() > 2 {
                    assert!(
                        help.contains(&format!("{option} "))
                            || help.contains(&format!("{option}\n")),
                        "{at}: ucnb has no {option} ({line})"
                    );
                }
            }
        }
        // A config block: every key is a setting ucnb reads.
        for block in blocks(&text, "toml") {
            let Ok(parsed) = block.parse::<toml::Table>() else {
                panic!("{at}: this is not TOML:\n{block}");
            };
            fn keys(table: &toml::Table, depth: usize, out: &mut Vec<String>) {
                for (key, value) in table {
                    match value {
                        // A table two levels down is named by the reader: workspaces.prod.
                        toml::Value::Table(inner) => {
                            if depth != 1 {
                                out.push(key.clone());
                            }
                            keys(inner, depth + 1, out)
                        }
                        _ => out.push(key.clone()),
                    }
                }
            }
            let mut found = Vec::new();
            keys(&parsed, 0, &mut found);
            for key in found {
                let known = settings.contains(&format!("pub {key}:"))
                    || settings.contains(&format!("\"{key}\""));
                assert!(known, "{at}: {key} is not a setting in src/config.rs");
            }
        }
        // A job file or the platform file: every field is one ucnb reads.
        for block in blocks(&text, "yaml") {
            for line in block.lines().filter(|l| !l.starts_with([' ', '#', '-'])) {
                if let Some((field, _)) = line.split_once(':') {
                    assert!(
                        job_fields.contains(&format!("pub {field}:")),
                        "{at}: {field} is not a field of a job or platform file"
                    );
                }
            }
        }
    }
}
