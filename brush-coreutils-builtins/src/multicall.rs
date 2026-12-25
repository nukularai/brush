//! Runs bundled commands by the name a process was started under, busybox style.
//!
//! A host binary that links this crate becomes a multicall binary: started as
//! `grep` (through a link named `grep`, or `grep.exe` on Windows) it runs the
//! bundled `grep` instead of its own `main`. [`CommandDir`] creates such links
//! for every bundled command in one directory. Put that directory on `PATH` and
//! every program finds the commands, also those started by other programs:
//! `xargs grep`, `find -exec sed`, `env sort`, scripts.

use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hasher as _};
use std::io;
use std::path::{Path, PathBuf};

use crate::bundled_commands;

/// Runs the bundled command that this process's `argv[0]` names.
///
/// Call it first thing in `main` and exit with the returned code. Returns
/// `None` when `argv[0]` names no bundled command, so the host carries on with
/// its own work.
pub fn run_invoked_command() -> Option<i32> {
    let mut args = std::env::args_os();
    let name = command_name(&args.next()?)?;
    let run = *bundled_commands().get(&name)?;
    let mut argv = vec![OsString::from(name)];
    argv.extend(args);
    Some(run(argv))
}

/// The bundled command name in `argv0`: its file name, on Windows without an
/// `.exe` extension and in any case.
fn command_name(argv0: &OsStr) -> Option<String> {
    let path = Path::new(argv0);
    if cfg!(windows) {
        let exe = path
            .extension()
            .is_none_or(|ext| ext.eq_ignore_ascii_case("exe"));
        exe.then(|| path.file_stem())
            .flatten()?
            .to_str()
            .map(str::to_ascii_lowercase)
    } else {
        path.file_name()?.to_str().map(str::to_owned)
    }
}

/// A directory with one link per bundled command, each pointing at the
/// running executable.
///
/// On Windows the links are hard links named `<command>.exe`; when the
/// directory is on another volume than the executable, one copy of the
/// executable is placed in it and the links point at the copy. On other
/// systems they are symbolic links named `<command>`.
#[derive(Clone, Debug)]
pub struct CommandDir {
    path: PathBuf,
}

impl CommandDir {
    /// Creates or reuses the links for the running executable below `parent`.
    ///
    /// Each executable gets its own subdirectory, named after the executable,
    /// its path and its version (size and modification time), so a replaced
    /// binary never runs through links to its predecessor. Earlier versions of
    /// the same executable at the same path are removed on a best-effort basis,
    /// together with staging leftovers of interrupted runs; other executables,
    /// including other installs of the same program, may share `parent`.
    ///
    /// # Errors
    ///
    /// Returns an error when the running executable cannot be found or the
    /// links cannot be created.
    pub fn prepare(parent: &Path) -> io::Result<Self> {
        Self::prepare_for(&std::env::current_exe()?, parent)
    }

    fn prepare_for(exe: &Path, parent: &Path) -> io::Result<Self> {
        let stem = exe
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| io::Error::other("the executable has no file name"))?;
        let install = format!("{stem}-{:016x}-", digest(exe));
        let name = format!("{install}{:016x}", version(exe)?);
        let path = parent.join(&name);
        if !path.is_dir() {
            std::fs::create_dir_all(parent)?;
            let staging = parent.join(format!(".{name}.{}", std::process::id()));
            let created = link_all(exe, &staging).and_then(|()| rename(&staging, &path));
            if let Err(error) = created {
                let _ = std::fs::remove_dir_all(&staging);
                // Another process of the same executable may have won the race.
                if !path.is_dir() {
                    return Err(error);
                }
            }
        }
        remove_leftovers(parent, &install, &name);
        Ok(Self { path })
    }

    /// The directory that holds the links.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn digest(value: impl std::hash::Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn version(exe: &Path) -> io::Result<u64> {
    let meta = std::fs::metadata(exe)?;
    let modified = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    Ok(digest((meta.len(), modified)))
}

/// Renames `from` to `to`, retrying for a moment: on Windows a virus scanner
/// often holds a freshly written executable open, which fails the rename.
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut attempts = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(_) if attempts < 20 && !to.is_dir() => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

fn link_all(exe: &Path, dir: &Path) -> io::Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir(dir)?;
    // brush-core reads this marker: it leaves the script and pattern
    // arguments of these commands as written on Windows.
    std::fs::write(dir.join(".brush-commands"), b"")?;
    let mut target = exe.to_path_buf();
    let mut names: Vec<_> = bundled_commands().into_keys().collect();
    names.sort_unstable();
    for name in names {
        let link = dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        if let Err(error) = link_one(&target, &link) {
            if target != exe || !cfg!(windows) {
                return Err(error);
            }
            // Hard links cannot cross volumes: link to one local copy instead.
            target = dir.join(format!(".host{}", std::env::consts::EXE_SUFFIX));
            std::fs::copy(exe, &target)?;
            link_one(&target, &link)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn link_one(target: &Path, link: &Path) -> io::Result<()> {
    std::fs::hard_link(target, link)
}

#[cfg(unix)]
fn link_one(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(any(unix, windows)))]
fn link_one(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Removes the earlier versions of this install (`install` is
/// `<stem>-<path digest>-`) and the staging folders interrupted runs left.
fn remove_leftovers(parent: &Path, install: &str, current: &str) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let earlier = name
            .strip_prefix(install)
            .is_some_and(|version| version.len() == 16 && name != current);
        let staging = name
            .strip_prefix('.')
            .is_some_and(|rest| rest.starts_with(install));
        if earlier || staging {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_names_follow_the_platform() {
        assert_eq!(command_name(OsStr::new("grep")).as_deref(), Some("grep"));
        assert_eq!(
            command_name(OsStr::new("/usr/local/bin/sed")).as_deref(),
            Some("sed")
        );
        if cfg!(windows) {
            assert_eq!(
                command_name(OsStr::new(r"C:\bin\GREP.EXE")).as_deref(),
                Some("grep")
            );
            assert_eq!(command_name(OsStr::new("grep.cmd")), None);
        } else {
            assert_eq!(
                command_name(OsStr::new("grep.exe")).as_deref(),
                Some("grep.exe")
            );
        }
    }

    #[test]
    fn two_installs_share_a_folder_and_keep_their_links() {
        let found = two_installs().unwrap_or_else(|error| vec![error.to_string()]);
        assert_eq!(found, Vec::<String>::new());
    }

    /// Installs two executables with one name in one folder, upgrades one and
    /// returns what went wrong.
    fn two_installs() -> Result<Vec<String>, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let installed = root.path().join("installed").join("host.exe");
        let built = root.path().join("built").join("host.exe");
        for exe in [&installed, &built] {
            std::fs::create_dir_all(exe.parent().ok_or("no parent")?)?;
            std::fs::write(exe, b"v1")?;
        }
        let parent = root.path().join("commands");
        let first = CommandDir::prepare_for(&installed, &parent)?;
        let other = CommandDir::prepare_for(&built, &parent)?;
        let mut wrong = Vec::new();
        if !first.path().is_dir() || first.path() == other.path() {
            wrong.push("the second install removed or reused the first".to_owned());
        }
        let name = other
            .path()
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or("name")?;
        let interrupted = parent.join(format!(".{name}.4242"));
        std::fs::create_dir(&interrupted)?;
        std::fs::write(&built, b"version two")?;
        let upgraded = CommandDir::prepare_for(&built, &parent)?;
        if upgraded.path() == other.path() || !upgraded.path().is_dir() {
            wrong.push("the upgrade got no folder of its own".to_owned());
        }
        if other.path().exists() {
            wrong.push("the earlier version of this install stays".to_owned());
        }
        if interrupted.exists() {
            wrong.push("a staging leftover stays".to_owned());
        }
        if !first.path().is_dir() {
            wrong.push("the upgrade removed the other install".to_owned());
        }
        Ok(wrong)
    }
}
