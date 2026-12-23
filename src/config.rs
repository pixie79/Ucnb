//! Per-user configuration. No secrets live here.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

pub const EXAMPLE: &str = r#"[server]
port = 8642
notebook_dir = "."
max_rows = 10000
read_only = true

# One block per workspace. They can be different accounts with different
# sign-ins; every catalog from every workspace is queryable side by side.
[workspaces.prod]
host = "https://<workspace>.cloud.databricks.com"
catalogs = ["main"]
aws_region = "eu-west-2"
# DuckDB reserves the names main, temp, system and memory, so a catalog
# called `main` must have a prefix. Here it is queried as `prod_main`.
prefix = "prod_"
# profile = "PROD"
# extensions = ["azure"]

# [workspaces.uat]
# host = "https://<other-workspace>.cloud.databricks.com"
# catalogs = ["main"]
# aws_region = "eu-west-2"
# profile = "UAT"
# Two workspaces with a catalog of the same name need a prefix on one:
# this one's `main` is then queried as `uat_main`.
# prefix = "uat_"

# [ai]
# endpoint = "<serving-endpoint-name>"
# workspace = "prod"

# Genie spaces people can ask from a notebook cell.
# [genie.sales]
# space_id = "<genie-space-id>"
# workspace = "prod"
"#;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub server: Server,
    /// Shorthand for a single workspace named `default`. Always `None`
    /// after [`Config::parse`]; read `workspaces` instead.
    #[serde(default)]
    workspace: Option<Workspace>,
    #[serde(default)]
    pub workspaces: BTreeMap<String, Workspace>,
    pub ai: Option<Ai>,
    /// Genie spaces by a short name of your choosing.
    #[serde(default)]
    pub genie: BTreeMap<String, Genie>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Genie {
    pub space_id: String,
    /// Which workspace the space lives in. Optional when there is only one.
    #[serde(default)]
    pub workspace: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Server {
    pub port: u16,
    pub notebook_dir: PathBuf,
    pub max_rows: usize,
    pub read_only: bool,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            port: 8642,
            notebook_dir: PathBuf::from("."),
            max_rows: 10_000,
            read_only: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workspace {
    pub host: String,
    pub catalogs: Vec<String>,
    #[serde(default)]
    pub aws_region: Option<String>,
    #[serde(default)]
    pub profile: Option<String>,
    /// Extra DuckDB extensions to load, e.g. `azure`.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Detach and re-attach catalogs whenever the token rotates. On by
    /// default: the unity_catalog extension keeps the token a catalog was
    /// attached with, so a replaced secret alone leaves it on the old one.
    #[serde(default = "yes")]
    pub reattach_on_refresh: bool,
    /// Put in front of each catalog name to form the name it is queried by.
    #[serde(default)]
    pub prefix: String,
}

impl Workspace {
    /// The name a catalog is attached and queried under.
    pub fn alias(&self, catalog: &str) -> String {
        format!("{}{catalog}", self.prefix)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ai {
    pub endpoint: String,
    /// Which workspace serves the model. Optional when there is only one.
    #[serde(default)]
    pub workspace: Option<String>,
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn yes() -> bool {
    true
}

/// Database names DuckDB will not let a catalog be attached as.
const RESERVED: [&str; 4] = ["main", "temp", "system", "memory"];

/// Workspace names and prefixes end up inside SQL identifiers.
fn is_ident(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(text).context("config file is not valid")?;
        if cfg.server.max_rows == 0 {
            bail!("server.max_rows must be at least 1");
        }
        if let Some(single) = cfg.workspace.take()
            && cfg.workspaces.insert("default".into(), single).is_some()
        {
            bail!("use either [workspace] or [workspaces.default], not both");
        }
        let mut aliases = BTreeSet::new();
        for (name, ws) in &mut cfg.workspaces {
            if name.is_empty() || !is_ident(name) {
                bail!("workspace name {name:?} may only use letters, digits and _");
            }
            if !is_ident(&ws.prefix) {
                bail!("workspaces.{name}.prefix may only use letters, digits and _");
            }
            ws.host = ws.host.trim().trim_end_matches('/').to_owned();
            let loopback =
                ws.host.starts_with("http://127.0.0.1") || ws.host.starts_with("http://localhost");
            if !ws.host.starts_with("https://") && !loopback {
                bail!("workspaces.{name}.host must start with https://");
            }
            if ws.catalogs.is_empty() || ws.catalogs.iter().any(|c| c.trim().is_empty()) {
                bail!("workspaces.{name}.catalogs needs at least one catalog name");
            }
            // Interpolated into INSTALL/LOAD, so keep them to plain names.
            if let Some(bad) = ws.extensions.iter().find(|e| !is_name(e)) {
                bail!("workspaces.{name}.extensions: {bad:?} is not a valid extension name");
            }
            for c in &ws.catalogs {
                let alias = ws.alias(c);
                // DuckDB keeps these names for itself and refuses to attach under them.
                if RESERVED.contains(&alias.to_lowercase().as_str()) {
                    bail!(
                        "DuckDB reserves the name {alias:?}, so that catalog needs a prefix: add e.g. \
                         prefix = \"{name}_\" under [workspaces.{name}] and query it as {name}_{c}"
                    );
                }
                if !aliases.insert(alias.clone()) {
                    bail!(
                        "catalog name {alias:?} is used twice; give one workspace a prefix, \
                         e.g. prefix = \"{name}_\" under [workspaces.{name}]"
                    );
                }
            }
        }
        let only = (cfg.workspaces.len() == 1)
            .then(|| cfg.workspaces.keys().next().cloned())
            .flatten();
        for (name, g) in &mut cfg.genie {
            if name.is_empty() || !is_ident(name) {
                bail!("genie name {name:?} may only use letters, digits and _");
            }
            // The id goes into a URL path.
            if g.space_id.is_empty()
                || !g
                    .space_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                bail!("genie.{name}.space_id is not a valid space id");
            }
            match &g.workspace {
                Some(w) if !cfg.workspaces.contains_key(w) => {
                    bail!("genie.{name}.workspace {w:?} is not one of the configured workspaces")
                }
                Some(_) => {}
                None if only.is_some() => g.workspace = only.clone(),
                None => bail!("set genie.{name}.workspace to the workspace that holds the space"),
            }
        }
        if let Some(ai) = &mut cfg.ai {
            if !is_name(&ai.endpoint) {
                bail!("ai.endpoint must be a serving endpoint name");
            }
            match (&ai.workspace, cfg.workspaces.len()) {
                (Some(w), _) if !cfg.workspaces.contains_key(w) => {
                    bail!("ai.workspace {w:?} is not one of the configured workspaces")
                }
                (None, 1) => ai.workspace = cfg.workspaces.keys().next().cloned(),
                (None, n) if n > 1 => {
                    bail!("set ai.workspace to the workspace that serves the model")
                }
                _ => {}
            }
        }
        Ok(cfg)
    }

    /// `explicit` if given, else the default path if it exists, else defaults.
    pub fn load(explicit: Option<&Path>) -> Result<Self> {
        let path = match explicit {
            Some(p) => Some(p.to_owned()),
            None => default_path().filter(|p| p.exists()),
        };
        match path {
            Some(p) => {
                let text = std::fs::read_to_string(&p)
                    .with_context(|| format!("cannot read config {}", p.display()))?;
                Self::parse(&text).with_context(|| format!("in {}", p.display()))
            }
            None => Ok(Self::default()),
        }
    }
}

pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".config")))?;
    Some(base.join("ucnb").join("config.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_safe() {
        let c = Config::parse("").unwrap();
        assert!(c.server.read_only);
        assert_eq!(c.server.max_rows, 10_000);
        assert!(c.workspaces.is_empty());
    }

    #[test]
    fn example_parses_and_single_workspace_shorthand_works() {
        let c = Config::parse(EXAMPLE).unwrap();
        assert_eq!(c.workspaces["prod"].catalogs, ["main"]);
        let c = Config::parse(
            "[workspace]\nhost='https://x.test/'\ncatalogs=['a']\n[ai]\nendpoint='m'",
        )
        .unwrap();
        assert_eq!(c.workspaces["default"].host, "https://x.test");
        assert!(
            c.workspaces["default"].reattach_on_refresh,
            "tokens rotate hourly, so this must default on"
        );
        assert_eq!(c.ai.unwrap().workspace.as_deref(), Some("default"));
        let c = Config::parse(
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[genie.sales]\nspace_id='01ef-ab'",
        )
        .unwrap();
        assert_eq!(c.genie["sales"].workspace.as_deref(), Some("default"));
    }

    const TWO: &str = "[workspaces.prod]\nhost='https://p.test'\ncatalogs=['sales','ref']\n\
                       [workspaces.uat]\nhost='https://u.test'\ncatalogs=['sales']\n";

    #[test]
    fn several_workspaces_need_distinct_catalog_names() {
        let err = Config::parse(TWO).unwrap_err().to_string();
        assert!(err.contains("\"sales\"") && err.contains("prefix"), "{err}");
        let c = Config::parse(&format!("{TWO}prefix='uat_'")).unwrap();
        assert_eq!(c.workspaces["uat"].alias("sales"), "uat_sales");
        assert_eq!(c.workspaces["prod"].alias("sales"), "sales");
        // With two workspaces the model's home must be named.
        assert!(Config::parse(&format!("{TWO}prefix='uat_'\n[ai]\nendpoint='m'")).is_err());
        let c = Config::parse(&format!(
            "{TWO}prefix='uat_'\n[ai]\nendpoint='m'\nworkspace='uat'"
        ))
        .unwrap();
        assert_eq!(c.ai.unwrap().workspace.as_deref(), Some("uat"));
    }

    #[test]
    fn names_duckdb_reserves_need_a_prefix() {
        for reserved in ["main", "Main", "temp", "system", "memory"] {
            let bare = format!("[workspace]\nhost='https://x.test'\ncatalogs=['{reserved}']");
            let err = Config::parse(&bare).unwrap_err().to_string();
            assert!(err.contains("reserves") && err.contains("prefix"), "{err}");
            let c = Config::parse(&format!("{bare}\nprefix='uc_'")).unwrap();
            assert_eq!(
                c.workspaces["default"].alias(reserved),
                format!("uc_{reserved}")
            );
        }
    }

    #[test]
    fn bad_values_are_rejected() {
        for bad in [
            "[workspace]\nhost='http://evil.test'\ncatalogs=['a']",
            "[workspace]\nhost='https://x.test'\ncatalogs=[]",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\nextensions=['a; DROP']",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\nprefix='a\"b'",
            "[workspaces.'a b']\nhost='https://x.test'\ncatalogs=['a']",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[workspaces.default]\nhost='https://y.test'\ncatalogs=['b']",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[ai]\nendpoint='m'\nworkspace='nope'",
            "[server]\nmax_rows=0",
            "[server]\nnope=1",
            "[ai]\nendpoint='a/b'",
            "[genie.s]\nspace_id='abc'",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[genie.s]\nspace_id='a/b'",
            "[workspace]\nhost='https://x.test'\ncatalogs=['a']\n[genie.s]\nspace_id='abc'\nworkspace='nope'",
        ] {
            assert!(Config::parse(bad).is_err(), "should reject: {bad}");
        }
    }
}
