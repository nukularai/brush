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

A custom filesystem can implement `Filesystem::open` to handle selected paths and return `None` for paths that should be opened natively. It receives the original path and an `OpenIntent` describing read, write, append, truncate, and create access.

`ShellExtensionsImpl` adds a fourth generic parameter for the filesystem, defaulting to `DefaultFilesystem`; existing uses with fewer type arguments need no change. Direct `CreateOptions` struct literals must add `filesystem` or use `Default::default()`-based construction. The filesystem is skipped during serde serialization and recreated with its default when deserialized.
