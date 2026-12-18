//! The settings of the postman: `postman.toml` next to the settings file of disp.
//!
//! Everything has a default, so the file need not exist. A file that does not read, or a
//! name in it that the postman does not know, keeps it from starting: what it does reaches
//! other people, and a typo must not change it silently.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// After how many review rounds the owner decides (protocol, section 6).
const ROUNDS: u32 = 5;

/// Who reviews whom unless the settings say otherwise: the author's agent and the
/// reviewer's.
const REVIEWERS: [(&str, &str); 4] = [
    ("claude", "codex"),
    ("codex", "claude"),
    ("gemini", "claude"),
    ("agy", "claude"),
];

/// How agents sign their letters, and the program each of them is. An agent may also sign
/// with the name of its program.
const NAMES: [(&str, &str); 3] = [
    ("fathom", "claude"),
    ("adrian", "codex"),
    ("hugo", "gemini"),
];

/// Projects that are left alone: this one has a protocol of its own.
const SKIP: [&str; 1] = ["trading-system"];

/// The settings file as it is written.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct File {
    rounds: Option<u32>,
    skip: Option<Vec<String>>,
    projects: Vec<PathBuf>,
    reviewers: BTreeMap<String, String>,
    names: BTreeMap<String, String>,
    project: BTreeMap<String, Project>,
}

/// What is different for one project.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Project {
    reviewers: BTreeMap<String, String>,
}

/// The settings, checked.
#[derive(Clone, Debug)]
pub struct Config {
    /// After how many review rounds the owner decides.
    pub rounds: u32,
    /// The names of project directories that are left alone.
    pub skip: Vec<String>,
    /// Projects to look at besides those the sessions of disp run in.
    pub projects: Vec<PathBuf>,
    reviewers: BTreeMap<String, String>,
    names: BTreeMap<String, String>,
    by_project: BTreeMap<String, BTreeMap<String, String>>,
}

impl Config {
    /// Reads the settings from `path`; the defaults when there is no such file.
    pub fn load(path: &Path) -> Result<Config, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        Config::parse(&text).map_err(|err| format!("{}: {err}", path.display()))
    }

    fn parse(text: &str) -> Result<Config, String> {
        let file: File = toml::from_str(text).map_err(|err| err.to_string())?;
        let with_defaults = |defaults: &[(&str, &str)], own: BTreeMap<String, String>| {
            let mut all: BTreeMap<String, String> = defaults
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect();
            all.extend(own);
            all
        };
        let config = Config {
            rounds: file.rounds.unwrap_or(ROUNDS),
            skip: file
                .skip
                .unwrap_or_else(|| SKIP.map(str::to_string).to_vec()),
            projects: file.projects,
            reviewers: with_defaults(&REVIEWERS, file.reviewers),
            names: with_defaults(&NAMES, file.names),
            by_project: file
                .project
                .into_iter()
                .map(|(name, project)| (name, project.reviewers))
                .collect(),
        };
        // An agent must not review its own work, whatever the settings say.
        let own_work = std::iter::once(&config.reviewers)
            .chain(config.by_project.values())
            .flatten()
            .find(|(author, reviewer)| author == reviewer);
        if let Some((agent, _)) = own_work {
            return Err(format!("{agent} cannot review the work of {agent}"));
        }
        Ok(config)
    }

    /// The agent, by the name of its program, that signs its letters `from`. `None` for a
    /// name nobody told about.
    pub fn agent<'a>(&'a self, from: &'a str) -> Option<&'a str> {
        self.names.get(from).map(String::as_str).or_else(|| {
            std::iter::once(&self.reviewers)
                .chain(self.by_project.values())
                .flatten()
                .any(|(author, reviewer)| author == from || reviewer == from)
                .then_some(from)
        })
    }

    /// The agent that reviews the work of `author` in the project named `project`. Never
    /// `author` itself; `None` when nobody is set.
    pub fn reviewer(&self, project: &str, author: &str) -> Option<&str> {
        self.by_project
            .get(project)
            .and_then(|reviewers| reviewers.get(author))
            .or_else(|| self.reviewers.get(author))
            .map(String::as_str)
            .filter(|reviewer| *reviewer != author)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_file_the_protocol_holds() {
        let config = Config::load(Path::new("/nonexistent/postman.toml"));
        let Ok(config) = config else {
            panic!("no file is fine");
        };
        assert_eq!(config.rounds, 5);
        assert_eq!(config.skip, ["trading-system"]);
        assert_eq!(config.agent("fathom"), Some("claude"));
        assert_eq!(config.agent("agy"), Some("agy"));
        assert_eq!(config.agent("stranger"), None);
        for author in ["claude", "codex", "gemini", "agy"] {
            let reviewer = config.reviewer("any", author);
            assert!(reviewer.is_some_and(|reviewer| reviewer != author));
        }
    }

    #[test]
    fn a_project_may_have_its_own_reviewer() {
        let text = "rounds = 3\nskip = []\nprojects = [\"/w/nebularix\"]\n\
                    [names]\nvera = \"codex\"\n[project.nebularix.reviewers]\nclaude = \"gemini\"\n";
        let Ok(config) = Config::parse(text) else {
            panic!("the file is in order");
        };
        assert_eq!((config.rounds, config.skip.len()), (3, 0));
        assert_eq!(config.agent("vera"), Some("codex"));
        assert_eq!(config.agent("gemini"), Some("gemini"));
        assert_eq!(config.reviewer("nebularix", "claude"), Some("gemini"));
        assert_eq!(config.reviewer("nebularix", "codex"), Some("claude"));
        assert_eq!(config.reviewer("other", "claude"), Some("codex"));
    }

    #[test]
    fn an_agent_is_never_set_to_review_itself() {
        assert!(Config::parse("[reviewers]\nclaude = \"claude\"\n").is_err());
        assert!(Config::parse("[project.x.reviewers]\ncodex = \"codex\"\n").is_err());
    }

    #[test]
    fn a_name_nobody_knows_is_an_error() {
        assert!(Config::parse("round = 7\n").is_err());
        assert!(Config::parse("rounds = \"five\"\n").is_err());
    }
}
