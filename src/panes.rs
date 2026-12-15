//! The window's panes: top bar, bucket list, folder tabs with their file table, status bar and bottom panel.

use crate::theme::{self, Dates, PRIMARY, ROW, chip, empty_state, filled, flat, icon, icon_button, kbd, pal, section, skeleton};
use crate::{Account, Act, App, Dialog, Job, Tab, below, parse_address, s3, tree};
use eframe::egui;
use egui::{Align, Button, Layout, RichText};
use egui_extras::{Column, TableBuilder};
use s3::State;
use std::collections::BTreeSet;
use std::sync::atomic::Ordering::Relaxed;

/// What the current selection allows, for the toolbar and the right-click menu.
struct Sel {
    count: usize,
    /// Exactly one file.
    file: bool,
    /// Exactly one folder.
    folder: Option<String>,
    archived: bool,
}

/// A menu or toolbar button with its shortcut shown beside it (in menus) or in the tooltip (in toolbars).
fn command(ui: &mut egui::Ui, glyph: &str, label: &str, keys: &str, menu: bool) -> bool {
    let text = format!("{glyph}  {label}");
    let response = if menu && !keys.is_empty() {
        ui.add(Button::new(text).shortcut_text(kbd(keys)))
    } else if keys.is_empty() {
        ui.button(text)
    } else {
        ui.button(text).on_hover_text(theme::keys(keys))
    };
    response.clicked()
}

/// A − or + button. The sign is drawn: the font's own sit at lowercase height, which is low in a button.
fn stepper(ui: &mut egui::Ui, plus: bool, tip: &str) -> bool {
    let button = ui.add(Button::new("").min_size(egui::vec2(26.0, 0.0))).on_hover_text(tip);
    let (painter, centre) = (ui.painter(), button.rect.center());
    let (x, y) = (painter.round_to_pixel_center(centre.x), painter.round_to_pixel_center(centre.y));
    let stroke = egui::Stroke::new(1.5, ui.style().interact(&button).fg_stroke.color);
    painter.hline(x - 4.5..=x + 4.5, y, stroke);
    if plus {
        painter.vline(x, y - 4.5..=y + 4.5, stroke);
    }
    button.clicked()
}

/// How far each level of the tree is indented.
const INDENT: f32 = 14.0;

/// One row of the sidebar tree: the arrow (`None` for a folder known to hold no folders), then the name.
/// Call it under an id of its own (`push_id` with the row's key): rows come and go as folders open, and
/// positional ids would hand a click, or the focus, to whichever row moved into the place.
/// `here` marks the folder the current tab is in with an accent bar. Says whether the arrow was clicked.
fn tree_row(ui: &mut egui::Ui, depth: usize, arrow: Option<bool>, label: String, selected: bool, here: bool) -> (bool, egui::Response) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.add_space(depth as f32 * INDENT);
        let toggled = match arrow {
            Some(open) => {
                let (glyph, tip) =
                    if open { (icon::CHEVRON_DOWN, "Hide the folders inside") } else { (icon::CHEVRON, "Show the folders inside") };
                let arrow = Button::new(RichText::new(glyph).size(12.0)).frame_when_inactive(false).min_size(egui::vec2(20.0, 0.0));
                let arrow = ui.add(arrow).on_hover_text(tip);
                // Enter in the file list must not also work the arrow clicked last.
                arrow.surrender_focus();
                arrow.clicked()
            }
            None => {
                ui.add_space(20.0);
                false
            }
        };
        // Justified, so the name starts at the left and the row reaches the right edge.
        let row =
            ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| ui.add(Button::selectable(selected, label).truncate())).inner;
        if here {
            // An accent bar marks where the tab is, so it is not told apart by tint alone.
            let bar = egui::Rect::from_min_max(row.rect.left_top() + egui::vec2(0.0, 7.0), row.rect.left_bottom() + egui::vec2(3.0, -7.0));
            ui.painter().rect_filled(bar, 2, pal(ui).accent);
        }
        (toggled, row)
    })
    .inner
}

/// The folders inside one expanded tree node, and theirs if expanded, `depth` levels in.
#[allow(clippy::too_many_arguments)]
fn folder_rows(
    ui: &mut egui::Ui,
    tree: &tree::Tree,
    bucket: &str,
    prefix: &str,
    depth: usize,
    here: (&str, &str),
    asks: &mut Vec<tree::Ask>,
    act: &mut Option<Act>,
) {
    let key = (bucket.to_owned(), prefix.to_owned());
    let Some(node) = tree.nodes.get(&key) else { return };
    let lead = |ui: &mut egui::Ui| ui.add_space(depth as f32 * INDENT + 20.0);
    let children = match &node.children {
        None => return drop(ui.horizontal(|ui| (lead(ui), ui.spinner()))),
        Some(Err(e)) => {
            let text = RichText::new(format!("{}  Could not list", icon::ERROR)).weak();
            return drop(ui.horizontal(|ui| (lead(ui), ui.label(text).on_hover_text(e.as_str()))));
        }
        Some(Ok(children)) => children,
    };
    for child in children {
        let child_key = (bucket.to_owned(), child.clone());
        let open = tree.open.contains(&child_key);
        let none_inside =
            tree.nodes.get(&child_key).is_some_and(|n| n.more.is_none() && matches!(&n.children, Some(Ok(c)) if c.is_empty()));
        let is_here = here == (bucket, child.as_str());
        let label = format!("{}  {}", if open { icon::FOLDER_OPEN } else { icon::FOLDER }, tree::name(child));
        let (toggled, row) =
            ui.push_id(&child_key, |ui| tree_row(ui, depth, (!none_inside).then_some(open), label, is_here, is_here)).inner;
        if toggled {
            asks.push(tree::Ask::Toggle(child_key.clone()));
        }
        let row = row.on_hover_text(format!("{bucket}/{child}"));
        if row.clicked() {
            *act = Some(Act::Open(bucket.to_owned(), child.clone()));
        }
        if row.middle_clicked() {
            *act = Some(Act::OpenInTab(bucket.to_owned(), child.clone()));
        }
        row.context_menu(|ui| {
            let mut set = |a: Act| *act = Some(a);
            if command(ui, icon::ADD, "Open in new tab", "Middle-click", true) {
                set(Act::OpenInTab(bucket.to_owned(), child.clone()));
            }
            if command(ui, icon::SIZE, "Calculate size", "", true) {
                set(Act::Size(bucket.to_owned(), child.clone()));
            }
            if command(ui, icon::HARD_DRIVE, "Map as drive", "", true) {
                set(Act::MapDrive(bucket.to_owned(), child.clone()));
            }
        });
        if open {
            folder_rows(ui, tree, bucket, child, depth + 1, here, asks, act);
        }
    }
    if node.more.is_some() {
        ui.horizontal(|ui| {
            lead(ui);
            if ui.link(RichText::new("Show more…").small()).on_hover_text("Lists the next 1000 entries of this folder").clicked() {
                asks.push(tree::Ask::More(key.clone()));
            }
        });
    }
}

/// The selection's commands. `menu` is the right-click menu: everything, in a column. Otherwise the
/// toolbar: the common ones as buttons and the rest under More.
fn selection_actions(ui: &mut egui::Ui, act: &mut Option<Act>, sel: &Sel, menu: bool) {
    let mut set = |a: Act| *act = Some(a);
    if menu {
        if let Some(folder) = &sel.folder {
            if command(ui, icon::FOLDER_OPEN, "Open", "Enter", true) {
                set(Act::Open(String::new(), folder.clone()));
            }
            if command(ui, icon::ADD, "Open in new tab", "Middle-click", true) {
                set(Act::OpenInTab(String::new(), folder.clone()));
            }
            if command(ui, icon::HARD_DRIVE, "Map as drive", "", true) {
                set(Act::MapDrive(String::new(), folder.clone()));
            }
            ui.separator();
        }
    }
    if sel.file && command(ui, icon::PREVIEW, "Preview", "Space", menu) {
        set(Act::Preview);
    }
    if command(ui, icon::DOWNLOAD, "Download", "", menu) {
        set(Act::Download);
    }
    if sel.file && command(ui, icon::SHARE, "Share", "", menu) {
        set(Act::Share);
    }
    if menu {
        ui.separator();
    }
    if command(ui, icon::COPY, "Copy", "Ctrl+C", menu) {
        set(Act::Clip(false));
    }
    if command(ui, icon::CUT, "Cut", "Ctrl+X", menu) {
        set(Act::Clip(true));
    }
    if sel.count == 1 && command(ui, icon::RENAME, "Rename", "F2", menu) {
        set(Act::Rename);
    }
    let more = |ui: &mut egui::Ui, set: &mut dyn FnMut(Act)| {
        if command(ui, icon::EDIT, "Edit properties…", "", true) {
            set(Act::Edit);
        }
        if sel.archived && command(ui, icon::RESTORE, "Restore from archive…", "", true) {
            set(Act::Restore);
        }
        if sel.file && command(ui, icon::VERSIONS, "Versions", "", true) {
            set(Act::Versions);
        }
        let props = if sel.file { "Properties" } else { "Size and properties" };
        if sel.count == 1 && command(ui, icon::INFO, props, "", true) {
            set(Act::Props);
        }
        if command(ui, icon::LINK, "Copy s3:// path", "", true) {
            set(Act::CopyUri);
        }
    };
    if menu {
        ui.separator();
        more(ui, &mut set);
    } else {
        ui.menu_button(format!("More  {}", icon::CHEVRON_DOWN), |ui| more(ui, &mut set));
    }
    ui.separator();
    let delete = RichText::new(format!("{}  Delete", icon::DELETE)).color(pal(ui).danger);
    let delete = if menu { ui.add(Button::new(delete).shortcut_text(kbd("Del"))) } else { ui.button(delete).on_hover_text("Del") };
    if delete.clicked() {
        set(Act::Delete);
    }
}

/// One group per sub-folder of `path`, then the accounts directly in it. Drives both the
/// account menu (`menu`: groups are sub-menus) and the Accounts dialog (collapsible groups).
pub fn account_tree(ui: &mut egui::Ui, accounts: &[Account], path: &str, current: usize, menu: bool, pick: &mut Option<usize>) {
    let children: BTreeSet<&str> =
        accounts.iter().filter_map(|a| below(&a.folder, path)?.split('/').next()).filter(|child| !child.is_empty()).collect();
    for child in children {
        let sub = if path.is_empty() { child.to_owned() } else { format!("{path}/{child}") };
        let title = format!("{}  {child}", icon::FOLDER);
        if menu {
            ui.menu_button(title, |ui| account_tree(ui, accounts, &sub, current, menu, pick));
        } else {
            egui::CollapsingHeader::new(title)
                .id_salt(sub.as_str())
                .default_open(true)
                .show(ui, |ui| account_tree(ui, accounts, &sub, current, menu, pick));
        }
    }
    for (i, account) in accounts.iter().enumerate() {
        if below(&account.folder, path) == Some("") && ui.selectable_label(i == current, account.name.as_str()).clicked() {
            *pick = Some(i);
        }
    }
}

/// "1.2 MB/s" and "3m 20s left", from bytes per second and bytes to go.
fn speed(rate: f64, left: u64) -> String {
    if rate < 1.0 {
        return String::new();
    }
    let secs = (left as f64 / rate) as u64;
    let eta = match secs {
        0 => String::new(),
        1..60 => format!(", {secs}s left"),
        60..3600 => format!(", {}m {}s left", secs / 60, secs % 60),
        _ => format!(", {}h {}m left", secs / 3600, secs / 60 % 60),
    };
    format!("{}/s{eta}", s3::human(rate as u64))
}

impl App {
    pub fn top_bar(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        ui.horizontal_centered(|ui| {
            let logo = egui::Image::from_bytes("bytes://app-icon", include_bytes!("../assets/icons/128x128.png"));
            ui.add(logo.fit_to_exact_size(egui::vec2(26.0, 26.0)));
            ui.label(RichText::new("S3 File Manager").family(theme::bold()).size(15.0));
            ui.add_space(12.0);
            let account = self.accounts.get(self.current);
            let name = account.map_or("No account", |a| a.name.as_str());
            let sso = account.is_some_and(|a| a.auth == crate::Auth::Sso);
            let (mut pick, mut manage) = (None, false);
            ui.menu_button(format!("{}  {name}  {}", icon::ACCOUNT, icon::CHEVRON_DOWN), |ui| {
                account_tree(ui, &self.accounts, "", self.current, true, &mut pick);
                ui.separator();
                manage = ui.button(format!("{}  Manage accounts…", icon::SETTINGS)).clicked();
            })
            .response
            .on_hover_text("Switch account");
            manage |= icon_button(ui, icon::SETTINGS, "Manage accounts").clicked();
            if let Some(i) = pick {
                *act = Some(Act::SwitchAccount(i));
            }
            if manage {
                *act = Some(Act::ManageAccounts);
            }
            let sign_in = format!("{}  SSO sign in", icon::KEY);
            if sso && ui.button(sign_in).on_hover_text("Opens your browser to approve the sign-in").clicked() {
                *act = Some(Act::SsoLogin);
            }
            if self.s3.is_none() && self.conn_gen > 0 && !self.accounts.is_empty() {
                ui.spinner();
                ui.weak("Connecting…");
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                flat(ui);
                let dark = ui.visuals().dark_mode;
                if icon_button(ui, if dark { icon::SUN } else { icon::MOON }, if dark { "Light theme" } else { "Dark theme" }).clicked() {
                    *act = Some(Act::ToggleTheme);
                }
                let commands = ui.add(Button::new(format!("{}  Commands", icon::COMMAND)).shortcut_text(kbd("Ctrl+K")));
                if commands.on_hover_text("Search every command").clicked() {
                    *act = Some(Act::Palette);
                }
                let mut parallel = self.settings.parallel;
                // Stays open while the number is changed, unlike a menu of commands.
                let stay = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
                egui::containers::menu::MenuButton::new(format!("{}  Settings", icon::SETTINGS)).config(stay).ui(ui, |ui| {
                    ui.set_max_width(300.0);
                    // A menu draws its widgets bare until hovered; the number should look like the field it is.
                    ui.visuals_mut().widgets = ui.ctx().global_style().visuals.widgets.clone();
                    ui.label(section("TRANSFERS"));
                    ui.horizontal(|ui| {
                        ui.label("Run at once");
                        if stepper(ui, false, "Fewer") {
                            parallel = parallel.saturating_sub(1).max(1);
                        }
                        ui.add(egui::DragValue::new(&mut parallel).range(1..=crate::MAX_PARALLEL).speed(0.1))
                            .on_hover_text("Drag, or click and type");
                        if stepper(ui, true, "More") {
                            parallel = (parallel + 1).min(crate::MAX_PARALLEL);
                        }
                    });
                    let what = "Uploads, downloads, copies and moves running together, and the requests a large delete \
                                sends at once. More is quicker for many small files; changes apply straight away.";
                    ui.add(egui::Label::new(RichText::new(what).small().weak()).wrap());
                    ui.add_space(6.0);
                    ui.label(section("UPDATES"));
                    ui.checkbox(&mut self.settings.check_updates, "Look for a new version at startup")
                        .on_hover_text("Asks GitHub for the latest release. Nothing about you or your buckets is sent.");
                    ui.weak(format!("This is version {}.", env!("CARGO_PKG_VERSION")));
                });
                if parallel != self.settings.parallel {
                    self.slots.resize(self.settings.parallel, parallel);
                    self.settings.parallel = parallel;
                }
                if let Some(done) = &self.updating {
                    let size = self.update.as_ref().and_then(|u| u.installer.as_ref()).map_or(0, |i| i.1).max(1);
                    ui.label(format!("Downloading the update… {}%", done.load(Relaxed) * 100 / size));
                    ui.spinner();
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                } else if let Some(release) = &self.update {
                    let label = format!("{}  Update to {}", icon::DOWNLOAD, release.version);
                    if filled(ui, &label, PRIMARY).on_hover_text("A newer version is out: download and install it").clicked() {
                        *act = Some(Act::Update);
                    }
                }
            });
        });
    }

    /// The bucket folders mapped as drives, at the foot of the sidebar.
    fn drives_list(&self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        ui.separator();
        ui.label(section("DRIVES"));
        flat(ui);
        for (i, m) in self.drives.iter().enumerate() {
            let name = if m.folder.is_empty() { m.bucket.clone() } else { format!("{}/{}", m.bucket, m.folder.trim_end_matches('/')) };
            let (open, close) = egui::Sides::new().shrink_left().show(
                ui,
                |ui| {
                    let label = format!("{}  {}  {name}", icon::HARD_DRIVE, m.place);
                    ui.add(Button::new(label).truncate()).on_hover_text(format!("Open {}", m.place)).clicked()
                },
                |ui| icon_button(ui, icon::CLOSE, "Disconnect").clicked(),
            );
            if open {
                *act = Some(Act::OpenDrive(i));
            }
            if close {
                *act = Some(Act::Unmap(i));
            }
        }
        if cfg!(windows) {
            let tip = "Windows' WebDAV client refuses files over 50 MB until this is changed. Needs administrator approval.";
            if ui.add(Button::new(RichText::new("Allow files over 50 MB…").small().weak())).on_hover_text(tip).clicked() {
                *act = Some(Act::AllowLargeFiles);
            }
        }
    }

    pub fn bucket_pane(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        if !self.drives.is_empty() {
            egui::Panel::bottom("drives").frame(egui::Frame::new()).show(ui, |ui| self.drives_list(ui, act));
        }
        egui::Sides::new().show(
            ui,
            |ui| {
                ui.label(section("BUCKETS"));
                if !self.buckets.is_empty() {
                    ui.label(RichText::new(self.buckets.len().to_string()).size(11.0).weak());
                }
            },
            |ui| {
                flat(ui);
                if icon_button(ui, icon::ADD, "New bucket").clicked() {
                    *act = Some(Act::NewBucket);
                }
                if icon_button(ui, icon::REFRESH, "Reload the bucket list").clicked() {
                    *act = Some(Act::ReloadBuckets);
                }
            },
        );
        let filter = self.bucket_filter.trim().to_lowercase();
        let shown: Vec<&String> = self.buckets.iter().filter(|b| b.to_lowercase().contains(&filter)).collect();
        // Typing filters the list. Enter opens the only match, or the exact name typed: that is how to reach a
        // bucket the account may use but not list.
        let search = RichText::new(icon::SEARCH).weak();
        let field =
            egui::TextEdit::singleline(&mut self.bucket_filter).hint_text("Filter buckets").prefix(search).desired_width(f32::INFINITY);
        let field = ui.add(field).on_hover_text("Type to filter. Enter opens the match, or a bucket by its exact name.");
        if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && !filter.is_empty() {
            let typed = self.bucket_filter.trim().to_owned();
            let bucket = match shown.as_slice() {
                [only] => (*only).clone(),
                _ => typed,
            };
            *act = Some(Act::Open(bucket, String::new()));
            self.bucket_filter.clear();
        }
        ui.add_space(2.0);
        let (mut forget, mut asks) = (None, Vec::new());
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if shown.is_empty() && self.s3.is_some() {
                let text = if filter.is_empty() {
                    "No buckets listed for this account."
                } else {
                    "No bucket matches. Press Enter to open it by name."
                };
                ui.add(egui::Label::new(RichText::new(text).weak()).wrap());
            }
            flat(ui);
            // A dense list: the rows are their own separation.
            ui.spacing_mut().item_spacing.y = 2.0;
            let (open_bucket, open_prefix) = (self.pane().bucket.clone(), self.pane().prefix.clone());
            ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                for bucket in shown {
                    let open = *bucket == open_bucket;
                    let key = (bucket.clone(), String::new());
                    let expanded = self.tree.open.contains(&key);
                    // The bar sits on the bucket when the tab is at its top, or when its folders are hidden.
                    let here = open && (open_prefix.is_empty() || !expanded);
                    let label = format!("{}  {bucket}", icon::BUCKET);
                    let (toggled, row) = ui.push_id(&key, |ui| tree_row(ui, 0, Some(expanded), label, open, here)).inner;
                    if toggled {
                        asks.push(tree::Ask::Toggle(key));
                    }
                    if row.clicked() {
                        *act = Some(Act::Open(bucket.clone(), String::new()));
                    }
                    if row.middle_clicked() {
                        *act = Some(Act::OpenInTab(bucket.clone(), String::new()));
                    }
                    row.context_menu(|ui| {
                        let mut set = |a: Act| *act = Some(a);
                        if command(ui, icon::ADD, "Open in new tab", "Middle-click", true) {
                            set(Act::OpenInTab(bucket.clone(), String::new()));
                        }
                        ui.separator();
                        if command(ui, icon::SIZE, "Calculate size", "", true) {
                            set(Act::Size(bucket.clone(), String::new()));
                        }
                        if command(ui, icon::SHIELD, "Bucket details", "", true) {
                            set(Act::BucketDetails(bucket.clone()));
                        }
                        if command(ui, icon::LAYERS, "Incomplete uploads", "", true) {
                            set(Act::Uploads(bucket.clone()));
                        }
                        if command(ui, icon::HARD_DRIVE, "Map as drive", "", true) {
                            set(Act::MapDrive(bucket.clone(), String::new()));
                        }
                        ui.separator();
                        if ui.button("Remove from this list").clicked() {
                            forget = Some(bucket.clone());
                        }
                        let delete = RichText::new(format!("{}  Delete bucket…", icon::DELETE)).color(pal(ui).danger);
                        if ui.button(delete).clicked() {
                            set(Act::DeleteBucket(bucket.clone()));
                        }
                    });
                    if expanded {
                        folder_rows(ui, &self.tree, bucket, "", 1, (&open_bucket, &open_prefix), &mut asks, act);
                    }
                }
            });
        });
        for ask in asks {
            match ask {
                tree::Ask::Toggle(key) => self.tree_toggle(key),
                tree::Ask::More(key) => {
                    let after = self.tree.nodes.get(&key).and_then(|n| n.more.clone());
                    self.tree_load(key.0, key.1, after);
                }
            }
        }
        if let Some(bucket) = forget {
            self.buckets.retain(|b| *b != bucket);
            if let Some(account) = self.accounts.get_mut(self.current) {
                account.buckets.retain(|b| *b != bucket);
                self.save_accounts();
            }
        }
    }

    /// The row of tabs above the folder. Always there, even for one tab: its + is how tabs get found.
    fn tab_strip(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        let p = pal(ui);
        let mut switch_to = None;
        ui.horizontal(|ui| {
            flat(ui);
            ui.spacing_mut().item_spacing.x = 4.0;
            for (i, pane) in self.panes.iter().enumerate() {
                let active = i == self.active;
                let title = format!("{}  {}", if pane.bucket.is_empty() { icon::BUCKET } else { icon::FOLDER }, pane.title());
                let tab = ui.add(Button::selectable(active, title).truncate().min_size(egui::vec2(0.0, 28.0)));
                let tab = tab.on_hover_text(format!("{}/{}", pane.bucket, pane.prefix));
                if active {
                    let line = egui::Rect::from_min_max(
                        tab.rect.left_bottom() - egui::vec2(-6.0, 2.0),
                        tab.rect.right_bottom() - egui::vec2(6.0, 0.0),
                    );
                    ui.painter().rect_filled(line, 1, p.accent);
                }
                if tab.clicked() {
                    switch_to = Some(i);
                }
                if tab.middle_clicked() {
                    *act = Some(Act::CloseTab(i));
                }
                if ui
                    .add(Button::new(RichText::new(icon::CLOSE).size(11.0)).small())
                    .on_hover_text(theme::keys("Close tab (Ctrl+W)"))
                    .clicked()
                {
                    *act = Some(Act::CloseTab(i));
                }
                ui.add_space(4.0);
            }
            if icon_button(ui, icon::ADD, "New tab (Ctrl+T)").clicked() {
                *act = Some(Act::NewTab);
            }
        });
        if let Some(i) = switch_to {
            self.active = i;
        }
        ui.add_space(2.0);
    }

    pub fn object_pane(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        self.tab_strip(ui, act);
        // Nothing is connected at startup: the account used last is offered, not opened.
        if let (0, Some(account)) = (self.conn_gen, self.accounts.get(self.current)) {
            empty_state(ui, icon::ACCOUNT, "Not connected", "Connect, or choose another account at the top.");
            if ui.vertical_centered(|ui| filled(ui, &format!("Connect to {}", account.name), PRIMARY)).inner.clicked() {
                *act = Some(Act::Connect);
            }
            return;
        }
        if self.pane().bucket.is_empty() {
            let hint = theme::keys("Pick a bucket on the left, or press Ctrl+L and type s3://bucket/folder.");
            return empty_state(ui, icon::BUCKET, "No bucket open", &hint);
        }
        self.path_row(ui, act);
        self.toolbar(ui, act);
        ui.add_space(2.0);
        self.table(ui, act);
    }

    /// Back, Forward, Up and Refresh, then where we are (or the address being typed), with the filter and
    /// whether it outlives the folder on the right.
    fn path_row(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        let mut goto = None;
        let pane = &mut self.panes[self.active];
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                flat(ui);
                ui.spacing_mut().item_spacing.x = 2.0;
                let nav = [
                    (icon::BACK, "Back (Alt+Left)", !pane.back.is_empty(), Act::Back),
                    (icon::FORWARD, "Forward (Alt+Right)", !pane.forward.is_empty(), Act::Forward),
                    (icon::UP, "Up one folder (Backspace)", !pane.prefix.is_empty(), Act::Up),
                    (icon::REFRESH, "Reload this folder (F5)", true, Act::Refresh),
                ];
                for (glyph, tip, enabled, what) in nav {
                    if ui.add_enabled(enabled, Button::new(glyph)).on_hover_text(theme::keys(tip)).clicked() {
                        *act = Some(what);
                    }
                }
                ui.add_space(6.0);
                if let Some(address) = &mut pane.address {
                    let field =
                        egui::TextEdit::singleline(address).hint_text("s3://bucket/folder/").desired_width(ui.available_width() - 8.0);
                    // The row's buttons are flat; a text field still needs its outline to read as one.
                    let field = ui
                        .scope(|ui| {
                            ui.visuals_mut().widgets.inactive.bg_stroke = ui.visuals().widgets.noninteractive.bg_stroke;
                            ui.add(field)
                        })
                        .inner;
                    if field.lost_focus() {
                        if ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            goto = parse_address(address);
                        }
                        pane.address = None;
                    } else {
                        field.request_focus();
                    }
                    return;
                }
                // The folder we are in stands out; the ones above it are quieter.
                let crumb = |ui: &mut egui::Ui, text: &str, here: bool| {
                    let text = RichText::new(text);
                    ui.button(if here { text.family(theme::bold()) } else { text.weak() })
                };
                // In a narrow window the path scrolls sideways, current folder in view, rather than run under the filter.
                let crumbs = egui::ScrollArea::horizontal().id_salt("crumbs").stick_to_right(true).max_width(ui.available_width() - 8.0);
                let crumbs = crumbs.scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
                crumbs.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if crumb(ui, &format!("{}  {}", icon::BUCKET, pane.bucket), pane.prefix.is_empty()).clicked() {
                            *act = Some(Act::Open(pane.bucket.clone(), String::new()));
                        }
                        let mut end = 0;
                        for segment in pane.prefix.split_terminator('/') {
                            end += segment.len() + 1;
                            ui.label(RichText::new(icon::CHEVRON).size(11.0).weak());
                            if crumb(ui, segment, end == pane.prefix.len()).clicked() {
                                *act = Some(Act::Open(pane.bucket.clone(), pane.prefix[..end].to_owned()));
                            }
                        }
                        ui.add_space(4.0);
                        if icon_button(ui, icon::RENAME, "Type an address (Ctrl+L)").clicked() {
                            *act = Some(Act::Address);
                        }
                        if pane.loading {
                            ui.spinner();
                        }
                    })
                });
            },
            |ui| {
                let search = RichText::new(icon::SEARCH).weak();
                let filter = egui::TextEdit::singleline(&mut pane.filter).id_salt("filter").hint_text("Filter this folder");
                let filter = ui.add(filter.prefix(search).desired_width(190.0)).on_hover_text(theme::keys("Ctrl+F"));
                if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F)) {
                    filter.request_focus();
                }
                ui.checkbox(&mut self.settings.keep_filter, "Keep filter")
                    .on_hover_text("Ticked, the filter stays as you change folder. Otherwise each folder starts unfiltered.");
            },
        );
        if let Some((bucket, folder, select)) = goto {
            self.go(bucket, folder);
            if let Some(name) = select {
                self.pane_mut().selected.extend([name.clone(), format!("{name}/")]);
            }
        }
    }

    /// About the folder until something is selected, then about the selection: never a row of greyed-out buttons.
    fn toolbar(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        let p = pal(ui);
        let picked = self.pane().picked();
        let sel = Sel {
            count: picked.len(),
            file: matches!(picked.as_slice(), [one] if !one.is_dir),
            folder: match picked.as_slice() {
                [one] if one.is_dir => Some(one.key.clone()),
                _ => None,
            },
            archived: picked.iter().any(|e| s3::is_archived(&e.class)),
        };
        ui.horizontal_wrapped(|ui| {
            if sel.count == 0 {
                if filled(ui, &format!("{}  Upload files", icon::UPLOAD), PRIMARY).clicked() {
                    *act = Some(Act::UploadFiles);
                }
                flat(ui);
                if ui.button(format!("{}  Upload folder", icon::FOLDER_OPEN)).clicked() {
                    *act = Some(Act::UploadFolder);
                }
                if ui.button(format!("{}  New folder", icon::NEW_FOLDER)).clicked() {
                    *act = Some(Act::NewFolder);
                }
                if let Some(clip) = &self.clip {
                    let verb = if clip.cut { "Move" } else { "Paste" };
                    let label = format!("{}  {verb} {} here", icon::PASTE, clip.entries.len());
                    if ui.button(label).on_hover_text(theme::keys("Ctrl+V")).clicked() {
                        *act = Some(Act::Paste);
                    }
                }
                if ui.button(format!("{}  Share", icon::SHARE)).on_hover_text("Make an upload link for this folder").clicked() {
                    *act = Some(Act::Share);
                }
                let tip = "Show this folder as a drive in your file manager";
                if ui.button(format!("{}  Map as drive", icon::HARD_DRIVE)).on_hover_text(tip).clicked() {
                    *act = Some(Act::MapDrive(self.pane().bucket.clone(), self.pane().prefix.clone()));
                }
            } else {
                flat(ui);
                if ui.button(icon::CLOSE).on_hover_text("Clear the selection (Esc)").clicked() {
                    self.pane_mut().selected.clear();
                }
                ui.label(RichText::new(format!("{} selected", sel.count)).family(theme::bold()).color(p.select_text));
                ui.separator();
                selection_actions(ui, act, &sel, false);
            }
        });
        // The selection menu names folders relative to nothing: fill in where they are.
        if let Some(Act::Open(bucket, _) | Act::OpenInTab(bucket, _) | Act::MapDrive(bucket, _)) = act
            && bucket.is_empty()
        {
            *bucket = self.pane().bucket.clone();
        }
    }

    /// Keyboard control of the file table. `rows` are the visible rows, as indices into the entries.
    fn table_keys(&mut self, ui: &egui::Ui, rows: &[usize], act: &mut Option<Act>) {
        use egui::{Event, Key, Modifiers};
        if !matches!(self.dialog, Dialog::None) || ui.ctx().text_edit_focused() {
            return;
        }
        let pressed = |key| ui.input(|i| i.key_pressed(key));
        let shift = ui.input(|i| i.modifiers.shift);
        let pane = &mut self.panes[self.active];
        let last = rows.len().saturating_sub(1);
        let target = if pressed(Key::ArrowDown) {
            Some(pane.anchor.map_or(0, |a| (a + 1).min(last)))
        } else if pressed(Key::ArrowUp) {
            Some(pane.anchor.map_or(0, |a| a.saturating_sub(1)))
        } else if pressed(Key::Home) {
            Some(0)
        } else if pressed(Key::End) {
            Some(last)
        } else {
            None
        };
        if let Some(row) = target.filter(|_| !rows.is_empty()) {
            if !shift {
                pane.selected.clear();
            }
            pane.selected.insert(pane.entries[rows[row]].key.clone());
            pane.anchor = Some(row);
            pane.scroll_to = Some(row);
        }
        let single = match pane.picked().as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        };
        let mut set = |a: Act| *act = Some(a);
        if pressed(Key::Enter) {
            match &single {
                Some(e) if e.is_dir => set(Act::Open(pane.bucket.clone(), e.key.clone())),
                Some(_) => set(Act::Preview),
                None => {}
            }
        }
        if pressed(Key::Space) {
            set(Act::Preview);
        }
        if pressed(Key::F2) {
            set(Act::Rename);
        }
        if pressed(Key::Delete) {
            set(Act::Delete);
        }
        if pressed(Key::Backspace) {
            set(Act::Up);
        }
        if pressed(Key::Escape) {
            pane.selected.clear();
        }
        if ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
            pane.selected = rows.iter().map(|&i| pane.entries[i].key.clone()).collect();
        }
        // Ctrl+C/X/V arrive as clipboard events, not key presses.
        let clip_text = self.clip.as_ref().map(|c| c.text.clone());
        for event in ui.input(|i| i.events.clone()) {
            match event {
                Event::Copy => set(Act::Clip(false)),
                Event::Cut => set(Act::Clip(true)),
                // Only our own files: text copied in another app since is not a paste of them.
                Event::Paste(text) if clip_text.as_deref().is_some_and(|ours| ours.replace("\r\n", "\n") == text) => set(Act::Paste),
                _ => {}
            }
        }
    }

    fn table(&mut self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        let p = pal(ui);
        let pane = &self.panes[self.active];
        let base = pane.prefix.len();
        let filter = pane.filter.to_lowercase();
        let rows: Vec<usize> = (0..pane.entries.len())
            .filter(|&i| filter.is_empty() || pane.entries[i].key[base..].to_lowercase().contains(&filter))
            .collect();
        self.table_keys(ui, &rows, act);
        let pane = &self.panes[self.active];
        if rows.is_empty() {
            let centered = |ui: &mut egui::Ui, text: String| ui.vertical_centered(|ui| filled(ui, &text, PRIMARY)).inner.clicked();
            if let Some(error) = &pane.error {
                empty_state(ui, icon::WARNING, "Couldn't load this folder", error);
                if centered(ui, format!("{}  Try again", icon::REFRESH)) {
                    *act = Some(Act::Refresh);
                }
            } else if pane.loading {
                skeleton(ui);
            } else if pane.entries.is_empty() {
                empty_state(ui, icon::FOLDER_OPEN, "This folder is empty", "Drop files anywhere on the window, or pick them.");
                if centered(ui, format!("{}  Upload files", icon::UPLOAD)) {
                    *act = Some(Act::UploadFiles);
                }
            } else {
                let filter = pane.filter.clone();
                empty_state(ui, icon::SEARCH, "Nothing matches the filter", &format!("No name here contains “{filter}”."));
                if ui.vertical_centered(|ui| ui.button("Clear filter")).inner.clicked() {
                    self.pane_mut().filter.clear();
                }
            }
            return;
        }

        let modifiers = ui.input(|i| i.modifiers);
        let (mut columns, mut dates, now) = (self.settings.columns, self.settings.dates, self.now);
        // Cut files are shown faded until they are pasted.
        let cut: BTreeSet<String> = match &self.clip {
            Some(clip) if clip.cut && clip.bucket == pane.bucket => clip.entries.iter().map(|e| e.key.clone()).collect(),
            _ => BTreeSet::new(),
        };
        let text_font = egui::TextStyle::Body.resolve(ui.style());
        let pane = &mut self.panes[self.active];
        let mut resort = false;
        // Selectable label text would swallow the clicks meant for the row.
        ui.style_mut().interaction.selectable_labels = false;
        // The shown columns after the checkbox and name: (sort column, title).
        let extra: Vec<(usize, &str)> =
            [(1, "SIZE"), (2, "MODIFIED"), (3, "CLASS")].into_iter().zip(columns).filter(|(_, on)| *on).map(|(c, _)| c).collect();
        // Sizes line up on their right edge, like numbers should.
        let aligned = |col: usize| if col == 1 { Layout::right_to_left(Align::Center) } else { Layout::left_to_right(Align::Center) };
        let mut table = TableBuilder::new(ui)
            .id_salt(("objects", columns))
            .cell_layout(Layout::left_to_right(Align::Center))
            .resizable(true)
            .sense(egui::Sense::click())
            .column(Column::exact(18.0))
            // Not resizable on purpose: only then does the table keep stretching it to the spare width.
            .column(Column::remainder().at_least(200.0).clip(true).resizable(false));
        for (col, _) in &extra {
            table = table.column(Column::auto().at_least([0.0, 80.0, 130.0, 90.0][*col]));
        }
        if let Some(row) = pane.scroll_to.take() {
            table = table.scroll_to_row(row, None);
        }
        let all = rows.iter().all(|&i| pane.selected.contains(&pane.entries[i].key));
        let some = !all && rows.iter().any(|&i| pane.selected.contains(&pane.entries[i].key));
        let column_menu = |ui: &mut egui::Ui, columns: &mut [bool; 3], dates: &mut Dates| {
            ui.label(section("COLUMNS"));
            ui.checkbox(&mut columns[0], "Size");
            ui.checkbox(&mut columns[1], "Modified");
            ui.checkbox(&mut columns[2], "Storage class");
            ui.separator();
            ui.label(section("DATES"));
            ui.radio_value(dates, Dates::Relative, "Relative (3 hours ago)");
            ui.radio_value(dates, Dates::Local, "Local time");
            ui.radio_value(dates, Dates::Utc, "UTC");
        };
        table
            .header(ROW + 10.0, |mut header| {
                header.col(|ui| {
                    let mut on = all;
                    ui.spacing_mut().interact_size.y = ROW;
                    if ui
                        .add(egui::Checkbox::without_text(&mut on).indeterminate(some))
                        .on_hover_text(theme::keys("Select all (Ctrl+A)"))
                        .changed()
                    {
                        pane.selected = if on { rows.iter().map(|&i| pane.entries[i].key.clone()).collect() } else { BTreeSet::new() };
                    }
                });
                for (col, title) in std::iter::once((0, "NAME")).chain(extra.iter().copied()) {
                    let (_, response) = header.col(|ui| {
                        // Plain text, so it lines up with the values below; it brightens under the pointer.
                        let arrow = match pane.sort {
                            (c, ascending) if c == col => {
                                if ascending {
                                    icon::UP
                                } else {
                                    icon::DOWN
                                }
                            }
                            _ => "",
                        };
                        let title = if col == 1 { format!("{arrow}  {title}") } else { format!("{title}  {arrow}") };
                        let mut title = RichText::new(title).family(theme::bold()).size(11.0).extra_letter_spacing(0.6);
                        if !ui.rect_contains_pointer(ui.max_rect()) {
                            title = title.weak();
                        }
                        let title = egui::Label::new(title).sense(egui::Sense::click());
                        let clicked =
                            ui.with_layout(aligned(col), |ui| ui.add(title)).inner.on_hover_cursor(egui::CursorIcon::PointingHand);
                        if clicked.on_hover_text("Sort. Right-click to choose columns.").clicked() {
                            pane.sort = (col, pane.sort.0 != col || !pane.sort.1);
                            resort = true;
                        }
                    });
                    response.context_menu(|ui| column_menu(ui, &mut columns, &mut dates));
                }
            })
            .body(|body| {
                body.rows(ROW, rows.len(), |mut row| {
                    let index = row.index();
                    let entry = &pane.entries[rows[index]];
                    let selected = pane.selected.contains(&entry.key);
                    row.set_selected(selected);
                    let faded = cut.contains(&entry.key);
                    row.col(|ui| {
                        let mut on = selected;
                        // A checkbox asks for a full-height control; in a row of text it must fit the line, or it hangs below it.
                        ui.spacing_mut().interact_size.y = ROW;
                        if ui.add(egui::Checkbox::without_text(&mut on)).changed() {
                            if on {
                                pane.selected.insert(entry.key.clone());
                            } else {
                                pane.selected.remove(&entry.key);
                            }
                            pane.anchor = Some(index);
                        }
                    });
                    row.col(|ui| {
                        if faded {
                            ui.set_opacity(0.45);
                        }
                        // One label, so the cell can shorten a long name with an ellipsis.
                        let name = entry.key[base..].trim_end_matches('/');
                        let (glyph, color) = if entry.is_dir { (icon::FOLDER, p.accent) } else { (theme::file_icon(name), p.muted) };
                        let format =
                            |color| egui::TextFormat { font_id: text_font.clone(), color, valign: Align::Center, ..Default::default() };
                        let mut label = egui::text::LayoutJob::default();
                        label.append(glyph, 0.0, format(color));
                        label.append(name, 8.0, format(ui.visuals().text_color()));
                        ui.label(label);
                    });
                    for (col, _) in &extra {
                        row.col(|ui| match col {
                            1 if !entry.is_dir => {
                                ui.with_layout(aligned(1), |ui| ui.weak(s3::human(entry.size)));
                            }
                            2 if entry.modified != 0 => {
                                ui.weak(theme::list_date(entry.modified, dates, now)).on_hover_text(theme::date_tip(entry.modified));
                            }
                            // Standard is the norm, so repeating it on every row is noise: only the exceptions get a chip.
                            3 if !entry.class.is_empty() && entry.class != "STANDARD" => {
                                let archived = s3::is_archived(&entry.class);
                                let response = chip(ui, &entry.class, if archived { p.warn } else { p.muted });
                                if archived {
                                    response.on_hover_text("Archived: restore it before downloading (right-click, Restore)");
                                }
                            }
                            _ => {}
                        });
                    }
                    let response = row.response();
                    if response.clicked() {
                        match pane.anchor {
                            Some(anchor) if modifiers.shift => {
                                let anchor = anchor.min(rows.len() - 1);
                                for &i in &rows[anchor.min(index)..=anchor.max(index)] {
                                    pane.selected.insert(pane.entries[i].key.clone());
                                }
                            }
                            _ => {
                                if !modifiers.command {
                                    pane.selected.clear();
                                }
                                if !pane.selected.remove(&entry.key) {
                                    pane.selected.insert(entry.key.clone());
                                }
                                pane.anchor = Some(index);
                            }
                        }
                    }
                    if response.secondary_clicked() && !selected {
                        pane.selected = BTreeSet::from([entry.key.clone()]);
                        pane.anchor = Some(index);
                    }
                    if response.double_clicked() {
                        *act = Some(if entry.is_dir { Act::Open(pane.bucket.clone(), entry.key.clone()) } else { Act::Preview });
                    }
                    if response.middle_clicked() && entry.is_dir {
                        *act = Some(Act::OpenInTab(pane.bucket.clone(), entry.key.clone()));
                    }
                    let sel = Sel {
                        count: pane.selected.len().max(1),
                        file: pane.selected.len() <= 1 && !entry.is_dir,
                        folder: (pane.selected.len() <= 1 && entry.is_dir).then(|| entry.key.clone()),
                        archived: s3::is_archived(&entry.class) || pane.selected.len() > 1,
                    };
                    response.context_menu(|ui| selection_actions(ui, act, &sel, true));
                });
            });
        if resort {
            pane.sort_entries();
        }
        if let Some(Act::Open(bucket, _) | Act::OpenInTab(bucket, _) | Act::MapDrive(bucket, _)) = act
            && bucket.is_empty()
        {
            *bucket = pane.bucket.clone();
        }
        self.settings.columns = columns;
        self.settings.dates = dates;
    }

    /// Counts on the left, transfers in the middle, the latest message on the right.
    pub fn status_bar(&self, ui: &mut egui::Ui, act: &mut Option<Act>) {
        let (mut left, mut right) = (None, None);
        let quiet = |text: String| egui::Label::new(RichText::new(text).small().weak()).truncate();
        egui::Sides::new().shrink_right().show(
            ui,
            |ui| {
                let pane = self.pane();
                if !pane.bucket.is_empty() {
                    let count = pane.entries.len();
                    let mut text = crate::count(count, "item");
                    if !pane.selected.is_empty() {
                        let size: u64 = pane.entries.iter().filter(|e| pane.selected.contains(&e.key)).map(|e| e.size).sum();
                        text += &format!("   ·   {} selected", pane.selected.len());
                        if size > 0 {
                            text += &format!(" ({})", s3::human(size));
                        }
                    }
                    ui.add(quiet(text));
                }
                let (active, done, total, rate) = self.transfer_totals();
                if active > 0 {
                    ui.add_space(16.0);
                    let fraction = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                    let bar = egui::ProgressBar::new(fraction).desired_width(90.0).desired_height(4.0).fill(pal(ui).accent);
                    ui.add(bar);
                    let text = format!(
                        "{}, {:.0}%  {}",
                        crate::count(active, "transfer"),
                        fraction * 100.0,
                        speed(rate, total.saturating_sub(done))
                    );
                    let link = ui.add(egui::Label::new(RichText::new(text).small()).sense(egui::Sense::click()));
                    if link.on_hover_text("Show the transfers").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        left = Some(Act::Show(Tab::Tasks));
                    }
                }
            },
            |ui| {
                if let Some(line) = self.log.last() {
                    let line = ui.add(quiet(line.clone()).sense(egui::Sense::click()));
                    if line.on_hover_text("Show the log").clicked() {
                        right = Some(Act::Show(Tab::Log));
                    }
                }
            },
        );
        if let Some(chosen) = left.or(right) {
            *act = Some(chosen);
        }
    }

    /// Transfers queued or running, bytes done and to do among them, and the combined speed.
    pub(crate) fn transfer_totals(&self) -> (usize, u64, u64, f64) {
        let mut totals = (0, 0, 0, 0.0);
        for task in &self.tasks {
            if matches!(*task.progress.state.lock().unwrap(), State::Queued | State::Running) {
                totals.0 += 1;
                totals.1 += task.progress.done.load(Relaxed);
                totals.2 += task.progress.total.load(Relaxed);
                totals.3 += task.rate;
            }
        }
        totals
    }

    pub fn bottom_pane(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let active = |task: &crate::Task| matches!(*task.progress.state.lock().unwrap(), State::Queued | State::Running);
        let failed = |task: &crate::Task| matches!(*task.progress.state.lock().unwrap(), State::Failed(_));
        let running = self.tasks.iter().filter(|t| active(t)).count();
        let any_failed = self.tasks.iter().any(|t| failed(t));
        ui.horizontal(|ui| {
            flat(ui);
            let transfers = if running > 0 { format!("Transfers ({running})") } else { "Transfers".to_owned() };
            // A tab opens the panel; the tab that is already showing closes it again.
            for (tab, label) in
                [(Tab::Tasks, transfers.as_str()), (Tab::Properties, "Properties"), (Tab::Versions, "Versions"), (Tab::Log, "Log")]
            {
                let showing = self.drawer && self.tab == tab;
                if ui.selectable_label(showing, label).clicked() {
                    self.drawer = !showing;
                    self.tab = tab;
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (glyph, tip) =
                    if self.drawer { (icon::CHEVRON_DOWN, "Hide this panel") } else { (icon::CHEVRON_UP, "Show this panel") };
                if ui.button(glyph).on_hover_text(tip).clicked() {
                    self.drawer = !self.drawer;
                }
                if self.drawer && self.tab == Tab::Tasks && !self.tasks.is_empty() {
                    if ui.button("Clear finished").clicked() {
                        self.tasks.retain(|t| active(t));
                    }
                    if any_failed && ui.button(format!("{}  Retry failed", icon::RETRY)).clicked() {
                        let failed_ones: Vec<usize> = (0..self.tasks.len()).rev().filter(|&i| failed(&self.tasks[i])).collect();
                        for i in failed_ones {
                            self.retry(i);
                        }
                    }
                    if running > 0 && ui.button("Cancel all").clicked() {
                        self.tasks.iter().for_each(|t| t.progress.cancel.store(true, Relaxed));
                    }
                    let (count, done, total, rate) = self.transfer_totals();
                    if count > 0 {
                        let fraction = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                        ui.label(RichText::new(format!("{}  {:.0}%", speed(rate, total.saturating_sub(done)), fraction * 100.0)).weak());
                        ui.add(egui::ProgressBar::new(fraction).desired_width(160.0).desired_height(6.0).fill(p.accent));
                    }
                }
            });
        });
        if !self.drawer {
            return;
        }
        ui.add_space(2.0);
        match self.tab {
            Tab::Tasks if self.tasks.is_empty() => {
                ui.centered_and_justified(|ui| ui.weak("Uploads, downloads and copies show up here."));
            }
            Tab::Tasks => self.tasks_table(ui),
            Tab::Properties if self.props_busy => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("Working it out… large folders take a while.");
                });
            }
            Tab::Properties => match &self.props {
                None => drop(ui.centered_and_justified(|ui| ui.weak("Select a file or folder and choose Properties."))),
                Some(Err(e)) => drop(ui.colored_label(p.danger, format!("{}  {e}", icon::ERROR))),
                Some(Ok(rows)) => {
                    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                        egui::Grid::new("props").num_columns(2).spacing([20.0, 6.0]).show(ui, |ui| {
                            for (name, value) in rows {
                                ui.weak(name);
                                ui.add(egui::Label::new(value).selectable(true));
                                ui.end_row();
                            }
                        });
                    });
                }
            },
            Tab::Versions => self.versions_table(ui),
            Tab::Log => {
                egui::ScrollArea::vertical().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    for line in &self.log {
                        ui.add(egui::Label::new(line).selectable(true));
                    }
                });
            }
        }
    }

    fn tasks_table(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let mut retry = None;
        TableBuilder::new(ui)
            .id_salt("tasks")
            .cell_layout(Layout::left_to_right(Align::Center))
            .auto_shrink(false)
            .column(Column::remainder().clip(true))
            .column(Column::exact(230.0).clip(true))
            .column(Column::exact(80.0))
            .column(Column::exact(150.0).clip(true))
            .column(Column::exact(36.0))
            .body(|body| {
                body.rows(ROW, self.tasks.len(), |mut row| {
                    let i = row.index();
                    let task = &self.tasks[i];
                    let progress = &task.progress;
                    let (done, total) = (progress.done.load(Relaxed), progress.total.load(Relaxed));
                    let state = progress.state.lock().unwrap();
                    row.col(|ui| {
                        ui.add(egui::Label::new(&task.label).truncate());
                    });
                    row.col(|ui| match &*state {
                        State::Queued => drop(ui.weak("Queued")),
                        State::Running => {
                            let fraction = if total == 0 { 0.0 } else { done as f32 / total as f32 };
                            ui.add(egui::ProgressBar::new(fraction).desired_width(150.0).desired_height(6.0).fill(p.accent));
                            ui.weak(format!("{:.0}%", fraction * 100.0));
                        }
                        State::Done => drop(ui.label(RichText::new(format!("{}  Done", icon::CHECK)).color(p.success))),
                        State::Failed(e) => {
                            let failed = RichText::new(format!("{}  {e}", icon::ERROR)).color(p.danger);
                            ui.add(egui::Label::new(failed).truncate());
                        }
                    });
                    row.col(|ui| {
                        ui.weak(s3::human(total));
                    });
                    row.col(|ui| {
                        if matches!(*state, State::Running) {
                            ui.weak(speed(task.rate, total.saturating_sub(done)));
                        }
                    });
                    row.col(|ui| {
                        flat(ui);
                        match &*state {
                            State::Queued | State::Running => {
                                if ui.add(Button::new(icon::CLOSE).small()).on_hover_text("Cancel").clicked() {
                                    progress.cancel.store(true, Relaxed);
                                }
                            }
                            State::Failed(_) => {
                                if ui.add(Button::new(icon::RETRY).small()).on_hover_text("Retry").clicked() {
                                    retry = Some(i);
                                }
                            }
                            State::Done => {}
                        }
                    });
                });
            });
        if let Some(i) = retry {
            self.retry(i);
        }
    }

    fn versions_table(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let Some(view) = &self.versions else {
            let text = "Select a file and choose Versions (under More) to see its earlier versions.";
            return drop(ui.centered_and_justified(|ui| ui.weak(text)));
        };
        let (bucket, key) = (view.bucket.clone(), view.key.clone());
        let (mut chosen, mut reload): (Option<(usize, s3::Version)>, bool) = (None, false);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}  {key}", icon::VERSIONS)).family(theme::bold()));
            flat(ui);
            if icon_button(ui, icon::REFRESH, "Reload the versions").clicked() {
                reload = true;
            }
        });
        match &view.list {
            None => drop(ui.spinner()),
            Some(Err(e)) => drop(ui.colored_label(p.danger, format!("{}  {e}", icon::ERROR))),
            Some(Ok(list)) if list.len() <= 1 => {
                ui.weak("No earlier versions. Turn on versioning for the bucket to keep them.");
            }
            Some(Ok(list)) => {
                let (dates, now) = (self.settings.dates, self.now);
                TableBuilder::new(ui)
                    .id_salt("versions")
                    .cell_layout(Layout::left_to_right(Align::Center))
                    .auto_shrink(false)
                    .column(Column::exact(160.0))
                    .column(Column::exact(80.0))
                    .column(Column::exact(170.0).clip(true))
                    .column(Column::remainder())
                    .body(|body| {
                        body.rows(ROW, list.len(), |mut row| {
                            let v = &list[row.index()];
                            row.col(|ui| {
                                ui.weak(theme::list_date(v.modified, dates, now)).on_hover_text(theme::date_tip(v.modified));
                            });
                            row.col(|ui| {
                                if !v.delete_marker {
                                    ui.weak(s3::human(v.size));
                                }
                            });
                            row.col(|ui| {
                                if v.latest {
                                    chip(ui, "Current", p.success);
                                }
                                if v.delete_marker {
                                    chip(ui, "Deleted", p.danger)
                                        .on_hover_text("A delete marker: the object looks deleted, but earlier versions remain");
                                }
                                ui.label(RichText::new(&v.id).monospace().weak()).on_hover_text("Version ID");
                            });
                            row.col(|ui| {
                                flat(ui);
                                if v.delete_marker {
                                    return;
                                }
                                if ui.small_button(format!("{}  Download", icon::DOWNLOAD)).clicked() {
                                    chosen = Some((0, v.clone()));
                                }
                                if !v.latest
                                    && ui
                                        .small_button(format!("{}  Restore", icon::RETRY))
                                        .on_hover_text("Make this the current version")
                                        .clicked()
                                {
                                    chosen = Some((1, v.clone()));
                                }
                                let delete = RichText::new(format!("{}  Delete", icon::DELETE)).color(p.danger);
                                if ui.small_button(delete).on_hover_text("Delete this version for good").clicked() {
                                    chosen = Some((2, v.clone()));
                                }
                            });
                        });
                    });
            }
        }
        match chosen {
            Some((0, version)) => {
                let name = key.rsplit('/').next().unwrap_or(&key).to_owned();
                if let Some(dest) = rfd::FileDialog::new().set_title("Save this version as").set_file_name(&name).save_file() {
                    self.enqueue(Job::Down { bucket, key, version: Some(version.id), dest });
                }
            }
            Some((1, version)) => {
                let to = (bucket.clone(), key.clone());
                self.enqueue(Job::Copy { from: to.clone(), version: Some(version.id), to, edit: None, remove_source: false });
            }
            Some((_, version)) => self.dialog = Dialog::DeleteVersion { bucket, key, version },
            None if reload => self.load_versions(bucket, key),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::speed;

    #[test]
    fn speed_and_time_left() {
        assert_eq!(speed(0.0, 100), "", "no speed yet, so no estimate");
        assert_eq!(speed(2048.0, 4096), "2.0 KB/s, 2s left");
        assert_eq!(speed(1024.0 * 1024.0, 150 * 1024 * 1024), "1.0 MB/s, 2m 30s left");
    }
}
