//! Backing storage for process substitutions passed as command arguments.

use brush_parser::ast;

use crate::{ExecutionParameters, ExecutionSpawnResult, Shell, ShellExtensions, error};

pub(crate) const INHERITS_DESCRIPTORS: bool = !cfg!(windows);

pub(crate) struct Input {
    pub(crate) path: String,
    pub(crate) descriptor: Option<(crate::ShellFd, crate::openfiles::OpenFile)>,
}

#[derive(Default)]
pub(crate) struct Substitutions {
    #[cfg(windows)]
    paths: Vec<tempfile::TempPath>,
}

impl Substitutions {
    #[cfg(not(windows))]
    #[expect(
        clippy::unused_self,
        clippy::needless_pass_by_ref_mut,
        reason = "only Windows collects temporary files"
    )]
    pub(crate) fn argument(
        &mut self,
        shell: &Shell<impl ShellExtensions>,
        params: &ExecutionParameters,
        kind: &ast::ProcessSubstitutionKind,
        command: &ast::SubshellCommand,
    ) -> impl Future<Output = Result<Input, error::Error>> {
        std::future::ready(
            crate::interp::setup_process_substitution(shell, params, kind, command).map(
                |(fd, file)| Input {
                    path: std::format!("/dev/fd/{fd}"),
                    descriptor: Some((fd, file)),
                },
            ),
        )
    }

    #[cfg(windows)]
    pub(crate) async fn argument(
        &mut self,
        shell: &Shell<impl ShellExtensions>,
        params: &ExecutionParameters,
        kind: &ast::ProcessSubstitutionKind,
        command: &ast::SubshellCommand,
    ) -> Result<Input, error::Error> {
        use crate::{ProcessGroupPolicy, interp::Execute as _, openfiles::OpenFiles};

        if matches!(kind, ast::ProcessSubstitutionKind::Write) {
            return Err(error::ErrorKind::NotSupportedOnThisPlatform(
                "output process substitution >(command)",
            )
            .into());
        }
        let (file, path) = tempfile::NamedTempFile::new()?.into_parts();
        let mut child_params = params.clone();
        child_params.process_group_policy = ProcessGroupPolicy::SameProcessGroup;
        child_params.set_fd(OpenFiles::STDOUT_FD, file.into());
        let mut subshell = shell.clone();
        command.list.execute(&mut subshell, &child_params).await?;
        let input = Input {
            path: path.to_string_lossy().into_owned(),
            descriptor: None,
        };
        self.paths.push(path);
        Ok(input)
    }

    #[cfg_attr(
        not(windows),
        expect(
            clippy::unused_self,
            clippy::missing_const_for_fn,
            reason = "only Windows collects temporary files"
        )
    )]
    pub(crate) fn track(self, result: ExecutionSpawnResult) -> ExecutionSpawnResult {
        #[cfg(windows)]
        if !self.paths.is_empty() {
            use crate::tasks::TaskHandle;
            return match result {
                ExecutionSpawnResult::StartedProcess(child) => {
                    ExecutionSpawnResult::StartedProcess(child.on_exit(move |_| async move {
                        drop(self);
                        Ok(())
                    }))
                }
                ExecutionSpawnResult::StartedTask(task) => {
                    ExecutionSpawnResult::StartedTask(TaskHandle::from_future(async move {
                        let result = task.await;
                        drop(self);
                        result
                    }))
                }
                ExecutionSpawnResult::Completed(_) => result,
            };
        }
        result
    }
}
