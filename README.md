<p align="center">
  <img src="docs/images/banner.jpg" alt="A smiling blue storage box on a cloud, throwing files to a laptop" width="100%">
</p>

<h1 align="center">
  <img src="assets/icons/128x128.png" width="64" alt=""><br>
  S3 File Manager
</h1>

<p align="center">
  <b>Your buckets, but friendly.</b><br>
  A fast, good-looking desktop app for Amazon S3 and anything that speaks S3.<br>
  Windows · macOS · Linux. Free and open source.
</p>

<p align="center">
  <a href="https://github.com/Rusware/s3-file-manager/releases/latest"><img alt="Download" src="https://img.shields.io/github/v/release/Rusware/s3-file-manager?label=download&color=2563eb"></a>
  <a href="https://github.com/Rusware/s3-file-manager/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/Rusware/s3-file-manager/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="MIT licence" src="https://img.shields.io/badge/licence-MIT-22c55e"></a>
  <img alt="Built with Rust" src="https://img.shields.io/badge/built%20with-Rust-orange">
</p>

---

Ever needed one file out of a bucket and ended up three menus deep in a web console, or typing
`aws s3 cp` and hoping you got the path right? **S3 File Manager** is the bit in between: a proper
file manager for your buckets. Browse them, drag files in, preview things, share links, and get on
with your day.

<p align="center">
  <img src="docs/images/light.png" alt="S3 File Manager showing a bucket's brand folder with an image preview" width="900">
</p>

## ✨ What it does

**🗂️ Feels like a file manager, because it is one**
- A **folder tree** on the left: press ▸ beside a bucket or folder to see the folders inside without leaving
  where you are, and click a name to open it. The tree follows you as you browse, and remembers what you
  had expanded, per account.
- Folders, breadcrumbs, back and forward, and **tabs**, so you can keep several buckets open at once:
  press **+** on the tab row, or middle-click a bucket or folder to open it in a tab of its own.
- Tick boxes, Shift-click, Ctrl-click and the arrow keys to select. Cut, copy and paste between folders and buckets.
  Rename things with F2.
- Type `s3://bucket/some/folder/` into the address bar (Ctrl+L) and you're there.
- Filter a folder as you type (Ctrl+F). The filter clears when you move to another folder, unless you tick **Keep filter**.
- It starts without connecting to anything: the account you used last is offered, one click away, and
  nothing loads until you say so. It remembers your window size, theme and settings between runs.
- **Updates itself**: when a newer version is out, an **Update** button appears at the top. One click
  downloads it, installs it and starts the app again.

**🚀 Moves your files**
- Drag files or whole folders onto the window to upload. Big files go up in parts, automatically.
- Download a selection, folders and all. It never overwrites a file you already have.
- **Several at once**: uploads, downloads, copies and moves run side by side, and a big delete sends its
  requests together. Choose how many under **Settings** (1 to 32, 4 to start with). A change applies
  straight away, even to a batch that is already running.
- A transfers panel with live speed, time left, cancel and **retry**.
- A Windows notification when a long batch finishes and you've wandered off.

**👀 Shows you what's inside**
- Press **Space** to preview: text, JSON (pretty-printed), images, and PDFs page by page on Windows.
- Size and modified date at a glance, with relative dates ("3 hours ago") or local or UTC time, your choice.
- Storage classes as little chips, with archived ones (Glacier) in amber so you don't wonder why they won't download.
- **Calculate size** of any folder or bucket, broken down by storage class.

**🧰 Does the fiddly S3 bits for you**
- **Versions**: see every version of a file, download an old one, bring it back, or delete it for good.
- **Restore from Glacier and Deep Archive**: pick how long and how fast.
- **Edit properties**: storage class, content type, Cache-Control and metadata, on one file or hundreds.
- **Share**: download links and upload links that expire (up to 7 days), or make a file public.
- **Bucket details**: region, versioning, encryption, public access, lifecycle rules, tags.
- **Incomplete uploads**: find abandoned multipart uploads that are quietly costing you money, and abort them.

**💽 Map a bucket as a drive**
- **Map as drive** turns a bucket, or any folder in it, into a drive: a drive letter in Windows Explorer,
  a volume in macOS Finder, a location in Linux Files. Open, save and drag files with any app.
- Nothing to install. The app serves the drive to your system's own WebDAV client, on this computer only,
  and disconnects it when you close the app.

**⌨️ Built for keyboards**
- **Ctrl+K** opens a command palette with every action, bucket and account.

**🔐 Plays nicely with however you sign in**
- Access keys, **AWS SSO (IAM Identity Center)** with a browser sign-in, or any profile in your AWS config.
- S3-compatible storage works too: set an endpoint URL. It is tested against a local S3-compatible server; Cloudflare R2,
  Backblaze B2, Wasabi and DigitalOcean Spaces speak the same API and should be fine (tell us if not).
- Group accounts into folders. Import them from an S3 Browser accounts export or an AWS credentials file.

<p align="center">
  <img src="docs/images/dark.png" alt="Dark theme with a photo folder and an image preview" width="900">
</p>

## 📦 Install

Grab the installer for your system from the **[latest release](https://github.com/Rusware/s3-file-manager/releases/latest)**:

| System | Download | Notes |
| --- | --- | --- |
| **Windows** 10 and 11 | `…_x64-setup.exe` or `…_x64_en-US.msi` | The setup `.exe` installs for just you, without admin rights. |
| **macOS** 11+ (Apple Silicon) | `…_aarch64.dmg` | Open the `.dmg` and drag the app to Applications. |
| **macOS** 11+ (Intel) | `…_x64.dmg` | Same again. |
| **Linux** (Debian, Ubuntu…) | `…_amd64.deb` | `sudo apt install ./s3-file-manager_*_amd64.deb` |
| **Linux** (anything else) | `….AppImage` | `chmod +x` it and run it. |

> **"Unknown publisher"?** The installers aren't code-signed yet (certificates cost money and this is a free
> app). On **Windows**, SmartScreen may say so: choose *More info → Run anyway*. On **macOS**, if it says
> the app "can't be opened", right-click the app and choose *Open*, or run
> `xattr -dr com.apple.quarantine "/Applications/S3 File Manager.app"`.

### Staying up to date

From version 0.3.0 the app looks for a newer release each time it starts and shows an **Update** button when
there is one. Press it and the app downloads the installer for your system from this project's
[releases](https://github.com/Rusware/s3-file-manager/releases), starts it and closes, so its files can be replaced:

- **Windows**: the update installs with just a progress bar and the app comes back by itself.
- **macOS**: the new `.dmg` opens; drag the app to Applications as before.
- **Linux**: an AppImage is replaced with the new one and started again; a `.deb` opens in your software installer.

**Check for a new version** in the command palette (Ctrl+K) looks whenever you like. Would rather it didn't
look by itself? Untick **Look for a new version at startup** under **Settings**.

## 🏁 Getting started

1. Open the app and click the **⚙ gear** next to the account name.
2. Click **New**, give the account a name, and choose how it signs in:
   - **Access keys**: an access key ID and secret key.
   - **SSO**: your start URL (like `https://your-org.awsapps.com/start`), region, account ID and role.
     Connecting opens your browser to approve the sign-in, and does so again by itself whenever the
     sign-in has run out. The app shows the code that page should display, in large type, until you are
     signed in. (**SSO sign in** starts it by hand.)
   - **AWS profile**: uses a profile from `~/.aws/config`, or your usual AWS environment when left blank.
3. For S3-compatible storage, also fill in the **Endpoint URL**, and tick **path-style** if it asks for it (MinIO does).
4. **Save and connect**. Your buckets appear on the left: click one to open it. Off you go!

Moving a lot of small files? Open **Settings** (top right) and raise **Run at once**. More at once is quicker
until your connection or the storage service pushes back; if you see errors about slowing down, lower it.

Moving over from S3 Browser? Use **Import…** in the accounts dialog with its accounts export. Settings
and SSO accounts come straight across. Access keys in that file are encrypted by the app that wrote it,
so import its AWS credentials export as well, or type the keys in.

### Using a bucket as a drive

Open a bucket (or a folder in it) and press **Map as drive**, or right-click a bucket or folder. The drive
opens in your file manager and appears under **Drives** at the bottom of the bucket list, where you can
open or disconnect it. A few things worth knowing:

- **Windows** maps it with the built-in WebClient service. That service only opens files up to 50 MB until
  you raise its limit once: press **Allow files over 50 MB…** under Drives (Windows asks for administrator
  approval), then map the drive again.
- **macOS** mounts it in Finder under `/Volumes`. **Linux** mounts it through GVfs (`gio`), which GNOME
  and most desktops have.
- The drive works while the app is open: S3 does the storing, the app does the translating. Files you save
  go up as soon as the app writing them closes them.
- Everything happens on `127.0.0.1` under a random address, so other people on your network, or other
  users of your computer, can't reach it.

### Handy shortcuts

| Keys | Does |
| --- | --- |
| **Ctrl+K** | Command palette: find any action, bucket or account |
| **Space** | Preview the selected file |
| **Enter** | Open a folder (or preview a file) |
| **Backspace** / **Alt+↑** | Up one folder |
| **Alt+←** / **Alt+→** | Back and forward (the side buttons on your mouse work too) |
| **Ctrl+L** | Type an address, like `s3://bucket/folder/` |
| **Ctrl+T** / **Ctrl+W** / **Ctrl+Tab** | New tab, close tab, next tab |
| **Ctrl+C** / **Ctrl+X** / **Ctrl+V** | Copy, cut and paste files |
| **F2** · **Del** · **F5** | Rename · Delete · Reload |
| **Ctrl+A** · **Esc** | Select all · Clear the selection |
| **Ctrl+F** | Filter the current folder |

On a Mac, Ctrl is ⌘ and Alt is ⌥.

<p align="center">
  <img src="docs/images/palette.png" alt="The command palette listing actions with their shortcuts" width="900">
</p>

## 🔒 Where your secrets live

- **Secret keys and SSO tokens never touch a file.** They go in your system's own secure store: Windows
  Credential Manager, the macOS Keychain, or the Secret Service keyring on Linux.
- The account list (names, regions, endpoints, no secrets) is a plain JSON file in your config folder:
  `%APPDATA%\s3pane\accounts.json` on Windows, `~/Library/Application Support/s3pane/` on macOS, and
  `~/.config/s3pane/` on Linux. (`s3pane` was the app's working name, kept so nobody's accounts go missing.)
- Set `S3FM_HOME` to keep the accounts and window state somewhere else instead, for a portable copy or
  a test setup.
- The app talks only to the S3 endpoints you configure, to AWS sign-in when you use SSO, and to GitHub to
  see whether a newer version is out (and to fetch it, if you say so). That check sends nothing about you,
  your accounts or your buckets, and you can turn it off under **Settings**. No telemetry.
- Updates come only from this project's own releases, over HTTPS. The installers aren't code-signed yet
  (see above), so that connection is what vouches for them.

Found a security problem? Please report it privately: see [SECURITY.md](SECURITY.md).

## 🛠️ Build it yourself

You'll need [Rust](https://rustup.rs) (stable). On Linux, also the usual desktop development libraries:

```sh
sudo apt install libxkbcommon-dev libdbus-1-dev libwayland-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev
```

Then:

```sh
git clone https://github.com/Rusware/s3-file-manager
cd s3-file-manager
cargo run --release
```

**Installers** are made with [cargo-packager](https://github.com/crabnebula-dev/cargo-packager):

```sh
cargo install cargo-packager --locked
cargo build --release
cargo packager --release            # NSIS + MSI on Windows, .app + .dmg on macOS, .deb + AppImage on Linux
```

Pushing a tag like `v0.2.0` makes GitHub Actions build all of them and attach them to a release.

**Tests:** `cargo test` runs the unit tests. The end-to-end tests talk to a real S3-compatible server and
create and delete their own buckets. Point them at a throwaway one, never at your real account.
[moto](https://github.com/getmoto/moto) is perfect for this:

```sh
uvx --from "moto[server]" moto_server -p 9124 &
S3PANE_TEST_ENDPOINT=http://127.0.0.1:9124 S3PANE_TEST_KEY=test S3PANE_TEST_SECRET=test \
  cargo test -- --ignored live_endpoint drive_serves
```

`cargo test -- --ignored latest_release` tries the updater for real: it asks GitHub for the latest release
and downloads its installer for your system (without running it).

The code is small and plain: `src/s3.rs` talks to S3, `src/drive.rs` serves buckets as drives, `src/panes.rs` and `src/dialogs.rs` draw the
window with [egui](https://github.com/emilk/egui), `src/preview.rs` does previews, `src/update.rs` finds and
installs new versions, and `src/theme.rs` holds the colours, fonts and icons. Contributions are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md).

## 🙏 Credits

- UI by [egui](https://github.com/emilk/egui). S3 by the [AWS SDK for Rust](https://github.com/awslabs/aws-sdk-rust).
- Text in [Inter](https://rsms.me/inter/) by Rasmus Andersson (SIL Open Font License 1.1).
- Icons from [Lucide](https://lucide.dev) (ISC licence).
- The banner and the app icon were made with Google Gemini for this project.
- Every Rust crate inside the app is listed with its licence in [THIRD-PARTY-LICENSES.html](THIRD-PARTY-LICENSES.html),
  which also ships inside the installers.

Amazon S3, AWS and IAM Identity Center are trademarks of Amazon.com, Inc. or its affiliates. S3 Browser
is a product of its own developers. This project is independent and not affiliated with or endorsed by
either. The names appear only to say what the app works with.

## 📄 Licence

[MIT](LICENSE). Use it, change it, share it. A star ⭐ is always appreciated!
