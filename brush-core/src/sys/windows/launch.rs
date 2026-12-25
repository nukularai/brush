//! Windows process arguments after shell expansion and host argument staging.

use std::{
    collections::HashMap,
    io::{self, BufRead as _, Read as _},
    os::windows::process::CommandExt as _,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex, PoisonError},
};

use crate::{pathsearch, processes::LaunchRequest};

use super::fs;

pub(crate) fn compose(request: &LaunchRequest) -> io::Result<Command> {
    let interpreter = script_command(request)?;
    let (program, prefix) = interpreter
        .as_ref()
        .map_or((request.program.as_path(), &[][..]), |(program, args)| {
            (program.as_path(), args.as_slice())
        });
    let mut cmd = Command::new(program);
    if prefix.is_empty() && request.args.is_empty() {
        return Ok(cmd);
    }
    let args = prefix.iter().chain(&request.args);
    let kind = directory_kind(program);
    if kind.msys {
        let mut quoted = String::new();
        for arg in args {
            quote_msys(&mut quoted, arg);
            cmd.raw_arg(&quoted);
        }
    } else {
        // A bundled `sed` or `grep` takes a script or pattern such as `/tmp/d`:
        // only an argument naming an existing file is a path for them.
        let need = if kind.bundled
            && program.file_stem().is_some_and(|stem| {
                stem.eq_ignore_ascii_case("sed") || stem.eq_ignore_ascii_case("grep")
            }) {
            Existing::Path
        } else {
            Existing::PathOrParent
        };
        for arg in args {
            if let Some(converted) = native_argument(arg, need) {
                cmd.arg(converted);
            } else {
                cmd.arg(arg);
            }
        }
    }
    Ok(cmd)
}

/// What must exist for an argument that looks like a Git Bash path to be
/// converted to a Windows path.
#[derive(Clone, Copy)]
enum Existing {
    /// The converted path itself.
    Path,
    /// The converted path or its parent folder, so new files count too.
    PathOrParent,
}

/// What a program's folder holds.
#[derive(Clone, Copy, Default)]
struct DirectoryKind {
    /// MSYS programs, which convert their own arguments.
    msys: bool,
    /// The links of `brush_coreutils_builtins::CommandDir`, marked by a
    /// `.brush-commands` file.
    bundled: bool,
}

fn script_command(request: &LaunchRequest) -> io::Result<Option<(PathBuf, Vec<String>)>> {
    let path = &request.program;
    let ext = path.extension().unwrap_or_default();
    if ["exe", "com", "bat", "cmd"]
        .iter()
        .any(|e| ext.eq_ignore_ascii_case(e))
    {
        return Ok(None);
    }
    let mut line = Vec::new();
    io::BufReader::new(std::fs::File::open(path)?.take(4096)).read_until(b'\n', &mut line)?;
    let header = if let Some(header) = line.strip_prefix(b"#!") {
        std::str::from_utf8(header).map_err(|_| io::ErrorKind::InvalidData)?
    } else if ext.eq_ignore_ascii_case("sh") {
        "bash"
    } else {
        return Ok(None);
    };
    let mut words = header.split_ascii_whitespace();
    let mut name = words.next().ok_or(io::ErrorKind::InvalidData)?;
    if matches!(name, "/usr/bin/env" | "/bin/env" | "env") {
        name = words.next().ok_or(io::ErrorKind::InvalidData)?;
        if name == "-S" {
            name = words.next().ok_or(io::ErrorKind::InvalidData)?;
        }
    }
    let name = name
        .strip_prefix("/usr/bin/")
        .or_else(|| name.strip_prefix("/bin/"))
        .unwrap_or(name);
    let interpreter = if fs::contains_path_separator(name) {
        fs::resolve_executable_path(PathBuf::from(name), &request.working_dir)
    } else {
        let (_, path_var) = request
            .env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .ok_or(io::ErrorKind::NotFound)?;
        pathsearch::search_for_executable(fs::split_paths(path_var), name)
            .next()
            .ok_or(io::ErrorKind::NotFound)?
    };
    let mut args: Vec<_> = words.map(str::to_owned).collect();
    args.push(path.to_string_lossy().into_owned());
    Ok(Some((interpreter, args)))
}

fn directory_kind(program: &Path) -> DirectoryKind {
    static DIRECTORIES: LazyLock<Mutex<HashMap<PathBuf, DirectoryKind>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    // Batch files must always use std's cmd.exe escaping, even in an MSYS directory.
    if !program
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return DirectoryKind::default();
    }
    let Some(dir) = program.parent() else {
        return DirectoryKind::default();
    };
    if let Some(&kind) = DIRECTORIES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(dir)
    {
        return kind;
    }
    let kind = DirectoryKind {
        msys: dir.join("msys-2.0.dll").is_file(),
        bundled: dir.join(".brush-commands").is_file(),
    };
    let mut cache = DIRECTORIES.lock().unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= 256 {
        cache.clear();
    }
    cache.insert(dir.to_owned(), kind);
    kind
}

// MSYS expands unquoted wildcards and consumes escapes even inside quotes.
fn quote_msys(out: &mut String, arg: &str) {
    out.clear();
    out.push('"');
    for ch in arg.chars() {
        if matches!(ch, '\\' | '"') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
}

fn native_argument(arg: &str, need: Existing) -> Option<String> {
    let (prefix, value) = if arg.starts_with('/') {
        (None, arg)
    } else {
        let (key, value) = arg.split_once('=')?;
        if key.is_empty()
            || !key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        {
            return None;
        }
        (Some(key), value)
    };
    // A bare drive letter is also a common Windows switch (e.g. cmd /c).
    if value.len() == 2 {
        return None;
    }
    let path = fs::mounted_path(Path::new(value))?;
    // A sed script like `/c/,/d/p` looks like a path too; a real one exists.
    let exists = match need {
        Existing::Path => path.exists(),
        Existing::PathOrParent => path.exists() || path.parent().is_some_and(Path::is_dir),
    };
    if !exists {
        return None;
    }
    let path = path.to_string_lossy();
    let path = fs::normalize_path_separators(&path);
    Some(match prefix {
        Some(key) => std::format!("{key}={path}"),
        None => path.into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_switches_urls_and_native_paths_survive() {
        for arg in [
            "/c",
            "/s",
            "/T",
            "D:x",
            "C:/x",
            r"C:\x",
            "https://example/?p=/tmp/a",
            "--url=https://example/",
            "/tmpfile",
            "//host/share",
        ] {
            assert_eq!(native_argument(arg, Existing::PathOrParent), None, "{arg}");
        }
        assert_eq!(
            native_argument("--src=/c/Users", Existing::PathOrParent).as_deref(),
            Some("--src=C:/Users")
        );
    }

    #[test]
    fn scripts_that_look_like_paths_stay_as_written() {
        // sed scripts and grep patterns: the converted paths do not exist.
        for arg in ["/c/,/d/p", "/c/no-such-folder/x"] {
            assert_eq!(native_argument(arg, Existing::PathOrParent), None, "{arg}");
        }
        assert_eq!(native_argument("/tmp/d", Existing::Path), None);
        // A new file in an existing folder is still a path for other programs.
        let temp = fs::normalize_path_separators(&std::env::temp_dir().to_string_lossy())
            .trim_end_matches('/')
            .to_owned();
        assert_eq!(
            native_argument("/tmp/brush-new-file.txt", Existing::PathOrParent),
            Some(std::format!("{temp}/brush-new-file.txt"))
        );
    }
}
