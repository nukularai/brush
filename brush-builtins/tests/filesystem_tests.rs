//! Integration tests for serving paths to the shell through a host's `Filesystem`.

#![cfg(test)]
#![allow(clippy::panic_in_result_fn)]

use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use brush_builtins::{BuiltinSet, ShellBuilderExt as _};
use brush_core::{
    extensions::{
        DefaultErrorFormatter, DefaultProcessLauncher, DefaultTaskSpawner, DirEntryInfo,
        Filesystem, OpenIntent, PathInfo, PathKind, ShellExtensionsImpl,
    },
    openfiles::{OpenFile, Stream},
};

/// A directory of the `mem://` filesystem, with its entries.
const DIRS: &[(&str, &[&str])] = &[
    ("mem://", &["a", "ctl", "dir", "empty", "script.sh"]),
    // Listed out of order: the shell sorts what it matches.
    ("mem://dir", &["b", "a"]),
];

/// A file of the `mem://` filesystem, with its contents.
const FILES: &[(&str, &str)] = &[
    ("mem://a", "hello\n"),
    ("mem://ctl", ""),
    ("mem://dir/a", "a\n"),
    ("mem://dir/b", "b\n"),
    ("mem://empty", ""),
    ("mem://script.sh", "SOURCED=yes\n"),
];

/// What the shell asked of the filesystem.
#[derive(Default)]
struct Log {
    /// The intent of each open, with its path.
    opens: Vec<(String, OpenIntent)>,
    /// Each write to a file opened for writing, with its path.
    writes: Vec<(String, Vec<u8>)>,
}

/// Serves a fixed tree of `mem://` paths, leaving every other path to the shell.
#[derive(Clone, Default)]
struct MemFilesystem {
    log: Arc<Mutex<Log>>,
}

impl MemFilesystem {
    fn info(path: &str) -> Option<PathInfo> {
        if DIRS.iter().any(|(dir, _)| *dir == path) {
            return Some(PathInfo::new(PathKind::Directory, 0, true, false, true));
        }
        FILES
            .iter()
            .find(|(file, _)| *file == path)
            .map(|(_, contents)| {
                PathInfo::new(PathKind::File, contents.len() as u64, true, true, false)
            })
    }

    fn log(&self) -> Result<std::sync::MutexGuard<'_, Log>> {
        self.log
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))
    }

    fn opens(&self) -> Result<Vec<(String, OpenIntent)>> {
        Ok(self.log()?.opens.clone())
    }

    fn writes(&self) -> Result<Vec<(String, Vec<u8>)>> {
        Ok(self.log()?.writes.clone())
    }
}

/// Returns the path as a string, if it's one the `mem://` filesystem serves.
fn mem_path(path: &Path) -> Option<&str> {
    path.to_str().filter(|path| path.starts_with("mem://"))
}

fn not_found() -> std::io::Error {
    std::io::ErrorKind::NotFound.into()
}

impl Filesystem for MemFilesystem {
    fn open(&self, path: &Path, intent: OpenIntent) -> Option<std::io::Result<OpenFile>> {
        let path = mem_path(path)?;
        self.log.lock().ok()?.opens.push((path.to_owned(), intent));

        let Some((_, contents)) = FILES.iter().find(|(file, _)| *file == path) else {
            return Some(Err(not_found()));
        };
        if intent.create_new {
            return Some(Err(std::io::ErrorKind::AlreadyExists.into()));
        }

        if intent.write {
            return Some(Ok(OpenFile::Stream(Box::new(RecordingStream {
                path: path.to_owned(),
                log: self.log.clone(),
            }))));
        }

        // A pipe, so that external commands can read the contents too.
        Some(std::io::pipe().and_then(|(reader, mut writer)| {
            writer.write_all(contents.as_bytes())?;
            Ok(reader.into())
        }))
    }

    fn metadata(&self, path: &Path, _follow_symlinks: bool) -> Option<std::io::Result<PathInfo>> {
        let path = mem_path(path)?;
        Some(Self::info(path).ok_or_else(not_found))
    }

    fn read_dir(&self, path: &Path) -> Option<std::io::Result<Vec<DirEntryInfo>>> {
        let path = mem_path(path)?;
        let Some((_, names)) = DIRS.iter().find(|(dir, _)| *dir == path) else {
            return Some(Err(not_found()));
        };

        Some(
            names
                .iter()
                .map(|name| {
                    let child = if path.ends_with('/') {
                        std::format!("{path}{name}")
                    } else {
                        std::format!("{path}/{name}")
                    };
                    let info = Self::info(&child).ok_or_else(not_found)?;
                    Ok(DirEntryInfo::new(*name, info))
                })
                .collect(),
        )
    }
}

/// Records each write to a `mem://` file.
struct RecordingStream {
    path: String,
    log: Arc<Mutex<Log>>,
}

impl std::io::Read for RecordingStream {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

impl std::io::Write for RecordingStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.log
            .lock()
            .map_err(|_| std::io::Error::other("lock poisoned"))?
            .writes
            .push((self.path.clone(), buf.to_vec()));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Stream for RecordingStream {
    fn clone_box(&self) -> Box<dyn Stream> {
        Box::new(Self {
            path: self.path.clone(),
            log: self.log.clone(),
        })
    }

    #[cfg(unix)]
    fn try_clone_to_owned(&self) -> Result<std::os::fd::OwnedFd, brush_core::Error> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into())
    }

    #[cfg(unix)]
    fn try_borrow_as_fd(&self) -> Result<std::os::fd::BorrowedFd<'_>, brush_core::Error> {
        Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into())
    }
}

type Host = ShellExtensionsImpl<
    DefaultErrorFormatter,
    DefaultProcessLauncher,
    DefaultTaskSpawner,
    MemFilesystem,
>;

/// Runs `script` in a shell that serves `mem://` paths from `filesystem`,
/// returning the shell.
async fn run(filesystem: &MemFilesystem, script: &str) -> Result<brush_core::Shell<Host>> {
    let mut shell = brush_core::Shell::builder_with_extensions::<Host>()
        .default_builtins(BuiltinSet::BashMode)
        .filesystem(filesystem.clone())
        .build()
        .await?;

    let params = shell.default_exec_params();
    let _ = shell
        .run_string(script, &brush_core::SourceInfo::default(), &params)
        .await?;

    Ok(shell)
}

#[cfg(unix)]
#[tokio::test]
async fn redirects_read_and_write_through_the_filesystem() -> Result<()> {
    let filesystem = MemFilesystem::default();
    let shell = run(&filesystem, "out=$(cat < mem://a); echo x > mem://ctl").await?;

    assert_eq!(shell.env_str("out").as_deref(), Some("hello"));
    assert_eq!(
        filesystem.writes()?,
        [("mem://ctl".to_owned(), b"x\n".to_vec())]
    );

    let opens = filesystem.opens()?;
    let (path, intent) = opens.last().context("nothing was opened")?;
    assert_eq!(path, "mem://ctl");
    assert!(intent.write && intent.create && intent.truncate);
    assert!(!intent.create_new);

    Ok(())
}

#[tokio::test]
async fn noclobber_asks_the_filesystem_to_create_a_new_file() -> Result<()> {
    let filesystem = MemFilesystem::default();
    let shell = run(&filesystem, "set -o noclobber; echo x > mem://a").await?;

    assert_ne!(shell.last_exit_status(), 0);
    assert_eq!(filesystem.writes()?.len(), 0);
    let opens = filesystem.opens()?;
    let (path, intent) = opens.last().context("nothing was opened")?;
    assert_eq!(path, "mem://a");
    assert!(intent.write && intent.create_new);

    Ok(())
}

#[tokio::test]
async fn noclobber_still_refuses_to_overwrite_a_native_file() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("existing");
    std::fs::write(&file, "kept\n")?;

    let filesystem = MemFilesystem::default();
    let shell = run(
        &filesystem,
        &std::format!("set -o noclobber; echo x > '{}'", file.display()),
    )
    .await?;

    assert_ne!(shell.last_exit_status(), 0);
    assert_eq!(std::fs::read_to_string(&file)?, "kept\n");

    Ok(())
}

#[tokio::test]
async fn file_tests_inspect_the_filesystem() -> Result<()> {
    let filesystem = MemFilesystem::default();
    let shell = run(
        &filesystem,
        "test -f mem://a && f=yes
         [[ -d mem://dir ]] && d=yes
         test -s mem://a && s=yes
         test -e mem://missing || e=no
         test -s mem://empty || empty=no
         [[ -d mem://a ]] || not_dir=no
         [[ mem://a -nt mem://empty ]] || nt=no",
    )
    .await?;

    for (name, value) in [
        ("f", "yes"),
        ("d", "yes"),
        ("s", "yes"),
        ("e", "no"),
        ("empty", "no"),
        ("not_dir", "no"),
        ("nt", "no"),
    ] {
        assert_eq!(shell.env_str(name).as_deref(), Some(value), "${name}");
    }

    Ok(())
}

#[tokio::test]
async fn globs_list_the_filesystem_and_keep_the_prefix_as_written() -> Result<()> {
    let filesystem = MemFilesystem::default();
    let shell = run(
        &filesystem,
        "in_dir=$(echo mem://dir/*); across_dirs=$(echo mem://*/a); none=$(echo mem://dir/z*)",
    )
    .await?;

    assert_eq!(
        shell.env_str("in_dir").as_deref(),
        Some("mem://dir/a mem://dir/b")
    );
    assert_eq!(shell.env_str("across_dirs").as_deref(), Some("mem://dir/a"));
    assert_eq!(shell.env_str("none").as_deref(), Some("mem://dir/z*"));

    Ok(())
}

#[tokio::test]
async fn source_reads_the_script_from_the_filesystem() -> Result<()> {
    let filesystem = MemFilesystem::default();
    let shell = run(&filesystem, "source mem://script.sh").await?;

    assert_eq!(shell.env_str("SOURCED").as_deref(), Some("yes"));
    let opens = filesystem.opens()?;
    let (path, intent) = opens.last().context("nothing was opened")?;
    assert_eq!(path, "mem://script.sh");
    assert!(intent.read && !intent.write);

    Ok(())
}
