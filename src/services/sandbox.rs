//! Keep bubblewrap where available. On hosts without namespaces require
//! enzimos-confine and use the system codecs under its syscall filter.

pub(crate) fn launcher() -> &'static str {
    if Path::new("/.flatpak-info").exists() {
        "/app/bin/enzimos-confine"
    } else {
        "/usr/local/bin/enzimos-confine"
    }
}

use std::ffi::OsString;
use std::path::Path;

pub(crate) fn available() -> bool {
    static WORKS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WORKS.get_or_init(|| {
        std::process::Command::new("/usr/bin/bwrap")
            .args([
                "--unshare-all",
                "--die-with-parent",
                "--new-session",
                "--ro-bind",
                "/usr",
                "/usr",
                "--symlink",
                "usr/lib",
                "/lib",
                "--symlink",
                "usr/lib",
                "/lib64",
                "--symlink",
                "usr/bin",
                "/bin",
                "--",
                "/usr/bin/true",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Translate the fixed decoder arguments without requiring a UTF-8 input path.
pub(crate) fn real_path(arg: &OsString, input: &Path) -> OsString {
    let Some(a) = arg.to_str() else {
        return arg.clone();
    };
    if a == "/input" {
        return input.as_os_str().to_owned();
    }
    if a == "/codecs/usr/bin/dcraw_emu" {
        return "/usr/bin/dcraw_emu".into();
    }
    if let Some(format) = a.strip_suffix(":/input[0]") {
        let mut path = OsString::from(format!("{format}:"));
        path.push(input);
        path.push("[0]");
        return path;
    }
    arg.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_paths_become_real_ones() {
        let r = |a: &str| real_path(&a.into(), Path::new("/root/v.mp4"));
        assert_eq!(r("/input"), OsString::from("/root/v.mp4"));
        assert_eq!(
            r("/codecs/usr/bin/dcraw_emu"),
            OsString::from("/usr/bin/dcraw_emu")
        );
        assert_eq!(r("HEIC:/input[0]"), OsString::from("HEIC:/root/v.mp4[0]"));
        assert_eq!(r("-i"), OsString::from("-i"));
        assert_eq!(r("/inputs"), OsString::from("/inputs"));
    }
}
