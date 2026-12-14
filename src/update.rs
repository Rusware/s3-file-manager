//! Looks for a newer release of the app on GitHub, fetches its installer and starts it.

use crate::s3::R;
use http_body_util::{BodyExt, Empty};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tokio::io::AsyncWriteExt;

/// Where the project lives; its releases are the only place an update ever comes from.
const REPO: &str = env!("CARGO_PKG_REPOSITORY");

/// A release newer than this build.
#[derive(Clone)]
pub struct Release {
    pub version: String,
    /// The installer for this system: where to fetch it, and its size in bytes. `None` when the release has none.
    pub installer: Option<(String, u64)>,
}

/// The page that describes the latest release.
pub fn page() -> String {
    format!("{REPO}/releases/latest")
}

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// GETs `url`, following redirects. Only ever over https: the connector refuses anything else.
async fn get(mut url: String) -> R<hyper::Response<hyper::body::Incoming>> {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let https = hyper_rustls::HttpsConnectorBuilder::new().with_provider_and_native_roots(provider).map_err(text)?;
    let client = hyper_util::client::legacy::Client::builder(hyper_util::rt::TokioExecutor::new())
        .build::<_, Empty<bytes::Bytes>>(https.https_only().enable_http1().build());
    for _ in 0..5 {
        let request = hyper::Request::get(&url).header("User-Agent", "s3-file-manager").body(Empty::new()).map_err(text)?;
        let response = client.request(request).await.map_err(|e| format!("could not reach {url}: {e}"))?;
        match response.headers().get(hyper::header::LOCATION).and_then(|to| to.to_str().ok()) {
            Some(to) if response.status().is_redirection() => url = to.to_owned(),
            _ if response.status().is_success() => return Ok(response),
            _ => return Err(format!("{url} answered {}", response.status())),
        }
    }
    Err("too many redirects".into())
}

/// Whether version `a` is later than `b`, by the numbers between the dots.
fn is_newer(a: &str, b: &str) -> bool {
    let numbers = |v: &str| v.split('.').map(|part| part.parse().unwrap_or(0)).collect::<Vec<u64>>();
    numbers(a) > numbers(b)
}

/// How the file name of this system's installer ends.
fn suffix() -> &'static str {
    if cfg!(windows) {
        // The .msi installs for everyone, under Program Files; the setup .exe for one user.
        let program_files = std::env::var_os("ProgramFiles");
        let for_everyone = std::env::current_exe().is_ok_and(|exe| program_files.is_some_and(|dir| exe.starts_with(dir)));
        if for_everyone { ".msi" } else { "-setup.exe" }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") { "_aarch64.dmg" } else { "_x64.dmg" }
    } else if std::env::var_os("APPIMAGE").is_some() {
        ".AppImage"
    } else {
        ".deb"
    }
}

/// The installer among a release's `assets` whose name ends in `suffix`, as (address, size).
fn installer(assets: &serde_json::Value, suffix: &str) -> Option<(String, u64)> {
    assets.as_array()?.iter().find_map(|asset| {
        let (name, url) = (asset["name"].as_str()?, asset["browser_download_url"].as_str()?);
        // Only this project's own release files are ever fetched and run.
        let ours = url.strip_prefix(REPO).is_some_and(|rest| rest.starts_with("/releases/download/"));
        (name.ends_with(suffix) && ours).then(|| (url.to_owned(), asset["size"].as_u64().unwrap_or(0)))
    })
}

/// The latest release, when it is newer than this build.
pub async fn newer() -> R<Option<Release>> {
    let api = format!("{}/releases/latest", REPO.replace("https://github.com/", "https://api.github.com/repos/"));
    let body = get(api).await?.into_body().collect().await.map_err(text)?.to_bytes();
    let latest: serde_json::Value = serde_json::from_slice(&body).map_err(text)?;
    let version = latest["tag_name"].as_str().unwrap_or_default().trim_start_matches('v').to_owned();
    let found = is_newer(&version, env!("CARGO_PKG_VERSION"));
    Ok(found.then(|| Release { version, installer: installer(&latest["assets"], suffix()) }))
}

/// Fetches an installer of `size` bytes from `url`, counting the bytes into `done`.
// ponytail: trusts https and GitHub for what it gets; check a signature here once the installers are signed.
pub async fn download(url: &str, size: u64, done: &AtomicU64) -> R<PathBuf> {
    // A folder of our own with a random name: nobody else can swap the file the installer is then run from.
    let dir = tempfile::Builder::new().prefix("s3-file-manager-update-").tempdir().map_err(text)?.keep();
    let name = Path::new(url.rsplit('/').next().unwrap_or_default()).file_name().ok_or("the update has no file name")?;
    let path = dir.join(name);
    let mut body = get(url.to_owned()).await?.into_body();
    let mut file = tokio::fs::File::create(&path).await.map_err(text)?;
    while let Some(frame) = body.frame().await {
        if let Some(chunk) = frame.map_err(text)?.data_ref() {
            file.write_all(chunk).await.map_err(text)?;
            done.fetch_add(chunk.len() as u64, Relaxed);
        }
    }
    file.flush().await.map_err(text)?;
    if done.load(Relaxed) != size {
        return Err("the download is not the size the release says it is".into());
    }
    Ok(path)
}

/// Starts the downloaded installer. The app should close straight after, so its files can be replaced.
/// On Windows, and for an AppImage, the new version then starts by itself.
pub fn install(path: &Path) -> R<()> {
    #[cfg(windows)]
    let started = if path.extension().is_some_and(|e| e == "msi") {
        // By its full path: a program of the same name in the wrong folder must not run instead.
        let msiexec = PathBuf::from(std::env::var_os("SystemRoot").ok_or("no SystemRoot")?).join("System32").join("msiexec.exe");
        Command::new(msiexec).arg("/i").arg(path).arg("/passive").spawn()
    } else {
        // /P shows only a progress bar, /R starts the app again afterwards, /NS leaves the shortcuts as they are.
        Command::new(path).args(["/P", "/R", "/NS"]).spawn()
    };
    #[cfg(target_os = "macos")]
    let started = Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let started = match std::env::var_os("APPIMAGE").map(PathBuf::from) {
        // An AppImage is the whole app in one file: put the new one where the old one is, and start it.
        Some(running) if path.extension().is_some_and(|e| e == "AppImage") => {
            use std::os::unix::fs::PermissionsExt;
            // Written beside it and renamed over it: the file that is running must not change under it.
            let staged = running.with_extension("update");
            std::fs::copy(path, &staged)
                .and_then(|_| std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)))
                .and_then(|()| std::fs::rename(&staged, &running))
                .and_then(|()| Command::new(&running).spawn())
        }
        _ => Command::new("xdg-open").arg(path).spawn(),
    };
    started.map(drop).map_err(|e| format!("could not start {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_versions_are_newer() {
        assert!(is_newer("0.3.0", "0.2.0"));
        assert!(is_newer("0.10.0", "0.9.5"), "numbers, not text");
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("0.2.0", "0.2.0"));
        assert!(!is_newer("0.1.9", "0.2.0"));
        assert!(!is_newer("", "0.2.0"), "a release without a version is not an update");
    }

    #[test]
    fn only_our_own_installer_for_this_system_is_picked() {
        let asset = |name: &str, url: &str| serde_json::json!({ "name": name, "browser_download_url": url, "size": 7 });
        let ours = format!("{REPO}/releases/download/v9.0.0");
        let assets = serde_json::json!([
            asset("app_9.0.0_x64-setup.exe", "https://example.com/app_9.0.0_x64-setup.exe"),
            asset("app_9.0.0_amd64.deb", &format!("{ours}/app_9.0.0_amd64.deb")),
            asset("app_9.0.0_x64-setup.exe", &format!("{ours}/app_9.0.0_x64-setup.exe")),
        ]);
        assert_eq!(installer(&assets, "-setup.exe"), Some((format!("{ours}/app_9.0.0_x64-setup.exe"), 7)));
        assert_eq!(installer(&assets, ".dmg"), None);
        assert_eq!(installer(&serde_json::Value::Null, ".deb"), None);
    }

    /// Asks GitHub for the project's real latest release and fetches its installer for this system.
    /// `cargo test -- --ignored latest_release`
    #[test]
    #[ignore]
    fn latest_release_can_be_found_and_fetched() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let api = format!("{}/releases/latest", REPO.replace("https://github.com/", "https://api.github.com/repos/"));
            let body = get(api).await.unwrap().into_body().collect().await.unwrap().to_bytes();
            let latest: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert!(latest["tag_name"].as_str().unwrap().starts_with('v'));
            let (url, size) = installer(&latest["assets"], suffix()).expect("an installer for this system");
            let done = AtomicU64::new(0);
            let path = download(&url, size, &done).await.unwrap();
            assert_eq!(std::fs::metadata(&path).unwrap().len(), size);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        });
    }
}
