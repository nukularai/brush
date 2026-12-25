//! Runs bundled commands by the name a process was started under, busybox style.
//!
//! A host binary that links this crate becomes a multicall binary: started as
//! `grep` (through a link named `grep`, or `grep.exe` on Windows) it runs the
//! bundled `grep` instead of its own `main`. [`CommandDir`] creates such links
//! for every bundled command in one directory. Put that directory on `PATH` and
//! every program finds the commands, also those started by other programs:
//! `xargs grep`, `find -exec sed`, `env sort`, scripts.

use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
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
    /// Each version of an executable gets its own subdirectory, named after the
    /// executable and its size and modification time, so a replaced binary
    /// never runs through links to its predecessor. Earlier versions of the
    /// same executable are removed on a best-effort basis; other executables
    /// may share `parent`.
    ///
    /// # Errors
    ///
    /// Returns an error when the running executable cannot be found or the
    /// links cannot be created.
    pub fn prepare(parent: &Path) -> io::Result<Self> {
        let exe = std::env::current_exe()?;
        let stem = exe
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| io::Error::other("the executable has no file name"))?
            .to_owned();
        let name = format!("{stem}-{:016x}", identity(&exe)?);
        let path = parent.join(&name);
        if !path.is_dir() {
            std::fs::create_dir_all(parent)?;
            let staging = parent.join(format!(".{name}.{}", std::process::id()));
            let created = link_all(&exe, &staging).and_then(|()| std::fs::rename(&staging, &path));
            if let Err(error) = created {
                let _ = std::fs::remove_dir_all(&staging);
                // Another process of the same executable may have won the race.
                if !path.is_dir() {
                    return Err(error);
                }
            }
        }
        remove_earlier_versions(parent, &stem, &name);
        Ok(Self { path })
    }

    /// The directory that holds the links.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn identity(exe: &Path) -> io::Result<u64> {
    let meta = std::fs::metadata(exe)?;
    let mut hasher = DefaultHasher::new();
    exe.hash(&mut hasher);
    meta.len().hash(&mut hasher);
    meta.modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .hash(&mut hasher);
    Ok(hasher.finish())
}

fn link_all(exe: &Path, dir: &Path) -> io::Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    std::fs::create_dir(dir)?;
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

fn remove_earlier_versions(parent: &Path, stem: &str, current: &str) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    let ours = format!("{stem}-");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(version) = name.strip_prefix(&ours) else {
            continue;
        };
        // A digest is 16 hex digits; longer names belong to other executables.
        if name != current && version.len() == 16 {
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
}
