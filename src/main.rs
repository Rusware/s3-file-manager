#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod dialogs;
mod drive;
mod import;
mod panes;
mod preview;
mod s3;
mod theme;
mod tree;
mod update;

use eframe::egui;
use egui::{Color32, Margin, RichText, Stroke};
use s3::{Account, Auth, Edit, Entry, Progress, R, S3, State, Upload, Version};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use theme::{Dates, bold, pal};
use tokio::sync::Semaphore;

/// Service name for secrets in the OS credential store. Still the app's first name: renaming it would orphan every stored key.
const KEYRING: &str = "s3pane";
/// The most transfers (and delete requests) that Settings lets run at once.
const MAX_PARALLEL: usize = 32;
/// A batch of transfers that takes longer than this (seconds) ends with a Windows notification.
const NOTIFY_AFTER: f64 = 10.0;

/// Results sent from background tasks to the UI thread.
enum Msg {
    Connected(u64, Arc<S3>),
    Buckets(u64, R<Vec<String>>),
    /// A page of a listing; `error` is set (and the listing over) when it failed.
    Page {
        generation: u64,
        entries: Vec<Entry>,
        done: bool,
        error: Option<String>,
    },
    Jobs(Vec<Job>),
    Props(R<Vec<(String, String)>>),
    /// The SSO approval page and the code it shows.
    OpenUrl(String, String),
    /// How an SSO sign-in ended: with the start URL and its access token, or not.
    SsoToken(R<(String, String)>),
    Log(String),
    /// Log the text, then reload the folders / the bucket list.
    Refresh(String),
    RefreshBuckets(String),
    Versions(String, String, R<Vec<Version>>),
    /// A link for the Share dialog, and a note to show with it.
    Share(R<(String, String)>),
    BucketDetails(String, R<Vec<(String, String)>>),
    Uploads(String, R<Vec<Upload>>),
    /// The current settings of an object, for the Edit dialog.
    EditLoaded(String, R<Edit>),
    Preview(u64, R<preview::Loaded>),
    /// A bucket folder now served and mounted: bucket, folder, the server, and where the system put it.
    Drive(R<(String, String, drive::Server, String)>),
    /// A page of the folders inside a tree node; `append` for a "Show more" page.
    Tree {
        generation: u64,
        key: (String, String),
        result: R<(Vec<String>, Option<String>)>,
        append: bool,
    },
    /// What looking for a newer release found; `true` when the user asked, so the answer is always said.
    Update(R<Option<update::Release>>, bool),
    /// The downloaded installer of the update, ready to start.
    Updated(R<PathBuf>),
}

/// One transfer or server-side copy, run in the background with its own progress.
#[derive(Clone)]
enum Job {
    Up {
        bucket: String,
        key: String,
        path: PathBuf,
    },
    Down {
        bucket: String,
        key: String,
        version: Option<String>,
        dest: PathBuf,
    },
    /// Copies `from` (or one `version` of it) to `to`, applying `edit`; a move also deletes the source.
    /// Copying onto itself replaces the object; otherwise an existing object at `to` is never replaced.
    Copy {
        from: (String, String),
        version: Option<String>,
        to: (String, String),
        edit: Option<Arc<Edit>>,
        remove_source: bool,
    },
}

impl Job {
    fn label(&self) -> String {
        match self {
            Job::Up { bucket, key, .. } => format!("Upload  {bucket}/{key}"),
            Job::Down { bucket, key, version: None, .. } => format!("Download  {bucket}/{key}"),
            Job::Down { bucket, key, .. } => format!("Download older version  {bucket}/{key}"),
            Job::Copy { from, to, version: Some(_), .. } if from == to => format!("Restore older version  {}/{}", to.0, to.1),
            Job::Copy { from, to, .. } if from == to => format!("Update  {}/{}", to.0, to.1),
            Job::Copy { from, to, remove_source, .. } => {
                let verb = if *remove_source { "Move" } else { "Copy" };
                format!("{verb}  {}/{}  →  {}/{}", from.0, from.1, to.0, to.1)
            }
        }
    }

    /// Whether finishing this job changes what a folder listing shows.
    fn changes_listing(&self) -> bool {
        !matches!(self, Job::Down { .. })
    }
}

struct Task {
    job: Job,
    label: String,
    progress: Arc<Progress>,
    /// Bytes per second, smoothed.
    rate: f64,
    /// Bytes done at the last rate sample, and when (seconds of app time).
    sample: (u64, f64),
}

/// What the user asked for; applied after the frame is drawn. Every command palette entry is one of these.
#[derive(Clone)]
enum Act {
    Connect,
    SwitchAccount(usize),
    ManageAccounts,
    SsoLogin,
    Open(String, String),
    OpenInTab(String, String),
    Back,
    Forward,
    Up,
    Refresh,
    /// Type an address (s3://bucket/folder/) into the path row.
    Address,
    NewTab,
    CloseTab(usize),
    UploadFiles,
    UploadFolder,
    Upload(Vec<PathBuf>),
    Download,
    NewFolder,
    NewBucket,
    Delete,
    DeleteBucket(String),
    /// Puts the selection on the clipboard; `true` to move it on paste.
    Clip(bool),
    Paste,
    Rename,
    Edit,
    Restore,
    Versions,
    Share,
    CopyUri,
    /// Properties of the selected file, or the size of the selected folders (or of the current folder).
    Props,
    /// Total size of a bucket (or a folder in it).
    Size(String, String),
    BucketDetails(String),
    Uploads(String),
    Preview,
    ToggleTheme,
    Show(Tab),
    Palette,
    ReloadBuckets,
    /// Shows a bucket folder as a drive in Explorer, Finder or Files.
    MapDrive(String, String),
    OpenDrive(usize),
    Unmap(usize),
    /// Lets Windows' WebDAV client open files over 50 MB (asks for administrator approval).
    AllowLargeFiles,
    /// Looks for a newer release now.
    CheckUpdates,
    /// Offers to install the newer release that was found.
    Update,
}

/// The modal open over the window, if any.
enum Dialog {
    None,
    /// `idx == accounts.len()` means a new account.
    Accounts {
        idx: usize,
        form: Account,
        secret: String,
        error: String,
    },
    NewFolder(String),
    NewBucket(String),
    Rename {
        entry: Entry,
        name: String,
    },
    DeleteObjects(Vec<Entry>),
    DeleteBucket(String),
    DeleteVersion {
        bucket: String,
        key: String,
        version: Version,
    },
    Edit(dialogs::EditForm),
    Restore {
        bucket: String,
        keys: Vec<String>,
        days: u32,
        tier: usize,
    },
    Share(dialogs::ShareForm),
    BucketDetails {
        name: String,
        rows: Option<R<Vec<(String, String)>>>,
    },
    Uploads {
        bucket: String,
        list: Option<R<Vec<Upload>>>,
        confirm_all: bool,
    },
    Palette {
        query: String,
        chosen: usize,
    },
    /// Asks before downloading and installing this release.
    Update(update::Release),
    /// The code to check against the SSO approval page, and that page, while a sign-in waits for approval.
    Sso {
        url: String,
        code: String,
    },
}

/// The tabs of the bottom panel.
#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Tasks,
    Properties,
    Versions,
    Log,
}

/// One open folder: a tab in the object pane.
struct Pane {
    bucket: String,
    prefix: String,
    entries: Vec<Entry>,
    loading: bool,
    /// Why the folder could not be listed.
    error: Option<String>,
    /// The listing generation this pane is waiting for; bumped on every navigation so stale pages are ignored.
    live: Arc<AtomicU64>,
    selected: BTreeSet<String>,
    /// The row shift-click and the arrow keys extend from, as an index into the visible rows.
    anchor: Option<usize>,
    filter: String,
    /// Column, and ascending.
    sort: (usize, bool),
    back: Vec<(String, String)>,
    forward: Vec<(String, String)>,
    /// The address being typed, while the path row is a text field.
    address: Option<String>,
    /// Scroll the table so this visible row shows.
    scroll_to: Option<usize>,
}

impl Pane {
    fn new(bucket: String, prefix: String) -> Self {
        Pane {
            bucket,
            prefix,
            entries: Vec::new(),
            loading: false,
            error: None,
            live: Arc::default(),
            selected: BTreeSet::new(),
            anchor: None,
            filter: String::new(),
            sort: (0, true),
            back: Vec::new(),
            forward: Vec::new(),
            address: None,
            scroll_to: None,
        }
    }

    fn title(&self) -> &str {
        match self.prefix.trim_end_matches('/').rsplit('/').next() {
            Some(folder) if !folder.is_empty() => folder,
            _ if self.bucket.is_empty() => "New tab",
            _ => &self.bucket,
        }
    }

    // ponytail: re-sorts everything per page; fine to ~1M objects, switch to a merge if listings get bigger.
    fn sort_entries(&mut self) {
        let (col, ascending) = self.sort;
        self.anchor = None;
        self.entries.sort_by(|a, b| {
            let order = match col {
                1 => a.size.cmp(&b.size),
                2 => a.modified.cmp(&b.modified),
                3 => a.class.cmp(&b.class),
                _ => std::cmp::Ordering::Equal,
            }
            .then_with(|| a.key.cmp(&b.key));
            // Folders always come first.
            b.is_dir.cmp(&a.is_dir).then(if ascending { order } else { order.reverse() })
        });
    }

    fn picked(&self) -> Vec<Entry> {
        self.entries.iter().filter(|e| self.selected.contains(&e.key)).cloned().collect()
    }

    /// The one selected file, if exactly one thing is selected and it is a file.
    fn picked_file(&self) -> Option<Entry> {
        match self.picked().as_slice() {
            [one] if !one.is_dir => Some(one.clone()),
            _ => None,
        }
    }
}

/// Files cut or copied, waiting to be pasted.
struct Clip {
    /// The connection they belong to: a paste goes through the same account.
    conn: u64,
    bucket: String,
    entries: Vec<Entry>,
    cut: bool,
    /// What went onto the system clipboard, so a paste of something else is not mistaken for these files.
    text: String,
}

/// The versions of one object, shown in the bottom panel.
struct VersionsView {
    bucket: String,
    key: String,
    list: Option<R<Vec<Version>>>,
}

/// A bucket folder mapped as a drive. Its server stops when this is dropped.
struct Mapped {
    bucket: String,
    folder: String,
    /// Where the system mounted it: `Z:`, `/Volumes/name`, or a `dav://` location.
    place: String,
    server: drive::Server,
}

/// Remembered between runs. Window size, column widths and the theme are kept by eframe itself.
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    /// Size, Modified and Storage class columns shown.
    columns: [bool; 3],
    dates: Dates,
    /// How many transfers, and how many delete requests of a large delete, run at once.
    parallel: usize,
    /// Whether a tab's filter stays when its folder changes.
    keep_filter: bool,
    /// Whether to ask GitHub at startup if a newer version is out.
    check_updates: bool,
    /// The account last connected to: the one the next start offers.
    account: String,
    /// The folders expanded in the sidebar tree, per account name.
    expanded: HashMap<String, BTreeSet<(String, String)>>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            columns: [true; 3],
            dates: Dates::default(),
            parallel: 4,
            keep_filter: false,
            check_updates: true,
            account: String::new(),
            expanded: HashMap::new(),
        }
    }
}

/// Caps how many transfers run at once. The cap can change while transfers are queued or running.
struct Slots {
    free: Semaphore,
    /// Slots still to take away: a lowered cap cannot stop a transfer under way, so its slot goes when it finishes.
    owed: AtomicUsize,
}

impl Slots {
    fn new(cap: usize) -> Self {
        Slots { free: Semaphore::new(cap), owed: AtomicUsize::new(0) }
    }

    /// Changes the cap from `old` to `cap`.
    fn resize(&self, old: usize, cap: usize) {
        if cap >= old {
            // Slots still owed from an earlier lowering are let off first; only the rest are new.
            let grow = cap - old;
            let owed = self.owed.update(Relaxed, Relaxed, |owed| owed.saturating_sub(grow));
            self.free.add_permits(grow - owed.min(grow));
        } else {
            let shrink = old - cap;
            self.owed.fetch_add(shrink - self.free.forget_permits(shrink), Relaxed);
        }
    }

    /// Runs `work` once a slot is free.
    async fn run<T>(&self, work: impl Future<Output = T>) -> T {
        let slot = self.free.acquire().await;
        let out = work.await;
        if let Ok(slot) = slot
            && self.owed.try_update(Relaxed, Relaxed, |owed| owed.checked_sub(1)).is_ok()
        {
            slot.forget();
        }
        out
    }
}

#[derive(Clone)]
struct Link {
    tx: Sender<Msg>,
    ctx: egui::Context,
}

impl Link {
    fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
        self.ctx.request_repaint();
    }
}

struct App {
    rt: tokio::runtime::Runtime,
    link: Link,
    rx: Receiver<Msg>,
    slots: Arc<Slots>,

    accounts: Vec<Account>,
    current: usize,
    s3: Option<Arc<S3>>,
    conn_gen: u64,
    /// SSO access tokens by start URL, for this run of the app.
    sso_tokens: HashMap<String, String>,
    /// Whether this connection has already signed in again by itself: once is enough, twice is a loop.
    sso_asked: bool,
    /// The sidebar tree of buckets and folders.
    tree: tree::Tree,
    /// The folder the tree last expanded itself to, so it only does so when that changes.
    revealed: (String, String),

    buckets: Vec<String>,
    /// Filters the bucket list; Enter opens it as a bucket name.
    bucket_filter: String,
    panes: Vec<Pane>,
    active: usize,
    /// Source of listing generations, unique across tabs.
    next_gen: u64,
    /// Open tabs per account name, and which one was in front, for switching back to an account in this run.
    tabs: HashMap<String, (Vec<(String, String)>, usize)>,
    /// Tabs to reopen once connected.
    reopen: Option<(Vec<(String, String)>, usize)>,
    /// Bucket folders mapped as drives.
    drives: Vec<Mapped>,
    /// A newer release, once one is found.
    update: Option<update::Release>,
    /// Bytes of the update fetched so far, while it downloads.
    updating: Option<Arc<AtomicU64>>,
    clip: Option<Clip>,

    tasks: Vec<Task>,
    /// When the running batch of transfers started, and whether it changes any listing.
    batch: Option<(f64, bool)>,
    log: Vec<String>,
    props: Option<R<Vec<(String, String)>>>,
    props_busy: bool,
    versions: Option<VersionsView>,
    preview: Option<preview::Preview>,
    preview_gen: u64,
    tab: Tab,
    /// Whether the bottom panel shows more than its tab strip.
    drawer: bool,
    /// Log length when the toast last popped up, and when that was.
    toast: (usize, f64),
    dialog: Dialog,
    settings: Settings,
    /// Seconds since 1970, for relative dates.
    now: i64,
}

/// Set S3FM_HOME to keep the accounts and the remembered window state somewhere else, e.g. for a portable copy.
fn home() -> Option<PathBuf> {
    std::env::var_os("S3FM_HOME").map(PathBuf::from)
}

// The folder keeps the app's first name too, so existing accounts are still found.
fn accounts_path() -> PathBuf {
    home().unwrap_or_else(|| dirs::config_dir().unwrap_or_default().join("s3pane")).join("accounts.json")
}

fn load_accounts() -> Vec<Account> {
    std::fs::read(accounts_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        // First run: one account that uses the machine's existing AWS configuration.
        .unwrap_or_else(|| vec![Account { name: "AWS default".into(), ..Default::default() }])
}

fn parent(prefix: &str) -> String {
    let trimmed = prefix.trim_end_matches('/');
    trimmed.rfind('/').map(|i| trimmed[..=i].to_owned()).unwrap_or_default()
}

/// `key` moved from under `from` to under `to`: `moved("a/b/c.txt", "a/", "x/")` is `x/b/c.txt`.
fn moved(key: &str, from: &str, to: &str) -> String {
    format!("{to}{}", key.strip_prefix(from).unwrap_or(key))
}

/// Reads an address like `s3://bucket/folder/` or `bucket/folder/file.txt`.
/// Returns the bucket, the folder to open, and the name to select in it (for an address that ends in a name).
fn parse_address(text: &str) -> Option<(String, String, Option<String>)> {
    let text = text.trim();
    let path = text.strip_prefix("s3://").or_else(|| text.strip_prefix("S3://")).unwrap_or(text).trim_start_matches('/');
    let (bucket, rest) = path.split_once('/').unwrap_or((path, ""));
    if bucket.is_empty() {
        return None;
    }
    if rest.is_empty() || rest.ends_with('/') {
        return Some((bucket.to_owned(), rest.to_owned(), None));
    }
    // A last part without a slash may be a file or a folder: open its parent and select it.
    let folder = parent(rest);
    Some((bucket.to_owned(), folder.clone(), Some(rest.to_owned())))
}

// ponytail: walks on the UI thread and skips symlinks; move to a task if huge folders stall the window.
fn walk(path: &Path, base: &Path, out: &mut Vec<(PathBuf, String)>) {
    let Ok(meta) = path.symlink_metadata() else { return };
    if meta.is_dir() {
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            walk(&entry.path(), base, out);
        }
    } else if meta.is_file() {
        if let Ok(rel) = path.strip_prefix(base) {
            let parts: Vec<_> = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect();
            out.push((path.to_owned(), parts.join("/")));
        }
    }
}

/// A Windows notification, for when the window is not being looked at.
// ponytail: shows under Windows PowerShell's name, since the app is not installed with an app ID of its own.
fn notify(title: &str, text: &str) {
    #[cfg(windows)]
    {
        let (title, text) = (title.to_owned(), text.to_owned());
        std::thread::spawn(move || {
            use tauri_winrt_notification::Toast;
            let _ = Toast::new(Toast::POWERSHELL_APP_ID).title(&title).text1(&text).show();
        });
    }
    #[cfg(not(windows))]
    let _ = (title, text);
}

/// "1 file", "3 files".
fn count(n: usize, what: &str) -> String {
    if n == 1 { format!("1 {what}") } else { format!("{n} {what}s") }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

impl App {
    fn new(cc: &eframe::CreationContext, rt: tokio::runtime::Runtime) -> Self {
        let (tx, rx) = channel();
        let mut settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, "settings")).unwrap_or_default();
        // A saved 0 would leave every transfer waiting for ever.
        settings.parallel = settings.parallel.clamp(1, MAX_PARALLEL);
        let mut app = App {
            rt,
            link: Link { tx, ctx: cc.egui_ctx.clone() },
            rx,
            slots: Arc::new(Slots::new(settings.parallel)),
            accounts: load_accounts(),
            current: 0,
            s3: None,
            conn_gen: 0,
            sso_tokens: HashMap::new(),
            sso_asked: false,
            tree: tree::Tree::default(),
            revealed: Default::default(),
            buckets: Vec::new(),
            bucket_filter: String::new(),
            panes: vec![Pane::new(String::new(), String::new())],
            active: 0,
            next_gen: 0,
            tabs: HashMap::new(),
            reopen: None,
            drives: Vec::new(),
            update: None,
            updating: None,
            clip: None,
            tasks: Vec::new(),
            batch: None,
            log: Vec::new(),
            props: None,
            props_busy: false,
            versions: None,
            preview: None,
            preview_gen: 0,
            tab: Tab::Tasks,
            drawer: false,
            toast: (0, 0.0),
            dialog: Dialog::None,
            settings,
            now: unix_now(),
        };
        // Nothing is connected until asked: the account used last is only the one on offer.
        app.current = app.accounts.iter().position(|a| a.name == app.settings.account).unwrap_or(0);
        if app.settings.check_updates {
            app.check_updates(false);
        }
        app
    }

    /// Runs `fut` in the background; its result (or a logged error) comes back as a `Msg`.
    fn op<T: Send + 'static>(
        &self,
        what: &'static str,
        fut: impl Future<Output = R<T>> + Send + 'static,
        ok: impl FnOnce(T) -> Msg + Send + 'static,
    ) {
        let link = self.link.clone();
        self.rt.spawn(async move {
            link.send(match fut.await {
                Ok(value) => ok(value),
                Err(e) => Msg::Log(format!("{what} failed: {e}")),
            });
        });
    }

    /// Like `op`, but the result goes to `done` whether it worked or not.
    fn op_any<T: Send + 'static>(&self, fut: impl Future<Output = R<T>> + Send + 'static, done: impl FnOnce(R<T>) -> Msg + Send + 'static) {
        let link = self.link.clone();
        self.rt.spawn(async move { link.send(done(fut.await)) });
    }

    fn pane(&self) -> &Pane {
        &self.panes[self.active]
    }

    fn pane_mut(&mut self) -> &mut Pane {
        &mut self.panes[self.active]
    }

    /// Opens the bottom panel on `tab`.
    fn show(&mut self, tab: Tab) {
        self.tab = tab;
        self.drawer = true;
    }

    fn save_accounts(&mut self) {
        let path = accounts_path();
        let result = std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))
            .and_then(|()| std::fs::write(&path, serde_json::to_vec_pretty(&self.accounts).unwrap_or_default()));
        if let Err(e) = result {
            self.log.push(format!("Could not save accounts to {}: {e}", path.display()));
        }
    }

    /// Notes the open tabs against the current account, for the next run or the next switch back.
    fn remember_tabs(&mut self) {
        let Some(account) = self.accounts.get(self.current) else { return };
        let tabs: Vec<_> = self.panes.iter().filter(|p| !p.bucket.is_empty()).map(|p| (p.bucket.clone(), p.prefix.clone())).collect();
        if !tabs.is_empty() || self.s3.is_some() {
            self.tabs.insert(account.name.clone(), (tabs, self.active));
        }
    }

    fn import(&mut self, path: &Path) {
        let items = match std::fs::read_to_string(path) {
            Ok(text) => import::parse(&text),
            Err(e) => return self.log.push(format!("Could not read {}: {e}", path.display())),
        };
        let count = items.len();
        let need_keys = items.iter().filter(|i| i.account.auth == Auth::Keys && i.secret.is_none()).count();
        for item in items {
            if let Some(secret) = &item.secret {
                let stored = keyring::Entry::new(KEYRING, &item.account.access_key).and_then(|e| e.set_password(secret));
                if let Err(e) = stored {
                    self.log.push(format!("Could not store the secret key for {:?}: {e}", item.account.name));
                }
            }
            self.log.extend(import::merge(&mut self.accounts, item.account));
        }
        self.save_accounts();
        self.log.push(format!("Imported {} from {}, {need_keys} still need their keys", crate::count(count, "account"), path.display()));
        if need_keys > 0 {
            self.log.push(
                "Keys in an Accounts File are encrypted by the app that wrote it. Enter them under Accounts, \
                 or also import that app's AWS Credentials File export: accounts with the same name are merged."
                    .into(),
            );
        }
        self.show(Tab::Log);
    }

    fn connect(&mut self) {
        self.conn_gen += 1;
        self.s3 = None;
        self.buckets.clear();
        for pane in &self.panes {
            pane.live.fetch_add(1, Relaxed);
        }
        self.panes = vec![Pane::new(String::new(), String::new())];
        self.active = 0;
        self.versions = None;
        self.close_preview();
        let Some(acct) = self.accounts.get(self.current).cloned() else { return };
        self.reopen = self.tabs.get(&acct.name).cloned();
        self.tree = tree::Tree { open: self.settings.expanded.get(&acct.name).cloned().unwrap_or_default(), ..Default::default() };
        self.revealed = Default::default();
        self.buckets = acct.buckets.clone();
        self.settings.account = acct.name.clone();
        let mut secret = None;
        match acct.auth {
            Auth::Keys => match keyring::Entry::new(KEYRING, &acct.access_key).and_then(|e| e.get_password()) {
                Ok(s) => secret = Some(s),
                Err(e) => self.log.push(format!("No stored secret for account {:?}: {e}", acct.name)),
            },
            Auth::Sso => {
                let stored = || keyring::Entry::new(KEYRING, &sso_key(&acct.sso_start_url)).and_then(|e| e.get_secret());
                secret = self.sso_tokens.get(&acct.sso_start_url).cloned();
                // Without a token, or with one that has run out, listing the buckets fails and that signs in again.
                secret = secret.or_else(|| stored().ok().and_then(|bytes| String::from_utf8(bytes).ok()));
            }
            Auth::Profile => {}
        }
        let (link, generation) = (self.link.clone(), self.conn_gen);
        self.rt.spawn(async move {
            let s3 = Arc::new(S3::connect(acct, secret).await);
            link.send(Msg::Connected(generation, s3));
        });
    }

    fn load_buckets(&mut self) {
        let Some(s3) = self.s3.clone() else { return };
        let generation = self.conn_gen;
        self.op_any(async move { s3.buckets().await }, move |b| Msg::Buckets(generation, b));
    }

    /// Opens the browser to sign the current account in to SSO; the token that comes back reconnects it.
    fn sso_login(&mut self) {
        let Some(acct) = self.accounts.get(self.current).cloned() else { return };
        let link = self.link.clone();
        self.log.push(format!("Signing {} in to SSO…", acct.name));
        let sign_in = async move {
            let show = |url, code| link.send(Msg::OpenUrl(url, code));
            let token = s3::sso_login(&acct.sso_start_url, &acct.sso_region, show).await?;
            Ok((acct.sso_start_url, token))
        };
        self.op_any(sign_in, Msg::SsoToken);
    }

    /// Lists the folders inside a tree node: from the start, or from `after` for "Show more".
    fn tree_load(&mut self, bucket: String, prefix: String, after: Option<String>) {
        let Some(s3) = self.s3.clone() else { return };
        let (key, append, generation) = ((bucket.clone(), prefix.clone()), after.is_some(), self.conn_gen);
        let node = self.tree.nodes.entry(key.clone()).or_default();
        if !append {
            node.children = None;
        }
        // Gone while the next page loads, so it cannot be asked for twice.
        node.more = None;
        self.op_any(tree::page(s3, bucket, prefix, after), move |result| Msg::Tree { generation, key, result, append });
    }

    /// Forgets what the tree knows of `bucket` (every bucket for ""), and lists its expanded folders again.
    fn tree_reload(&mut self, bucket: &str) {
        let here = |b: &String| bucket.is_empty() || b == bucket;
        self.tree.nodes.retain(|(b, _), _| !here(b));
        let open: Vec<_> = self.tree.open.iter().filter(|(b, _)| here(b)).cloned().collect();
        for (b, p) in open {
            self.tree_load(b, p, None);
        }
    }

    /// Expands or collapses a tree node, listing it the first time.
    fn tree_toggle(&mut self, key: (String, String)) {
        if !self.tree.open.remove(&key) {
            self.tree.open.insert(key.clone());
            if !self.tree.nodes.contains_key(&key) {
                self.tree_load(key.0, key.1, None);
            }
        }
        self.tree_remember();
    }

    /// Expands the tree down to the current tab's folder, when that has changed.
    fn tree_reveal(&mut self) {
        let here = (self.pane().bucket.clone(), self.pane().prefix.clone());
        if here.0.is_empty() || self.s3.is_none() || here == self.revealed {
            return;
        }
        let path = std::iter::once(String::new()).chain(tree::ancestors(&here.1)).map(|p| (here.0.clone(), p));
        for key in path.collect::<Vec<_>>() {
            if self.tree.open.insert(key.clone()) && !self.tree.nodes.contains_key(&key) {
                self.tree_load(key.0, key.1, None);
            }
        }
        self.revealed = here;
        self.tree_remember();
    }

    /// Notes the expanded folders against the current account, for the next run.
    fn tree_remember(&mut self) {
        if let Some(account) = self.accounts.get(self.current) {
            self.settings.expanded.insert(account.name.clone(), self.tree.open.clone());
        }
    }

    /// Signs in again, once, when `error` says the SSO sign-in has run out. Says whether it did.
    fn sso_expired(&mut self, error: &str) -> bool {
        let again = error.contains(s3::SSO_EXPIRED) && !self.sso_asked;
        if again {
            self.sso_asked = true;
            self.sso_login();
        }
        again
    }

    /// A bucket opened by name is remembered for this account, for when it cannot list its buckets.
    fn remember_bucket(&mut self, bucket: &str) {
        if !bucket.is_empty() && !self.buckets.iter().any(|b| b == bucket) {
            self.buckets.push(bucket.to_owned());
            if let Some(account) = self.accounts.get_mut(self.current) {
                account.buckets.push(bucket.to_owned());
                self.save_accounts();
            }
        }
    }

    /// (Re)lists tab `i` at its current bucket and folder.
    fn list(&mut self, i: usize) {
        let Some(s3) = self.s3.clone() else { return };
        self.next_gen += 1;
        let generation = self.next_gen;
        let pane = &mut self.panes[i];
        pane.live.store(generation, Relaxed);
        pane.entries.clear();
        pane.selected.clear();
        pane.anchor = None;
        pane.error = None;
        pane.address = None;
        if pane.bucket.is_empty() {
            pane.loading = false;
            return;
        }
        pane.loading = true;
        let (link, live, bucket, prefix) = (self.link.clone(), pane.live.clone(), pane.bucket.clone(), pane.prefix.clone());
        self.rt.spawn(async move {
            let mut token = None;
            while live.load(Relaxed) == generation {
                match s3.list_page(&bucket, &prefix, true, token).await {
                    Ok((entries, next)) => {
                        link.send(Msg::Page { generation, entries, done: next.is_none(), error: None });
                        if next.is_none() {
                            break;
                        }
                        token = next;
                    }
                    Err(e) => {
                        let error = Some(format!("Listing {bucket}/{prefix} failed: {e}"));
                        link.send(Msg::Page { generation, entries: Vec::new(), done: true, error });
                        break;
                    }
                }
            }
        });
    }

    /// Opens a folder in the current tab, remembering where it was for Back.
    fn go(&mut self, bucket: String, prefix: String) {
        self.remember_bucket(&bucket);
        let keep_filter = self.settings.keep_filter;
        let pane = self.pane_mut();
        if !pane.bucket.is_empty() && (pane.bucket != bucket || pane.prefix != prefix) {
            let here = (std::mem::take(&mut pane.bucket), std::mem::take(&mut pane.prefix));
            pane.back.push(here);
            pane.forward.clear();
            if !keep_filter {
                pane.filter.clear();
            }
        }
        pane.bucket = bucket;
        pane.prefix = prefix;
        self.list(self.active);
    }

    /// Back (`forward == false`) or Forward in the current tab's history.
    fn step(&mut self, forward: bool) {
        let keep_filter = self.settings.keep_filter;
        let pane = self.pane_mut();
        let (from, to) = if forward { (&mut pane.forward, &mut pane.back) } else { (&mut pane.back, &mut pane.forward) };
        let Some((bucket, prefix)) = from.pop() else { return };
        to.push((std::mem::replace(&mut pane.bucket, bucket), std::mem::replace(&mut pane.prefix, prefix)));
        if !keep_filter {
            pane.filter.clear();
        }
        self.list(self.active);
    }

    fn new_tab(&mut self, bucket: String, prefix: String) {
        self.remember_bucket(&bucket);
        self.panes.push(Pane::new(bucket, prefix));
        self.active = self.panes.len() - 1;
        self.list(self.active);
    }

    fn close_tab(&mut self, i: usize) {
        if self.panes.len() == 1 {
            self.panes[0] = Pane::new(String::new(), String::new());
            return;
        }
        self.panes.remove(i).live.fetch_add(1, Relaxed);
        if self.active >= i && self.active > 0 {
            self.active -= 1;
        }
    }

    /// Relists every tab showing `bucket`, or every tab for "".
    fn refresh(&mut self, bucket: &str) {
        self.tree_reload(bucket);
        for i in 0..self.panes.len() {
            if !self.panes[i].bucket.is_empty() && (bucket.is_empty() || self.panes[i].bucket == bucket) {
                let keep = self.panes[i].selected.clone();
                self.list(i);
                self.panes[i].selected = keep;
            }
        }
    }

    fn enqueue(&mut self, job: Job) {
        let Some(s3) = self.s3.clone() else { return };
        let progress = Arc::new(Progress::default());
        let label = job.label();
        let now = self.link.ctx.input(|i| i.time);
        match &mut self.batch {
            Some((_, changes)) => *changes |= job.changes_listing(),
            None => self.batch = Some((now, job.changes_listing())),
        }
        self.tasks.push(Task { job: job.clone(), label: label.clone(), progress: progress.clone(), rate: 0.0, sample: (0, now) });
        let (link, slots) = (self.link.clone(), self.slots.clone());
        self.rt.spawn(async move {
            let work = async {
                if progress.cancel.load(Relaxed) {
                    return Err("cancelled".to_owned());
                }
                *progress.state.lock().unwrap() = State::Running;
                match &job {
                    Job::Up { bucket, key, path } => s3.upload(bucket, key, path, &progress).await,
                    Job::Down { bucket, key, version, dest } => s3.download(bucket, key, version.as_deref(), dest, &progress).await,
                    Job::Copy { from, version, to, edit, remove_source } => {
                        let copied =
                            s3.copy((&from.0, &from.1, version.as_deref()), (&to.0, &to.1), edit.as_deref(), from == to, &progress).await;
                        match copied {
                            // Only once the copy is safely there does the original go.
                            Ok(()) if *remove_source => s3.delete(&from.0, vec![from.1.clone()]).await,
                            other => other,
                        }
                    }
                }
            };
            let result = slots.run(work).await;
            *progress.state.lock().unwrap() = match result {
                Ok(()) => State::Done,
                Err(e) => {
                    link.send(Msg::Log(format!("{label}: {e}")));
                    State::Failed(e)
                }
            };
            link.ctx.request_repaint();
        });
    }

    /// Runs task `i` again from the start.
    fn retry(&mut self, i: usize) {
        let task = self.tasks.remove(i);
        self.enqueue(task.job);
    }

    fn upload(&mut self, paths: Vec<PathBuf>) {
        let (bucket, prefix) = (self.pane().bucket.clone(), self.pane().prefix.clone());
        if bucket.is_empty() {
            return self.log.push("Open a bucket first, then upload into it".into());
        }
        let mut files = Vec::new();
        for path in &paths {
            walk(path, path.parent().unwrap_or(Path::new("")), &mut files);
        }
        for (path, rel) in files {
            self.enqueue(Job::Up { bucket: bucket.clone(), key: format!("{prefix}{rel}"), path });
        }
        self.show(Tab::Tasks);
    }

    fn download(&mut self) {
        let (Some(s3), picked) = (self.s3.clone(), self.pane().picked()) else { return };
        if picked.is_empty() {
            return;
        }
        let Some(root) = rfd::FileDialog::new().set_title("Download to folder").pick_folder() else { return };
        let (bucket, base, link) = (self.pane().bucket.clone(), self.pane().prefix.len(), self.link.clone());
        self.show(Tab::Tasks);
        self.op(
            "Download",
            async move {
                let mut jobs = Vec::new();
                for entry in picked {
                    let objects = if entry.is_dir { s3.list_all(&bucket, &entry.key).await? } else { vec![entry] };
                    for object in objects.into_iter().filter(|o| !o.key.ends_with('/')) {
                        match s3::local_path(&root, &object.key[base..]) {
                            Some(dest) => jobs.push(Job::Down { bucket: bucket.clone(), key: object.key, version: None, dest }),
                            None => link.send(Msg::Log(format!("Skipped {:?}: not a safe local file name", object.key))),
                        }
                    }
                }
                Ok(jobs)
            },
            Msg::Jobs,
        );
    }

    /// Copies (or moves) `entries` from under `from_prefix` in `from_bucket` to under `to_prefix` in `to_bucket`;
    /// folders go with everything in them.
    fn transfer(&mut self, from_bucket: String, entries: Vec<Entry>, from_prefix: String, to: (String, String), remove_source: bool) {
        let Some(s3) = self.s3.clone() else { return };
        let (to_bucket, to_prefix) = to;
        self.show(Tab::Tasks);
        self.op(
            if remove_source { "Move" } else { "Copy" },
            async move {
                let mut jobs = Vec::new();
                for entry in entries {
                    if entry.is_dir && from_bucket == to_bucket && to_prefix.starts_with(&entry.key) {
                        return Err(format!("{} cannot go inside itself", entry.key));
                    }
                    let objects = if entry.is_dir { s3.list_all(&from_bucket, &entry.key).await? } else { vec![entry] };
                    for object in objects {
                        let to = (to_bucket.clone(), moved(&object.key, &from_prefix, &to_prefix));
                        if (from_bucket.as_str(), object.key.as_str()) == (to.0.as_str(), to.1.as_str()) {
                            continue;
                        }
                        jobs.push(Job::Copy { from: (from_bucket.clone(), object.key), version: None, to, edit: None, remove_source });
                    }
                }
                Ok(jobs)
            },
            Msg::Jobs,
        );
    }

    fn paste(&mut self) {
        let Some(clip) = self.clip.take() else { return };
        if clip.conn != self.conn_gen {
            return self.log.push("Those files were cut or copied under another account: copy them again here".into());
        }
        let (bucket, prefix) = (self.pane().bucket.clone(), self.pane().prefix.clone());
        if bucket.is_empty() {
            self.clip = Some(clip);
            return self.log.push("Open the bucket and folder to paste into".into());
        }
        let from_prefix = clip.entries.first().map(|e| parent(&e.key)).unwrap_or_default();
        if clip.bucket == bucket && from_prefix == prefix {
            self.clip = Some(clip);
            return self.log.push("Those are already in this folder".into());
        }
        self.transfer(clip.bucket.clone(), clip.entries.clone(), from_prefix, (bucket, prefix), clip.cut);
        // A cut is used up by its paste; a copy can be pasted again elsewhere.
        if !clip.cut {
            self.clip = Some(clip);
        }
    }

    fn close_preview(&mut self) {
        if let Some(preview) = self.preview.take() {
            self.link.ctx.forget_image(&preview.uri());
        }
    }

    /// Shows `key` in the preview panel, reading it from S3.
    fn load_preview(&mut self, bucket: String, key: String) {
        let Some(s3) = self.s3.clone() else { return };
        self.close_preview();
        self.preview_gen += 1;
        let generation = self.preview_gen;
        self.preview = Some(preview::Preview { bucket: bucket.clone(), key: key.clone(), shown: None, generation });
        self.op_any(preview::load(s3, bucket, key), move |r| Msg::Preview(generation, r));
    }

    fn load_versions(&mut self, bucket: String, key: String) {
        let Some(s3) = self.s3.clone() else { return };
        self.versions = Some(VersionsView { bucket: bucket.clone(), key: key.clone(), list: None });
        self.show(Tab::Versions);
        let (b, k) = (bucket.clone(), key.clone());
        self.op_any(async move { s3.versions(&b, &k).await }, move |r| Msg::Versions(bucket, key, r));
    }

    fn size(&mut self, bucket: String, prefix: String) {
        let Some(s3) = self.s3.clone() else { return };
        self.props_busy = true;
        self.show(Tab::Properties);
        self.op_any(async move { s3.size(&bucket, &prefix).await }, Msg::Props);
    }

    fn apply(&mut self, act: Act) {
        let s3 = self.s3.clone();
        let (bucket, prefix) = (self.pane().bucket.clone(), self.pane().prefix.clone());
        match (act, s3) {
            (Act::Connect, _) => {
                self.sso_asked = false;
                self.connect();
            }
            (Act::SwitchAccount(i), _) => {
                self.remember_tabs();
                self.current = i;
                self.sso_asked = false;
                self.connect();
            }
            (Act::ManageAccounts, _) => {
                let form = self.accounts.get(self.current).cloned().unwrap_or(Account { auth: Auth::Keys, ..Default::default() });
                self.dialog = Dialog::Accounts { idx: self.current, form, secret: String::new(), error: String::new() };
            }
            (Act::SsoLogin, _) => self.sso_login(),
            (Act::Open(bucket, prefix), _) => self.go(bucket, prefix),
            (Act::OpenInTab(bucket, prefix), _) => self.new_tab(bucket, prefix),
            (Act::Back, _) => self.step(false),
            (Act::Forward, _) => self.step(true),
            (Act::Up, _) if !prefix.is_empty() => self.go(bucket, parent(&prefix)),
            (Act::Up, _) => {}
            (Act::Refresh, _) => {
                self.list(self.active);
                if self.tree.nodes.contains_key(&(bucket.clone(), prefix.clone())) {
                    self.tree_load(bucket, prefix, None);
                }
            }
            (Act::Address, _) => self.pane_mut().address = Some(format!("s3://{bucket}/{prefix}")),
            (Act::NewTab, _) => self.new_tab(bucket, prefix),
            (Act::CloseTab(i), _) => self.close_tab(i),
            (Act::UploadFiles, _) => {
                if let Some(files) = rfd::FileDialog::new().set_title("Upload files").pick_files() {
                    self.upload(files);
                }
            }
            (Act::UploadFolder, _) => {
                if let Some(dir) = rfd::FileDialog::new().set_title("Upload folder").pick_folder() {
                    self.upload(vec![dir]);
                }
            }
            (Act::Upload(paths), _) => self.upload(paths),
            (Act::Download, _) => self.download(),
            (Act::NewFolder, _) if !bucket.is_empty() => self.dialog = Dialog::NewFolder(String::new()),
            (Act::NewBucket, _) => self.dialog = Dialog::NewBucket(String::new()),
            (Act::Delete, _) => {
                let picked = self.pane().picked();
                if !picked.is_empty() {
                    self.dialog = Dialog::DeleteObjects(picked);
                }
            }
            (Act::DeleteBucket(name), _) => self.dialog = Dialog::DeleteBucket(name),
            (Act::Clip(cut), _) => {
                let entries = self.pane().picked();
                if entries.is_empty() {
                    return;
                }
                // The s3:// paths go on the system clipboard too: useful elsewhere, and it lets Ctrl+V through.
                let text = entries.iter().map(|e| format!("s3://{bucket}/{}", e.key)).collect::<Vec<_>>().join("\n");
                self.link.ctx.copy_text(text.clone());
                let verb = if cut { "Cut" } else { "Copied" };
                self.log.push(theme::keys(&format!("{verb} {}: open a folder and paste (Ctrl+V)", count(entries.len(), "item"))));
                self.clip = Some(Clip { conn: self.conn_gen, bucket, entries, cut, text });
            }
            (Act::Paste, _) => self.paste(),
            (Act::Rename, _) => {
                if let [entry] = self.pane().picked().as_slice() {
                    let name = entry.key[prefix.len()..].trim_end_matches('/').to_owned();
                    self.dialog = Dialog::Rename { entry: entry.clone(), name };
                }
            }
            (Act::Edit, Some(s3)) => {
                let picked = self.pane().picked();
                if picked.is_empty() {
                    return;
                }
                let form = dialogs::EditForm::new(bucket.clone(), &picked);
                if let Some(entry) = self.pane().picked_file() {
                    let key = entry.key.clone();
                    self.op_any(async move { s3.edit_of(&bucket, &entry.key).await }, move |r| Msg::EditLoaded(key, r));
                }
                self.dialog = Dialog::Edit(form);
            }
            (Act::Restore, _) => {
                let keys: Vec<String> = self.pane().picked().into_iter().filter(|e| s3::is_archived(&e.class)).map(|e| e.key).collect();
                if keys.is_empty() {
                    return self.log.push("None of the selected files are archived (Glacier or Deep Archive)".into());
                }
                self.dialog = Dialog::Restore { bucket, keys, days: 7, tier: 0 };
            }
            (Act::Versions, _) => {
                if let Some(entry) = self.pane().picked_file() {
                    self.load_versions(bucket, entry.key);
                }
            }
            (Act::Share, _) if !bucket.is_empty() => {
                let key = self.pane().picked_file().map(|e| e.key).unwrap_or_default();
                self.dialog = Dialog::Share(dialogs::ShareForm::new(bucket, prefix, key));
            }
            (Act::CopyUri, _) => {
                let picked = self.pane().picked();
                let uris: Vec<String> = if picked.is_empty() {
                    vec![format!("s3://{bucket}/{prefix}")]
                } else {
                    picked.iter().map(|e| format!("s3://{bucket}/{}", e.key)).collect()
                };
                self.link.ctx.copy_text(uris.join("\n"));
                self.log.push(format!("Copied {}", count(uris.len(), "s3:// path")));
            }
            (Act::Props, Some(s3)) => {
                let picked = self.pane().picked();
                match picked.as_slice() {
                    [file] if !file.is_dir => {
                        let key = file.key.clone();
                        self.props_busy = true;
                        self.show(Tab::Properties);
                        self.op_any(async move { s3.props(&bucket, &key).await }, Msg::Props);
                    }
                    [folder] => self.size(bucket, folder.key.clone()),
                    [] if !bucket.is_empty() => self.size(bucket, prefix),
                    _ => self.log.push("Select one file or folder to see its properties".into()),
                }
            }
            (Act::Size(bucket, prefix), _) => self.size(bucket, prefix),
            (Act::BucketDetails(name), Some(s3)) => {
                let (n, m) = (name.clone(), name.clone());
                self.op_any(async move { s3.bucket_details(&n).await }, move |r| Msg::BucketDetails(m, r));
                self.dialog = Dialog::BucketDetails { name, rows: None };
            }
            (Act::Uploads(name), Some(s3)) => {
                let (n, m) = (name.clone(), name.clone());
                self.op_any(async move { s3.uploads(&n).await }, move |r| Msg::Uploads(m, r));
                self.dialog = Dialog::Uploads { bucket: name, list: None, confirm_all: false };
            }
            (Act::Preview, _) => match (&self.preview, self.pane().picked_file()) {
                (Some(_), _) => self.close_preview(),
                (None, Some(file)) => self.load_preview(bucket, file.key),
                (None, None) => self.log.push("Select a file to preview it".into()),
            },
            (Act::ToggleTheme, _) => {
                let dark = self.link.ctx.global_style().visuals.dark_mode;
                self.link.ctx.set_theme(if dark { egui::Theme::Light } else { egui::Theme::Dark });
            }
            (Act::Show(tab), _) => self.show(tab),
            (Act::Palette, _) => self.dialog = Dialog::Palette { query: String::new(), chosen: 0 },
            (Act::ReloadBuckets, _) => {
                self.load_buckets();
                self.tree_reload("");
            }
            (Act::MapDrive(bucket, folder), Some(s3)) => {
                if let Some(m) = self.drives.iter().find(|m| m.bucket == bucket && m.folder == folder) {
                    return drive::open(&m.place);
                }
                self.log.push(format!("Mapping {bucket}/{folder} as a drive…"));
                self.op_any(
                    async move {
                        let server = drive::serve(s3, bucket.clone(), folder.clone()).await?;
                        let url = server.url.clone();
                        let place = tokio::task::spawn_blocking(move || drive::mount(&url)).await.map_err(|e| e.to_string())??;
                        Ok((bucket, folder, server, place))
                    },
                    Msg::Drive,
                );
            }
            (Act::OpenDrive(i), _) => {
                if let Some(m) = self.drives.get(i) {
                    drive::open(&m.place);
                }
            }
            (Act::Unmap(i), _) => {
                if i < self.drives.len() {
                    let m = self.drives.remove(i);
                    let link = self.link.clone();
                    // The server keeps running until the system has let go of the drive.
                    self.rt.spawn_blocking(move || {
                        let result = drive::unmount(&m.place);
                        link.send(Msg::Log(match result {
                            Ok(()) => format!("Disconnected {} ({})", m.place, m.bucket),
                            Err(e) => format!("Could not disconnect {}: {e}", m.place),
                        }));
                        drop(m.server);
                    });
                }
            }
            (Act::AllowLargeFiles, _) => {
                #[cfg(windows)]
                {
                    let link = self.link.clone();
                    self.rt.spawn_blocking(move || {
                        link.send(Msg::Log(match drive::allow_large_files() {
                            Ok(()) => "Mapped drives can now open files up to 4 GB. Map the drive again if it was already mapped.".into(),
                            Err(e) => format!("Could not change the limit: {e}"),
                        }));
                    });
                }
            }
            (Act::CheckUpdates, _) => self.check_updates(true),
            (Act::Update, _) => match self.update.clone() {
                Some(release) if release.installer.is_some() => self.dialog = Dialog::Update(release),
                // The release has no installer of the kind this system uses: its page lists what there is.
                Some(_) => self.link.ctx.open_url(egui::OpenUrl::new_tab(update::page())),
                None => {}
            },
            (Act::NewFolder | Act::Share, _) => self.log.push("Open a bucket first".into()),
            _ => self.log.push("Not connected".into()),
        }
    }

    /// Asks GitHub whether a newer version is out. `asked` when the user wants the answer either way.
    fn check_updates(&self, asked: bool) {
        self.op_any(update::newer(), move |found| Msg::Update(found, asked));
    }

    /// Drains background results, and keeps track of the transfers.
    fn pump(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Connected(generation, s3) if generation == self.conn_gen => {
                    self.s3 = Some(s3);
                    self.load_buckets();
                    for (bucket, prefix) in self.tree.open.clone() {
                        self.tree_load(bucket, prefix, None);
                    }
                    if let Some((tabs, active)) = self.reopen.take().filter(|(tabs, _)| !tabs.is_empty()) {
                        self.panes = tabs.into_iter().map(|(b, p)| Pane::new(b, p)).collect();
                        self.active = active.min(self.panes.len() - 1);
                        for i in 0..self.panes.len() {
                            self.list(i);
                        }
                    }
                }
                Msg::Buckets(generation, Ok(mut buckets)) if generation == self.conn_gen => {
                    for saved in self.accounts.get(self.current).map(|a| a.buckets.clone()).unwrap_or_default() {
                        if !buckets.contains(&saved) {
                            buckets.push(saved);
                        }
                    }
                    self.buckets = buckets;
                    self.sso_asked = false;
                }
                Msg::Buckets(generation, Err(e)) if generation == self.conn_gen => {
                    if !self.sso_expired(&e) {
                        self.log.push(format!("Listing buckets failed: {e}"));
                    }
                }
                Msg::Page { generation, entries, done, error } => {
                    if let Some(e) = &error {
                        self.sso_expired(e);
                    }
                    let Some(pane) = self.panes.iter_mut().find(|p| p.live.load(Relaxed) == generation) else { continue };
                    // The pane itself says what went wrong; the log just keeps the record.
                    self.log.extend(error.clone());
                    pane.error = error;
                    pane.entries.extend(entries);
                    pane.loading = !done;
                    pane.sort_entries();
                }
                Msg::Jobs(jobs) => {
                    if jobs.is_empty() {
                        self.log.push("Nothing to do: the folders were empty".into());
                    }
                    jobs.into_iter().for_each(|job| self.enqueue(job));
                }
                Msg::Props(props) => {
                    self.props = Some(props);
                    self.props_busy = false;
                    self.show(Tab::Properties);
                }
                // Shown by the toast and the status bar: no need to throw the Log tab open over it.
                Msg::Log(line) => self.log.push(line),
                Msg::OpenUrl(url, code) => {
                    self.log.push(format!("Approve the sign-in in your browser. It should show the code {code}"));
                    self.link.ctx.open_url(egui::OpenUrl::new_tab(url.clone()));
                    self.dialog = Dialog::Sso { url, code };
                }
                Msg::SsoToken(result) => {
                    // Signed in or not, there is no code left to check.
                    if matches!(self.dialog, Dialog::Sso { .. }) {
                        self.dialog = Dialog::None;
                    }
                    let (start_url, token) = match result {
                        Ok(signed_in) => signed_in,
                        Err(e) => {
                            self.log.push(format!("SSO sign-in failed: {e}"));
                            continue;
                        }
                    };
                    // Kept in memory as well, in case the token is too long for the credential store.
                    let saved = keyring::Entry::new(KEYRING, &sso_key(&start_url)).and_then(|e| e.set_secret(token.as_bytes()));
                    self.log.push(match saved {
                        Ok(()) => "SSO sign-in complete".to_owned(),
                        Err(e) => format!("SSO sign-in complete, for this session only (could not save it: {e})"),
                    });
                    let current = self.accounts.get(self.current).is_some_and(|a| a.sso_start_url == start_url);
                    self.sso_tokens.insert(start_url, token);
                    if current {
                        // Signing in again part-way through keeps the tabs that were open.
                        self.remember_tabs();
                        self.connect();
                    }
                }
                Msg::Refresh(line) => {
                    self.log.push(line);
                    self.refresh("");
                }
                Msg::RefreshBuckets(line) => {
                    self.log.push(line);
                    self.load_buckets();
                }
                Msg::Versions(bucket, key, list) => {
                    if let Some(view) = self.versions.as_mut().filter(|v| v.bucket == bucket && v.key == key) {
                        view.list = Some(list);
                    }
                }
                Msg::Share(result) => {
                    if let Dialog::Share(form) = &mut self.dialog {
                        form.result(result);
                    }
                }
                Msg::BucketDetails(bucket, result) => {
                    if let Dialog::BucketDetails { name, rows } = &mut self.dialog
                        && *name == bucket
                    {
                        *rows = Some(result);
                    }
                }
                Msg::Uploads(name, result) => {
                    if let Dialog::Uploads { bucket, list, .. } = &mut self.dialog
                        && *bucket == name
                    {
                        *list = Some(result);
                    }
                }
                Msg::EditLoaded(key, result) => {
                    if let Dialog::Edit(form) = &mut self.dialog {
                        form.loaded(&key, result);
                    }
                }
                Msg::Drive(Ok((bucket, folder, server, place))) => {
                    self.log.push(format!("Mapped {bucket}/{folder} as {place}"));
                    drive::open(&place);
                    self.drives.push(Mapped { bucket, folder, place, server });
                }
                Msg::Drive(Err(e)) => self.log.push(format!("Could not map the drive: {e}")),
                Msg::Update(Ok(Some(release)), _) => {
                    self.log.push(format!("Version {} is out: press Update at the top to install it", release.version));
                    self.update = Some(release);
                }
                Msg::Update(Ok(None), true) => self.log.push(format!("This is the latest version ({})", env!("CARGO_PKG_VERSION"))),
                Msg::Update(Err(e), true) => self.log.push(format!("Could not look for a new version: {e}")),
                // Nobody asked: nothing new, or no way to tell just now, is not worth a message.
                Msg::Update(..) => {}
                Msg::Updated(installer) => {
                    self.updating = None;
                    match installer.and_then(|path| update::install(&path)) {
                        // The installer needs the app out of its way. Closing also disconnects the drives and saves the settings.
                        Ok(()) => self.link.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                        Err(e) => self.log.push(format!("The update did not install: {e}")),
                    }
                }
                Msg::Preview(generation, result) => {
                    if let Some(preview) = self.preview.as_mut().filter(|p| p.generation == generation) {
                        preview.shown = Some(result);
                    }
                }
                Msg::Tree { generation, key, result, append } if generation == self.conn_gen => {
                    if let Err(e) = &result {
                        self.sso_expired(e);
                    }
                    let node = self.tree.nodes.entry(key).or_default();
                    match (result, &mut node.children) {
                        (Ok((folders, next)), Some(Ok(children))) if append => {
                            children.extend(folders);
                            node.more = next;
                        }
                        (Ok((folders, next)), children) => {
                            *children = Some(Ok(folders));
                            node.more = next;
                        }
                        (Err(e), children) => *children = Some(Err(e)),
                    }
                }
                // Results for an account the user has already left.
                Msg::Connected(..) | Msg::Buckets(..) | Msg::Tree { .. } => {}
            }
        }
        self.track_transfers();
    }

    /// Updates transfer speeds; when a batch ends, refreshes what it changed and says it is done.
    fn track_transfers(&mut self) {
        let ctx = self.link.ctx.clone();
        let now = ctx.input(|i| i.time);
        let mut busy = false;
        for task in &mut self.tasks {
            let running = matches!(*task.progress.state.lock().unwrap(), State::Running);
            busy |= running || matches!(*task.progress.state.lock().unwrap(), State::Queued);
            let done = task.progress.done.load(Relaxed);
            let elapsed = now - task.sample.1;
            if running && elapsed >= 0.5 {
                let rate = done.saturating_sub(task.sample.0) as f64 / elapsed;
                task.rate = if task.rate == 0.0 { rate } else { 0.7 * task.rate + 0.3 * rate };
                task.sample = (done, now);
            } else if !running {
                task.rate = 0.0;
            }
        }
        if busy {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return;
        }
        let Some((started, changed)) = self.batch.take() else { return };
        if changed {
            self.refresh("");
        }
        if let Some(view) = &self.versions {
            let (bucket, key) = (view.bucket.clone(), view.key.clone());
            if self.tab == Tab::Versions {
                self.load_versions(bucket, key);
            }
        }
        let failed = self.tasks.iter().filter(|t| matches!(*t.progress.state.lock().unwrap(), State::Failed(_))).count();
        let finished = self.tasks.len() - failed;
        let summary = if failed == 0 { format!("{finished} done") } else { format!("{finished} done, {failed} failed") };
        let unseen = !ctx.input(|i| i.viewport().focused.unwrap_or(true));
        if now - started >= NOTIFY_AFTER && unseen {
            notify("Transfers finished", &summary);
        }
        self.log.push(format!("Transfers finished: {summary}"));
    }

    /// Shortcuts that work anywhere in the window (unless a dialog is open).
    fn global_keys(&mut self, ctx: &egui::Context) -> Option<Act> {
        use egui::{Key, Modifiers, PointerButton};
        if !matches!(self.dialog, Dialog::None) {
            return None;
        }
        let mut act = None;
        let mut on = |modifiers: Modifiers, key: Key, what: Act| {
            if ctx.input_mut(|i| i.consume_key(modifiers, key)) {
                act = Some(what);
            }
        };
        on(Modifiers::COMMAND, Key::K, Act::Palette);
        on(Modifiers::COMMAND | Modifiers::SHIFT, Key::P, Act::Palette);
        on(Modifiers::COMMAND, Key::L, Act::Address);
        on(Modifiers::COMMAND, Key::T, Act::NewTab);
        on(Modifiers::COMMAND, Key::W, Act::CloseTab(self.active));
        on(Modifiers::ALT, Key::ArrowLeft, Act::Back);
        on(Modifiers::ALT, Key::ArrowRight, Act::Forward);
        on(Modifiers::ALT, Key::ArrowUp, Act::Up);
        on(Modifiers::NONE, Key::F5, Act::Refresh);
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Tab)) {
            self.active = (self.active + 1) % self.panes.len();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab)) {
            self.active = (self.active + self.panes.len() - 1) % self.panes.len();
        }
        // The back and forward buttons on the side of a mouse.
        if ctx.input(|i| i.pointer.button_pressed(PointerButton::Extra1)) {
            act = Some(Act::Back);
        }
        if ctx.input(|i| i.pointer.button_pressed(PointerButton::Extra2)) {
            act = Some(Act::Forward);
        }
        act
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.pump();
        self.now = unix_now();
        let ctx = ui.ctx().clone();
        let p = pal(ui);
        let pane = |fill: Color32, margin: Margin| egui::Frame::new().fill(fill).inner_margin(margin);
        // The lines between panes are drawn in the gaps between them: without this they blend into the dark behind.
        ui.painter().rect_filled(ui.max_rect(), 0, p.border);
        let mut act = self.global_keys(&ctx);
        egui::Panel::top("top").exact_size(48.0).frame(pane(p.chrome, Margin::symmetric(12, 0))).show(ui, |ui| self.top_bar(ui, &mut act));
        egui::Panel::bottom("status").frame(pane(p.chrome, Margin::symmetric(12, 1))).show(ui, |ui| self.status_bar(ui, &mut act));
        // Closed, the bottom panel is only its tab strip: the file list gets the room until there is something to show.
        let drawer = egui::Panel::bottom(if self.drawer { "drawer" } else { "drawer-closed" }).frame(pane(p.surface, Margin::same(8)));
        let drawer = if self.drawer { drawer.resizable(true).default_size(240.0).min_size(120.0) } else { drawer.resizable(false) };
        drawer.show(ui, |ui| self.bottom_pane(ui));
        self.tree_reveal();
        egui::Panel::left("buckets")
            .resizable(true)
            .default_size(240.0)
            .frame(pane(p.sidebar, Margin::same(10)))
            .show(ui, |ui| self.bucket_pane(ui, &mut act));
        if let Some(preview) = &self.preview {
            let mut asked = None;
            egui::Panel::right("preview")
                .resizable(true)
                .default_size(420.0)
                .min_size(260.0)
                .frame(pane(p.sidebar, Margin::same(10)))
                .show(ui, |ui| asked = preview::show(ui, preview));
            match asked {
                Some(preview::Ask::Close) => self.close_preview(),
                Some(preview::Ask::Download) => act = Some(Act::Download),
                Some(preview::Ask::Page(page)) => self.preview_page(page),
                None => {}
            }
        }
        egui::CentralPanel::default().frame(pane(p.surface, Margin::same(12))).show(ui, |ui| self.object_pane(ui, &mut act));
        // An open preview follows the selection, so arrowing through files previews each.
        if let (Some(shown), Some(file)) = (&self.preview, self.pane().picked_file())
            && (shown.bucket != self.pane().bucket || shown.key != file.key)
        {
            self.load_preview(self.pane().bucket.clone(), file.key);
        }
        self.dialogs(&ctx, &mut act);
        self.toast(&ctx);
        // Files and folders dragged onto the window upload into the current folder; say so while they hover.
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let rect = ctx.content_rect().shrink(8.0);
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            painter.rect(rect, 10, p.select.gamma_multiply(0.92), Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
            let text = match self.pane().bucket.as_str() {
                "" => "Open a bucket first, then drop files to upload".to_owned(),
                bucket => format!("Drop to upload to {bucket}/{}", self.pane().prefix),
            };
            painter.text(rect.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::new(20.0, bold()), p.text);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_owned()).collect());
        if !dropped.is_empty() {
            act = Some(Act::Upload(dropped));
        }
        if let Some(act) = act {
            self.apply(act);
        }
    }

    /// Drives are served by this app, so they go when it does: disconnect them rather than leave dead ones behind.
    fn on_exit(&mut self) {
        for m in self.drives.drain(..) {
            let _ = drive::unmount(&m.place);
        }
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "settings", &self.settings);
    }
}

impl App {
    /// The newest log line pops up for a few seconds: the outcome of an action shows where the eyes are.
    fn toast(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        if self.log.len() != self.toast.0 {
            self.toast = (self.log.len(), now);
        }
        let Some(line) = self.log.last().filter(|_| self.toast.0 > 0) else { return };
        // Long messages stay up longer; the last third of a second is the fade.
        let left = 4.0 + line.len() as f32 / 40.0 - (now - self.toast.1) as f32;
        if left <= 0.0 {
            return;
        }
        let p = if ctx.global_style().visuals.dark_mode { &theme::DARK } else { &theme::LIGHT };
        let toast = egui::Area::new(egui::Id::unique("toast")).order(egui::Order::Foreground).interactable(false);
        toast.anchor(egui::Align2::CENTER_BOTTOM, [0.0, -88.0]).show(ctx, |ui| {
            ui.set_opacity((left / 0.3).min(1.0));
            ui.set_max_width(560.0);
            let frame = egui::Frame::new().fill(p.text).corner_radius(8).inner_margin(Margin::symmetric(14, 8));
            frame.shadow(ui.visuals().popup_shadow).show(ui, |ui| ui.label(RichText::new(line).color(p.surface)));
        });
        if left > 0.3 { ctx.request_repaint_after_secs(left - 0.3) } else { ctx.request_repaint() }
    }

    /// Shows another page of the PDF in the preview.
    fn preview_page(&mut self, page: u32) {
        let Some(preview) = &mut self.preview else { return };
        let Some(Ok(preview::Loaded::Pdf { bytes, .. })) = &preview.shown else { return };
        let bytes = bytes.clone();
        self.link.ctx.forget_image(&preview.uri());
        preview.shown = None;
        let generation = preview.generation;
        self.op_any(
            async move {
                let pdf = bytes.clone();
                let (png, pages) =
                    tokio::task::spawn_blocking(move || preview::render_pdf(&pdf, page)).await.map_err(|e| e.to_string())??;
                Ok(preview::Loaded::Pdf { bytes, page, pages, png })
            },
            move |r| Msg::Preview(generation, r),
        );
    }
}

fn main() -> eframe::Result {
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).ok();
    let mut viewport = egui::ViewportBuilder::default().with_inner_size([1180.0, 760.0]).with_min_inner_size([820.0, 520.0]);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions { viewport, persistence_path: home().map(|h| h.join("window.ron")), ..Default::default() };
    eframe::run_native(
        "S3 File Manager",
        options,
        Box::new(|cc| {
            theme::style(&cc.egui_ctx);
            egui_extras::install_image_loaders(&cc.egui_ctx);
            Ok(Box::new(App::new(cc, rt)))
        }),
    )
}

/// Name of the credential-store entry holding the SSO token for a start URL.
fn sso_key(start_url: &str) -> String {
    format!("sso:{start_url}")
}

/// `folder` relative to `path`: `Some("")` when they are the same folder,
/// `Some("Sub/Deeper")` when `folder` is below `path`, `None` when it is elsewhere.
fn below<'a>(folder: &'a str, path: &str) -> Option<&'a str> {
    if path.is_empty() {
        return Some(folder);
    }
    let rest = folder.strip_prefix(path)?;
    if rest.is_empty() { Some(rest) } else { rest.strip_prefix('/') }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_nest_by_path_segment() {
        assert_eq!(below("Clients/Acme", ""), Some("Clients/Acme"));
        assert_eq!(below("Clients/Acme", "Clients"), Some("Acme"));
        assert_eq!(below("Clients", "Clients"), Some(""));
        assert_eq!(below("ClientsOld", "Clients"), None, "a shared prefix is not a parent folder");
        assert_eq!(below("", "Clients"), None);
    }

    #[test]
    fn addresses_open_a_folder_and_maybe_select() {
        let some = |b: &str, p: &str, s: Option<&str>| Some((b.to_owned(), p.to_owned(), s.map(str::to_owned)));
        assert_eq!(parse_address("s3://bucket/a/b/"), some("bucket", "a/b/", None));
        assert_eq!(parse_address("  bucket  "), some("bucket", "", None));
        assert_eq!(parse_address("s3://bucket/a/file.txt"), some("bucket", "a/", Some("a/file.txt")));
        assert_eq!(parse_address("bucket/top"), some("bucket", "", Some("top")));
        assert_eq!(parse_address("s3://"), None);
    }

    #[test]
    fn slots_follow_a_cap_changed_while_transfers_run() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        rt.block_on(async {
            let slots = Arc::new(Slots::new(3));
            // Each job takes a slot, then waits at the gate until the test lets it finish.
            let (gate, running) = (Arc::new(Semaphore::new(0)), Arc::new(AtomicUsize::new(0)));
            for _ in 0..8 {
                let (slots, gate, running) = (slots.clone(), gate.clone(), running.clone());
                tokio::spawn(async move {
                    let job = async {
                        running.fetch_add(1, Relaxed);
                        gate.acquire().await.unwrap().forget();
                        running.fetch_sub(1, Relaxed);
                    };
                    slots.run(job).await
                });
            }
            let settled = async |finish: usize| {
                gate.add_permits(finish);
                for _ in 0..100 {
                    tokio::task::yield_now().await;
                }
                running.load(Relaxed)
            };
            assert_eq!(settled(0).await, 3, "the cap holds");
            slots.resize(3, 1);
            assert_eq!(settled(0).await, 3, "lowering it stops nothing under way");
            assert_eq!(settled(3).await, 1, "but only one more starts as those finish");
            slots.resize(1, 4);
            assert_eq!(settled(0).await, 4, "raising it starts the waiting ones at once");
            slots.resize(4, 2);
            slots.resize(2, 3);
            assert_eq!(settled(4).await, 1, "the last job runs alone");
            assert_eq!(settled(1).await, 0);
            assert_eq!(slots.free.available_permits(), 3, "lowered by two then raised by one, all slots are back");
            assert_eq!(slots.owed.load(Relaxed), 0);
        });
    }

    #[test]
    fn moving_keeps_the_path_below_the_source() {
        assert_eq!(moved("a/b/c.txt", "a/", "x/y/"), "x/y/b/c.txt");
        assert_eq!(moved("a/b/", "a/", ""), "b/");
        assert_eq!(moved("photo.jpg", "", "2024/"), "2024/photo.jpg");
    }
}
