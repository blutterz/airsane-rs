//! Serving the built front end out of a directory.
//!
//! The files are `ui/dist` from `scripts/ui.sh`, installed somewhere the daemon
//! reads but never writes. They stay on disk on purpose: they are upstream's built
//! front end, and keeping them out of the executable is what lets the cross build
//! stay a single `cargo` command with no node step anywhere near the box — see
//! `ui/UPSTREAM.md`.
//!
//! Nothing is generated here and nothing is looked up in a table of routes: the
//! directory *is* the routing, which is what makes an install self-describing. A
//! path that is not a file in it is a 404 rather than a fallback page, because this
//! app routes on the hash and a URL with a real path that does not exist is a
//! mistake worth showing. Read from the front end rather than assumed: `ui/src/main.js`
//! builds its router with `createWebHashHistory` over routes declared as `/settings`
//! and `/about`, and `Navigation.vue` moves between them with `$router.push`, so the
//! address bar reads `/#/settings`. No navigation the page can make asks the server
//! for `/settings`, which is why there is nothing here to fall back to.

use std::path::{Path, PathBuf};

use crate::http::Response;

pub struct Client {
    dir: PathBuf,
}

impl Client {
    pub fn new(dir: impl Into<PathBuf>) -> Client {
        Client { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file `path` names inside the directory, or `None` when it names nothing —
    /// including the case where it tries to leave.
    pub fn get(&self, path: &str) -> Option<Response> {
        let relative = self.resolve(path)?;
        let full = self.dir.join(&relative);
        // Not `metadata`: a symlink in an installed tree would otherwise be a way to
        // read whatever the file it points at can be read as, under our own port.
        let meta = std::fs::symlink_metadata(&full).ok()?;
        if !meta.is_file() {
            return None;
        }
        let bytes = std::fs::read(&full).ok()?;
        let hashed = matches!(
            relative.file_name().and_then(|n| n.to_str()),
            Some(name) if name.contains('-') && name.contains('.')
        );
        let mut response = Response::ok(content_type(&relative), bytes);
        response = response.with_header(
            "Cache-Control",
            if relative == Path::new("index.html") || !hashed {
                "no-store"
            } else {
                // Vite puts the content hash in the name, so a byte with a different
                // name is a different file and an old one can never be wanted again.
                "public, max-age=31536000, immutable"
            },
        );
        Some(response)
    }

    /// `/` is the app. Everything else the front end asks for is under it.
    pub fn index(&self) -> Option<Response> {
        self.get("index.html")
    }

    fn resolve(&self, path: &str) -> Option<PathBuf> {
        // One slash, not all of them: `//secret` is not `/secret`, and the empty
        // segment that follows is the reason it is refused below.
        let path = path.strip_prefix('/').unwrap_or(path);
        if path.is_empty() {
            return Some(PathBuf::from("index.html"));
        }
        let mut out = PathBuf::new();
        for segment in path.split('/') {
            // Empty segments, `.` and `..` are refused rather than normalised: a
            // browser that sends one is either broken or reaching for `/etc`.
            if segment.is_empty() || segment == "." || segment == ".." || segment.contains('\\') {
                return None;
            }
            out.push(segment);
        }
        Some(out)
    }
}

pub(crate) fn content_type(relative: &Path) -> &'static str {
    match relative.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("svg") => "image/svg+xml",
        Some("zip") => "application/zip",
        Some("ico") => "image/vnd.microsoft.icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of the shape `ui/dist` has, written where the OS will let us.
    fn tree() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "airsand-client-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), b"<div id=app></div>").unwrap();
        std::fs::write(dir.join("assets/index-CYvHSrdl.css"), b"body{}").unwrap();
        std::fs::write(dir.join("secret"), b"not for browsers").unwrap();
        dir
    }

    #[test]
    fn a_root_path_answers_with_the_app_and_is_not_cacheable() {
        let dir = tree();
        let client = Client::new(&dir);
        let mut response = client.get("/").unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("text/html; charset=utf-8"));
        let body = String::from_utf8(response.drain().unwrap()).unwrap();
        assert_eq!(body, "<div id=app></div>");
        let response = Client::new(&dir).index().unwrap();
        assert!(response
            .extra
            .iter()
            // `with_header` stores the name lowercased, which is what goes on the wire.
            .any(|(n, v)| n == "cache-control" && v == "no-store"));
    }

    #[test]
    fn a_hashed_asset_is_immutable() {
        let dir = tree();
        let response = Client::new(&dir)
            .get("/assets/index-CYvHSrdl.css")
            .unwrap();
        assert_eq!(response.status, 200);
        assert!(response
            .extra
            .iter()
            .any(|(n, v)| n == "cache-control" && v.contains("immutable")));
    }

    #[test]
    fn a_path_cannot_climb_out_of_the_directory() {
        let dir = tree();
        let client = Client::new(&dir);
        assert!(client.get("/../secret").is_none());
        assert!(client.get("/./secret").is_none());
        assert!(client.get("/assets/../../secret").is_none());
        assert!(client.get("//secret").is_none());
        assert!(client.get("/secret\\..\\..\\x").is_none());
        // The file is really there, which is what makes the five assertions above
        // about the path rather than about a directory that has nothing in it.
        assert!(client.get("/secret").is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_file_is_not_an_error_page_from_the_api() {
        let dir = tree();
        assert!(Client::new(&dir).get("/nope.js").is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The front end routes on the hash (`createWebHashHistory`), so a real path it
    /// never asks for stays a 404 rather than quietly answering with the app shell.
    #[test]
    fn a_deep_link_is_not_the_app() {
        let dir = tree();
        for path in ["/settings", "/files", "/about", "/settings/locale=zh-CN"] {
            assert!(
                Client::new(&dir).get(path).is_none(),
                "{path} is not a file the bundle was built with"
            );
        }
        // The same destination the top bar actually sends a browser to.
        assert!(Client::new(&dir).get("/").is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_symlink_is_not_served() {
        let dir = tree();
        let outside = std::env::temp_dir().join(format!("airsand-outside-{}", std::process::id()));
        std::fs::write(&outside, b"elsewhere").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dir.join("link.js")).unwrap();
        #[cfg(windows)]
        let _ = std::os::windows::fs::symlink_file(&outside, dir.join("link.js"));
        let got = Client::new(&dir).get("/link.js");
        #[cfg(unix)]
        assert!(got.is_none(), "a symlink in the install must not open a read outside it");
        #[cfg(windows)]
        let _ = got;
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_file(&outside).unwrap();
    }
}
