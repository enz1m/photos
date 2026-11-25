//! Whether the decoders can run in bubblewrap. Some phone kernels (e.g. an Android 4.19 kernel
//! hosting a Linux chroot) have no PID / IPC / user namespaces and their `/` is no mount point, so
//! bwrap fails there for every user, and with it every video and HEIC / AVIF / RAW file. Without
//! it the decoder runs as Photos itself (which decodes JPEG / PNG in-process anyway) under the same
//! resource limits, with the sandbox's paths swapped for the real ones.

use std::ffi::OsString;
use std::path::Path;

pub(crate) fn available() -> bool {
    static WORKS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WORKS.get_or_init(|| {
        std::process::Command::new("/usr/bin/bwrap")
            .args([
                "--unshare-all", "--die-with-parent", "--new-session", "--ro-bind", "/usr", "/usr",
                "--symlink", "usr/lib", "/lib", "--symlink", "usr/bin", "/bin", "--", "/usr/bin/true",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// A sandbox path (`/input`, `/output/…`, `/codecs/…`, `/policy`) as the real one
pub(crate) fn real_path(
    arg: &OsString,
    input: &Path,
    output: Option<&Path>,
    codecs: Option<&Path>,
    policy: Option<&Path>,
) -> OsString {
    let Some(a) = arg.to_str() else { return arg.clone() };
    if a == "/input" {
        return input.as_os_str().to_owned();
    }
    if let (Some(dir), Some(rest)) = (output, a.strip_prefix("/output/")) {
        return dir.join(rest).into_os_string();
    }
    if let (Some(dir), Some(rest)) = (codecs, a.strip_prefix("/codecs/")) {
        return dir.join(rest).into_os_string();
    }
    if let (Some(dir), true) = (policy, a == "/policy") {
        return dir.as_os_str().to_owned();
    }
    arg.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_paths_become_real_ones() {
        let r = |a: &str| {
            real_path(&a.into(), Path::new("/root/v.mp4"), Some(Path::new("/tmp/o")), Some(Path::new("/c")), None)
        };
        assert_eq!(r("/input"), OsString::from("/root/v.mp4"));
        assert_eq!(r("/output/result.mp4"), OsString::from("/tmp/o/result.mp4"));
        assert_eq!(r("/codecs/usr/bin/dcraw_emu"), OsString::from("/c/usr/bin/dcraw_emu"));
        assert_eq!(r("-i"), OsString::from("-i"));
        assert_eq!(r("/inputs"), OsString::from("/inputs"));
    }
}
