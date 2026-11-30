use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

/// Host folder layout and, inside Flatpak, the folders the sandbox can keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Storage {
    pub home: PathBuf,
    user_dirs: Vec<(String, PathBuf)>,
    pub sandbox: Option<Sandbox>,
}

/// Flatpak application identity and its filesystem grants from `/.flatpak-info`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sandbox {
    pub app_id: String,
    pub filesystems: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Persistence {
    Writable,
    ReadOnly,
    /// Inside the Flatpak's private filesystem, which is discarded when the app exits.
    SandboxOnly,
}

impl Storage {
    pub(crate) fn detect() -> Self {
        let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"));
        let mut configs = Vec::new();
        if let Some(config) = std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
            configs.push(PathBuf::from(config));
        }
        configs.push(home.join(".config"));
        let user_dirs = configs
            .iter()
            .find_map(|dir| std::fs::read(dir.join("user-dirs.dirs")).ok())
            .map(|bytes| parse_user_dirs(&String::from_utf8_lossy(&bytes), &home))
            .unwrap_or_default();
        let sandbox = std::fs::read_to_string("/.flatpak-info")
            .ok()
            .and_then(|info| parse_flatpak_info(&info));
        Self {
            home,
            user_dirs,
            sandbox,
        }
    }

    #[cfg(test)]
    pub(crate) fn new(home: PathBuf, user_dirs: &str, flatpak_info: Option<&str>) -> Self {
        Self {
            user_dirs: parse_user_dirs(user_dirs, &home),
            home,
            sandbox: flatpak_info.and_then(parse_flatpak_info),
        }
    }

    fn configured_user_dir(&self, key: &str) -> Option<PathBuf> {
        self.user_dirs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, path)| path.clone())
    }

    pub(crate) fn pictures(&self) -> PathBuf {
        let pictures = self
            .configured_user_dir("PICTURES")
            .unwrap_or_else(|| self.home.join("Pictures"));
        if self.persistence(&pictures) != Persistence::Writable
            && let Some(sandbox) = &self.sandbox
        {
            return self.app_home(sandbox).join("data");
        }
        pictures
    }

    fn app_home(&self, sandbox: &Sandbox) -> PathBuf {
        self.home.join(".var/app").join(&sandbox.app_id)
    }

    /// The library and import folder in Pictures when available, or app data.
    pub(crate) fn library(&self) -> PathBuf {
        self.pictures().join("Photos")
    }

    /// The library root used before the library moved into Pictures.
    pub(crate) fn legacy_library(&self) -> PathBuf {
        self.home.join("Photos")
    }

    pub(crate) fn persistence(&self, path: &Path) -> Persistence {
        let Some(sandbox) = &self.sandbox else {
            return Persistence::Writable;
        };
        let path = normalized(path);
        if document_id(&path).is_some() || path.starts_with(self.app_home(sandbox)) {
            return Persistence::Writable;
        }
        let mut best: Option<(usize, bool)> = None;
        for grant in &sandbox.filesystems {
            let Some((root, writable)) = self.grant_root(grant) else {
                continue;
            };
            let depth = root.components().count();
            if path.starts_with(&root) && best.is_none_or(|(known, _)| depth >= known) {
                best = Some((depth, writable));
            }
        }
        match best {
            Some((_, true)) => Persistence::Writable,
            Some((_, false)) => Persistence::ReadOnly,
            None => Persistence::SandboxOnly,
        }
    }

    fn grant_root(&self, grant: &str) -> Option<(PathBuf, bool)> {
        if grant.starts_with('!') {
            return None;
        }
        let (name, mode) = grant.rsplit_once(':').unwrap_or((grant, "rw"));
        let writable = mode != "ro";
        let (base, rest) = name.split_once('/').unwrap_or((name, ""));
        let root = match base {
            "host" => PathBuf::from("/"),
            "home" | "~" => self.home.clone(),
            "" => PathBuf::from("/"),
            "xdg-desktop" => self.configured_user_dir("DESKTOP")?,
            "xdg-documents" => self.configured_user_dir("DOCUMENTS")?,
            "xdg-download" => self.configured_user_dir("DOWNLOAD")?,
            "xdg-music" => self.configured_user_dir("MUSIC")?,
            "xdg-pictures" => self.configured_user_dir("PICTURES")?,
            "xdg-public-share" => self.configured_user_dir("PUBLICSHARE")?,
            "xdg-templates" => self.configured_user_dir("TEMPLATES")?,
            "xdg-videos" => self.configured_user_dir("VIDEOS")?,
            "xdg-config" => self.home.join(".config"),
            "xdg-data" => self.home.join(".local/share"),
            "xdg-cache" => self.home.join(".cache"),
            _ => return None,
        };
        Some((normalized(&root.join(rest)), writable))
    }

    /// Whether the sandbox can list a folder's other media; a document-portal folder holds one file.
    pub(crate) fn can_browse(&self, folder: &Path) -> bool {
        document_id(folder).is_none() && self.persistence(folder) != Persistence::SandboxOnly
    }

    /// A short label for a folder below the home folder, such as `Pictures / Photos`.
    pub(crate) fn label(&self, path: &Path) -> String {
        path.strip_prefix(&self.home)
            .ok()
            .filter(|relative| !relative.as_os_str().is_empty())
            .map_or_else(
                || path.display().to_string(),
                |relative| {
                    relative
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(" / ")
                },
            )
    }
}

fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn parse_user_dirs(text: &str, home: &Path) -> Vec<(String, PathBuf)> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.trim().split_once('=')?;
            let key = key.strip_prefix("XDG_")?.strip_suffix("_DIR")?;
            let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
            let value = value.replace("\\\"", "\"").replace("\\\\", "\\");
            let path = if let Some(rest) = value.strip_prefix("$HOME") {
                home.join(rest.trim_start_matches('/'))
            } else if value.starts_with('/') {
                PathBuf::from(value)
            } else {
                return None;
            };
            // xdg-user-dirs disables a folder by pointing it at the home folder.
            (normalized(&path) != normalized(home)).then(|| (key.to_owned(), normalized(&path)))
        })
        .collect()
}

fn parse_flatpak_info(text: &str) -> Option<Sandbox> {
    let mut section = "";
    let mut app_id = None;
    let mut filesystems = Vec::new();
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (section, key.trim()) {
            ("Application", "name") => app_id = Some(value.trim().to_owned()),
            ("Context", "filesystems") => {
                filesystems = value
                    .split(';')
                    .map(str::trim)
                    .filter(|grant| !grant.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            _ => {}
        }
    }
    Some(Sandbox {
        app_id: app_id?,
        filesystems,
    })
}

/// The document-portal identifier of a path under `/run/flatpak/doc` or `/run/user/<uid>/doc`.
pub(crate) fn document_id(path: &Path) -> Option<String> {
    let parts: Vec<_> = path
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_str()?.to_owned()),
            _ => None,
        })
        .collect();
    let id = match parts.as_slice() {
        [run, flatpak, doc, id, ..] if run == "run" && flatpak == "flatpak" && doc == "doc" => id,
        [run, user, uid, doc, id, ..]
            if run == "run"
                && user == "user"
                && doc == "doc"
                && uid.bytes().all(|b| b.is_ascii_digit()) =>
        {
            id
        }
        _ => return None,
    };
    path.is_absolute().then(|| id.clone())
}

/// Asks the Documents portal for the host location of a document-portal file.
pub(crate) async fn host_path(path: PathBuf) -> Option<PathBuf> {
    let id = document_id(&path)?;
    let connection = zbus::connection::Builder::session()
        .ok()?
        .method_timeout(std::time::Duration::from_secs(3))
        .build()
        .await
        .ok()?;
    let reply = connection
        .call_method(
            Some("org.freedesktop.portal.Documents"),
            "/org/freedesktop/portal/documents",
            Some("org.freedesktop.portal.Documents"),
            "GetHostPaths",
            &(vec![id.as_str()],),
        )
        .await
        .ok()?;
    let paths: std::collections::HashMap<String, Vec<u8>> = reply.body().deserialize().ok()?;
    decode_host_path(paths.get(&id)?)
}

fn decode_host_path(bytes: &[u8]) -> Option<PathBuf> {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    let path = PathBuf::from(OsString::from_vec(bytes.to_vec()));
    path.is_absolute().then_some(path)
}

#[cfg(test)]
pub(crate) const DEFAULT_USER_DIRS: &str =
    "XDG_PICTURES_DIR=\"$HOME/Pictures\"\nXDG_VIDEOS_DIR=\"$HOME/Videos\"\n";

#[cfg(test)]
mod tests {
    use super::*;

    const USER_DIRS: &str = "# written by xdg-user-dirs-update\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_PICTURES_DIR=\"$HOME/Képek\"\nXDG_VIDEOS_DIR=\"/media/videos\"\nXDG_TEMPLATES_DIR=\"$HOME/\"\n";
    const FLATPAK_INFO: &str = "[Application]\nname=org.enzimos.Photos\nruntime=runtime/org.freedesktop.Platform/x86_64/25.08\n\n[Context]\nshared=network;ipc;\nfilesystems=xdg-pictures;xdg-videos:ro;xdg-run/enzui-activity:ro;\n";

    #[test]
    fn storage_library_defaults_to_localized_pictures_with_english_fallback() {
        let home = PathBuf::from("/home/qa");
        let storage = Storage::new(home.clone(), USER_DIRS, None);
        assert_eq!(storage.pictures(), home.join("Képek"));
        assert_eq!(storage.library(), home.join("Képek/Photos"));
        assert_eq!(
            storage.configured_user_dir("VIDEOS"),
            Some(PathBuf::from("/media/videos"))
        );
        assert_eq!(storage.configured_user_dir("TEMPLATES"), None);
        let bare = Storage::new(home.clone(), "", None);
        assert_eq!(bare.library(), home.join("Pictures/Photos"));
        assert_eq!(bare.legacy_library(), home.join("Photos"));
        assert_eq!(bare.label(&bare.library()), "Pictures / Photos");
        assert_eq!(bare.label(Path::new("/media/card")), "/media/card");
    }

    #[test]
    fn storage_flatpak_grants_decide_which_folders_survive_the_sandbox() {
        let home = PathBuf::from("/home/qa");
        let native = Storage::new(home.clone(), "", None);
        assert_eq!(
            native.persistence(&home.join("Photos")),
            Persistence::Writable
        );
        let flatpak = Storage::new(home.clone(), DEFAULT_USER_DIRS, Some(FLATPAK_INFO));
        assert_eq!(
            flatpak.sandbox.as_ref().map(|s| s.app_id.as_str()),
            Some("org.enzimos.Photos")
        );
        assert_eq!(
            flatpak.persistence(&flatpak.library()),
            Persistence::Writable
        );
        assert_eq!(
            flatpak.persistence(&home.join("Pictures/../Photos")),
            Persistence::SandboxOnly
        );
        assert_eq!(
            flatpak.persistence(&home.join("Photos/a.jpg")),
            Persistence::SandboxOnly
        );
        assert_eq!(
            flatpak.persistence(&home.join("Videos/Trip")),
            Persistence::ReadOnly
        );
        assert_eq!(
            flatpak.persistence(Path::new("/run/user/1000/enzui-activity")),
            Persistence::SandboxOnly
        );
        assert_eq!(
            flatpak.persistence(Path::new("/run/flatpak/doc/AbC123/photo.png")),
            Persistence::Writable
        );
        assert_eq!(
            flatpak.persistence(&home.join(".var/app/org.enzimos.Photos/data/x")),
            Persistence::Writable
        );
        let wide = Storage::new(
            home.clone(),
            "",
            Some("[Application]\nname=a.b\n[Context]\nfilesystems=home:ro;~/Photos;!host;\n"),
        );
        assert_eq!(
            wide.persistence(&home.join("Photos")),
            Persistence::Writable
        );
        assert_eq!(wide.persistence(&home.join("Notes")), Persistence::ReadOnly);
        assert_eq!(
            wide.persistence(Path::new("/media/card")),
            Persistence::SandboxOnly
        );
    }

    #[test]
    fn flatpak_without_an_xdg_pictures_grant_uses_persistent_app_data() {
        let home = PathBuf::from("/home/qa");
        let storage = Storage::new(home.clone(), "", Some(FLATPAK_INFO));
        assert_eq!(
            storage.persistence(&home.join("Pictures")),
            Persistence::SandboxOnly
        );
        assert_eq!(
            storage.library(),
            home.join(".var/app/org.enzimos.Photos/data/Photos")
        );
        assert_eq!(
            storage.persistence(&storage.library()),
            Persistence::Writable
        );
    }

    #[test]
    fn storage_document_portal_paths_resolve_ids_and_are_not_browsable() {
        assert_eq!(
            document_id(Path::new(
                "/run/flatpak/doc/dQhizsa1L65onpGu_eYpZg/photo1.jpg"
            )),
            Some("dQhizsa1L65onpGu_eYpZg".into())
        );
        assert_eq!(
            document_id(Path::new("/run/user/1000/doc/X1/photo1.jpg")),
            Some("X1".into())
        );
        assert_eq!(document_id(Path::new("/run/user/me/doc/X1/a.jpg")), None);
        assert_eq!(document_id(Path::new("/home/qa/doc/X1/a.jpg")), None);
        assert_eq!(
            decode_host_path(b"/home/qa/qa/photo1.jpg\0"),
            Some(PathBuf::from("/home/qa/qa/photo1.jpg"))
        );
        assert_eq!(decode_host_path(b"relative\0"), None);
        let home = PathBuf::from("/home/qa");
        let flatpak = Storage::new(home.clone(), DEFAULT_USER_DIRS, Some(FLATPAK_INFO));
        assert!(!flatpak.can_browse(Path::new("/run/flatpak/doc/X1")));
        assert!(!flatpak.can_browse(&home.join("qa")));
        assert!(flatpak.can_browse(&home.join("Pictures/Trip")));
        assert!(flatpak.can_browse(&home.join("Videos")));
        let native = Storage::new(home.clone(), "", None);
        assert!(native.can_browse(&home.join("qa")));
        assert!(!native.can_browse(Path::new("/run/user/1000/doc/X1")));
    }
}
