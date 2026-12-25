//! `xargs` input on Windows.
//!
//! `xargs` reads a backslash outside quotes as an escape, but on Windows the
//! paths that `find`, `grep -r` and native programs print are full of them:
//! `find . | xargs grep x` would look for `.a.txt` instead of `.\a.txt`. So
//! `xargs` runs once more as a child whose input has those backslashes
//! doubled, unless the input is taken verbatim anyway (`-0`, `-d`, `-a`).

use std::ffi::{OsStr, OsString};
use std::io::{self, Read as _, Write as _};
use std::process::{Command, Stdio};

/// First argument of the child, whose input is already escaped. An argument,
/// not an environment variable: the commands `xargs` runs must not inherit it,
/// or a nested `xargs` would skip the escaping.
const ESCAPED: &str = "--brush-escaped-input";

/// Runs `xargs` with escaped input in a child process, or returns `None`
/// when this process is that child (dropping the marker from `args`) or
/// reads its input verbatim.
pub(crate) fn run_escaped(args: &mut Vec<OsString>) -> Option<i32> {
    if args.get(1).is_some_and(|arg| arg == ESCAPED) {
        args.remove(1);
        return None;
    }
    if reads_verbatim(args) {
        return None;
    }
    Some(match spawn(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("xargs: {error}");
            1
        }
    })
}

fn spawn(args: &[OsString]) -> io::Result<i32> {
    let mut child = Command::new(std::env::current_exe()?)
        .arg(ESCAPED)
        .args(args.iter().skip(1))
        .stdin(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    // Never joined: a child that stops reading early (`-E`, an error) can leave
    // the feeder waiting on input that never comes, as after `tail -f`. The
    // process exits with the child's status anyway.
    std::thread::spawn(move || -> io::Result<()> {
        let mut stdin = io::stdin();
        let mut escaper = Escaper::default();
        let mut buf = [0u8; 16 * 1024];
        let mut out = Vec::with_capacity(buf.len() * 2);
        loop {
            let n = stdin.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            out.clear();
            escaper.push(&buf[..n], &mut out);
            input.write_all(&out)?;
        }
    });
    let status = child.wait()?;
    Ok(status.code().unwrap_or(1))
}

/// Doubles backslashes outside quotes, following the quotes as `xargs` does.
#[derive(Default)]
struct Escaper {
    quote: Option<u8>,
}

impl Escaper {
    fn push(&mut self, input: &[u8], out: &mut Vec<u8>) {
        for &byte in input {
            match (self.quote, byte) {
                (None, b'\\') => out.push(b'\\'),
                (None, b'\'' | b'"') => self.quote = Some(byte),
                (Some(quote), _) if byte == quote => self.quote = None,
                (_, b'\n') => self.quote = None,
                _ => {}
            }
            out.push(byte);
        }
    }
}

/// Whether the options before the command make `xargs` take its input
/// verbatim: NUL or a delimiter separates the items, or they come from a file.
fn reads_verbatim(args: &[OsString]) -> bool {
    const WITH_VALUE: &[&str] = &["-a", "-d", "-E", "-I", "-L", "-n", "-P", "-s"];
    let mut args = args.iter().skip(1).map(OsString::as_os_str);
    while let Some(arg) = args.next().and_then(OsStr::to_str) {
        if arg == "--" || !arg.starts_with('-') || arg == "-" {
            return false;
        }
        if matches!(arg, "-0" | "--null")
            || ["-d", "-a", "--delimiter", "--arg-file"]
                .iter()
                .any(|flag| arg.starts_with(flag))
        {
            return true;
        }
        if WITH_VALUE.contains(&arg)
            || (arg.starts_with("--") && !arg.contains('=') && takes_value(arg))
        {
            args.next();
        }
    }
    false
}

fn takes_value(long: &str) -> bool {
    matches!(
        long,
        "--eof"
            | "--replace"
            | "--max-lines"
            | "--max-args"
            | "--max-procs"
            | "--max-chars"
            | "--process-slot-var"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn escaped(input: &str) -> String {
        let mut out = Vec::new();
        Escaper::default().push(input.as_bytes(), &mut out);
        String::from_utf8(out).unwrap_or_default()
    }

    #[test]
    fn backslashes_outside_quotes_are_doubled() {
        assert_eq!(escaped(".\\a b\\c\n"), ".\\\\a b\\\\c\n");
        assert_eq!(escaped("'.\\a' \".\\b\" .\\c"), "'.\\a' \".\\b\" .\\\\c");
    }

    #[test]
    fn verbatim_input_is_left_alone() {
        let args = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
        assert!(reads_verbatim(&args(&["xargs", "-0", "grep", "x"])));
        assert!(reads_verbatim(&args(&["xargs", "-n", "1", "-d\\n", "rm"])));
        assert!(reads_verbatim(&args(&["xargs", "--arg-file=list", "rm"])));
        assert!(!reads_verbatim(&args(&["xargs", "-n", "1", "grep", "-0"])));
        assert!(!reads_verbatim(&args(&["xargs", "grep", "-d", "x"])));
    }
}
