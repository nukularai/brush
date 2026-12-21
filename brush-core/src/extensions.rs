//! Definition of shell behavior traits and defaults.

use crate::{
    ExecutionResult, Shell, error, extensions,
    processes::{ChildProcess, LaunchRequest},
    sys,
    tasks::TaskHandle,
};

/// The filesystem used to open and inspect the paths the shell accesses.
///
/// Each path operation may decline a path by returning `None`, which lets the shell
/// handle it natively; the default implementation declines every path. Paths are
/// the ones supplied to the shell, as written, before they are resolved against
/// the shell's working directory.
pub trait Filesystem: Clone + Default + Send + Sync + 'static {
    /// Returns an ID for the command about to set up its redirects, or zero
    /// to opt out of completion and abandonment notifications.
    ///
    /// Commands can nest and run concurrently. Clones of the filesystem should
    /// share any state used to track their IDs.
    fn begin_command(&self) -> u64 {
        0
    }

    /// Finishes a command after it releases its redirects. The result, when
    /// available, is the command's own, before pipeline aggregation or negation.
    /// An error is reported as an error executing the command.
    fn complete_command(
        &self,
        _id: u64,
        _result: Option<ExecutionResult>,
    ) -> impl Future<Output = std::io::Result<()>> + Send {
        async { Ok(()) }
    }

    /// Releases a command whose setup failed or whose execution or completion
    /// was dropped before it finished.
    fn abandon_command(&self, _id: u64) {}

    /// Opens a path, or returns `None` to let the shell open it natively.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to open, as supplied to the shell.
    /// * `intent` - The access the shell requests.
    fn open(
        &self,
        path: &std::path::Path,
        intent: OpenIntent,
    ) -> Option<std::io::Result<crate::openfiles::OpenFile>> {
        let _ = (path, intent);
        None
    }

    /// Describes a path, or returns `None` to let the shell inspect it natively.
    ///
    /// The shell consults this for file tests (e.g., `test -f`) and to check
    /// that the literal parts of a pathname-expansion pattern exist. An error of
    /// kind [`std::io::ErrorKind::NotFound`] reports that the path doesn't exist.
    ///
    /// # Arguments
    ///
    /// * `path` - The path to describe, as supplied to the shell.
    /// * `follow_symlinks` - Whether a symbolic link should be described by
    ///   its target rather than as a link.
    fn metadata(
        &self,
        path: &std::path::Path,
        follow_symlinks: bool,
    ) -> Option<std::io::Result<PathInfo>> {
        let _ = (path, follow_symlinks);
        None
    }

    /// Lists a directory, or returns `None` to let the shell read it natively.
    ///
    /// The shell consults this during pathname expansion, with the directory as
    /// written in the pattern (e.g., `job://` for `job://*/log`). The entries
    /// may be in any order; the shell sorts the ones that match.
    ///
    /// # Arguments
    ///
    /// * `path` - The directory to list, as supplied to the shell.
    fn read_dir(&self, path: &std::path::Path) -> Option<std::io::Result<Vec<DirEntryInfo>>> {
        let _ = path;
        None
    }
}

/// The access requested when the shell opens a path.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct OpenIntent {
    /// The ID from [`Filesystem::begin_command`] for a redirect, or zero
    /// for an untracked command or an open unrelated to redirects.
    pub command_id: u64,
    /// Whether the shell needs to read from the opened path.
    pub read: bool,
    /// Whether the shell needs to write to the opened path.
    pub write: bool,
    /// Whether writes should be appended.
    pub append: bool,
    /// Whether the opened path should be truncated.
    pub truncate: bool,
    /// Whether the opened path may be created.
    pub create: bool,
    /// Whether opening must fail if the path exists (noclobber).
    pub create_new: bool,
}

impl OpenIntent {
    /// Returns an intent to only read from the opened path.
    pub const fn read_only() -> Self {
        Self {
            read: true,
            ..Self::none()
        }
    }

    /// Returns an intent requesting no access, for the shell to add to.
    pub(crate) const fn none() -> Self {
        Self {
            command_id: 0,
            read: false,
            write: false,
            append: false,
            truncate: false,
            create: false,
            create_new: false,
        }
    }
}

/// The kind of filesystem object a path names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PathKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link.
    Symlink,
    /// Any other kind of object (e.g., a device, a pipe, or a socket).
    Other,
}

/// A description of a path, as a [`Filesystem`] reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PathInfo {
    /// The kind of object the path names.
    pub kind: PathKind,
    /// The object's size, in bytes.
    pub len: u64,
    /// Whether the shell's user may read the object.
    pub readable: bool,
    /// Whether the shell's user may write the object.
    pub writable: bool,
    /// Whether the shell's user may execute the object (or search it, for a
    /// directory).
    pub executable: bool,
}

impl PathInfo {
    /// Describes an object.
    ///
    /// # Arguments
    ///
    /// * `kind` - The kind of object.
    /// * `len` - The object's size, in bytes.
    /// * `readable` - Whether the shell's user may read the object.
    /// * `writable` - Whether the shell's user may write the object.
    /// * `executable` - Whether the shell's user may execute or search the object.
    pub const fn new(
        kind: PathKind,
        len: u64,
        readable: bool,
        writable: bool,
        executable: bool,
    ) -> Self {
        Self {
            kind,
            len,
            readable,
            writable,
            executable,
        }
    }
}

/// An entry of a directory, as a [`Filesystem`] lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DirEntryInfo {
    /// The entry's name within its directory.
    pub name: std::ffi::OsString,
    /// A description of the entry.
    pub info: PathInfo,
}

impl DirEntryInfo {
    /// Describes a directory entry.
    ///
    /// # Arguments
    ///
    /// * `name` - The entry's name within its directory.
    /// * `info` - A description of the entry.
    pub fn new(name: impl Into<std::ffi::OsString>, info: PathInfo) -> Self {
        Self {
            name: name.into(),
            info,
        }
    }
}

/// The default filesystem implementation, which opens and inspects paths natively.
#[derive(Clone, Default)]
pub struct DefaultFilesystem;

impl Filesystem for DefaultFilesystem {}

/// Trait for static shell extensions. Collects all associated types needed to
/// instantiate a shell into a single containing struct.
pub trait ShellExtensions: Clone + Default + Send + Sync + 'static {
    /// Type of the error behavior implementation.
    type ErrorFormatter: ErrorFormatter;
    /// Type of the process launcher implementation.
    type ProcessLauncher: ProcessLauncher;
    /// Type of the task spawner implementation.
    type TaskSpawner: TaskSpawner;
    /// Type of the filesystem implementation.
    type Filesystem: Filesystem;
}

/// Shell extensions implementation constructed from component types.
#[derive(Clone, Default)]
pub struct ShellExtensionsImpl<
    EF: ErrorFormatter = DefaultErrorFormatter,
    PL: ProcessLauncher = DefaultProcessLauncher,
    TS: TaskSpawner = DefaultTaskSpawner,
    FS: Filesystem = DefaultFilesystem,
> {
    _marker: std::marker::PhantomData<(EF, PL, TS, FS)>,
}

impl<EF: ErrorFormatter, PL: ProcessLauncher, TS: TaskSpawner, FS: Filesystem> ShellExtensions
    for ShellExtensionsImpl<EF, PL, TS, FS>
{
    type ErrorFormatter = EF;
    type ProcessLauncher = PL;
    type TaskSpawner = TS;
    type Filesystem = FS;
}

/// Default shell extensions implementation.
/// This is a type alias for the most common shell configuration.
pub type DefaultShellExtensions = ShellExtensionsImpl;

/// Trait for defining shell error behaviors.
pub trait ErrorFormatter: Clone + Default + Send + Sync + 'static {
    /// Format the given error for display within the context of the provided shell.
    ///
    /// # Arguments
    ///
    /// * `error` - The error to format
    /// * `shell` - The shell context in which the error occurred.
    fn format_error(
        &self,
        error: &error::Error,
        shell: &Shell<impl extensions::ShellExtensions>,
    ) -> String {
        let _ = shell;
        std::format!("error: {error:#}\n")
    }
}

/// Default shell error behavior implementation.
#[derive(Clone, Default)]
pub struct DefaultErrorFormatter;

impl ErrorFormatter for DefaultErrorFormatter {}

/// Trait for launching the processes a shell runs.
///
/// These are the external programs that commands resolve to, once the shell has
/// set up everything they start with. A host provides its own launcher to launch
/// them some other way (e.g., in a sandbox, or where the platform can't start
/// processes).
///
/// # Limitations
///
/// Only processes the [`DefaultProcessLauncher`] starts (including for a host's
/// launcher that hands a request on to it) are native children of the shell.
/// Those a host's launcher makes itself, with [`ChildProcess::from_future`],
/// have no process ID, and so take no part in job control:
///
/// * `$!` expands to nothing for them, and `jobs -p` has no ID to list.
/// * `kill` can't signal them, and they can't be stopped (e.g., with Ctrl-Z) or
///   continued. The shell can only drop them, if [`LaunchRequest::kill_on_drop`]
///   asks it to.
/// * The shell doesn't forward signals to them: Ctrl-C reaches one only if it's
///   in the terminal's foreground process group. Waiting for one ends only when
///   its future does.
/// * They have no process group for others to join: under job control, each
///   pipeline stage after the first is asked to run in the shell's group
///   ([`ProcessGroup::Inherit`](crate::processes::ProcessGroup::Inherit)), not
///   the first stage's.
///
/// A launcher that only needs to act when a process exits (e.g., to deliver
/// what it wrote) can hand the request on to the [`DefaultProcessLauncher`] and
/// wrap the native child it gets with [`ChildProcess::on_exit`], which keeps it
/// a native child.
pub trait ProcessLauncher: Clone + Default + Send + Sync + 'static {
    /// Starts a process.
    ///
    /// The error starting it decides what the shell reports: one of kind
    /// [`std::io::ErrorKind::NotFound`] means the command could not be found
    /// (status 127); any other, that it could not be executed (status 126).
    ///
    /// Once started, the process's result is that of the future it was made
    /// from. If that future fails, the shell reports the error as it would any
    /// error running a command, and the command's status is 1.
    ///
    /// # Arguments
    ///
    /// * `request` - The process to start.
    fn spawn(&self, request: LaunchRequest) -> Result<ChildProcess, std::io::Error>;

    /// Replaces the shell's process with a new one, for `exec`. Returns only if
    /// that fails, with the reason why.
    ///
    /// By default, it fails as unsupported.
    ///
    /// # Arguments
    ///
    /// * `request` - The process to replace the shell's with.
    fn exec(&self, request: LaunchRequest) -> std::io::Error {
        let _ = request;
        std::io::ErrorKind::Unsupported.into()
    }
}

/// Default process launcher implementation: launches native processes, where
/// the platform can start them. Elsewhere (e.g., on wasm), every launch fails as
/// unsupported.
#[derive(Clone, Default)]
pub struct DefaultProcessLauncher;

impl ProcessLauncher for DefaultProcessLauncher {
    fn spawn(&self, request: LaunchRequest) -> Result<ChildProcess, std::io::Error> {
        sys::process::spawn(request)
    }

    fn exec(&self, request: LaunchRequest) -> std::io::Error {
        sys::process::exec(request)
    }
}

/// Trait for starting the tasks a shell runs concurrently with itself (e.g.,
/// pipeline stages, asynchronous lists, and command and process substitutions).
///
/// By default, they run on tokio's runtime with [`tokio::spawn`], which needs
/// tokio to be driving the thread. A host provides its own spawner when
/// something else drives it: for example, a WASI 0.3 component, whose async
/// imports only make progress under the component's own executor, can start the
/// shell's tasks with [`tokio::task::spawn_local`] on a
/// [`tokio::task::LocalSet`] it drives from that executor.
pub trait TaskSpawner: Clone + Default + Send + Sync + 'static {
    /// Starts running a future concurrently with the caller.
    ///
    /// # Arguments
    ///
    /// * `future` - The future to run.
    fn spawn<F>(&self, future: F) -> TaskHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static;

    /// Starts running a future that may block the thread it runs on (e.g., with
    /// synchronous I/O), so that it doesn't hold up the caller where it can be
    /// avoided. The returned future yields the task's handle once the caller may
    /// go on: right away if the task runs elsewhere, or once it has finished if
    /// it can only run on the caller's thread.
    ///
    /// # Arguments
    ///
    /// * `future` - The future to run.
    fn spawn_blocking<F>(
        &self,
        future: F,
    ) -> impl Future<Output = TaskHandle<F::Output>> + Send + use<Self, F>
    where
        F: Future + Send + 'static,
        F::Output: Send + Sync + 'static;
}

/// Default task spawner implementation: runs tasks on tokio's runtime, with
/// blocking tasks on threads of their own where the platform has them.
#[derive(Clone, Default)]
pub struct DefaultTaskSpawner;

impl TaskSpawner for DefaultTaskSpawner {
    fn spawn<F>(&self, future: F) -> TaskHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        sys::tasks::spawn(future)
    }

    fn spawn_blocking<F>(
        &self,
        future: F,
    ) -> impl Future<Output = TaskHandle<F::Output>> + Send + use<F>
    where
        F: Future + Send + 'static,
        F::Output: Send + Sync + 'static,
    {
        sys::tasks::spawn_blocking(future)
    }
}

/// Trait for placeholder behavior (stub for future extension).
pub trait PlaceholderBehavior: Clone + Default + Send + Sync + 'static {}

/// Default placeholder implementation.
#[derive(Clone, Default)]
pub struct DefaultPlaceholder;

impl PlaceholderBehavior for DefaultPlaceholder {}
