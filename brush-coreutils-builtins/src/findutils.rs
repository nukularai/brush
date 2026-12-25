//! `find` and `xargs` from uutils findutils.

use std::ffi::OsString;

/// Mirrors findutils' own `main`: arguments must be UTF-8.
fn run(args: Vec<OsString>, main: impl FnOnce(&[&str]) -> i32) -> i32 {
    uucore::panic::mute_sigpipe_panic();
    let args: Result<Vec<String>, OsString> = args.into_iter().map(OsString::into_string).collect();
    let args = match args {
        Ok(args) => args,
        Err(invalid) => {
            eprintln!(
                "{}: invalid (non-UTF-8) argument: {}",
                ::findutils::find::program_name(),
                invalid.to_string_lossy()
            );
            return 1;
        }
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let code = main(&args);
    crate::finalize_uutil_runtime();
    code
}

#[cfg(feature = "findutils.find")]
pub(crate) fn find(args: Vec<OsString>) -> i32 {
    run(args, |args| {
        ::findutils::find::find_main(args, &::findutils::find::StandardDependencies::new())
    })
}

#[cfg(feature = "findutils.xargs")]
pub(crate) fn xargs(args: Vec<OsString>) -> i32 {
    #[cfg(windows)]
    let args = {
        let mut args = args;
        if let Some(code) = crate::xargs_input::run_escaped(&mut args) {
            return code;
        }
        args
    };
    run(args, ::findutils::xargs::xargs_main)
}
