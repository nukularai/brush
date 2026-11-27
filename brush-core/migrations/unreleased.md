# API migration: 0.6.0 to unreleased

This transition covers required public API migrations for `brush-core`.
For other transitions and version-selection guidance, see the
[crate migration index](https://github.com/reubeno/brush/blob/main/brush-core/MIGRATIONS.md).

The baseline is [published 0.6.0](https://docs.rs/brush-core/0.6.0/brush_core/); the target version is not selected yet.

| Migration | Affected consumers |
|---|---|
| [Custom filesystems](#implementing-a-custom-filesystem) | Custom `ShellExtensions` implementations and direct `CreateOptions` construction |

### Implementing a custom filesystem

`ShellExtensions` now requires a `Filesystem` associated type. Add it to each custom implementation, using `DefaultFilesystem` when the host should keep opening paths natively:

```rust
use brush_core::extensions::{
    DefaultFilesystem, DefaultProcessLauncher, DefaultTaskSpawner, ShellExtensions,
};

#[derive(Clone, Default)]
struct Host;
impl ShellExtensions for Host {
    type ErrorFormatter = brush_core::extensions::DefaultErrorFormatter;
    type ProcessLauncher = DefaultProcessLauncher;
    type TaskSpawner = DefaultTaskSpawner;
    type Filesystem = DefaultFilesystem;
}
```

A custom filesystem implements only the methods it needs; each returns `None` for paths the shell should handle natively, which is what the default implementations do. `Filesystem::open` receives the original path and an `OpenIntent` describing read, write, append, truncate, create, and create-new (noclobber) access. `Filesystem::metadata` describes a path as a `PathInfo` for file tests such as `test -f` and `[[ -d ... ]]`; file tests about properties a `PathInfo` doesn't describe (device type, set-ID and sticky bits, owner, timestamps, and device and inode numbers) are false for the paths it describes. `Filesystem::read_dir` lists a directory as `DirEntryInfo` values for pathname expansion, which keeps the pattern's leading directories exactly as written (`mem://*/log` expands to `mem://j3/log`). `OpenIntent`, `PathKind`, `PathInfo`, and `DirEntryInfo` are `#[non_exhaustive]`: construct `PathInfo` and `DirEntryInfo` with their `new` functions, and match `PathKind` with a wildcard arm.

`ShellExtensionsImpl` adds a fourth generic parameter for the filesystem, defaulting to `DefaultFilesystem`; existing uses with fewer type arguments need no change. Direct `CreateOptions` struct literals must add `filesystem` or use `Default::default()`-based construction. The filesystem is skipped during serde serialization and recreated with its default when deserialized.
