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
