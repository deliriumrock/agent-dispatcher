//! Where the directories of a container lie on this machine, as its engine tells.
//!
//! The path of a directory in a container says nothing about what is in it: the same working
//! copy may be shown as `/workspace` in one and under its own name in another.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use disp::detect;
use serde::Deserialize;

/// How long the engine may take to tell about a container.
const ENGINE_WAIT: Duration = Duration::from_secs(3);

/// When to ask again about a container the engine told nothing of.
const AGAIN: Duration = Duration::from_secs(60);

/// What a container shows in one of its directories.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Mount {
    /// `bind` for a directory of this machine.
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    source: PathBuf,
    destination: PathBuf,
}

/// What the engine told of a container, and when.
type Answer = (Instant, Option<Vec<Mount>>);

/// The containers the engine was asked about. What a container shows never changes.
#[derive(Default)]
pub struct Containers {
    mounts: RefCell<HashMap<String, Answer>>,
}

impl Containers {
    /// The directory of this machine that the container shows as `dir`. `None` when it is the
    /// container's own, or the engine does not tell.
    pub fn outside(&self, container: &str, dir: &Path) -> Option<PathBuf> {
        outside(&self.mounts(container)?, dir)
    }

    fn mounts(&self, container: &str) -> Option<Vec<Mount>> {
        if let Some((at, mounts)) = self.mounts.borrow().get(container)
            && (mounts.is_some() || at.elapsed() < AGAIN)
        {
            return mounts.clone();
        }
        let mounts = ask(container);
        let answer = (Instant::now(), mounts.clone());
        self.mounts
            .borrow_mut()
            .insert(container.to_string(), answer);
        mounts
    }
}

/// Asks the engine, `docker` or `podman`, what the container shows.
fn ask(container: &str) -> Option<Vec<Mount>> {
    let engine = detect::which("docker").or_else(|| detect::which("podman"))?;
    let told = detect::run_until(
        Command::new(engine).args(["inspect", "--format", "{{json .Mounts}}", "--", container]),
        Instant::now() + ENGINE_WAIT,
    );
    serde_json::from_str(told.ok()?.trim()).ok()
}

/// The directory of this machine that is shown as `dir`: the innermost mount counts.
fn outside(mounts: &[Mount], dir: &Path) -> Option<PathBuf> {
    let mount = mounts
        .iter()
        .filter(|mount| dir.starts_with(&mount.destination))
        .max_by_key(|mount| mount.destination.components().count())
        .filter(|mount| mount.r#type == "bind" && mount.source.is_absolute())?;
    let inside = dir.strip_prefix(&mount.destination).ok()?;
    Some(mount.source.join(inside).components().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_innermost_mount_tells_where_a_directory_lies() {
        let told = r#"[
            {"Type":"bind","Source":"/home/u/app","Destination":"/workspace","RW":true},
            {"Type":"volume","Name":"deps","Source":"/var/lib/deps","Destination":"/workspace/deps"},
            {"Type":"bind","Source":"/home/u/other","Destination":"/workspace/deps/other"},
            {"Type":"tmpfs","Destination":"/tmp"}
        ]"#;
        let Ok(mounts) = serde_json::from_str::<Vec<Mount>>(told) else {
            panic!("the answer of the engine reads");
        };
        let at = |dir: &str| outside(&mounts, Path::new(dir));
        let here = |dir: &str| Some(PathBuf::from(dir));
        assert_eq!(at("/workspace"), here("/home/u/app"));
        assert_eq!(at("/workspace/src"), here("/home/u/app/src"));
        assert_eq!(at("/workspace/deps/other/a"), here("/home/u/other/a"));
        for own in ["/workspace/deps/a", "/workspaces/app", "/tmp/app", "/"] {
            assert_eq!(at(own), None, "{own}");
        }
    }
}
