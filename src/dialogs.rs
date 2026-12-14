//! The modal dialogs, and the command palette.

use crate::panes::account_tree;
use crate::s3::{self, Edit, Entry, R};
use crate::theme::{self, PRIMARY, confirm_text, filled, flat, icon, kbd, modal, pal, section};
use crate::{Account, Act, App, Auth, Dialog, Job, KEYRING, Msg, Tab, count, parent, update};
use eframe::egui;
use egui::{Align, Layout, RichText};
use futures_util::{StreamExt, TryStreamExt};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

/// The Edit properties dialog: class, content type, caching and (for one file) metadata.
pub struct EditForm {
    bucket: String,
    files: Vec<String>,
    folders: Vec<String>,
    /// `None` keeps each object's class.
    class: Option<String>,
    content_type: String,
    cache_control: String,
    metadata: Vec<(String, String)>,
    /// For one file: its current settings, once loaded.
    current: Option<R<Edit>>,
    single: bool,
}

impl EditForm {
    pub fn new(bucket: String, picked: &[Entry]) -> Self {
        let single = matches!(picked, [one] if !one.is_dir);
        EditForm {
            bucket,
            files: picked.iter().filter(|e| !e.is_dir).map(|e| e.key.clone()).collect(),
            folders: picked.iter().filter(|e| e.is_dir).map(|e| e.key.clone()).collect(),
            class: None,
            content_type: String::new(),
            cache_control: String::new(),
            metadata: Vec::new(),
            current: None,
            single,
        }
    }

    pub fn loaded(&mut self, key: &str, result: R<Edit>) {
        if !self.single || self.files.first().map(String::as_str) != Some(key) {
            return;
        }
        if let Ok(edit) = &result {
            self.class = edit.storage_class.clone();
            self.content_type = edit.content_type.clone().unwrap_or_default();
            self.cache_control = edit.cache_control.clone().unwrap_or_default();
            let mut metadata: Vec<_> = edit.metadata.clone().unwrap_or_default().into_iter().collect();
            metadata.sort();
            self.metadata = metadata;
        }
        self.current = Some(result);
    }

    /// The changes asked for, or `None` when there are none.
    fn edit(&self) -> Option<Edit> {
        let text = |s: &str| Some(s.trim().to_owned()).filter(|s| !s.is_empty());
        let edit = if self.single {
            let Some(Ok(current)) = &self.current else { return None };
            let metadata: HashMap<String, String> =
                self.metadata.iter().filter(|(k, _)| !k.trim().is_empty()).map(|(k, v)| (k.trim().to_lowercase(), v.clone())).collect();
            Edit {
                storage_class: self.class.clone().filter(|c| Some(c) != current.storage_class.as_ref()),
                content_type: text(&self.content_type).filter(|t| Some(t) != current.content_type.as_ref()),
                cache_control: text(&self.cache_control).filter(|t| Some(t) != current.cache_control.as_ref()),
                metadata: Some(metadata).filter(|m| Some(m) != current.metadata.as_ref()),
            }
        } else {
            Edit {
                storage_class: self.class.clone(),
                content_type: text(&self.content_type),
                cache_control: text(&self.cache_control),
                metadata: None,
            }
        };
        let changes =
            edit.storage_class.is_some() || edit.content_type.is_some() || edit.cache_control.is_some() || edit.metadata.is_some();
        changes.then_some(edit)
    }
}

/// The Share dialog: a download or upload link that expires, or making a file public.
pub struct ShareForm {
    bucket: String,
    prefix: String,
    /// The selected file, or "" to share the folder for uploads.
    key: String,
    upload: bool,
    upload_name: String,
    amount: u32,
    /// Index into `UNITS`.
    unit: usize,
    url: String,
    note: String,
    error: String,
    busy: bool,
}

const UNITS: [(&str, u64); 3] = [("minutes", 60), ("hours", 3600), ("days", 86_400)];
/// Presigned links can last at most 7 days.
const MAX_LINK: u64 = 7 * 86_400;

impl ShareForm {
    pub fn new(bucket: String, prefix: String, key: String) -> Self {
        let upload = key.is_empty();
        ShareForm {
            bucket,
            prefix,
            key,
            upload,
            upload_name: String::new(),
            amount: 1,
            unit: 2,
            url: String::new(),
            note: String::new(),
            error: String::new(),
            busy: false,
        }
    }

    pub fn result(&mut self, result: R<(String, String)>) {
        self.busy = false;
        match result {
            Ok((url, note)) => (self.url, self.note, self.error) = (url, note, String::new()),
            Err(e) => (self.url, self.error) = (String::new(), e),
        }
    }

    fn secs(&self) -> u64 {
        (self.amount.max(1) as u64 * UNITS[self.unit].1).min(MAX_LINK)
    }
}

/// A one-field dialog. `None` while open, `Some(None)` on cancel, `Some(Some(name))` on OK.
fn ask_name(ctx: &egui::Context, title: &str, ok: &str, hint: &str, name: &mut String) -> Option<Option<String>> {
    let field = |ui: &mut egui::Ui| ui.add(egui::TextEdit::singleline(name).hint_text(hint).desired_width(340.0)).request_focus();
    let ok = modal(ctx, title, ok, false, field)?;
    Some((ok && !name.trim().is_empty()).then(|| name.trim().to_owned()))
}

/// Whether `query` (words, any order, any case) matches `label`.
fn matches(label: &str, query: &str) -> bool {
    let label = label.to_lowercase();
    query.to_lowercase().split_whitespace().all(|word| label.contains(word))
}

impl App {
    pub fn dialogs(&mut self, ctx: &egui::Context, act: &mut Option<Act>) {
        let mut dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        let (bucket, prefix) = (self.pane().bucket.clone(), self.pane().prefix.clone());
        // Each arm answers "keep the dialog open?".
        let keep = match &mut dialog {
            Dialog::None => false,
            Dialog::NewFolder(name) => match ask_name(ctx, "New folder", "Create", "Folder name", name) {
                Some(Some(name)) => {
                    if let Some(s3) = self.s3.clone() {
                        let key = format!("{prefix}{}/", name.trim_matches('/'));
                        let done = async move { s3.make_folder(&bucket, &key).await.map(|()| format!("Created folder {key}")) };
                        self.op("New folder", done, Msg::Refresh);
                    }
                    false
                }
                Some(None) => false,
                None => true,
            },
            Dialog::NewBucket(name) => match ask_name(ctx, "New bucket", "Create", "Bucket name: lowercase, unique across all of S3", name)
            {
                Some(Some(name)) => {
                    if let Some(s3) = self.s3.clone() {
                        let done = async move { s3.create_bucket(&name).await.map(|()| format!("Created bucket {name}")) };
                        self.op("New bucket", done, Msg::RefreshBuckets);
                    }
                    false
                }
                Some(None) => false,
                None => true,
            },
            Dialog::Rename { entry, name } => {
                let title = if entry.is_dir { "Rename folder" } else { "Rename" };
                match ask_name(ctx, title, "Rename", "New name", name) {
                    Some(Some(new)) if new.contains('/') => {
                        self.log.push("A name cannot contain /: use Cut and Paste to move things between folders".into());
                        true
                    }
                    Some(Some(new)) => {
                        let from_prefix = parent(&entry.key);
                        if entry.is_dir {
                            let to = (bucket.clone(), format!("{from_prefix}{new}/"));
                            self.transfer(bucket, vec![entry.clone()], entry.key.clone(), to, true);
                        } else {
                            let (from, to) = ((bucket.clone(), entry.key.clone()), (bucket, format!("{from_prefix}{new}")));
                            if from != to {
                                self.enqueue(Job::Copy { from, version: None, to, edit: None, remove_source: true });
                            }
                        }
                        false
                    }
                    Some(None) => false,
                    None => true,
                }
            }
            Dialog::DeleteObjects(entries) => {
                let folders = entries.iter().any(|e| e.is_dir);
                let title = match entries.as_slice() {
                    [one] => format!("Delete “{}”?", one.key[prefix.len().min(one.key.len())..].trim_end_matches('/')),
                    many => format!("Delete {} items?", many.len()),
                };
                let text =
                    format!("{}This cannot be undone.", if folders { "Folders are deleted with everything inside them. " } else { "" });
                match modal(ctx, &title, "Delete", true, |ui| confirm_text(ui, &text)) {
                    Some(true) => {
                        self.delete(bucket, std::mem::take(entries));
                        false
                    }
                    Some(false) => false,
                    None => true,
                }
            }
            Dialog::DeleteBucket(name) => {
                let title = format!("Delete bucket “{name}”?");
                match modal(ctx, &title, "Delete bucket", true, |ui| confirm_text(ui, "The bucket must already be empty.")) {
                    Some(true) => {
                        let name = std::mem::take(name);
                        for i in 0..self.panes.len() {
                            if self.panes[i].bucket == name {
                                self.panes[i] = crate::Pane::new(String::new(), String::new());
                            }
                        }
                        if let Some(s3) = self.s3.clone() {
                            let done = async move { s3.delete_bucket(&name).await.map(|()| format!("Deleted bucket {name}")) };
                            self.op("Delete bucket", done, Msg::RefreshBuckets);
                        }
                        false
                    }
                    Some(false) => false,
                    None => true,
                }
            }
            Dialog::DeleteVersion { bucket, key, version } => {
                let text = "This version is deleted for good. The other versions stay.";
                match modal(ctx, "Delete this version?", "Delete version", true, |ui| confirm_text(ui, text)) {
                    Some(true) => {
                        if let Some(s3) = self.s3.clone() {
                            let (b, k, id) = (bucket.clone(), key.clone(), version.id.clone());
                            let (b2, k2) = (b.clone(), k.clone());
                            self.op_any(
                                async move {
                                    s3.delete_version(&b, &k, &id).await?;
                                    s3.versions(&b, &k).await
                                },
                                move |r| Msg::Versions(b2, k2, r),
                            );
                        }
                        false
                    }
                    Some(false) => false,
                    None => true,
                }
            }
            Dialog::Edit(form) => self.edit_dialog(ctx, form),
            Dialog::Restore { bucket, keys, days, tier } => {
                let tiers = [
                    ("Standard", "Readable in about 3 to 5 hours"),
                    ("Bulk", "About 5 to 12 hours; the cheapest"),
                    ("Expedited", "Minutes, for Glacier only; costs the most"),
                ];
                let title = format!("Restore {}", count(keys.len(), "archived file"));
                let answer = modal(ctx, &title, "Restore", false, |ui| {
                    ui.set_max_width(420.0);
                    ui.label("A temporary copy is made readable. The archived original stays where it is.");
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Keep it readable for");
                        ui.add(egui::DragValue::new(days).range(1..=365).suffix(" days"));
                    });
                    ui.add_space(4.0);
                    for (i, (name, what)) in tiers.iter().enumerate() {
                        ui.radio_value(tier, i, format!("{name}: {what}"));
                    }
                });
                match answer {
                    Some(true) => {
                        if let Some(s3) = self.s3.clone() {
                            let (bucket, keys, days, tier) = (bucket.clone(), keys.clone(), *days as i32, tiers[*tier].0);
                            let done = async move {
                                for key in &keys {
                                    s3.restore(&bucket, key, days, tier).await.map_err(|e| format!("{key}: {e}"))?;
                                }
                                Ok(format!("Restore requested for {}. Properties shows when each is ready.", count(keys.len(), "file")))
                            };
                            self.op("Restore", done, Msg::Log);
                        }
                        false
                    }
                    Some(false) => false,
                    None => true,
                }
            }
            Dialog::Share(form) => self.share_dialog(ctx, form),
            Dialog::BucketDetails { name, rows } => {
                let title = format!("Bucket {name}");
                let shown = modal(ctx, &title, "", false, |ui| {
                    ui.set_min_width(460.0);
                    match rows {
                        None => drop(ui.spinner()),
                        Some(Err(e)) => drop(ui.colored_label(pal(ui).danger, e.as_str())),
                        Some(Ok(rows)) => {
                            egui::Grid::new("bucket").num_columns(2).spacing([20.0, 8.0]).show(ui, |ui| {
                                for (name, value) in rows {
                                    ui.weak(name);
                                    ui.add(egui::Label::new(value.as_str()).wrap().selectable(true));
                                    ui.end_row();
                                }
                            });
                        }
                    }
                });
                shown.is_none()
            }
            Dialog::Uploads { bucket, list, confirm_all } => self.uploads_dialog(ctx, bucket, list, confirm_all),
            Dialog::Update(release) => {
                let busy = self.transfer_totals().0;
                let mut text = "The new version is downloaded from the project's releases on GitHub and installed. \
                                S3 File Manager closes while that happens."
                    .to_owned();
                if busy > 0 {
                    text += &format!(" {} still running will stop.", count(busy, "transfer"));
                }
                let answer = modal(ctx, &format!("Update to version {}?", release.version), "Update", false, |ui| {
                    confirm_text(ui, &text);
                    ui.add_space(6.0);
                    ui.hyperlink_to("What's new in it", update::page());
                });
                match (answer, release.installer.clone()) {
                    (Some(true), Some((url, size))) => {
                        let done = Arc::new(AtomicU64::new(0));
                        self.updating = Some(done.clone());
                        self.op_any(async move { update::download(&url, size, &done).await }, Msg::Updated);
                        false
                    }
                    (Some(_), _) => false,
                    (None, _) => true,
                }
            }
            // Stays until the sign-in is through (or fails), which takes it away; Close only hides it.
            Dialog::Sso { url, code } => {
                let shown = modal(ctx, "Approve the sign-in in your browser", "", false, |ui| {
                    ui.set_max_width(420.0);
                    ui.label("The page that opened should show this code. Approve it only if it does.");
                    ui.add_space(10.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(code.as_str()).family(theme::bold()).size(44.0).extra_letter_spacing(3.0))
                    });
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak("Waiting for your approval…");
                        ui.hyperlink_to("Open the page again", url.as_str());
                    });
                });
                shown.is_none()
            }
            Dialog::Palette { query, chosen } => self.palette(ctx, query, chosen, act),
            Dialog::Accounts { idx, form, secret, error } => self.accounts_dialog(ctx, idx, form, secret, error, act),
        };
        if keep && matches!(self.dialog, Dialog::None) {
            self.dialog = dialog;
        }
    }

    /// Deletes `entries` of `bucket`; folders with everything in them.
    fn delete(&mut self, bucket: String, entries: Vec<Entry>) {
        let Some(s3) = self.s3.clone() else { return };
        let parallel = self.settings.parallel;
        self.op(
            "Delete",
            async move {
                let mut keys = Vec::new();
                for entry in entries {
                    if entry.is_dir {
                        keys.extend(s3.list_all(&bucket, &entry.key).await?.into_iter().map(|o| o.key));
                    } else {
                        keys.push(entry.key);
                    }
                }
                let count = keys.len();
                // One request deletes up to 1000 objects; a large delete sends several of them at once.
                let requests: Vec<_> = keys.chunks(1000).map(|batch| s3.delete(&bucket, batch.to_vec())).collect();
                futures_util::stream::iter(requests).buffer_unordered(parallel).try_collect::<()>().await?;
                Ok(format!("Deleted {} from {bucket}", crate::count(count, "object")))
            },
            Msg::Refresh,
        );
    }

    fn edit_dialog(&mut self, ctx: &egui::Context, form: &mut EditForm) -> bool {
        let count = form.files.len() + form.folders.len();
        let title = if form.single {
            format!("Edit {}", form.files[0].rsplit('/').next().unwrap_or_default())
        } else {
            format!("Edit {count} items")
        };
        let loading = form.single && form.current.is_none();
        let answer = modal(ctx, &title, "Save", false, |ui| {
            ui.set_width(460.0);
            let p = pal(ui);
            if loading {
                return drop(ui.spinner());
            }
            if let Some(Err(e)) = &form.current {
                return drop(ui.colored_label(p.danger, format!("{}  {e}", icon::ERROR)));
            }
            if !form.single {
                let folders = if form.folders.is_empty() { "" } else { ", including everything in the selected folders" };
                ui.label(RichText::new(format!("Changes apply to every file{folders}. Blank fields keep each file's own value.")).weak());
                ui.add_space(6.0);
            }
            egui::Grid::new("edit").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
                ui.label("Storage class");
                let shown = form.class.clone().unwrap_or_else(|| "Keep as is".into());
                egui::ComboBox::from_id_salt("class").selected_text(shown).width(260.0).show_ui(ui, |ui| {
                    if !form.single {
                        ui.selectable_value(&mut form.class, None, "Keep as is");
                    }
                    for class in s3::STORAGE_CLASSES {
                        ui.selectable_value(&mut form.class, Some(class.to_owned()), class);
                    }
                });
                ui.end_row();
                ui.label("Content type");
                ui.add(egui::TextEdit::singleline(&mut form.content_type).hint_text("e.g. text/html").desired_width(300.0));
                ui.end_row();
                ui.label("Cache-Control");
                ui.add(egui::TextEdit::singleline(&mut form.cache_control).hint_text("e.g. max-age=3600").desired_width(300.0));
                ui.end_row();
            });
            if form.class.as_deref().is_some_and(s3::is_archived) {
                ui.colored_label(p.warn, "Archived files must be restored before they can be read again.");
            }
            if form.single {
                ui.add_space(8.0);
                ui.label(section("METADATA (x-amz-meta-…)"));
                let mut remove = None;
                for (i, (key, value)) in form.metadata.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(key).hint_text("name").desired_width(150.0));
                        ui.add(egui::TextEdit::singleline(value).hint_text("value").desired_width(230.0));
                        flat(ui);
                        if theme::icon_button(ui, icon::CLOSE, "Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    form.metadata.remove(i);
                }
                flat(ui);
                if ui.button(format!("{}  Add metadata", icon::ADD)).clicked() {
                    form.metadata.push(Default::default());
                }
            }
            ui.add_space(6.0);
            ui.label(RichText::new("S3 makes these changes by copying each file onto itself.").small().weak());
        });
        match answer {
            Some(true) if loading => true,
            Some(true) => {
                let Some(edit) = form.edit() else {
                    self.log.push("Nothing changed".into());
                    return false;
                };
                let edit = Arc::new(edit);
                for key in &form.files {
                    let at = (form.bucket.clone(), key.clone());
                    self.enqueue(Job::Copy { from: at.clone(), version: None, to: at, edit: Some(edit.clone()), remove_source: false });
                }
                if let (Some(s3), false) = (self.s3.clone(), form.folders.is_empty()) {
                    let (bucket, folders) = (form.bucket.clone(), form.folders.clone());
                    self.op(
                        "Edit",
                        async move {
                            let mut jobs = Vec::new();
                            for folder in folders {
                                for object in s3.list_all(&bucket, &folder).await?.into_iter().filter(|o| !o.key.ends_with('/')) {
                                    let at = (bucket.clone(), object.key);
                                    jobs.push(Job::Copy {
                                        from: at.clone(),
                                        version: None,
                                        to: at,
                                        edit: Some(edit.clone()),
                                        remove_source: false,
                                    });
                                }
                            }
                            Ok(jobs)
                        },
                        Msg::Jobs,
                    );
                }
                self.show(Tab::Tasks);
                false
            }
            Some(false) => false,
            None => true,
        }
    }

    fn share_dialog(&mut self, ctx: &egui::Context, form: &mut ShareForm) -> bool {
        let mut ask: Option<u8> = None;
        let title = if form.key.is_empty() {
            format!("Share {}/{}", form.bucket, form.prefix)
        } else {
            format!("Share {}", form.key.rsplit('/').next().unwrap_or_default())
        };
        let answer = modal(ctx, &title, "", false, |ui| {
            ui.set_width(520.0);
            let p = pal(ui);
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!form.key.is_empty(), |ui| {
                    ui.selectable_value(&mut form.upload, false, format!("{}  Download link", icon::DOWNLOAD))
                });
                ui.selectable_value(&mut form.upload, true, format!("{}  Upload link", icon::UPLOAD));
            });
            ui.add_space(6.0);
            if form.upload {
                ui.label("Anyone with the link can upload one file, with this name, into this folder.");
                ui.horizontal(|ui| {
                    ui.weak(format!("{}/{}", form.bucket, form.prefix));
                    ui.add(egui::TextEdit::singleline(&mut form.upload_name).hint_text("file name, e.g. report.pdf").desired_width(220.0));
                });
            } else {
                ui.label("Anyone with the link can download this file until it expires.");
            }
            ui.horizontal(|ui| {
                ui.label("Expires after");
                ui.add(egui::DragValue::new(&mut form.amount).range(1..=10_080));
                egui::ComboBox::from_id_salt("unit").selected_text(UNITS[form.unit].0).width(90.0).show_ui(ui, |ui| {
                    for (i, (name, _)) in UNITS.iter().enumerate() {
                        ui.selectable_value(&mut form.unit, i, *name);
                    }
                });
                if form.amount as u64 * UNITS[form.unit].1 > MAX_LINK {
                    ui.colored_label(p.warn, "7 days at most");
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let ready = !form.upload || !form.upload_name.trim().is_empty();
                if ui.add_enabled_ui(ready && !form.busy, |ui| filled(ui, &format!("{}  Create link", icon::LINK), PRIMARY)).inner.clicked()
                {
                    ask = Some(0);
                }
                if form.busy {
                    ui.spinner();
                }
            });
            if !form.url.is_empty() {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let mut url = form.url.clone();
                    ui.add(egui::TextEdit::singleline(&mut url).desired_width(410.0).interactive(true));
                    if ui.button(format!("{}  Copy", icon::COPY)).clicked() {
                        ui.ctx().copy_text(form.url.clone());
                        form.note = "Copied to the clipboard.".into();
                    }
                });
                ui.label(RichText::new(&form.note).small().weak());
            }
            if !form.error.is_empty() {
                ui.colored_label(p.danger, format!("{}  {}", icon::ERROR, form.error));
            }
            if !form.key.is_empty() {
                ui.add_space(10.0);
                ui.separator();
                ui.label(section("PUBLIC ACCESS"));
                ui.label(RichText::new("A public file can be read by anyone who has its plain address, forever.").weak());
                ui.horizontal(|ui| {
                    if ui.button(format!("{}  Make public", icon::PUBLIC)).clicked() {
                        ask = Some(1);
                    }
                    if ui.button("Make private").clicked() {
                        ask = Some(2);
                    }
                });
            }
            ui.add_space(4.0);
            let footnote = "Links made with SSO or other temporary sign-ins stop working when that sign-in expires.";
            ui.label(RichText::new(footnote).small().weak());
        });
        if let (Some(what), Some(s3)) = (ask, self.s3.clone()) {
            form.busy = true;
            let (bucket, secs, upload) = (form.bucket.clone(), form.secs(), form.upload && what == 0);
            let key = if upload { format!("{}{}", form.prefix, form.upload_name.trim()) } else { form.key.clone() };
            let lasts = match secs {
                ..3600 => count((secs / 60) as usize, "minute"),
                ..86_400 => count((secs / 3600) as usize, "hour"),
                _ => count((secs / 86_400) as usize, "day"),
            };
            self.op_any(
                async move {
                    match what {
                        0 if upload => Ok((
                            s3.upload_url(&bucket, &key, secs).await?,
                            format!("Works for {lasts}. Upload with an HTTP PUT, e.g.  curl -T file \"<link>\""),
                        )),
                        0 => Ok((s3.url(&bucket, &key, secs).await?, format!("Works for {lasts}."))),
                        1 => {
                            s3.set_public(&bucket, &key, true).await?;
                            Ok((s3.public_url(&bucket, &key).await, "Public: anyone can open this address.".into()))
                        }
                        _ => s3.set_public(&bucket, &key, false).await.map(|()| (String::new(), "Private again.".into())),
                    }
                },
                Msg::Share,
            );
        }
        answer.is_none()
    }

    fn uploads_dialog(
        &mut self,
        ctx: &egui::Context,
        bucket: &mut String,
        list: &mut Option<R<Vec<s3::Upload>>>,
        confirm_all: &mut bool,
    ) -> bool {
        let mut abort: Option<Vec<s3::Upload>> = None;
        let (dates, now) = (self.settings.dates, self.now);
        let title = format!("Incomplete uploads in {bucket}");
        let shown = modal(ctx, &title, "", false, |ui| {
            ui.set_width(560.0);
            let p = pal(ui);
            ui.label(
                RichText::new("Uploads that were started in parts and never finished. Their parts are stored, and billed, until aborted.")
                    .weak(),
            );
            ui.add_space(6.0);
            match list {
                None => drop(ui.spinner()),
                Some(Err(e)) => drop(ui.colored_label(p.danger, e.as_str())),
                Some(Ok(uploads)) if uploads.is_empty() => drop(ui.label(format!("{}  None: nothing is being billed for.", icon::CHECK))),
                Some(Ok(uploads)) => {
                    egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                        egui::Grid::new("uploads").num_columns(3).spacing([16.0, 6.0]).show(ui, |ui| {
                            for upload in uploads.iter() {
                                ui.add_sized([300.0, 20.0], egui::Label::new(&upload.key).truncate()).on_hover_text(&upload.key);
                                ui.weak(theme::list_date(upload.initiated, dates, now)).on_hover_text(theme::date_tip(upload.initiated));
                                if ui.small_button("Abort").clicked() {
                                    abort = Some(vec![upload.clone()]);
                                }
                                ui.end_row();
                            }
                        });
                    });
                    ui.add_space(6.0);
                    let all = RichText::new(if *confirm_all { "Click again to abort them all" } else { "Abort all" }).color(p.danger);
                    if ui.button(all).clicked() {
                        if *confirm_all {
                            abort = Some(uploads.clone());
                        }
                        *confirm_all = !*confirm_all;
                    }
                }
            }
        });
        if let (Some(uploads), Some(s3)) = (abort, self.s3.clone()) {
            *list = None;
            *confirm_all = false;
            let (b, name) = (bucket.clone(), bucket.clone());
            self.op_any(
                async move {
                    for upload in &uploads {
                        s3.abort_upload(&b, &upload.key, &upload.id).await?;
                    }
                    s3.uploads(&b).await
                },
                move |r| Msg::Uploads(name, r),
            );
        }
        shown.is_none()
    }

    /// Every command, for the palette: label, shortcut, and what it does.
    fn commands(&self) -> Vec<(String, &'static str, Act)> {
        let mut list: Vec<(String, &'static str, Act)> = vec![
            ("Go to address…".into(), "Ctrl+L", Act::Address),
            ("Back".into(), "Alt+Left", Act::Back),
            ("Forward".into(), "Alt+Right", Act::Forward),
            ("Up one folder".into(), "Backspace", Act::Up),
            ("Reload folder".into(), "F5", Act::Refresh),
            ("New tab".into(), "Ctrl+T", Act::NewTab),
            ("Close tab".into(), "Ctrl+W", Act::CloseTab(self.active)),
            ("Upload files…".into(), "", Act::UploadFiles),
            ("Upload folder…".into(), "", Act::UploadFolder),
            ("New folder…".into(), "", Act::NewFolder),
            ("Download selected".into(), "", Act::Download),
            ("Preview selected file".into(), "Space", Act::Preview),
            ("Copy selected".into(), "Ctrl+C", Act::Clip(false)),
            ("Cut selected".into(), "Ctrl+X", Act::Clip(true)),
            ("Paste here".into(), "Ctrl+V", Act::Paste),
            ("Rename selected".into(), "F2", Act::Rename),
            ("Delete selected".into(), "Del", Act::Delete),
            ("Edit properties of selected…".into(), "", Act::Edit),
            ("Restore selected from archive…".into(), "", Act::Restore),
            ("Versions of selected file".into(), "", Act::Versions),
            ("Share…".into(), "", Act::Share),
            ("Properties / size".into(), "", Act::Props),
            ("Copy s3:// path".into(), "", Act::CopyUri),
            ("Map this folder as a drive".into(), "", Act::MapDrive(self.pane().bucket.clone(), self.pane().prefix.clone())),
            ("New bucket…".into(), "", Act::NewBucket),
            ("Reload bucket list".into(), "", Act::ReloadBuckets),
            ("Toggle light / dark theme".into(), "", Act::ToggleTheme),
            ("Show transfers".into(), "", Act::Show(Tab::Tasks)),
            ("Show log".into(), "", Act::Show(Tab::Log)),
            ("Manage accounts…".into(), "", Act::ManageAccounts),
            ("Check for a new version".into(), "", Act::CheckUpdates),
        ];
        if let Some(release) = &self.update {
            list.push((format!("Update to version {}…", release.version), "", Act::Update));
        }
        let bucket = &self.pane().bucket;
        if !bucket.is_empty() {
            list.push((format!("Bucket details: {bucket}"), "", Act::BucketDetails(bucket.clone())));
            list.push((format!("Incomplete uploads: {bucket}"), "", Act::Uploads(bucket.clone())));
            list.push((format!("Calculate size: {bucket}"), "", Act::Size(bucket.clone(), String::new())));
        }
        if self.accounts.get(self.current).is_some_and(|a| a.auth == Auth::Sso) {
            list.push(("SSO sign in".into(), "", Act::SsoLogin));
        }
        list.extend(
            self.drives.iter().enumerate().map(|(i, m)| (format!("Disconnect drive: {} ({})", m.place, m.bucket), "", Act::Unmap(i))),
        );
        if cfg!(windows) {
            list.push(("Allow files over 50 MB in mapped drives…".into(), "", Act::AllowLargeFiles));
        }
        list.extend(self.accounts.iter().enumerate().map(|(i, a)| (format!("Switch account: {}", a.name), "", Act::SwitchAccount(i))));
        list.extend(self.buckets.iter().map(|b| (format!("Open bucket: {b}"), "", Act::Open(b.clone(), String::new()))));
        list
    }

    fn palette(&mut self, ctx: &egui::Context, query: &mut String, chosen: &mut usize, act: &mut Option<Act>) -> bool {
        let found: Vec<(String, &'static str, Act)> = self.commands().into_iter().filter(|(label, ..)| matches(label, query)).collect();
        let (down, up, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, egui::Key::Enter),
            )
        });
        if down {
            *chosen = (*chosen + 1).min(found.len().saturating_sub(1));
        }
        if up {
            *chosen = chosen.saturating_sub(1);
        }
        *chosen = (*chosen).min(found.len().saturating_sub(1));
        let mut run = enter.then_some(*chosen).filter(|_| !found.is_empty());
        let frame = egui::Frame::window(&ctx.global_style()).inner_margin(10);
        let area = egui::Modal::default_area(egui::Id::unique("palette")).anchor(egui::Align2::CENTER_TOP, [0.0, 90.0]);
        let shown = egui::Modal::new(egui::Id::unique("palette")).area(area).frame(frame).show(ctx, |ui| {
            ui.set_width(560.0);
            let p = pal(ui);
            let search = RichText::new(icon::SEARCH).weak();
            let field = egui::TextEdit::singleline(query)
                .hint_text("Type a command, bucket or account")
                .prefix(search)
                .desired_width(f32::INFINITY);
            let field = ui.add(field.margin(egui::Margin::symmetric(8, 6)));
            field.request_focus();
            if field.changed() {
                *chosen = 0;
            }
            ui.add_space(4.0);
            egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                flat(ui);
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                    for (i, (label, keys, _)) in found.iter().enumerate().take(60) {
                        let row = ui.add(egui::Button::selectable(i == *chosen, label.as_str()).shortcut_text(kbd(keys)));
                        if i == *chosen && (up || down) {
                            row.scroll_to_me(None);
                        }
                        if row.clicked() {
                            run = Some(i);
                        }
                    }
                });
                if found.is_empty() {
                    ui.colored_label(p.muted, "Nothing matches.");
                }
            });
        });
        if let Some(i) = run {
            *act = Some(found[i].2.clone());
            return false;
        }
        !shown.should_close()
    }

    fn accounts_dialog(
        &mut self,
        ctx: &egui::Context,
        idx: &mut usize,
        form: &mut Account,
        secret: &mut String,
        error: &mut String,
        act: &mut Option<Act>,
    ) -> bool {
        let (mut switch, mut delete, mut import) = (None, false, false);
        let count = self.accounts.len();
        let field = |ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str, password: bool| {
            ui.label(label);
            ui.add(egui::TextEdit::singleline(value).hint_text(hint).password(password).desired_width(360.0));
            ui.end_row();
        };
        let answer = modal(ctx, "Accounts", "Save and connect", false, |ui| {
            let p = pal(ui);
            ui.horizontal_top(|ui| {
                // Left: every account, grouped by folder.
                ui.vertical(|ui| {
                    ui.set_width(220.0);
                    ui.label(section("SAVED ACCOUNTS"));
                    egui::ScrollArea::vertical().max_height(330.0).auto_shrink([false, true]).show(ui, |ui| {
                        flat(ui);
                        let rows = Layout::top_down_justified(Align::LEFT);
                        ui.with_layout(rows, |ui| account_tree(ui, &self.accounts, "", *idx, false, &mut switch));
                    });
                    ui.separator();
                    ui.horizontal(|ui| {
                        flat(ui);
                        if ui.button(format!("{}  New", icon::ADD)).clicked() {
                            switch = Some(count);
                        }
                        let hint = "An exported Accounts File (XML) or AWS credentials file";
                        if ui.button(format!("{}  Import…", icon::IMPORT)).on_hover_text(hint).clicked() {
                            import = true;
                        }
                    });
                });
                ui.add_space(12.0);
                // Right: the selected account.
                ui.vertical(|ui| {
                    ui.label(section(if *idx < count { "ACCOUNT" } else { "NEW ACCOUNT" }));
                    egui::Grid::new("account").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
                        field(ui, "Name", &mut form.name, "", false);
                        field(ui, "Folder", &mut form.folder, "optional, e.g. Clients/Acme", false);
                        ui.label("Sign in with");
                        ui.horizontal(|ui| {
                            ui.selectable_value(&mut form.auth, Auth::Keys, "Access keys");
                            ui.selectable_value(&mut form.auth, Auth::Sso, "SSO");
                            ui.selectable_value(&mut form.auth, Auth::Profile, "AWS profile");
                        });
                        ui.end_row();
                        match form.auth {
                            Auth::Keys => {
                                field(ui, "Access key ID", &mut form.access_key, "", false);
                                field(ui, "Secret access key", secret, "blank = keep the stored secret", true);
                            }
                            Auth::Sso => {
                                field(ui, "SSO start URL", &mut form.sso_start_url, "https://example.awsapps.com/start", false);
                                field(ui, "SSO region", &mut form.sso_region, "where IAM Identity Center lives, e.g. us-east-1", false);
                                field(ui, "Account ID", &mut form.sso_account_id, "12 digits", false);
                                field(ui, "Role name", &mut form.sso_role_name, "permission set, e.g. AdministratorAccess", false);
                            }
                            Auth::Profile => {
                                field(ui, "AWS profile", &mut form.profile, "blank = default AWS credential chain", false);
                            }
                        }
                        let region_hint = if form.auth == Auth::Profile { "blank = from the profile" } else { "blank = us-east-1" };
                        field(ui, "Region", &mut form.region, region_hint, false);
                        if form.auth != Auth::Sso {
                            field(ui, "Endpoint URL", &mut form.endpoint, "blank = Amazon S3, e.g. http://localhost:9000", false);
                            ui.label("");
                            ui.checkbox(&mut form.path_style, "Path-style addressing (MinIO and similar)");
                            ui.end_row();
                        }
                    });
                    ui.add_space(4.0);
                    let store = if cfg!(target_os = "macos") {
                        "the macOS Keychain"
                    } else if cfg!(windows) {
                        "Windows Credential Manager"
                    } else {
                        "your desktop's keyring (Secret Service)"
                    };
                    let note = format!("Secret keys and SSO tokens are kept in {store}, not in the accounts file.");
                    ui.label(RichText::new(note).small().weak());
                    if !error.is_empty() {
                        ui.label(RichText::new(format!("{}  {error}", icon::ERROR)).color(p.danger));
                    }
                    if *idx < count {
                        flat(ui);
                        // The menu is the "are you sure?": one stray click does not lose an account.
                        ui.menu_button(RichText::new(format!("{}  Delete this account", icon::DELETE)).color(p.danger), |ui| {
                            delete = ui.button("Delete it, and its stored secret key").clicked();
                        });
                    }
                });
            });
        });
        if import {
            let picked = rfd::FileDialog::new()
                .set_title("Import accounts")
                .add_filter("Accounts File or AWS credentials file", &["xml", "ini", "txt", "*"])
                .add_filter("All files", &["*"])
                .pick_file();
            if let Some(path) = picked {
                self.import(&path);
            }
            return true;
        }
        if let Some(i) = switch {
            *idx = i;
            *form = self.accounts.get(i).cloned().unwrap_or(Account { auth: Auth::Keys, ..Default::default() });
            secret.clear();
            error.clear();
            return true;
        }
        if delete {
            let removed = self.accounts.remove(*idx);
            if !removed.access_key.is_empty() {
                let _ = keyring::Entry::new(KEYRING, &removed.access_key).and_then(|e| e.delete_credential());
            }
            self.current = 0;
            self.save_accounts();
            *act = Some(Act::Connect);
            return false;
        }
        match answer {
            Some(true) => {
                form.name = form.name.trim().to_owned();
                form.access_key = form.access_key.trim().to_owned();
                let folder: Vec<&str> = form.folder.split('/').map(str::trim).filter(|part| !part.is_empty()).collect();
                form.folder = folder.join("/");
                if form.name.is_empty() {
                    *error = "Give the account a name.".into();
                    return true;
                }
                if form.auth == Auth::Keys && !form.access_key.is_empty() && !secret.is_empty() {
                    let stored = keyring::Entry::new(KEYRING, &form.access_key).and_then(|e| e.set_password(secret));
                    if let Err(e) = stored {
                        *error = format!("Could not store the secret key: {e}");
                        return true;
                    }
                }
                self.remember_tabs();
                if *idx < count {
                    self.accounts[*idx] = form.clone();
                } else {
                    self.accounts.push(form.clone());
                }
                self.current = *idx;
                self.save_accounts();
                *act = Some(Act::Connect);
                false
            }
            Some(false) => false,
            None => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_matches_words_in_any_order() {
        assert!(matches("Open bucket: my-logs", "logs open"));
        assert!(matches("Upload files…", "UPL"));
        assert!(!matches("Upload files…", "upload folder"));
        assert!(matches("anything", ""));
    }

    #[test]
    fn one_file_edit_sends_only_what_changed() {
        let entry = Entry { key: "a.txt".into(), ..Default::default() };
        let mut form = EditForm::new("b".into(), &[entry]);
        let current = Edit {
            storage_class: Some("STANDARD".into()),
            content_type: Some("text/plain".into()),
            cache_control: None,
            metadata: Some(HashMap::from([("owner".into(), "me".into())])),
        };
        form.loaded("a.txt", Ok(current));
        assert!(form.edit().is_none(), "nothing touched, nothing sent");
        form.class = Some("GLACIER".into());
        form.metadata.push(("Team".into(), "ops".into()));
        let edit = form.edit().unwrap();
        assert_eq!(edit.storage_class.as_deref(), Some("GLACIER"));
        assert_eq!(edit.content_type, None);
        let metadata = edit.metadata.unwrap();
        assert_eq!(metadata.get("team").map(String::as_str), Some("ops"), "names are lower-cased, as S3 stores them");
        assert_eq!(metadata.len(), 2);
    }
}
