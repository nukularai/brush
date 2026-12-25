//! The bundled commands, run through links to this test binary.
//!
//! The binary is its own multicall host: started under a command's name it
//! runs that command, otherwise it runs the cases below. Children find each
//! other on `PATH`, as `xargs grep` or `find -exec sed` do.

use std::ffi::OsString;
use std::path::{MAIN_SEPARATOR, MAIN_SEPARATOR_STR, Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};

use brush_coreutils_builtins::{CommandDir, run_invoked_command};

type Outcome = Result<(), String>;
type Case = fn(&Host) -> Outcome;

fn main() -> ExitCode {
    if let Some(code) = run_invoked_command() {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    let cases: [(&str, Case); 8] = [
        ("links_are_reused", links_are_reused),
        ("pipe_into_xargs", pipe_into_xargs),
        ("find_exec", find_exec),
        ("grep_options", grep_options),
        ("grep_exit_codes", grep_exit_codes),
        ("crlf_files", crlf_files),
        ("unicode_names", unicode_names),
        ("long_paths", long_paths),
    ];
    let filter: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let mut failed = 0;
    for (name, case) in cases {
        if !filter.is_empty() && !filter.iter().any(|f| name.contains(f.as_str())) {
            continue;
        }
        let result = Host::new().and_then(|host| case(&host));
        match result {
            Ok(()) => println!("test {name} ... ok"),
            Err(error) => {
                failed += 1;
                println!("test {name} ... FAILED\n{error}");
            }
        }
    }
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Links to this binary on `PATH`, and a scratch directory to work in.
struct Host {
    links: CommandDir,
    path: OsString,
    work: tempfile::TempDir,
    _parent: tempfile::TempDir,
}

impl Host {
    fn new() -> Result<Self, String> {
        let parent = tempfile::tempdir().map_err(|e| e.to_string())?;
        let links = CommandDir::prepare(parent.path()).map_err(|e| e.to_string())?;
        // The links come first: Windows has its own `find` and `sort`.
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(links.path().to_path_buf()).chain(std::env::split_paths(&inherited)),
        )
        .map_err(|e| e.to_string())?;
        let work = tempfile::tempdir().map_err(|e| e.to_string())?;
        Ok(Self {
            links,
            path,
            work,
            _parent: parent,
        })
    }

    fn dir(&self) -> &Path {
        self.work.path()
    }

    fn write(&self, name: &str, content: &[u8]) -> Outcome {
        let file = self.dir().join(name);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(file, content).map_err(|e| e.to_string())
    }

    fn command(&self, name: &str, args: &[&str]) -> Command {
        let program = self
            .links
            .path()
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(self.dir())
            .env("PATH", &self.path)
            .stdin(Stdio::null());
        command
    }

    fn run(&self, name: &str, args: &[&str]) -> Result<Output, String> {
        self.command(name, args)
            .output()
            .map_err(|e| format!("{name}: {e}"))
    }

    /// Runs a command and compares its standard output and exit code.
    fn expect(&self, name: &str, args: &[&str], stdout: &str, code: i32) -> Outcome {
        let output = self.run(name, args)?;
        expect_output(&format!("{name} {args:?}"), &output, stdout, code)
    }
}

fn expect_output(what: &str, output: &Output, stdout: &str, code: i32) -> Outcome {
    let actual = String::from_utf8_lossy(&output.stdout);
    if actual == stdout && output.status.code() == Some(code) {
        Ok(())
    } else {
        Err(format!(
            "{what}\n  expected {code}: {stdout:?}\n  got {:?}: {actual:?}\n  stderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

/// `./a/b` with the separator the platform's `find` and `grep -r` print.
fn shown(path: &str) -> String {
    format!(".{MAIN_SEPARATOR}{}", path.replace('/', MAIN_SEPARATOR_STR))
}

fn sorted_lines(output: &Output) -> Vec<String> {
    let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    lines.sort();
    lines
}

fn links_are_reused(host: &Host) -> Outcome {
    let parent = host
        .links
        .path()
        .parent()
        .ok_or("links have no parent")?
        .to_path_buf();
    let again = CommandDir::prepare(&parent).map_err(|e| e.to_string())?;
    if again.path() != host.links.path() {
        return Err(format!(
            "{} != {}",
            again.path().display(),
            host.links.path().display()
        ));
    }
    let entries = std::fs::read_dir(&parent)
        .map_err(|e| e.to_string())?
        .count();
    if entries != 1 {
        return Err(format!(
            "{entries} entries in {}, expected one version",
            parent.display()
        ));
    }
    Ok(())
}

fn tree(host: &Host) -> Outcome {
    host.write("top.txt", b"needle at the top\n")?;
    host.write("sub dir/caf\u{e9} \u{1f680}.txt", b"a needle\n")?;
    host.write("sub dir/other.txt", b"nothing here\n")?;
    host.write("sub dir/notes.md", b"needle in markdown\n")
}

fn pipe_into_xargs(host: &Host) -> Outcome {
    tree(host)?;
    let nul = piped(
        host,
        &[".", "-name", "*.txt", "-print0"],
        &["-0", "grep", "-l", "needle"],
    )?;
    let expected = vec![shown("sub dir/caf\u{e9} \u{1f680}.txt"), shown("top.txt")];
    if sorted_lines(&nul) != expected || !nul.status.success() {
        return Err(format!(
            "find -print0 | xargs -0 grep -l: {:?}\n{}",
            sorted_lines(&nul),
            String::from_utf8_lossy(&nul.stderr)
        ));
    }
    // Without -0 xargs reads backslashes as escapes; the Windows paths find
    // prints must still arrive whole.
    let lines = piped(host, &[".", "-name", "top.txt"], &["grep", "-l", "needle"])?;
    expect_output(
        "find | xargs grep -l",
        &lines,
        &format!("{}\n", shown("top.txt")),
        0,
    )
}

/// Runs `find <find>` piped into `xargs <xargs>`.
fn piped(host: &Host, find: &[&str], xargs: &[&str]) -> Result<Output, String> {
    let mut find = host
        .command("find", find)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let pipe = find.stdout.take().ok_or("find has no stdout")?;
    let output = host
        .command("xargs", xargs)
        .stdin(pipe)
        .output()
        .map_err(|e| e.to_string())?;
    find.wait().map_err(|e| e.to_string())?;
    Ok(output)
}

fn find_exec(host: &Host) -> Outcome {
    tree(host)?;
    let each = host.run(
        "find",
        &[
            ".", "-name", "*.md", "-exec", "grep", "-c", "needle", "{}", ";",
        ],
    )?;
    expect_output("find -exec grep ;", &each, "1\n", 0)?;
    let batched = host.run(
        "find",
        &[
            ".", "-name", "*.txt", "-exec", "grep", "-h", "needle", "{}", "+",
        ],
    )?;
    let lines = sorted_lines(&batched);
    let expected = ["a needle", "needle at the top"];
    if lines != expected {
        return Err(format!("find -exec grep {{}} +: {lines:?}"));
    }
    Ok(())
}

fn grep_options(host: &Host) -> Outcome {
    host.write("a.txt", b"alpha\nBeta\ngamma beta\nalphabet\na.b\naxb\n")?;
    host.write("logs/b.log", b"beta in a log\n")?;
    let cases: &[(&[&str], &str)] = &[
        (&["-n", "beta", "a.txt"], "3:gamma beta\n"),
        (&["-i", "beta", "a.txt"], "Beta\ngamma beta\n"),
        (&["-c", "-i", "beta", "a.txt"], "2\n"),
        (
            &["-v", "-i", "beta", "a.txt"],
            "alpha\nalphabet\na.b\naxb\n",
        ),
        (&["-w", "alpha", "a.txt"], "alpha\n"),
        (&["-o", "-E", "al(pha)+", "a.txt"], "alpha\nalpha\n"),
        (&["-F", "a.b", "a.txt"], "a.b\n"),
        (&["alpha\\|gamma", "a.txt"], "alpha\ngamma beta\nalphabet\n"),
        (&["-E", "^(Beta|axb)$", "a.txt"], "Beta\naxb\n"),
        (&["-A", "1", "Beta", "a.txt"], "Beta\ngamma beta\n"),
        (&["-B", "1", "Beta", "a.txt"], "alpha\nBeta\n"),
        (&["-C", "1", "Beta", "a.txt"], "alpha\nBeta\ngamma beta\n"),
        (
            &["-l", "beta", "a.txt", "logs/b.log"],
            "a.txt\nlogs/b.log\n",
        ),
    ];
    for (args, stdout) in cases {
        host.expect("grep", args, stdout, 0)?;
    }
    let included = host.run("grep", &["-r", "-l", "--include=*.log", "beta", "."])?;
    expect_output(
        "grep -r --include",
        &included,
        &format!("{}\n", shown("logs/b.log")),
        0,
    )?;
    let excluded = host.run("grep", &["-r", "-l", "--exclude=*.log", "beta", "."])?;
    expect_output(
        "grep -r --exclude",
        &excluded,
        &format!("{}\n", shown("a.txt")),
        0,
    )
}

fn grep_exit_codes(host: &Host) -> Outcome {
    host.write("a.txt", b"alpha\n")?;
    host.expect("grep", &["zeta", "a.txt"], "", 1)?;
    host.expect("grep", &["-q", "alpha", "a.txt"], "", 0)?;
    host.expect("grep", &["alpha", "missing.txt"], "", 2)?;
    host.expect("grep", &["-s", "alpha", "missing.txt"], "", 2)?;
    // A match in one file and an error in another is still an error.
    host.expect(
        "grep",
        &["alpha", "a.txt", "missing.txt"],
        "a.txt:alpha\n",
        2,
    )?;
    host.expect("grep", &["-E", "(", "a.txt"], "", 2)
}

fn crlf_files(host: &Host) -> Outcome {
    let original = b"one\r\ntwo x\r\nthree\r\n";
    host.write("crlf.txt", original)?;
    host.expect("sed", &["-i", "s/two/TWO/", "crlf.txt"], "", 0)?;
    let edited = std::fs::read(host.dir().join("crlf.txt")).map_err(|e| e.to_string())?;
    if edited != b"one\r\nTWO x\r\nthree\r\n" {
        return Err(format!("sed -i changed the line ends: {edited:?}"));
    }
    host.expect("wc", &["-l", "crlf.txt"], "3 crlf.txt\n", 0)?;
    host.expect("grep", &["-c", "x", "crlf.txt"], "1\n", 0)?;
    if cfg!(windows) {
        // On Windows a line ends before its carriage return.
        host.expect("grep", &["-c", "x$", "crlf.txt"], "1\n", 0)?;
    }
    Ok(())
}

fn unicode_names(host: &Host) -> Outcome {
    let name = "\u{fc}n\u{ef}c\u{f8}d\u{e9} \u{1f680}.txt";
    host.write(name, "gr\u{fc}\u{df}e \u{1f680}\n".as_bytes())?;
    host.expect("ls", &[], &format!("{name}\n"), 0)?;
    host.expect("cat", &[name], "gr\u{fc}\u{df}e \u{1f680}\n", 0)?;
    host.expect(
        "find",
        &[".", "-name", "*\u{1f680}*"],
        &format!("{}\n", shown(name)),
        0,
    )?;
    host.expect(
        "grep",
        &["-l", "gr\u{fc}\u{df}e", name],
        &format!("{name}\n"),
        0,
    )
}

fn long_paths(host: &Host) -> Outcome {
    let segment = "a-directory-name-of-fifty-characters-for-the-tests";
    let mut deep = PathBuf::new();
    for _ in 0..7 {
        deep.push(segment);
    }
    let relative = deep.join("deep.txt");
    if host.dir().join(&relative).as_os_str().len() <= 300 {
        return Err("the path is not long enough".into());
    }
    let relative = relative.to_string_lossy().replace('\\', "/");
    host.write(&relative, b"needle\n")?;
    host.expect(
        "find",
        &[".", "-name", "deep.txt"],
        &format!("{}\n", shown(&relative)),
        0,
    )?;
    host.expect(
        "grep",
        &["-r", "-l", "needle", "."],
        &format!("{}\n", shown(&relative)),
        0,
    )?;
    host.expect("cat", &[&relative], "needle\n", 0)?;
    host.expect("sed", &["-i", "s/needle/thread/", &relative], "", 0)?;
    host.expect("cat", &[&relative], "thread\n", 0)?;
    host.expect("rm", &["-r", segment], "", 0)?;
    if host.dir().join(segment).exists() {
        return Err("rm -r left the tree behind".into());
    }
    Ok(())
}
