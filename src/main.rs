#![cfg_attr(windows, windows_subsystem = "windows")]
//! Cyberpunk Mod Compatibility Checker: warns before launch about installed mods likely to break on the current game build.
//! Offline: it never connects to anything. It changes files only when the user asks (remove.rs), or brings it a newer list (update.rs).
mod check;
mod locate;
mod candidate;
mod net;
mod remove;
mod update;

use check::{Manifest, Part, Report, Status, count};
use eframe::egui::{self, Align, Color32, Layout, RichText, ThemePreference};
use std::{collections::BTreeMap, env, fs, path::{Path, PathBuf}, process::Command, sync::{Arc, atomic::{AtomicBool, Ordering}}, thread::{self, JoinHandle}, time::Duration};

const TITLE: &str = "Cyberpunk Mod Compatibility Checker";
const ABOUT: &str = concat!("Cyberpunk Mod Compatibility Checker v", env!("CARGO_PKG_VERSION"), " by FauxNoodles on Nexus Mods, MIT license. \
    It never connects to the internet: \"Open on Nexus\" hands the mod's page to your own web browser. \
    It changes files only when you ask: Back up and remove moves a broken mod into _mod_backups in your game folder, \
    and Delete removes it for good. Both show every file first, and neither touches the game's own files or the frameworks. \
    Each scan also checks your backups: when a newer version of a backed-up mod is installed, it offers to delete the obsolete backup.\n\n\
    The compatibility list is curated by the maintainer and built into each release. A newer compat.toml or net.toml dropped on the window (see Updates) is used instead. \
    Besides your mods (for archives, only their file index), the app reads the logs from your last launch (RED4ext's, redscript's, your mods' own, and Advanced Crash Reporter's if you use it) \
    and, on Windows, the version of the Visual C++ runtime.\n\n\
    Crash and freeze reports come from Advanced Crash Reporter by Akiway (nexusmods.com/cyberpunk2077/mods/34403), when it's installed. \
    The app only reads them; none of its code is used.\n\n\
    Design inspired by red4-conflicts by rfuzzo (github.com/rfuzzo/Cyberpunk-utility): the dark theme and theme switch, \
    the rows with coloured status circles, and that the archive loaded first wins a shared game file, shown as a win and not a fault. \
    Framework background, where the game's Mods menu keeps its mods, and what the Mac game can load from the RED Modding wiki (wiki.redmodding.org); the Mac game's own paths as documented in \
    cp2077-mac-archive-patcher by brunoformagio (github.com/brunoformagio/cp2077-mac-archive-patcher). \
    The .archive file index layout as documented in WolvenKit (github.com/WolvenKit/WolvenKit); no code was copied. \
    Reading a suite core's version from marker modules (DigitalVixenCore.Api4_9_12) follows DigitalVixen's convention for their core. \
    Backing a mod up instead of deleting it follows the reversible disable in mod managers such as Vortex and Mod Organizer 2, \
    and the confirmation that lists every file comes from the maintainer's Nexus Mod Duplication Cleanup. \
    The verdicts, list format and layout are this app's own.\n\n\
    The Pre-install check reads a mod in memory: .7z with sevenz-rust2, .zip with zip, and FOMOD installers with quick-xml, all pure Rust. \
    The FOMOD installer format is the modding community's, as Mod Organizer 2 and Vortex implement it. It never installs, extracts, writes or runs anything.\n\n\
    Built with egui/eframe, rfd, serde, toml, sevenz-rust2, zip and quick-xml. Their licenses are in THIRD-PARTY-NOTICES.txt.\n\n\
    Started with --launch (from Steam's launch options), it starts the game after the check. On macOS it only reports: no file actions and no launch mode.\n\n\
    The code and the Mac app's icon were made by an AI assistant (Claude, made by Anthropic) at the maintainer's direction.");
const LAST_TIP: &str = "From the logs of the last time the game ran. They update the next time you launch it.";
const REMOVE_TIP: &str = "Move it out of the game folder until it's updated, or delete it. You see every file first.";
const REMOVE_INFO: &str = "Back up and remove moves the ticked items into _mod_backups in your game folder, keeping their folder paths, \
    so the Backups window can put them back once the mod is updated. Close the game first.";
const BACKUPS_INFO: &str = "Mods you backed up and removed, kept in _mod_backups in your game folder. Restore puts one back. \
    If you've installed an update since, delete its backup instead.";
const UPDATED_INFO: &str = "A newer version of these mods is installed, so their backups in _mod_backups are obsolete and only take up space. \
    Untick any you want to keep.";
const VORTEX_NOTE: &str = "Vortex keeps its own copy of each version it installs: to free that space too, remove the old versions in Vortex.";
const UPDATED_TIP: &str = "A newer version is installed, so restoring this would put the old one back beside it. Delete the backup instead.";
const NET_TIP: &str = "What your mods stand on and where they touch. Cores are shared bases other mods need. An overlap is two mods changing \
    the same thing, so only one takes effect: a note, not a fault. Red findings are under Likely to break.";
const UNLISTED_TIP: &str = "Native plugins hook the game directly and often break after a patch. These aren't in the compatibility list.";
const PRE_TIP: &str = "Check a mod you haven't installed yet";
const PRE_INFO: &str = "Drop a mod's .7z or .zip here, or the folder of an extracted one, and it's checked against your install before you install it. \
    Nothing is installed, extracted or run: the archive is read in memory, and the mod's files stay where they are. \
    A check can't see what two mods do once the game is running, so it never calls a mod safe.";
const UPDATES_TIP: &str = "The lists in use, and where to drop a newer one";
const UPDATES_INFO: &str = "Between releases, the maintainer may publish a newer compat.toml or net.toml on the Nexus page. Drop it here, or anywhere on \
    this window, and it replaces the one in use, for good. The app never downloads anything itself. An older or unreadable file is refused.";
const UPDATES_DROP: &str = "Drop a newer compat.toml or net.toml here";
const PRE_DROP: &str = "Drop a mod's .7z, .zip or folder here";

type Job = JoinHandle<Result<Report, String>>;

/// A **Pre-install check**'s last result for one mod, kept in the app's settings and shown again if that mod turns red.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Checked { when: String, summary: String, breaks: Vec<String> }

/// The Pre-install check window: the **Candidate** being read or checked, the read's progress, and the last result.
#[derive(Default)]
struct PreWin {
    file: String,                                        // what was dropped or chosen
    pr: Arc<candidate::Progress>,
    read: Option<JoinHandle<Result<candidate::Candidate, String>>>,
    check: Option<JoinHandle<candidate::Pre>>,
    cand: Option<candidate::Candidate>,
    out: Option<candidate::Pre>,
    error: Option<String>,
}

impl PreWin {
    /// Reads a Candidate on a background thread: a big archive takes a while, and Cancel has to stay live.
    fn start(p: PathBuf) -> Self {
        let pr = Arc::new(candidate::Progress::default());
        Self { file: p.display().to_string(), pr: pr.clone(), read: Some(thread::spawn(move || candidate::read(&p, &pr))), ..Default::default() }
    }

    /// Checks it against the install, again whenever the FOMOD choices change.
    fn recheck(&mut self, inst: &Arc<net::Installed>, nl: &net::List) {
        let Some(c) = self.cand.clone() else { return };
        let (inst, nl) = (inst.clone(), nl.clone());
        self.check = Some(thread::spawn(move || candidate::precheck(&inst, &nl, &c)));
    }

    /// Takes in a finished read or check. True when a check just finished.
    fn poll(&mut self, inst: &Arc<net::Installed>, nl: &net::List) -> bool {
        if self.read.as_ref().is_some_and(JoinHandle::is_finished) {
            match self.read.take().unwrap().join() {
                Ok(Ok(mut c)) => {
                    if let Some(f) = &mut c.fomod { f.defaults(&|p| check::resolve(&inst.game, p).is_some()) }
                    self.cand = Some(c);
                    self.recheck(inst, nl);
                }
                Ok(Err(e)) => self.error = Some(e),
                Err(_) => self.error = Some("The check stopped unexpectedly.".into()),
            }
        }
        let done = self.check.as_ref().is_some_and(JoinHandle::is_finished);
        if done {
            self.out = self.check.take().unwrap().join().ok();
            if self.out.is_none() { self.error = Some("The check stopped unexpectedly.".into()) }
        }
        done
    }

    fn busy(&self) -> bool { self.read.is_some() || self.check.is_some() }
}

/// An entry the Remove dialog lists: (path, why it's offered, ticked).
type Entry = (String, Part, bool);

/// A mod in the Remove dialog: name, why, entries, and the Mod Organizer 2 and Vortex mods to untick.
type Removed = (String, String, Vec<Entry>, Vec<String>, Vec<String>);

/// The Remove dialog: each mod, and whether the user chose Delete.
struct Removal { mods: Vec<Removed>, delete: bool }

struct App {
    game: String, mo2: String, filter: String,
    list: Manifest, net: net::List, source: &'static str, net_source: &'static str, warning: Option<String>,
    report: Option<Result<Report, String>>,
    job: Option<Job>,
    theme: Option<ThemePreference>,      // last theme sent to the native title bar
    removal: Option<Removal>,
    backups: Option<Vec<remove::Backup>>,   // the Backups window, while open
    discard: Option<PathBuf>,            // the backup waiting for "Delete for good"
    obsolete: Option<(Vec<(PathBuf, bool)>, bool)>,   // Updated mods detected: (each backup, ticked), and whether "Yes, delete" was pressed
    asked: Vec<PathBuf>,                 // the backups it last opened for, so a rescan reopens it only for new ones
    n_backups: usize,
    notice: Option<(bool, String)>,      // (succeeded, what happened) after a file action
    pre: Option<PreWin>,                 // the Pre-install check window, while open
    updates: bool,                       // the Updates window is open
    updated: Option<(bool, String)>,     // (taken, what happened) for the last list dropped in
    checks: BTreeMap<String, Checked>,   // each Candidate's last pre-install check, by mod name
    launch: Option<Arc<AtomicBool>>,     // --launch: set to start the game once the window closes
    auto: bool,                          // --launch: the first scan hasn't been judged yet
}

impl App {
    fn new(cc: &eframe::CreationContext, start: Option<PathBuf>, cand: Option<PathBuf>, launch: Option<Arc<AtomicBool>>) -> Self {
        cc.egui_ctx.set_theme(cc.storage.and_then(|s| eframe::get_value(s, "theme")).unwrap_or(ThemePreference::Dark));
        let (mut game, mut mo2): (String, String) = cc.storage.and_then(|s| eframe::get_value(s, eframe::APP_KEY)).unwrap_or_default();
        if let Some(s) = start { game = s.display().to_string() }   // a folder dropped onto the exe
        else if !locate::is_game(Path::new(&game)) && let Some(g) = locate::find_game() { game = g.display().to_string() }
        if mo2.is_empty() && let Some(m) = locate::find_mo2(Path::new(&game)) { mo2 = m.display().to_string() }
        let (list, source, net, net_source, warning) = lists();
        let checks = cc.storage.and_then(|s| eframe::get_value(s, "checks")).unwrap_or_default();
        let mut app = Self { game, mo2, filter: String::new(), list, net, source, net_source, warning, report: None, job: None, theme: None,
                             removal: None, backups: None, discard: None, obsolete: None, asked: vec![], n_backups: 0, notice: None, pre: None, updates: false, updated: None, checks,
                             auto: launch.is_some(), launch };
        match cand {                            // dropped onto the app: a newer list, or a mod archive
            Some(c) if check::ext(&c, &["toml"]) => app.take(&[c]),
            c => app.pre = c.map(PreWin::start),
        }
        if app.job.is_none() { app.rescan() }
        app
    }

    /// **Updates**: takes in the lists the player dropped or chose, each in turn, then scans again if any was taken.
    fn take(&mut self, files: &[PathBuf]) {
        let (mut taken, mut said) = (0, vec![]);
        for p in files {
            let r = update::dir().ok_or_else(|| "The app's folder couldn't be found. Nothing was changed.".to_string())
                .and_then(|d| update::install(p, &d, &self.list.updated, &self.net.updated));
            if r.is_ok() { taken += 1; (self.list, self.source, self.net, self.net_source, self.warning) = lists() }
            said.push(r.unwrap_or_else(|e| e));
        }
        (self.updates, self.updated) = (true, Some((taken == files.len(), said.join("\n"))));
        if taken > 0 { self.rescan() }
    }

    fn updates_window(&mut self, ctx: &egui::Context) {
        if !self.updates { return }
        let hovering = hovered(ctx, true);
        let (mut open, mut pick) = (true, None);
        egui::Window::new("Updates").open(&mut open).default_width(640.0).collapsible(false).show(ctx, |ui| {
            ui.weak(UPDATES_INFO);
            ui.add_space(4.0);
            let frame = egui::Frame::new().fill(if hovering { NET.gamma_multiply(0.25) } else { ui.visuals().faint_bg_color }).inner_margin(10.0).corner_radius(4.0);
            frame.show(ui, |ui| ui.horizontal(|ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(UPDATES_DROP).strong());
                if ui.button("Choose file…").clicked() { pick = rfd::FileDialog::new().add_filter("List", &["toml"]).pick_file() }
            }));
            if let Some((ok, t)) = &self.updated { ui.add_space(4.0); ui.colored_label(if *ok { OK } else { BAD }, t); }
            ui.add_space(6.0);
            let builds = self.list.build.iter().map(|b| if b.confirmed { check::cdpr(&b.game) } else { format!("{} (draft)", check::cdpr(&b.game)) }).collect::<Vec<_>>().join(", ");
            egui::Grid::new("lists").num_columns(4).spacing([16.0, 6.0]).striped(true).show(ui, |ui| {
                for h in ["List", "Dated", "Covers", "In use"] { ui.strong(h); }
                ui.end_row();
                for (what, date, covers, source) in [("Compatibility list (compat.toml)", &self.list.updated, format!("game {builds}"), self.source),
                                                    ("Framework Net list (net.toml)", &self.net.updated, count(self.net.core.len(), "core"), self.net_source)] {
                    ui.label(what); ui.label(date); ui.label(covers); ui.label(source);
                    ui.end_row();
                }
            });
            if let Some(w) = &self.warning { ui.add_space(4.0); ui.colored_label(Color32::YELLOW, w); }
            if let Some(d) = update::dir() { ui.add_space(4.0); ui.weak(format!("Newer lists are kept in {}", d.display())); }
        });
        self.updates = open;
        if let Some(p) = pick { self.take(&[p]) }
    }

    /// Scans on a background thread, so a slow drive never freezes the window.
    fn rescan(&mut self) {
        let clean = |s: &str| PathBuf::from(s.trim().trim_matches('"'));   // tolerates a pasted "quoted path"
        let (game, mo2, list, net) = (clean(&self.game), clean(&self.mo2), self.list.clone(), self.net.clone());
        if game.as_os_str().is_empty() { return self.report = None }
        self.job = Some(thread::spawn(move || {
            let mods = if mo2.as_os_str().is_empty() { vec![] } else { locate::mo2_mods(&mo2)? };
            check::check(&list, &net, &game, &mods)
        }));
    }

    fn poll(&mut self) {
        if self.job.as_ref().is_some_and(JoinHandle::is_finished) {
            self.report = Some(self.job.take().unwrap().join().unwrap_or_else(|_| Err("The scan stopped unexpectedly.".into())));
            self.n_backups = match &self.report { Some(Ok(r)) => remove::list(&r.game).len(), _ => 0 };
            if let Some(Ok(r)) = &self.report {                  // after every scan: open Updated mods detected for backups not offered yet
                let dirs: Vec<PathBuf> = r.updated.iter().map(|u| u.backup.dir.clone()).collect();
                if !r.mac && dirs.iter().any(|d| !self.asked.contains(d)) { self.obsolete = Some((ticks(r), false)) }
                self.asked = dirs;
            }
        }
    }

    fn pick(&mut self, mo2: bool) {
        let field = if mo2 { &mut self.mo2 } else { &mut self.game };
        let dlg = rfd::FileDialog::new();
        let dlg = if Path::new(field.as_str()).is_dir() { dlg.set_directory(field.as_str()) } else { dlg };
        if let Some(d) = dlg.pick_folder() { *field = d.display().to_string(); self.rescan() }
    }

    fn results(&mut self, ui: &mut egui::Ui) {
        let Some(Ok(r)) = &self.report else { return };
        ui.horizontal(|ui| {
            ui.label("Mod filter:");
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(300.0));
            if ui.button("x").clicked() { self.filter.clear() }
        });
        ui.separator();
        let q = self.filter.to_lowercase();
        let rows: Vec<_> = r.rows.iter().filter(|x| x.name.to_lowercase().contains(&q)).collect();
        let of = |s| rows.iter().copied().filter(move |x| x.status == s).collect::<Vec<_>>();
        let unlisted: Vec<_> = r.unlisted.iter().filter(|n| n.to_lowercase().contains(&q)).collect();
        let checks = &self.checks;
        let mut ask: Option<Vec<&check::Row>> = None;          // rows whose Remove… was pressed
        let mut report = false;                                  // Open report was pressed
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if !r.crash_reporter {
                ui.horizontal(|ui| {
                    dot(ui, Color32::GRAY, check::NO_CRASH_REPORTER);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let url = check::nexus_url(check::CRASH_REPORTER);
                        if ui.small_button("Open on Nexus").on_hover_text("Opens Advanced Crash Reporter's page in your web browser").clicked() { ui.ctx().open_url(egui::OpenUrl::new_tab(url)) }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(check::NO_CRASH_REPORTER).truncate()));
                    });
                });
                ui.add_space(4.0);
            }
            if let Some(l) = &r.last {
                let n = l.errors.len() + [l.crash.is_some(), l.memory.is_some(), l.lead.is_some()].into_iter().map(usize::from).sum::<usize>();
                let mut what = vec![];
                if l.crash.is_some() { what.push("it crashed".to_string()) } else if l.memory.is_some() { what.push("memory ran nearly full".to_string()) }
                if !l.errors.is_empty() || what.is_empty() { what.push(format!("mods logged {}", count(l.errors.len(), "error"))) }
                let title = format!("Your last launch, {}: {}", l.when, what.join(", and "));
                group(ui, "last", Color32::RED, title, n, true, |ui| {
                    ui.weak(LAST_TIP);
                    if let Some((c, file)) = &l.crash {
                        ui.horizontal(|ui| {
                            dot(ui, Color32::RED, file);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                report |= l.report.is_some() && ui.small_button("Open report").on_hover_text("Opens Advanced Crash Reporter's report in your text editor").clicked();
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(RichText::new(c).strong()).truncate().show_tooltip_when_elided(false))
                                    .on_hover_text(format!("{c}\n\nReport: {file}")));
                            });
                        });
                    }
                    for m in [&l.lead, &l.memory].into_iter().flatten() { ui.horizontal(|ui| { dot(ui, Color32::RED, ""); ui.add(egui::Label::new(RichText::new(m).strong()).truncate()) }); }
                    for (who, msg) in &l.errors {
                        ui.horizontal(|ui| {
                            dot(ui, Color32::RED, "");
                            cell(ui, 190.0, |ui| ui.add(egui::Label::new(RichText::new(who).strong()).truncate()));
                            ui.add(egui::Label::new(msg).truncate());          // shows the whole line on hover when cut
                        });
                    }
                });
            }
            for (s, title, open) in [(Status::Red, "Likely to break", true), (Status::Gray, "Not confirmed", true), (Status::Green, "OK", false)] {
                let list = of(s);
                group(ui, title, color(s), format!("{title}: {}", count(list.len(), "mod")), list.len(), open, |ui| {
                    let can: Vec<&check::Row> = list.iter().copied().filter(|x| !x.remove.is_empty()).collect();
                    if can.len() > 1 && ui.button(format!("Remove all {}…", can.len())).on_hover_text(REMOVE_TIP).clicked() { ask = Some(can) }
                    for x in &list {
                    ui.horizontal(|ui| {
                        dot(ui, color(s), &x.why);
                        cell(ui, 190.0, |ui| ui.add(egui::Label::new(RichText::new(&x.name).strong()).truncate()));   // a long archive name is cut, in full on hover
                        cell(ui, 60.0, |ui| ui.weak(x.version.as_deref().unwrap_or("")));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if !x.remove.is_empty() {
                                if ui.small_button("Remove…").on_hover_text(REMOVE_TIP).clicked() { ask = Some(vec![x]) }
                            } else if !x.mo2.is_empty() {
                                ui.weak("in MO2").on_hover_text(format!("Its files are in Mod Organizer 2 ({}). Untick it there.", x.mo2.join(", ")));
                            } else if !x.vortex.is_empty() {
                                ui.weak("in Vortex").on_hover_text(format!("Vortex installed it ({}). Disable it there, or Vortex puts it back.", x.vortex.join(", ")));
                            }
                            if let Some(id) = x.nexus_id {
                                let url = check::nexus_url(id);
                                if ui.small_button("Copy link").on_hover_text(&url).clicked() { ui.ctx().copy_text(url.clone()) }
                                if ui.small_button("Open on Nexus").on_hover_text("Opens the mod's page in your web browser").clicked() {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                                }
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(&x.why).truncate()));
                        });
                    });
                    for n in &x.notes { ui.horizontal(|ui| { ui.add_space(24.0); ui.label(format!("• {} ({}, {})", n.text, n.source, n.date)) }); }
                    if s == Status::Red && let Some(c) = checks.get(&x.name.to_lowercase()) {
                        ui.horizontal(|ui| { ui.add_space(24.0); ui.weak(format!("• Your pre-install check on {}: {}", c.when, c.summary))
                            .on_hover_text(if c.breaks.is_empty() { "It found no certain breaks then.".to_string() } else { c.breaks.join("\n") }) });
                    }
                    }
                });
            }
            let n = &r.net;
            let hit = |x: &&net::Row| x.title.to_lowercase().contains(&q) || x.lines.iter().any(|l| l.to_lowercase().contains(&q));
            let parts = [("Cores", &n.cores), ("Overlaps", &n.overlaps), ("Replaced and wrapped", &n.details)].map(|(head, v)| (head, v.iter().filter(&hit).collect::<Vec<_>>()));
            let notice = n.notice.as_ref().filter(|t| t.to_lowercase().contains(&q));       // the Mods menu mods it can't check, as plain text: not a verdict
            let shown: usize = parts.iter().map(|p| p.1.len()).sum::<usize>() + usize::from(notice.is_some());
            let title = format!("Framework Net: {}, {}, {} engine-reaching", count(n.cores.len(), "core"), count(n.overlaps.len(), "overlap"), count(n.engine, "mod"));
            group(ui, "net", NET, title, shown, true, |ui| {
                ui.weak(NET_TIP);
                if let Some(t) = notice { ui.add_space(2.0); ui.label(t.as_str()); }
                for (head, rows) in parts.iter().filter(|p| !p.1.is_empty()) {
                    ui.add_space(2.0);
                    ui.label(RichText::new(*head).strong());
                    for x in rows {
                        egui::CollapsingHeader::new(&x.title).id_salt((head, &x.title)).default_open(false).show(ui, |ui| for l in &x.lines {
                            ui.add(egui::Label::new(RichText::new(l).weak()).wrap());
                        });
                    }
                }
            });
            group(ui, "unlisted", Color32::GRAY, format!("Unlisted native plugins: {}", unlisted.len()), unlisted.len(), true, |ui| {
                ui.weak(UNLISTED_TIP);
                for n in &unlisted { ui.horizontal(|ui| { dot(ui, Color32::GRAY, UNLISTED_TIP); ui.label(n.as_str()) }); }
            });
            if rows.len() + unlisted.len() == 0 { ui.weak(if q.is_empty() { "None of the listed frameworks or mods are installed." } else { "No mods match the filter." }); }
        });
        if let Some(rows) = ask {                                // each entry once, even when two mods share it
            let mut seen: Vec<&str> = vec![];
            let mods = rows.iter().map(|x| (x.name.clone(), x.why.clone(), x.remove.iter().filter(|(p, _)| {
                let new = !seen.contains(&p.as_str());
                seen.push(p);
                new
            }).map(|(p, part)| (p.clone(), part.clone(), true)).collect(), x.mo2.clone(), x.vortex.clone())).collect();
            self.removal = Some(Removal { mods, delete: false });
        }
        if report && let Some(p) = r.last.as_ref().and_then(|l| l.report.as_ref()) { self.notice = open(p, false) }
    }

    /// The Remove dialog. Nothing changes until the user presses Back up and remove, or Delete and then Delete for good.
    fn removal_dialog(&mut self, ctx: &egui::Context) {
        let (Some(mut rm), Some(Ok(r))) = (self.removal.take(), &self.report) else { return };
        let game = r.game.clone();
        let ticked = rm.mods.iter().flat_map(|m| &m.2).filter(|e| e.2).count();
        let (mut run, mut close) = (None, false);              // run: Some(delete?) once confirmed
        let screen = ctx.screen_rect().size();                  // fits the smallest window too
        let modal = egui::Modal::new(egui::Id::new("remove")).show(ctx, |ui| {
            ui.set_width((screen.x - 80.0).clamp(300.0, 640.0));
            ui.heading(match rm.mods.as_slice() { [one] => format!("Remove {}", one.0), all => format!("Remove {} mods", all.len()) });
            ui.label(REMOVE_INFO);
            if folder_row(ui, "Backups go to", &game) { self.notice = open_folder(&game) }
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height((screen.y - 240.0).clamp(100.0, 340.0)).show(ui, |ui| for (name, why, entries, mo2, vortex) in &mut rm.mods {
                ui.label(RichText::new(name.as_str()).strong()).on_hover_text(why.as_str());
                for (p, part, tick) in entries.iter_mut() {
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.checkbox(tick, RichText::new(p.as_str()).monospace());
                        match part {
                            Part::Own => {}
                            Part::Kin => { ui.weak("same name").on_hover_text("Found elsewhere under the same name, so likely part of this mod"); }
                            Part::Uses(b) => { ui.weak(format!("builds on {b}")).on_hover_text(format!("Part of a mod whose scripts use {b}'s code. \
                                Left in place without {b}, redscript can't compile it, and that stops every script mod.")); }
                            Part::Stray => { ui.weak("single file").on_hover_text("One file this mod keeps in another mod's folder or in r6/storages. Only this file is moved."); }
                        }
                    });
                }
                for (v, how, what) in [(&*mo2, "Mod Organizer 2", "Untick"), (&*vortex, "Vortex", "Disable")].into_iter().filter(|v| !v.0.is_empty()) {
                    ui.horizontal(|ui| { ui.add_space(14.0); ui.weak(format!("Also in {how}: {}. {what} {} there.", v.join(", "), if v.len() == 1 { "it" } else { "them" })) });
                }
            });
            ui.separator();
            ui.horizontal(|ui| if rm.delete {
                ui.colored_label(BAD, format!("Delete the {ticked} ticked {} for good? This can't be undone.", if ticked == 1 { "item" } else { "items" }));
                if ui.add_enabled(ticked > 0, egui::Button::new(RichText::new("Delete for good").color(BAD))).clicked() { run = Some(true) }
                if ui.button("Back").clicked() { rm.delete = false }
            } else {
                if ui.add_enabled(ticked > 0, egui::Button::new(RichText::new("Back up and remove").strong())).clicked() { run = Some(false) }
                if ui.add_enabled(ticked > 0, egui::Button::new("Delete permanently…")).clicked() { rm.delete = true }
                if ui.button("Cancel").clicked() { close = true }
            });
        });
        let Some(delete) = run else { if !close && !modal.should_close() { self.removal = Some(rm) } return };
        let (mut done, mut failed) = (vec![], vec![]);
        for (name, why, entries, ..) in &rm.mods {
            let paths: Vec<String> = entries.iter().filter(|e| e.2).map(|e| e.0.clone()).collect();
            if paths.is_empty() { continue }
            let r = if delete { remove::delete(&game, name, why, &paths) } else { remove::backup(&game, name, why, &paths).map(|_| ()) };
            match r { Ok(()) => done.push(name.as_str()), Err(e) => failed.push(format!("{name}: {e}")) }
        }
        let head = (!done.is_empty()).then(|| if delete { format!("Deleted {}.", done.join(", ")) } else { format!(
            "Backed up and removed {} to {}. The Backups window can put {} back.", done.join(", "), game.join(remove::DIR).display(), if done.len() == 1 { "it" } else { "them" }) });
        self.notice = Some((failed.is_empty(), head.into_iter().chain(failed).collect::<Vec<_>>().join("\n")));   // never empty: something was ticked
        self.rescan();
    }

    /// Updated mods detected: deletes the backups of mods that have a newer version installed, once the user says yes twice.
    fn updates_dialog(&mut self, ctx: &egui::Context) {
        let (Some((mut ticked, mut sure)), Some(Ok(r))) = (self.obsolete.take(), &self.report) else { return };
        let (game, screen, n) = (r.game.clone(), ctx.screen_rect().size(), ticked.iter().filter(|t| t.1).count());
        let (mut run, mut close) = (false, false);
        let modal = egui::Modal::new(egui::Id::new("updated")).show(ctx, |ui| {
            ui.set_width((screen.x - 80.0).clamp(300.0, 900.0));
            ui.heading("Updated mods detected");
            ui.label(UPDATED_INFO);
            if r.vortex { ui.weak(VORTEX_NOTE); }
            if folder_row(ui, "Kept in", &game) { self.notice = open_folder(&game) }
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height((screen.y - 260.0).clamp(100.0, 340.0)).show(ui, |ui| for u in &r.updated {
                let Some(t) = ticked.iter_mut().find(|t| t.0 == u.backup.dir) else { continue };
                ui.checkbox(&mut t.1, RichText::new(format!("{}  ·  backed up {}", u.backup.name, u.backup.date)).strong()).on_hover_text(&u.backup.why);
                for p in &u.backup.paths {
                    let new = u.newer.iter().find(|x| x.0 == *p).map_or(String::new(), |(_, n)| format!("  ·  newer installed: {}", n.rsplit('/').next().unwrap_or(n)));
                    ui.horizontal(|ui| { ui.add_space(24.0); ui.add(egui::Label::new(RichText::new(format!("{p}{new}")).monospace()).truncate()) });
                }
            });
            ui.separator();
            ui.horizontal(|ui| if sure {
                ui.colored_label(BAD, format!("Delete {} for good? This can't be undone.", count(n, "backup")));
                run = ui.add_enabled(n > 0, egui::Button::new(RichText::new("Delete for good").color(BAD))).clicked();
                if ui.button("Back").clicked() { sure = false }
            } else {
                ui.label(RichText::new("Delete the obsolete versions?").strong());
                sure = ui.add_enabled(n > 0, egui::Button::new("Yes, delete…")).clicked();
                close = ui.button("Not now").clicked();
            });
        });
        if !run { if !close && !modal.should_close() { self.obsolete = Some((ticked, sure)) } return }
        let (mut done, mut failed) = (vec![], vec![]);
        for b in r.updated.iter().map(|u| &u.backup).filter(|b| ticked.iter().any(|t| t.1 && t.0 == b.dir)) {
            match remove::discard(&game, b) { Ok(()) => done.push(b.name.clone()), Err(e) => failed.push(format!("{}: {e}", b.name)) }
        }
        let head = (!done.is_empty()).then(|| format!("Deleted the obsolete {} of {}.", if done.len() == 1 { "backup" } else { "backups" }, done.join(", ")));
        self.notice = Some((failed.is_empty(), head.into_iter().chain(failed).collect::<Vec<_>>().join("\n")));
        self.rescan();
    }

    /// Backups: restore a backed-up mod, or delete its backup.
    fn backups_window(&mut self, ctx: &egui::Context) {
        let (Some(list), Some(Ok(r))) = (&self.backups, &self.report) else { return };
        let game = r.game.clone();
        let (mut open, mut act) = (true, None);                 // act: (backup, restore?)
        egui::Window::new("Backups").open(&mut open).default_width(620.0).collapsible(false).show(ctx, |ui| {
            ui.weak(BACKUPS_INFO);
            if folder_row(ui, "Kept in", &game) { self.notice = open_folder(&game) }
            ui.separator();
            if list.is_empty() { ui.label("No backups."); }
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| for b in list {
                let asked = self.discard.as_ref() == Some(&b.dir);
                let updated = r.updated.iter().any(|u| u.backup.dir == b.dir);
                ui.horizontal(|ui| {
                    ui.weak(&b.date);
                    ui.label(RichText::new(&b.name).strong()).on_hover_text(format!("{}\n\n{}\n\nIn {}", b.why, b.paths.join("\n"), b.dir.display()));
                    if updated { ui.weak("newer version installed").on_hover_text(UPDATED_TIP); }
                    if !r.mac { ui.with_layout(Layout::right_to_left(Align::Center), |ui| if asked {
                        if ui.small_button("Keep").clicked() { self.discard = None }
                        if ui.small_button(RichText::new("Delete for good").color(BAD)).clicked() { act = Some((b.clone(), false)) }
                    } else {
                        if ui.small_button("Delete…").on_hover_text("Deletes this backup for good").clicked() { self.discard = Some(b.dir.clone()) }
                        if ui.add_enabled(!updated, egui::Button::new("Restore").small()).on_hover_text("Moves its files back into the game folder")
                            .on_disabled_hover_text(UPDATED_TIP).clicked() { act = Some((b.clone(), true)) }
                    }); }
                });
                if asked {
                    let n = b.paths.len();
                    ui.colored_label(BAD, if n == 1 { "Delete this backed-up item for good? This can't be undone.".into() } else { format!("Delete these {n} backed-up items for good? This can't be undone.") });
                    for p in &b.paths { ui.horizontal(|ui| { ui.add_space(14.0); ui.monospace(p) }); }
                }
            });
        });
        if let Some((b, restore)) = act {
            self.notice = Some(match if restore { remove::restore(&game, &b) } else { remove::discard(&game, &b) } {
                Ok(()) if restore => (true, format!("Restored {}.", b.name)),
                Ok(()) => (true, format!("Deleted the backup of {}.", b.name)),
                Err(e) => (false, e),
            });
            self.discard = None;
            let fresh = remove::list(&game);
            self.n_backups = fresh.len();
            self.backups = Some(fresh);
            self.rescan();                                      // the Updated mods list follows the backups
        }
        if !open { self.backups = None; self.discard = None }
    }

    /// The Pre-install check: reads a Candidate and checks it against the install. It never installs or changes anything.
    fn pre_window(&mut self, ctx: &egui::Context) {
        let Some(mut w) = self.pre.take() else { return };
        let Some(Ok(r)) = &self.report else {                   // without a scan there's nothing to compare the mod with
            let mut open = true;
            egui::Window::new("Pre-install check").open(&mut open).default_width(520.0).collapsible(false).show(ctx, |ui| {
                ui.label("Choose your Cyberpunk 2077 folder first: a mod is checked against the mods you have installed.");
            });
            self.pre = open.then_some(w);
            return
        };
        let (inst, nl) = (r.installed.clone(), &self.net);
        let done = w.poll(&inst, nl);
        if w.busy() { ctx.request_repaint_after(Duration::from_millis(50)) }
        if !w.busy() && let Some(f) = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|d| d.path.clone()).find(|f| !check::ext(f, &["toml"]))) { w = PreWin::start(f) }
        let hovering = hovered(ctx, false);
        let (mut open, mut toggle) = (true, None);              // toggle: (step, group, option, ticked)
        let wide = (ctx.screen_rect().width() - 180.0).clamp(300.0, 980.0);
        egui::Window::new("Pre-install check").open(&mut open).default_width(wide).collapsible(false).show(ctx, |ui| {
            ui.set_min_width(wide);
            ui.weak(PRE_INFO);
            ui.add_space(4.0);
            let frame = egui::Frame::new().fill(if hovering { NET.gamma_multiply(0.25) } else { ui.visuals().faint_bg_color }).inner_margin(10.0).corner_radius(4.0);
            frame.show(ui, |ui| ui.horizontal(|ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(PRE_DROP).strong());
                for (label, file) in [("Choose file…", true), ("Choose folder…", false)] {
                    if ui.add_enabled(!w.busy(), egui::Button::new(label)).clicked() {
                        let d = rfd::FileDialog::new().add_filter("Mod archive", &["7z", "zip"]);
                        if let Some(p) = if file { d.pick_file() } else { d.pick_folder() } { w = PreWin::start(p) }
                    }
                }
            }));
            if w.file.is_empty() { return }
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new(&w.file).monospace()).truncate()).on_hover_text(&w.file);
            if w.busy() {
                let (done, total) = (w.pr.done.load(Ordering::Relaxed), w.pr.total.load(Ordering::Relaxed));
                ui.horizontal(|ui| {
                    let bar = egui::ProgressBar::new(if total > 0 { done as f32 / total as f32 } else { 0.0 }).desired_width(260.0)
                        .text(if w.read.is_some() { format!("Reading… {} MB", done >> 20) } else { "Checking…".into() });
                    ui.add(bar);
                    if ui.button("Cancel").clicked() { w.pr.stop.store(true, Ordering::Relaxed) }
                });
            }
            if let Some(e) = &w.error { ui.colored_label(BAD, e); }
            let (Some(c), Some(p)) = (&w.cand, &w.out) else { return };
            ui.separator();
            ui.horizontal(|ui| {
                ui.heading(RichText::new(c.name.clone() + &c.version.as_deref().map_or(String::new(), |v| format!(" {v}"))).strong());
                if let Some(id) = c.nexus_id && ui.small_button("Open on Nexus").on_hover_text("Opens the mod's page in your web browser").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(check::nexus_url(id)));
                }
            });
            ui.label(RichText::new(p.summary()).strong().color(if p.breaks.is_empty() { ui.visuals().text_color() } else { BAD }));
            ui.weak(&p.reach);
            egui::ScrollArea::vertical().max_height((ctx.screen_rect().height() * 0.62).max(160.0)).auto_shrink([false, true]).show(ui, |ui| {
                for (head, lines, color) in [("Will break", &p.breaks, BAD), ("Notes", &p.notes, ui.visuals().weak_text_color())] {
                    if lines.is_empty() { continue }
                    ui.add_space(4.0);
                    ui.label(RichText::new(head).strong());
                    for l in lines { ui.horizontal(|ui| { dot(ui, color, ""); ui.add(egui::Label::new(RichText::new(l).color(color)).wrap()) }); }
                }
                for x in &p.net {
                    ui.add_space(2.0);
                    egui::CollapsingHeader::new(&x.title).id_salt(("pre", &x.title)).show(ui, |ui| for l in &x.lines { ui.weak(l); });
                }
                if let Some(f) = &c.fomod {
                    ui.add_space(6.0);
                    ui.label(RichText::new("Installer options").strong());
                    ui.weak("Ticked as the installer would have them. Only the ticked files are checked.");
                    for (si, st) in f.steps.iter().enumerate() {
                        if !st.name.is_empty() { ui.label(RichText::new(&st.name).italics()); }
                        for (gi, g) in st.groups.iter().enumerate() {
                            ui.horizontal(|ui| { ui.add_space(10.0); ui.weak(format!("{} ({})", g.name, candidate::rule(g.kind))) });
                            for (oi, o) in g.options.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.add_space(22.0);
                                    let mut on = o.on;
                                    let r = ui.add_enabled(candidate::changeable(g.kind, o), egui::Checkbox::new(&mut on, &o.name));
                                    if !o.about.is_empty() { r.on_hover_text(&o.about); }
                                    if on != o.on { toggle = Some((si, gi, oi, on)) }
                                });
                            }
                        }
                    }
                }
                if !p.entries.is_empty() {
                    ui.add_space(6.0);
                    ui.weak(format!("It would install: {}", p.entries.join(", ")));
                }
            });
        });
        if let Some((s, g, o, on)) = toggle && let Some(c) = &mut w.cand && let Some(f) = &mut c.fomod && f.set(s, g, o, on) { w.recheck(&inst, nl) }
        if done && let (Some(c), Some(p)) = (&w.cand, &w.out) { // remembered, so a later problem with this mod shows what the check said
            let key = c.name.to_lowercase();
            let it = Checked { when: remove::today(), summary: p.summary(), breaks: p.breaks.clone() };
            if self.checks.get(&key).is_none_or(|x| x.summary != it.summary || x.breaks != it.breaks) { self.checks.insert(key, it); }
        }
        self.pre = open.then_some(w);
    }

    /// --launch: says why the game hasn't started yet, and lets the user start it anyway or not at all.
    fn launch_bar(&self, ui: &mut egui::Ui) {
        let n = match &self.report { Some(Ok(r)) => Some(reds(r)), _ => None };
        let text = match n {
                _ if self.job.is_some() => "Checking your mods before the game starts…".to_string(),
                Some(0) => "Nothing is likely to break now.".into(),
                Some(1) => "The game hasn't started: 1 mod is likely to break. Fix it below, or launch anyway.".into(),
                Some(n) => format!("The game hasn't started: {n} mods are likely to break. Fix them below, or launch anyway."),
                None => "The game hasn't started: your mods couldn't be checked. Choose your game folder, or launch anyway.".into(),
        };
        egui::Frame::new().fill(Color32::from_rgba_unmultiplied(220, 50, 50, 40)).inner_margin(8.0).corner_radius(4.0).show(ui, |ui| {
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 20.0), Layout::right_to_left(Align::Center), |ui| {   // buttons first, so a narrow window cuts the text
                if ui.button("Don't launch").clicked() { ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close) }
                if ui.add_enabled(self.job.is_none(), egui::Button::new(RichText::new(if n == Some(0) { "Launch the game" } else { "Launch anyway" }).strong())).clicked() { self.go(ui.ctx()) }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(egui::Label::new(RichText::new(text).strong()).truncate()));
            });
        });
    }

    fn go(&self, ctx: &egui::Context) {
        if let Some(go) = &self.launch { go.store(true, Ordering::Relaxed) }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn start_page(&mut self, ui: &mut egui::Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            ui.heading("Choose your Cyberpunk 2077 folder to begin");
            ui.label("It's the folder that holds bin, archive and r6. Nothing in it is changed unless you ask.");
            ui.add_space(12.0);
            if ui.add(egui::Button::new(RichText::new("Browse…").size(18.0)).min_size(egui::vec2(160.0, 36.0))).clicked() { self.pick(false) }
            if let Some(Err(e)) = &self.report { ui.add_space(12.0); ui.colored_label(Color32::RED, e); }
        });
    }
}

/// Is a file being dragged over the window that this drop zone takes: a list (.toml), or anything else?
fn hovered(ctx: &egui::Context, list: bool) -> bool {
    ctx.input(|i| i.raw.hovered_files.iter().any(|f| f.path.as_ref().is_none_or(|p| check::ext(p, &["toml"]) == list)))
}

/// Both lists as `update::dir` holds them, or built in: each with where it came from, and any warnings.
fn lists() -> (Manifest, &'static str, net::List, &'static str, Option<String>) {
    let dir = update::dir();
    let ((list, source, w), (net, net_source, w2)) = (Manifest::load(dir.as_deref()), net::List::load(dir.as_deref()));
    (list, source, net, net_source, [w, w2].into_iter().flatten().reduce(|a, b| format!("{a}\n{b}")))
}

/// The backup folder's full path, with Open folder once it exists. Returns true when Open folder is pressed.
fn folder_row(ui: &mut egui::Ui, label: &str, game: &Path) -> bool {
    let d = game.join(remove::DIR);
    ui.horizontal(|ui| {
        ui.weak(label);
        let open = ui.add_enabled(remove::home(game).is_ok_and(|d| d.is_dir()), egui::Button::new("Open folder"))
            .on_disabled_hover_text("Made with the first backup").clicked();
        ui.add(egui::Label::new(RichText::new(d.display().to_string()).monospace()).truncate()).on_hover_text(d.display().to_string());
        open
    }).inner
}
/// Shows the backup folder in the system's file manager. Only ever that folder, and only if it's a plain folder.
fn open_folder(game: &Path) -> Option<(bool, String)> { open(&remove::home(game).ok()?, true) }
/// Shows a plain folder in the file manager, or opens a plain file (never a link) in its default app, such as a crash report in a text editor.
fn open(p: &Path, dir: bool) -> Option<(bool, String)> {
    if !fs::symlink_metadata(p).is_ok_and(|m| if dir { m.is_dir() } else { m.is_file() }) { return None }
    let with = if cfg!(windows) { "explorer" } else if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    Command::new(with).arg(p).spawn().err().map(|e| (false, format!("Couldn't open {} with {with}: {e}", p.display())))
}
/// Every backup in Updated mods detected, ticked.
fn ticks(r: &Report) -> Vec<(PathBuf, bool)> { r.updated.iter().map(|u| (u.backup.dir.clone(), true)).collect() }
fn reds(r: &Report) -> usize { r.rows.iter().filter(|x| x.status == Status::Red).count() }

/// The game folder a launch command points into, e.g. Steam's `...\Cyberpunk 2077\REDprelauncher.exe`.
fn game_of(cmd: &[String]) -> Option<PathBuf> {
    cmd.iter().map(Path::new).find_map(|p| p.ancestors().find(|a| locate::is_game(a))).map(Path::to_path_buf)
}

/// Starts the game command and waits for it, so Steam sees the game running until it closes.
fn launch(cmd: &[String]) -> ! {
    match Command::new(&cmd[0]).args(&cmd[1..]).spawn() {
        Ok(mut c) => std::process::exit(c.wait().ok().and_then(|s| s.code()).unwrap_or(0)),
        Err(e) => {
            rfd::MessageDialog::new().set_title(TITLE).set_description(format!("The game couldn't be started: {e}\n\n{}", cmd.join(" "))).show();
            std::process::exit(1)
        }
    }
}

const OK: Color32 = Color32::from_rgb(40, 160, 70);
const NET: Color32 = Color32::from_rgb(90, 140, 200);          // the Net's group: neutral, never a verdict
const BAD: Color32 = Color32::from_rgb(220, 60, 60);

fn color(s: Status) -> Color32 { match s { Status::Red => Color32::RED, Status::Gray => Color32::GRAY, Status::Green => Color32::GREEN } }

/// A 10 px status circle, as in red4-conflicts, with hover text so colour is never the only cue.
fn dot(ui: &mut egui::Ui, color: Color32, tip: &str) {
    let (rect, r) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
    if !tip.is_empty() { r.on_hover_text(tip); }
}

/// A fixed-width column, so names, versions and reasons line up from row to row.
fn cell(ui: &mut egui::Ui, w: f32, add: impl FnOnce(&mut egui::Ui) -> egui::Response) {
    ui.allocate_ui_with_layout(egui::vec2(w, 18.0), Layout::left_to_right(Align::Center), |ui| { ui.set_min_width(w); ui.set_max_width(w); add(ui) });
}

/// A collapsible group headed by a status circle; hidden when empty.
fn group(ui: &mut egui::Ui, id: &str, color: Color32, title: String, n: usize, open: bool, body: impl FnOnce(&mut egui::Ui)) {
    if n == 0 { return }
    let mut clicked = false;                                     // the title opens and closes it too, not only the arrow
    let mut h = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), ui.make_persistent_id(id), open).show_header(ui, |ui| {
        dot(ui, color, "");
        clicked = ui.add(egui::Label::new(RichText::new(title).strong()).selectable(false).sense(egui::Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
    });
    if clicked { h.toggle() }
    h.body(body);
    ui.add_space(4.0);
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll();
        if self.job.is_some() { ctx.request_repaint_after(Duration::from_millis(50)) }
        if self.auto && self.job.is_none() {                // --launch: start the game at once when nothing is red
            self.auto = false;
            if let Some(Ok(r)) = &self.report && reds(r) == 0 { self.go(ctx) }
        }
        let pref = ctx.options(|o| o.theme_preference);
        if self.theme != Some(pref) {                       // keep the native title bar in step with the theme
            self.theme = Some(pref);
            ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(match pref {
                ThemePreference::Dark => egui::SystemTheme::Dark,
                ThemePreference::Light => egui::SystemTheme::Light,
                ThemePreference::System => egui::SystemTheme::SystemDefault,
            }));
        }
        egui::TopBottomPanel::top("menu").show(ctx, |ui| egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("About", |ui| ui.vertical(|ui| { ui.set_max_width(440.0); ui.label(ABOUT) }));
            if let Some(Ok(r)) = &self.report
                && ui.button(format!("Backups ({})", self.n_backups)).on_hover_text("Mods you backed up and removed").clicked() {
                self.backups = Some(remove::list(&r.game));
            }
            if self.report.as_ref().is_some_and(Result::is_ok) && ui.button("Pre-install check…").on_hover_text(PRE_TIP).clicked() && self.pre.is_none() {
                self.pre = Some(PreWin::default());
            }
            if ui.button("Updates").on_hover_text(UPDATES_TIP).clicked() { self.updates = true }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.horizontal(egui::widgets::global_theme_preference_buttons);
                ui.separator();
                ui.weak(concat!("v", env!("CARGO_PKG_VERSION")));
            });
        }));
        egui::TopBottomPanel::top("bar").show(ctx, |ui| {
            ui.add_space(6.0);
            let mut go = false;
            for (label, mo2) in [("Game folder:", false), ("Mod Organizer 2:", true)] {
                ui.horizontal(|ui| {
                    ui.add_sized([110.0, 20.0], egui::Label::new(label));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if mo2 && ui.button("Clear").on_hover_text("Don't use Mod Organizer 2").clicked() { self.mo2.clear(); go = true }
                        if !mo2 && ui.add_enabled(self.job.is_none(), egui::Button::new("⟳ Rescan")).clicked() { go = true }
                        if ui.button("Browse…").on_hover_text(if mo2 { "The MO2 instance folder, which holds ModOrganizer.ini" } else { "" }).clicked() { self.pick(mo2) }
                        let field = if mo2 { &mut self.mo2 } else { &mut self.game };
                        let hint = if mo2 { "not used" } else { "" };
                        let edit = ui.add(egui::TextEdit::singleline(field).hint_text(hint).desired_width(f32::INFINITY));
                        if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) { go = true }
                    });
                });
            }
            if go { self.rescan() }
            ui.horizontal(|ui| {
                if let Some(Ok(r)) = &self.report {
                    ui.label(format!("Game build {}", r.build.as_deref().map_or_else(|| "unknown".into(), check::cdpr)));
                    ui.weak("·");
                }
                ui.weak(format!("Compatibility list {} ({})", self.list.updated, self.source));
                ui.weak("·");
                ui.weak(format!("Net list {} ({})", self.net.updated, self.net_source));
                if let Some(Ok(Report { last: Some(l), .. })) = &self.report { ui.weak("·"); ui.weak(format!("Last launch {}", l.when)); }
                if let Some(Ok(r)) = &self.report && r.net.menu > 0 { ui.weak("·"); ui.weak(format!("Mods menu: {} downloaded", count(r.net.menu, "mod"))).on_hover_text(check::MENU_NOTE); }
                if self.job.is_some() { ui.spinner(); }
            });
            if let Some(w) = &self.warning { ui.colored_label(Color32::YELLOW, w); }
            if self.launch.is_some() { self.launch_bar(ui) }
            let mut seen = false;
            if let Some((ok, t)) = &self.notice {
                ui.horizontal(|ui| { ui.colored_label(if *ok { OK } else { BAD }, t); seen = ui.small_button("OK").clicked() });
            }
            if seen { self.notice = None }
            if let Some(Ok(r)) = &self.report && !r.updated.is_empty() && self.obsolete.is_none() && !r.mac {
                let (n, mut review) = (r.updated.len(), false);
                egui::Frame::new().fill(Color32::from_rgba_unmultiplied(40, 160, 70, 40)).inner_margin(8.0).corner_radius(4.0).show(ui, |ui| ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Updated mods detected: {} {} a newer version installed.", count(n, "backed-up mod"), if n == 1 { "has" } else { "have" })).strong());
                    review = ui.button("Review…").clicked();
                }));
                if review { self.obsolete = Some((ticks(r), false)) }
            }
            if let Some(Ok(Report { banner: Some((warn, b)), .. })) = &self.report {
                let fill = if *warn { Color32::from_rgba_unmultiplied(220, 50, 50, 40) } else { Color32::from_rgba_unmultiplied(128, 128, 128, 40) };
                egui::Frame::new().fill(fill).inner_margin(8.0).corner_radius(4.0)
                    .show(ui, |ui| { ui.set_width(ui.available_width()); ui.label(RichText::new(b).strong()) });
            }
            ui.add_space(4.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| match &self.report {
            Some(Ok(_)) => self.results(ui),
            _ if self.job.is_some() => { ui.centered_and_justified(egui::Ui::spinner); }
            _ => self.start_page(ui),
        });
        self.removal_dialog(ctx);
        self.updates_dialog(ctx);
        self.backups_window(ctx);
        self.pre_window(ctx);
        // a list dropped anywhere on the window goes to Updates
        let lists: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|d| d.path.clone()).filter(|f| check::ext(f, &["toml"])).collect());
        if !lists.is_empty() { self.take(&lists) }
        self.updates_window(ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &(&self.game, &self.mo2));
        if let Some(t) = self.theme { eframe::set_value(storage, "theme", &t) }
        eframe::set_value(storage, "checks", &self.checks);
    }
}

fn main() -> eframe::Result {
    let args: Vec<String> = env::args().skip(1).collect();
    if let Some(mode @ ("--report" | "--precheck")) = args.first().map(String::as_str) {    // headless: nothing opens, nothing changes
        let (list, source, net, net_source, warning) = lists();
        if let Some(w) = warning { eprintln!("{w}") }
        let game = |i: usize| args.get(i).map(PathBuf::from).or_else(locate::find_game).unwrap_or_default();
        let out = if mode == "--report" {       // --report <game folder> [MO2 instance folder]
            args.get(2).map_or(Ok(vec![]), |m| locate::mo2_mods(Path::new(m))).and_then(|m| check::check(&list, &net, &game(1), &m))
                .map(|r| check::text(&r, &format!("{source}; Net list {}, {net_source}", net.updated), &list.updated))
        } else {                                // --precheck <mod .7z, .zip or folder> [game folder]
            args.get(1).ok_or_else(|| "Usage: --precheck <mod .7z, .zip or folder> [game folder]".to_string()).and_then(|f| {
                let game = game(2);
                let mut c = candidate::read(Path::new(f), &candidate::Progress::default())?;
                let r = check::check(&list, &net, &game, &[])?;
                if let Some(d) = &mut c.fomod { d.defaults(&|p| check::resolve(&game, p).is_some()) }
                Ok(candidate::text(&c, &candidate::precheck(&r.installed, &net, &c)))
            })
        };
        match out { Ok(t) => print!("{t}"), Err(e) => { eprintln!("{e}"); std::process::exit(1) } }
        return Ok(());
    }
    // --launch <game command>: Steam's launch options put the game's own command after it (%command%)
    // (never on a Mac, where the app only reports)
    let cmd = args.first().is_some_and(|a| a == "--launch" && !cfg!(target_os = "macos")).then(|| args[1..].to_vec()).filter(|c| !c.is_empty());
    // a folder dropped onto the app is the game folder; a mod's archive (or any other folder) opens the Pre-install check
    let dropped = cmd.is_none().then(|| args.first().map(PathBuf::from)).flatten().filter(|p| p.exists());
    let game_folder = dropped.clone().filter(|p| locate::is_game(p));
    let start = match &cmd { Some(c) => game_of(c), None => game_folder.clone() };
    let cand = dropped.filter(|_| game_folder.is_none());
    let go = cmd.as_ref().map(|_| Arc::new(AtomicBool::new(false)));
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title(TITLE).with_inner_size([1100.0, 700.0]).with_min_inner_size([640.0, 400.0]),
        ..Default::default()
    };
    let flag = go.clone();
    eframe::run_native(TITLE, opts, Box::new(|cc| Ok(Box::new(App::new(cc, start, cand, flag)))))?;
    if let (Some(c), Some(go)) = (cmd, go) && go.load(Ordering::Relaxed) { launch(&c) }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_game_in_a_launch_command() {
        let d = env::temp_dir().join(format!("cmcc-launch-{}", std::process::id()));
        std::fs::create_dir_all(d.join("bin/x64")).unwrap();
        std::fs::write(d.join("bin/x64/Cyberpunk2077.exe"), b"").unwrap();
        let s = |p: PathBuf| p.display().to_string();
        assert_eq!(game_of(&[s(d.join("REDprelauncher.exe"))]), Some(d.clone()));                    // Steam's launcher
        assert_eq!(game_of(&["proton".into(), "run".into(), s(d.join("bin/x64/Cyberpunk2077.exe"))]), Some(d.clone()));
        assert_eq!(game_of(&[s(env::temp_dir().join("elsewhere.exe"))]), None);
        std::fs::remove_dir_all(d).unwrap();
    }
}
