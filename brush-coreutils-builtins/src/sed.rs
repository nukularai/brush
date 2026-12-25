//! `sed` from uutils sed.

use std::ffi::OsString;

pub(crate) fn sed(args: Vec<OsString>) -> i32 {
    crate::prepare_uutil_runtime("uu_sed");
    let code = ::sed::sed::uumain(args.into_iter().map(long_operand));
    crate::finalize_uutil_runtime();
    code
}

/// `sed -i` moves its output over the file with `MoveFileExW` and no `\\?\`
/// prefix (in the `tempfile` crate), which fails past `MAX_PATH`. Existing
/// files with such long paths are therefore passed in verbatim form.
#[cfg(windows)]
fn long_operand(arg: OsString) -> OsString {
    const MAX_PATH: usize = 260;
    let path = std::path::Path::new(&arg);
    if arg.len() < MAX_PATH / 2 || !path.is_file() {
        return arg;
    }
    let Ok(absolute) = std::path::absolute(path) else {
        return arg;
    };
    if absolute.as_os_str().len() < MAX_PATH {
        return arg;
    }
    let absolute = absolute.into_os_string();
    let Some(text) = absolute.to_str() else {
        return arg;
    };
    if text.starts_with(r"\\?\") {
        absolute
    } else if let Some(share) = text.strip_prefix(r"\\") {
        format!(r"\\?\UNC\{share}").into()
    } else {
        format!(r"\\?\{text}").into()
    }
}

#[cfg(not(windows))]
const fn long_operand(arg: OsString) -> OsString {
    arg
}
