//! `grep` from uutils grep, which is built on an older uucore than the rest.

use std::ffi::OsString;

pub(crate) fn grep(args: Vec<OsString>) -> i32 {
    uucore_grep::panic::preserve_inherited_sigpipe();
    uucore_grep::panic::mute_sigpipe_panic();
    if let Err(err) = uucore_grep::locale::setup_localization("grep") {
        eprintln!("brush: could not initialize localization for 'grep': {err}");
        return 99;
    }
    let code = uu_grep::uumain(args.into_iter());
    crate::finalize_uutil_runtime();
    code
}
