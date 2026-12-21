//! Command-scoped redirects, including stages that run in a shell of their own.

#![cfg(test)]
#![cfg(unix)]
#![allow(clippy::panic_in_result_fn)]

use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use anyhow::Result;
use brush_core::extensions::{
    DefaultErrorFormatter, DefaultProcessLauncher, DefaultTaskSpawner, Filesystem, OpenIntent,
    ShellExtensionsImpl,
};
use brush_core::{ExecutionResult, Shell, SourceInfo, openfiles::OpenFile};

#[derive(Default)]
struct Log {
    next_id: u64,
    opens: Vec<u64>,
    files: Vec<(u64, Weak<std::fs::File>)>,
    completed: Vec<(u64, Option<u8>)>,
    abandoned: Vec<u64>,
}

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Log>>);

impl Recorder {
    fn log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Filesystem for Recorder {
    fn begin_command(&self) -> u64 {
        let mut log = self.log();
        log.next_id += 1;
        log.next_id
    }

    fn open(&self, path: &Path, intent: OpenIntent) -> Option<io::Result<OpenFile>> {
        let path = path.to_str()?;
        if !matches!(path, "ctl" | "denied") {
            return None;
        }
        self.log().opens.push(intent.command_id);
        if path == "denied" {
            return Some(Err(io::ErrorKind::PermissionDenied.into()));
        }
        Some(tempfile::tempfile().map(|file| {
            let file = Arc::new(file);
            self.log()
                .files
                .push((intent.command_id, Arc::downgrade(&file)));
            OpenFile::File(file)
        }))
    }

    async fn complete_command(&self, id: u64, result: Option<ExecutionResult>) -> io::Result<()> {
        tokio::task::yield_now().await;
        let mut log = self.log();
        assert!(
            log.files
                .iter()
                .all(|(owner, file)| *owner != id || file.upgrade().is_none())
        );
        log.completed.push((id, result.map(|r| r.exit_code.into())));
        drop(log);
        Ok(())
    }

    fn abandon_command(&self, id: u64) {
        self.log().abandoned.push(id);
    }
}

type Host = ShellExtensionsImpl<
    DefaultErrorFormatter,
    DefaultProcessLauncher,
    DefaultTaskSpawner,
    Recorder,
>;

async fn run(script: &str) -> Result<Log> {
    let recorder = Recorder::default();
    let mut shell = Shell::builder_with_extensions::<Host>()
        .filesystem(recorder.clone())
        .profile(brush_core::ProfileLoadBehavior::Skip)
        .rc(brush_core::RcLoadBehavior::Skip)
        .build()
        .await?;
    let params = shell.default_exec_params();
    let _ = shell
        .run_string(script, &SourceInfo::default(), &params)
        .await?;
    Ok(std::mem::take(&mut *recorder.log()))
}

#[tokio::test]
async fn redirects_see_the_owning_commands_status() -> Result<()> {
    for script in [
        "{ false > ctl; true; }",
        "f() { false > ctl; true; }; f",
        "! false > ctl",
        "false > ctl | true",
        "{ false; } > ctl | true",
        "{ false; } &> ctl",
    ] {
        let log = run(script).await?;
        let [id] = log.opens[..] else {
            anyhow::bail!("expected one redirect: {script}");
        };
        assert_ne!(id, 0, "{script}");
        assert!(log.completed.contains(&(id, Some(1))), "{script}");
        assert!(log.abandoned.is_empty(), "{script}");
    }
    Ok(())
}

#[tokio::test]
async fn redirects_share_an_id_only_within_a_command() -> Result<()> {
    for (script, same) in [
        ("printf x > ctl > ctl", true),
        ("{ printf a > ctl; printf b > ctl; }", false),
    ] {
        let log = run(script).await?;
        let [a, b] = log.opens[..] else {
            anyhow::bail!("expected two redirects: {script}");
        };
        assert_eq!(a == b, same, "{script}");
        for id in [a, b] {
            assert_ne!(id, 0);
            assert!(log.completed.contains(&(id, Some(0))));
        }
    }
    Ok(())
}

#[tokio::test]
async fn failed_redirect_abandons_the_command() -> Result<()> {
    let log = run("true > ctl > denied").await?;
    let [first, second] = log.opens[..] else {
        anyhow::bail!("expected two redirects");
    };
    assert_ne!(first, 0);
    assert_eq!(first, second);
    assert_eq!(log.abandoned, [first]);
    assert_eq!(log.completed, []);
    Ok(())
}
